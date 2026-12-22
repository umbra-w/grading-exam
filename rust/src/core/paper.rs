//! 整卷聚合 —— 把逐题批改结果汇总成 [`PaperReport`]。
//!
//! 移植自 Electron 版 `src/main/io/paper.ts`，口径逐条对齐：
//!
//! 1. **「没有数据」≠「0」**：空集合的 average/max/min/passRate 一律为 `None`；
//! 2. **一切比例按归一化得分率算**，不按绝对分（10 分制 6 分也及格）；
//! 3. **数据有问题时不"修正"，而是暴露**：总分超出 `[0, 满分]` 只把
//!    `number_valid` 置 false，`average` 仍照常给出。
//!
//! 本模块是纯函数（不碰 fs、不联网）。

use crate::model::{
    now_ms, BucketCount, GradingDetail, PaperReport, PaperStats, PointCount, QuestionMeta,
    QuestionType, StratifiedStat, StudentResult,
};
use std::collections::{HashMap, HashSet};

/// 及格线（归一化得分率）。0.6 是通行口径，且与满分制无关。
pub const PASS_RATE: f64 = 0.6;

/// 分箱边界（归一化得分率百分比的下界）。
pub const BUCKET_EDGES: [i32; 5] = [0, 60, 70, 80, 90];

/// 汇总所需的最小输入：只要有总分与满分就能算。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScorePair {
    pub total: f64,
    pub full_total: f64,
}

impl ScorePair {
    pub fn new(total: f64, full_total: f64) -> Self {
        Self { total, full_total }
    }
}

/// 与 JS `Number(x.toFixed(digits))` 对齐：先按小数位格式化再解析回 f64。
fn round_to(value: f64, digits: usize) -> f64 {
    if !value.is_finite() {
        return value;
    }
    format!("{:.*}", digits, value)
        .parse::<f64>()
        .unwrap_or(value)
}

fn question_type_key(kind: QuestionType) -> &'static str {
    match kind {
        QuestionType::Choice => "choice",
        QuestionType::Fill => "fill",
        QuestionType::Judge => "judge",
        QuestionType::Short => "short",
        QuestionType::Calc => "calc",
        QuestionType::Essay => "essay",
    }
}

/* ══════════════════════════════════════════════════ 分数汇总 */

/// 汇总总分统计。空集合返回 `None`（不是全 0 的统计）。
///
/// 返回的 [`PaperStats`] 只填基础字段，`distribution` / `loss_ranking` /
/// `by_type` 留空（由 [`build_distribution`] 等单独计算）。
pub fn summarize_scores(pairs: &[ScorePair]) -> Option<PaperStats> {
    if pairs.is_empty() {
        return None;
    }

    let sum: f64 = pairs.iter().map(|p| p.total).sum();

    // ── 满分基准：取人数最多的那个（并列取较大的）
    // 按首次出现顺序收集，对应 JS Map 的迭代顺序。
    let mut uniq: Vec<(f64, usize)> = Vec::new();
    for p in pairs {
        if let Some(entry) = uniq.iter_mut().find(|(ft, _)| *ft == p.full_total) {
            entry.1 += 1;
        } else {
            uniq.push((p.full_total, 1));
        }
    }
    let mixed_full_score = uniq.len() > 1;
    let mut full_total = 0.0f64;
    let mut best_count: i64 = -1;
    for (ft, c) in &uniq {
        let c = *c as i64;
        // 并列时取较大：取值本身不重要，重要的是**确定且可解释**
        if c > best_count || (c == best_count && *ft > full_total) {
            full_total = *ft;
            best_count = c;
        }
    }

    // ── 及格率：按归一化得分率，满分非正数的样本不计入分母
    let mut pass_denom = 0usize;
    let mut pass_num = 0usize;
    for p in pairs {
        if !(p.full_total > 0.0) {
            continue;
        }
        pass_denom += 1;
        if p.total / p.full_total >= PASS_RATE {
            pass_num += 1;
        }
    }

    // ── 数值有效性：总分必须在 [0, 满分] 内，且满分 > 0
    let number_valid = pairs
        .iter()
        .all(|p| p.full_total > 0.0 && p.total >= 0.0 && p.total <= p.full_total);

    let mut max = f64::NEG_INFINITY;
    let mut min = f64::INFINITY;
    for p in pairs {
        if p.total > max {
            max = p.total;
        }
        if p.total < min {
            min = p.total;
        }
    }

    Some(PaperStats {
        count: pairs.len(),
        average: Some(round_to(sum / pairs.len() as f64, 2)),
        max: Some(max),
        min: Some(min),
        pass_rate: if pass_denom > 0 {
            Some(round_to(pass_num as f64 / pass_denom as f64, 4))
        } else {
            None
        },
        full_total,
        mixed_full_score,
        number_valid,
        distribution: Vec::new(),
        loss_ranking: Vec::new(),
        by_type: Vec::new(),
    })
}

