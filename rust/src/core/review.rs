//! 复核队列与人工修正 —— 纯逻辑（无网络、无 IO、无计时器）。
//!
//! 移植自 Electron 版 `src/main/ai/review.ts`，数据形状复用 `crate::model`：
//! `ReviewItem` / `ReviewStats` / `GradeResult` / `CorrectionRecord` /
//! `ReviewReason` / `ReviewStatus`。
//!
//! 设计原则与 TS 一致：
//!   * 进队列判定「只增不减」，任何一条理由都不被另一条抵消；
//!   * 只跑一次（没有 ensemble 信息）不能当「一致」处理，按 `insufficient` 要求复核；
//!   * `original` 永不改动，修正只追加进 `history`；没有实际变化不写 history；
//!   * 翻转评分点后只有知道各点分值才重算总分，不知道就不猜并明确警示；
//!   * `pending` 条目在队列压缩中永不被丢弃。

use crate::model::{
    now_ms, CorrectionRecord, GradeResult, ReviewItem, ReviewReason, ReviewStats, ReviewStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::HashMap;

/* --------------------------------------------------------- 常量与策略 */

/// 低于该置信度进队列。
pub const DEFAULT_REVIEW_CONFIDENCE: f64 = 0.75;
/// 极端分数（0 分/满分）且置信度低于此值时复核。
pub const DEFAULT_EXTREME_SCORE_MIN_CONFIDENCE: f64 = 0.9;
/// 已处理条目默认保留 7 天。
pub const DEFAULT_RETAIN_DECIDED_MS: i64 = 7 * 24 * 3600 * 1000;
/// 队列默认上限 2000 条。
pub const DEFAULT_MAX_QUEUE_ITEMS: usize = 2000;

/// 进队列策略（对应 TS `ReviewPolicy`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewPolicy {
    /// 低于该置信度进队列
    pub confidence_threshold: f64,
    /// 是否把 warnings 非空视为必须复核
    pub review_on_warnings: bool,
    /// 极端分数：置信度低于此值且分数为 0 分/满分时复核
    pub extreme_score_min_confidence: f64,
}

impl Default for ReviewPolicy {
    fn default() -> Self {
        DEFAULT_REVIEW_POLICY
    }
}

/// 默认策略：置信度阈值 0.75、warnings 必复核、极端分数置信度下限 0.9。
pub const DEFAULT_REVIEW_POLICY: ReviewPolicy = ReviewPolicy {
    confidence_threshold: DEFAULT_REVIEW_CONFIDENCE,
    review_on_warnings: true,
    extreme_score_min_confidence: DEFAULT_EXTREME_SCORE_MIN_CONFIDENCE,
};

/// 多次运行的分歧信号（对应 TS `ReviewSignals.disagreement`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReviewDisagreement {
    /// 多次一致
    #[default]
    None,
    /// 小幅分歧，本身不强制复核
    Minor,
    /// 明显分歧或严重矛盾（contradictory 归入此类）
    Major,
    /// 未做多次运行或信息不足（含没有 ensemble 信息）
    Insufficient,
}

/// 评分结果之外的复核信号（对应 TS `ReviewSignals`）。
///
/// `disagreement: None`（Rust 的 `Option::None`）表示「未设置该信号」，
/// 与 TS 中 `disagreement === undefined` 一致；要表达「已做过多次运行且一致」，
/// 用 `Some(ReviewDisagreement::None)`。`signals_from_result` 总会给出 `Some(..)`。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSignals {
    pub disagreement: Option<ReviewDisagreement>,
    pub poor_image: bool,
    pub objective_suspect: bool,
}

impl ReviewSignals {
    pub fn with_disagreement(disagreement: ReviewDisagreement) -> Self {
        Self {
            disagreement: Some(disagreement),
            ..Default::default()
        }
    }
}

/* --------------------------------------------------------- 进队列判定 */

/// 从评分结果本身推导信号（映射只留这一处，避免调用点各自映射错）。
///
/// 对应 TS `signalsFromResult(result)`（`extra` 为空）。
/// 没有 ensemble 信息 = 只跑了一次，按 `insufficient` 处理；
/// ensemble 的 `contradictory` 按 `major` 处置；其它 `agreement` 映射与 TS 完全一致
/// （包括 TS 中 `major` 等未知字符串落入 `insufficient` 分支的行为）。
pub fn signals_from_result(result: &GradeResult) -> ReviewSignals {
    signals_from_result_with(result, &ReviewSignals::default())
}

/// 对应 TS `signalsFromResult(result, extra)`：保留调用方传入的
/// `poor_image` / `objective_suspect`，`disagreement` 一律由结果推导覆盖。
pub fn signals_from_result_with(result: &GradeResult, extra: &ReviewSignals) -> ReviewSignals {
    let disagreement = match result.ensemble.as_ref().map(|e| e.agreement.as_str()) {
        Some("contradictory") => ReviewDisagreement::Major,
        Some("consistent") => ReviewDisagreement::None,
        Some("minor") => ReviewDisagreement::Minor,
        _ => ReviewDisagreement::Insufficient,
    };
    ReviewSignals {
        disagreement: Some(disagreement),
        poor_image: extra.poor_image,
        objective_suspect: extra.objective_suspect,
    }
}

/// 判定一份评分结果是否需要人工复核。返回理由列表，顺序稳定：
/// `low_confidence` → `output_warnings` → `ensemble_disagreement` →
/// `poor_image` → `objective_suspect` → `extreme_score` → `model_requested`。
pub fn review_reasons(
    result: &GradeResult,
    full_score: f64,
    signals: &ReviewSignals,
    policy: &ReviewPolicy,
) -> Vec<ReviewReason> {
    let mut reasons: Vec<ReviewReason> = Vec::new();

    if !result.confidence.is_finite() || result.confidence < policy.confidence_threshold {
        reasons.push(ReviewReason::LowConfidence);
    }

    if policy.review_on_warnings && !result.warnings.is_empty() {
        reasons.push(ReviewReason::OutputWarnings);
    }

    // insufficient 与 major 都要复核：没测过不等于测过且通过；模型自己不一致不能就这么用。
    if matches!(
        signals.disagreement,
        Some(ReviewDisagreement::Major) | Some(ReviewDisagreement::Insufficient)
    ) {
        reasons.push(ReviewReason::EnsembleDisagreement);
    }

    if signals.poor_image {
        reasons.push(ReviewReason::PoorImage);
    }
    if signals.objective_suspect {
        reasons.push(ReviewReason::ObjectiveSuspect);
    }

    // 极端分数本身不是问题，但「模型不太确定 + 极端分数」是典型高代价错误组合。
    let total = if full_score.is_finite() && full_score > 0.0 {
        full_score
    } else {
        0.0
    };
    if total > 0.0 {
        let ratio = result.score / total;
        let extreme = ratio <= 0.0 || ratio >= 1.0;
        let confident_enough =
            result.confidence.is_finite() && result.confidence >= policy.extreme_score_min_confidence;
        if extreme && !confident_enough {
            reasons.push(ReviewReason::ExtremeScore);
        }
    }

    // 模型自己要求复核 —— 尊重它，不给「被别的理由抵消」的机会。
    if result.review_requested {
        reasons.push(ReviewReason::ModelRequested);
    }

    reasons
}

/// `review_reasons` 非空即需复核（两个入口不给出一致性矛盾）。
pub fn needs_review(
    result: &GradeResult,
    full_score: f64,
    signals: &ReviewSignals,
    policy: &ReviewPolicy,
) -> bool {
    !review_reasons(result, full_score, signals, policy).is_empty()
}

/* --------------------------------------------------------- 队列操作 */

/// 入队参数（对应 TS `EnqueueOptions`）。
#[derive(Debug, Clone)]
pub struct EnqueueOptions {
    pub paper_id: String,
    pub question_no: String,
    pub subject: String,
    pub full_score: f64,
    pub signals: ReviewSignals,
    pub policy: ReviewPolicy,
    /// 缺省时用当前时间 `model::now_ms()`（对应 TS `Date.now()`）
    pub now: Option<i64>,
}

impl Default for EnqueueOptions {
    fn default() -> Self {
        Self {
            paper_id: String::new(),
            question_no: String::new(),
            subject: String::new(),
            full_score: 0.0,
            signals: ReviewSignals::default(),
            policy: DEFAULT_REVIEW_POLICY,
            now: None,
        }
    }
}

impl EnqueueOptions {
    pub fn new(
        paper_id: impl Into<String>,
        question_no: impl Into<String>,
        subject: impl Into<String>,
        full_score: f64,
    ) -> Self {
        Self {
            paper_id: paper_id.into(),
            question_no: question_no.into(),
            subject: subject.into(),
            full_score,
            ..Default::default()
        }
    }

    pub fn with_signals(mut self, signals: ReviewSignals) -> Self {
        self.signals = signals;
        self
    }

