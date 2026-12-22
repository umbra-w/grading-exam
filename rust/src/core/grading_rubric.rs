//! 题目级 rubric：把"什么算对"从提示词里搬进数据。
//!
//! 迁移自 Electron 版 `src/shared/grading-rubric.ts`。为什么必须这么做（原版实测教训）：
//!  - 同一道题，模型对「免疫自愈，防御」「若干只野生型小鼠」这类表述时对时错；
//!  - 每次换题都要重新调提示词，等于每次重开发一遍；
//!  - 老师对「多写算不算错」「部分对给不给分」有稳定口径，应该固化成规则。
//!
//! 所以 rubric 是**数据**：每空一条，含标准答案、等价表述、修饰词白名单、
//! 错误项黑名单、部分给分开关。判定由纯函数执行，结果可解释、可回溯。
//!
//! 边界：rubric 只回答"这个空对不对"，不负责给总分（总分由 grade-pipeline 汇总），
//! 也不负责读图（转写由上游视觉模型产出）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 空/评分点的题型。决定用哪种判定器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlankType {
    /// 填空：单一答案 + 等价表
    Fill,
    /// 说明/依据：多个关系点必须同时命中
    Explain,
    /// 计算：数值 + 容差
    Calc,
    /// 论述/作文：不逐字判，交给 AI + 复核
    Essay,
}

impl BlankType {
    /// 与 TS 字面量一致的取值：`fill` / `explain` / `calc` / `essay`。
    pub fn as_str(self) -> &'static str {
        match self {
            BlankType::Fill => "fill",
            BlankType::Explain => "explain",
            BlankType::Calc => "calc",
            BlankType::Essay => "essay",
        }
    }
}

/// 填空空。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FillBlank {
    pub answer: String,
    /// 与标准答案等价的完整表述（人确认后生效）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptable: Option<Vec<String>>,
    /// 不影响判定的修饰词：答案里出现这些不扣分
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional_modifiers: Option<Vec<String>>,
    /// 出现任一项即算错（即使标准答案也在）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forbidden: Option<Vec<String>>,
    /// 是否允许部分给分；默认 false（原版老师口径）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_credit: Option<bool>,
}

impl FillBlank {
    pub fn acceptable_or_empty(&self) -> &[String] {
        self.acceptable.as_deref().unwrap_or(&[])
    }
    pub fn optional_modifiers_or_empty(&self) -> &[String] {
        self.optional_modifiers.as_deref().unwrap_or(&[])
    }
    pub fn forbidden_or_empty(&self) -> &[String] {
        self.forbidden.as_deref().unwrap_or(&[])
    }
    pub fn partial_credit_enabled(&self) -> bool {
        self.partial_credit.unwrap_or(false)
    }
}

/// 说明/依据空：多个关系点必须同时命中。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExplainBlank {
    /// 必须同时命中的关系点，如 `["②<①","③>②"]`
    #[serde(default)]
    pub points: Vec<String>,
    /// 每个关系点的判定关键词/模式；与 points 一一对应
    #[serde(default)]
    pub patterns: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_credit: Option<bool>,
}

/// 计算空：数值 + 容差。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CalcBlank {
    pub answer: f64,
    /// 允许误差（绝对值）
    pub tolerance: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// 论述空：不逐字判，交给 AI 评分 + 人工复核。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EssayBlank {
    /// 交给 AI 评分时的要点
    #[serde(default)]
    pub points: Vec<String>,
    pub full_score: f64,
}

/// 一个空的 rubric 配置。JSON 形状与 TS 的 `RubricBlank` 联合类型一致：
/// `{"type":"fill", ...}` / `{"type":"explain", ...}` / `{"type":"calc", ...}` /
/// `{"type":"essay", ...}`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum RubricBlank {
    Fill(FillBlank),
    Explain(ExplainBlank),
    Calc(CalcBlank),
    Essay(EssayBlank),
}

impl RubricBlank {
    pub fn blank_type(&self) -> BlankType {
        match self {
            RubricBlank::Fill(_) => BlankType::Fill,
            RubricBlank::Explain(_) => BlankType::Explain,
            RubricBlank::Calc(_) => BlankType::Calc,
            RubricBlank::Essay(_) => BlankType::Essay,
        }
    }
}

/// 单空分值覆盖（可选）。真实试卷常出现"前 4 空各 2 分、最后 1 空 4 分"，
/// 统一的 blankFullScore 表达不了，必须允许逐空覆盖。
pub type BlankScoreOverride = BTreeMap<String, f64>;

/// 题目级 rubric。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rubric {
    pub question_id: String,
    /// rubric 版本号；每次人工修改必须递增，并进审计记录
    pub version: i64,
    /// 题目原文（用于复核与审计，不参与判定）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stem: Option<String>,
    /// 每空满分（各空相同时用这个，避免每题都写一遍）
    pub blank_full_score: f64,
    /// 单空分值覆盖（可选）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blank_scores: Option<BlankScoreOverride>,
    /// 题干声明的总分（用于槽位守恒校验，不参与判定）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_total_score: Option<f64>,
    /// 评分空表。TS 的 `Record<string, RubricBlank>`；Rust 用 BTreeMap 保持确定顺序。
    pub blanks: BTreeMap<String, RubricBlank>,
}

/// 单空判定结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlankJudgment {
    pub blank_id: String,
    /// 是否算对
    pub hit: bool,
    /// 命中依据，写进审计记录：answer / acceptable[1] / modifier / points 等
    pub matched_by: String,
    /// 不命中时给人看的原因
    pub reason: String,
}

/// 整题判定结果（对应 TS `judgeQuestion` 的匿名返回 `{ judgments, score }`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionJudgment {
    pub judgments: Vec<BlankJudgment>,
    pub score: f64,
}

/// 校验问题级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RubricIssueLevel {
    Error,
    Warning,
}

impl RubricIssueLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            RubricIssueLevel::Error => "error",
            RubricIssueLevel::Warning => "warning",
        }
    }
}

/// rubric 校验问题。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RubricIssue {
    pub blank_id: String,
    pub level: RubricIssueLevel,
    pub message: String,
}

/* ------------------------------------------------------------ 归一化 */

/// JS 正则 `\s` 的字符集合（比 Rust `char::is_whitespace` 多包含 U+FEFF）。
fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

/// 文本归一化：全角转半角、去空白、统一破折号、去尾部标点。
/// 只做"不影响语义"的规整，不做同义替换（那属于 acceptable 的职责）。
pub fn normalize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            // [\uFF01-\uFF5E] → 对应半角 ASCII
            '\u{FF01}'..='\u{FF5E}' => {
                char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch)
            }
            // [—–－-] → '-'（'－' U+FF0D 已由上一条全角折叠覆盖）
            '—' | '–' | '-' => '-',
            // 空白（含 \u3000、\uFEFF）最终都被 `\s+` 删除：TS 先把 \u3000 换成空格再删
            c if is_js_whitespace(c) => continue,
            c => c,
        };
        out.push(mapped);
    }
    // 去掉尾部连续的 [。.;；,，]
    while let Some(last) = out.chars().last() {
        if matches!(last, '。' | '.' | ';' | '；' | ',' | '，') {
            out.pop();
        } else {
            break;
        }
    }
    out.trim_matches(is_js_whitespace).to_string()
}

