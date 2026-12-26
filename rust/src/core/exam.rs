//! 阅卷任务（考试档案）—— 纯逻辑层：校验、评分、人工改分、排名、答卷导入
//! （移植自 `src/shared/exam.ts`）。
//!
//! ── 三条口径 ────────────────────────────────────────────────────────
//! 1. 客观题（选择/判断/填空）走本地比对，零网络零 token。
//! 2. 主观题没有 AI 分也没有人工分时是「待评」，不是 0 分：score=0 只是占位，
//!    同时置 pending=true 与 reviewRequested=true。
//! 3. 人工改分 append-only 留痕，且重算（改参考答案后重跑）不得覆盖人工结论。

use crate::core::objective::{
    compare_objective, is_js_whitespace, js_trim, normalize_answer, to_detail_fields,
    truncate_utf16, CompareOptions, NormalizeOptions,
};
use crate::model::{
    now_ms, AnswerSheet, ExamArchive, ExamDefinition, ExamQuestion, ExamSummary, GradeResult,
    GradingDetail, QuestionType, ScoreAdjustment, StudentResult,
};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/* ------------------------------------------------------------ 基础工具 */

/// JS `Math.round` 语义：.5 向 +∞ 取整；负数不是远离零，而是向 +∞。
fn js_math_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    if x > 0.0 {
        let f = x.fract();
        if f >= 0.5 {
            x.floor() + 1.0
        } else {
            x.floor()
        }
    } else {
        // x.fract() 对负数是 (-1, 0)，取绝对值得到小数部分大小
        let g = -x.fract();
        if g > 0.5 {
            x.floor()
        } else {
            x.ceil()
        }
    }
}

/// 舍入到两位小数，对齐 `Math.round((n + Number.EPSILON) * 100) / 100`。
pub fn round_score(n: f64) -> f64 {
    js_math_round((n + f64::EPSILON) * 100.0) / 100.0
}

/// JS 兼容的 clamp：对齐 `Math.min(hi, Math.max(lo, n))`（任一参数 NaN 则结果为 NaN）。
fn clamp(n: f64, lo: f64, hi: f64) -> f64 {
    if n.is_nan() || lo.is_nan() || hi.is_nan() {
        return f64::NAN;
    }
    if n < lo {
        lo
    } else if n > hi {
        hi
    } else {
        n
    }
}

/// JS 兼容的 Math.max（NaN 传播；Rust 的 f64::max 会忽略 NaN）。
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a > b {
        a
    } else {
        b
    }
}

/// 模板字符串里的数字文本（普通数值与 JS `String(number)` 一致；
/// NaN/Infinity/-0 已特判；极端大/小数的科学计数法写法可能与 JS 不同，仅影响报错文案）。
fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == f64::INFINITY {
        return "Infinity".to_string();
    }
    if n == f64::NEG_INFINITY {
        return "-Infinity".to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }
    format!("{n}")
}

/// 各评分单元满分之和（非有限值按 0 计），再舍入到两位小数。
pub fn sum_question_full_score(questions: &[ExamQuestion]) -> f64 {
    let sum: f64 = questions
        .iter()
        .map(|q| if q.full_score.is_finite() { q.full_score } else { 0.0 })
        .sum();
    round_score(sum)
}

/// 生成安全的导出文件名片段：
/// Windows 非法字符与控制字符替换为下划线 → 连续空白收敛为单空格并 trim →
/// 去尾部点/空格 → 空则「未命名试卷」→ 截断到 80 个 UTF-16 码元。
pub fn safe_file_name(name: &str) -> String {
    let mut step1 = String::with_capacity(name.len());
    for c in name.chars() {
        let code = c as u32;
        if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || code <= 0x1f {
            step1.push('_');
        } else {
            step1.push(c);
        }
    }

    let mut step2 = String::with_capacity(step1.len());
    let mut in_ws = false;
    for c in step1.chars() {
        if is_js_whitespace(c) {
            if !in_ws {
                step2.push(' ');
                in_ws = true;
            }
        } else {
            step2.push(c);
            in_ws = false;
        }
    }

    let trimmed = js_trim(&step2);
    let trimmed = trimmed.trim_end_matches(|c| c == '.' || c == ' ');
    let base = if trimmed.is_empty() { "未命名试卷" } else { trimmed };
    truncate_utf16(base, 80).to_string()
}

/* ------------------------------------------------------------ 试卷校验 */

/// 校验结果：errors 阻止保存；warnings 只提示。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExamValidation {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

fn is_valid_question_type(t: QuestionType) -> bool {
    matches!(
        t,
        QuestionType::Choice
            | QuestionType::Judge
            | QuestionType::Fill
            | QuestionType::Short
            | QuestionType::Calc
            | QuestionType::Essay
    )
}

fn question_type_key(t: QuestionType) -> &'static str {
    match t {
        QuestionType::Choice => "choice",
        QuestionType::Judge => "judge",
        QuestionType::Fill => "fill",
        QuestionType::Short => "short",
        QuestionType::Calc => "calc",
        QuestionType::Essay => "essay",
    }
}

/// 客观题类型：选择 / 判断 / 填空。
pub fn is_objective_type(t: QuestionType) -> bool {
    matches!(
        t,
        QuestionType::Choice | QuestionType::Judge | QuestionType::Fill
    )
}

/// 校验试卷定义。errors 阻止保存；warnings 只提示（如客观题缺参考答案）。
pub fn validate_exam(exam: &ExamDefinition) -> ExamValidation {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if js_trim(&exam.id).is_empty() {
        errors.push("缺少试卷 id".to_string());
    }
    if js_trim(&exam.title).is_empty() {
        errors.push("缺少试卷名称".to_string());
    }
    if exam.questions.is_empty() {
        errors.push("试卷至少需要一道题（评分单元）".to_string());
        return ExamValidation { errors, warnings };
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut per_question: Vec<String> = Vec::new();
    for (i, q) in exam.questions.iter().enumerate() {
        let where_ = if q.question_id.is_empty() {
            format!("第 {} 个评分单元", i + 1)
        } else {
            format!("第 {} 个评分单元（{}）", i + 1, q.question_id)
        };

        let qid = js_trim(&q.question_id);
        if qid.is_empty() {
            errors.push(format!("{where_}缺少题号 id"));
        } else if !seen.insert(qid.to_string()) {
            errors.push(format!("{where_}题号重复：{qid}"));
        }

        // 未知题型在 Rust 类型层已被 QuestionType 枚举挡住（serde 反序列化即报错）；
        // 这里仍保留与 TS 同构的检查分支。
        if !is_valid_question_type(q.kind) {
            errors.push(format!("{where_}题型未知：{}", question_type_key(q.kind)));
        }
        if !q.full_score.is_finite() || q.full_score <= 0.0 {
            errors.push(format!(
                "{where_}满分必须为正数（当前 {}）",
                js_number_to_string(q.full_score)
            ));
        }
        // Rust 模型中 index 是 i64，整数性天然成立，只余正整数检查。
        if q.index < 1 {
            per_question.push(format!(
                "{where_}的 index 不是正整数（当前 {}）",
                q.index
            ));
        }
        if let Some(partial) = q.partial_score {
            if !partial.is_finite() || partial < 0.0 {
                errors.push(format!("{where_}部分得分不能为负"));
            } else if q.full_score.is_finite() && partial > q.full_score {
                errors.push(format!(
                    "{where_}部分得分（{}）不能超过满分（{}）",
                    js_number_to_string(partial),
                    js_number_to_string(q.full_score)
                ));
            }
        }
        let reference = q.reference_answer.as_deref().unwrap_or("");
        if is_objective_type(q.kind) && js_trim(reference).is_empty() {
            warnings.push(format!(
                "{where_}未填写参考答案，该单元无法本地判分，将标记为需人工处理"
            ));
        }
    }
    errors.extend(per_question);

    let sum = sum_question_full_score(&exam.questions);
    if exam.full_score.is_finite()
        && exam.full_score > 0.0
        && (sum - exam.full_score).abs() > 1e-6
    {
        errors.push(format!(
            "试卷总分 {} 与各评分单元满分之和 {} 不一致",
            js_number_to_string(exam.full_score),
            js_number_to_string(sum)
        ));
    }
    if !(exam.full_score > 0.0) {
        errors.push("试卷总分必须为正数".to_string());
    }

    ExamValidation { errors, warnings }
}

/// 保存前对整份档案的形状校验（主进程侧兜底，防止坏数据落盘）。
///
/// 注：`sheets`/`results`/`answers`/`details` 在 Rust 模型中是强类型 Vec/HashMap，
/// 非法形状与缺失字段在 serde 反序列化阶段即被拒绝，不会走到本函数。
pub fn validate_archive(archive: &ExamArchive) -> Vec<String> {
    let mut errors: Vec<String> = Vec::new();
    if archive.version != 1 {
        errors.push(format!("不支持的档案版本：{}", archive.version));
    }
    let v = validate_exam(&archive.exam);
    errors.extend(v.errors);

    let mut seen_sheet_ids: HashSet<String> = HashSet::new();
    for (i, s) in archive.sheets.iter().enumerate() {
        if js_trim(&s.id).is_empty() {
            errors.push(format!("第 {} 份答卷缺少 id", i + 1));
        } else if !seen_sheet_ids.insert(s.id.clone()) {
            errors.push(format!("答卷 id 重复：{}", s.id));
        }
        if s.exam_id != archive.exam.id {
            errors.push(format!(
                "第 {} 份答卷归属的试卷（{}）与档案不一致",
                i + 1,
                s.exam_id
            ));
        }
    }

    let mut seen_submission_ids: HashSet<String> = HashSet::new();
    for (i, r) in archive.results.iter().enumerate() {
        if js_trim(&r.submission_id).is_empty() {
            errors.push(format!("第 {} 条成绩缺少 submissionId", i + 1));
        } else if !seen_submission_ids.insert(r.submission_id.clone()) {
            errors.push(format!("成绩 submissionId 重复：{}", r.submission_id));
        }
        if !r.total.is_finite() || !r.full_total.is_finite() {
            errors.push(format!("第 {} 条成绩的总分/满分不是数字", i + 1));
        }
    }
    errors
}

/// 档案摘要（待评题次 = 所有成绩明细中 pending 为 true 的条数）。
pub fn to_exam_summary(archive: &ExamArchive) -> ExamSummary {
    let pending_count: usize = archive
        .results
        .iter()
        .map(|r| r.details.iter().filter(|d| d.pending == Some(true)).count())
        .sum();
    ExamSummary {
        id: archive.exam.id.clone(),
        title: archive.exam.title.clone(),
        subject: archive.exam.subject.clone(),
        question_count: archive.exam.questions.len(),
        full_score: archive.exam.full_score,
        sheet_count: archive.sheets.len(),
        result_count: archive.results.len(),
        pending_count,
        updated_at: archive.updated_at,
    }
}

/* ------------------------------------------------------- 客观题本地判分 */

/// 选择题作答解析结果。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChoiceParse {
    pub letters: Vec<String>,
    pub blank: bool,
    pub invalid: bool,
}

/// 解析选择题作答：接受 "AC"、"A,C"、"A、C"、"ac"、全角字母/逗号等；
/// 去掉分隔符与括号后若仍有非字母字符 → invalid（不猜）。
pub fn parse_choice_answer(raw: &str) -> ChoiceParse {
    let norm_opts = NormalizeOptions::default(); // ignoreCase / ignoreSpace / unifyPunct 全 true
    let s = normalize_answer(raw, &norm_opts);
    let mut cleaned = String::with_capacity(s.len());
    for c in s.chars() {
        let is_separator = matches!(
            c,
            ',' | '，'
                | '、'
                | ';'
                | '；'
                | '/'
                | '\\'
                | '|'
                | '('
                | '（'
                | ')'
                | '）'
                | '['
                | '【'
                | ']'
                | '】'
                | '.'
                | '。'
                | '_'
                | '-'
        ) || is_js_whitespace(c);
        if !is_separator {
            cleaned.push(c);
        }
    }
    let cleaned = cleaned.to_uppercase();
    if cleaned.is_empty() {
        return ChoiceParse {
            letters: Vec::new(),
            blank: true,
            invalid: false,
        };
    }
    if !cleaned.bytes().all(|b| b.is_ascii_uppercase()) {
        return ChoiceParse {
            letters: Vec::new(),
            blank: false,
            invalid: true,
        };
    }
    let mut chars: Vec<char> = cleaned.chars().collect();
    chars.sort_unstable();
    chars.dedup();
    ChoiceParse {
        letters: chars.into_iter().map(|c| c.to_string()).collect(),
        blank: false,
        invalid: false,
    }
}

/// 一道评分单元（客观题）的判分结果；主观题返回 None。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemScore {
    pub score: f64,
    pub comment: String,
    pub hit_points: Vec<String>,
    pub missed_points: Vec<String>,
    pub confidence: f64,
    pub review_requested: bool,
    pub local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
}