    pub fn with_policy(mut self, policy: ReviewPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_now(mut self, now: i64) -> Self {
        self.now = Some(now);
        self
    }
}

/// 稳定 id：同一份答卷的同一题只应有一条待复核项。
pub fn review_item_id(paper_id: &str, question_no: &str) -> String {
    format!("{}::{}", paper_id, question_no)
}

/// 入队判定 + 建条目；无需复核时返回 `None`。
pub fn enqueue_if_needed(result: &GradeResult, opts: &EnqueueOptions) -> Option<ReviewItem> {
    let policy = &opts.policy;
    let reasons = review_reasons(result, opts.full_score, &opts.signals, policy);
    if reasons.is_empty() {
        return None;
    }
    let now = opts.now.unwrap_or_else(now_ms);
    Some(ReviewItem {
        id: review_item_id(&opts.paper_id, &opts.question_no),
        paper_id: opts.paper_id.clone(),
        question_no: opts.question_no.clone(),
        subject: opts.subject.clone(),
        created_at: now,
        updated_at: now,
        original: result.clone(),
        effective: result.clone(),
        reasons,
        status: ReviewStatus::Pending,
        history: Vec::new(),
        note: None,
        full_score: opts.full_score,
    })
}

/// 并入队列（幂等，原地版 —— 对应固定 API）。
///
/// 把一条已经建好的条目按 `id` 并入 `queue`：
///   * 队列中没有同 id 条目 → 追加；
///   * 已有同 id 条目 → 不新建。用新条目的 `reasons` 与 `updated_at` 更新原因和时间，
///     若原条目已有 `history`（被人处理过）**保留原 `effective`**，否则采用新条目的
///     `effective`；原条目的 `original` / `history` / `status` / `created_at` 等保持不变。
pub fn merge_into_queue(queue: &mut Vec<ReviewItem>, item: ReviewItem) {
    match queue.iter().position(|x| x.id == item.id) {
        None => queue.push(item),
        Some(idx) => {
            let prev = queue[idx].clone();
            let merged = ReviewItem {
                effective: if prev.history.is_empty() {
                    item.effective
                } else {
                    prev.effective.clone()
                },
                reasons: item.reasons,
                updated_at: item.updated_at,
                ..prev
            };
            queue[idx] = merged;
        }
    }
}

/// `merge_result_into_queue` 的结果（对应 TS `mergeIntoQueue` 的返回形状）。
#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub queue: Vec<ReviewItem>,
    pub item: Option<ReviewItem>,
    pub added: bool,
}

/// 对应 TS `mergeIntoQueue(queue, result, opts)`：纯函数，返回新队列、合并后的条目、是否新增。
///
/// 若 `enqueue_if_needed` 返回 `None`，则返回 `queue` 的拷贝、`item: None`、`added: false`。
pub fn merge_result_into_queue(
    queue: &[ReviewItem],
    result: &GradeResult,
    opts: &EnqueueOptions,
) -> MergeOutcome {
    let Some(fresh) = enqueue_if_needed(result, opts) else {
        return MergeOutcome {
            queue: queue.to_vec(),
            item: None,
            added: false,
        };
    };
    let mut next = queue.to_vec();
    match next.iter().position(|x| x.id == fresh.id) {
        None => {
            next.push(fresh.clone());
            MergeOutcome {
                queue: next,
                item: Some(fresh),
                added: true,
            }
        }
        Some(idx) => {
            let prev = next[idx].clone();
            let merged = ReviewItem {
                effective: if prev.history.is_empty() {
                    fresh.effective.clone()
                } else {
                    prev.effective.clone()
                },
                reasons: fresh.reasons.clone(),
                updated_at: fresh.updated_at,
                ..prev
            };
            next[idx] = merged.clone();
            MergeOutcome {
                queue: next,
                item: Some(merged),
                added: false,
            }
        }
    }
}

/// `merge_result_into_queue` 的原地便捷版：判定并入队，返回合并后的条目（无需复核返回 `None`）。
pub fn merge_result_and_push(
    queue: &mut Vec<ReviewItem>,
    result: &GradeResult,
    opts: &EnqueueOptions,
) -> Option<ReviewItem> {
    let outcome = merge_result_into_queue(queue, result, opts);
    *queue = outcome.queue;
    outcome.item
}

/* --------------------------------------------------------- 人工修正 */

/// 一个评分点的分值（老师修正评分点时用它重算总分）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PointScore {
    /// 评分点文字，须与 `hit_points` / `missed_points` 里的条目一致
    pub point: String,
    pub score: f64,
}

/// 人工修正输入（对应 TS `CorrectionInput`）。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionInput {
    /// 直接改总分
    pub score: Option<f64>,
    /// 改为命中的评分点（文字须在 missed_points 里）
    pub mark_hit: Vec<String>,
    /// 改为未命中的评分点（文字须在 hit_points 里）
    pub mark_missed: Vec<String>,
    /// 各评分点分值；只有提供了它，翻转评分点时才会重算总分
    pub point_scores: Option<Vec<PointScore>>,
    pub note: Option<String>,
    pub by: Option<String>,
    /// 缺省用当前时间（毫秒）
    pub now: Option<i64>,
}

/// 人工修正结果（对应 TS `CorrectionOutcome`）。
#[derive(Debug, Clone)]
pub struct CorrectionOutcome {
    pub item: ReviewItem,
    /// 需要提醒人的事（总分未能重算、被夹紧等）——不能静默
    pub warnings: Vec<String>,
}

fn set_add(list: &mut Vec<String>, value: String) {
    if !list.iter().any(|x| x == &value) {
        list.push(value);
    }
}

fn set_remove(list: &mut Vec<String>, value: &str) -> bool {
    match list.iter().position(|x| x == value) {
        Some(pos) => {
            list.remove(pos);
            true
        }
        None => false,
    }
}

