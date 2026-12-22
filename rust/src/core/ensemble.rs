//! 多次运行分歧度（自一致性）—— 纯统计与判定。
//!
//! 移植自 Electron 版 `src/main/ai/ensemble.ts`，只做统计与判定，不发网络请求。
//! 关键约定与 TS 一致：
//!   * 一致 ≠ 正确：一致但置信度低仍须复核；只有一次运行判 `insufficient`；
//!   * `minor` 用归一化极差（≤ 满分 10%）判定，不能直接用绝对分差；
//!   * 分歧度组合 `mad / fullScore` 与 `1 - modeShare`，始终落在 [0, 1]；
//!   * 建议分取中位数（抗离群），置信度取各次运行的最小值。

use crate::model::{EnsembleSummary, GradeResult};
use std::collections::HashMap;

/* ------------------------------------------------------------ 常量与类型 */

pub const AGREEMENT_CONSISTENT: &str = "consistent";
pub const AGREEMENT_MINOR: &str = "minor";
pub const AGREEMENT_MAJOR: &str = "major";
pub const AGREEMENT_CONTRADICTORY: &str = "contradictory";
pub const AGREEMENT_INSUFFICIENT: &str = "insufficient";

/// 默认运行次数（奇数便于取中位数）。
pub const DEFAULT_ENSEMBLE_RUNS: usize = 3;
/// 默认每次运行的采样温度；不足时循环取用。
pub const DEFAULT_ENSEMBLE_TEMPERATURES: [f64; 3] = [0.0, 0.7, 1.0];
/// 默认分歧度阈值：超过则判为不可信，强制复核。
pub const DEFAULT_ENSEMBLE_DISAGREEMENT_THRESHOLD: f64 = 0.5;

/// 可选配置（对应 TS `EnsembleOptions`，缺省字段由 `EnsembleConfig` 补齐）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EnsembleOptions {
    pub runs: Option<usize>,
    pub temperatures: Option<Vec<f64>>,
    pub disagreement_threshold: Option<f64>,
}

/// 补齐默认值后的配置（对应 TS `Required<EnsembleOptions>`）。
#[derive(Debug, Clone, PartialEq)]
pub struct EnsembleConfig {
    pub runs: usize,
    pub temperatures: Vec<f64>,
    pub disagreement_threshold: f64,
}

impl Default for EnsembleConfig {
    fn default() -> Self {
        Self {
            runs: DEFAULT_ENSEMBLE_RUNS,
            temperatures: DEFAULT_ENSEMBLE_TEMPERATURES.to_vec(),
            disagreement_threshold: DEFAULT_ENSEMBLE_DISAGREEMENT_THRESHOLD,
        }
    }
}

impl EnsembleOptions {
    /// 用默认值补齐未设置的字段（对应 TS `{ ...DEFAULT_ENSEMBLE, ...opts }`）。
    pub fn resolve(&self) -> EnsembleConfig {
        let d = EnsembleConfig::default();
        EnsembleConfig {
            runs: self.runs.unwrap_or(d.runs),
            temperatures: self.temperatures.clone().unwrap_or(d.temperatures),
            disagreement_threshold: self.disagreement_threshold.unwrap_or(d.disagreement_threshold),
        }
    }
}

/// 一组分数的分布统计（对应 TS `ScoreDistribution`）。
#[derive(Debug, Clone, PartialEq)]
pub struct ScoreDistribution {
    pub scores: Vec<f64>,
    pub n: usize,
    pub mean: f64,
    pub median: f64,
    pub min: f64,
    pub max: f64,
    /// 极差 = max − min
    pub range: f64,
    /// 总体标准差
    pub std_dev: f64,
    /// 平均绝对偏差（相对中位数）
    pub mad: f64,
    /// 最常见值的占比（1.0 = 全部一致）
    pub mode_share: f64,
}

/// 多次运行的判定结果。
///
/// 固定 API 要求 `agreement: String`、`disagreement`、`median`、`usable_runs`；
/// `suggested_score` 与 `median` 同值（对应 TS 的 `suggestedScore`）。
#[derive(Debug, Clone, PartialEq)]
pub struct EnsembleVerdict {
    /// consistent | minor | major | contradictory | insufficient
    pub agreement: String,
    /// 归一化分歧度 0~1（有效运行不足时为 NaN）
    pub disagreement: f64,
    /// 建议采用的分数（中位数）
    pub median: f64,
    /// 与 `median` 同值，TS 字段名
    pub suggested_score: f64,
    /// 有效（分数有限）的运行次数，等于 `distribution.n`
    pub usable_runs: usize,
    pub distribution: ScoreDistribution,
    /// 是否必须人工复核。
    pub requires_review: bool,
    /// 是否可进入自动提交候选（仍需满足自动提交的四个硬条件）。
    pub auto_submit_candidate: bool,
    /// 面向人的说明。
    pub rationale: String,
    pub warnings: Vec<String>,
}

/* -------------------------------------------------------- 统计 */

/// 中位数（偶数个时取中间两个的平均）；空数组返回 NaN。
pub fn median(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return f64::NAN;
    }
    let mut s = xs.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = s.len() / 2;
    if s.len() % 2 == 0 {
        (s[mid - 1] + s[mid]) / 2.0
    } else {
        s[mid]
    }
}