fn ungradeable(reason: &str) -> ItemScore {
    ItemScore {
        score: 0.0,
        comment: reason.to_string(),
        hit_points: Vec::new(),
        missed_points: Vec::new(),
        confidence: 0.0,
        review_requested: true,
        local: true,
        pending: None,
    }
}

/// 给一道客观题（选择/判断/填空）判分。
///
/// 规则：
/// - 选择题若配置了正数 partialScore（多选）：全对得满分；所选是标准答案的非空真子集
///   得 partialScore；含任一错误选项得 0；未作答得 0（blank，不算错，不入复核）。
/// - 单选 / 判断 / 填空：复用 objective 的归一化比对（全角、大小写、空白、
///   不可见字符、备选答案）。
/// - 标准答案为空或格式非法 → 不猜，记 0 并强制复核。
pub fn grade_objective_question(q: &ExamQuestion, student_raw: &str) -> Option<ItemScore> {
    if !is_objective_type(q.kind) {
        return None;
    }
    let full = q.full_score;
    let reference = js_trim(q.reference_answer.as_deref().unwrap_or(""));
    if reference.is_empty() {
        return Some(ungradeable("未配置参考答案，无法本地判分"));
    }

    if q.kind == QuestionType::Choice && q.partial_score.map(|p| p > 0.0).unwrap_or(false) {
        let exp = parse_choice_answer(reference);
        if exp.invalid || exp.blank {
            return Some(ungradeable(&format!("参考答案格式无法识别：「{reference}」")));
        }
        let st = parse_choice_answer(student_raw);
        if st.blank {
            return Some(ItemScore {
                score: 0.0,
                comment: "学生未作答".to_string(),
                hit_points: Vec::new(),
                missed_points: vec!["未作答".to_string()],
                confidence: 1.0,
                review_requested: false,
                local: true,
                pending: None,
            });
        }
        if st.invalid {
            let snippet = truncate_utf16(js_trim(student_raw), 20);
            return Some(ItemScore {
                score: 0.0,
                comment: format!("学生答案「{snippet}」含无法识别的字符，需人工确认"),
                hit_points: Vec::new(),
                missed_points: Vec::new(),
                confidence: 0.5,
                review_requested: true,
                local: true,
                pending: None,
            });
        }
        let expected_text = exp.letters.join("");
        let student_text = st.letters.join("");
        if student_text == expected_text {
            return Some(ItemScore {
                score: full,
                comment: format!("全部选对（{student_text}）"),
                hit_points: vec![format!("选出全部正确选项 {expected_text}")],
                missed_points: Vec::new(),
                confidence: 1.0,
                review_requested: false,
                local: true,
                pending: None,
            });
        }
        let subset = st.letters.iter().all(|l| exp.letters.contains(l));
        if subset {
            let partial = clamp(q.partial_score.unwrap_or(0.0), 0.0, full);
            let missed: String = exp
                .letters
                .iter()
                .filter(|l| !st.letters.contains(l))
                .cloned()
                .collect::<Vec<String>>()
                .join("");
            return Some(ItemScore {
                score: round_score(partial),
                comment: format!(
                    "选对但不全（{student_text}，标准答案 {expected_text}），得 {} 分",
                    js_number_to_string(partial)
                ),
                hit_points: vec![format!("选对但不全（{student_text}）")],
                missed_points: vec![format!("漏选 {missed}")],
                confidence: 1.0,
                review_requested: false,
                local: true,
                pending: None,
            });
        }
        return Some(ItemScore {
            score: 0.0,
            comment: format!("有错选（{student_text}，标准答案 {expected_text}）"),
            hit_points: Vec::new(),
            missed_points: vec![format!("有错选（{student_text}）")],
            confidence: 1.0,
            review_requested: false,
            local: true,
            pending: None,
        });
    }

    let cmp = compare_objective(
        student_raw,
        reference,
        &CompareOptions {
            acceptable: q.acceptable_answers.clone().unwrap_or_default(),
            ..Default::default()
        },
    );
    let f = to_detail_fields(&cmp);
    let scaled = f.score * full;
    let scaled = if scaled.is_nan() || scaled == 0.0 {
        0.0
    } else {
        scaled
    };
    Some(ItemScore {
        score: round_score(scaled),
        comment: f.comment,
        hit_points: f.hit_points,
        missed_points: f.missed_points,
        confidence: f.confidence,
        review_requested: f.review_requested,
        local: true,
        pending: None,
    })
}

/* ------------------------------------------------------- 整卷判分与汇总 */

/// 整卷判分结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GradeSheetOutcome {
    pub result: StudentResult,
    /// 待人工评分的主观题 id
    pub pending: Vec<String>,
    /// 建议复核的题 id（含待评）
    pub review: Vec<String>,
}

/// 整卷判分选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct GradeSheetOptions<'a> {
    /// AI 分（按题号索引）；只给主观题用。
    pub ai_grades: Option<&'a HashMap<String, GradeResult>>,
    /// 已有结果：其中**人工改过或人工确认过**（adjustments 非空）的明细会被保留，
    /// 防止老师改完分后重跑批量评分把人工结论冲掉。
    pub existing: Option<&'a StudentResult>,
    /// 当前时间（毫秒时间戳），缺省用 `now_ms()`。
    pub now: Option<i64>,
}

struct ResultBase {
    submission_id: String,
    name: String,
    exam_no: String,
    graded_at: i64,
}

fn finalize_result(
    exam: &ExamDefinition,
    base: ResultBase,
    details: Vec<GradingDetail>,
) -> StudentResult {
    let total_raw: f64 = details
        .iter()
        .map(|d| if d.score.is_finite() { d.score } else { 0.0 })
        .sum();
    let total = round_score(total_raw);
    let full_total_raw: f64 = details.iter().map(|d| d.full_score).sum();
    let full_total = round_score(full_total_raw);
    let pending_count = details.iter().filter(|d| d.pending == Some(true)).count();
    let review_count = details.iter().filter(|d| d.review_requested).count();
    let mut parts: Vec<String> = Vec::new();
    if pending_count > 0 {
        parts.push(format!("{pending_count} 题待评"));
    }
    if review_count > 0 {
        parts.push(format!("{review_count} 题需复核"));
    }
    StudentResult {
        submission_id: base.submission_id,
        name: base.name,
        exam_no: base.exam_no,
        details,
        total,
        full_total: if full_total > 0.0 {
            full_total
        } else {
            exam.full_score
        },
        comment: parts.join("，"),
        graded_at: base.graded_at,
    }
}

/// 给一份答卷判分（纯函数）。
///
/// 逐个评分单元：
/// - 已有人工调整的明细原样保留（口径 3）。
/// - 客观题本地判分（零网络）。
/// - 主观题有 AI 分则用 AI 分（夹取到 [0, 满分]）；否则记为「待评」。
pub fn grade_exam_sheet(
    sheet: &AnswerSheet,
    exam: &ExamDefinition,
    opts: &GradeSheetOptions<'_>,
) -> GradeSheetOutcome {
    let now = opts.now.unwrap_or_else(now_ms);
    let mut existing_by_id: HashMap<&str, &GradingDetail> = HashMap::new();
    if let Some(existing) = opts.existing {
        for d in &existing.details {
            existing_by_id.insert(d.question_id.as_str(), d);
        }
    }

    let mut ordered: Vec<&ExamQuestion> = exam.questions.iter().collect();
    ordered.sort_by(|a, b| a.index.cmp(&b.index));
    let mut details: Vec<GradingDetail> = Vec::with_capacity(ordered.len());

    for q in ordered {
        // 已有结果中人工改过或确认过的明细优先保留，且以当前试卷的题号/index/题型/满分为准
        if let Some(prev) = existing_by_id.get(q.question_id.as_str()).copied() {
            if prev.adjustments.as_ref().map(|a| !a.is_empty()).unwrap_or(false) {
                let mut kept = prev.clone();
                kept.question_id = q.question_id.clone();
                kept.index = q.index;
                kept.kind = q.kind;
                kept.full_score = q.full_score;
                details.push(kept);
                continue;
            }
        }

        let student_text = sheet
            .answers
            .get(&q.question_id)
            .map(|s| s.as_str())
            .unwrap_or("");
        if let Some(item) = grade_objective_question(q, student_text) {
            details.push(GradingDetail {
                question_id: q.question_id.clone(),
                index: q.index,
                kind: q.kind,
                score: item.score,
                full_score: q.full_score,
                comment: item.comment,
                hit_points: item.hit_points,
                missed_points: item.missed_points,
                local: Some(item.local),
                confidence: item.confidence,
                review_requested: item.review_requested,
                pending: item.pending,
                adjustments: None,
                original_score: None,
            });
            continue;
        }

        // 主观题
        if let Some(ai) = opts.ai_grades.and_then(|m| m.get(&q.question_id)) {
            if ai.ungradable != Some(true) {
                let confidence = if ai.confidence.is_finite() {
                    clamp(ai.confidence, 0.0, 1.0)
                } else {
                    0.0
                };
                let review_requested = ai.review_requested || confidence < 0.75;
                let raw_score = if ai.score.is_finite() { ai.score } else { 0.0 };
                let score = round_score(clamp(raw_score, 0.0, q.full_score));
                details.push(GradingDetail {
                    question_id: q.question_id.clone(),
                    index: q.index,
                    kind: q.kind,
                    score,
                    full_score: q.full_score,
                    comment: if ai.comment.is_empty() {
                        "AI 评分".to_string()
                    } else {
                        ai.comment.clone()
                    },
                    hit_points: ai.hit_points.clone(),
                    missed_points: ai.missed_points.clone(),
                    local: Some(false),
                    confidence,
                    review_requested,
                    pending: None,
                    adjustments: None,
                    original_score: None,
                });
                continue;
            }
        }

        details.push(GradingDetail {
            question_id: q.question_id.clone(),
            index: q.index,
            kind: q.kind,
            score: 0.0,
            full_score: q.full_score,
            comment: "未评分：主观题需人工评分（或配置 AI 后重试）".to_string(),
            hit_points: Vec::new(),
            missed_points: Vec::new(),
            local: Some(false),
            confidence: 0.0,
            review_requested: true,
            pending: Some(true),
            adjustments: None,
            original_score: None,
        });
    }

    let pending: Vec<String> = details
        .iter()
        .filter(|d| d.pending == Some(true))
        .map(|d| d.question_id.clone())
        .collect();
    let review: Vec<String> = details
        .iter()
        .filter(|d| d.review_requested)
        .map(|d| d.question_id.clone())
        .collect();
    let result = finalize_result(
        exam,
        ResultBase {
            submission_id: sheet.id.clone(),
            name: sheet.name.clone(),
            exam_no: sheet.exam_no.clone(),
            graded_at: now,
        },
        details,
    );
    GradeSheetOutcome {
        result,
        pending,
        review,
    }
}

/* ------------------------------------------------------- 人工改分 / 确认 */

/// 人工改分 / 确认的结果（对应 TS 的 `ManualOutcome` 可辨识联合）。
#[derive(Debug, Clone)]
pub enum ManualOutcome {
    Ok {
        result: StudentResult,
        detail: GradingDetail,
    },
    Err {
        error: String,
    },
}

/// 人工改分 / 确认的选项。
#[derive(Debug, Clone, Default)]
pub struct ManualScoreOptions {
    pub note: Option<String>,
    pub by: Option<String>,
    /// 留痕时间戳（毫秒）；缺省用 `now_ms()`。注意 `result.gradedAt` 始终是当前时间。
    pub now: Option<i64>,
}

/// `confirm_detail` 与 `apply_manual_score` 共用同形状的选项。
pub type ConfirmOptions = ManualScoreOptions;

fn replace_detail(
    exam: &ExamDefinition,
    result: &StudentResult,
    next_detail: GradingDetail,
) -> StudentResult {
    let target_id = next_detail.question_id.clone();
    let details: Vec<GradingDetail> = result
        .details
        .iter()
        .map(|d| {
            if d.question_id == target_id {
                next_detail.clone()
            } else {
                d.clone()
            }
        })
        .collect();
    finalize_result(
        exam,
        ResultBase {
            submission_id: result.submission_id.clone(),
            name: result.name.clone(),
            exam_no: result.exam_no.clone(),
            graded_at: now_ms(),
        },
        details,
    )
}