fn dedup_preserve_order(xs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for x in xs {
        set_add(&mut out, x.clone());
    }
    out
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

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

fn clamp_score(v: f64, full: f64, warnings: &mut Vec<String>) -> f64 {
    if full <= 0.0 {
        return v;
    }
    if v > full {
        warnings.push(format!(
            "分数 {} 超过满分 {}，已夹紧到满分。",
            js_num(v),
            js_num(full)
        ));
        return full;
    }
    if v < 0.0 {
        warnings.push(format!("分数 {} 为负，已夹紧到 0。", js_num(v)));
        return 0.0;
    }
    v
}

/// 应用人工修正（纯函数版，对应 TS `applyManualCorrection(item, input)`，不修改 `item`）。
///
/// 关键规则：
///   1. 翻转评分点后，只有知道各点分值才重算总分；否则保留原分数并警示；
///      因为缺少分值而未能重算时，手填的 `score` 优先生效；
///   2. 总分夹紧到 `[0, full_score]`，夹紧时给出警示；
///   3. `original` 永不改动，修正写进 `history`（append-only）；
///   4. 没有实际改动就不写 history（返回的 `item` 与输入等价）。
pub fn apply_manual_correction_pure(item: &ReviewItem, input: &CorrectionInput) -> CorrectionOutcome {
    let mut warnings: Vec<String> = Vec::new();
    let now = input.now.unwrap_or_else(now_ms);
    let full = if item.full_score.is_finite() && item.full_score > 0.0 {
        item.full_score
    } else {
        0.0
    };

    let before = &item.effective;
    let mut hit = dedup_preserve_order(&before.hit_points);
    let mut missed = dedup_preserve_order(&before.missed_points);
    let mut actually_marked_hit: Vec<String> = Vec::new();
    let mut actually_marked_missed: Vec<String> = Vec::new();

    for p in &input.mark_hit {
        if set_remove(&mut missed, p) {
            set_add(&mut hit, p.clone());
            actually_marked_hit.push(p.clone());
        } else if !hit.iter().any(|x| x == p) {
            warnings.push(format!("评分点「{}」不在该题的评分点里，已忽略。", p));
        }
    }
    for p in &input.mark_missed {
        if set_remove(&mut hit, p) {
            set_add(&mut missed, p.clone());
            actually_marked_missed.push(p.clone());
        } else if !missed.iter().any(|x| x == p) {
            warnings.push(format!("评分点「{}」不在该题的评分点里，已忽略。", p));
        }
    }

    let points_changed = !actually_marked_hit.is_empty() || !actually_marked_missed.is_empty();

    // 总分计算。顺序与 TS 完全一致：
    //   翻转评分点且给出了各点分值 → 全部命中点都有分值才重算（并夹紧），否则保留原分；
    //   未能重算时若有手填 score 则手填优先（非法数字警示忽略）；
    //   未翻转评分点则只认手填 score；非法数字警示忽略。
    let next_score: f64 = if points_changed {
        let table: Option<HashMap<&str, f64>> = match &input.point_scores {
            Some(ps) if !ps.is_empty() => {
                let mut m = HashMap::new();
                for x in ps {
                    m.insert(x.point.as_str(), x.score);
                }
                Some(m)
            }
            _ => None,
        };
        let mut recomputed: Option<f64> = None;
        match table.as_ref() {
            Some(m) => {
                // 一次查找、一处处理缺失：命中的评分点有任何缺分值就不猜。
                let mut sum = 0.0;
                let mut unknown: Vec<String> = Vec::new();
                for p in &hit {
                    match m.get(p.as_str()) {
                        Some(v) => sum += *v,
                        None => unknown.push(p.clone()),
                    }
                }
                if !unknown.is_empty() {
                    warnings.push(format!(
                        "无法重算总分：评分点「{}」缺少分值定义，分数保持 {} 不变，请直接手填总分。",
                        unknown.join("、"),
                        js_num(before.score)
                    ));
                } else {
                    let rounded = js_round(sum * 100.0) / 100.0;
                    recomputed = Some(clamp_score(rounded, full, &mut warnings));
                }
            }
            None => {
                warnings.push(format!(
                    "已更新评分点判定，但未提供各点分值，无法自动重算总分——总分仍是 {}，请确认是否需要手填。",
                    js_num(before.score)
                ));
            }
        }
        match recomputed {
            Some(v) => v,
            // 评分点变了但总分未能重算时，手填的 score 优先生效（老师可能就是想手填）。
            None => match input.score {
                Some(s) if s.is_finite() => clamp_score(s, full, &mut warnings),
                Some(_) => {
                    warnings.push("修正分数不是有效数字，已忽略。".to_string());
                    before.score
                }
                None => before.score,
            },
        }
    } else {
        match input.score {
            Some(s) if s.is_finite() => clamp_score(s, full, &mut warnings),
            Some(_) => {
                warnings.push("修正分数不是有效数字，已忽略。".to_string());
                before.score
            }
            None => before.score,
        }
    };

    let changed = next_score != before.score || points_changed;
    if !changed {
        return CorrectionOutcome {
            item: item.clone(),
            warnings,
        };
    }

    let record = CorrectionRecord {
        at: now,
        by: input.by.clone().unwrap_or_default(),
        from_score: before.score,
        to_score: next_score,
        marked_hit: actually_marked_hit,
        marked_missed: actually_marked_missed,
        note: input.note.clone().unwrap_or_default(),
    };

    let mut next_effective = before.clone();
    next_effective.score = next_score;
    next_effective.hit_points = hit;
    next_effective.missed_points = missed;
    // 人工处理过之后模型那套置信度不再有意义；不能填 1.0（那是伪造），
    // 用 reviewRequested:false + status:corrected 表达「已由人处理」。
    next_effective.review_requested = false;

    let mut next_item = item.clone();
    next_item.effective = next_effective;
    next_item.status = ReviewStatus::Corrected;
    next_item.history.push(record);
    next_item.updated_at = now;
    if let Some(note) = &input.note {
        if !note.is_empty() {
            next_item.note = Some(note.clone());
        }
    }
    CorrectionOutcome {
        item: next_item,
        warnings,
    }
}

/// 应用人工修正（原地版 —— 对应固定 API）：结果写回 `item`，同时返回结果与警示。
///
/// 等价于 `let out = apply_manual_correction_pure(item, input); *item = out.item.clone(); out`。
/// 无实际变化时 `item` 内容与原来一致。
pub fn apply_manual_correction(item: &mut ReviewItem, input: &CorrectionInput) -> CorrectionOutcome {
    let out = apply_manual_correction_pure(item, input);
    *item = out.item.clone();
    out
}

/// 不改分数，只标记处理状态（确认模型没错 / 排除该题）。
///
/// 固定 API：只接受 `ReviewStatus::Confirmed` 或 `ReviewStatus::Excluded`，
/// 其它状态返回 `Err`（对应 TS 的类型约束）。时间取当前时间。
pub fn apply_manual_verdict(
    item: &mut ReviewItem,
    status: ReviewStatus,
    note: Option<&str>,
    by: Option<&str>,
) -> Result<(), String> {
    apply_manual_verdict_at(item, status, note, by, now_ms())
}

/// 同 [`apply_manual_verdict`]，但显式指定时间戳（对应 TS 的 `input.now`）。
pub fn apply_manual_verdict_at(
    item: &mut ReviewItem,
    status: ReviewStatus,
    note: Option<&str>,
    by: Option<&str>,
    now: i64,
) -> Result<(), String> {
    let default_note = match status {
        ReviewStatus::Confirmed => "人工确认模型结果正确",
        ReviewStatus::Excluded => "人工判定该题不参与评分",
        other => {
            return Err(format!(
                "人工判定只接受 confirmed 或 excluded，收到 {:?}",
                other
            ))
        }
    };
    let record = CorrectionRecord {
        at: now,
        by: by.unwrap_or("").to_string(),
        from_score: item.effective.score,
        to_score: item.effective.score,
        marked_hit: Vec::new(),
        marked_missed: Vec::new(),
        note: note.unwrap_or(default_note).to_string(),
    };
    item.status = status;
    item.history.push(record);
    item.updated_at = now;
    if let Some(n) = note {
        if !n.is_empty() {
            item.note = Some(n.to_string());
        }
    }
    Ok(())
}

/* --------------------------------------------------------- 汇总 */

/// 队列统计的别名（真实定义在 `model::ReviewStats`）。
pub type QueueStats = ReviewStats;

/// 队列统计。
///
/// `correction_rate` 是模型质量的直接信号：人工复核后有多大比例真的改分了。
/// `corrected + confirmed == 0` 时为 `None`（不是 0：「没测过」≠「测过且通过」）。
/// `net_score_delta` 为所有条目 `effective.score - original.score` 之和，四舍五入到两位小数。
pub fn queue_stats(items: &[ReviewItem]) -> ReviewStats {
    let by = |s: ReviewStatus| items.iter().filter(|x| x.status == s).count();
    let corrected = by(ReviewStatus::Corrected);
    let confirmed = by(ReviewStatus::Confirmed);
    let decided = corrected + confirmed;
    let delta: f64 = items
        .iter()
        .map(|x| x.effective.score - x.original.score)
        .sum();
    ReviewStats {
        total: items.len(),
        pending: by(ReviewStatus::Pending),
        corrected,
        confirmed,
        excluded: by(ReviewStatus::Excluded),
        correction_rate: if decided == 0 {
            None
        } else {
            Some(corrected as f64 / decided as f64)
        },
        net_score_delta: js_round(delta * 100.0) / 100.0,
    }
}

/// 队列排序：最需要人先看的排前面（不修改输入）。
///
/// 依据依次比较：待处理优先 → 理由更多优先 → 原始置信度更低优先 → 更早入队优先。
pub fn sort_queue(items: &[ReviewItem]) -> Vec<ReviewItem> {
    let rank = |s: ReviewStatus| if s == ReviewStatus::Pending { 0u8 } else { 1u8 };
    let mut out = items.to_vec();
    out.sort_by(|a, b| {
        rank(a.status)
            .cmp(&rank(b.status))
            .then_with(|| b.reasons.len().cmp(&a.reasons.len()))
            .then_with(|| {
                a.original
                    .confidence
                    .partial_cmp(&b.original.confidence)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.created_at.cmp(&b.created_at))
    });
    out
}

/// 理由的中文说明表（与 TS `REASON_TEXT` 对应；界面不应自己拼文案）。
pub const REASON_TEXTS: [(ReviewReason, &str); 7] = [
    (ReviewReason::LowConfidence, "模型置信度低于阈值"),
    (
        ReviewReason::OutputWarnings,
        "模型输出不合规范，已被程序修正",
    ),
    (
        ReviewReason::EnsembleDisagreement,
        "多次运行结果分歧，或未做多次运行",
    ),
    (ReviewReason::PoorImage, "图片质量差，识别不可靠"),
    (ReviewReason::ObjectiveSuspect, "客观题判定可疑"),
    (
        ReviewReason::ExtremeScore,
        "分数处于极端值（0 分或满分）且置信度不高",
    ),
    (ReviewReason::ModelRequested, "模型主动要求人工复核"),
];

/// 单个理由的中文说明（对应 TS `REASON_TEXT[r]`）。
pub fn reason_text(reason: ReviewReason) -> &'static str {
    match reason {
        ReviewReason::LowConfidence => "模型置信度低于阈值",
        ReviewReason::OutputWarnings => "模型输出不合规范，已被程序修正",
        ReviewReason::EnsembleDisagreement => "多次运行结果分歧，或未做多次运行",
        ReviewReason::PoorImage => "图片质量差，识别不可靠",
        ReviewReason::ObjectiveSuspect => "客观题判定可疑",
        ReviewReason::ExtremeScore => "分数处于极端值（0 分或满分）且置信度不高",
        ReviewReason::ModelRequested => "模型主动要求人工复核",
    }
}

/// 把理由列表翻译成中文说明（顺序与输入一致）。
pub fn explain_reasons(reasons: &[ReviewReason]) -> Vec<String> {
    reasons
        .iter()
        .map(|r| reason_text(*r).to_string())
        .collect()
}

/* --------------------------------------------------------- 持久化校验 */

/// 判断一条从磁盘读回的 JSON 值是否是结构可用的复核条目（对应 TS `isValidReviewItem`）。
///
/// 要求：对象；`id` 非空字符串；`status` 是四种合法状态之一；`reasons` / `history`
/// 是数组；`original.score`、`effective.score`、`fullScore` 是有限数字；
/// `questionNo` 是字符串。
pub fn is_valid_review_item(x: &Value) -> bool {
    let Some(obj) = x.as_object() else {
        return false;
    };
    let num = |v: Option<&Value>| {
        v.and_then(|n| n.as_f64())
            .map(|n| n.is_finite())
            .unwrap_or(false)
    };
    let score_num = |key: &str| {
        obj.get(key)
            .and_then(|o| o.get("score"))
            .and_then(|s| s.as_f64())
            .map(|n| n.is_finite())
            .unwrap_or(false)
    };
    let id_ok = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let status_ok = obj
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| matches!(s, "pending" | "corrected" | "confirmed" | "excluded"))
        .unwrap_or(false);
    let reasons_ok = obj.get("reasons").map(|v| v.is_array()).unwrap_or(false);
    let history_ok = obj.get("history").map(|v| v.is_array()).unwrap_or(false);
    let question_no_ok = obj
        .get("questionNo")
        .map(|v| v.is_string())
        .unwrap_or(false);
    id_ok
        && status_ok
        && reasons_ok
        && history_ok
        && score_num("original")
        && score_num("effective")
        && num(obj.get("fullScore"))
        && question_no_ok
}