/// 去掉修饰词后再比较（仅 fill 使用）。`modifiers` 为空切片等价于 TS 的 `undefined`。
pub fn strip_modifiers(text: &str, modifiers: &[String]) -> String {
    let mut out = normalize_text(text);
    for m in modifiers {
        let mm = normalize_text(m);
        if mm.is_empty() {
            continue;
        }
        out = out.replace(&mm, "");
    }
    out
}

/* ------------------------------------------------------------ 判定 */

/// 判断 needle 是否为 hay 的子序列（用于识别"答案被多写内容包裹"）。
fn is_subsequence(needle: &str, hay: &str) -> bool {
    let needle: Vec<char> = needle.chars().collect();
    let mut i = 0usize;
    for ch in hay.chars() {
        if i < needle.len() && ch == needle[i] {
            i += 1;
        }
    }
    i == needle.len()
}

fn judge_fill(blank: &FillBlank, transcript: &str) -> BlankJudgment {
    let fail = |reason: String| BlankJudgment {
        blank_id: String::new(),
        hit: false,
        matched_by: String::new(),
        reason,
    };
    let pass = |matched_by: String| BlankJudgment {
        blank_id: String::new(),
        hit: true,
        matched_by,
        reason: String::new(),
    };

    let raw = normalize_text(transcript);
    if raw.is_empty() {
        return fail("空白或无法辨认".to_string());
    }

    let forbidden: Vec<String> = blank
        .forbidden_or_empty()
        .iter()
        .map(|s| normalize_text(s))
        .filter(|s| !s.is_empty())
        .collect();
    for f in &forbidden {
        if raw.contains(f.as_str()) {
            return fail(format!("出现错误项「{f}」"));
        }
    }

    let answer = normalize_text(&blank.answer);
    if answer.is_empty() {
        return fail("rubric 缺少标准答案".to_string());
    }

    // 1) 完全等于标准答案
    if raw == answer {
        return pass("answer".to_string());
    }
    // 2) 等于某个等价表述
    for (i, a) in blank.acceptable_or_empty().iter().enumerate() {
        if raw == normalize_text(a) {
            return pass(format!("acceptable[{i}]"));
        }
    }
    // 3) 去掉修饰词后等于标准答案或等价表述
    let stripped = strip_modifiers(transcript, blank.optional_modifiers_or_empty());
    if stripped == answer {
        return pass("modifier".to_string());
    }
    for (i, a) in blank.acceptable_or_empty().iter().enumerate() {
        if stripped == normalize_text(a) {
            return pass(format!("modifier+acceptable[{i}]"));
        }
    }
    // 4) 包含标准答案（按字符顺序）但多了其他实义内容 → 按"多写不算对"判错
    if is_subsequence(&answer, &raw) && raw.chars().count() > answer.chars().count() {
        return fail("包含标准答案但多写了其他内容".to_string());
    }
    fail("与标准答案不等价".to_string())
}

fn judge_explain(blank: &ExplainBlank, transcript: &str) -> BlankJudgment {
    let text = normalize_text(transcript);
    if text.is_empty() {
        return BlankJudgment {
            blank_id: String::new(),
            hit: false,
            matched_by: String::new(),
            reason: "空白或无法辨认".to_string(),
        };
    }
    if blank.points.len() != blank.patterns.len() {
        return BlankJudgment {
            blank_id: String::new(),
            hit: false,
            matched_by: String::new(),
            reason: "rubric 配置错误：points 与 patterns 数量不一致".to_string(),
        };
    }
    let mut hit_points: Vec<usize> = Vec::new();
    let mut miss_points: Vec<usize> = Vec::new();
    for (i, _) in blank.points.iter().enumerate() {
        let ok = blank.patterns[i].iter().any(|p| {
            let n = normalize_text(p);
            !n.is_empty() && text.contains(&n)
        });
        if ok {
            hit_points.push(i);
        } else {
            miss_points.push(i);
        }
    }

    let join_idx = |idx: &[usize]| -> String {
        idx.iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let miss_names = miss_points
        .iter()
        .map(|i| blank.points[*i].clone())
        .collect::<Vec<_>>()
        .join("、");

    let all_hit = miss_points.is_empty();
    if all_hit {
        return BlankJudgment {
            blank_id: String::new(),
            hit: true,
            matched_by: format!("points[{}]", join_idx(&hit_points)),
            reason: String::new(),
        };
    }
    if blank.partial_credit == Some(true) && !hit_points.is_empty() {
        return BlankJudgment {
            blank_id: String::new(),
            hit: true,
            matched_by: format!("partial[{}]", join_idx(&hit_points)),
            reason: format!("只命中部分要点：缺 {miss_names}"),
        };
    }
    BlankJudgment {
        blank_id: String::new(),
        hit: false,
        matched_by: String::new(),
        reason: format!("未同时命中全部要点：缺 {miss_names}"),
    }
}

/// JS `String(number)` 的数字渲染（覆盖常规取值；指数阈值边界不保证逐字符一致）。
fn format_number(v: f64) -> String {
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
        // 同时覆盖 -0：JS String(-0) === "0"
        return "0".to_string();
    }
    format!("{v}")
}

/// 找到第一个匹配 `-?\d+(?:\.\d+)?` 的子串（与 JS `String(transcript).match(...)` 同口径）。
fn first_number_match(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let mut j = i;
        if bytes[j] == b'-' {
            j += 1;
        }
        let digit_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > digit_start {
            // 可选小数部分：小数点后必须至少有一位数字（"1." 只匹配 "1"）
            if j + 1 < bytes.len() && bytes[j] == b'.' && bytes[j + 1].is_ascii_digit() {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
            }
            return Some(&text[i..j]);
        }
        // 前进到下一个字符边界
        i += 1;
        while i < bytes.len() && !text.is_char_boundary(i) {
            i += 1;
        }
    }
    None
}

fn judge_calc(blank: &CalcBlank, transcript: &str) -> BlankJudgment {
    let Some(m) = first_number_match(transcript) else {
        return BlankJudgment {
            blank_id: String::new(),
            hit: false,
            matched_by: String::new(),
            reason: "没有读出数值".to_string(),
        };
    };
    let value = m.parse::<f64>().unwrap_or(f64::NAN);
    if !value.is_finite() {
        return BlankJudgment {
            blank_id: String::new(),
            hit: false,
            matched_by: String::new(),
            reason: "数值非法".to_string(),
        };
    }
    let diff = (value - blank.answer).abs();
    if diff <= blank.tolerance + 1e-9 {
        return BlankJudgment {
            blank_id: String::new(),
            hit: true,
            matched_by: format!("calc({})", format_number(value)),
            reason: String::new(),
        };
    }
    BlankJudgment {
        blank_id: String::new(),
        hit: false,
        matched_by: String::new(),
        reason: format!(
            "数值 {} 超出容差 ±{}",
            format_number(value),
            format_number(blank.tolerance)
        ),
    }
}