/// 总体标准差；空数组返回 NaN。
pub fn std_dev(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return f64::NAN;
    }
    let n = xs.len() as f64;
    let m = xs.iter().sum::<f64>() / n;
    (xs.iter().map(|b| (b - m) * (b - m)).sum::<f64>() / n).sqrt()
}

/// 平均绝对偏差（相对给定中心）；空数组返回 NaN。
pub fn mean_abs_deviation(xs: &[f64], center: f64) -> f64 {
    if xs.is_empty() {
        return f64::NAN;
    }
    xs.iter().map(|b| (b - center).abs()).sum::<f64>() / xs.len() as f64
}

/// 最常见值的占比；全一致为 1，空数组为 0。
pub fn mode_share(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    // JS Map 用 SameValueZero，-0 与 0 视为同一个键；这里统一按数值位模式分组。
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for x in xs {
        let key = if *x == 0.0 { 0.0_f64.to_bits() } else { x.to_bits() };
        *counts.entry(key).or_insert(0) += 1;
    }
    let best = counts.values().copied().max().unwrap_or(0);
    best as f64 / xs.len() as f64
}

/// 汇总一组分数为分布统计（过滤非有限值，不污染统计）。
pub fn summarize_scores(scores: &[f64]) -> ScoreDistribution {
    let clean: Vec<f64> = scores.iter().copied().filter(|s| s.is_finite()).collect();
    if clean.is_empty() {
        return ScoreDistribution {
            scores: Vec::new(),
            n: 0,
            mean: f64::NAN,
            median: f64::NAN,
            min: f64::NAN,
            max: f64::NAN,
            range: f64::NAN,
            std_dev: f64::NAN,
            mad: f64::NAN,
            mode_share: 0.0,
        };
    }
    let med = median(&clean);
    let mut min = clean[0];
    let mut max = clean[0];
    for x in &clean[1..] {
        if *x < min {
            min = *x;
        }
        if *x > max {
            max = *x;
        }
    }
    ScoreDistribution {
        scores: clean.clone(),
        n: clean.len(),
        mean: clean.iter().sum::<f64>() / clean.len() as f64,
        median: med,
        min,
        max,
        range: max - min,
        std_dev: std_dev(&clean),
        mad: mean_abs_deviation(&clean, med),
        mode_share: mode_share(&clean),
    }
}

/// 分歧度 0~1（归一化后才可跨题比较）。
///
/// 组合两种互补信号：`mad / fullScore`（分数散得有多开）与
/// `1 − modeShare`（有多少次没达成一致），各占一半权重。
pub fn disagreement_of(scores: &[f64], full_score: f64) -> f64 {
    let d = summarize_scores(scores);
    if d.n == 0 {
        return 1.0; // 完全没拿到分数 → 视为最大分歧（保守）
    }
    if d.n == 1 {
        return 0.0; // 单次运行无法判断分歧（由调用方另加约束）
    }
    let denom = if full_score > 0.0 { full_score } else { 1.0 };
    let spread = (d.mad / (denom * 0.25)).min(1.0);
    let unagreed = 1.0 - d.mode_share;
    (spread * 0.5 + unagreed * 0.5).clamp(0.0, 1.0)
}

/* -------------------------------------------------------- 判定 */

/// JS 的 `Number.prototype.toFixed(2)` 风格格式：固定两位小数。
fn fixed2(v: f64) -> String {
    format!("{:.2}", v)
}

/// JS 数字转字符串（用于拼接 rationale / 警告文案）。
fn js_num(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v == f64::INFINITY {
        "Infinity".to_string()
    } else if v == f64::NEG_INFINITY {
        "-Infinity".to_string()
    } else if v == 0.0 {
        "0".to_string()
    } else {
        format!("{}", v)
    }
}

