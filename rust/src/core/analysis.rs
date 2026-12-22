//! 学情分析与教学建议生成（SPEC F4.1）。
//!
//! 迁移自 Electron 版 `src/renderer/analysis.ts`。分布直方图与失分点聚合已由
//! `core::paper` 算好（`PaperStats`）。本模块负责**解读** —— 把数字翻成
//! "哪里值得讲评"。
//!
//! ── 三条纪律，每条都对应一类真实伤害 ────────────────────────────
//!
//! 1. **每条建议都必须能追溯到具体数据点**。`evidence` 字段强制含数字。
//!    一个编造的"建议多练习"不只是无用：它会让老师以为软件看出了什么，
//!    把注意力挪到不存在的问题上（与 §6.4「界面在说谎」同类）。
//!
//! 2. **数据不可信时先修数据，不再往下解读**。总分超出满分说明汇总本身
//!    有问题，此时再推荐"某题型是薄弱环节"就是把老师引向虚假结论 ——
//!    比什么都不说更糟。所以 `data_unreliable` 一旦成立，就**不再产出**
//!    依赖数据的建议。
//!
//! 3. **样本太少不下结论**。3 份卷子的得分率不构成"这个题型薄弱"的依据。
//!    边界明确设为 5：`< 5` 判不足，`= 5` 可下结论（有测试钉住）。
//!
//! 另外：本模块**绝不**产出"总体准确率"。客观题是确定性比对、
//! 主观题是统计一致性，SPEC §1.1 规定永远不合并成一个数字。

use crate::model::{PaperStats, QuestionType};
use serde::{Deserialize, Serialize};

/** 样本量下限：低于它就不下教学结论 */
pub const MIN_SAMPLE_FOR_CONCLUSION: usize = 5;

/** 得分率低于它算薄弱 */
pub const WEAK_TYPE_RATE: f64 = 0.7;

/** 某失分点覆盖多少比例的学生才值得专题讲评 */
pub const TOP_LOSS_SHARE: f64 = 0.3;

/** 两端（<60% 与 >=80%）各占多少才算两极分化 */
pub const POLARIZED_EDGE_SHARE: f64 = 0.25;

/** 中段（70~89%）占多少才算"成绩集中" */
pub const CONCENTRATED_MID_SHARE: f64 = 0.55;

/** 及格率低于它要单独提示 */
pub const LOW_PASS_RATE: f64 = 0.6;

/** 复核率高于它说明分数还没确认，应先处理 */
pub const HIGH_REVIEW_RATE: f64 = 0.3;

/// 建议类型。serde 字面量与 TS 的 `AdviceCode` 联合类型逐项一致（snake_case）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdviceCode {
    NoData,
    DataUnreliable,
    InsufficientSample,
    HighReviewRate,
    WeakType,
    LowPassRate,
    TopLoss,
    Polarized,
    Concentrated,
    OverallSolid,
}

impl AdviceCode {
    /// 与 TS 字符串字面量一致的取值（serde 也输出同一字面量）。
    pub fn as_str(self) -> &'static str {
        match self {
            AdviceCode::NoData => "no_data",
            AdviceCode::DataUnreliable => "data_unreliable",
            AdviceCode::InsufficientSample => "insufficient_sample",
            AdviceCode::HighReviewRate => "high_review_rate",
            AdviceCode::WeakType => "weak_type",
            AdviceCode::LowPassRate => "low_pass_rate",
            AdviceCode::TopLoss => "top_loss",
            AdviceCode::Polarized => "polarized",
            AdviceCode::Concentrated => "concentrated",
            AdviceCode::OverallSolid => "overall_solid",
        }
    }
}

/// 严重度。serde 字面量：`high` / `medium` / `low`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdviceSeverity {
    High,
    Medium,
    Low,
}

impl AdviceSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            AdviceSeverity::High => "high",
            AdviceSeverity::Medium => "medium",
            AdviceSeverity::Low => "low",
        }
    }

    /// 排序权重：high 在前。
    fn order(self) -> u8 {
        match self {
            AdviceSeverity::High => 0,
            AdviceSeverity::Medium => 1,
            AdviceSeverity::Low => 2,
        }
    }
}

/// 一条教学建议。字段与 TS `TeachingAdvice` 一一对应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeachingAdvice {
    pub code: AdviceCode,
    pub severity: AdviceSeverity,
    pub title: String,
    pub detail: String,
    /// ★ 具体数据依据，强制含数字。没有依据的"建议"不许出现
    pub evidence: String,
}

/// 题型中文名。与 TS `TYPE_CN` / `QuestionType::label()` 一致。
pub fn type_label(t: QuestionType) -> &'static str {
    match t {
        QuestionType::Choice => "选择",
        QuestionType::Judge => "判断",
        QuestionType::Fill => "填空",
        QuestionType::Short => "简答",
        QuestionType::Calc => "计算",
        QuestionType::Essay => "论述",
    }
}