/// 判定一个空。
/// essay 不在这里判（要 AI + 复核），返回 hit=false 并标记 matchedBy='essay:needs-ai'，
/// 让调用方知道"这不是判错，是没判"。
pub fn judge_blank(blank_id: &str, blank: &RubricBlank, transcript: &str) -> BlankJudgment {
    let mut j = match blank {
        RubricBlank::Fill(b) => judge_fill(b, transcript),
        RubricBlank::Explain(b) => judge_explain(b, transcript),
        RubricBlank::Calc(b) => judge_calc(b, transcript),
        RubricBlank::Essay(_) => BlankJudgment {
            blank_id: String::new(),
            hit: false,
            matched_by: "essay:needs-ai".to_string(),
            reason: "论述题需 AI 评分 + 人工复核".to_string(),
        },
    };
    j.blank_id = blank_id.to_string();
    j
}

/// 对整题判定，返回逐空结果与得分。
///
/// 与原版一致：得分只按 `blankFullScore` 累计命中数（`blankScores` /
/// `declaredTotalScore` 不参与判定），`essay:needs-ai` 不计入命中。
pub fn judge_question(
    rubric: &Rubric,
    transcripts: &std::collections::HashMap<String, String>,
) -> QuestionJudgment {
    let judgments: Vec<BlankJudgment> = ordered_entries(&rubric.blanks)
        .into_iter()
        .map(|(id, blank)| {
            let transcript = transcripts
                .get(id.as_str())
                .map(|s| s.as_str())
                .unwrap_or("");
            judge_blank(id, blank, transcript)
        })
        .collect();
    let hits = judgments
        .iter()
        .filter(|j| j.hit && j.matched_by != "essay:needs-ai")
        .count();
    QuestionJudgment {
        judgments,
        score: hits as f64 * rubric.blank_full_score,
    }
}

/* ------------------------------------------------------------ 校验与版本 */

/// 与 JS `Object.entries` 一致的枚举顺序：整数索引键（规范的无符号 32 位整数，
/// 且不为 2^32-1）按数值升序排在前面，其余键按字典序（TS 中为插入序；
/// 这里 BTreeMap 只能提供排序后的确定顺序）。
fn ordered_entries(blanks: &BTreeMap<String, RubricBlank>) -> Vec<(&String, &RubricBlank)> {
    let mut index_keys: Vec<(u32, &String)> = Vec::new();
    let mut other_keys: Vec<&String> = Vec::new();
    for key in blanks.keys() {
        match key.parse::<u32>() {
            Ok(n) if n < u32::MAX && n.to_string() == *key => index_keys.push((n, key)),
            _ => other_keys.push(key),
        }
    }
    index_keys.sort_by_key(|(n, _)| *n);
    other_keys.sort();
    let mut out = Vec::with_capacity(blanks.len());
    for (_, key) in index_keys {
        if let Some(b) = blanks.get(key) {
            out.push((key, b));
        }
    }
    for key in other_keys {
        if let Some(b) = blanks.get(key) {
            out.push((key, b));
        }
    }
    out
}

/// 校验 rubric 完整性。**空标准答案必须报错**——否则整题所有学生都会被判错（或全对）。
pub fn validate_rubric(rubric: &Rubric) -> Vec<RubricIssue> {
    let mut issues: Vec<RubricIssue> = Vec::new();
    let root_issue = |level: RubricIssueLevel, message: &str| RubricIssue {
        blank_id: String::new(),
        level,
        message: message.to_string(),
    };

    if rubric.question_id.is_empty() {
        issues.push(root_issue(RubricIssueLevel::Error, "缺少 questionId"));
    }
    if rubric.version < 1 {
        issues.push(root_issue(
            RubricIssueLevel::Error,
            "version 必须是 ≥1 的整数（每次修改必须递增）",
        ));
    }
    if !(rubric.blank_full_score > 0.0) {
        issues.push(root_issue(
            RubricIssueLevel::Error,
            "blankFullScore 必须为正数",
        ));
    }
    if rubric.blanks.is_empty() {
        issues.push(root_issue(RubricIssueLevel::Error, "没有任何评分空"));
    }

    for (id, blank) in ordered_entries(&rubric.blanks) {
        let push = |issues: &mut Vec<RubricIssue>, level: RubricIssueLevel, msg: String| {
            issues.push(RubricIssue {
                blank_id: id.clone(),
                level,
                message: msg,
            });
        };
        match blank {
            RubricBlank::Fill(b) => {
                if normalize_text(&b.answer).is_empty() {
                    push(&mut issues, RubricIssueLevel::Error, "fill 缺少标准答案".to_string());
                }
                let dup = b
                    .acceptable_or_empty()
                    .iter()
                    .filter(|a| normalize_text(a) == normalize_text(&b.answer))
                    .count();
                if dup > 0 {
                    push(&mut issues, RubricIssueLevel::Warning, "acceptable 与答案重复".to_string());
                }
            }
            RubricBlank::Explain(b) => {
                if b.points.is_empty() {
                    push(&mut issues, RubricIssueLevel::Error, "explain 没有要点".to_string());
                }
                if b.points.len() != b.patterns.len() {
                    push(
                        &mut issues,
                        RubricIssueLevel::Error,
                        "points 与 patterns 数量不一致".to_string(),
                    );
                }
                for (i, p) in b.patterns.iter().enumerate() {
                    if p.is_empty() {
                        push(
                            &mut issues,
                            RubricIssueLevel::Error,
                            format!("要点 {} 没有判定关键词", i + 1),
                        );
                    }
                }
            }
            RubricBlank::Calc(b) => {
                if !(b.tolerance >= 0.0) {
                    push(&mut issues, RubricIssueLevel::Error, "calc 容差不能为负".to_string());
                }
            }
            RubricBlank::Essay(b) => {
                if !(b.full_score > 0.0) {
                    push(&mut issues, RubricIssueLevel::Error, "essay 缺少满分".to_string());
                }
            }
        }
    }
    issues
}

/* ------------------------------------------------------------ 内容哈希 */

fn push_json_string(out: &mut String, s: &str) {
    match serde_json::to_string(s) {
        Ok(encoded) => out.push_str(&encoded),
        Err(_) => out.push_str("\"\""),
    }
}

fn push_json_string_array(out: &mut String, arr: &[String]) {
    out.push('[');
    for (i, item) in arr.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_string(out, item);
    }
    out.push(']');
}