/// 从「已经过滤为有限值」的分数与最小置信度构造判定（TS judgeEnsemble 主体）。
fn build_verdict(
    scores: &[f64],
    min_conf: f64,
    had_warnings: bool,
    full_score: f64,
    cfg: &EnsembleConfig,
) -> EnsembleVerdict {
    let dist = summarize_scores(scores);
    let valid_len = scores.len();

    if valid_len < 2 {
        // 只有一次运行：分歧无从谈起。不能因此判定"一致"——
        // 那会把"没测过"当成"测过且通过"。
        let median = if dist.n > 0 { dist.median } else { f64::NAN };
        return EnsembleVerdict {
            agreement: AGREEMENT_INSUFFICIENT.to_string(),
            disagreement: f64::NAN,
            median,
            suggested_score: median,
            usable_runs: dist.n,
            distribution: dist,
            requires_review: true,
            auto_submit_candidate: false,
            rationale: format!(
                "仅取得 {} 次有效评分，无法判断一致性。按保守原则需人工复核（\"没测过\"不等于\"测过且通过\"）。",
                valid_len
            ),
            warnings: vec!["运行次数不足，未做一致性判定".to_string()],
        };
    }

    let disagreement = disagreement_of(scores, full_score);

    let agreement = if dist.range == 0.0 {
        AGREEMENT_CONSISTENT
    } else {
        // 用归一化极差判定，不能用绝对分差：满分不同的题必须可比。
        let normalized_range = dist.range / if full_score > 0.0 { full_score } else { 1.0 };
        if normalized_range <= 0.1 {
            AGREEMENT_MINOR
        } else if disagreement < cfg.disagreement_threshold {
            AGREEMENT_MAJOR
        } else {
            AGREEMENT_CONTRADICTORY
        }
    };

    let mut warnings: Vec<String> = Vec::new();
    if dist.range == 0.0 && min_conf < 0.5 {
        warnings.push(format!(
            "多次结果完全一致（均为 {}）但模型自评置信度仅 {}。一致 ≠ 正确：多次给出同一个错分比随机波动更危险，应重点抽查。",
            js_num(dist.median),
            fixed2(min_conf)
        ));
    }
    if valid_len < cfg.runs {
        warnings.push(format!(
            "实际有效运行 {} 次，少于配置的 {} 次。",
            valid_len, cfg.runs
        ));
    }
    if had_warnings {
        warnings.push("部分运行带清洗警告，建议查看原始输出。".to_string());
    }

    let requires_review =
        agreement == AGREEMENT_CONTRADICTORY || agreement == AGREEMENT_MAJOR || min_conf < 0.75;
    let auto_submit_candidate = agreement == AGREEMENT_CONSISTENT && min_conf >= 0.85 && !requires_review;

    let rationale = match agreement {
        AGREEMENT_CONSISTENT => {
            if min_conf >= 0.85 {
                format!(
                    "{} 次运行结果完全一致（{}），可进入自动提交候选。",
                    valid_len,
                    js_num(dist.median)
                )
            } else {
                format!(
                    "{} 次运行结果一致（{}），但自评置信度偏低（{}），仍需复核。",
                    valid_len,
                    js_num(dist.median),
                    fixed2(min_conf)
                )
            }
        }
        AGREEMENT_MINOR => format!(
            "多次结果接近（极差 {} 分，中位数 {}），差异在可接受范围。",
            js_num(dist.range),
            js_num(dist.median)
        ),
        AGREEMENT_MAJOR => format!(
            "多次结果有明显分歧（极差 {} 分，分歧度 {}），需人工复核。",
            js_num(dist.range),
            fixed2(disagreement)
        ),
        _ => {
            let joined = scores
                .iter()
                .map(|s| js_num(*s))
                .collect::<Vec<_>>()
                .join(" / ");
            format!(
                "多次结果严重矛盾（{}），模型自身不确定，必须人工判定。",
                joined
            )
        }
    };

    EnsembleVerdict {
        agreement: agreement.to_string(),
        disagreement,
        median: dist.median,
        suggested_score: dist.median,
        usable_runs: dist.n,
        distribution: dist,
        requires_review,
        auto_submit_candidate,
        rationale,
        warnings,
    }
}

/// 仅凭一组分数判定多次运行的一致性（固定 API）。
///
/// 注意：这个入口没有每次运行的 `confidence` 与 `warnings` 信息，
/// 因此按「置信度不构成惩罚（minConf = 1.0）」处理；只要分数一致且量足够，
/// 就会给出 `auto_submit_candidate = true`。生产路径请使用
/// [`judge_ensemble_results`] / [`judge_ensemble_with_options`]，那里会取
/// 各次运行自评置信度的最小值参与「低置信强制复核」的判定。
pub fn judge_ensemble(scores: &[f64], full_score: f64) -> EnsembleVerdict {
    let valid: Vec<f64> = scores.iter().copied().filter(|s| s.is_finite()).collect();
    build_verdict(&valid, 1.0, false, full_score, &EnsembleConfig::default())
}

/// 对应 TS `judgeEnsemble(results, fullScore)`：使用每次运行的置信度与警告（默认配置）。
pub fn judge_ensemble_results(results: &[GradeResult], full_score: f64) -> EnsembleVerdict {
    judge_ensemble_with_options(results, full_score, &EnsembleOptions::default())
}

/// 对应 TS `judgeEnsemble(results, fullScore, opts)`。
pub fn judge_ensemble_with_options(
    results: &[GradeResult],
    full_score: f64,
    opts: &EnsembleOptions,
) -> EnsembleVerdict {
    let cfg = opts.resolve();
    let valid: Vec<&GradeResult> = results.iter().filter(|r| r.score.is_finite()).collect();
    let scores: Vec<f64> = valid.iter().map(|r| r.score).collect();
    // 取最小自评置信度：多次运行里最悲观的那次最有信息量。
    let min_conf = valid
        .iter()
        .map(|r| if r.confidence.is_finite() { r.confidence } else { 0.0 })
        .fold(f64::INFINITY, f64::min);
    let min_conf = if valid.is_empty() { 0.0 } else { min_conf };
    let had_warnings = results.iter().any(|r| !r.warnings.is_empty());
    build_verdict(&scores, min_conf, had_warnings, full_score, &cfg)
}

/* ----------------------------------------------- 汇总与得分点级分析 */