/// JS `String(number)` 在常规取值上的渲染（整数不带 `.0`，`-0` 记作 `0`）。
fn js_number_string(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v.is_infinite() {
        return if v > 0.0 {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    if v == 0.0 {
        return "0".to_string();
    }
    format!("{v}")
}

/// 把比例渲染成百分比字符串（保留 1 位，够读且不虚假精确）。
fn pct(v: f64) -> String {
    format!("{:.1}%", v * 100.0)
}

/// 描述统计里的数据问题。`build_teaching_advice` 与导出层共用同一套判断 ——
/// 两处各写一套的话，某天它们会对同一份数据给出不同结论。
pub fn describe_stats_problems(st: &PaperStats) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if st.count == 0 {
        out.push("还没有任何答卷。".to_string());
    }
    if !st.number_valid {
        out.push("存在总分超出 [0, 满分] 的答卷，汇总数字不可信。".to_string());
    }
    if st.mixed_full_score {
        out.push(format!(
            "本次答卷的满分不一致，统计以满分 {} 为基准。",
            js_number_string(st.full_total)
        ));
    }
    out
}

/// 按题型里最薄弱的那个（得分率最低且低于阈值）。
fn weakest_type(by_type: &[crate::model::StratifiedStat]) -> Option<&crate::model::StratifiedStat> {
    // 与 TS 的 filter + reduce 对齐：跳过 null/非有限/题次为 0；并列时保留先出现者
    let mut worst: Option<&crate::model::StratifiedStat> = None;
    for t in by_type {
        let Some(rate) = t.avg_score_rate else {
            continue;
        };
        if !rate.is_finite() || t.count == 0 {
            continue;
        }
        match worst {
            None => worst = Some(t),
            Some(w) => {
                if rate < w.avg_score_rate.unwrap_or(f64::INFINITY) {
                    worst = Some(t);
                }
            }
        }
    }
    match worst {
        Some(w) if w.avg_score_rate.unwrap_or(f64::INFINITY) < WEAK_TYPE_RATE => Some(w),
        _ => None,
    }
}

/// 生成教学建议。
///
/// 返回按严重度排序的建议列表。**空列表不是失败** —— 它是"没有值得特别
/// 提出的问题"这个真实结论（此时会有一条 `overall_solid` 明说）。
pub fn build_teaching_advice(st: &PaperStats) -> Vec<TeachingAdvice> {
    let mut out: Vec<TeachingAdvice> = Vec::new();

    // ── 0. 没有数据：到此为止，绝不往下推断
    if st.count == 0 {
        let base = if st.full_total == 0.0 || st.full_total.is_nan() {
            0.0
        } else {
            st.full_total
        };
        return vec![TeachingAdvice {
            code: AdviceCode::NoData,
            severity: AdviceSeverity::High,
            title: "还没有可用于分析的答卷".to_string(),
            detail: "先在「整卷阅卷」里定义题目并录入成绩，汇总之后这里就会有分析。在此之前任何关于学情的结论都是凭空编造的。".to_string(),
            evidence: format!("答卷数 0，满分基准 {}", js_number_string(base)),
        }];
    }

    // ── 1. 数据可信度：一旦有问题，后面不再解读
    let data_problems = describe_stats_problems(st);
    if !data_problems.is_empty() {
        out.push(TeachingAdvice {
            code: AdviceCode::DataUnreliable,
            severity: AdviceSeverity::High,
            title: "先修数据，再看学情".to_string(),
            detail: format!(
                "{} 在这些问题解决之前，本页不给出\"哪个题型薄弱\"这类结论 —— 基于错误数字推荐教学重点，比不给建议更糟。",
                data_problems.join("")
            ),
            evidence: format!(
                "答卷数 {}，满分基准 {}{}",
                st.count,
                js_number_string(st.full_total),
                if st.mixed_full_score { "（满分不一致）" } else { "" }
            ),
        });
        out.sort_by_key(|a| a.severity.order());
        return out;
    }

    // ── 2. 样本量
    if st.count < MIN_SAMPLE_FOR_CONCLUSION {
        out.push(TeachingAdvice {
            code: AdviceCode::InsufficientSample,
            severity: AdviceSeverity::Medium,
            title: "样本量不足，暂不下教学结论".to_string(),
            detail: format!(
                "少于 {MIN_SAMPLE_FOR_CONCLUSION} 份答卷时，得分率的随机波动远大于真实的班级差异。可以继续录入后回来看。"
            ),
            evidence: format!(
                "答卷数 {}（下限 {MIN_SAMPLE_FOR_CONCLUSION}）",
                st.count
            ),
        });
        out.sort_by_key(|a| a.severity.order());
        return out;
    }

    // ── 3. 复核率：分数还没确认时先说这件事
    let high_review: Vec<&crate::model::StratifiedStat> = st
        .by_type
        .iter()
        .filter(|t| t.review_rate >= HIGH_REVIEW_RATE)
        .collect();
    if !high_review.is_empty() {
        let names = high_review
            .iter()
            .map(|t| type_label(t.kind))
            .collect::<Vec<_>>()
            .join("、");
        let max_rate = high_review
            .iter()
            .map(|t| t.review_rate)
            .fold(f64::NEG_INFINITY, f64::max);
        out.push(TeachingAdvice {
            code: AdviceCode::HighReviewRate,
            severity: AdviceSeverity::High,
            title: "部分分数尚未经人工确认".to_string(),
            detail: format!(
                "{names} 的复核率偏高。这些分数在确认之前只是模型输出，把它们当作定论去安排讲评，风险在于错的地方可能根本没错。请先在「复核队列」里过一遍。"
            ),
            evidence: format!(
                "最高复核率 {}（阈值 {}）",
                pct(max_rate),
                pct(HIGH_REVIEW_RATE)
            ),
        });
    }

    // ── 4. 薄弱题型（分层，不合并）
    if let Some(weak) = weakest_type(&st.by_type) {
        let rate = weak.avg_score_rate.unwrap_or(f64::NAN);
        out.push(TeachingAdvice {
            code: AdviceCode::WeakType,
            severity: AdviceSeverity::Medium,
            title: format!("{}题是需要优先讲评的题型", type_label(weak.kind)),
            detail: "该题型的平均得分率在各题型中最低。注意这是**按题型分层**看的结果，不与客观题合并成一个总体准确率 —— 两类题的判定方式本就不同。".to_string(),
            evidence: format!(
                "{}平均得分率 {}，共 {} 个题次",
                type_label(weak.kind),
                pct(rate),
                weak.count
            ),
        });
    }

    // ── 5. 高频失分点
    if let Some(top) = st.loss_ranking.first() {
        if st.count > 0 {
            let share = top.count as f64 / st.count as f64;
            let (severity, detail) = if share >= TOP_LOSS_SHARE {
                (
                    AdviceSeverity::Medium,
                    format!(
                        "「{}」出现在超过三成学生的答卷上，属于共性问题，适合做一次专题讲评。",
                        top.point
                    ),
                )
            } else {
                (
                    AdviceSeverity::Low,
                    format!(
                        "「{}」是当前占比最高的失分点，但覆盖比例不算高，可结合课堂情况决定是否专门讲。",
                        top.point
                    ),
                )
            };
            out.push(TeachingAdvice {
                code: AdviceCode::TopLoss,
                severity,
                title: "最高频失分点".to_string(),
                detail,
                evidence: format!(
                    "「{}」{} 次，占 {} 份答卷的 {}",
                    top.point,
                    top.count,
                    st.count,
                    pct(share)
                ),
            });
        }
    }

    // ── 6. 分布形态
    let dist = &st.distribution;
    if !dist.is_empty() {
        let total: usize = dist.iter().map(|b| b.count).sum();
        if total > 0 {
            let low_edge: usize = dist
                .iter()
                .filter(|b| b.bucket.starts_with("0~"))
                .map(|b| b.count)
                .sum();
            let high_edge: usize = dist
                .iter()
                .filter(|b| b.bucket.starts_with("80~") || b.bucket.starts_with("90~"))
                .map(|b| b.count)
                .sum();
            let mid: usize = dist
                .iter()
                .filter(|b| b.bucket.starts_with("70~") || b.bucket.starts_with("80~"))
                .map(|b| b.count)
                .sum();

            let low_share = low_edge as f64 / total as f64;
            let high_share = high_edge as f64 / total as f64;
            let mid_share = mid as f64 / total as f64;

            if low_share >= POLARIZED_EDGE_SHARE && high_share >= POLARIZED_EDGE_SHARE {
                out.push(TeachingAdvice {
                    code: AdviceCode::Polarized,
                    severity: AdviceSeverity::Medium,
                    title: "成绩两极分化".to_string(),
                    detail: "低分段和高分段都占了相当比例，整体平均分掩盖了班内差异。这种情况下统一进度的讲评效果有限，分层任务或同伴互助通常更合适。".to_string(),
                    evidence: format!(
                        "低于 60% 的占 {}，80% 以上的占 {}",
                        pct(low_share),
                        pct(high_share)
                    ),
                });
            } else if mid_share >= CONCENTRATED_MID_SHARE {
                out.push(TeachingAdvice {
                    code: AdviceCode::Concentrated,
                    severity: AdviceSeverity::Low,
                    title: "成绩集中在中等区间".to_string(),
                    detail: "多数学生落在 70~89% 区间，说明基础掌握较一致。这类分布下提分的空间通常在中档题的规范性与细节上。".to_string(),
                    evidence: format!(
                        "70~89% 区间占 {}（阈值 {}）",
                        pct(mid_share),
                        pct(CONCENTRATED_MID_SHARE)
                    ),
                });
            }
        }
    }

    // ── 7. 及格率
    if let Some(pass_rate) = st.pass_rate {
        if pass_rate < LOW_PASS_RATE {
            out.push(TeachingAdvice {
                code: AdviceCode::LowPassRate,
                severity: AdviceSeverity::Medium,
                title: "及格率偏低".to_string(),
                detail: "及格线按**归一化得分率** 60% 判定，因此与本次满分制无关，不同卷子之间可比。偏低通常指向基础概念而非难题。".to_string(),
                evidence: format!(
                    "及格率 {}（阈值 {}）",
                    pct(pass_rate),
                    pct(LOW_PASS_RATE)
                ),
            });
        }
    }

    // ── 8. 没有任何值得特别提出的问题：如实说明，而不是硬凑建议
    if out.is_empty() {
        out.push(TeachingAdvice {
            code: AdviceCode::OverallSolid,
            severity: AdviceSeverity::Low,
            title: "未发现需要特别干预的问题".to_string(),
            detail: "各题型的得分率都在合理区间、不及格人数很少、也没有突出的共性失分点。这不是\"分析失败\"，而是本次数据确实没有指向特定薄弱环节。".to_string(),
            evidence: format!(
                "答卷数 {}，及格率 {}，平均分 {}",
                st.count,
                st.pass_rate.map(pct).unwrap_or_else(|| "—".to_string()),
                st.average
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_else(|| "—".to_string())
            ),
        });
    }

    out.sort_by_key(|a| a.severity.order());
    out
}

/// 一行式概况。**刻意不含"准确率"**（SPEC §1.1）。
pub fn advice_summary(st: &PaperStats) -> String {
    let mut parts: Vec<String> = vec![format!("{} 份答卷", st.count)];
    parts.push(format!(
        "平均分 {}",
        st.average
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "—".to_string())
    ));
    parts.push(format!(
        "及格率 {}",
        st.pass_rate.map(pct).unwrap_or_else(|| "—".to_string())
    ));
    let type_count: usize = st.by_type.iter().map(|t| t.count).sum();
    parts.push(format!("题次数 {type_count}"));
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BucketCount, PointCount, StratifiedStat};

    /// 对应 tests/analysis.test.ts 的 mkStats 默认夹具。
    fn mk_stats() -> PaperStats {
        PaperStats {
            count: 30,
            average: Some(21.0),
            max: Some(25.0),
            min: Some(12.0),
            pass_rate: Some(0.8),
            full_total: 25.0,
            mixed_full_score: false,
            number_valid: true,
            distribution: vec![
                BucketCount { bucket: "0~59%".to_string(), count: 2 },
                BucketCount { bucket: "60~69%".to_string(), count: 3 },
                BucketCount { bucket: "70~79%".to_string(), count: 8 },
                BucketCount { bucket: "80~89%".to_string(), count: 12 },
                BucketCount { bucket: "90~100%".to_string(), count: 5 },
            ],
            loss_ranking: vec![
                PointCount { point: "单位未写".to_string(), count: 12 },
                PointCount { point: "公式套错".to_string(), count: 7 },
            ],
            by_type: vec![
                mk_type(QuestionType::Calc, 30, Some(0.68), 0.1),
                mk_type(QuestionType::Short, 30, Some(0.85), 0.05),
            ],
        }
    }

    fn mk_type(
        kind: QuestionType,
        count: usize,
        avg_score_rate: Option<f64>,
        review_rate: f64,
    ) -> StratifiedStat {
        StratifiedStat {
            kind,
            count,
            avg_score_rate,
            review_rate,
        }
    }

    fn codes(st: &PaperStats) -> Vec<AdviceCode> {
        build_teaching_advice(st).into_iter().map(|a| a.code).collect()
    }

    fn find<'a>(advice: &'a [TeachingAdvice], code: AdviceCode) -> Option<&'a TeachingAdvice> {
        advice.iter().find(|a| a.code == code)
    }

    /* ══════════════════════════════════════════════ 空与不足 */

    #[test]
    fn zero_papers_says_no_data_and_does_not_infer() {
        let mut s = mk_stats();
        s.count = 0;
        s.average = None;
        s.max = None;
        s.min = None;
        s.pass_rate = None;
        s.distribution = vec![];
        s.loss_ranking = vec![];
        s.by_type = vec![];
        let c = codes(&s);
        assert!(c.contains(&AdviceCode::NoData));
        // ★ 不能凭"没有数据"推断出"学生薄弱环节"之类
        assert!(!c.contains(&AdviceCode::WeakType));
        assert!(!c.contains(&AdviceCode::TopLoss));
        assert!(!c.contains(&AdviceCode::Polarized));
    }

    #[test]
    fn fewer_than_five_papers_warns_insufficient_and_no_weak_type() {
        let mut s = mk_stats();
        s.count = 3;
        let c = codes(&s);
        assert!(c.contains(&AdviceCode::InsufficientSample));
        // 三份卷子的得分率不构成"这个题型是薄弱环节"的依据
        assert!(!c.contains(&AdviceCode::WeakType));
    }

    #[test]
    fn exactly_five_papers_is_enough_for_conclusion() {
        let mut s = mk_stats();
        s.count = 5;
        assert!(!codes(&s).contains(&AdviceCode::InsufficientSample));
    }

    #[test]
    fn exactly_four_papers_is_still_insufficient() {
        let mut s = mk_stats();
        s.count = 4;
        assert!(codes(&s).contains(&AdviceCode::InsufficientSample));
    }

    /* ══════════════════════════════════════════════ 数据可信度优先 */

    #[test]
    fn invalid_total_makes_data_unreliable_first_and_high() {
        let mut s = mk_stats();
        s.number_valid = false;
        let a = build_teaching_advice(&s);
        assert_eq!(a[0].code, AdviceCode::DataUnreliable);
        assert_eq!(a[0].severity, AdviceSeverity::High);
    }

    #[test]
    fn mixed_full_score_reports_data_unreliable() {
        let mut s = mk_stats();
        s.mixed_full_score = true;
        let a = build_teaching_advice(&s);
        assert!(a.iter().any(|x| x.code == AdviceCode::DataUnreliable));
    }

    #[test]
    fn unreliable_data_does_not_emit_weak_type() {
        let mut s = mk_stats();
        s.number_valid = false;
        let c = codes(&s);
        assert!(c.contains(&AdviceCode::DataUnreliable));
        assert!(!c.contains(&AdviceCode::WeakType));
    }

    /* ══════════════════════════════════════════════ 分层解读 */

    #[test]
    fn weak_type_is_reported_with_concrete_numbers() {
        let a = build_teaching_advice(&mk_stats());
        let w = find(&a, AdviceCode::WeakType).expect("应产出 weak_type 建议");
        assert!(w.evidence.contains("68"));
        assert!(w.evidence.contains("计算"));
    }

    #[test]
    fn never_merges_into_overall_accuracy() {
        // 只检查 title / evidence —— 那是真正产出的结论
        let a = build_teaching_advice(&mk_stats());
        for x in &a {
            assert!(!x.title.contains("准确率"));
            assert!(!x.evidence.contains("准确率"));
        }
    }

    #[test]
    fn weak_type_detail_mentions_stratification() {
        let a = build_teaching_advice(&mk_stats());
        let w = find(&a, AdviceCode::WeakType).unwrap();
        assert!(w.detail.contains("分层"));
    }

    #[test]
    fn all_types_strong_does_not_force_weak_type() {
        let mut s = mk_stats();
        s.by_type = vec![
            mk_type(QuestionType::Calc, 30, Some(0.92), 0.1),
            mk_type(QuestionType::Short, 30, Some(0.88), 0.1),
        ];
        assert!(!codes(&s).contains(&AdviceCode::WeakType));
    }

    #[test]
    fn null_score_rate_is_skipped_without_panicking() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, None, 0.1)];
        let c = codes(&s);
        assert!(!c.contains(&AdviceCode::WeakType));
        let _ = build_teaching_advice(&s);
    }

    #[test]
    fn single_type_can_still_be_weak() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Essay, 30, Some(0.4), 0.1)];
        assert!(codes(&s).contains(&AdviceCode::WeakType));
    }

    /* ══════════════════════════════════════════════ 失分点 */

    #[test]
    fn top_loss_is_reported_with_count() {
        let a = build_teaching_advice(&mk_stats());
        let t = find(&a, AdviceCode::TopLoss).expect("应产出 top_loss 建议");
        assert!(t.evidence.contains("单位未写"));
        assert!(t.evidence.contains("12"));
    }

    #[test]
    fn no_loss_ranking_means_no_top_loss() {
        let mut s = mk_stats();
        s.loss_ranking = vec![];
        assert!(!codes(&s).contains(&AdviceCode::TopLoss));
    }

    #[test]
    fn top_loss_share_is_quantified() {
        let a = build_teaching_advice(&mk_stats());
        let t = find(&a, AdviceCode::TopLoss).unwrap();
        // 12/30 = 40% —— 数字必须出现在证据里，老师才能自己判断
        assert!(t.evidence.contains("40"));
    }

    #[test]
    fn top_loss_below_share_threshold_is_low_severity() {
        let mut s = mk_stats();
        s.loss_ranking = vec![PointCount { point: "粗心".to_string(), count: 3 }];
        let a = build_teaching_advice(&s);
        let t = find(&a, AdviceCode::TopLoss).unwrap();
        assert_eq!(t.severity, AdviceSeverity::Low);
        assert!(t.detail.contains("结合课堂情况"));
        assert!(t.evidence.contains("10.0%"));
    }

    #[test]
    fn top_loss_at_exact_threshold_is_medium() {
        let mut s = mk_stats();
        s.loss_ranking = vec![PointCount { point: "边界点".to_string(), count: 9 }];
        let a = build_teaching_advice(&s);
        let t = find(&a, AdviceCode::TopLoss).unwrap();
        assert_eq!(t.severity, AdviceSeverity::Medium);
        assert!(t.detail.contains("超过三成"));
        assert!(t.evidence.contains("30.0%"));
    }

    /* ══════════════════════════════════════════════ 两极分化 */

    #[test]
    fn both_edges_heavy_reports_polarized() {
        let mut s = mk_stats();
        s.distribution = vec![
            BucketCount { bucket: "0~59%".to_string(), count: 10 },
            BucketCount { bucket: "60~69%".to_string(), count: 5 },
            BucketCount { bucket: "70~79%".to_string(), count: 5 },
            BucketCount { bucket: "80~89%".to_string(), count: 5 },
            BucketCount { bucket: "90~100%".to_string(), count: 10 },
        ];
        assert!(codes(&s).contains(&AdviceCode::Polarized));
    }

    #[test]
    fn concentrated_in_middle_does_not_report_polarized() {
        let mut s = mk_stats();
        s.distribution = vec![
            BucketCount { bucket: "0~59%".to_string(), count: 1 },
            BucketCount { bucket: "60~69%".to_string(), count: 5 },
            BucketCount { bucket: "70~79%".to_string(), count: 18 },
            BucketCount { bucket: "80~89%".to_string(), count: 5 },
            BucketCount { bucket: "90~100%".to_string(), count: 1 },
        ];
        let c = codes(&s);
        assert!(c.contains(&AdviceCode::Concentrated));
        assert!(!c.contains(&AdviceCode::Polarized));
    }

    #[test]
    fn low_pass_rate_is_reported_with_normalized_note() {
        let mut s = mk_stats();
        s.pass_rate = Some(0.35);
        let a = build_teaching_advice(&s);
        let p = find(&a, AdviceCode::LowPassRate).expect("应产出 low_pass_rate 建议");
        assert!(p.detail.contains("得分率"));
    }

    #[test]
    fn empty_distribution_does_not_invent_shape_conclusions() {
        let mut s = mk_stats();
        s.distribution = vec![];
        let c = codes(&s);
        assert!(!c.contains(&AdviceCode::Polarized));
        assert!(!c.contains(&AdviceCode::Concentrated));
    }

    /* ══════════════════════════════════════════════ 复核提示 */

    #[test]
    fn high_review_rate_warns_first() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, Some(0.7), 0.45)];
        assert!(codes(&s).contains(&AdviceCode::HighReviewRate));
    }

    #[test]
    fn normal_review_rate_is_quiet() {
        assert!(!codes(&mk_stats()).contains(&AdviceCode::HighReviewRate));
    }

    #[test]
    fn high_review_rate_explains_scores_not_confirmed() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, Some(0.7), 0.5)];
        let a = build_teaching_advice(&s);
        let r = find(&a, AdviceCode::HighReviewRate).unwrap();
        assert!(r.detail.contains("确认") || r.detail.contains("复核"));
        assert!(r.detail.contains("计算"));
        assert_eq!(r.evidence, "最高复核率 50.0%（阈值 30.0%）");
    }

    #[test]
    fn high_review_rate_joins_multiple_type_names() {
        let mut s = mk_stats();
        s.by_type = vec![
            mk_type(QuestionType::Calc, 30, Some(0.7), 0.5),
            mk_type(QuestionType::Essay, 30, Some(0.7), 0.3),
        ];
        let a = build_teaching_advice(&s);
        let r = find(&a, AdviceCode::HighReviewRate).unwrap();
        assert!(r.detail.starts_with("计算、论述 的复核率偏高"));
        assert_eq!(r.evidence, "最高复核率 50.0%（阈值 30.0%）");
    }

    #[test]
    fn review_rate_at_exact_threshold_counts_as_high() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, Some(0.9), 0.3)];
        assert!(codes(&s).contains(&AdviceCode::HighReviewRate));
    }

    /* ══════════════════════════════════════════════ 结构 */

    #[test]
    fn every_advice_has_all_contract_fields() {
        for a in build_teaching_advice(&mk_stats()) {
            assert!(!a.code.as_str().is_empty());
            assert!(matches!(
                a.severity,
                AdviceSeverity::High | AdviceSeverity::Medium | AdviceSeverity::Low
            ));
            assert!(!a.title.trim().is_empty());
            assert!(!a.detail.trim().is_empty());
            assert!(!a.evidence.trim().is_empty());
        }
    }

    #[test]
    fn evidence_always_contains_digits() {
        for a in build_teaching_advice(&mk_stats()) {
            // 每条证据都必须含数字，否则它就不是"依据"
            assert!(
                a.evidence.chars().any(|c| c.is_ascii_digit()),
                "evidence 缺少数字：{}",
                a.evidence
            );
        }
    }

    #[test]
    fn sorted_by_severity_high_first() {
        let mut s = mk_stats();
        s.number_valid = false;
        s.pass_rate = Some(0.3);
        let a = build_teaching_advice(&s);
        let order = |sev: AdviceSeverity| match sev {
            AdviceSeverity::High => 0,
            AdviceSeverity::Medium => 1,
            AdviceSeverity::Low => 2,
        };
        for i in 1..a.len() {
            assert!(order(a[i].severity) >= order(a[i - 1].severity));
        }
    }

    #[test]
    fn input_is_not_modified() {
        let s = mk_stats();
        let snapshot = serde_json::to_string(&s).unwrap();
        let _ = build_teaching_advice(&s);
        assert_eq!(serde_json::to_string(&s).unwrap(), snapshot);
    }

    #[test]
    fn valid_complete_data_yields_no_data_warnings() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, Some(0.5), 0.1)];
        let c = codes(&s);
        assert!(!c.contains(&AdviceCode::DataUnreliable));
        assert!(!c.contains(&AdviceCode::NoData));
        assert!(!c.contains(&AdviceCode::InsufficientSample));
    }

    /* ══════════════════════════════════════════════ 汇总与问题描述 */

    #[test]
    fn summary_never_mentions_accuracy() {
        let s = advice_summary(&mk_stats());
        assert!(!s.contains("准确率"));
    }

    #[test]
    fn summary_includes_paper_count() {
        assert!(advice_summary(&mk_stats()).contains("30"));
    }

    #[test]
    fn describe_stats_problems_empty_when_data_is_fine() {
        assert_eq!(describe_stats_problems(&mk_stats()), Vec::<String>::new());
    }

    #[test]
    fn describe_stats_problems_agrees_with_build_advice() {
        let mut bad = mk_stats();
        bad.number_valid = false;
        assert!(!describe_stats_problems(&bad).is_empty());
        assert_eq!(build_teaching_advice(&bad)[0].code, AdviceCode::DataUnreliable);
    }

    /* ══════════════════════════════════════════════ 补充：文案、边界与 serde */

    #[test]
    fn summary_formats_numbers_and_em_dash_for_nulls() {
        assert_eq!(
            advice_summary(&mk_stats()),
            "30 份答卷 · 平均分 21.00 · 及格率 80.0% · 题次数 60"
        );
        let mut s = mk_stats();
        s.average = None;
        s.pass_rate = None;
        s.by_type = vec![];
        assert_eq!(advice_summary(&s), "30 份答卷 · 平均分 — · 及格率 — · 题次数 0");
    }

    #[test]
    fn describe_stats_problems_lists_all_three_in_order() {
        let mut s = mk_stats();
        s.count = 0;
        s.number_valid = false;
        s.mixed_full_score = true;
        s.full_total = 25.0;
        assert_eq!(
            describe_stats_problems(&s),
            vec![
                "还没有任何答卷。".to_string(),
                "存在总分超出 [0, 满分] 的答卷，汇总数字不可信。".to_string(),
                "本次答卷的满分不一致，统计以满分 25 为基准。".to_string(),
            ]
        );
    }

    #[test]
    fn no_data_evidence_uses_zero_baseline_when_full_total_falsy() {
        let mut s = mk_stats();
        s.count = 0;
        s.full_total = 0.0;
        s.by_type = vec![];
        s.loss_ranking = vec![];
        s.distribution = vec![];
        let a = build_teaching_advice(&s);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].code, AdviceCode::NoData);
        assert_eq!(a[0].severity, AdviceSeverity::High);
        assert_eq!(a[0].evidence, "答卷数 0，满分基准 0");
        assert_eq!(a[0].title, "还没有可用于分析的答卷");
    }

    #[test]
    fn data_unreliable_detail_and_evidence_match_ts() {
        let mut s = mk_stats();
        s.number_valid = false;
        let a = build_teaching_advice(&s);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].code, AdviceCode::DataUnreliable);
        assert!(a[0].detail.starts_with("存在总分超出 [0, 满分] 的答卷，汇总数字不可信。 在这些问题解决之前"));
        assert_eq!(a[0].evidence, "答卷数 30，满分基准 25");
        assert_eq!(a[0].title, "先修数据，再看学情");
    }

    #[test]
    fn mixed_full_score_evidence_marks_mismatch() {
        let mut s = mk_stats();
        s.mixed_full_score = true;
        let a = build_teaching_advice(&s);
        assert_eq!(a[0].evidence, "答卷数 30，满分基准 25（满分不一致）");
    }

    #[test]
    fn insufficient_sample_exact_text() {
        let mut s = mk_stats();
        s.count = 3;
        let a = build_teaching_advice(&s);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].code, AdviceCode::InsufficientSample);
        assert_eq!(a[0].severity, AdviceSeverity::Medium);
        assert_eq!(a[0].detail, "少于 5 份答卷时，得分率的随机波动远大于真实的班级差异。可以继续录入后回来看。");
        assert_eq!(a[0].evidence, "答卷数 3（下限 5）");
    }

    #[test]
    fn overall_solid_when_nothing_to_flag() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, Some(0.9), 0.0)];
        s.loss_ranking = vec![];
        // 只有 60~69 段，两端与中段均为 0，不触发分布建议
        s.distribution = vec![BucketCount { bucket: "60~69%".to_string(), count: 30 }];
        s.pass_rate = Some(0.9);
        let a = build_teaching_advice(&s);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].code, AdviceCode::OverallSolid);
        assert_eq!(a[0].severity, AdviceSeverity::Low);
        assert_eq!(
            a[0].evidence,
            "答卷数 30，及格率 90.0%，平均分 21.00"
        );
    }

    #[test]
    fn overall_solid_uses_em_dash_for_nulls() {
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, Some(0.9), 0.0)];
        s.loss_ranking = vec![];
        s.distribution = vec![];
        s.pass_rate = None;
        s.average = None;
        let a = build_teaching_advice(&s);
        assert_eq!(a[0].code, AdviceCode::OverallSolid);
        assert_eq!(a[0].evidence, "答卷数 30，及格率 —，平均分 —");
    }

    #[test]
    fn pass_rate_at_threshold_is_not_low() {
        let mut s = mk_stats();
        s.pass_rate = Some(0.6);
        assert!(!codes(&s).contains(&AdviceCode::LowPassRate));
    }

    #[test]
    fn pass_rate_none_is_not_low() {
        let mut s = mk_stats();
        s.pass_rate = None;
        assert!(!codes(&s).contains(&AdviceCode::LowPassRate));
    }

    #[test]
    fn distribution_buckets_with_zero_count_still_in_total_denominator() {
        // TS 里 dist 过滤条件是 `b.count > 0 || true`，即保留全部桶；总数也按全部桶求和
        let mut s = mk_stats();
        s.by_type = vec![mk_type(QuestionType::Calc, 30, Some(0.9), 0.0)];
        s.loss_ranking = vec![];
        s.distribution = vec![
            BucketCount { bucket: "0~59%".to_string(), count: 0 },
            BucketCount { bucket: "70~79%".to_string(), count: 55 },
            BucketCount { bucket: "80~89%".to_string(), count: 0 },
        ];
        let c = codes(&s);
        // midShare = 55/(55+0+0) >= 0.55 → concentrated
        assert!(c.contains(&AdviceCode::Concentrated));
        assert!(!c.contains(&AdviceCode::Polarized));
    }

    #[test]
    fn type_label_covers_all_six_types() {
        assert_eq!(type_label(QuestionType::Choice), "选择");
        assert_eq!(type_label(QuestionType::Judge), "判断");
        assert_eq!(type_label(QuestionType::Fill), "填空");
        assert_eq!(type_label(QuestionType::Short), "简答");
        assert_eq!(type_label(QuestionType::Calc), "计算");
        assert_eq!(type_label(QuestionType::Essay), "论述");
    }

    #[test]
    fn constants_match_ts() {
        assert_eq!(MIN_SAMPLE_FOR_CONCLUSION, 5);
        assert_eq!(WEAK_TYPE_RATE, 0.7);
        assert_eq!(TOP_LOSS_SHARE, 0.3);
        assert_eq!(POLARIZED_EDGE_SHARE, 0.25);
        assert_eq!(CONCENTRATED_MID_SHARE, 0.55);
        assert_eq!(LOW_PASS_RATE, 0.6);
        assert_eq!(HIGH_REVIEW_RATE, 0.3);
    }

    #[test]
    fn advice_serde_matches_ts_shapes() {
        let a = build_teaching_advice(&mk_stats());
        let v = serde_json::to_value(&a).unwrap();
        // 默认夹具（复核率 0.1/0.05，无高复核）下第一条是 medium 的 weak_type
        assert_eq!(v[0]["code"], "weak_type");
        // 遍历所有 code 字面量
        assert_eq!(serde_json::to_string(&AdviceCode::NoData).unwrap(), "\"no_data\"");
        assert_eq!(
            serde_json::to_string(&AdviceCode::DataUnreliable).unwrap(),
            "\"data_unreliable\""
        );
        assert_eq!(
            serde_json::to_string(&AdviceCode::InsufficientSample).unwrap(),
            "\"insufficient_sample\""
        );
        assert_eq!(
            serde_json::to_string(&AdviceCode::HighReviewRate).unwrap(),
            "\"high_review_rate\""
        );
        assert_eq!(serde_json::to_string(&AdviceCode::WeakType).unwrap(), "\"weak_type\"");
        assert_eq!(
            serde_json::to_string(&AdviceCode::LowPassRate).unwrap(),
            "\"low_pass_rate\""
        );
        assert_eq!(serde_json::to_string(&AdviceCode::TopLoss).unwrap(), "\"top_loss\"");
        assert_eq!(serde_json::to_string(&AdviceCode::Polarized).unwrap(), "\"polarized\"");
        assert_eq!(
            serde_json::to_string(&AdviceCode::Concentrated).unwrap(),
            "\"concentrated\""
        );
        assert_eq!(
            serde_json::to_string(&AdviceCode::OverallSolid).unwrap(),
            "\"overall_solid\""
        );
        assert_eq!(serde_json::to_string(&AdviceSeverity::High).unwrap(), "\"high\"");
        assert_eq!(serde_json::to_string(&AdviceSeverity::Medium).unwrap(), "\"medium\"");
        assert_eq!(serde_json::to_string(&AdviceSeverity::Low).unwrap(), "\"low\"");
        let back: Vec<TeachingAdvice> = serde_json::from_value(v).unwrap();
        assert_eq!(back, a);
    }
}