/// `partition_queue` 的结果（对应 TS `{ items, invalid }`）。
#[derive(Debug, Clone, Default)]
pub struct PartitionedQueue {
    pub items: Vec<ReviewItem>,
    pub invalid: usize,
}

/// 分离出可用条目与被丢弃的坏条目数（读取路径统一走它，不静默丢弃）。
pub fn partition_queue(raw: &[Value]) -> PartitionedQueue {
    let mut out = PartitionedQueue::default();
    for x in raw {
        if is_valid_review_item(x) {
            match serde_json::from_value::<ReviewItem>(x.clone()) {
                Ok(item) => out.items.push(item),
                Err(_) => out.invalid += 1,
            }
        } else {
            out.invalid += 1;
        }
    }
    out
}

/// 判断一条类型化条目是否结构可用（Rust 便捷版：核心校验与 `is_valid_review_item` 对齐）。
pub fn is_valid_review_item_typed(item: &ReviewItem) -> bool {
    !item.id.is_empty()
        && item.original.score.is_finite()
        && item.effective.score.is_finite()
        && item.full_score.is_finite()
}

/* --------------------------------------------------------- 队列清理 */

/// 队列压缩选项（对应 TS `CompactOptions`）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompactOptions {
    /// 已处理条目保留多久（毫秒）。默认 7 天
    pub retain_decided_ms: Option<i64>,
    /// 上限：超过时优先丢弃最旧的已处理条目。默认 2000 条
    pub max_items: Option<usize>,
    /// 缺省用当前时间（毫秒）
    pub now: Option<i64>,
}

/// `compact_queue` 的结果（对应 TS `{ queue, dropped }`）。
#[derive(Debug, Clone)]
pub struct CompactedQueue {
    pub queue: Vec<ReviewItem>,
    pub dropped: usize,
}

/// 压缩队列，防止无限增长（不修改输入）。
///
/// 清理规则（顺序即优先级）：
///   1. 待处理（pending）条目永不被清理，哪怕因此超出上限；
///   2. 已处理条目按 `updated_at` 保留 `retain_decided_ms`（严格小于才保留，
///      所以 `retain_decided_ms: 0` 丢掉全部已处理条目）；
///   3. 若仍超过 `max_items`，从最旧的已处理条目开始丢，直到不超。
/// 输出顺序：pending（保持输入相对顺序）在前，其后是按 `updated_at` 降序的已处理条目。
pub fn compact_queue(items: &[ReviewItem], opts: &CompactOptions) -> CompactedQueue {
    let now = opts.now.unwrap_or_else(now_ms);
    let retain = opts.retain_decided_ms.unwrap_or(DEFAULT_RETAIN_DECIDED_MS);
    let max = opts.max_items.unwrap_or(DEFAULT_MAX_QUEUE_ITEMS);

    let pending: Vec<ReviewItem> = items
        .iter()
        .filter(|x| x.status == ReviewStatus::Pending)
        .cloned()
        .collect();
    let mut settled: Vec<ReviewItem> = items
        .iter()
        .filter(|x| x.status != ReviewStatus::Pending)
        .filter(|x| now.saturating_sub(x.updated_at) < retain)
        .cloned()
        .collect();
    // 越新的排前面（与「最该先看的在前面」一致）；sort_by 稳定。
    settled.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let mut kept: Vec<ReviewItem> = pending
        .iter()
        .cloned()
        .chain(settled.iter().cloned())
        .collect();
    let mut dropped = items.len() - kept.len();

    if kept.len() > max {
        // 只从已处理的尾部丢 —— pending 永远保留（哪怕因此超出上限）。
        let budget = max.saturating_sub(pending.len());
        let kept_settled: Vec<ReviewItem> = settled.into_iter().take(budget).collect();
        let before = kept.len();
        kept = pending.iter().cloned().chain(kept_settled).collect();
        dropped += before - kept.len();
    }

    CompactedQueue {
        queue: kept,
        dropped,
    }
}