/* ══════════════════════════════════════════════════ 分箱直方图 */

/// 一个得分率落在哪一箱（返回 [`BUCKET_EDGES`] 里的下界）。
pub fn bucket_of(rate: f64) -> i32 {
    // 从高往低找第一个不超过 rate 的下界；100% 归入最高箱
    for edge in BUCKET_EDGES.iter().rev() {
        if rate * 100.0 >= *edge as f64 {
            return *edge;
        }
    }
    BUCKET_EDGES[0]
}

/// 生成分数分布直方图。
///
/// 按**归一化得分率**分箱，空箱保留 —— 省略空箱会让"全班都考 80 分"和
/// "分布在 60/70/80/90"看起来一样。满分非正数的样本被排除在分箱外。
pub fn build_distribution(pairs: &[ScorePair]) -> Vec<BucketCount> {
    let usable: Vec<&ScorePair> = pairs.iter().filter(|p| p.full_total > 0.0).collect();
    if usable.is_empty() {
        return Vec::new();
    }

    let mut counts: HashMap<i32, usize> = HashMap::new();
    for e in BUCKET_EDGES {
        counts.insert(e, 0);
    }
    for p in &usable {
        let b = bucket_of(p.total / p.full_total);
        *counts.entry(b).or_insert(0) += 1;
    }

    BUCKET_EDGES
        .iter()
        .enumerate()
        .map(|(i, lo)| {
            let bucket = match BUCKET_EDGES.get(i + 1) {
                Some(hi) => format!("{}~{}%", lo, hi - 1),
                None => format!("{}~100%", lo),
            };
            BucketCount {
                bucket,
                count: counts.get(lo).copied().unwrap_or(0),
            }
        })
        .collect()
}

/* ══════════════════════════════════════════════════ 失分点聚合 */

/// 聚合高频失分点，按次数降序。
///
/// 同一次作答里重复的失分点只算一次（先 `trim`，空串忽略）。
/// `max_count` 不做默认截断；调用方显式传入时才截断。
///
/// 注：并列时按失分点字符串的码点顺序升序（TS 版用 `localeCompare('zh-CN')`，
/// Rust 侧未引入 ICU，中文并列项的顺序可能与 TS 不同，但同样确定、可重复）。
pub fn build_loss_ranking(details: &[GradingDetail], max_count: Option<usize>) -> Vec<PointCount> {
    let mut freq: HashMap<String, usize> = HashMap::new();
    for d in details {
        let mut seen: HashSet<&str> = HashSet::new();
        for raw in &d.missed_points {
            let point = raw.trim();
            // 空串不是"一个失分点"
            if point.is_empty() || seen.contains(point) {
                continue;
            }
            seen.insert(point);
            *freq.entry(point.to_string()).or_insert(0) += 1;
        }
    }

    let mut rows: Vec<PointCount> = freq
        .into_iter()
        .map(|(point, count)| PointCount { point, count })
        .collect();
    // 次数降序；次数相同按名称升序 —— 保证导出可重复，不因输入顺序抖动
    rows.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.point.cmp(&b.point))
    });
    if let Some(max) = max_count {
        rows.truncate(max);
    }
    rows
}

/* ══════════════════════════════════════════════════ 分层统计 */