/// 人工给分（覆盖自动分/待评），留痕到 adjustments；超出 [0, 满分] 拒绝。
pub fn apply_manual_score(
    result: &StudentResult,
    exam: &ExamDefinition,
    question_id: &str,
    score: f64,
    opts: &ManualScoreOptions,
) -> ManualOutcome {
    let q = match exam.questions.iter().find(|x| x.question_id == question_id) {
        Some(q) => q,
        None => {
            return ManualOutcome::Err {
                error: format!("找不到题号 {question_id}"),
            }
        }
    };
    let d = match result.details.iter().find(|x| x.question_id == question_id) {
        Some(d) => d,
        None => {
            return ManualOutcome::Err {
                error: format!("找不到题号 {question_id}"),
            }
        }
    };
    if !score.is_finite() {
        return ManualOutcome::Err {
            error: "分数必须是数字".to_string(),
        };
    }
    if score < 0.0 || score > q.full_score + 1e-9 {
        return ManualOutcome::Err {
            error: format!(
                "分数必须在 0 ~ {} 之间（收到 {}）",
                js_number_to_string(q.full_score),
                js_number_to_string(score)
            ),
        };
    }
    let to = round_score(clamp(score, 0.0, q.full_score));
    let note = js_trim(opts.note.as_deref().unwrap_or("")).to_string();
    let rec = ScoreAdjustment {
        at: opts.now.unwrap_or_else(now_ms),
        from: d.score,
        to,
        note: note.clone(),
        by: opts.by.as_ref().filter(|b| !b.is_empty()).cloned(),
    };
    let mut adjustments = d.adjustments.clone().unwrap_or_default();
    adjustments.push(rec);

    let mut next = d.clone();
    next.score = to;
    next.comment = if note.is_empty() {
        "人工评分".to_string()
    } else {
        format!("人工评分：{note}")
    };
    next.hit_points = Vec::new();
    next.missed_points = if to <= 0.0 {
        vec!["人工判定 0 分".to_string()]
    } else {
        Vec::new()
    };
    next.confidence = 1.0;
    next.review_requested = false;
    next.pending = Some(false);
    next.local = Some(false);
    next.original_score = d.original_score.or(Some(d.score));
    next.adjustments = Some(adjustments);

    let next_result = replace_detail(exam, result, next.clone());
    ManualOutcome::Ok {
        result: next_result,
        detail: next,
    }
}

/// 人工确认某题分数无误（不改分，只清复核标记）；待评题不能直接确认。
pub fn confirm_detail(
    result: &StudentResult,
    exam: &ExamDefinition,
    question_id: &str,
    opts: &ManualScoreOptions,
) -> ManualOutcome {
    if !exam.questions.iter().any(|x| x.question_id == question_id) {
        return ManualOutcome::Err {
            error: format!("找不到题号 {question_id}"),
        };
    }
    let d = match result.details.iter().find(|x| x.question_id == question_id) {
        Some(d) => d,
        None => {
            return ManualOutcome::Err {
                error: format!("找不到题号 {question_id}"),
            }
        }
    };
    if d.pending == Some(true) {
        return ManualOutcome::Err {
            error: "该题尚未评分，请先给分再确认".to_string(),
        };
    }
    let trimmed = js_trim(opts.note.as_deref().unwrap_or(""));
    let note = if trimmed.is_empty() {
        "人工确认分数无误".to_string()
    } else {
        trimmed.to_string()
    };
    let rec = ScoreAdjustment {
        at: opts.now.unwrap_or_else(now_ms),
        from: d.score,
        to: d.score,
        note,
        by: opts.by.as_ref().filter(|b| !b.is_empty()).cloned(),
    };
    let mut next = d.clone();
    next.confidence = js_max(d.confidence, 0.75);
    next.review_requested = false;
    let mut adjustments = d.adjustments.clone().unwrap_or_default();
    adjustments.push(rec);
    next.adjustments = Some(adjustments);

    let next_result = replace_detail(exam, result, next.clone());
    ManualOutcome::Ok {
        result: next_result,
        detail: next,
    }
}

/* ------------------------------------------------------------ 排名 */

/// 带名次的成绩：同分同名次，下一名跳跃（1,2,2,4）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RankedResult {
    pub rank: usize,
    pub result: StudentResult,
}

/// 自然数字序比较（对应 `localeCompare(..., 'zh-CN', { numeric: true })` 的常用部分）：
/// 连续 ASCII 数字按数值比较（忽略前导零差异），其余字符按 Unicode 码点比较。
///
/// 已知差异：std 无 ICU，中文姓名等非 ASCII 文本的拼音排序与 zh-CN 排序规则不一致；
/// 对纯数字考号（如 001/002/2/10）与 ASCII 文本行为一致。
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let mut da = String::new();
                    while let Some(c) = ai.peek().copied() {
                        if c.is_ascii_digit() {
                            da.push(c);
                            ai.next();
                        } else {
                            break;
                        }
                    }
                    let mut db = String::new();
                    while let Some(c) = bi.peek().copied() {
                        if c.is_ascii_digit() {
                            db.push(c);
                            bi.next();
                        } else {
                            break;
                        }
                    }
                    let na = da.trim_start_matches('0');
                    let nb = db.trim_start_matches('0');
                    let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    // 数值相等（含前导零差异）→ 继续比较后续字符
                } else {
                    ai.next();
                    bi.next();
                    if ca != cb {
                        return ca.cmp(&cb);
                    }
                }
            }
        }
    }
}