/* ============================================================ 测试 */

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /* ---------------------------------------------------- 测试辅助 */

    /// 造一份形态真实的 GradeResult（对应 TS `mkResult`）。
    fn mk_result() -> GradeResult {
        GradeResult {
            score: 5.0,
            comment: "步骤基本完整".to_string(),
            hit_points: vec!["列方程".to_string()],
            missed_points: vec!["单位".to_string()],
            confidence: 0.9,
            review_requested: false,
            warnings: Vec::new(),
            prompt_version: "v1".to_string(),
            prompt_hash: "abc".to_string(),
            ..Default::default()
        }
    }

    fn mk_ensemble(agreement: &str) -> crate::model::EnsembleSummary {
        crate::model::EnsembleSummary {
            runs: 3,
            scores: vec![5.0, 5.0, 6.0],
            disagreement: if agreement == "consistent" { 0.0 } else { 0.3 },
            agreement: agreement.to_string(),
            common_misses: Vec::new(),
            contradictory_points: Vec::new(),
        }
    }

    fn base_opts() -> EnqueueOptions {
        EnqueueOptions::new("P1", "17", "数学", 6.0)
    }

    fn s(v: &str) -> String {
        v.to_string()
    }

    fn same(a: &GradeResult, b: &GradeResult) -> bool {
        serde_json::to_value(a).unwrap() == serde_json::to_value(b).unwrap()
    }

    fn item_json(item: &ReviewItem) -> Value {
        serde_json::to_value(item).unwrap()
    }

    /// 用默认 policy 调用 review_reasons 的简写。
    fn reasons(result: &GradeResult, full: f64, signals: &ReviewSignals) -> Vec<ReviewReason> {
        review_reasons(result, full, signals, &DEFAULT_REVIEW_POLICY)
    }

    fn none_sig() -> ReviewSignals {
        ReviewSignals::with_disagreement(ReviewDisagreement::None)
    }

    fn mk_stat(status: ReviewStatus, delta: f64, conf: f64) -> ReviewItem {
        let r = GradeResult {
            confidence: conf,
            ..mk_result()
        };
        let mut it = enqueue_if_needed(&r, &base_opts().with_now(1)).expect("needs review");
        it.status = status;
        it.effective.score += delta;
        it
    }

    fn mk_sort(
        id: &str,
        status: ReviewStatus,
        conf: f64,
        reason_count: usize,
        created_at: i64,
    ) -> ReviewItem {
        let r = GradeResult {
            confidence: conf,
            ..mk_result()
        };
        ReviewItem {
            id: s(id),
            paper_id: s("P"),
            question_no: s(id),
            subject: s("数学"),
            created_at,
            updated_at: created_at,
            original: r.clone(),
            effective: r,
            reasons: vec![ReviewReason::LowConfidence; reason_count],
            status,
            history: Vec::new(),
            note: None,
            full_score: 6.0,
        }
    }

    fn mk_compact(id: &str, status: ReviewStatus, updated_at: i64) -> ReviewItem {
        let r = GradeResult {
            confidence: 0.5,
            ..mk_result()
        };
        ReviewItem {
            id: s(id),
            paper_id: s("P"),
            question_no: s(id),
            subject: s("数学"),
            created_at: 1,
            updated_at,
            original: r.clone(),
            effective: r,
            reasons: vec![ReviewReason::LowConfidence],
            status,
            history: Vec::new(),
            note: None,
            full_score: 6.0,
        }
    }

    fn verdict_at(
        mut item: ReviewItem,
        status: ReviewStatus,
        note: Option<&str>,
        by: Option<&str>,
        now: i64,
    ) -> ReviewItem {
        apply_manual_verdict_at(&mut item, status, note, by, now).expect("verdict should succeed");
        item
    }

    fn with_field(base: &Value, key: &str, value: Value) -> Value {
        let mut v = base.clone();
        v.as_object_mut().unwrap().insert(s(key), value);
        v
    }

    /* -------------------------- reviewReasons —— 进队列判定 (16) */

    #[test]
    fn no_problem_means_no_review() {
        let r = GradeResult {
            score: 5.0,
            confidence: 0.95,
            ..mk_result()
        };
        assert_eq!(reasons(&r, 6.0, &none_sig()), Vec::<ReviewReason>::new());
        assert!(!needs_review(&r, 6.0, &none_sig(), &DEFAULT_REVIEW_POLICY));
    }

    #[test]
    fn confidence_below_threshold_is_low_confidence() {
        let r = GradeResult {
            confidence: 0.6,
            ..mk_result()
        };
        assert!(reasons(&r, 6.0, &none_sig()).contains(&ReviewReason::LowConfidence));
    }

    #[test]
    fn confidence_equal_to_threshold_is_not_low() {
        let r = GradeResult {
            confidence: DEFAULT_REVIEW_POLICY.confidence_threshold,
            ..mk_result()
        };
        assert!(!reasons(&r, 6.0, &none_sig()).contains(&ReviewReason::LowConfidence));
    }

    #[test]
    fn non_empty_warnings_always_require_review_even_with_high_confidence() {
        let r = GradeResult {
            confidence: 0.99,
            warnings: vec![s("score 字段是字符串，已转换")],
            ..mk_result()
        };
        assert!(reasons(&r, 6.0, &none_sig()).contains(&ReviewReason::OutputWarnings));
    }

    #[test]
    fn single_run_without_ensemble_requires_review() {
        let r = GradeResult {
            confidence: 0.99,
            ..mk_result()
        };
        let sig = signals_from_result(&r);
        assert_eq!(sig.disagreement, Some(ReviewDisagreement::Insufficient));
        assert!(reasons(&r, 6.0, &sig).contains(&ReviewReason::EnsembleDisagreement));
    }

    #[test]
    fn contradictory_maps_to_major_and_requires_review() {
        let r = GradeResult {
            confidence: 0.99,
            ensemble: Some(mk_ensemble("contradictory")),
            ..mk_result()
        };
        let sig = signals_from_result(&r);
        assert_eq!(sig.disagreement, Some(ReviewDisagreement::Major));
        assert!(reasons(&r, 6.0, &sig).contains(&ReviewReason::EnsembleDisagreement));
    }

    #[test]
    fn consistent_and_high_confidence_needs_no_review() {
        let r = GradeResult {
            confidence: 0.95,
            ensemble: Some(mk_ensemble("consistent")),
            ..mk_result()
        };
        assert_eq!(reasons(&r, 6.0, &signals_from_result(&r)), Vec::<ReviewReason>::new());
    }

    #[test]
    fn minor_disagreement_alone_does_not_force_review() {
        let r = GradeResult {
            confidence: 0.95,
            ensemble: Some(mk_ensemble("minor")),
            ..mk_result()
        };
        assert!(!reasons(&r, 6.0, &signals_from_result(&r))
            .contains(&ReviewReason::EnsembleDisagreement));
    }

    #[test]
    fn poor_image_and_objective_suspect_produce_reasons() {
        let r = GradeResult {
            confidence: 0.95,
            ..mk_result()
        };
        let rs = reasons(
            &r,
            6.0,
            &ReviewSignals {
                disagreement: Some(ReviewDisagreement::None),
                poor_image: true,
                objective_suspect: true,
            },
        );
        assert!(rs.contains(&ReviewReason::PoorImage));
        assert!(rs.contains(&ReviewReason::ObjectiveSuspect));
    }

    #[test]
    fn extreme_score_with_not_high_enough_confidence_requires_review() {
        let zero_low = reasons(
            &GradeResult {
                score: 0.0,
                confidence: 0.8,
                ..mk_result()
            },
            6.0,
            &none_sig(),
        );
        assert!(zero_low.contains(&ReviewReason::ExtremeScore));

        let zero_high = reasons(
            &GradeResult {
                score: 0.0,
                confidence: 0.95,
                ..mk_result()
            },
            6.0,
            &none_sig(),
        );
        assert!(!zero_high.contains(&ReviewReason::ExtremeScore));

        let full_high = reasons(
            &GradeResult {
                score: 6.0,
                confidence: 0.95,
                ..mk_result()
            },
            6.0,
            &none_sig(),
        );
        assert!(!full_high.contains(&ReviewReason::ExtremeScore));
    }

    #[test]
    fn zero_or_invalid_full_score_skips_extreme_check() {
        let r0 = GradeResult {
            score: 0.0,
            confidence: 0.5,
            ..mk_result()
        };
        assert!(!reasons(&r0, 0.0, &none_sig()).contains(&ReviewReason::ExtremeScore));
        assert!(!reasons(&r0, f64::NAN, &none_sig()).contains(&ReviewReason::ExtremeScore));
    }

    #[test]
    fn model_requested_is_never_cancelled_by_other_reasons() {
        let r = GradeResult {
            confidence: 0.99,
            review_requested: true,
            ..mk_result()
        };
        assert!(reasons(&r, 6.0, &none_sig()).contains(&ReviewReason::ModelRequested));
    }

    #[test]
    fn multiple_reasons_are_all_kept_add_only() {
        let r = GradeResult {
            score: 0.0,
            confidence: 0.4,
            warnings: vec![s("x")],
            review_requested: true,
            ..mk_result()
        };
        let rs = reasons(
            &r,
            6.0,
            &ReviewSignals {
                disagreement: Some(ReviewDisagreement::Major),
                poor_image: true,
                objective_suspect: false,
            },
        );
        assert_eq!(rs.len(), 6);
        for want in [
            ReviewReason::LowConfidence,
            ReviewReason::OutputWarnings,
            ReviewReason::EnsembleDisagreement,
            ReviewReason::PoorImage,
            ReviewReason::ExtremeScore,
            ReviewReason::ModelRequested,
        ] {
            assert!(rs.contains(&want), "missing {want:?}");
        }
        // 顺序稳定
        assert_eq!(
            rs,
            vec![
                ReviewReason::LowConfidence,
                ReviewReason::OutputWarnings,
                ReviewReason::EnsembleDisagreement,
                ReviewReason::PoorImage,
                ReviewReason::ExtremeScore,
                ReviewReason::ModelRequested,
            ]
        );
    }

    #[test]
    fn nan_confidence_is_treated_as_low_confidence() {
        let r = GradeResult {
            confidence: f64::NAN,
            ..mk_result()
        };
        assert!(reasons(&r, 6.0, &none_sig()).contains(&ReviewReason::LowConfidence));
    }

    #[test]
    fn policy_override_can_disable_warnings_review() {
        let r = GradeResult {
            confidence: 0.95,
            warnings: vec![s("x")],
            ..mk_result()
        };
        let policy = ReviewPolicy {
            review_on_warnings: false,
            ..DEFAULT_REVIEW_POLICY
        };
        let rs = review_reasons(&r, 6.0, &none_sig(), &policy);
        assert_eq!(rs, Vec::<ReviewReason>::new());
    }

    #[test]
    fn reason_texts_cover_every_reason() {
        let all = ReviewSignals {
            disagreement: Some(ReviewDisagreement::Major),
            poor_image: true,
            objective_suspect: true,
        };
        let r = GradeResult {
            score: 0.0,
            confidence: 0.1,
            warnings: vec![s("w")],
            review_requested: true,
            ..mk_result()
        };
        let rs = reasons(&r, 6.0, &all);
        let text = explain_reasons(&rs);
        assert_eq!(text.len(), rs.len());
        for t in &text {
            assert!(!t.is_empty());
        }
        for reason in &rs {
            assert!(!reason_text(*reason).is_empty());
            assert!(REASON_TEXTS.iter().any(|(k, v)| k == reason && !v.is_empty()));
        }
    }

    /* --------------------------- enqueueIfNeeded / mergeIntoQueue (6) */

    #[test]
    fn enqueue_returns_none_when_no_review_needed() {
        let r = GradeResult {
            confidence: 0.95,
            ..mk_result()
        };
        let opts = base_opts().with_signals(none_sig());
        assert!(enqueue_if_needed(&r, &opts).is_none());
    }

    #[test]
    fn enqueue_builds_pending_item() {
        let r = GradeResult {
            confidence: 0.5,
            ..mk_result()
        };
        let item = enqueue_if_needed(&r, &base_opts().with_now(1000)).expect("needs review");
        assert_eq!(item.status, ReviewStatus::Pending);
        assert_eq!(item.created_at, 1000);
        assert_eq!(item.original.score, 5.0);
        assert!(same(&item.effective, &item.original));
        assert!(item.history.is_empty());
        assert_eq!(item.full_score, 6.0);
        assert_eq!(item.id, review_item_id("P1", "17"));
        assert_eq!(item.id, "P1::17");
    }

    #[test]
    fn repeated_enqueue_is_idempotent() {
        let r = GradeResult {
            confidence: 0.5,
            ..mk_result()
        };
        let a = merge_result_into_queue(&[], &r, &base_opts().with_now(1000));
        assert!(a.added);
        let b = merge_result_into_queue(&a.queue, &r, &base_opts().with_now(2000));
        assert!(!b.added);
        assert_eq!(b.queue.len(), 1);
        assert_eq!(b.queue[0].updated_at, 2000);
        assert_eq!(b.item.as_ref().unwrap().updated_at, 2000);
    }

    #[test]
    fn reenqueue_keeps_manual_result_but_updates_reasons() {
        let r1 = GradeResult {
            confidence: 0.5,
            ..mk_result()
        };
        let a = merge_result_into_queue(&[], &r1, &base_opts().with_now(1000));
        // 人工把它改对
        let fixed = apply_manual_correction(
            &mut a.queue[0].clone(),
            &CorrectionInput {
                score: Some(6.0),
                note: Some(s("学生其实对了")),
                now: Some(1500),
                ..Default::default()
            },
        )
        .item;
        // 模型重跑后仍然是低置信度
        let r2 = GradeResult {
            confidence: 0.55,
            warnings: vec![s("新问题")],
            ..mk_result()
        };
        let b = merge_result_into_queue(&[fixed], &r2, &base_opts().with_now(2000));
        let item = b.item.expect("merged item");
        assert_eq!(item.effective.score, 6.0);
        assert_eq!(item.status, ReviewStatus::Corrected);
        assert_eq!(item.history.len(), 1);
        assert!(item.reasons.contains(&ReviewReason::OutputWarnings));
    }

    #[test]
    fn reenqueue_updates_effective_for_untouched_item() {
        let r1 = GradeResult {
            confidence: 0.5,
            score: 5.0,
            ..mk_result()
        };
        let a = merge_result_into_queue(&[], &r1, &base_opts().with_now(1000));
        let r2 = GradeResult {
            confidence: 0.5,
            score: 4.0,
            ..mk_result()
        };
        let b = merge_result_into_queue(&a.queue, &r2, &base_opts().with_now(2000));
        let item = b.item.expect("merged item");
        assert_eq!(item.effective.score, 4.0);
        assert_eq!(item.original.score, 5.0);
    }

    #[test]
    fn merge_into_queue_does_not_modify_input_array() {
        let original: Vec<ReviewItem> = Vec::new();
        let _ = merge_result_into_queue(
            &original,
            &GradeResult {
                confidence: 0.5,
                ..mk_result()
            },
            &base_opts(),
        );
        assert!(original.is_empty());
    }

    #[test]
    fn fixed_api_merge_into_queue_appends_and_merges_by_id() {
        let r = GradeResult {
            confidence: 0.5,
            ..mk_result()
        };
        let mut queue: Vec<ReviewItem> = Vec::new();
        let first = enqueue_if_needed(&r, &base_opts().with_now(1000)).unwrap();
        merge_into_queue(&mut queue, first);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].updated_at, 1000);

        // 同 id 的新条目：未处理过 → effective 更新，reasons 更新，original 不变
        let r2 = GradeResult {
            confidence: 0.5,
            score: 4.0,
            warnings: vec![s("新警告")],
            ..mk_result()
        };
        let fresh = enqueue_if_needed(&r2, &base_opts().with_now(2000)).unwrap();
        merge_into_queue(&mut queue, fresh);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].updated_at, 2000);
        assert_eq!(queue[0].effective.score, 4.0);
        assert_eq!(queue[0].original.score, 5.0);
        assert!(queue[0].reasons.contains(&ReviewReason::OutputWarnings));
        assert_eq!(queue[0].created_at, 1000);

        // 人工处理过的条目：保留人工 effective，更新 reasons
        let mut corrected = queue[0].clone();
        corrected = apply_manual_correction(
            &mut corrected,
            &CorrectionInput {
                score: Some(6.0),
                now: Some(2500),
                ..Default::default()
            },
        )
        .item;
        let mut q2 = vec![corrected];
        let fresh2 = enqueue_if_needed(
            &GradeResult {
                confidence: 0.4,
                ..mk_result()
            },
            &base_opts().with_now(3000),
        )
        .unwrap();
        merge_into_queue(&mut q2, fresh2);
        assert_eq!(q2[0].effective.score, 6.0);
        assert_eq!(q2[0].history.len(), 1);
        assert_eq!(q2[0].updated_at, 3000);
    }

    /* ----------------------------- applyManualCorrection —— 手填总分 (8) */

    fn base_item() -> ReviewItem {
        let r = GradeResult {
            confidence: 0.5,
            ..mk_result()
        };
        enqueue_if_needed(&r, &base_opts().with_now(1000)).unwrap()
    }

    #[test]
    fn manual_score_applies_updates_status_and_keeps_original() {
        let item = base_item();
        let out = apply_manual_correction(
            &mut item.clone(),
            &CorrectionInput {
                score: Some(6.0),
                note: Some(s("给满分")),
                by: Some(s("T1")),
                now: Some(2000),
                ..Default::default()
            },
        );
        let out_item = out.item;
        assert_eq!(out_item.effective.score, 6.0);
        assert_eq!(out_item.original.score, 5.0);
        assert_eq!(out_item.status, ReviewStatus::Corrected);
        assert_eq!(out_item.history.len(), 1);
        let rec = &out_item.history[0];
        assert_eq!(rec.from_score, 5.0);
        assert_eq!(rec.to_score, 6.0);
        assert_eq!(rec.note, "给满分");
        assert_eq!(rec.by, "T1");
        assert_eq!(rec.at, 2000);
        assert!(out.warnings.is_empty());
        assert_eq!(out_item.note.as_deref(), Some("给满分"));
    }

    #[test]
    fn manual_fix_clears_review_requested_but_does_not_fake_confidence() {
        let p = GradeResult {
            confidence: 0.5,
            review_requested: true,
            ..mk_result()
        };
        let it0 = enqueue_if_needed(&p, &base_opts().with_now(1)).unwrap();
        let out = apply_manual_correction(
            &mut it0.clone(),
            &CorrectionInput {
                score: Some(6.0),
                ..Default::default()
            },
        )
        .item;
        assert!(!out.effective.review_requested);
        // 不能把置信度改成 1.0 —— 那是"高度确信"，属于伪造
        assert_eq!(out.effective.confidence, 0.5);
    }

    #[test]
    fn correction_above_full_is_clamped_with_warning() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                score: Some(99.0),
                ..Default::default()
            },
        );
        assert_eq!(out.item.effective.score, 6.0);
        assert!(out.warnings.join("").contains("夹紧"));
    }

    #[test]
    fn negative_score_is_clamped_to_zero_with_warning() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                score: Some(-3.0),
                ..Default::default()
            },
        );
        assert_eq!(out.item.effective.score, 0.0);
        assert!(out.warnings.join("").contains("夹紧"));
    }

    #[test]
    fn invalid_number_is_ignored_with_warning() {
        let item = base_item();
        let out = apply_manual_correction(
            &mut item.clone(),
            &CorrectionInput {
                score: Some(f64::NAN),
                ..Default::default()
            },
        );
        assert_eq!(out.item.effective.score, 5.0);
        assert_eq!(item_json(&out.item), item_json(&item));
        assert!(out.warnings.join("").contains("不是有效数字"));
    }

    #[test]
    fn no_actual_change_does_not_write_history() {
        let item = base_item();
        let out = apply_manual_correction(
            &mut item.clone(),
            &CorrectionInput {
                score: Some(5.0),
                ..Default::default()
            },
        );
        assert_eq!(item_json(&out.item), item_json(&item));
        assert!(out.item.history.is_empty());
    }

    #[test]
    fn no_input_keeps_item_unchanged() {
        let item = base_item();
        let out = apply_manual_correction(&mut item.clone(), &CorrectionInput::default());
        assert_eq!(item_json(&out.item), item_json(&item));
        assert!(out.warnings.is_empty());
    }

    #[test]
    fn history_is_append_only_across_corrections() {
        let a = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                score: Some(4.0),
                now: Some(2000),
                ..Default::default()
            },
        )
        .item;
        let b = apply_manual_correction(
            &mut a.clone(),
            &CorrectionInput {
                score: Some(3.0),
                now: Some(3000),
                ..Default::default()
            },
        )
        .item;
        let to: Vec<f64> = b.history.iter().map(|h| h.to_score).collect();
        let from: Vec<f64> = b.history.iter().map(|h| h.from_score).collect();
        assert_eq!(to, vec![4.0, 3.0]);
        assert_eq!(from, vec![5.0, 4.0]);
    }

    /* --------------------------- applyManualCorrection —— 评分点翻转 (11) */

    #[test]
    fn flips_recompute_total_when_point_scores_given() {
        // 命中「列方程」(2) + 翻转「单位」为命中(1) = 3
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                point_scores: Some(vec![
                    PointScore { point: s("列方程"), score: 2.0 },
                    PointScore { point: s("求解正确"), score: 3.0 },
                    PointScore { point: s("单位"), score: 1.0 },
                ]),
                ..Default::default()
            },
        )
        .item;
        assert!(out.effective.hit_points.contains(&s("单位")));
        assert!(!out.effective.missed_points.contains(&s("单位")));
        assert_eq!(out.effective.score, 3.0);
    }

    #[test]
    fn flipping_multiple_points_all_count_in_sum() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                point_scores: Some(vec![
                    PointScore { point: s("列方程"), score: 2.0 },
                    PointScore { point: s("单位"), score: 1.0 },
                ]),
                ..Default::default()
            },
        )
        .item;
        assert_eq!(out.effective.score, 3.0);
    }

    #[test]
    fn missing_point_score_does_not_guess_keeps_score_and_warns() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                // 缺「单位」
                point_scores: Some(vec![PointScore { point: s("列方程"), score: 2.0 }]),
                ..Default::default()
            },
        );
        assert_eq!(out.item.effective.score, 5.0);
        assert!(out.warnings.join("").contains("无法重算总分"));
        assert!(out.warnings.join("").contains("单位"));
        // 但评分点判定仍然更新了
        assert!(out.item.effective.hit_points.contains(&s("单位")));
    }

    #[test]
    fn no_point_scores_does_not_guess_and_hints_manual_entry() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                ..Default::default()
            },
        );
        assert_eq!(out.item.effective.score, 5.0);
        assert!(out.warnings.join("").contains("未提供各点分值"));
    }

    #[test]
    fn manual_score_wins_when_point_scores_not_given() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                score: Some(4.0),
                ..Default::default()
            },
        );
        assert_eq!(out.item.effective.score, 4.0);
        assert!(out.warnings.join("").contains("未提供各点分值"));
    }

    #[test]
    fn recomputed_score_above_full_is_clamped_and_warns() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                point_scores: Some(vec![
                    PointScore { point: s("列方程"), score: 5.0 },
                    PointScore { point: s("单位"), score: 5.0 },
                ]),
                ..Default::default()
            },
        );
        assert_eq!(out.item.effective.score, 6.0);
        assert!(out.warnings.join("").contains("夹紧"));
    }

    #[test]
    fn mark_missed_flips_hit_to_missed() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_missed: vec![s("列方程")],
                point_scores: Some(vec![PointScore { point: s("单位"), score: 1.0 }]),
                ..Default::default()
            },
        )
        .item;
        assert!(out.effective.hit_points.is_empty());
        assert!(out.effective.missed_points.contains(&s("列方程")));
        assert_eq!(out.effective.score, 0.0);
    }

    #[test]
    fn nonexistent_point_is_ignored_with_warning() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("不存在的点")],
                point_scores: Some(vec![PointScore { point: s("列方程"), score: 2.0 }]),
                ..Default::default()
            },
        );
        assert!(out.warnings.join("").contains("不在该题的评分点里"));
        assert_eq!(out.item.effective.score, 5.0);
        assert!(out.item.history.is_empty());
    }

    #[test]
    fn history_records_flip_details() {
        let out = apply_manual_correction(
            &mut base_item(),
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                point_scores: Some(vec![
                    PointScore { point: s("列方程"), score: 2.0 },
                    PointScore { point: s("单位"), score: 1.0 },
                ]),
                note: Some(s("给了单位分")),
                ..Default::default()
            },
        )
        .item;
        assert_eq!(out.history[0].marked_hit, vec![s("单位")]);
        assert!(out.history[0].marked_missed.is_empty());
        assert_eq!(out.history[0].note, "给了单位分");
        assert!(!out.effective.review_requested);
    }

    #[test]
    fn flip_without_actual_change_does_not_write_history() {
        let item = base_item();
        let out = apply_manual_correction(
            &mut item.clone(),
            &CorrectionInput {
                mark_hit: vec![s("列方程")], // 已经是命中
                ..Default::default()
            },
        );
        assert_eq!(item_json(&out.item), item_json(&item));
        assert!(out.item.history.is_empty());
        assert!(out.warnings.is_empty());
    }

    #[test]
    fn apply_manual_correction_pure_does_not_mutate_input() {
        let item = base_item();
        let before = serde_json::to_string(&item).unwrap();
        let out = apply_manual_correction_pure(
            &item,
            &CorrectionInput {
                mark_hit: vec![s("单位")],
                score: Some(1.0),
                ..Default::default()
            },
        );
        assert_eq!(serde_json::to_string(&item).unwrap(), before);
        assert!(same(&out.item.original, &item.original));
        assert_eq!(out.item.effective.score, 1.0);
    }

    /* --------------------------------------------- applyManualVerdict (2) */

    #[test]
    fn confirmed_verdict_does_not_change_score_only_status_and_history() {
        let out = verdict_at(
            base_item(),
            ReviewStatus::Confirmed,
            Some("看过没问题"),
            None,
            2000,
        );
        assert_eq!(out.status, ReviewStatus::Confirmed);
        assert_eq!(out.effective.score, 5.0);
        let rec = &out.history[0];
        assert_eq!(rec.from_score, 5.0);
        assert_eq!(rec.to_score, 5.0);
        assert_eq!(rec.note, "看过没问题");
        assert_eq!(rec.at, 2000);
    }

    #[test]
    fn excluded_verdict_records_default_note() {
        let out = verdict_at(base_item(), ReviewStatus::Excluded, None, None, 2000);
        assert_eq!(out.status, ReviewStatus::Excluded);
        assert!(out.history[0].note.contains("不参与评分"));
    }

    #[test]
    fn verdict_rejects_other_statuses_and_fixed_api_uses_now() {
        let mut item = base_item();
        let err = apply_manual_verdict(&mut item, ReviewStatus::Pending, None, None);
        assert!(err.is_err());
        let err2 = apply_manual_verdict(&mut item, ReviewStatus::Corrected, None, Some("T1"));
        assert!(err2.is_err());
        assert_eq!(item.status, ReviewStatus::Pending);

        let before = now_ms();
        let ok = apply_manual_verdict(
            &mut item,
            ReviewStatus::Confirmed,
            Some("ok"),
            Some("T1"),
        );
        assert!(ok.is_ok());
        assert_eq!(item.status, ReviewStatus::Confirmed);
        assert_eq!(item.history.len(), 1);
        assert!(item.history[0].at >= before);
        assert_eq!(item.history[0].by, "T1");
        assert_eq!(item.note.as_deref(), Some("ok"));
    }

    /* ------------------------------------------------------ queueStats (5) */

    #[test]
    fn empty_queue_has_null_correction_rate_not_zero() {
        let s = queue_stats(&[]);
        assert_eq!(s.total, 0);
        assert!(s.correction_rate.is_none());
    }

    #[test]
    fn no_manual_conclusion_yet_also_has_null_correction_rate() {
        assert!(queue_stats(&[mk_stat(ReviewStatus::Pending, 0.0, 0.5)])
            .correction_rate
            .is_none());
    }

    #[test]
    fn corrected_and_confirmed_ratio_is_computed() {
        let s = queue_stats(&[
            mk_stat(ReviewStatus::Corrected, 1.0, 0.5),
            mk_stat(ReviewStatus::Confirmed, 0.0, 0.5),
            mk_stat(ReviewStatus::Confirmed, 0.0, 0.5),
            mk_stat(ReviewStatus::Pending, 0.0, 0.5),
        ]);
        assert_eq!(s.total, 4);
        assert_eq!(s.pending, 1);
        assert_eq!(s.corrected, 1);
        assert_eq!(s.confirmed, 2);
        assert!((s.correction_rate.unwrap() - 1.0 / 3.0).abs() < 5e-7);
    }

    #[test]
    fn excluded_not_in_correction_rate_denominator() {
        let s = queue_stats(&[
            mk_stat(ReviewStatus::Corrected, 1.0, 0.5),
            mk_stat(ReviewStatus::Excluded, 0.0, 0.5),
        ]);
        assert_eq!(s.correction_rate, Some(1.0));
        assert_eq!(s.excluded, 1);
    }

    #[test]
    fn net_score_delta_sums_manual_changes() {
        let s = queue_stats(&[
            mk_stat(ReviewStatus::Corrected, 1.0, 0.5),
            mk_stat(ReviewStatus::Corrected, -2.0, 0.5),
        ]);
        assert_eq!(s.net_score_delta, -1.0);
    }

    /* ---------------------------------------------------- sortQueue (5) */

    #[test]
    fn pending_all_before_settled_even_with_higher_confidence() {
        let q = [
            mk_sort("a", ReviewStatus::Confirmed, 0.1, 5, 1),
            mk_sort("b", ReviewStatus::Pending, 0.9, 1, 2),
        ];
        let ids: Vec<String> = sort_queue(&q).into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![s("b"), s("a")]);
    }

    #[test]
    fn more_reasons_come_first() {
        let q = [
            mk_sort("a", ReviewStatus::Pending, 0.5, 1, 1),
            mk_sort("b", ReviewStatus::Pending, 0.5, 3, 2),
        ];
        let ids: Vec<String> = sort_queue(&q).into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![s("b"), s("a")]);
    }

    #[test]
    fn lower_confidence_comes_first_when_reason_count_ties() {
        let q = [
            mk_sort("a", ReviewStatus::Pending, 0.7, 2, 1),
            mk_sort("b", ReviewStatus::Pending, 0.2, 2, 2),
        ];
        let ids: Vec<String> = sort_queue(&q).into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![s("b"), s("a")]);
    }

    #[test]
    fn earlier_enqueue_comes_first_when_confidence_ties() {
        let q = [
            mk_sort("a", ReviewStatus::Pending, 0.5, 2, 9),
            mk_sort("b", ReviewStatus::Pending, 0.5, 2, 3),
        ];
        let ids: Vec<String> = sort_queue(&q).into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![s("b"), s("a")]);
    }

    #[test]
    fn sort_queue_does_not_modify_input() {
        let q = [
            mk_sort("a", ReviewStatus::Pending, 0.5, 1, 1),
            mk_sort("b", ReviewStatus::Pending, 0.5, 3, 2),
        ];
        let before: Vec<String> = q.iter().map(|x| x.id.clone()).collect();
        let _ = sort_queue(&q);
        let after: Vec<String> = q.iter().map(|x| x.id.clone()).collect();
        assert_eq!(after, before);
    }

    /* -------------------------------------------------- compactQueue (9) */

    const DAY: i64 = 24 * 3600 * 1000;
    const NOW: i64 = 100 * DAY;

    #[test]
    fn pending_is_never_dropped_even_if_ancient() {
        let q = [mk_compact("old-pending", ReviewStatus::Pending, NOW - 999 * DAY)];
        let out = compact_queue(
            &q,
            &CompactOptions {
                now: Some(NOW),
                ..Default::default()
            },
        );
        let ids: Vec<String> = out.queue.into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![s("old-pending")]);
        assert_eq!(out.dropped, 0);
    }

    #[test]
    fn settled_and_expired_entries_are_dropped() {
        let q = [
            mk_compact("fresh", ReviewStatus::Corrected, NOW - DAY),
            mk_compact("stale", ReviewStatus::Confirmed, NOW - 30 * DAY),
        ];
        let out = compact_queue(
            &q,
            &CompactOptions {
                now: Some(NOW),
                ..Default::default()
            },
        );
        let ids: Vec<String> = out.queue.into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![s("fresh")]);
        assert_eq!(out.dropped, 1);
    }

    #[test]
    fn settled_within_retention_is_kept() {
        let q = [mk_compact("a", ReviewStatus::Confirmed, NOW - 6 * DAY)];
        let out = compact_queue(
            &q,
            &CompactOptions {
                now: Some(NOW),
                ..Default::default()
            },
        );
        assert_eq!(out.queue.len(), 1);
    }

    #[test]
    fn over_limit_drops_only_oldest_settled_keeps_all_pending() {
        let settled: Vec<ReviewItem> = [1, 2, 3, 4, 5]
            .into_iter()
            .map(|i| mk_compact(&format!("s{i}"), ReviewStatus::Confirmed, NOW - i * 1000))
            .collect();
        let pending = vec![
            mk_compact("p1", ReviewStatus::Pending, NOW),
            mk_compact("p2", ReviewStatus::Pending, NOW),
        ];
        let all: Vec<ReviewItem> = settled.into_iter().chain(pending).collect();
        let out = compact_queue(
            &all,
            &CompactOptions {
                now: Some(NOW),
                max_items: Some(4),
                ..Default::default()
            },
        );
        let mut pending_ids: Vec<String> = out
            .queue
            .iter()
            .filter(|x| x.status == ReviewStatus::Pending)
            .map(|x| x.id.clone())
            .collect();
        pending_ids.sort();
        assert_eq!(pending_ids, vec![s("p1"), s("p2")]);
        assert_eq!(out.queue.len(), 4);
        let settled_ids: Vec<String> = out
            .queue
            .iter()
            .filter(|x| x.status != ReviewStatus::Pending)
            .map(|x| x.id.clone())
            .collect();
        assert_eq!(settled_ids, vec![s("s1"), s("s2")]);
        assert_eq!(out.dropped, 3);
    }

    #[test]
    fn more_pending_than_limit_keeps_all_pending() {
        let q: Vec<ReviewItem> = [1, 2, 3]
            .into_iter()
            .map(|i| mk_compact(&format!("p{i}"), ReviewStatus::Pending, NOW))
            .collect();
        let out = compact_queue(
            &q,
            &CompactOptions {
                now: Some(NOW),
                max_items: Some(1),
                ..Default::default()
            },
        );
        assert_eq!(out.queue.len(), 3);
        assert_eq!(out.dropped, 0);
    }

    #[test]
    fn retention_configurable_zero_drops_all_settled() {
        let q = [mk_compact("a", ReviewStatus::Confirmed, NOW)];
        let out = compact_queue(
            &q,
            &CompactOptions {
                now: Some(NOW),
                retain_decided_ms: Some(0),
                ..Default::default()
            },
        );
        assert!(out.queue.is_empty());
        assert_eq!(out.dropped, 1);
    }

    #[test]
    fn compact_empty_queue_is_safe() {
        let out = compact_queue(
            &[],
            &CompactOptions {
                now: Some(NOW),
                ..Default::default()
            },
        );
        assert!(out.queue.is_empty());
        assert_eq!(out.dropped, 0);
    }

    #[test]
    fn compact_does_not_modify_input() {
        let q = [mk_compact("stale", ReviewStatus::Confirmed, NOW - 30 * DAY)];
        let _ = compact_queue(
            &q,
            &CompactOptions {
                now: Some(NOW),
                ..Default::default()
            },
        );
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn dropped_count_matches_actual_dropped_items() {
        let q = [
            mk_compact("a", ReviewStatus::Confirmed, NOW - 30 * DAY),
            mk_compact("b", ReviewStatus::Corrected, NOW - 40 * DAY),
            mk_compact("c", ReviewStatus::Pending, NOW - 40 * DAY),
        ];
        let out = compact_queue(
            &q,
            &CompactOptions {
                now: Some(NOW),
                ..Default::default()
            },
        );
        assert_eq!(out.dropped, 2);
        assert_eq!(q.len() - out.queue.len(), 2);
    }

    /* --------------------- isValidReviewItem / partitionQueue (6+额外) */

    #[test]
    fn normal_item_passes_validation() {
        let good = base_item();
        let v = serde_json::to_value(&good).unwrap();
        assert!(is_valid_review_item(&v));
        assert!(is_valid_review_item_typed(&good));
    }

    #[test]
    fn malformed_shapes_are_invalid() {
        let good = serde_json::to_value(base_item()).unwrap();
        let bad = [
            Value::Null,
            json!(42),
            json!("item"),
            json!([]),
            json!({}),
            with_field(&good, "id", json!("")),
            with_field(&good, "id", json!(123)),
            with_field(&good, "status", json!("whatever")),
            with_field(&good, "reasons", json!("not-an-array")),
            with_field(&good, "history", Value::Null),
            with_field(&good, "original", Value::Null),
            with_field(&good, "original", json!({ "score": "5" })),
            with_field(&good, "effective", json!({})),
            with_field(&good, "fullScore", Value::Null),
            with_field(&good, "questionNo", json!(7)),
        ];
        for (i, b) in bad.iter().enumerate() {
            assert!(
                !is_valid_review_item(b),
                "bad shape #{i} should be invalid: {}",
                b
            );
        }
    }

    #[test]
    fn all_four_legal_statuses_pass_validation() {
        let good = serde_json::to_value(base_item()).unwrap();
        for status in ["pending", "corrected", "confirmed", "excluded"] {
            let v = with_field(&good, "status", json!(status));
            assert!(is_valid_review_item(&v), "status {status} should be valid");
        }
    }

    #[test]
    fn partition_queue_separates_valid_and_corrupt_with_count() {
        let good = serde_json::to_value(base_item()).unwrap();
        let good_x = with_field(&good, "id", json!("x"));
        let raw = vec![good.clone(), Value::Null, good_x, json!("junk")];
        let out = partition_queue(&raw);
        let ids: Vec<String> = out.items.iter().map(|x| x.id.clone()).collect();
        let good_item: ReviewItem = serde_json::from_value(good).unwrap();
        assert_eq!(ids, vec![good_item.id, s("x")]);
        assert_eq!(out.invalid, 2);
    }

    #[test]
    fn partition_all_bad_does_not_silently_return_empty_without_count() {
        let raw = vec![Value::Null, json!(1), json!("x")];
        let out = partition_queue(&raw);
        assert!(out.items.is_empty());
        assert_eq!(out.invalid, 3);
    }

    #[test]
    fn partition_empty_input_is_safe() {
        let out = partition_queue(&[]);
        assert!(out.items.is_empty());
        assert_eq!(out.invalid, 0);
    }

    /* ------------------------------------------------------ 不变量 (4) */

    #[test]
    fn needs_review_iff_review_reasons_non_empty() {
        let confs = [0.0, 0.5, 0.75, 0.9, 1.0];
        let disagreements = [
            None,
            Some(ReviewDisagreement::None),
            Some(ReviewDisagreement::Minor),
            Some(ReviewDisagreement::Major),
            Some(ReviewDisagreement::Insufficient),
        ];
        for c in confs {
            for d in disagreements {
                for w in [Vec::<String>::new(), vec![s("x")]] {
                    let r = GradeResult {
                        confidence: c,
                        warnings: w,
                        ..mk_result()
                    };
                    let signals = ReviewSignals {
                        disagreement: d,
                        ..Default::default()
                    };
                    assert_eq!(
                        needs_review(&r, 6.0, &signals, &DEFAULT_REVIEW_POLICY),
                        !reasons(&r, 6.0, &signals).is_empty(),
                        "conf={c} d={d:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn corrected_score_always_within_zero_and_full_score() {
        let base = base_item();
        let inputs = [
            CorrectionInput { score: Some(99.0), ..Default::default() },
            CorrectionInput { score: Some(-99.0), ..Default::default() },
            CorrectionInput { score: Some(3.5), ..Default::default() },
            CorrectionInput {
                mark_hit: vec![s("单位")],
                point_scores: Some(vec![
                    PointScore { point: s("列方程"), score: 2.0 },
                    PointScore { point: s("单位"), score: 1.0 },
                ]),
                ..Default::default()
            },
            CorrectionInput {
                mark_missed: vec![s("列方程")],
                point_scores: Some(vec![PointScore { point: s("单位"), score: 1.0 }]),
                ..Default::default()
            },
            CorrectionInput {
                mark_hit: vec![s("单位")],
                point_scores: Some(vec![
                    PointScore { point: s("列方程"), score: 99.0 },
                    PointScore { point: s("单位"), score: 99.0 },
                ]),
                ..Default::default()
            },
        ];
        for inp in &inputs {
            let out = apply_manual_correction(&mut base.clone(), inp).item;
            assert!(
                out.effective.score >= 0.0 && out.effective.score <= 6.0,
                "score {} out of range for {inp:?}",
                out.effective.score
            );
        }
        // 满分 <= 0 时不做夹紧（与 TS clampScore 一致）
        let mut unlimited = base.clone();
        unlimited.full_score = 0.0;
        let out = apply_manual_correction(
            &mut unlimited,
            &CorrectionInput {
                score: Some(99.0),
                ..Default::default()
            },
        )
        .item;
        assert_eq!(out.effective.score, 99.0);
    }

    #[test]
    fn history_never_shrinks_any_operation_only_appends() {
        let mut item = base_item();
        assert!(item.history.is_empty());
        item = apply_manual_correction(
            &mut item,
            &CorrectionInput {
                score: Some(4.0),
                now: Some(2),
                ..Default::default()
            },
        )
        .item;
        assert_eq!(item.history.len(), 1);
        item = apply_manual_correction(
            &mut item,
            &CorrectionInput {
                score: Some(3.0),
                now: Some(3),
                ..Default::default()
            },
        )
        .item;
        assert_eq!(item.history.len(), 2);
        item = verdict_at(item, ReviewStatus::Confirmed, None, None, 4);
        assert_eq!(item.history.len(), 3);
    }

    #[test]
    fn original_matches_model_output_after_any_correction() {
        let orig = GradeResult {
            confidence: 0.4,
            score: 5.0,
            ..mk_result()
        };
        let mut item = enqueue_if_needed(&orig, &base_opts().with_now(1)).unwrap();
        item = apply_manual_correction(
            &mut item,
            &CorrectionInput {
                score: Some(6.0),
                note: Some(s("x")),
                now: Some(2),
                ..Default::default()
            },
        )
        .item;
        item = apply_manual_correction(
            &mut item,
            &CorrectionInput {
                mark_missed: vec![s("列方程")],
                now: Some(3),
                ..Default::default()
            },
        )
        .item;
        assert!(same(&item.original, &orig));
    }
}