/// 按题型分层统计（F3.6）。
///
/// 只输出**实际出现过**的题型；不额外产出"总体准确率"（客观题与主观题
/// 永远不合并成一个数字）。`_meta` 仅为对齐 TS 签名保留，分层依据是明细
/// 自身的题型。
pub fn stratified_by_type(
    details: &[GradingDetail],
    _meta: Option<&[QuestionMeta]>,
) -> Vec<StratifiedStat> {
    // 按首次出现顺序分组（对应 JS Map 的迭代顺序）
    let mut groups: Vec<(QuestionType, Vec<&GradingDetail>)> = Vec::new();
    for d in details {
        if let Some((_, rows)) = groups.iter_mut().find(|(k, _)| *k == d.kind) {
            rows.push(d);
        } else {
            groups.push((d.kind, vec![d]));
        }
    }

    let mut out: Vec<StratifiedStat> = Vec::with_capacity(groups.len());
    for (kind, rows) in groups {
        // 满分非正数的样本不进分子也不进分母：避免除零，也避免拉低得分率
        let usable: Vec<&&GradingDetail> = rows.iter().filter(|r| r.full_score > 0.0).collect();
        let rate = if usable.is_empty() {
            None
        } else {
            let sum: f64 = usable.iter().map(|r| r.score / r.full_score).sum();
            Some(round_to(sum / usable.len() as f64, 4))
        };
        let review_num = rows.iter().filter(|r| r.review_requested).count();
        out.push(StratifiedStat {
            kind,
            count: rows.len(),
            avg_score_rate: rate,
            review_rate: round_to(review_num as f64 / rows.len() as f64, 4),
        });
    }

    // 顺序固定：样本多的在前，再按题型名 —— 保证导出可重复
    out.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| question_type_key(a.kind).cmp(question_type_key(b.kind)))
    });
    out
}

/* ══════════════════════════════════════════════════ 组装 */

/// 把逐题结果汇总成一份完整的 [`PaperReport`]，生成时间取 [`now_ms`]。
pub fn aggregate(
    paper_id: &str,
    paper_title: &str,
    results: &[StudentResult],
    questions_meta: Option<&[QuestionMeta]>,
) -> PaperReport {
    aggregate_with_now(paper_id, paper_title, results, questions_meta, now_ms())
}