/// 按总分降序排名（同分同名次；同分按考号、姓名稳定排序）。
pub fn rank_results(results: &[StudentResult]) -> Vec<RankedResult> {
    let mut sorted: Vec<&StudentResult> = results.iter().collect();
    sorted.sort_by(|a, b| {
        let diff = b.total - a.total;
        if diff.abs() > 1e-9 {
            return if diff > 0.0 {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        let by_no = natural_cmp(&a.exam_no, &b.exam_no);
        if by_no != Ordering::Equal {
            return by_no;
        }
        natural_cmp(&a.name, &b.name)
    });

    let mut out: Vec<RankedResult> = Vec::with_capacity(sorted.len());
    let mut prev_total: Option<f64> = None;
    let mut prev_rank: usize = 0;
    for (i, r) in sorted.into_iter().enumerate() {
        let is_tie = match prev_total {
            Some(pt) => (r.total - pt).abs() <= 1e-9,
            None => false,
        };
        let rank = if is_tie {
            prev_rank
        } else {
            prev_rank = i + 1;
            prev_total = Some(r.total);
            prev_rank
        };
        out.push(RankedResult {
            rank,
            result: r.clone(),
        });
    }
    out
}

/* ------------------------------------------------------- 答卷 CSV 导入 */

/// 解析一行 CSV（支持双引号包裹与 "" 转义；不处理跨行字段）。
/// 同样接受制表符作为分隔符；每个单元格做 trim。
pub fn parse_csv_line(line: &str) -> Vec<String> {
    let cells = parse_csv_line_raw(line);
    cells.iter().map(|c| js_trim(c).to_string()).collect()
}

fn parse_csv_line_raw(line: &str) -> Vec<String> {
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut it = line.chars().peekable();
    while let Some(ch) = it.next() {
        if quoted {
            if ch == '"' {
                if it.peek() == Some(&'"') {
                    it.next();
                    cur.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            quoted = true;
        } else if ch == ',' || ch == '\t' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur);
    cells
}

/// 需要引号包裹的 CSV 单元格；内部双引号写两遍。
pub fn csv_cell(s: &str) -> String {
    if s.chars().any(|c| matches!(c, '"' | ',' | '\n' | '\r' | '\t')) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// 答卷 CSV 导入结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SheetImportOutcome {
    pub sheets: Vec<AnswerSheet>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// 答卷 CSV 导入选项。
#[derive(Debug, Clone, Default)]
pub struct SheetImportOptions {
    pub now: Option<i64>,
    pub id_prefix: Option<String>,
}

/// 把粘贴的答卷表格解析成 `AnswerSheet`。
///
/// 格式（首行表头）：
///   姓名,考号,1,2,...,17-1,...
///   张三,001,B,D,...,叶绿体类囊体薄膜,...
/// 表头里的题目列必须与试卷的 questionId（或显示题号 label）对应；
/// 无法识别的列只警告不猜。重复考号、缺姓名/考号按行报错。
pub fn parse_answer_sheet_csv(
    text: &str,
    exam: &ExamDefinition,
    opts: &SheetImportOptions,
) -> SheetImportOutcome {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut sheets: Vec<AnswerSheet> = Vec::new();
    let now = opts.now.unwrap_or_else(now_ms);
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // 对齐 JS `split(/\r?\n/)`：保留末尾空行，只剥掉 `\n` 前紧邻的一个 `\r`
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    let header_idx = match lines.iter().position(|l| !js_trim(l).is_empty()) {
        Some(i) => i,
        None => {
            return SheetImportOutcome {
                sheets,
                errors: vec!["没有可解析的内容".to_string()],
                warnings,
            }
        }
    };
    let header = parse_csv_line(lines[header_idx]);
    let name_col = header
        .iter()
        .position(|h| h == "姓名" || h.contains("姓名"));
    let exam_no_col = header
        .iter()
        .position(|h| h == "考号" || h == "准考证号" || h.contains("考号"));
    let (name_col, exam_no_col) = match (name_col, exam_no_col) {
        (Some(n), Some(e)) => (n, e),
        _ => {
            return SheetImportOutcome {
                sheets,
                errors: vec![format!(
                    "第 {} 行必须是表头，且包含「姓名」与「考号」两列",
                    header_idx + 1
                )],
                warnings,
            }
        }
    };

    // 题目列映射：questionId 精确优先，其次 label
    let by_id: HashSet<&str> = exam
        .questions
        .iter()
        .map(|q| q.question_id.as_str())
        .collect();
    let mut by_label: HashMap<&str, &str> = HashMap::new();
    for q in &exam.questions {
        if let Some(label) = q.label.as_deref() {
            if !label.is_empty() {
                by_label.insert(label, q.question_id.as_str());
            }
        }
    }
    let mut col_to_qid: Vec<(usize, String)> = Vec::new();
    for (c, h) in header.iter().enumerate() {
        if c == name_col || c == exam_no_col {
            continue;
        }
        if h.is_empty() {
            continue;
        }
        let qid: Option<&str> = if by_id.contains(h.as_str()) {
            Some(h.as_str())
        } else {
            by_label.get(h.as_str()).copied()
        };
        match qid {
            Some(qid) if !qid.is_empty() => col_to_qid.push((c, qid.to_string())),
            _ => warnings.push(format!(
                "表头第 {} 列「{}」不是本试卷的题号，已忽略",
                c + 1,
                h
            )),
        }
    }
    if col_to_qid.is_empty() {
        errors.push("表头里没有任何与试卷题号对应的列，无法导入答案".to_string());
        return SheetImportOutcome {
            sheets,
            errors,
            warnings,
        };
    }

    let mut seen_no: HashMap<String, usize> = HashMap::new();
    let prefix = opts.id_prefix.clone().unwrap_or_else(|| "S".to_string());
    let mut n: usize = 0;
    for li in (header_idx + 1)..lines.len() {
        let raw = lines[li];
        if js_trim(raw).is_empty() {
            continue;
        }
        let line_no = li + 1;
        let cells = parse_csv_line(raw);
        let name = js_trim(cells.get(name_col).map(|s| s.as_str()).unwrap_or("")).to_string();
        let exam_no = js_trim(cells.get(exam_no_col).map(|s| s.as_str()).unwrap_or("")).to_string();
        if name.is_empty() {
            errors.push(format!("第 {line_no} 行：缺少姓名"));
            continue;
        }
        if exam_no.is_empty() {
            errors.push(format!("第 {line_no} 行（{name}）：缺少考号"));
            continue;
        }
        if let Some(dup) = seen_no.get(&exam_no) {
            errors.push(format!("第 {line_no} 行：考号 {exam_no} 与第 {dup} 行重复"));
            continue;
        }
        seen_no.insert(exam_no.clone(), line_no);

        let mut answers: HashMap<String, String> = HashMap::new();
        for (c, qid) in &col_to_qid {
            let v = js_trim(cells.get(*c).map(|s| s.as_str()).unwrap_or(""));
            if !v.is_empty() {
                answers.insert(qid.clone(), v.to_string());
            }
        }
        if answers.is_empty() {
            warnings.push(format!("第 {line_no} 行（{name}）：没有任何作答内容"));
        }
        n += 1;
        sheets.push(AnswerSheet {
            id: format!("{prefix}-{now}-{n}"),
            exam_id: exam.id.clone(),
            name,
            exam_no,
            answers,
            source: "paste".to_string(),
            file_name: None,
            imported_at: now,
            updated_at: now,
        });
    }
    if sheets.is_empty() && errors.is_empty() {
        errors.push("表头之后没有任何数据行".to_string());
    }
    SheetImportOutcome {
        sheets,
        errors,
        warnings,
    }
}

/// 生成可照抄的答卷导入示例（表头 + 1 行示例作答）。
pub fn format_answer_sheet_example(exam: &ExamDefinition) -> String {
    let header = std::iter::once("姓名".to_string())
        .chain(std::iter::once("考号".to_string()))
        .chain(exam.questions.iter().map(|q| q.question_id.clone()))
        .map(|c| csv_cell(&c))
        .collect::<Vec<String>>()
        .join(",");
    let cells: Vec<String> = exam
        .questions
        .iter()
        .map(|q| match q.kind {
            QuestionType::Choice | QuestionType::Fill => {
                q.reference_answer.clone().unwrap_or_default()
            }
            _ => "（在此填写学生答案）".to_string(),
        })
        .collect();
    let row = std::iter::once("示例学生".to_string())
        .chain(std::iter::once("2024001".to_string()))
        .chain(cells)
        .map(|c| csv_cell(&c))
        .collect::<Vec<String>>()
        .join(",");
    format!("{header}\n{row}")
}

/// 创建手工空答卷的输入。
#[derive(Debug, Clone, Default)]
pub struct CreateSheetInput {
    pub name: String,
    pub exam_no: String,
    pub answers: Option<HashMap<String, String>>,
}

/// 生成 6 位 base36 随机串（用 uuid v4 的随机位替代 `Math.random().toString(36).slice(2, 8)`）。
fn random_base36(len: usize) -> String {
    let mut n = u128::from_be_bytes(*uuid::Uuid::new_v4().as_bytes());
    let mut buf = vec![b'0'; len];
    for slot in buf.iter_mut().rev() {
        let d = (n % 36) as u8;
        *slot = if d < 10 { b'0' + d } else { b'a' + (d - 10) };
        n /= 36;
    }
    String::from_utf8(buf).unwrap_or_default()
}

/// 创建一份空答卷（手工添加）。
///
/// TS 版的 `now = Date.now()` 默认值在 Rust 里由调用方传入（可用 `model::now_ms()`）。
pub fn create_empty_sheet(
    exam: &ExamDefinition,
    input: &CreateSheetInput,
    now: i64,
) -> AnswerSheet {
    AnswerSheet {
        id: format!("S-{now}-{}", random_base36(6)),
        exam_id: exam.id.clone(),
        name: js_trim(&input.name).to_string(),
        exam_no: js_trim(&input.exam_no).to_string(),
        answers: input.answers.clone().unwrap_or_default(),
        source: "manual".to_string(),
        file_name: None,
        imported_at: now,
        updated_at: now,
    }
}

/// 题目按大题分组的视图。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionGroup {
    pub key: String,
    pub section: String,
    pub items: Vec<ExamQuestion>,
}

/// 题目按大题分组的视图（纯函数，界面与校验共用）。
/// 按 index 升序排列；key 取 parent（存在时）否则 questionId；分组顺序按首次出现。
pub fn group_questions(questions: &[ExamQuestion]) -> Vec<QuestionGroup> {
    let mut sorted: Vec<&ExamQuestion> = questions.iter().collect();
    sorted.sort_by(|a, b| a.index.cmp(&b.index));

    let mut groups: Vec<QuestionGroup> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for q in sorted {
        let key = q
            .parent
            .clone()
            .unwrap_or_else(|| q.question_id.clone());
        if let Some(&pos) = index.get(&key) {
            groups[pos].items.push(q.clone());
        } else {
            let pos = groups.len();
            index.insert(key.clone(), pos);
            groups.push(QuestionGroup {
                key,
                section: q.section.clone().unwrap_or_else(|| "未分组".to_string()),
                items: vec![q.clone()],
            });
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    /* ---------------------------------------------------------------- 工厂 */

    fn mk_exam(questions: Vec<ExamQuestion>) -> ExamDefinition {
        let full_score = questions.iter().map(|q| q.full_score).sum();
        ExamDefinition {
            id: "T-1".to_string(),
            title: "测试试卷".to_string(),
            subject: "生物学".to_string(),
            full_score,
            questions,
            created_at: 1,
            updated_at: 1,
            source: None,
            note: None,
        }
    }

    fn mk_grade(f: impl FnOnce(&mut GradeResult)) -> GradeResult {
        let mut g = GradeResult {
            score: 0.0,
            comment: String::new(),
            hit_points: Vec::new(),
            missed_points: Vec::new(),
            confidence: 0.0,
            review_requested: false,
            warnings: Vec::new(),
            prompt_version: "test".to_string(),
            prompt_hash: "test".to_string(),
            ..Default::default()
        };
        f(&mut g);
        g
    }

    fn q_single() -> ExamQuestion {
        ExamQuestion {
            question_id: "1".to_string(),
            label: Some("1".to_string()),
            index: 1,
            kind: QuestionType::Choice,
            full_score: 2.0,
            reference_answer: Some("B".to_string()),
            ..Default::default()
        }
    }

    fn q_multi() -> ExamQuestion {
        ExamQuestion {
            question_id: "13".to_string(),
            label: Some("13".to_string()),
            index: 2,
            kind: QuestionType::Choice,
            full_score: 4.0,
            reference_answer: Some("AC".to_string()),
            partial_score: Some(2.0),
            ..Default::default()
        }
    }

    fn q_short() -> ExamQuestion {
        ExamQuestion {
            question_id: "17-1".to_string(),
            label: Some("17(1)".to_string()),
            parent: Some("17".to_string()),
            index: 3,
            kind: QuestionType::Short,
            full_score: 2.0,
            reference_answer: Some("叶绿体类囊体薄膜".to_string()),
            ..Default::default()
        }
    }

    fn q_short2() -> ExamQuestion {
        ExamQuestion {
            question_id: "17-2".to_string(),
            label: Some("17(2)".to_string()),
            parent: Some("17".to_string()),
            index: 4,
            kind: QuestionType::Short,
            full_score: 4.0,
            reference_answer: Some("ATP；H2O".to_string()),
            ..Default::default()
        }
    }

    fn answers_of(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn mk_sheet(id: &str, name: &str, exam_no: &str, answers: &[(&str, &str)]) -> AnswerSheet {
        AnswerSheet {
            id: id.to_string(),
            exam_id: "T-1".to_string(),
            name: name.to_string(),
            exam_no: exam_no.to_string(),
            answers: answers_of(answers),
            source: "paste".to_string(),
            file_name: None,
            imported_at: 1,
            updated_at: 1,
        }
    }

    fn mk_detail(f: impl FnOnce(&mut GradingDetail)) -> GradingDetail {
        let mut d = GradingDetail {
            question_id: "Q1".to_string(),
            index: 1,
            kind: QuestionType::Choice,
            score: 2.0,
            full_score: 2.0,
            comment: String::new(),
            hit_points: Vec::new(),
            missed_points: Vec::new(),
            local: None,
            confidence: 1.0,
            review_requested: false,
            pending: None,
            adjustments: None,
            original_score: None,
        };
        f(&mut d);
        d
    }

    fn mk_result(f: impl FnOnce(&mut StudentResult)) -> StudentResult {
        let mut r = StudentResult {
            submission_id: "S1".to_string(),
            name: "学生".to_string(),
            exam_no: "001".to_string(),
            details: Vec::new(),
            total: 0.0,
            full_total: 100.0,
            comment: String::new(),
            graded_at: 1,
        };
        f(&mut r);
        r
    }

    fn unwrap_ok(out: ManualOutcome) -> (StudentResult, GradingDetail) {
        match out {
            ManualOutcome::Ok { result, detail } => (result, detail),
            ManualOutcome::Err { error } => panic!("预期成功，实际失败：{error}"),
        }
    }

    fn unwrap_err(out: ManualOutcome) -> String {
        match out {
            ManualOutcome::Err { error } => error,
            ManualOutcome::Ok { .. } => panic!("预期失败，实际成功"),
        }
    }

    /* ------------------------------------------------------- 客观题判分 */

    /// 选择题解析：去分隔符、全角、括号并排序去重
    #[test]
    fn parse_choice_answer_separators_fullwidth_brackets() {
        assert_eq!(
            parse_choice_answer(" C、A "),
            ChoiceParse {
                letters: vec!["A".into(), "C".into()],
                blank: false,
                invalid: false
            }
        );
        assert_eq!(
            parse_choice_answer("（AC）"),
            ChoiceParse {
                letters: vec!["A".into(), "C".into()],
                blank: false,
                invalid: false
            }
        );
        assert_eq!(
            parse_choice_answer("a c d"),
            ChoiceParse {
                letters: vec!["A".into(), "C".into(), "D".into()],
                blank: false,
                invalid: false
            }
        );
        // 重复字母去重
        assert_eq!(parse_choice_answer("A,A,C").letters, vec!["A", "C"]);
    }

    /// 空串/空白 → blank；含非字母 → invalid
    #[test]
    fn parse_choice_answer_blank_and_invalid() {
        assert!(parse_choice_answer("   ").blank);
        assert_eq!(
            parse_choice_answer("A1"),
            ChoiceParse {
                letters: vec![],
                blank: false,
                invalid: true
            }
        );
        assert_eq!(
            parse_choice_answer("A?"),
            ChoiceParse {
                letters: vec![],
                blank: false,
                invalid: true
            }
        );
    }

    /// 单选答对得满分，判分为本地判定
    #[test]
    fn grade_single_choice_correct_and_local() {
        let r = grade_objective_question(&q_single(), "b").unwrap();
        assert_eq!(r.score, 2.0);
        assert!(r.local);
        assert_eq!(r.confidence, 1.0);
        assert!(!r.review_requested);
        assert_eq!(r.pending, None);
        assert_eq!(r.comment, "与标准答案一致");
    }

    /// 单选答错得 0 分，不需要复核
    #[test]
    fn grade_single_choice_wrong_no_review() {
        let r = grade_objective_question(&q_single(), "A").unwrap();
        assert_eq!(r.score, 0.0);
        assert!(!r.review_requested);
        assert_eq!(r.confidence, 1.0);
    }

    /// 未作答得 0 分且注明未作答（不算错）
    #[test]
    fn grade_blank_student() {
        let r = grade_objective_question(&q_single(), "").unwrap();
        assert_eq!(r.score, 0.0);
        assert!(r.comment.contains("未作答"));
        assert_eq!(r.comment, "学生未作答");
        assert!(!r.review_requested);
        assert_eq!(r.confidence, 1.0);
    }

    /// 多选题全部选对得 4 分（顺序无关、忽略分隔）
    #[test]
    fn grade_multi_choice_all_correct() {
        assert_eq!(grade_objective_question(&q_multi(), "CA").unwrap().score, 4.0);
        assert_eq!(grade_objective_question(&q_multi(), "A,C").unwrap().score, 4.0);
        let r = grade_objective_question(&q_multi(), "CA").unwrap();
        assert_eq!(r.comment, "全部选对（AC）");
        assert_eq!(r.hit_points, vec!["选出全部正确选项 AC".to_string()]);
        assert!(r.missed_points.is_empty());
        assert!(!r.review_requested);
    }

    /// 多选题选对但不全得部分分 2 分
    #[test]
    fn grade_multi_choice_partial() {
        let r = grade_objective_question(&q_multi(), "A").unwrap();
        assert_eq!(r.score, 2.0);
        assert!(!r.review_requested);
        assert_eq!(r.missed_points.join(""), "漏选 C");
        assert_eq!(r.hit_points, vec!["选对但不全（A）".to_string()]);
        assert_eq!(r.comment, "选对但不全（A，标准答案 AC），得 2 分");
    }

    /// 多选题有错选得 0 分（即使含正确选项）
    #[test]
    fn grade_multi_choice_wrong_selection() {
        assert_eq!(grade_objective_question(&q_multi(), "AD").unwrap().score, 0.0);
        assert_eq!(grade_objective_question(&q_multi(), "ACD").unwrap().score, 0.0);
        assert_eq!(grade_objective_question(&q_multi(), "B").unwrap().score, 0.0);
        let r = grade_objective_question(&q_multi(), "AD").unwrap();
        assert_eq!(r.comment, "有错选（AD，标准答案 AC）");
        assert_eq!(r.missed_points, vec!["有错选（AD）".to_string()]);
        assert!(!r.review_requested);
    }

    /// 多选题未作答得 0 分且无需复核；非法字符判 0 并要求复核
    #[test]
    fn grade_multi_choice_blank_and_invalid() {
        let blank = grade_objective_question(&q_multi(), "").unwrap();
        assert_eq!(blank.score, 0.0);
        assert!(!blank.review_requested);
        assert_eq!(blank.missed_points, vec!["未作答".to_string()]);

        let bad = grade_objective_question(&q_multi(), "A?").unwrap();
        assert_eq!(bad.score, 0.0);
        assert!(bad.review_requested);
        assert_eq!(bad.confidence, 0.5);
        assert_eq!(bad.comment, "学生答案「A?」含无法识别的字符，需人工确认");
    }

    /// 缺参考答案时不猜：得 0 分并强制复核
    #[test]
    fn grade_missing_reference_forces_review() {
        let mut q = q_single();
        q.reference_answer = Some(String::new());
        let r = grade_objective_question(&q, "B").unwrap();
        assert_eq!(r.score, 0.0);
        assert!(r.review_requested);
        assert!(r.comment.contains("参考答案"));
        assert_eq!(r.confidence, 0.0);

        let mut q = q_single();
        q.reference_answer = None;
        let r = grade_objective_question(&q, "B").unwrap();
        assert_eq!(r.score, 0.0);
        assert!(r.review_requested);

        // 多选参考答案本身格式非法
        let mut q = q_multi();
        q.reference_answer = Some("A1".to_string());
        let r = grade_objective_question(&q, "A").unwrap();
        assert_eq!(r.score, 0.0);
        assert!(r.review_requested);
        assert_eq!(r.comment, "参考答案格式无法识别：「A1」");
    }

    /// 主观题返回 null（由上层决定 AI 或待评）
    #[test]
    fn grade_subjective_returns_none() {
        assert!(grade_objective_question(&q_short(), "叶绿体类囊体薄膜").is_none());
    }

    /// 填空题（fill）走本地比对，支持备选答案
    #[test]
    fn grade_fill_uses_local_compare_and_acceptable() {
        let mut q = q_short();
        q.kind = QuestionType::Fill;
        q.acceptable_answers = Some(vec!["类囊体薄膜".to_string()]);
        assert_eq!(grade_objective_question(&q, "叶绿体类囊体薄膜").unwrap().score, 2.0);
        let alt = grade_objective_question(&q, "类囊体薄膜").unwrap();
        assert_eq!(alt.score, 2.0);
        assert!(alt.comment.contains("备选答案"));
        assert!(alt.local);
        assert_eq!(grade_objective_question(&q, "线粒体基质").unwrap().score, 0.0);
    }

    /// 判断题也走本地比对
    #[test]
    fn grade_judge_uses_local_compare() {
        let q = ExamQuestion {
            question_id: "J1".to_string(),
            index: 1,
            kind: QuestionType::Judge,
            full_score: 1.0,
            reference_answer: Some("正确".to_string()),
            ..Default::default()
        };
        assert_eq!(grade_objective_question(&q, "正确").unwrap().score, 1.0);
        assert_eq!(grade_objective_question(&q, "错误").unwrap().score, 0.0);
    }

    /// 选择题 partialScore 非正数时不走多选规则，退回普通归一化比对
    #[test]
    fn grade_choice_partial_score_not_positive_falls_back_to_compare() {
        let mut q = q_multi();
        q.partial_score = Some(0.0);
        // 退回 compareObjective：'A' 与标准 'AC' 不一致 → 0 分、deterministic wrong
        let r = grade_objective_question(&q, "A").unwrap();
        assert_eq!(r.score, 0.0);
        assert_eq!(r.comment, "与标准答案不一致（学生「a」≠ 标准「ac」）");
        // 完全一致的仍判对
        assert_eq!(grade_objective_question(&q, "AC").unwrap().score, 4.0);
    }

    /* ------------------------------------------------------- 整卷判分 */

    /// 客观题本地判分，主观题记 0 分但标记待评（不是 0 分）
    #[test]
    fn grade_exam_sheet_pending_subjective_and_local_objective() {
        let exam = mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()]);
        let sheet = mk_sheet("S1", "张三", "001", &[("1", "B"), ("13", "A")]);
        let out = grade_exam_sheet(
            &sheet,
            &exam,
            &GradeSheetOptions {
                now: Some(111),
                ..Default::default()
            },
        );
        assert_eq!(out.pending, vec!["17-1".to_string(), "17-2".to_string()]);
        assert_eq!(out.result.total, 4.0); // 2 + 2
        assert_eq!(out.result.full_total, 12.0);
        let d1 = out
            .result
            .details
            .iter()
            .find(|d| d.question_id == "17-1")
            .unwrap();
        assert_eq!(d1.pending, Some(true));
        assert_eq!(d1.score, 0.0);
        assert!(d1.review_requested);
        assert!(d1.comment.contains("未评分"));
        assert!(out.result.comment.contains("2 题待评"));
        assert_eq!(out.result.comment, "2 题待评，2 题需复核");
        assert_eq!(out.result.graded_at, 111);
        assert_eq!(out.review, vec!["17-1", "17-2"]);
        // 客观题明细：本地判分、非待评、分值正确
        let obj: Vec<&GradingDetail> = out
            .result
            .details
            .iter()
            .filter(|d| is_objective_type(d.kind))
            .collect();
        assert_eq!(obj.len(), 2);
        assert!(obj
            .iter()
            .all(|d| d.pending != Some(true) && !d.review_requested && d.local == Some(true)));
    }

    /// AI 分夹取到满分、低置信度强制复核
    #[test]
    fn grade_exam_sheet_ai_clamp_and_low_confidence_review() {
        let exam = mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()]);
        let sheet = mk_sheet(
            "S1",
            "张三",
            "001",
            &[("1", "A"), ("13", "AC"), ("17-1", "x"), ("17-2", "y")],
        );
        let ai: HashMap<String, GradeResult> = vec![
            (
                "17-1".to_string(),
                mk_grade(|g| {
                    g.score = 99.0;
                    g.comment = "好".to_string();
                    g.confidence = 0.9;
                }),
            ),
            (
                "17-2".to_string(),
                mk_grade(|g| {
                    g.score = 2.0;
                    g.comment = "一般".to_string();
                    g.confidence = 0.5;
                }),
            ),
        ]
        .into_iter()
        .collect();
        let out = grade_exam_sheet(
            &sheet,
            &exam,
            &GradeSheetOptions {
                ai_grades: Some(&ai),
                ..Default::default()
            },
        );
        let d1 = out
            .result
            .details
            .iter()
            .find(|d| d.question_id == "17-1")
            .unwrap();
        let d2 = out
            .result
            .details
            .iter()
            .find(|d| d.question_id == "17-2")
            .unwrap();
        assert_eq!(d1.score, 2.0); // 夹取到满分
        assert_eq!(d1.pending, None);
        assert!(!d1.review_requested);
        assert_eq!(d1.local, Some(false));
        assert_eq!(d1.confidence, 0.9);
        assert_eq!(d1.comment, "好");
        assert_eq!(d2.score, 2.0);
        assert!(d2.review_requested); // confidence < 0.75
        assert!(out.pending.is_empty());
        assert_eq!(out.result.total, 8.0); // 0 + 4 + 2 + 2；第 1 题答 A 错得 0
        assert_eq!(out.result.comment, "1 题需复核");
    }

    /// AI 返回 ungradable 时退回待评（不把失败当 0 分结论）
    #[test]
    fn grade_exam_sheet_ai_ungradable_falls_back_to_pending() {
        let exam = mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()]);
        let sheet = mk_sheet("S1", "张三", "001", &[("1", "B")]);
        let ai: HashMap<String, GradeResult> = vec![(
            "17-1".to_string(),
            mk_grade(|g| {
                g.score = 0.0;
                g.comment = "无法识别".to_string();
                g.confidence = 0.0;
                g.review_requested = true;
                g.ungradable = Some(true);
            }),
        )]
        .into_iter()
        .collect();
        let out = grade_exam_sheet(
            &sheet,
            &exam,
            &GradeSheetOptions {
                ai_grades: Some(&ai),
                ..Default::default()
            },
        );
        assert!(out.pending.contains(&"17-1".to_string()));
        assert!(out.pending.contains(&"17-2".to_string()));
        let d1 = out
            .result
            .details
            .iter()
            .find(|d| d.question_id == "17-1")
            .unwrap();
        assert_eq!(d1.pending, Some(true));
        assert_eq!(d1.score, 0.0);
        assert!(d1.review_requested);
    }

    /// 重算保留人工改分（不被覆盖）
    #[test]
    fn grade_exam_sheet_manual_score_preserved_on_recompute() {
        let exam = mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()]);
        let sheet = mk_sheet("S1", "张三", "001", &[("1", "B")]);
        let first = grade_exam_sheet(&sheet, &exam, &GradeSheetOptions::default());
        let (manual_result, _) = unwrap_ok(apply_manual_score(
            &first.result,
            &exam,
            "17-1",
            2.0,
            &ManualScoreOptions {
                note: Some("答对".to_string()),
                now: Some(200),
                ..Default::default()
            },
        ));
        // 即使学生答案被改错、再重算，人工给分与留痕都要保留
        let mut changed = sheet.clone();
        changed.answers.insert("17-1".to_string(), "错误".to_string());
        let second = grade_exam_sheet(
            &changed,
            &exam,
            &GradeSheetOptions {
                existing: Some(&manual_result),
                ..Default::default()
            },
        );
        let d = second
            .result
            .details
            .iter()
            .find(|x| x.question_id == "17-1")
            .unwrap();
        assert_eq!(d.score, 2.0);
        assert_eq!(d.pending, Some(false));
        assert_eq!(d.adjustments.as_ref().map(|a| a.len()), Some(1));
        assert_eq!(second.pending, vec!["17-2".to_string()]);
    }

    /// 题目按 index 排序生成明细
    #[test]
    fn grade_exam_sheet_sorts_details_by_index() {
        let shuffled = mk_exam(vec![q_short2(), q_single(), q_short(), q_multi()]);
        let out = grade_exam_sheet(
            &mk_sheet("S1", "张三", "001", &[]),
            &shuffled,
            &GradeSheetOptions::default(),
        );
        let ids: Vec<&str> = out
            .result
            .details
            .iter()
            .map(|d| d.question_id.as_str())
            .collect();
        assert_eq!(ids, vec!["1", "13", "17-1", "17-2"]);
    }

    /// AI 默认值：空评语回退、非有限分数/置信度按 0 处理
    #[test]
    fn grade_exam_sheet_ai_defaults_and_missing_answer() {
        let exam = mk_exam(vec![q_single(), q_short()]);
        let ai: HashMap<String, GradeResult> = vec![(
            "17-1".to_string(),
            mk_grade(|g| {
                g.score = f64::NAN;
                g.comment = String::new();
                g.confidence = f64::NAN;
            }),
        )]
        .into_iter()
        .collect();
        let out = grade_exam_sheet(
            &mk_sheet("S1", "张三", "001", &[]),
            &exam,
            &GradeSheetOptions {
                ai_grades: Some(&ai),
                ..Default::default()
            },
        );
        let sub = out
            .result
            .details
            .iter()
            .find(|d| d.question_id == "17-1")
            .unwrap();
        assert_eq!(sub.score, 0.0);
        assert_eq!(sub.comment, "AI 评分");
        assert_eq!(sub.confidence, 0.0);
        assert!(sub.review_requested);
        assert_eq!(sub.pending, None);
        // 答卷里缺失的客观题答案按空串处理 → 学生未作答
        let obj = out
            .result
            .details
            .iter()
            .find(|d| d.question_id == "1")
            .unwrap();
        assert_eq!(obj.score, 0.0);
        assert_eq!(obj.comment, "学生未作答");
        assert!(out.pending.is_empty());
        assert_eq!(out.review, vec!["17-1".to_string()]);
    }

    /// AI 负分/超满分会夹取到 [0, fullScore]；ungradable=Some(false) 视为可用
    #[test]
    fn grade_exam_sheet_ai_negative_score_and_ungradable_false() {
        let exam = mk_exam(vec![q_short()]);
        let ai: HashMap<String, GradeResult> = vec![(
            "17-1".to_string(),
            mk_grade(|g| {
                g.score = -5.0;
                g.comment = String::new();
                g.confidence = 2.0;
                g.ungradable = Some(false);
            }),
        )]
        .into_iter()
        .collect();
        let out = grade_exam_sheet(
            &mk_sheet("S1", "张三", "001", &[]),
            &exam,
            &GradeSheetOptions {
                ai_grades: Some(&ai),
                ..Default::default()
            },
        );
        let d = &out.result.details[0];
        assert_eq!(d.score, 0.0);
        assert_eq!(d.confidence, 1.0); // 夹取到 1
        assert!(!d.review_requested);
        assert_eq!(d.pending, None);
    }

    /// 已有结果里 adjustments 为空的明细不被保留，按当前答案重算
    #[test]
    fn grade_exam_sheet_existing_without_adjustments_is_recomputed() {
        let exam = mk_exam(vec![q_single(), q_short()]);
        let sheet = mk_sheet("S1", "张三", "001", &[("1", "B")]);
        let first = grade_exam_sheet(&sheet, &exam, &GradeSheetOptions::default());
        let mut stale = first.result.clone();
        stale.details[0].score = 0.0;
        stale.total = 999.0;
        let out = grade_exam_sheet(
            &sheet,
            &exam,
            &GradeSheetOptions {
                existing: Some(&stale),
                ..Default::default()
            },
        );
        assert_eq!(out.result.details[0].score, 2.0);
        assert_eq!(out.result.total, 2.0);
        assert_eq!(out.result.comment, "1 题待评，1 题需复核");
    }

    /* ------------------------------------------------------- 人工改分/确认 */

    fn graded_exam() -> (ExamDefinition, StudentResult) {
        let exam = mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()]);
        let graded = grade_exam_sheet(
            &mk_sheet("S1", "张三", "001", &[("1", "B"), ("13", "AC")]),
            &exam,
            &GradeSheetOptions::default(),
        )
        .result;
        (exam, graded)
    }

    /// 人工给分：清除待评、记分、留痕并重算总分
    #[test]
    fn manual_score_clears_pending_and_recomputes_total() {
        let (exam, graded) = graded_exam();
        let (result, d) = unwrap_ok(apply_manual_score(
            &graded,
            &exam,
            "17-1",
            2.0,
            &ManualScoreOptions {
                note: Some("答对".to_string()),
                by: Some("老师".to_string()),
                now: Some(900),
            },
        ));
        assert_eq!(d.score, 2.0);
        assert_eq!(d.pending, Some(false));
        assert_eq!(d.confidence, 1.0);
        assert!(!d.review_requested);
        assert_eq!(d.original_score, Some(0.0));
        assert_eq!(d.local, Some(false));
        assert_eq!(d.comment, "人工评分：答对");
        assert!(d.hit_points.is_empty());
        assert!(d.missed_points.is_empty());
        let adj = &d.adjustments.as_ref().unwrap()[0];
        assert_eq!(adj.at, 900);
        assert_eq!(adj.from, 0.0);
        assert_eq!(adj.to, 2.0);
        assert_eq!(adj.note, "答对");
        assert_eq!(adj.by.as_deref(), Some("老师"));
        assert_eq!(result.total, 8.0); // 2 + 4 + 2
        assert_eq!(result.comment, "1 题待评，1 题需复核"); // 17-2 待评且 reviewRequested
        // 返回的结果明细里同题号也同步更新
        let in_result = result
            .details
            .iter()
            .find(|x| x.question_id == "17-1")
            .unwrap();
        assert_eq!(in_result.score, 2.0);
        assert_eq!(in_result.adjustments.as_ref().map(|a| a.len()), Some(1));
    }

    /// 多次改分 append-only，originalScore 保持首次值
    #[test]
    fn manual_score_is_append_only_and_keeps_original_score() {
        let (exam, graded) = graded_exam();
        let (a_result, _) = unwrap_ok(apply_manual_score(
            &graded,
            &exam,
            "17-2",
            4.0,
            &ManualScoreOptions {
                note: Some("第一次".to_string()),
                now: Some(901),
                ..Default::default()
            },
        ));
        let (b_result, b_detail) = unwrap_ok(apply_manual_score(
            &a_result,
            &exam,
            "17-2",
            1.0,
            &ManualScoreOptions {
                note: Some("第二次".to_string()),
                now: Some(902),
                ..Default::default()
            },
        ));
        let d = b_result
            .details
            .iter()
            .find(|d| d.question_id == "17-2")
            .unwrap();
        let tos: Vec<f64> = d
            .adjustments
            .as_ref()
            .unwrap()
            .iter()
            .map(|x| x.to)
            .collect();
        assert_eq!(tos, vec![4.0, 1.0]);
        let froms: Vec<f64> = d
            .adjustments
            .as_ref()
            .unwrap()
            .iter()
            .map(|x| x.from)
            .collect();
        assert_eq!(froms, vec![0.0, 4.0]);
        assert_eq!(b_detail.original_score, Some(0.0));
        assert_eq!(b_result.total, 7.0); // 2 + 4 + 0 + 1
        assert_eq!(b_result.comment, "1 题待评，1 题需复核");
    }

    /// 拒绝超出 [0, 满分] 的分数与非数字
    #[test]
    fn manual_score_rejects_out_of_range_and_non_number() {
        let (exam, graded) = graded_exam();
        let too_high = unwrap_err(apply_manual_score(
            &graded,
            &exam,
            "17-1",
            3.0,
            &ManualScoreOptions::default(),
        ));
        assert_eq!(too_high, "分数必须在 0 ~ 2 之间（收到 3）");
        let negative = unwrap_err(apply_manual_score(
            &graded,
            &exam,
            "17-1",
            -1.0,
            &ManualScoreOptions::default(),
        ));
        assert!(negative.contains("分数必须在 0 ~ 2 之间"));
        let nan = unwrap_err(apply_manual_score(
            &graded,
            &exam,
            "17-1",
            f64::NAN,
            &ManualScoreOptions::default(),
        ));
        assert_eq!(nan, "分数必须是数字");
        let inf = unwrap_err(apply_manual_score(
            &graded,
            &exam,
            "17-1",
            f64::INFINITY,
            &ManualScoreOptions::default(),
        ));
        assert_eq!(inf, "分数必须是数字");
        let missing = unwrap_err(apply_manual_score(
            &graded,
            &exam,
            "不存在的题",
            1.0,
            &ManualScoreOptions::default(),
        ));
        assert!(missing.contains("找不到"));
        assert_eq!(missing, "找不到题号 不存在的题");
    }

    /// 人工给 0 分：注明「人工判定 0 分」，空备注用默认评语，by 空串不落库
    #[test]
    fn manual_score_zero_sets_missed_point_and_default_comment() {
        let (exam, graded) = graded_exam();
        let (result, d) = unwrap_ok(apply_manual_score(
            &graded,
            &exam,
            "17-1",
            0.0,
            &ManualScoreOptions {
                note: None,
                by: Some(String::new()),
                now: Some(5),
            },
        ));
        assert_eq!(d.score, 0.0);
        assert_eq!(d.comment, "人工评分");
        assert_eq!(d.missed_points, vec!["人工判定 0 分".to_string()]);
        assert!(d.hit_points.is_empty());
        let adj = &d.adjustments.as_ref().unwrap()[0];
        assert_eq!(adj.note, "");
        assert_eq!(adj.by, None);
        assert_eq!(adj.at, 5);
        assert_eq!(result.total, 6.0); // 2 + 4 + 0 + 0
    }

    /// 人工确认：待评题不能直接确认
    #[test]
    fn confirm_detail_rejects_pending() {
        let (exam, graded) = graded_exam();
        let pending = unwrap_err(confirm_detail(
            &graded,
            &exam,
            "17-1",
            &ManualScoreOptions::default(),
        ));
        assert!(pending.contains("尚未评分"));
        assert_eq!(pending, "该题尚未评分，请先给分再确认");

        let missing = unwrap_err(confirm_detail(
            &graded,
            &exam,
            "不存在",
            &ManualScoreOptions::default(),
        ));
        assert!(missing.contains("找不到"));

        // 试卷里有题号但结果明细里没有 → 同样找不到
        let no_detail = mk_result(|_| {});
        let err = unwrap_err(confirm_detail(
            &no_detail,
            &exam,
            "1",
            &ManualScoreOptions::default(),
        ));
        assert_eq!(err, "找不到题号 1");
    }

    /// 人工确认：不改分只清复核
    #[test]
    fn confirm_detail_clears_review_and_keeps_score() {
        let exam = mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()]);
        let needs_review = mk_result(|r| {
            r.details = vec![mk_detail(|d| {
                d.question_id = "1".to_string();
                d.confidence = 0.4;
                d.review_requested = true;
            })];
            r.total = 2.0;
        });
        let (result, detail) = unwrap_ok(confirm_detail(
            &needs_review,
            &exam,
            "1",
            &ManualScoreOptions {
                note: Some("核对无误".to_string()),
                now: Some(950),
                ..Default::default()
            },
        ));
        assert_eq!(detail.score, 2.0);
        assert!(!detail.review_requested);
        assert!(detail.confidence >= 0.75);
        assert_eq!(detail.confidence, 0.75);
        assert_eq!(detail.pending, None);
        let adj = &detail.adjustments.as_ref().unwrap()[0];
        assert_eq!(adj.from, 2.0);
        assert_eq!(adj.to, 2.0);
        assert_eq!(adj.note, "核对无误");
        assert_eq!(adj.at, 950);
        assert_eq!(adj.by, None);
        assert_eq!(result.total, 2.0);
        assert_eq!(result.comment, ""); // 待评/复核清零
        assert!(!result.details[0].review_requested);
    }

    /// 人工确认：备注为空用默认文案；by 非空才落库；高置信度不被降低
    #[test]
    fn confirm_detail_default_note_and_by() {
        let exam = mk_exam(vec![q_single()]);
        let needs_review = mk_result(|r| {
            r.details = vec![mk_detail(|d| {
                d.question_id = "1".to_string();
                d.confidence = 0.9;
                d.review_requested = true;
            })];
            r.total = 2.0;
        });
        let (_, detail) = unwrap_ok(confirm_detail(
            &needs_review,
            &exam,
            "1",
            &ManualScoreOptions {
                note: Some("   ".to_string()),
                by: Some("老师".to_string()),
                now: Some(7),
            },
        ));
        assert_eq!(detail.confidence, 0.9);
        let adj = &detail.adjustments.as_ref().unwrap()[0];
        assert_eq!(adj.note, "人工确认分数无误");
        assert_eq!(adj.by.as_deref(), Some("老师"));
        assert_eq!(adj.at, 7);
    }

    /* ------------------------------------------------------------ 排名 */

    /// 降序排列且同分同名次跳号 (1,2,2,4)
    #[test]
    fn rank_results_descending_ties_and_jump() {
        let rs = vec![
            mk_result(|r| {
                r.submission_id = "a".into();
                r.name = "A".into();
                r.exam_no = "003".into();
                r.total = 90.0;
            }),
            mk_result(|r| {
                r.submission_id = "b".into();
                r.name = "B".into();
                r.exam_no = "001".into();
                r.total = 100.0;
            }),
            mk_result(|r| {
                r.submission_id = "c".into();
                r.name = "C".into();
                r.exam_no = "002".into();
                r.total = 90.0;
            }),
            mk_result(|r| {
                r.submission_id = "d".into();
                r.name = "D".into();
                r.exam_no = "004".into();
                r.total = 80.0;
            }),
        ];
        let ranked = rank_results(&rs);
        let ranks: Vec<usize> = ranked.iter().map(|r| r.rank).collect();
        assert_eq!(ranks, vec![1, 2, 2, 4]);
        // b(100) 第 1；c(002,90) 与 a(003,90) 并列第 2；d(80) 第 4
        let ids: Vec<&str> = ranked.iter().map(|r| r.result.submission_id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c", "a", "d"]);
    }

    /// 同分按考号稳定排序
    #[test]
    fn rank_results_ties_sorted_by_exam_no() {
        let ties = rank_results(&[
            mk_result(|r| {
                r.submission_id = "x".into();
                r.exam_no = "002".into();
                r.total = 50.0;
            }),
            mk_result(|r| {
                r.submission_id = "y".into();
                r.exam_no = "001".into();
                r.total = 50.0;
            }),
        ]);
        let nos: Vec<&str> = ties.iter().map(|t| t.result.exam_no.as_str()).collect();
        assert_eq!(nos, vec!["001", "002"]);
        assert_eq!(ties.iter().map(|t| t.rank).collect::<Vec<_>>(), vec![1, 1]);
    }

    /// 数字考号按数值排序（2 在 10 之前），同名次后按姓名排序
    #[test]
    fn rank_results_numeric_exam_no_and_name_tiebreak() {
        let ranked = rank_results(&[
            mk_result(|r| {
                r.submission_id = "ten".into();
                r.name = "甲".into();
                r.exam_no = "10".into();
                r.total = 50.0;
            }),
            mk_result(|r| {
                r.submission_id = "two".into();
                r.name = "乙".into();
                r.exam_no = "2".into();
                r.total = 50.0;
            }),
            mk_result(|r| {
                r.submission_id = "same_b".into();
                r.name = "B".into();
                r.exam_no = "001".into();
                r.total = 60.0;
            }),
            mk_result(|r| {
                r.submission_id = "same_a".into();
                r.name = "A".into();
                r.exam_no = "001".into();
                r.total = 60.0;
            }),
        ]);
        let ids: Vec<&str> = ranked.iter().map(|r| r.result.submission_id.as_str()).collect();
        assert_eq!(ids, vec!["same_a", "same_b", "two", "ten"]);
        assert_eq!(ranked.iter().map(|r| r.rank).collect::<Vec<_>>(), vec![1, 1, 3, 3]);
    }

    /* ------------------------------------------------------- 答卷 CSV 导入 */

    fn csv_exam() -> ExamDefinition {
        mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()])
    }

    /// parseCsvLine 支持引号与逗号转义
    #[test]
    fn parse_csv_line_quotes_and_commas() {
        assert_eq!(
            parse_csv_line("a,\"b,c\",\"d\"\"e\""),
            vec!["a", "b,c", "d\"e"]
        );
        assert_eq!(parse_csv_line("a\tb\t c "), vec!["a", "b", "c"]);
        // 未闭合引号也按 TS 状态机原样吞入
        assert_eq!(parse_csv_line("a,\"b,c"), vec!["a", "b,c"]);
    }

    /// csvCell：仅含特殊字符时加引号并转义内部引号
    #[test]
    fn csv_cell_quotes_when_needed() {
        assert_eq!(csv_cell("abc"), "abc");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_cell("a\nb"), "\"a\nb\"");
        assert_eq!(csv_cell("a\tb"), "\"a\tb\"");
        assert_eq!(csv_cell("a\rb"), "\"a\rb\"");
        assert_eq!(parse_csv_line(&csv_cell("a,\"b\"")), vec!["a,\"b\""]);
    }

    /// 按 questionId 与 label 映射列，未知列只警告
    #[test]
    fn parse_answer_sheet_csv_maps_columns_and_warns_unknown() {
        let exam = csv_exam();
        let text = [
            "姓名,考号,1,13,17(1),不存在的列",
            "张三,001,B,A,叶绿体类囊体薄膜,x",
            "李四,002,D,AC,,",
        ]
        .join("\n");
        let out = parse_answer_sheet_csv(
            &text,
            &exam,
            &SheetImportOptions {
                now: Some(777),
                id_prefix: None,
            },
        );
        assert!(out.errors.is_empty(), "errors={:?}", out.errors);
        assert_eq!(out.warnings.len(), 1);
        assert!(out.warnings[0].contains("不存在的列"));
        assert_eq!(out.warnings[0], "表头第 6 列「不存在的列」不是本试卷的题号，已忽略");
        assert_eq!(out.sheets.len(), 2);
        assert_eq!(
            out.sheets[0].answers,
            answers_of(&[("1", "B"), ("13", "A"), ("17-1", "叶绿体类囊体薄膜")])
        );
        assert_eq!(out.sheets[1].answers, answers_of(&[("1", "D"), ("13", "AC")]));
        assert_eq!(out.sheets[0].exam_id, "T-1");
        assert_eq!(out.sheets[0].imported_at, 777);
        assert_eq!(out.sheets[0].updated_at, 777);
        assert_eq!(out.sheets[0].name, "张三");
        assert_eq!(out.sheets[0].source, "paste");
        assert_eq!(out.sheets[0].id, "S-777-1");
        assert_eq!(out.sheets[1].id, "S-777-2");
        assert_ne!(out.sheets[0].id, out.sheets[1].id);
        // label 命中映射回 questionId
        assert!(out.sheets[0].answers.contains_key("17-1"));
    }

    /// 缺姓名、缺考号、考号重复按行报错但不连累其他行
    #[test]
    fn parse_answer_sheet_csv_row_errors_do_not_block_others() {
        let exam = csv_exam();
        let text = [
            "姓名,考号,1",
            ",001,B",
            "张三,,B",
            "李四,002,A",
            "王五,002,B",
            "赵六,003,",
        ]
        .join("\n");
        let out = parse_answer_sheet_csv(&text, &exam, &SheetImportOptions::default());
        let names: Vec<&str> = out.sheets.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["李四", "赵六"]);
        assert_eq!(out.errors.len(), 3);
        let joined = out.errors.join("\n");
        assert!(joined.contains("缺少姓名"));
        assert!(joined.contains("缺少考号"));
        assert!(joined.contains("重复"));
        assert_eq!(out.errors[0], "第 2 行：缺少姓名");
        assert_eq!(out.errors[1], "第 3 行（张三）：缺少考号");
        assert_eq!(out.errors[2], "第 5 行：考号 002 与第 4 行重复");
        assert!(out.warnings.join("\n").contains("没有任何作答内容"));
        assert_eq!(out.warnings[0], "第 6 行（赵六）：没有任何作答内容");
        assert!(out.sheets[1].answers.is_empty());
    }

    /// 表头缺姓名/考号、没有题目列、没有数据行都明确报错
    #[test]
    fn parse_answer_sheet_csv_header_errors() {
        let exam = csv_exam();
        assert!(parse_answer_sheet_csv("", &exam, &SheetImportOptions::default())
            .errors[0]
            .contains("没有可解析的内容"));
        assert!(
            parse_answer_sheet_csv("名字,学号,1\n张三,001,B", &exam, &SheetImportOptions::default())
                .errors[0]
                .contains("姓名")
        );
        assert!(
            parse_answer_sheet_csv("姓名,考号,zzz\n张三,001,B", &exam, &SheetImportOptions::default())
                .errors[0]
                .contains("题号")
        );
        assert!(
            parse_answer_sheet_csv("姓名,考号,1", &exam, &SheetImportOptions::default())
                .errors[0]
                .contains("没有任何数据行")
        );
        // 没有题目列的用例同时保留未知列警告
        let out = parse_answer_sheet_csv("姓名,考号,zzz\n张三,001,B", &exam, &SheetImportOptions::default());
        assert_eq!(out.warnings.len(), 1);
        assert!(out.sheets.is_empty());
    }

    /// BOM 与 CRLF 不影响解析
    #[test]
    fn parse_answer_sheet_csv_bom_and_crlf() {
        let exam = csv_exam();
        let text = "\u{feff}姓名,考号,1\r\n张三,001,B\r\n";
        let out = parse_answer_sheet_csv(&text, &exam, &SheetImportOptions::default());
        assert!(out.errors.is_empty(), "errors={:?}", out.errors);
        assert_eq!(out.sheets.len(), 1);
        assert_eq!(out.sheets[0].name, "张三");
        assert_eq!(out.sheets[0].answers, answers_of(&[("1", "B")]));
    }

    /// formatAnswerSheetExample 能原样导回
    #[test]
    fn format_answer_sheet_example_roundtrips() {
        let exam = csv_exam();
        let text = format_answer_sheet_example(&exam);
        let first_line = text.split('\n').next().unwrap();
        assert_eq!(first_line, "姓名,考号,1,13,17-1,17-2");
        let second_line = text.split('\n').nth(1).unwrap();
        assert_eq!(
            second_line,
            "示例学生,2024001,B,AC,（在此填写学生答案）,（在此填写学生答案）"
        );
        let out = parse_answer_sheet_csv(&text, &exam, &SheetImportOptions::default());
        assert!(out.errors.is_empty(), "errors={:?}", out.errors);
        assert_eq!(out.sheets.len(), 1);
        assert_eq!(out.sheets[0].name, "示例学生");
        assert_eq!(out.sheets[0].exam_no, "2024001");
        assert_eq!(
            out.sheets[0].answers,
            answers_of(&[
                ("1", "B"),
                ("13", "AC"),
                ("17-1", "（在此填写学生答案）"),
                ("17-2", "（在此填写学生答案）"),
            ])
        );
    }

    /// createEmptySheet 去掉首尾空白并归属当前试卷
    #[test]
    fn create_empty_sheet_trims_and_belongs_to_exam() {
        let exam = csv_exam();
        let input = CreateSheetInput {
            name: "  张三 ".to_string(),
            exam_no: " 001 ".to_string(),
            answers: Some(answers_of(&[("1", "B")])),
        };
        let s = create_empty_sheet(&exam, &input, 42);
        assert_eq!(s.name, "张三");
        assert_eq!(s.exam_no, "001");
        assert_eq!(s.source, "manual");
        assert_eq!(s.exam_id, "T-1");
        assert_eq!(s.imported_at, 42);
        assert_eq!(s.updated_at, 42);
        assert_eq!(s.answers, answers_of(&[("1", "B")]));
        assert!(s.file_name.is_none());
        assert!(s.id.starts_with("S-42-"));
        // S-42- + 6 位 base36 后缀
        assert_eq!(s.id.len(), "S-42-".len() + 6);
        // 同一毫秒内两次创建也不撞 id；无答案时为空 map
        let input2 = CreateSheetInput {
            name: "\u{3000}李四\u{3000}".to_string(),
            exam_no: "002".to_string(),
            answers: None,
        };
        let s2 = create_empty_sheet(&exam, &input2, 42);
        assert_ne!(s.id, s2.id);
        assert_eq!(s2.name, "李四");
        assert!(s2.answers.is_empty());
    }

    /* ------------------------------------------------------- 校验与档案 */

    /// 重复题号、满分非正、部分分超满分、index 非正、总分不一致均报错
    #[test]
    fn validate_exam_reports_all_errors() {
        let mut bad = mk_exam(vec![
            ExamQuestion {
                question_id: "1".to_string(),
                index: 1,
                kind: QuestionType::Choice,
                full_score: 2.0,
                reference_answer: Some("A".to_string()),
                ..Default::default()
            },
            ExamQuestion {
                question_id: "1".to_string(),
                index: 2,
                kind: QuestionType::Choice,
                full_score: 0.0,
                reference_answer: None,
                ..Default::default()
            },
            ExamQuestion {
                question_id: "3".to_string(),
                index: 0,
                kind: QuestionType::Choice,
                full_score: 2.0,
                reference_answer: Some("B".to_string()),
                partial_score: Some(3.0),
                ..Default::default()
            },
        ]);
        bad.full_score = 99.0;
        let v = validate_exam(&bad);
        let text = v.errors.join("\n");
        assert!(text.contains("题号重复"));
        assert!(text.contains("满分必须为正数"));
        assert!(text.contains("index 不是正整数"));
        assert!(text.contains("部分得分"));
        assert!(text.contains("不一致"));
        // 逐条文案与顺序对齐 TS（index 类错误延后追加）
        assert_eq!(
            v.errors,
            vec![
                "第 2 个评分单元（1）题号重复：1".to_string(),
                "第 2 个评分单元（1）满分必须为正数（当前 0）".to_string(),
                "第 3 个评分单元（3）部分得分（3）不能超过满分（2）".to_string(),
                "第 3 个评分单元（3）的 index 不是正整数（当前 0）".to_string(),
                "试卷总分 99 与各评分单元满分之和 4 不一致".to_string(),
            ]
        );
        assert_eq!(
            v.warnings,
            vec![
                "第 2 个评分单元（1）未填写参考答案，该单元无法本地判分，将标记为需人工处理"
                    .to_string()
            ]
        );
    }

    /// Rust 类型层替代：未知题型在 serde 反序列化阶段被拒绝
    #[test]
    fn validate_exam_unknown_type_rejected_by_serde() {
        let raw = r#"{"questionId":"1","index":1,"type":"unknown","fullScore":2}"#;
        let parsed = serde_json::from_str::<ExamQuestion>(raw);
        assert!(parsed.is_err(), "未知题型必须被拒绝，不能静默当成默认题型");
        let ok = r#"{"questionId":"1","index":1,"type":"choice","fullScore":2}"#;
        assert!(serde_json::from_str::<ExamQuestion>(ok).is_ok());
    }

    /// 缺参考答案只给警告，不阻止保存
    #[test]
    fn validate_exam_missing_reference_is_only_warning() {
        let exam = mk_exam(vec![ExamQuestion {
            question_id: "1".to_string(),
            index: 1,
            kind: QuestionType::Choice,
            full_score: 2.0,
            reference_answer: None,
            ..Default::default()
        }]);
        let v = validate_exam(&exam);
        assert!(v.errors.is_empty(), "errors={:?}", v.errors);
        assert_eq!(v.warnings.len(), 1);
        assert_eq!(
            v.warnings[0],
            "第 1 个评分单元（1）未填写参考答案，该单元无法本地判分，将标记为需人工处理"
        );
    }

    /// 空试卷：id/名称/至少一题的错误，且提前返回不再校验总分
    #[test]
    fn validate_exam_empty_questions_early_return() {
        let exam = ExamDefinition {
            id: String::new(),
            title: "   ".to_string(),
            full_score: 0.0,
            questions: Vec::new(),
            ..Default::default()
        };
        let v = validate_exam(&exam);
        assert_eq!(
            v.errors,
            vec![
                "缺少试卷 id".to_string(),
                "缺少试卷名称".to_string(),
                "试卷至少需要一道题（评分单元）".to_string(),
            ]
        );
        assert!(v.warnings.is_empty());
    }

    /// 题干缺失 id、部分得分为负、总分非正/总分与单元和不一致等边界
    #[test]
    fn validate_exam_more_boundaries() {
        let exam = mk_exam(vec![ExamQuestion {
            question_id: "  ".to_string(),
            index: 1,
            kind: QuestionType::Fill,
            full_score: 2.0,
            reference_answer: Some("  ".to_string()),
            partial_score: Some(-1.0),
            ..Default::default()
        }]);
        let mut exam = exam;
        exam.full_score = 5.0;
        let v = validate_exam(&exam);
        let text = v.errors.join("\n");
        assert!(text.contains("第 1 个评分单元（  ）缺少题号 id"));
        assert!(text.contains("第 1 个评分单元（  ）部分得分不能为负"));
        assert!(text.contains("试卷总分 5 与各评分单元满分之和 2 不一致"));
        // 参考答案只有空白 → 客观题缺答案警告
        assert!(v.warnings[0].contains("未填写参考答案"));

        // 总分为 NaN → 必须为正数
        let mut nan_exam = mk_exam(vec![q_single()]);
        nan_exam.full_score = f64::NAN;
        let v = validate_exam(&nan_exam);
        assert!(v.errors.iter().any(|e| e == "试卷总分必须为正数"));
        // 总分大于 0 但非有限（+Infinity）：跳过不一致检查，但 !(> 0) 为 false，不报错
        let mut inf_exam = mk_exam(vec![q_single()]);
        inf_exam.full_score = f64::INFINITY;
        let v = validate_exam(&inf_exam);
        assert!(v.errors.is_empty(), "errors={:?}", v.errors);
    }

    /// validateArchive 校验版本、答卷归属与重复 id
    #[test]
    fn validate_archive_version_owner_and_duplicate_ids() {
        let exam = mk_exam(vec![q_single()]);
        let archive = ExamArchive {
            version: 1,
            exam: exam.clone(),
            sheets: vec![
                mk_sheet("S1", "张三", "001", &[]),
                mk_sheet("S1", "李四", "002", &[]),
            ],
            results: vec![mk_result(|_| {})],
            updated_at: 1,
        };
        let errs = validate_archive(&archive);
        assert!(errs.join("\n").contains("答卷 id 重复"));
        assert_eq!(errs, vec!["答卷 id 重复：S1".to_string()]);

        let mut bad_version = archive.clone();
        bad_version.version = 2;
        assert!(validate_archive(&bad_version).join("\n").contains("档案版本"));
        assert_eq!(validate_archive(&bad_version)[0], "不支持的档案版本：2");

        let mut wrong_owner = archive.clone();
        let mut sheet = mk_sheet("S9", "a", "b", &[]);
        sheet.exam_id = "OTHER".to_string();
        wrong_owner.sheets = vec![sheet];
        wrong_owner.results = Vec::new();
        let errs = validate_archive(&wrong_owner);
        assert!(errs.join("\n").contains("归属的试卷"));
        assert_eq!(
            errs,
            vec!["第 1 份答卷归属的试卷（OTHER）与档案不一致".to_string()]
        );
    }

    /// validateArchive 对成绩行：缺 submissionId、非数字总分、重复 submissionId、缺答卷 id
    #[test]
    fn validate_archive_result_fields() {
        let exam = mk_exam(vec![q_single()]);
        let mut sheet = mk_sheet("S1", "张三", "001", &[]);
        sheet.id = "   ".to_string();
        let archive = ExamArchive {
            version: 1,
            exam,
            sheets: vec![sheet],
            results: vec![
                mk_result(|r| {
                    r.submission_id = "  ".to_string();
                }),
                mk_result(|r| {
                    r.submission_id = "S1".to_string();
                    r.total = f64::NAN;
                }),
                mk_result(|r| {
                    r.submission_id = "S1".to_string();
                    r.full_total = f64::INFINITY;
                }),
            ],
            updated_at: 1,
        };
        let errs = validate_archive(&archive);
        let text = errs.join("\n");
        assert!(text.contains("第 1 份答卷缺少 id"));
        assert!(text.contains("第 1 条成绩缺少 submissionId"));
        assert!(text.contains("第 2 条成绩的总分/满分不是数字"));
        assert!(text.contains("成绩 submissionId 重复：S1"));
        assert!(text.contains("第 3 条成绩的总分/满分不是数字"));
        assert_eq!(
            errs,
            vec![
                "第 1 份答卷缺少 id".to_string(),
                "第 1 条成绩缺少 submissionId".to_string(),
                "第 2 条成绩的总分/满分不是数字".to_string(),
                "成绩 submissionId 重复：S1".to_string(),
                "第 3 条成绩的总分/满分不是数字".to_string(),
            ]
        );
    }

    /// toExamSummary 统计待评题次
    #[test]
    fn to_exam_summary_counts_pending_details() {
        let exam = mk_exam(vec![q_single(), q_multi(), q_short(), q_short2()]);
        let archive = ExamArchive {
            version: 1,
            exam: exam.clone(),
            sheets: vec![mk_sheet("S1", "张三", "001", &[("1", "B")])],
            results: vec![mk_result(|r| {
                r.submission_id = "S1".to_string();
                r.details = vec![
                    mk_detail(|d| d.pending = Some(true)),
                    mk_detail(|d| {
                        d.question_id = "Q2".to_string();
                        d.pending = Some(true);
                    }),
                    mk_detail(|d| {
                        d.question_id = "Q3".to_string();
                        d.pending = Some(false);
                    }),
                ];
            })],
            updated_at: 12345,
        };
        let s = to_exam_summary(&archive);
        assert_eq!(s.id, exam.id);
        assert_eq!(s.title, exam.title);
        assert_eq!(s.subject, exam.subject);
        assert_eq!(s.question_count, exam.questions.len());
        assert_eq!(s.question_count, 4);
        assert_eq!(s.full_score, 12.0);
        assert_eq!(s.sheet_count, 1);
        assert_eq!(s.result_count, 1);
        assert_eq!(s.pending_count, 2);
        assert_eq!(s.updated_at, 12345);
    }

    /* ------------------------------------------------------- 杂项纯函数 */

    /// safeFileName 替换非法字符并去尾部点/空格
    #[test]
    fn safe_file_name_replaces_illegal_and_trims() {
        assert_eq!(safe_file_name("a/b:c*d?\"e<f>g|h"), "a_b_c_d__e_f_g_h");
        assert_eq!(safe_file_name("a\\b"), "a_b");
        assert_eq!(safe_file_name("  期末  "), "期末");
        assert_eq!(safe_file_name("   "), "未命名试卷");
        assert_eq!(safe_file_name(""), "未命名试卷");
        assert_eq!(safe_file_name("abc...  "), "abc");
        assert_eq!(safe_file_name("..."), "未命名试卷");
        assert_eq!(safe_file_name("a\nb\tc"), "a_b_c"); // 控制字符先被替换为下划线
        assert_eq!(safe_file_name("a\u{3000}\u{3000}b"), "a b"); // 全角空格收敛
    }

    /// safeFileName 截断到 80 个 UTF-16 码元
    #[test]
    fn safe_file_name_truncates_to_80_units() {
        let ascii = "a".repeat(100);
        assert_eq!(safe_file_name(&ascii).chars().count(), 80);
        let chinese = "张".repeat(100);
        assert_eq!(safe_file_name(&chinese).chars().count(), 80);
        // 30 个 emoji = 60 个 UTF-16 码元，不截断
        let emoji = "😀".repeat(30);
        let out = safe_file_name(&emoji);
        assert_eq!(out, emoji);
        // 50 个 emoji = 100 码元 → 截到前 40 个（80 码元）
        let long_emoji = "😀".repeat(50);
        assert_eq!(safe_file_name(&long_emoji).chars().count(), 40);
    }

    /// roundScore 舍入到两位小数
    #[test]
    fn round_score_rounds_to_two_decimals() {
        assert!((round_score(1.005) - 1.01).abs() < 1e-9);
        assert!((round_score(2.675) - 2.68).abs() < 1e-9);
        assert_eq!(round_score(0.0), 0.0);
        assert_eq!(round_score(-0.0), 0.0);
        assert_eq!(round_score(4.0), 4.0);
        assert!((round_score(1.234) - 1.23).abs() < 1e-9);
        // JS Math.round 语义：-1.5 → -1（向 +∞），-1.6 → -2
        assert_eq!(round_score(-1.5), -1.5);
        assert_eq!(js_math_round(-1.5), -1.0);
        assert_eq!(js_math_round(-1.6), -2.0);
        assert_eq!(js_math_round(1.5), 2.0);
        assert!(round_score(f64::NAN).is_nan());
        assert_eq!(round_score(f64::INFINITY), f64::INFINITY);
    }

    /// sumQuestionFullScore：忽略非有限值并保持舍入
    #[test]
    fn sum_question_full_score_ignores_non_finite() {
        let qs = vec![
            ExamQuestion { full_score: 0.1, ..Default::default() },
            ExamQuestion { full_score: 0.2, ..Default::default() },
            ExamQuestion { full_score: f64::NAN, ..Default::default() },
            ExamQuestion { full_score: f64::INFINITY, ..Default::default() },
        ];
        assert!((sum_question_full_score(&qs) - 0.3).abs() < 1e-12);
        assert_eq!(sum_question_full_score(&[]), 0.0);
    }

    /// isObjectiveType：选择/判断/填空为客观题，简答/计算/论述不是
    #[test]
    fn is_objective_type_matches_choice_judge_fill() {
        assert!(is_objective_type(QuestionType::Choice));
        assert!(is_objective_type(QuestionType::Judge));
        assert!(is_objective_type(QuestionType::Fill));
        assert!(!is_objective_type(QuestionType::Short));
        assert!(!is_objective_type(QuestionType::Calc));
        assert!(!is_objective_type(QuestionType::Essay));
    }

    /// groupQuestions 按 parent 分组并按 index 排序
    #[test]
    fn group_questions_groups_by_parent_and_sorts_by_index() {
        let shuffled = vec![q_short2(), q_single(), q_short(), q_multi()];
        let groups = group_questions(&shuffled);
        let keys: Vec<&str> = groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, vec!["1", "13", "17"]);
        let map: HashMap<&str, Vec<&str>> = groups
            .iter()
            .map(|g| (g.key.as_str(), g.items.iter().map(|q| q.question_id.as_str()).collect()))
            .collect();
        assert_eq!(map.get("17"), Some(&vec!["17-1", "17-2"]));
        assert_eq!(map.get("1"), Some(&vec!["1"]));
        assert_eq!(map.get("13"), Some(&vec!["13"]));
        assert!(groups.iter().all(|g| g.section == "未分组"));
        // 组内按 index 升序
        let items17: Vec<i64> = groups
            .iter()
            .find(|g| g.key == "17")
            .unwrap()
            .items
            .iter()
            .map(|q| q.index)
            .collect();
        assert_eq!(items17, vec![3, 4]);
    }

    /// groupQuestions：section 取首个出现的值；parent 为空串时 key 为空串；section 空串不回退
    #[test]
    fn group_questions_section_and_parent_fallbacks() {
        let qs = vec![
            ExamQuestion {
                question_id: "q1".to_string(),
                parent: Some("P1".to_string()),
                section: Some("一、选择题".to_string()),
                index: 1,
                ..Default::default()
            },
            ExamQuestion {
                question_id: "q2".to_string(),
                parent: Some("P1".to_string()),
                section: Some("二、其他".to_string()),
                index: 2,
                ..Default::default()
            },
            ExamQuestion {
                question_id: "q3".to_string(),
                parent: None,
                section: Some(String::new()),
                index: 3,
                ..Default::default()
            },
            ExamQuestion {
                question_id: "q4".to_string(),
                parent: Some(String::new()),
                section: None,
                index: 4,
                ..Default::default()
            },
        ];
        let groups = group_questions(&qs);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].key, "P1");
        assert_eq!(groups[0].section, "一、选择题");
        assert_eq!(
            groups[0].items.iter().map(|q| q.question_id.as_str()).collect::<Vec<_>>(),
            vec!["q1", "q2"]
        );
        assert_eq!(groups[1].key, "q3");
        assert_eq!(groups[1].section, ""); // Some("") 是存在的 section，不回退
        assert_eq!(groups[2].key, ""); // Some("") 是存在的 parent，不回退
        assert_eq!(groups[2].section, "未分组");
    }
}