/// JSON.stringify 风格的数值：整数不带 `.0`，非有限值写 `null`。
fn push_json_number(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push_str("null");
        return;
    }
    if v == 0.0 {
        out.push('0');
        return;
    }
    if v.fract() == 0.0 && v.abs() < 1e21 {
        out.push_str(&format!("{v:.0}"));
    } else {
        out.push_str(&format!("{v}"));
    }
}

/// 按 TS 接口字段声明顺序序列化一个空（与 JS JSON.stringify 的产物对齐）。
fn serialize_blank_like_js(blank: &RubricBlank) -> String {
    let mut s = String::from("{");
    match blank {
        RubricBlank::Fill(b) => {
            s.push_str("\"type\":\"fill\",\"answer\":");
            push_json_string(&mut s, &b.answer);
            if let Some(acceptable) = &b.acceptable {
                s.push_str(",\"acceptable\":");
                push_json_string_array(&mut s, acceptable);
            }
            if let Some(modifiers) = &b.optional_modifiers {
                s.push_str(",\"optionalModifiers\":");
                push_json_string_array(&mut s, modifiers);
            }
            if let Some(forbidden) = &b.forbidden {
                s.push_str(",\"forbidden\":");
                push_json_string_array(&mut s, forbidden);
            }
            if let Some(partial) = b.partial_credit {
                s.push_str(",\"partialCredit\":");
                s.push_str(if partial { "true" } else { "false" });
            }
        }
        RubricBlank::Explain(b) => {
            s.push_str("\"type\":\"explain\",\"points\":");
            push_json_string_array(&mut s, &b.points);
            s.push_str(",\"patterns\":[");
            for (i, group) in b.patterns.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                push_json_string_array(&mut s, group);
            }
            s.push(']');
            if let Some(partial) = b.partial_credit {
                s.push_str(",\"partialCredit\":");
                s.push_str(if partial { "true" } else { "false" });
            }
        }
        RubricBlank::Calc(b) => {
            s.push_str("\"type\":\"calc\",\"answer\":");
            push_json_number(&mut s, b.answer);
            s.push_str(",\"tolerance\":");
            push_json_number(&mut s, b.tolerance);
            if let Some(unit) = &b.unit {
                s.push_str(",\"unit\":");
                push_json_string(&mut s, unit);
            }
        }
        RubricBlank::Essay(b) => {
            s.push_str("\"type\":\"essay\",\"points\":");
            push_json_string_array(&mut s, &b.points);
            s.push_str(",\"fullScore\":");
            push_json_number(&mut s, b.full_score);
        }
    }
    s.push('}');
    s
}