/// 从多次运行结果导出可进日志/界面的汇总（与 `EnsembleSummary` 对应）。
pub fn summarize_ensemble(results: &[GradeResult], verdict: &EnsembleVerdict) -> EnsembleSummary {
    EnsembleSummary {
        runs: verdict.distribution.n as u32,
        scores: verdict.distribution.scores.clone(),
        disagreement: verdict.disagreement,
        agreement: verdict.agreement.clone(),
        common_misses: common_misses(results),
        contradictory_points: contradictory_points(results),
    }
}

/// 找出各次评分**共同未命中**的得分点（系统性盲区线索）。
/// 少于两次运行不判定；同一结果内重复出现的点只计一次。
pub fn common_misses(results: &[GradeResult]) -> Vec<String> {
    if results.len() < 2 {
        return Vec::new();
    }
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for r in results {
        let mut seen: Vec<&str> = Vec::new();
        for p in &r.missed_points {
            if seen.iter().any(|s| *s == p.as_str()) {
                continue;
            }
            seen.push(p.as_str());
            let c = counts.entry(p.clone()).or_insert(0);
            if *c == 0 {
                order.push(p.clone());
            }
            *c += 1;
        }
    }
    order
        .into_iter()
        .filter(|p| counts.get(p).copied().unwrap_or(0) == results.len())
        .collect()
}

/// 找出各次评分**互相矛盾**的得分点（有的命中、有的未命中）。
pub fn contradictory_points(results: &[GradeResult]) -> Vec<String> {
    if results.len() < 2 {
        return Vec::new();
    }
    let mut hit: HashMap<String, usize> = HashMap::new();
    let mut miss: HashMap<String, usize> = HashMap::new();
    let mut hit_order: Vec<String> = Vec::new();
    for r in results {
        let mut seen: Vec<&str> = Vec::new();
        for p in &r.hit_points {
            if seen.iter().any(|s| *s == p.as_str()) {
                continue;
            }
            seen.push(p.as_str());
            let c = hit.entry(p.clone()).or_insert(0);
            if *c == 0 {
                hit_order.push(p.clone());
            }
            *c += 1;
        }
        let mut seen: Vec<&str> = Vec::new();
        for p in &r.missed_points {
            if seen.iter().any(|s| *s == p.as_str()) {
                continue;
            }
            seen.push(p.as_str());
            *miss.entry(p.clone()).or_insert(0) += 1;
        }
    }
    hit_order
        .into_iter()
        .filter(|p| {
            hit.get(p).copied().unwrap_or(0) > 0 && miss.get(p).copied().unwrap_or(0) > 0
        })
        .collect()
}

/// 选择每次运行的采样温度；不足时循环取用，空数组回退到默认 0.7。
pub fn temperature_for_run(index: usize, temps: &[f64]) -> f64 {
    if temps.is_empty() {
        return 0.7;
    }
    temps[index % temps.len()]
}

/// 合并多次运行的结果为单条 `GradeResult`。
///
/// 评语取分歧最小的那次（即离建议分最近的那次，严格小于才替换，平局取先后顺序靠前者），
/// 避免把互相矛盾的评语缝合在一起。无有效结果时返回 `Err`（对应 TS 抛异常）。
pub fn try_merge_ensemble(
    results: &[GradeResult],
    verdict: &EnsembleVerdict,
) -> Result<GradeResult, String> {
    let valid: Vec<&GradeResult> = results.iter().filter(|r| r.score.is_finite()).collect();
    if valid.is_empty() {
        return Err("mergeEnsemble: 无有效结果可合并".to_string());
    }
    let target = verdict.suggested_score;
    let mut closest = valid[0];
    for r in &valid[1..] {
        if (r.score - target).abs() < (closest.score - target).abs() {
            closest = r;
        }
    }
    let mut merged = closest.clone();
    merged.score = target;
    merged.confidence = valid
        .iter()
        .map(|r| if r.confidence.is_finite() { r.confidence } else { 0.0 })
        .fold(f64::INFINITY, f64::min);
    merged.review_requested = verdict.requires_review;
    let mut warnings = merged.warnings.clone();
    warnings.extend(verdict.warnings.iter().cloned());
    merged.warnings = warnings;
    merged.ensemble = Some(summarize_ensemble(results, verdict));
    Ok(merged)
}

/// 合并多次运行结果为单条 `GradeResult`（固定 API）。
///
/// # Panics
/// 没有任何有效（分数有限）的结果时 panic，对应 TS 版 `throw new Error(...)`；
/// 不希望 panic 的调用方请用 [`try_merge_ensemble`]。
pub fn merge_ensemble(results: &[GradeResult], verdict: &EnsembleVerdict) -> GradeResult {
    try_merge_ensemble(results, verdict).unwrap_or_else(|e| panic!("{}", e))
}

/* ============================================================ 测试 */

#[cfg(test)]
mod tests {
    use super::*;

    /// 对应 TS `g(over)`：TS 里 over 覆盖默认值；Rust 调用点已经用
    /// `GradeResult { ..., ..base() }` 显式写出了覆盖，这里直接返回即可。
    fn g(over: GradeResult) -> GradeResult {
        over
    }