/// 同 [`aggregate`]，但由调用方注入生成时间（便于测试与可重复导出）。
pub fn aggregate_with_now(
    paper_id: &str,
    paper_title: &str,
    results: &[StudentResult],
    questions_meta: Option<&[QuestionMeta]>,
    generated_at: i64,
) -> PaperReport {
    let pairs: Vec<ScorePair> = results
        .iter()
        .map(|r| ScorePair {
            total: r.total,
            full_total: r.full_total,
        })
        .collect();
    let all_details: Vec<GradingDetail> = results
        .iter()
        .flat_map(|r| r.details.iter().cloned())
        .collect();

    let base = summarize_scores(&pairs);

    // 无答卷时给出全 None 的骨架，而不是 0
    let stats = PaperStats {
        count: base.as_ref().map(|b| b.count).unwrap_or(0),
        average: base.as_ref().and_then(|b| b.average),
        max: base.as_ref().and_then(|b| b.max),
        min: base.as_ref().and_then(|b| b.min),
        pass_rate: base.as_ref().and_then(|b| b.pass_rate),
        full_total: base.as_ref().map(|b| b.full_total).unwrap_or(0.0),
        mixed_full_score: base.as_ref().map(|b| b.mixed_full_score).unwrap_or(false),
        number_valid: base.as_ref().map(|b| b.number_valid).unwrap_or(true),
        distribution: build_distribution(&pairs),
        loss_ranking: build_loss_ranking(&all_details, None),
        by_type: stratified_by_type(&all_details, questions_meta),
    };

    PaperReport {
        paper_id: paper_id.to_string(),
        paper_title: paper_title.to_string(),
        results: results.to_vec(),
        stats,
        generated_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /* ---------------------------------------------------------------- 工厂 */

    fn mk_detail(p: impl FnOnce(&mut GradingDetail)) -> GradingDetail {
        let mut d = GradingDetail {
            question_id: "Q1".to_string(),
            index: 0,
            kind: QuestionType::Short,
            score: 6.0,
            full_score: 10.0,
            comment: String::new(),
            hit_points: Vec::new(),
            missed_points: Vec::new(),
            local: None,
            confidence: 0.9,
            review_requested: false,
            pending: None,
            adjustments: None,
            original_score: None,
        };
        p(&mut d);
        d
    }

    fn mk_student(
        submission_id: &str,
        name: &str,
        total: Option<f64>,
        full_total: Option<f64>,
        details: Option<Vec<GradingDetail>>,
    ) -> StudentResult {
        let d = details.unwrap_or_else(|| vec![mk_detail(|_| {})]);
        let sum_score: f64 = d.iter().map(|x| x.score).sum();
        let sum_full: f64 = d.iter().map(|x| x.full_score).sum();
        StudentResult {
            submission_id: submission_id.to_string(),
            name: name.to_string(),
            exam_no: "001".to_string(),
            details: d,
            total: total.unwrap_or(sum_score),
            full_total: full_total.unwrap_or(sum_full),
            comment: String::new(),
            graded_at: 1_700_000_000_000,
        }
    }

    fn meta() -> Vec<QuestionMeta> {
        vec![
            QuestionMeta {
                question_id: "Q1".to_string(),
                kind: QuestionType::Choice,
                full_score: 5.0,
            },
            QuestionMeta {
                question_id: "Q2".to_string(),
                kind: QuestionType::Short,
                full_score: 10.0,
            },
        ]
    }

    fn pairs(items: &[(f64, f64)]) -> Vec<ScorePair> {
        items
            .iter()
            .map(|(t, f)| ScorePair {
                total: *t,
                full_total: *f,
            })
            .collect()
    }

    /* ══════════════════════════════════════════════ 分数汇总 */

    #[test]
    fn summarize_empty_returns_none_not_zero() {
        assert!(summarize_scores(&[]).is_none());
    }

    #[test]
    fn summarize_single_student() {
        let s = summarize_scores(&pairs(&[(80.0, 100.0)])).unwrap();
        assert_eq!(s.count, 1);
        assert_eq!(s.average, Some(80.0));
        assert_eq!(s.max, Some(80.0));
        assert_eq!(s.min, Some(80.0));
        assert_eq!(s.full_total, 100.0);
    }

    #[test]
    fn summarize_multiple_students() {
        let s = summarize_scores(&pairs(&[(90.0, 100.0), (60.0, 100.0), (75.0, 100.0)])).unwrap();
        assert_eq!(s.count, 3);
        assert_eq!(s.average, Some(75.0));
        assert_eq!(s.max, Some(90.0));
        assert_eq!(s.min, Some(60.0));
    }

    #[test]
    fn pass_rate_uses_normalized_ratio() {
        let full = summarize_scores(&pairs(&[(6.0, 10.0), (5.9, 10.0)])).unwrap();
        assert_eq!(full.pass_rate, Some(0.5));

        let full100 = summarize_scores(&pairs(&[(60.0, 100.0), (59.0, 100.0)])).unwrap();
        assert_eq!(full100.pass_rate, Some(0.5));
    }

    #[test]
    fn exactly_sixty_percent_passes() {
        let s = summarize_scores(&pairs(&[(6.0, 10.0)])).unwrap();
        assert_eq!(s.pass_rate, Some(1.0));
    }

    #[test]
    fn mixed_full_score_uses_mode_and_flags() {
        let s = summarize_scores(&pairs(&[(90.0, 100.0), (9.0, 10.0), (80.0, 100.0)])).unwrap();
        assert_eq!(s.full_total, 100.0);
        assert!(s.mixed_full_score);
    }

    #[test]
    fn same_full_score_is_not_mixed() {
        let s = summarize_scores(&pairs(&[(90.0, 100.0), (80.0, 100.0)])).unwrap();
        assert!(!s.mixed_full_score);
    }

    #[test]
    fn mode_tie_prefers_larger_full_score() {
        let s = summarize_scores(&pairs(&[(90.0, 100.0), (9.0, 10.0)])).unwrap();
        assert_eq!(s.full_total, 100.0);
    }

    #[test]
    fn score_over_full_marks_number_invalid() {
        let s = summarize_scores(&pairs(&[(120.0, 100.0)])).unwrap();
        assert!(!s.number_valid);
    }

    #[test]
    fn negative_total_marks_number_invalid() {
        let s = summarize_scores(&pairs(&[(-1.0, 100.0)])).unwrap();
        assert!(!s.number_valid);
    }

    #[test]
    fn non_positive_full_marks_number_invalid() {
        let s = summarize_scores(&pairs(&[(0.0, 0.0)])).unwrap();
        assert!(!s.number_valid);
    }

    #[test]
    fn in_range_scores_are_valid() {
        let s = summarize_scores(&pairs(&[(0.0, 100.0), (100.0, 100.0)])).unwrap();
        assert!(s.number_valid);
    }

    /* ══════════════════════════════════════════════ 分箱直方图 */

    #[test]
    fn distribution_empty_returns_empty() {
        assert!(build_distribution(&[]).is_empty());
    }

    #[test]
    fn distribution_buckets_by_normalized_rate() {
        let d = build_distribution(&pairs(&[(9.0, 10.0), (10.0, 10.0)]));
        assert!(d.iter().any(|b| b.bucket.contains("90")));
        let first = d
            .iter()
            .find(|b| b.bucket.starts_with("0-"))
            .map(|b| b.count)
            .unwrap_or(0);
        assert_eq!(first, 0);
    }

    #[test]
    fn distribution_total_equals_input_count() {
        let students = pairs(&[(95.0, 100.0), (85.0, 100.0), (62.0, 100.0), (30.0, 100.0)]);
        let d = build_distribution(&students);
        let total: usize = d.iter().map(|b| b.count).sum();
        assert_eq!(total, 4);
    }

    #[test]
    fn distribution_full_marks_in_last_zero_in_first() {
        let d = build_distribution(&pairs(&[(100.0, 100.0), (0.0, 100.0)]));
        assert_eq!(d[0].count, 1);
        assert_eq!(d[d.len() - 1].count, 1);
        assert_eq!(d[0].bucket, "0~59%");
        assert_eq!(d[4].bucket, "90~100%");
    }

    #[test]
    fn distribution_keeps_empty_buckets_in_fixed_order() {
        let d = build_distribution(&pairs(&[(65.0, 100.0)]));
        assert!(d.len() >= 5);
        for i in 1..d.len() {
            assert_ne!(d[i].bucket, d[i - 1].bucket);
        }
        assert_eq!(d.iter().map(|b| b.count).collect::<Vec<_>>(), vec![0, 1, 0, 0, 0]);
    }

    #[test]
    fn distribution_excludes_non_positive_full_total() {
        let d = build_distribution(&pairs(&[(0.0, 0.0), (80.0, 100.0)]));
        let total: usize = d.iter().map(|b| b.count).sum();
        assert_eq!(total, 1);
    }

    /* ══════════════════════════════════════════════ 失分点聚合 */

    #[test]
    fn loss_ranking_empty_returns_empty() {
        assert!(build_loss_ranking(&[], None).is_empty());
    }

    #[test]
    fn loss_ranking_sorted_by_count_desc() {
        let details = vec![
            mk_detail(|d| d.missed_points = vec!["代入计算".into(), "单位".into()]),
            mk_detail(|d| d.missed_points = vec!["代入计算".into()]),
            mk_detail(|d| d.missed_points = vec!["代入计算".into(), "作图".into()]),
        ];
        let r = build_loss_ranking(&details, None);
        assert_eq!(r[0].point, "代入计算");
        assert_eq!(r[0].count, 3);
        assert_eq!(r[1].count, 1);
    }

    #[test]
    fn loss_ranking_dedups_within_one_detail() {
        let details = vec![mk_detail(|d| {
            d.missed_points = vec!["单位".into(), "单位".into(), "单位".into()]
        })];
        let r = build_loss_ranking(&details, None);
        assert_eq!(r[0].count, 1);
    }

    #[test]
    fn loss_ranking_ignores_blank_points() {
        let details = vec![mk_detail(|d| {
            d.missed_points = vec!["".into(), "  ".into(), "单位".into()]
        })];
        let r = build_loss_ranking(&details, None);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].point, "单位");
    }

    #[test]
    fn loss_ranking_ties_are_stable() {
        let a = build_loss_ranking(
            &[mk_detail(|d| d.missed_points = vec!["甲".into(), "乙".into()])],
            None,
        );
        let b = build_loss_ranking(
            &[mk_detail(|d| d.missed_points = vec!["乙".into(), "甲".into()])],
            None,
        );
        let keys = |rows: &[PointCount]| -> Vec<(String, usize)> {
            rows.iter()
                .map(|p| (p.point.clone(), p.count))
                .collect()
        };
        assert_eq!(keys(&a), keys(&b));
    }

    #[test]
    fn loss_ranking_long_tail_only_truncated_on_request() {
        let many: Vec<GradingDetail> = (0..30)
            .map(|i| mk_detail(|d| d.missed_points = vec![format!("点{}", i)]))
            .collect();
        assert_eq!(build_loss_ranking(&many, None).len(), 30);
        assert_eq!(build_loss_ranking(&many, Some(10)).len(), 10);
    }

    /* ══════════════════════════════════════════════ 分层统计 */

    #[test]
    fn stratified_empty_returns_empty() {
        assert!(stratified_by_type(&[], Some(&meta())).is_empty());
    }

    #[test]
    fn stratified_separates_types() {
        let rows = vec![
            mk_detail(|d| {
                d.question_id = "Q1".into();
                d.kind = QuestionType::Choice;
                d.score = 5.0;
                d.full_score = 5.0;
            }),
            mk_detail(|d| {
                d.question_id = "Q2".into();
                d.kind = QuestionType::Short;
                d.score = 5.0;
                d.full_score = 10.0;
            }),
        ];
        let s = stratified_by_type(&rows, Some(&meta()));
        let choice = s.iter().find(|x| x.kind == QuestionType::Choice).unwrap();
        let short = s.iter().find(|x| x.kind == QuestionType::Short).unwrap();
        assert_eq!(choice.avg_score_rate, Some(1.0));
        assert_eq!(short.avg_score_rate, Some(0.5));
    }

    #[test]
    fn stratified_only_includes_present_types() {
        let s = stratified_by_type(
            &[mk_detail(|d| {
                d.kind = QuestionType::Choice;
                d.question_id = "Q1".into();
            })],
            Some(&meta()),
        );
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].kind, QuestionType::Choice);
    }

    #[test]
    fn stratified_counts_samples() {
        let rows = vec![
            mk_detail(|d| {
                d.kind = QuestionType::Choice;
                d.question_id = "Q1".into();
            }),
            mk_detail(|d| {
                d.kind = QuestionType::Choice;
                d.question_id = "Q1".into();
            }),
            mk_detail(|d| {
                d.kind = QuestionType::Short;
                d.question_id = "Q2".into();
            }),
        ];
        let s = stratified_by_type(&rows, Some(&meta()));
        assert_eq!(
            s.iter().find(|x| x.kind == QuestionType::Choice).unwrap().count,
            2
        );
        assert_eq!(
            s.iter().find(|x| x.kind == QuestionType::Short).unwrap().count,
            1
        );
    }

    #[test]
    fn stratified_review_rate_per_type() {
        let rows = vec![
            mk_detail(|d| {
                d.kind = QuestionType::Choice;
                d.review_requested = true;
            }),
            mk_detail(|d| {
                d.kind = QuestionType::Choice;
                d.review_requested = false;
            }),
            mk_detail(|d| {
                d.kind = QuestionType::Short;
                d.review_requested = true;
            }),
        ];
        let s = stratified_by_type(&rows, Some(&meta()));
        assert_eq!(
            s.iter().find(|x| x.kind == QuestionType::Choice).unwrap().review_rate,
            0.5
        );
        assert_eq!(
            s.iter().find(|x| x.kind == QuestionType::Short).unwrap().review_rate,
            1.0
        );
    }

    #[test]
    fn stratified_non_positive_full_score_is_null_rate() {
        let rows = vec![mk_detail(|d| {
            d.kind = QuestionType::Choice;
            d.score = 0.0;
            d.full_score = 0.0;
        })];
        let s = stratified_by_type(&rows, Some(&meta()));
        assert_eq!(s[0].avg_score_rate, None);
    }

    #[test]
    fn stratified_never_merges_into_one_accuracy() {
        let rows = vec![
            mk_detail(|d| {
                d.kind = QuestionType::Choice;
                d.score = 5.0;
                d.full_score = 5.0;
            }),
            mk_detail(|d| {
                d.kind = QuestionType::Short;
                d.score = 5.0;
                d.full_score = 10.0;
            }),
        ];
        let s = stratified_by_type(&rows, Some(&meta()));
        assert_eq!(s.len(), 2);
    }

    /* ══════════════════════════════════════════════ 整体组装 */

    fn aggregate_input(results: Vec<StudentResult>) -> PaperReport {
        aggregate_with_now("P1", "第一次月考", &results, Some(&meta()), 1_700_000_000_000)
    }

    #[test]
    fn aggregate_empty_results_yields_null_stats_not_zero() {
        let r = aggregate_input(vec![]);
        assert_eq!(r.stats.count, 0);
        assert_eq!(r.stats.average, None);
        assert_eq!(r.stats.max, None);
        assert_eq!(r.stats.min, None);
        assert_eq!(r.stats.pass_rate, None);
        assert!(r.stats.distribution.is_empty());
        assert!(r.stats.number_valid);
        assert_eq!(r.stats.full_total, 0.0);
    }

    #[test]
    fn aggregate_fills_stats_with_results() {
        let r = aggregate_input(vec![
            mk_student("S1", "张三", None, None, None),
            mk_student("S2", "李四", None, None, None),
        ]);
        assert_eq!(r.stats.count, 2);
        assert!(r.stats.average.is_some());
        assert!(!r.stats.distribution.is_empty());
    }

    #[test]
    fn aggregate_includes_by_type_and_loss_ranking() {
        let r = aggregate_input(vec![
            mk_student("S1", "张三", None, None, None),
            mk_student("S2", "李四", None, None, None),
        ]);
        assert!(!r.stats.by_type.is_empty());
    }

    #[test]
    fn aggregate_collects_loss_points_from_details() {
        let r = aggregate_input(vec![
            mk_student(
                "S1",
                "张三",
                None,
                None,
                Some(vec![mk_detail(|d| d.missed_points = vec!["单位".into()])]),
            ),
            mk_student(
                "S2",
                "李四",
                None,
                None,
                Some(vec![mk_detail(|d| d.missed_points = vec!["单位".into()])]),
            ),
        ]);
        assert_eq!(r.stats.loss_ranking[0].point, "单位");
        assert_eq!(r.stats.loss_ranking[0].count, 2);
    }

    #[test]
    fn aggregate_carries_ids_and_generated_at() {
        let r = aggregate_input(vec![]);
        assert_eq!(r.paper_id, "P1");
        assert_eq!(r.paper_title, "第一次月考");
        assert_eq!(r.generated_at, 1_700_000_000_000);
    }

    #[test]
    fn aggregate_does_not_mutate_input() {
        let results = vec![mk_student("S1", "张三", None, None, None)];
        let before = serde_json::to_string(&results).unwrap();
        let _ = aggregate("P1", "T", &results, Some(&meta()));
        let after = serde_json::to_string(&results).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn aggregate_invalid_scores_still_show_average_but_flag_it() {
        let r = aggregate_input(vec![mk_student(
            "S1",
            "张三",
            Some(120.0),
            Some(100.0),
            None,
        )]);
        assert!(r.stats.average.is_some());
        assert!(!r.stats.number_valid);
    }

    #[test]
    fn aggregate_unknown_question_meta_still_stratifies_by_detail_type() {
        let r = aggregate_input(vec![mk_student(
            "S1",
            "张三",
            None,
            None,
            Some(vec![mk_detail(|d| {
                d.kind = QuestionType::Choice;
                d.question_id = "Q9".into();
            })]),
        )]);
        assert!(r.stats.by_type.iter().any(|x| x.kind == QuestionType::Choice));
    }

    #[test]
    fn aggregate_uses_wall_clock_now() {
        let before = now_ms();
        let r = aggregate("P1", "T", &[], None);
        let after = now_ms();
        assert!(r.generated_at >= before && r.generated_at <= after);
    }
}