/// 内容哈希：用于审计"这次判分用的是哪版 rubric"。
///
/// 与 TS 版一致的 64 位 FNV-1a，按 UTF-16 码元迭代；payload 为
/// `{"q":questionId,"v":version,"b":blankFullScore,"blanks":{...}}`。
/// 常规 rubric（键为 `1`、`2`、`3a`… 且非整数键字典序即插入序）的哈希与 TS 逐位一致。
pub fn rubric_hash(rubric: &Rubric) -> String {
    let mut payload = String::new();
    payload.push_str("{\"q\":");
    push_json_string(&mut payload, &rubric.question_id);
    payload.push_str(",\"v\":");
    payload.push_str(&rubric.version.to_string());
    payload.push_str(",\"b\":");
    push_json_number(&mut payload, rubric.blank_full_score);
    payload.push_str(",\"blanks\":{");
    for (i, (id, blank)) in ordered_entries(&rubric.blanks).into_iter().enumerate() {
        if i > 0 {
            payload.push(',');
        }
        push_json_string(&mut payload, id);
        payload.push(':');
        payload.push_str(&serialize_blank_like_js(blank));
    }
    payload.push_str("}}");

    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for unit in payload.encode_utf16() {
        h ^= unit as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn fill(answer: &str) -> FillBlank {
        FillBlank {
            answer: answer.to_string(),
            ..Default::default()
        }
    }

    fn explain(points: &[&str], patterns: &[&[&str]], partial_credit: Option<bool>) -> ExplainBlank {
        ExplainBlank {
            points: strs(points),
            patterns: patterns
                .iter()
                .map(|group| group.iter().map(|s| s.to_string()).collect())
                .collect(),
            partial_credit,
        }
    }

    /// 对应 tests/grading-rubric.test.ts 的 rubric 夹具。
    fn sample_rubric() -> Rubric {
        let blanks = BTreeMap::from([
            ("1".to_string(), RubricBlank::Fill(fill("免疫防御"))),
            (
                "2".to_string(),
                RubricBlank::Explain(explain(
                    &["②<①", "③>②"],
                    &[
                        &["减小", "降低", "变浅"],
                        &["与①无明显差异", "接近正常", "减小较少", "高于②"],
                    ],
                    Some(false),
                )),
            ),
            (
                "3a".to_string(),
                RubricBlank::Fill(FillBlank {
                    acceptable: Some(strs(&["正相关"])),
                    ..fill("正")
                }),
            ),
            (
                "3b".to_string(),
                RubricBlank::Fill(FillBlank {
                    answer: "野生型小鼠和5-HT合成缺陷型小鼠".to_string(),
                    acceptable: Some(strs(&["野生型与缺陷型小鼠"])),
                    optional_modifiers: Some(strs(&["若干只", "等量", "标记过的", "各三只"])),
                    forbidden: Some(strs(&["注射5-HT的缺陷型小鼠"])),
                    partial_credit: None,
                }),
            ),
            (
                "3c".to_string(),
                RubricBlank::Fill(FillBlank {
                    answer: "肠道隐窝深度".to_string(),
                    forbidden: Some(strs(&["5-HT含量"])),
                    ..Default::default()
                }),
            ),
            (
                "4".to_string(),
                RubricBlank::Fill(FillBlank {
                    acceptable: Some(vec![]),
                    ..fill("神经-体液")
                }),
            ),
        ]);
        Rubric {
            question_id: "q20".to_string(),
            version: 1,
            stem: None,
            blank_full_score: 2.0,
            blank_scores: None,
            declared_total_score: None,
            blanks,
        }
    }

    /// 对应 tests/rubric-edge-cases.test.ts 的 rubric 夹具。
    fn edge_rubric() -> Rubric {
        let blanks = BTreeMap::from([
            ("1".to_string(), RubricBlank::Fill(fill("免疫防御"))),
            (
                "2".to_string(),
                RubricBlank::Explain(explain(
                    &["②<①", "③>②"],
                    &[
                        &["比①组低", "比①低", "低于①", "减小", "降低", "变浅", "下降"],
                        &[
                            "比②组高",
                            "比②高",
                            "高于②",
                            "增大",
                            "恢复",
                            "接近正常",
                            "无明显差异",
                            "减小较少",
                            "减小得少",
                        ],
                    ],
                    Some(false),
                )),
            ),
            (
                "3a".to_string(),
                RubricBlank::Fill(FillBlank {
                    acceptable: Some(strs(&["正相关"])),
                    ..fill("正")
                }),
            ),
            (
                "3b".to_string(),
                RubricBlank::Fill(FillBlank {
                    answer: "野生型小鼠和5-HT合成缺陷型小鼠".to_string(),
                    acceptable: Some(strs(&[
                        "野生型与缺陷型小鼠",
                        "野生型和缺陷型小鼠",
                        "野生型小鼠和缺陷型小鼠",
                        "野生型小鼠与缺陷型小鼠",
                    ])),
                    optional_modifiers: Some(strs(&[
                        "若干只",
                        "等量",
                        "标记过的",
                        "各三只",
                        "生理状态一致的",
                    ])),
                    forbidden: Some(strs(&[
                        "注射5-HT的缺陷型小鼠",
                        "注射了生理盐水的野生型小鼠",
                    ])),
                    partial_credit: None,
                }),
            ),
            (
                "3c".to_string(),
                RubricBlank::Fill(FillBlank {
                    answer: "肠道隐窝深度".to_string(),
                    forbidden: Some(strs(&["5-HT含量", "5-HT的含量"])),
                    ..Default::default()
                }),
            ),
            (
                "4".to_string(),
                RubricBlank::Fill(FillBlank {
                    answer: "神经-体液".to_string(),
                    acceptable: Some(strs(&["神经体液", "神经—体液"])),
                    ..Default::default()
                }),
            ),
        ]);
        Rubric {
            question_id: "q20".to_string(),
            version: 1,
            stem: None,
            blank_full_score: 2.0,
            blank_scores: None,
            declared_total_score: None,
            blanks,
        }
    }

    fn judge(rubric: &Rubric, blank_id: &str, text: &str) -> BlankJudgment {
        judge_blank(blank_id, &rubric.blanks[blank_id], text)
    }

    /* ═══════════════════════════ grading-rubric.test.ts 的诊断用例 ═══════════════════════════ */

    #[test]
    fn normalize_fullwidth_whitespace_and_dashes() {
        assert_eq!(normalize_text(" 神 经—体 液 "), "神经-体液");
        assert_eq!(normalize_text("正。"), "正");
    }

    #[test]
    fn strip_modifiers_removes_listed_words() {
        assert_eq!(
            strip_modifiers(
                "若干只野生型小鼠和5-HT合成缺陷型小鼠",
                &strs(&["若干只"])
            ),
            "野生型小鼠和5-HT合成缺陷型小鼠"
        );
    }

    #[test]
    fn fill_answer_acceptable_and_modifier_all_hit() {
        let r = sample_rubric();
        assert!(judge(&r, "1", "免疫防御").hit);
        assert!(judge(&r, "3a", "正相关").matched_by.contains("acceptable"));
        assert_eq!(judge(&r, "3b", "若干只野生型小鼠和5-HT合成缺陷型小鼠").matched_by, "modifier");
    }

    #[test]
    fn fill_extra_meaningful_content_is_wrong() {
        let r = sample_rubric();
        let j = judge(&r, "1", "免疫自稳，防御");
        assert!(!j.hit);
        assert!(j.reason.contains("多写"));
    }

    #[test]
    fn fill_forbidden_anywhere_is_wrong() {
        let r = sample_rubric();
        assert!(!judge(&r, "3c", "5-HT含量、肠道隐窝深度").hit);
        assert!(!judge(&r, "3b", "注射5-HT的缺陷型小鼠").hit);
    }

    #[test]
    fn fill_blank_and_unrecognized_are_wrong() {
        let r = sample_rubric();
        assert!(!judge(&r, "1", "").hit);
        assert!(!judge(&r, "1", "[未作答]").hit);
    }

    #[test]
    fn explain_requires_all_points() {
        let r = sample_rubric();
        let j = judge(&r, "2", "②组深度减小，③组与①无明显差异");
        assert!(j.hit);
        assert!(j.matched_by.contains("points"));
    }

    #[test]
    fn explain_partial_point_without_partial_credit_is_zero() {
        let r = sample_rubric();
        let j = judge(&r, "2", "②组深度减小，仅此而已");
        assert!(!j.hit);
        assert!(j.reason.contains("未同时命中"));
    }

    #[test]
    fn explain_mismatched_points_and_patterns_reports_config_error() {
        let bad = RubricBlank::Explain(ExplainBlank {
            points: strs(&["a", "b"]),
            patterns: vec![strs(&["x"])],
            partial_credit: None,
        });
        let j = judge_blank("2", &bad, "x");
        assert!(j.reason.contains("配置错误"));
    }

    #[test]
    fn judge_question_sums_all_blanks() {
        let r = sample_rubric();
        let transcripts = HashMap::from([
            ("1".to_string(), "免疫防御".to_string()),
            ("2".to_string(), "②组减小，③组与①无明显差异".to_string()),
            ("3a".to_string(), "正".to_string()),
            (
                "3b".to_string(),
                "若干只野生型小鼠和5-HT合成缺陷型小鼠".to_string(),
            ),
            ("3c".to_string(), "肠道隐窝深度".to_string()),
            ("4".to_string(), "神经-体液".to_string()),
        ]);
        let res = judge_question(&r, &transcripts);
        assert_eq!(res.judgments.len(), 6);
        assert_eq!(res.score, 12.0);
    }

    #[test]
    fn validate_empty_answer_is_error() {
        let bad = Rubric {
            question_id: "q".to_string(),
            version: 1,
            stem: None,
            blank_full_score: 2.0,
            blank_scores: None,
            declared_total_score: None,
            blanks: BTreeMap::from([(
                "a".to_string(),
                RubricBlank::Fill(fill("")),
            )]),
        };
        assert!(validate_rubric(&bad)
            .iter()
            .any(|i| i.level == RubricIssueLevel::Error && i.message.contains("标准答案")));
    }

    #[test]
    fn validate_version_must_be_positive() {
        let bad = Rubric {
            version: 0,
            ..sample_rubric()
        };
        assert!(validate_rubric(&bad)
            .iter()
            .any(|i| i.blank_id.is_empty() && i.message.contains("version")));
    }

    #[test]
    fn rubric_hash_is_sensitive_to_version_and_content() {
        let r = sample_rubric();
        let h1 = rubric_hash(&r);
        let h2 = rubric_hash(&Rubric { version: 2, ..r.clone() });
        let mut changed = r.clone();
        changed
            .blanks
            .insert("1".to_string(), RubricBlank::Fill(fill("免疫自稳")));
        let h3 = rubric_hash(&changed);
        assert_ne!(h1, h2);
        assert_ne!(h1, h3);
    }

    /* ═══════════════════════════ rubric-edge-cases.test.ts 的 53 个样本 ═══════════════════════════ */

    struct Case {
        blank: &'static str,
        text: &'static str,
        hit: bool,
        why: &'static str,
    }

    const CASES: &[Case] = &[
        // ── 空白类：不能判对，也不能崩
        Case { blank: "1", text: "", hit: false, why: "空白" },
        Case { blank: "1", text: "[未作答]", hit: false, why: "标记未作答" },
        Case { blank: "1", text: "[无法辨认]", hit: false, why: "无法辨认" },
        Case { blank: "1", text: "   ", hit: false, why: "纯空格" },
        Case { blank: "1", text: "　", hit: false, why: "全角空格" },
        // ── 全角/标点/空格：不影响语义
        Case { blank: "1", text: "免疫防御。", hit: true, why: "尾部句号" },
        Case { blank: "1", text: " 免疫 防御 ", hit: true, why: "中间空格" },
        Case { blank: "1", text: "免疫防御，", hit: true, why: "尾部逗号" },
        Case { blank: "3a", text: "正。", hit: true, why: "答案带句号" },
        Case { blank: "4", text: "神经—体液", hit: true, why: "破折号等价" },
        Case { blank: "4", text: "神经体液", hit: true, why: "无连字符" },
        // ── 错别字：判错（不能替学生改对）
        Case { blank: "1", text: "免疫防卸", hit: false, why: "错别字（卸/御）" },
        Case { blank: "1", text: "免疫自御", hit: false, why: "错别字（自/防）" },
        Case { blank: "4", text: "休液", hit: false, why: "错别字（休/体）" },
        Case { blank: "3c", text: "肠道隐窝深渡", hit: false, why: "错别字（渡/度）" },
        // ── 同义表述：算对
        Case { blank: "3b", text: "野生型和缺陷型小鼠", hit: true, why: "省略 5-HT 合成" },
        Case { blank: "3b", text: "野生型小鼠和缺陷型小鼠", hit: true, why: "acceptable 表" },
        Case { blank: "4", text: "神经调节和体液调节", hit: false, why: "改写但不是标准表述" },
        // ── 修饰词：不扣分
        Case { blank: "3b", text: "若干只野生型小鼠和5-HT合成缺陷型小鼠", hit: true, why: "修饰词白名单" },
        Case { blank: "3b", text: "等量野生型小鼠和5-HT合成缺陷型小鼠", hit: true, why: "等量" },
        Case { blank: "3b", text: "各三只野生型小鼠和5-HT合成缺陷型小鼠", hit: true, why: "各三只" },
        Case { blank: "3b", text: "标记过的野生型小鼠和5-HT合成缺陷型小鼠", hit: true, why: "标记过的" },
        // ── 多写错误项：判错（老师确认的口径）
        Case { blank: "1", text: "免疫自稳，防御", hit: false, why: "含错误项自稳" },
        Case { blank: "1", text: "免疫自稳、防御", hit: false, why: "含错误项自稳" },
        Case { blank: "3c", text: "5-HT含量、肠道隐窝深度", hit: false, why: "含错误项 5-HT 含量" },
        Case { blank: "3c", text: "肠道隐窝深度和5-HT含量", hit: false, why: "错误项在后" },
        Case { blank: "4", text: "体液", hit: false, why: "缺神经调节" },
        Case { blank: "4", text: "神经", hit: false, why: "缺体液调节" },
        Case { blank: "4", text: "神经-体液-免疫", hit: false, why: "多写免疫" },
        Case { blank: "4", text: "体液-神经-体液", hit: false, why: "多写且重复" },
        Case { blank: "3b", text: "注射5-HT的缺陷型小鼠", hit: false, why: "forbidden 命中" },
        Case { blank: "3b", text: "注射了生理盐水的野生型小鼠", hit: false, why: "材料错" },
        // ── 方向写反：判错（本次实测高频错）
        Case { blank: "3a", text: "负", hit: false, why: "方向写反" },
        Case { blank: "3a", text: "负相关", hit: false, why: "方向写反（带无关词）" },
        Case { blank: "3a", text: "正相关", hit: true, why: "带无关词但方向对" },
        Case { blank: "3a", text: "负正", hit: false, why: "两个方向都写" },
        // ── 依据题：必须两个关系点
        Case { blank: "2", text: "②组比①组低，③组比②组高", hit: true, why: "标准表述" },
        Case { blank: "2", text: "②组深度减小，③组与①无明显差异", hit: true, why: "等价表述（恢复）" },
        Case { blank: "2", text: "未切断时减小，切断后减小得少", hit: true, why: "口语化等价" },
        Case { blank: "2", text: "③组接近正常，②组降低", hit: true, why: "词序不同" },
        Case { blank: "2", text: "②组深度减小", hit: false, why: "只答一个关系点" },
        Case { blank: "2", text: "③组比②组高", hit: false, why: "只答另一个关系点" },
        Case { blank: "2", text: "SD 会损伤 ISC 并通过迷走神经发挥作用", hit: false, why: "复述题干结论，没给依据" },
        Case { blank: "2", text: "", hit: false, why: "空白" },
        // ── 乱码/符号/英文：判错且不崩
        Case { blank: "1", text: "???", hit: false, why: "乱码" },
        Case { blank: "1", text: "...", hit: false, why: "只有标点" },
        Case { blank: "1", text: "abc", hit: false, why: "英文" },
        Case { blank: "1", text: "①②③", hit: false, why: "圈号" },
        Case { blank: "1", text: "免疫防御免疫防御免疫防御免疫防御", hit: false, why: "重复多写" },
        Case { blank: "1", text: "我不知道", hit: false, why: "明确不知道" },
        // ── 涂改/混合：判错或按最后写法
        Case { blank: "1", text: "免疫防御（划掉免疫自稳）", hit: false, why: "含涂改说明的混合文本" },
        Case { blank: "3c", text: "隐窝深度", hit: false, why: "缺\"肠道\"" },
        Case { blank: "3c", text: "肠道隐窝深度", hit: true, why: "标准答案" },
    ];

    #[test]
    fn edge_cases_hit_and_evidence_contract() {
        let r = edge_rubric();
        assert!(CASES.len() >= 50, "样本表规模足够（防止表被删空后测试空转）");
        assert!(CASES.iter().any(|c| c.hit));
        assert!(CASES.iter().filter(|c| !c.hit).count() >= 20);
        for c in CASES {
            let j = judge(&r, c.blank, c.text);
            assert_eq!(j.hit, c.hit, "空 {}：{} → 期望 {}，实际 {}（reason={}）", c.blank, c.why, c.hit, j.hit, j.reason);
            assert_eq!(j.blank_id, c.blank, "blankId 必须回填（{}）", c.why);
            // 判对必须有可追溯依据；判错必须给出人话理由
            if j.hit {
                assert!(!j.matched_by.is_empty(), "命中必须写 matchedBy（{}）", c.why);
            } else {
                assert!(!j.reason.is_empty(), "判错必须写 reason（{}）", c.why);
            }
        }
    }

    #[test]
    fn edge_all_wrong_paper_scores_zero() {
        let r = edge_rubric();
        let transcripts = HashMap::from([
            ("1".to_string(), "免疫自稳，防御".to_string()),
            ("2".to_string(), "②组深度减小".to_string()),
            ("3a".to_string(), "负".to_string()),
            ("3b".to_string(), "注射5-HT的缺陷型小鼠".to_string()),
            ("3c".to_string(), "5-HT含量".to_string()),
            ("4".to_string(), "体液".to_string()),
        ]);
        let res = judge_question(&r, &transcripts);
        assert_eq!(res.score, 0.0);
        assert!(res
            .judgments
            .iter()
            .all(|j| !j.hit && !j.reason.is_empty()));
    }

    #[test]
    fn edge_full_marks_paper_scores_twelve() {
        let r = edge_rubric();
        let transcripts = HashMap::from([
            ("1".to_string(), "免疫防御".to_string()),
            ("2".to_string(), "②组比①组低，③组比②组高".to_string()),
            ("3a".to_string(), "正".to_string()),
            (
                "3b".to_string(),
                "若干只野生型小鼠和5-HT合成缺陷型小鼠".to_string(),
            ),
            ("3c".to_string(), "肠道隐窝深度".to_string()),
            ("4".to_string(), "神经-体液".to_string()),
        ]);
        let res = judge_question(&r, &transcripts);
        assert_eq!(res.score, 12.0);
    }

    #[test]
    fn edge_case_table_size_and_balance() {
        // 原测试中的规模断言单独成测，失败时定位更直接
        assert_eq!(CASES.len(), 53);
        assert!(CASES.iter().any(|c| c.hit));
        assert!(CASES.iter().filter(|c| !c.hit).count() >= 20);
    }

    /* ═══════════════════════════ 补充：哈希、serde 与未在原测试覆盖的校验分支 ═══════════════════════════ */

    #[test]
    fn rubric_hash_matches_ts_reference_values() {
        // 期望值由原 TS 实现（Node 24）对同一夹具计算：
        //   payload = JSON.stringify({ q, v, b, blanks })
        //   h = 0xcbf29ce484222325n; 逐 UTF-16 码元 h ^= code; h = (h * 0x100000001b3n) & mask
        //   h.toString(16).padStart(16, '0')
        // （JS 对象的整数索引键 1/2/4 会排在 3a/3b/3c 之前，ordered_entries 复现了这一顺序）
        assert_eq!(rubric_hash(&sample_rubric()), "0cd86ac22a5bd9ca");
        assert_eq!(rubric_hash(&edge_rubric()), "5684d6fc6660735f");
    }

    #[test]
    fn serde_deserializes_ts_shaped_rubric() {
        let json = serde_json::json!({
            "questionId": "q20",
            "version": 1,
            "blankFullScore": 2,
            "blanks": {
                "1": { "type": "fill", "answer": "免疫防御" },
                "2": {
                    "type": "explain",
                    "points": ["②<①", "③>②"],
                    "patterns": [["减小", "降低", "变浅"], ["与①无明显差异", "接近正常", "减小较少", "高于②"]],
                    "partialCredit": false
                },
                "3a": { "type": "fill", "answer": "正", "acceptable": ["正相关"] },
                "ci": { "type": "calc", "answer": 3.5, "tolerance": 0.01, "unit": "mol" },
                "es": { "type": "essay", "points": ["要点一"], "fullScore": 6 }
            }
        });
        let r: Rubric = serde_json::from_value(json).unwrap();
        assert_eq!(r.question_id, "q20");
        assert_eq!(r.blanks["1"].blank_type(), BlankType::Fill);
        assert_eq!(r.blanks["2"].blank_type(), BlankType::Explain);
        assert_eq!(r.blanks["ci"].blank_type(), BlankType::Calc);
        assert_eq!(r.blanks["es"].blank_type(), BlankType::Essay);
        assert!(matches!(
            &r.blanks["ci"],
            RubricBlank::Calc(b) if b.answer == 3.5 && b.tolerance == 0.01 && b.unit.as_deref() == Some("mol")
        ));
        // 再序列化必须仍是带 type 标签的 JSON 对象
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["blanks"]["1"]["type"], "fill");
        assert_eq!(v["blanks"]["2"]["type"], "explain");
        assert_eq!(v["blanks"]["ci"]["type"], "calc");
        assert_eq!(v["blanks"]["es"]["type"], "essay");
        assert_eq!(v["blanks"]["es"]["fullScore"], 6.0);
        assert_eq!(v["blanks"]["ci"]["answer"], 3.5);
    }

    #[test]
    fn calc_extracts_first_number_and_honours_tolerance() {
        let blank = RubricBlank::Calc(CalcBlank {
            answer: 3.5,
            tolerance: 0.01,
            unit: None,
        });
        let hit = judge_blank("c", &blank, "结果约为 3.51 mol");
        assert!(hit.hit);
        assert_eq!(hit.matched_by, "calc(3.51)");
        let miss = judge_blank("c", &blank, "结果约为 3.6 mol");
        assert!(!miss.hit);
        assert_eq!(miss.reason, "数值 3.6 超出容差 ±0.01");
        assert_eq!(judge_blank("c", &blank, "无法计算").reason, "没有读出数值");
        // 负号与小数
        let neg = RubricBlank::Calc(CalcBlank {
            answer: -5.25,
            tolerance: 0.0,
            unit: None,
        });
        assert_eq!(judge_blank("c", &neg, "x=-5.25").matched_by, "calc(-5.25)");
        // 容差边界含 1e-9 浮点余量
        let edge = RubricBlank::Calc(CalcBlank {
            answer: 0.3,
            tolerance: 0.0,
            unit: None,
        });
        assert!(judge_blank("c", &edge, "0.3000000001").hit);
        // 科学计数法只读出首个数，与 TS 正则一致
        let sci = judge_blank("c", &blank, "1e-9");
        assert!(!sci.hit);
        assert_eq!(sci.matched_by, "");
    }

    #[test]
    fn explain_partial_credit_marks_hit_with_reason() {
        let blank = RubricBlank::Explain(ExplainBlank {
            points: strs(&["甲", "乙", "丙"]),
            patterns: vec![strs(&["a"]), strs(&["b"]), strs(&["c"])],
            partial_credit: Some(true),
        });
        let j = judge_blank("e", &blank, "a 和 c 都有");
        assert!(j.hit);
        assert_eq!(j.matched_by, "partial[0,2]");
        assert_eq!(j.reason, "只命中部分要点：缺 乙");
        // 一个都没命中时 partialCredit 也不给分
        let none = judge_blank("e", &blank, "完全不相关");
        assert!(!none.hit);
        assert_eq!(none.reason, "未同时命中全部要点：缺 甲、乙、丙");
        // 空 pattern 视为无效模式，不能被空串命中
        let blank2 = RubricBlank::Explain(ExplainBlank {
            points: strs(&["甲"]),
            patterns: vec![strs(&["", "a"])],
            partial_credit: None,
        });
        let j2 = judge_blank("e", &blank2, "a");
        assert!(j2.hit);
        assert_eq!(j2.matched_by, "points[0]");
    }

    #[test]
    fn essay_is_not_judged_and_not_counted() {
        let essay = RubricBlank::Essay(EssayBlank {
            points: strs(&["要点"]),
            full_score: 6.0,
        });
        let j = judge_blank("es", &essay, "任何作答");
        assert!(!j.hit);
        assert_eq!(j.blank_id, "es");
        assert_eq!(j.matched_by, "essay:needs-ai");
        assert_eq!(j.reason, "论述题需 AI 评分 + 人工复核");
        let r = sample_rubric();
        let res = judge_question(&r, &HashMap::new());
        // 缺转写时 fill/explain 均为未命中，无论述空
        assert_eq!(res.score, 0.0);
        assert_eq!(res.judgments.len(), 6);
        assert!(res.judgments.iter().all(|j| !j.hit));
    }

    #[test]
    fn judge_question_reads_optional_blank_scores_but_keeps_ts_scoring() {
        let mut r = sample_rubric();
        r.blank_scores = Some(BTreeMap::from([("1".to_string(), 4.0)]));
        r.declared_total_score = Some(14.0);
        let transcripts = HashMap::from([("1".to_string(), "免疫防御".to_string())]);
        let res = judge_question(&r, &transcripts);
        // TS judgeQuestion 只按 blankFullScore 累计命中数，覆盖分值不参与
        assert_eq!(res.score, 2.0);
        assert_eq!(res.judgments.len(), 6);
        assert_eq!(res.judgments[0].blank_id, "1");
    }

    #[test]
    fn validate_reports_all_configured_issues() {
        let r = Rubric {
            question_id: String::new(),
            version: 0,
            stem: None,
            blank_full_score: 0.0,
            blank_scores: None,
            declared_total_score: None,
            blanks: BTreeMap::from([
                (
                    "f".to_string(),
                    RubricBlank::Fill(FillBlank {
                        answer: "正".to_string(),
                        acceptable: Some(strs(&["正。"])),
                        ..Default::default()
                    }),
                ),
                (
                    "e".to_string(),
                    RubricBlank::Explain(ExplainBlank {
                        points: vec![],
                        patterns: vec![strs(&["x"])],
                        partial_credit: None,
                    }),
                ),
                (
                    "e2".to_string(),
                    RubricBlank::Explain(ExplainBlank {
                        points: strs(&["a", "b"]),
                        patterns: vec![strs(&["x"]), vec![]],
                        partial_credit: None,
                    }),
                ),
                (
                    "c".to_string(),
                    RubricBlank::Calc(CalcBlank {
                        answer: 1.0,
                        tolerance: -1.0,
                        unit: None,
                    }),
                ),
                (
                    "s".to_string(),
                    RubricBlank::Essay(EssayBlank {
                        points: vec![],
                        full_score: 0.0,
                    }),
                ),
            ]),
        };
        let issues = validate_rubric(&r);
        let has = |blank_id: &str, level: RubricIssueLevel, msg: &str| {
            issues
                .iter()
                .any(|i| i.blank_id == blank_id && i.level == level && i.message == msg)
        };
        assert!(has("", RubricIssueLevel::Error, "缺少 questionId"));
        assert!(has(
            "",
            RubricIssueLevel::Error,
            "version 必须是 ≥1 的整数（每次修改必须递增）"
        ));
        assert!(has("", RubricIssueLevel::Error, "blankFullScore 必须为正数"));
        assert!(has("f", RubricIssueLevel::Warning, "acceptable 与答案重复"));
        assert!(has("e", RubricIssueLevel::Error, "explain 没有要点"));
        assert!(has("e", RubricIssueLevel::Error, "points 与 patterns 数量不一致"));
        assert!(has("e2", RubricIssueLevel::Error, "要点 2 没有判定关键词"));
        assert!(has("c", RubricIssueLevel::Error, "calc 容差不能为负"));
        assert!(has("s", RubricIssueLevel::Error, "essay 缺少满分"));
        // 有效 rubric 无任何问题
        assert!(validate_rubric(&sample_rubric()).is_empty());
        // edge 夹具的 '4' 把「神经—体液」放进 acceptable，归一化后与标准答案重复，
        // 按 TS 口径应得到一条 warning（原测试集未对该夹具调用 validateRubric）
        let edge_issues = validate_rubric(&edge_rubric());
        assert_eq!(edge_issues.len(), 1);
        assert_eq!(edge_issues[0].blank_id, "4");
        assert_eq!(edge_issues[0].level, RubricIssueLevel::Warning);
        assert_eq!(edge_issues[0].message, "acceptable 与答案重复");
        // level 的 serde 字面量与 TS 一致
        assert_eq!(serde_json::to_string(&RubricIssueLevel::Error).unwrap(), "\"error\"");
        assert_eq!(serde_json::to_string(&RubricIssueLevel::Warning).unwrap(), "\"warning\"");
    }

    #[test]
    fn validate_empty_blanks_and_nan_full_score() {
        let r = Rubric {
            question_id: "q".to_string(),
            version: 1,
            stem: None,
            blank_full_score: f64::NAN,
            blank_scores: None,
            declared_total_score: None,
            blanks: BTreeMap::new(),
        };
        let issues = validate_rubric(&r);
        assert!(issues.iter().any(|i| i.message == "没有任何评分空"));
        assert!(issues.iter().any(|i| i.message == "blankFullScore 必须为正数"));
    }

    #[test]
    fn normalize_text_edge_behaviour() {
        // 全角 ASCII 全部折半角
        assert_eq!(normalize_text("ＡＢＣ１２３！"), "ABC123!");
        // 各类破折号统一为 '-'
        assert_eq!(normalize_text("甲–乙—丙－丁-戊"), "甲-乙-丙-丁-戊");
        // 仅去尾部标点；中间标点保留（全角逗号/分号先折成半角 ASCII 再参与裁切）
        assert_eq!(normalize_text("甲，乙。；"), "甲,乙");
        assert_eq!(normalize_text("甲。乙"), "甲。乙");
        assert_eq!(normalize_text("（甲）"), "(甲)");
        // 各种空白（含不间断空格、BOM）全部移除
        assert_eq!(normalize_text(" 甲\t乙\n丙\r丁\u{00A0}戊\u{FEFF}己 "), "甲乙丙丁戊己");
        // 只有标点/空白 → 空串（含全角空格 U+3000：TS 先换成空格再被 \s+ 删除）
        assert_eq!(normalize_text(" ... "), "");
        assert_eq!(normalize_text("　"), "");
        assert_eq!(normalize_text("甲　乙"), "甲乙");
        assert_eq!(normalize_text(""), "");
    }

    #[test]
    fn strip_modifiers_skips_empty_and_normalizes_modifier() {
        let modifiers = strs(&["", "   ", "若 干 只", "—"]);
        assert_eq!(strip_modifiers("若干只甲-乙", &modifiers), "甲乙");
        assert_eq!(strip_modifiers("甲 乙。", &[]), "甲乙");
    }
}