    /// TS `g()` 的默认结果：score 6、comment 尚可、confidence 0.9、version 1.0.0。
    fn base() -> GradeResult {
        GradeResult {
            score: 6.0,
            comment: "尚可".to_string(),
            hit_points: Vec::new(),
            missed_points: Vec::new(),
            confidence: 0.9,
            review_requested: false,
            warnings: Vec::new(),
            prompt_version: "1.0.0".to_string(),
            prompt_hash: "abc".to_string(),
            ..Default::default()
        }
    }

    fn close(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() < eps, "expected {a} ≈ {b} (eps {eps})");
    }

    /* ---------------------------------------------------- median */

    #[test]
    fn median_odd_takes_middle() {
        assert_eq!(median(&[5.5, 7.0, 6.0]), 6.0);
        assert_eq!(median(&[1.0]), 1.0);
    }

    #[test]
    fn median_even_averages_middle_two() {
        assert_eq!(median(&[6.0, 7.0]), 6.5);
        assert_eq!(median(&[1.0, 2.0, 3.0, 4.0]), 2.5);
    }

    #[test]
    fn median_robust_to_outlier() {
        assert_eq!(median(&[5.0, 6.0, 10.0]), 6.0);
    }

    #[test]
    fn median_empty_is_nan() {
        assert!(median(&[]).is_nan());
    }

    /* ------------------------------------ stdDev / MAD / modeShare */

    #[test]
    fn std_dev_all_equal_is_zero() {
        assert_eq!(std_dev(&[6.0, 6.0, 6.0]), 0.0);
    }

    #[test]
    fn std_dev_known_value() {
        close(std_dev(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]), 2.0, 1e-9);
    }

    #[test]
    fn mad_relative_to_median() {
        close(mean_abs_deviation(&[5.0, 6.0, 7.0], 6.0), 0.6667, 5e-4);
    }

    #[test]
    fn mode_share_all_equal_is_one() {
        assert_eq!(mode_share(&[6.0, 6.0, 6.0]), 1.0);
    }

    #[test]
    fn mode_share_two_values_half_each() {
        assert_eq!(mode_share(&[6.0, 6.0, 5.0, 5.0]), 0.5);
    }

    #[test]
    fn mode_share_all_distinct_is_one_over_n() {
        close(mode_share(&[5.0, 6.0, 7.0]), 1.0 / 3.0, 1e-6);
    }

    #[test]
    fn empty_inputs_are_safe() {
        assert!(std_dev(&[]).is_nan());
        assert_eq!(mode_share(&[]), 0.0);
        assert!(mean_abs_deviation(&[], 1.0).is_nan());
    }

    /* ---------------------------------------------- summarizeScores */

    #[test]
    fn summarize_scores_known_distribution() {
        let d = summarize_scores(&[5.5, 6.0, 6.5]);
        assert_eq!(d.n, 3);
        assert_eq!(d.median, 6.0);
        assert_eq!(d.min, 5.5);
        assert_eq!(d.max, 6.5);
        assert_eq!(d.range, 1.0);
        close(d.mode_share, 1.0 / 3.0, 1e-6);
        assert_eq!(d.mean, 6.0);
    }

    #[test]
    fn summarize_scores_filters_nan_and_infinity() {
        let d = summarize_scores(&[6.0, f64::NAN, 7.0, f64::INFINITY, 6.0]);
        assert_eq!(d.n, 3);
        let mut s = d.scores.clone();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(s, vec![6.0, 6.0, 7.0]);
    }

    #[test]
    fn summarize_scores_all_bad_gives_n_zero_and_nan_stats() {
        let d = summarize_scores(&[f64::NAN, f64::INFINITY]);
        assert_eq!(d.n, 0);
        assert!(d.median.is_nan());
        assert!(d.mean.is_nan());
        assert_eq!(d.mode_share, 0.0);
    }

    /* ---------------------------------------------- disagreementOf */

    #[test]
    fn disagreement_all_equal_is_zero() {
        assert_eq!(disagreement_of(&[6.0, 6.0, 6.0], 10.0), 0.0);
    }

    #[test]
    fn disagreement_two_poles_is_near_one() {
        let d = disagreement_of(&[0.0, 10.0, 0.0, 10.0], 10.0);
        assert!(d > 0.7, "d = {d}");
    }

    #[test]
    fn disagreement_same_relative_spread_is_equal_across_full_scores() {
        let low = disagreement_of(&[6.0, 7.0, 8.0], 10.0);
        let high = disagreement_of(&[60.0, 70.0, 80.0], 100.0);
        close(low, high, 5e-7);
    }

    #[test]
    fn disagreement_monotonic_with_spread() {
        let a = disagreement_of(&[6.0, 6.0, 6.0], 10.0);
        let b = disagreement_of(&[6.0, 6.0, 7.0], 10.0);
        let c = disagreement_of(&[5.0, 6.0, 7.0], 10.0);
        let d = disagreement_of(&[2.0, 6.0, 10.0], 10.0);
        assert!(b >= a);
        assert!(c >= b);
        assert!(d >= c);
    }

    #[test]
    fn disagreement_single_run_is_zero() {
        assert_eq!(disagreement_of(&[6.0], 10.0), 0.0);
    }

    #[test]
    fn disagreement_no_valid_scores_is_one() {
        assert_eq!(disagreement_of(&[f64::NAN], 10.0), 1.0);
        assert_eq!(disagreement_of(&[], 10.0), 1.0);
    }

    #[test]
    fn disagreement_non_positive_full_score_is_finite() {
        assert!(disagreement_of(&[6.0, 7.0], 0.0).is_finite());
        assert!(disagreement_of(&[6.0, 7.0], -5.0).is_finite());
    }

    #[test]
    fn disagreement_always_within_zero_and_one() {
        for scores in [
            vec![0.0, 100.0],
            vec![-50.0, 500.0],
            vec![1.0, 2.0, 3.0],
            vec![10.0, 10.0, 10.0],
        ] {
            let d = disagreement_of(&scores, 10.0);
            assert!((0.0..=1.0).contains(&d), "d = {d}");
        }
    }

    /* ------------------------------------------------ judgeEnsemble */

    #[test]
    fn judge_three_identical_high_conf_is_consistent_and_auto_candidate() {
        let v = judge_ensemble_results(
            &[g(base()), g(base()), g(base())],
            10.0,
        );
        assert_eq!(v.agreement, "consistent");
        assert_eq!(v.disagreement, 0.0);
        assert_eq!(v.suggested_score, 6.0);
        assert_eq!(v.median, 6.0);
        assert_eq!(v.usable_runs, 3);
        assert!(!v.requires_review);
        assert!(v.auto_submit_candidate);
    }

    #[test]
    fn judge_single_run_is_insufficient_and_requires_review() {
        let v = judge_ensemble_results(&[g(base())], 10.0);
        assert_eq!(v.agreement, "insufficient");
        assert!(v.requires_review);
        assert!(!v.auto_submit_candidate);
        assert!(v.rationale.contains("无法判断"));
        assert_eq!(v.usable_runs, 1);
        assert!(v.disagreement.is_nan());
    }

    #[test]
    fn judge_zero_runs_is_safe_insufficient() {
        let v = judge_ensemble_results(&[], 10.0);
        assert_eq!(v.agreement, "insufficient");
        assert!(v.requires_review);
        assert_eq!(v.usable_runs, 0);
        assert!(v.suggested_score.is_nan());
    }

    #[test]
    fn judge_three_identical_low_conf_still_requires_review() {
        let xs = [
            g(GradeResult { confidence: 0.4, ..base() }),
            g(GradeResult { confidence: 0.4, ..base() }),
            g(GradeResult { confidence: 0.4, ..base() }),
        ];
        let v = judge_ensemble_results(&xs, 10.0);
        assert_eq!(v.agreement, "consistent");
        assert!(v.requires_review);
        assert!(!v.auto_submit_candidate);
        assert!(v.warnings.join("").contains("一致 ≠ 正确"));
    }

    #[test]
    fn judge_small_fluctuation_is_minor_without_forced_review() {
        let xs = [
            g(GradeResult { score: 6.0, confidence: 0.9, ..base() }),
            g(GradeResult { score: 6.5, confidence: 0.9, ..base() }),
            g(GradeResult { score: 6.0, confidence: 0.9, ..base() }),
        ];
        let v = judge_ensemble_results(&xs, 10.0);
        assert_eq!(v.agreement, "minor");
        assert_eq!(v.suggested_score, 6.0);
        assert!(!v.requires_review);
        assert!(!v.auto_submit_candidate);
    }

    #[test]
    fn judge_severe_contradiction_requires_review_and_lists_scores() {
        let xs = [
            g(GradeResult { score: 3.0, ..base() }),
            g(GradeResult { score: 9.0, ..base() }),
            g(GradeResult { score: 6.0, ..base() }),
        ];
        let v = judge_ensemble_results(&xs, 10.0);
        assert!(v.agreement == "major" || v.agreement == "contradictory", "{}", v.agreement);
        assert!(v.requires_review);
        assert!(!v.auto_submit_candidate);
        assert!(v.rationale.contains('3'));
    }

    #[test]
    fn judge_suggested_score_is_median_not_mean() {
        let xs = [
            g(GradeResult { score: 5.0, ..base() }),
            g(GradeResult { score: 6.0, ..base() }),
            g(GradeResult { score: 10.0, ..base() }),
        ];
        let v = judge_ensemble_results(&xs, 10.0);
        assert_eq!(v.suggested_score, 6.0);
    }

    #[test]
    fn judge_confidence_takes_minimum_not_mean() {
        let xs = [
            g(GradeResult { score: 6.0, confidence: 0.95, ..base() }),
            g(GradeResult { score: 6.0, confidence: 0.95, ..base() }),
            g(GradeResult { score: 6.0, confidence: 0.3, ..base() }),
        ];
        let v = judge_ensemble_results(&xs, 10.0);
        assert!(v.requires_review);
        assert!(!v.auto_submit_candidate);
    }

    #[test]
    fn judge_100_point_scale_not_misjudged_as_unstable() {
        let xs = [
            g(GradeResult { score: 60.0, confidence: 0.95, ..base() }),
            g(GradeResult { score: 62.0, confidence: 0.95, ..base() }),
            g(GradeResult { score: 60.0, confidence: 0.95, ..base() }),
        ];
        let v = judge_ensemble_results(&xs, 100.0);
        assert!(v.disagreement < DEFAULT_ENSEMBLE_DISAGREEMENT_THRESHOLD);
        assert!(!v.requires_review);
    }

    #[test]
    fn judge_warns_when_valid_runs_fewer_than_configured() {
        let v = judge_ensemble_results(
            &[g(base()), g(GradeResult { score: f64::NAN, ..base() })],
            10.0,
        );
        assert_eq!(v.agreement, "insufficient");

        let v2 = judge_ensemble_results(
            &[
                g(base()),
                g(base()),
                g(GradeResult { score: f64::NAN, ..base() }),
            ],
            10.0,
        );
        assert!(v2.warnings.join("").contains("少于配置"), "{:?}", v2.warnings);
    }

    #[test]
    fn judge_suggested_score_is_finite_when_results_valid() {
        let v = judge_ensemble_results(&[g(base()), g(base())], 10.0);
        assert!(v.suggested_score.is_finite());
        assert_eq!(v.usable_runs, 2);
    }

    #[test]
    fn judge_threshold_is_configurable() {
        let mk = |s: f64| g(GradeResult { score: s, confidence: 0.95, ..base() });
        let scores = [2.0, 6.0, 6.0, 6.0];
        let loose = judge_ensemble_with_options(
            &scores.map(mk),
            10.0,
            &EnsembleOptions {
                disagreement_threshold: Some(0.99),
                ..Default::default()
            },
        );
        let strict = judge_ensemble_with_options(
            &scores.map(mk),
            10.0,
            &EnsembleOptions {
                disagreement_threshold: Some(0.01),
                ..Default::default()
            },
        );
        assert_eq!(loose.agreement, "major");
        assert_eq!(strict.agreement, "contradictory");
    }

    #[test]
    fn judge_scores_only_api_matches_stats() {
        let v = judge_ensemble(&[6.0, 6.0, 6.0], 10.0);
        assert_eq!(v.agreement, "consistent");
        assert_eq!(v.median, 6.0);
        assert_eq!(v.disagreement, 0.0);
        assert_eq!(v.usable_runs, 3);
        assert!(!v.requires_review);
        assert!(v.auto_submit_candidate);

        let one = judge_ensemble(&[6.0], 10.0);
        assert_eq!(one.agreement, "insufficient");
        assert!(one.requires_review);

        let bad = judge_ensemble(&[f64::NAN, f64::INFINITY], 10.0);
        assert_eq!(bad.agreement, "insufficient");
        assert_eq!(bad.usable_runs, 0);

        let wide = judge_ensemble(&[0.0, 10.0, 0.0, 10.0], 10.0);
        assert_eq!(wide.agreement, "contradictory");
        assert_eq!(wide.median, 5.0);
    }

    /* ------------------------------------------------ commonMisses */

    #[test]
    fn common_misses_all_three_miss_same_point() {
        let r = [
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
        ];
        assert_eq!(common_misses(&r), vec!["单位".to_string()]);
    }

    #[test]
    fn common_misses_partial_not_common() {
        let r = [
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
            g(base()),
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
        ];
        assert!(common_misses(&r).is_empty());
    }

    #[test]
    fn common_misses_single_run_not_judged() {
        let r = [g(GradeResult { missed_points: vec!["单位".into()], ..base() })];
        assert!(common_misses(&r).is_empty());
    }

    #[test]
    fn common_misses_dedup_within_one_result() {
        let r = [
            g(GradeResult { missed_points: vec!["单位".into(), "单位".into()], ..base() }),
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
        ];
        assert_eq!(common_misses(&r), vec!["单位".to_string()]);
    }

    #[test]
    fn common_misses_lists_all() {
        let r = [
            g(GradeResult { missed_points: vec!["单位".into(), "符号".into()], ..base() }),
            g(GradeResult { missed_points: vec!["单位".into(), "符号".into()], ..base() }),
        ];
        let mut got = common_misses(&r);
        got.sort();
        let mut want = vec!["单位".to_string(), "符号".to_string()];
        want.sort();
        assert_eq!(got, want);
    }

    /* ------------------------------------------ contradictoryPoints */

    #[test]
    fn contradictory_points_hit_vs_missed() {
        let r = [
            g(GradeResult { hit_points: vec!["单位".into()], ..base() }),
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
        ];
        assert_eq!(contradictory_points(&r), vec!["单位".to_string()]);
    }

    #[test]
    fn contradictory_points_consistent_hit_is_not_contradiction() {
        let r = [
            g(GradeResult { hit_points: vec!["单位".into()], ..base() }),
            g(GradeResult { hit_points: vec!["单位".into()], ..base() }),
        ];
        assert!(contradictory_points(&r).is_empty());
    }

    #[test]
    fn contradictory_points_consistent_miss_is_not_contradiction() {
        let r = [
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
            g(GradeResult { missed_points: vec!["单位".into()], ..base() }),
        ];
        assert!(contradictory_points(&r).is_empty());
    }

    /* ---------------------------------------------- temperatureForRun */

    #[test]
    fn temperature_in_order() {
        assert_eq!(temperature_for_run(0, &[0.0, 0.7, 1.0]), 0.0);
        assert_eq!(temperature_for_run(2, &[0.0, 0.7, 1.0]), 1.0);
    }

    #[test]
    fn temperature_cycles_when_out_of_range() {
        assert_eq!(temperature_for_run(3, &[0.0, 0.7]), 0.7);
        assert_eq!(temperature_for_run(4, &[0.0, 0.7]), 0.0);
        assert_eq!(temperature_for_run(7, &[0.0, 0.7]), 0.7);
        assert!(temperature_for_run(99, &[0.5]).is_finite());
    }

    #[test]
    fn temperature_empty_falls_back_to_default() {
        assert_eq!(temperature_for_run(0, &[]), 0.7);
    }

    /* -------------------------------------------------- mergeEnsemble */

    #[test]
    fn merge_takes_median_score_min_confidence_and_verdict_review_flag() {
        let results = [
            g(GradeResult { score: 5.0, confidence: 0.9, comment: "a".into(), ..base() }),
            g(GradeResult { score: 6.0, confidence: 0.5, comment: "b".into(), ..base() }),
            g(GradeResult { score: 10.0, confidence: 0.8, comment: "c".into(), ..base() }),
        ];
        let v = judge_ensemble_results(&results, 10.0);
        let merged = merge_ensemble(&results, &v);
        assert_eq!(merged.score, 6.0);
        assert_eq!(merged.confidence, 0.5);
        assert!(merged.review_requested);
    }

    #[test]
    fn merge_comment_comes_from_run_closest_to_median() {
        let results = [
            g(GradeResult { score: 6.0, comment: "贴题".into(), ..base() }),
            g(GradeResult { score: 3.0, comment: "完全跑题".into(), ..base() }),
            g(GradeResult { score: 9.0, comment: "优秀".into(), ..base() }),
        ];
        let v = judge_ensemble_results(&results, 10.0);
        let merged = merge_ensemble(&results, &v);
        assert_eq!(merged.score, 6.0);
        assert_eq!(merged.comment, "贴题");
    }

    #[test]
    fn merge_attaches_ensemble_summary_for_review_ui() {
        let results = [
            g(GradeResult { score: 6.0, missed_points: vec!["单位".into()], ..base() }),
            g(GradeResult { score: 6.0, missed_points: vec!["单位".into()], ..base() }),
        ];
        let merged = merge_ensemble(&results, &judge_ensemble_results(&results, 10.0));
        let e = merged.ensemble.expect("ensemble summary");
        assert_eq!(e.runs, 2);
        assert_eq!(e.scores, vec![6.0, 6.0]);
        assert_eq!(e.common_misses, vec!["单位".to_string()]);
        assert_eq!(e.agreement, "consistent");
    }

    #[test]
    fn merge_summary_matches_summarize_ensemble_single_source() {
        let results = [
            g(GradeResult { score: 5.0, hit_points: vec!["步骤".into()], ..base() }),
            g(GradeResult { score: 7.0, missed_points: vec!["步骤".into()], ..base() }),
        ];
        let v = judge_ensemble_results(&results, 10.0);
        let direct = summarize_ensemble(&results, &v);
        let merged = merge_ensemble(&results, &v);
        assert_eq!(
            serde_json::to_value(&merged.ensemble).unwrap(),
            serde_json::to_value(&direct).unwrap()
        );
        assert_eq!(direct.contradictory_points, vec!["步骤".to_string()]);
    }

    #[test]
    #[should_panic(expected = "无有效结果可合并")]
    fn merge_all_invalid_panics() {
        let bad = [g(GradeResult { score: f64::NAN, ..base() })];
        let v = judge_ensemble_results(&bad, 10.0);
        let _ = merge_ensemble(&bad, &v);
    }

    #[test]
    fn merge_all_invalid_try_variant_returns_err() {
        let bad = [g(GradeResult { score: f64::NAN, ..base() })];
        let v = judge_ensemble_results(&bad, 10.0);
        assert!(try_merge_ensemble(&bad, &v).is_err());
    }

    #[test]
    fn merge_keeps_original_warnings_and_appends_verdict_warnings() {
        let results = [
            g(GradeResult { score: 6.0, warnings: vec!["百分比已归一化".into()], ..base() }),
            g(base()),
        ];
        let merged = merge_ensemble(&results, &judge_ensemble_results(&results, 10.0));
        assert!(merged.warnings.contains(&"百分比已归一化".to_string()));
    }

    #[test]
    fn verdict_exposes_all_documented_fields() {
        let v = judge_ensemble(&[6.0, 6.0], 10.0);
        let _: &String = &v.agreement;
        let _: f64 = v.disagreement;
        let _: f64 = v.median;
        let _: usize = v.usable_runs;
        let _: f64 = v.suggested_score;
        let _: &ScoreDistribution = &v.distribution;
        let _: bool = v.requires_review;
        let _: bool = v.auto_submit_candidate;
        let _: &String = &v.rationale;
        let _: &Vec<String> = &v.warnings;
    }
}