/// 补评时只替换待评明细，保留同一张卷上已完成的评分和教师修正。
pub fn fill_pending(
    sheet: &AnswerSheet,
    exam: &ExamDefinition,
    existing: &StudentResult,
    grades: &HashMap<String, GradeResult>,
) -> StudentResult {
    let graded =
        grade_exam_sheet(sheet, exam, &GradeSheetOptions { ai_grades: Some(grades), existing: Some(existing), now: None }).result;
    let mut details = existing.details.clone();
    for item in &mut details {
        if item.pending == Some(true) {
            if let Some(new) =
                graded.details.iter().find(|d| d.question_id == item.question_id && d.pending != Some(true) && d.local == Some(false))
            {
                *item = new.clone();
            }
        }
    }
    finalize_result(
        exam,
        ResultBase {
            submission_id: existing.submission_id.clone(),
            exam_no: existing.exam_no.clone(),
            name: existing.name.clone(),
            graded_at: graded.graded_at,
        },
        details,
    )
}

#[test]
fn supplement_does_not_erase_previous_ai_scores() {
    let mut exam = ExamDefinition::default();
    for id in ["A", "B", "C"] {
        exam.questions.push(ExamQuestion { question_id: id.into(), kind: QuestionType::Short, full_score: 5., ..Default::default() });
    }
    let sheet = AnswerSheet::default();
    let grade = GradeResult { score: 4., confidence: 0.9, ..Default::default() };
    let first = grade_exam_sheet(
        &sheet,
        &exam,
        &GradeSheetOptions { ai_grades: Some(&HashMap::from([("A".to_owned(), grade.clone())])), existing: None, now: None },
    );
    let result = fill_pending(&sheet, &exam, &first.result, &HashMap::from([("B".to_owned(), grade)]));
    assert_eq!(result.total, 8.);
    assert_eq!(result.details[2].pending, Some(true));
}
