//! 客观题本地比对 —— **纯函数，零网络、零 token**（移植自 `src/shared/objective.ts`）。
//!
//! 判错代价不对称：误判为「对」不会有人发现，误判为「错」还能被申诉发现。
//! 因此凡是不确定的情况一律判错并附带原因，让上层提示教师复核，而不是悄悄猜。

use serde::{Deserialize, Serialize};

/// 全角空格 U+3000：它与 ASCII 空格语义一致，单独处理。
const FULLWIDTH_SPACE: u32 = 0x3000;

/// 需要全角→半角转换的字符白名单。
///
/// 不能整段处理 U+FF01~U+FF5E：里面混着 `，` `。` `；` `：` `？` `！` `、` 等中文标点，
/// 整段转换会破坏语文答案原文。白名单只保留输入法手滑会产生、且语义与 ASCII 等价的字符。
fn is_fullwidth_in_map(code: u32) -> bool {
    matches!(
        code,
        // ０-９
        0xff10..=0xff19
        // Ａ-Ｚ
        | 0xff21..=0xff3a
        // ａ-ｚ
        | 0xff41..=0xff5a
        // （）〔〕 —— 与 ASCII 括号语义一致
        | 0xff08 | 0xff09 | 0xff3b | 0xff3d
        // ． ＿ ～ ＠ ＋ － ＊ ／ ＝
        | 0xff0e | 0xff3f | 0xff5e | 0xff20 | 0xff0b | 0xff0d | 0xff0a | 0xff0f | 0xff1d
        // ＼ ｜ ＜ ＞
        | 0xff3c | 0xff5c | 0xff1c | 0xff1e
        // ＇ ＂
        | 0xff07 | 0xff02
    )
}

/// 全角转半角（仅白名单字符 + U+3000 全角空格）。
///
/// **刻意不动中文文字与中文标点**：语文/英语答案里中文标点可能就是答案的一部分。
pub fn to_half_width(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if code == FULLWIDTH_SPACE {
            out.push(' ');
        } else if is_fullwidth_in_map(code) {
            match char::from_u32(code - 0xfee0) {
                Some(mapped) => out.push(mapped),
                None => out.push(ch),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_invisible(c: char) -> bool {
    matches!(
        c as u32,
        // 零宽与方向控制符：U+200B~U+200F
        0x200b..=0x200f
        // BOM / 零宽不换行空格
        | 0xfeff | 0x2060
        // 软连字符（PDF 断行处常见）
        | 0x00ad
        // 其余 C0/C1 控制字符（\t 与 \n 保留）
        | 0x0000..=0x0008 | 0x000b..=0x001f | 0x007f..=0x009f
    )
}

/// 去掉不可见字符（零宽、BOM、软连字符、除 `\t` `\n` 外的控制字符）。
pub fn strip_invisible(s: &str) -> String {
    s.chars().filter(|&c| !is_invisible(c)).collect()
}

/// ECMAScript `\s` 的空白集合（含 U+FEFF，不含 U+0085）。
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c as u32,
        0x0009 | 0x000a | 0x000b | 0x000c | 0x000d | 0x0020 | 0x00a0 | 0x1680
            | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

/// 对齐 JS `String.prototype.trim()` 的裁剪。
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// 对齐 JS `String.prototype.slice(0, max_units)`（按 UTF-16 码元计数，不拆代理对）。
///
/// JS 在代理对恰好跨界时可能切出孤立代理项，Rust 字符串无法表示孤立代理项，
/// 这里在跨界处停止；BMP 字符（含全部常用汉字）与 JS 完全一致。
pub(crate) fn truncate_utf16(s: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    for (idx, ch) in s.char_indices() {
        let len = ch.len_utf16();
        if units + len > max_units {
            return &s[..idx];
        }
        units += len;
    }
    s
}

/// 归一化选项（默认全部为 true）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NormalizeOptions {
    /// 忽略大小写。默认 true。区分化学符号等场景可传 false。
    pub ignore_case: bool,
    /// 忽略所有空白。默认 true。
    pub ignore_space: bool,
    /// 统一常见中英文标点变体。默认 true（只在比对时等价，不改原答案）。
    pub unify_punct: bool,
}

impl Default for NormalizeOptions {
    fn default() -> Self {
        Self {
            ignore_case: true,
            ignore_space: true,
            unify_punct: true,
        }
    }
}

fn unify_punct_char(c: char) -> char {
    match c {
        '，' => ',',
        '。' => '.',
        '？' => '?',
        '！' => '!',
        '；' => ';',
        '：' => ':',
        '、' => ',',
        '（' => '(',
        '）' => ')',
        '【' => '[',
        '】' => ']',
        '「' => '"',
        '」' => '"',
        '《' => '<',
        '》' => '>',
        _ => c,
    }
}

/// 答案归一化。**只用于比对，不用于展示**。
///
/// 空答案归一化后仍是空，且不接受任何"模糊匹配"——绝不能让"没作答"匹配上"正确答案"。
pub fn normalize_answer(raw: &str, opts: &NormalizeOptions) -> String {
    let mut s = strip_invisible(raw);
    s = to_half_width(&s);
    if opts.unify_punct {
        s = s.chars().map(unify_punct_char).collect();
    }
    if opts.ignore_case {
        s = s.to_lowercase();
    }
    if opts.ignore_space {
        s.chars().filter(|c| !is_js_whitespace(*c)).collect()
    } else {
        // 不忽略空白也要收敛连续空白与首尾，否则 "a  b" 与 "a b" 不等。
        let trimmed = js_trim(&s);
        let mut out = String::with_capacity(trimmed.len());
        let mut in_space_run = false;
        for c in trimmed.chars() {
            if c == ' ' || c == '\t' {
                if !in_space_run {
                    out.push(' ');
                    in_space_run = true;
                }
            } else {
                out.push(c);
                in_space_run = false;
            }
        }
        out
    }
}

/// 归一化后是否为空（含全角空格、零宽字符等"看起来有内容"的情况）。
pub fn is_blank(raw: &str, opts: &NormalizeOptions) -> bool {
    normalize_answer(raw, opts).is_empty()
}

/// 判定结论。serde 序列化为 snake_case：
/// `correct` / `correct_alt` / `blank` / `wrong` / `suspect`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectiveVerdict {
    /// 归一化后完全一致
    Correct,
    /// 与备选答案之一一致
    CorrectAlt,
    /// 学生未作答（归一化后为空）——不是错，是缺考
    Blank,
    /// 明确不一致
    Wrong,
    /// 疑似写法差异，需要人工确认（不自动给分）
    Suspect,
}

/// 各判定对应的置信度（对应 TS 的 `VERDICT_CONFIDENCE`）。
///
/// 判错给 1.0：本地比对对"不一致"这个结论本身是确定的；
/// suspect 给 0.5，低于 0.75 阈值，必然进复核队列，且不自动给分。
pub const VERDICT_CONFIDENCE: [(ObjectiveVerdict, f64); 5] = [
    (ObjectiveVerdict::Correct, 1.0),
    (ObjectiveVerdict::CorrectAlt, 1.0),
    (ObjectiveVerdict::Blank, 1.0),
    (ObjectiveVerdict::Wrong, 1.0),
    (ObjectiveVerdict::Suspect, 0.5),
];

impl ObjectiveVerdict {
    pub fn confidence(self) -> f64 {
        match self {
            ObjectiveVerdict::Correct | ObjectiveVerdict::CorrectAlt | ObjectiveVerdict::Blank | ObjectiveVerdict::Wrong => 1.0,
            ObjectiveVerdict::Suspect => 0.5,
        }
    }
}

/// 等价于 TS 函数访问 `VERDICT_CONFIDENCE[verdict]`。
pub fn verdict_confidence(verdict: ObjectiveVerdict) -> f64 {
    verdict.confidence()
}

/// 单题比对结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectiveResult {
    pub verdict: ObjectiveVerdict,
    /// 是否应当计分。只有 correct / correct_alt 为 true。
    pub awarded: bool,
    /// 归一化后的学生答案（诊断用）。
    pub normalized: String,
    /// 归一化后的标准答案。
    pub expected: String,
    /// 人类可读的判定原因。判错时必须给出。
    pub reason: String,
    /// 是否需要人工复核。
    pub needs_review: bool,
}

/// 比对选项。
#[derive(Debug, Clone)]
pub struct CompareOptions {
    pub ignore_case: bool,
    pub ignore_space: bool,
    pub unify_punct: bool,
    /// 等价答案列表（同一题的不同正确写法），由教师逐题给出。
    pub acceptable: Vec<String>,
    /// 选项内容映射 `(letter, text)`，保持顺序以便与 TS 对象遍历顺序一致。
    pub option_text: Vec<(String, String)>,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            ignore_case: true,
            ignore_space: true,
            unify_punct: true,
            acceptable: Vec::new(),
            option_text: Vec::new(),
        }
    }
}

impl CompareOptions {
    fn normalize_options(&self) -> NormalizeOptions {
        NormalizeOptions {
            ignore_case: self.ignore_case,
            ignore_space: self.ignore_space,
            unify_punct: self.unify_punct,
        }
    }
}

/// 比对单个客观题答案。
///
/// 顺序刻意如此：先判空标准答案，再判学生空，再判精确，然后备选答案，最后才考虑疑似。
/// 把「空标准答案」放在最前面是因为空答案匹配空标准答案是致命错误。
pub fn compare_objective(student: &str, expected: &str, opts: &CompareOptions) -> ObjectiveResult {
    let norm_opts = opts.normalize_options();
    let s = normalize_answer(student, &norm_opts);
    let e = normalize_answer(expected, &norm_opts);

    // ① 标准答案为空 → 题目本身有问题，绝不能因此给分
    if e.is_empty() {
        return ObjectiveResult {
            verdict: ObjectiveVerdict::Wrong,
            awarded: false,
            normalized: s,
            expected: e,
            reason: "标准答案为空，无法比对。请检查该题的答案是否已录入。".to_string(),
            needs_review: true,
        };
    }

    // ② 学生未作答 → 与「做错」区分开
    if s.is_empty() {
        return ObjectiveResult {
            verdict: ObjectiveVerdict::Blank,
            awarded: false,
            normalized: s,
            expected: e,
            reason: "学生未作答".to_string(),
            needs_review: false,
        };
    }

    // ③ 精确一致（归一化后）
    if s == e {
        return ObjectiveResult {
            verdict: ObjectiveVerdict::Correct,
            awarded: true,
            normalized: s,
            expected: e,
            reason: "与标准答案一致".to_string(),
            needs_review: false,
        };
    }

    // ④ 备选答案
    for alt in &opts.acceptable {
        if normalize_answer(alt, &norm_opts) == s {
            return ObjectiveResult {
                verdict: ObjectiveVerdict::CorrectAlt,
                awarded: true,
                normalized: s.clone(),
                expected: e.clone(),
                reason: format!("与备选答案「{alt}」一致"),
                needs_review: false,
            };
        }
    }

    // ⑤ 疑似：学生写的是选项内容而非字母
    for (letter, text) in &opts.option_text {
        let t = normalize_answer(text, &norm_opts);
        if !t.is_empty() && t == s {
            return ObjectiveResult {
                verdict: ObjectiveVerdict::Suspect,
                awarded: false,
                normalized: s.clone(),
                expected: e.clone(),
                reason: format!(
                    "学生写的是选项 {letter} 的内容「{text}」而非选项字母。本模块不自动给分——请人工确认。"
                ),
                needs_review: true,
            };
        }
    }

    ObjectiveResult {
        verdict: ObjectiveVerdict::Wrong,
        awarded: false,
        normalized: s.clone(),
        expected: e.clone(),
        reason: format!("与标准答案不一致（学生「{s}」≠ 标准「{e}」）"),
        needs_review: false,
    }
}

/// `matchOptionLetter` 的返回值。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OptionMatch {
    pub letter: Option<String>,
    pub ambiguous: bool,
}

/// 从选择题的选项文本反查选项字母。
///
/// 只在文本**唯一命中**时返回字母。命中多个（两个选项文字相同）时返回 None
/// 并置 ambiguous——自动判定必然出错，必须由人决定。
pub fn match_option_letter(
    student: &str,
    options: &[(String, String)],
    opts: &NormalizeOptions,
) -> OptionMatch {
    let s = normalize_answer(student, opts);
    if s.is_empty() {
        return OptionMatch::default();
    }

    let mut hits: Vec<&str> = Vec::new();
    for (letter, text) in options {
        let t = normalize_answer(text, opts);
        if !t.is_empty() && t == s {
            hits.push(letter.as_str());
        }
    }

    match hits.len() {
        0 => OptionMatch::default(),
        1 => OptionMatch {
            letter: Some(hits[0].to_string()),
            ambiguous: false,
        },
        _ => OptionMatch {
            letter: None,
            ambiguous: true,
        },
    }
}

/// 可落库的评分明细字段（`toDetailFields` 的返回值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailFields {
    pub score: f64,
    pub confidence: f64,
    pub review_requested: bool,
    pub comment: String,
    pub hit_points: Vec<String>,
    pub missed_points: Vec<String>,
    pub local: bool,
}

/// 把一个比对结果转成可落库的评分明细字段。
pub fn to_detail_fields(r: &ObjectiveResult) -> DetailFields {
    DetailFields {
        score: if r.awarded { 1.0 } else { 0.0 },
        confidence: verdict_confidence(r.verdict),
        review_requested: r.needs_review,
        comment: r.reason.clone(),
        hit_points: if r.awarded { vec![r.reason.clone()] } else { Vec::new() },
        missed_points: if r.awarded { Vec::new() } else { vec![r.reason.clone()] },
        local: true,
    }
}

/// 批量比对的一条输入。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BatchItem {
    pub id: String,
    pub student: String,
    pub expected: String,
}

/// 批量比对结果里带上原 id 的一项；序列化时与 TS 一样平铺为 `id` + 结果字段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResultItem {
    pub id: String,
    #[serde(flatten)]
    pub result: ObjectiveResult,
}

/// 各判定计数。**blank 与 wrong 分开**——缺考率与错误率是两回事。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", default)]
pub struct VerdictCounts {
    pub correct: usize,
    pub correct_alt: usize,
    pub blank: usize,
    pub wrong: usize,
    pub suspect: usize,
}

impl VerdictCounts {
    pub fn get(&self, v: ObjectiveVerdict) -> usize {
        match v {
            ObjectiveVerdict::Correct => self.correct,
            ObjectiveVerdict::CorrectAlt => self.correct_alt,
            ObjectiveVerdict::Blank => self.blank,
            ObjectiveVerdict::Wrong => self.wrong,
            ObjectiveVerdict::Suspect => self.suspect,
        }
    }

    fn increment(&mut self, v: ObjectiveVerdict) {
        match v {
            ObjectiveVerdict::Correct => self.correct += 1,
            ObjectiveVerdict::CorrectAlt => self.correct_alt += 1,
            ObjectiveVerdict::Blank => self.blank += 1,
            ObjectiveVerdict::Wrong => self.wrong += 1,
            ObjectiveVerdict::Suspect => self.suspect += 1,
        }
    }
}

/// 批量比对汇总。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSummary {
    pub results: Vec<BatchResultItem>,
    pub counts: VerdictCounts,
    /// 需要教师复核的题目 id
    pub review_ids: Vec<String>,
    /// 总题数
    pub total: usize,
    /// 得分题数（awarded === true）
    pub awarded_count: usize,
}

/// 批量比对。纯计算，不涉及 IO 与网络。
pub fn compare_batch(items: &[BatchItem], opts: &CompareOptions) -> BatchSummary {
    let results: Vec<BatchResultItem> = items
        .iter()
        .map(|it| BatchResultItem {
            id: it.id.clone(),
            result: compare_objective(&it.student, &it.expected, opts),
        })
        .collect();

    let mut counts = VerdictCounts::default();
    for r in &results {
        counts.increment(r.result.verdict);
    }

    let review_ids: Vec<String> = results
        .iter()
        .filter(|r| r.result.needs_review)
        .map(|r| r.id.clone())
        .collect();
    let awarded_count = results.iter().filter(|r| r.result.awarded).count();
    let total = results.len();

    BatchSummary {
        results,
        counts,
        review_ids,
        total,
        awarded_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm_default() -> NormalizeOptions {
        NormalizeOptions::default()
    }

    /* ------------------------------------------------------- 全角转半角 */

    /// 转换全角 ASCII 变体：数字、字母、括号
    #[test]
    fn half_width_ascii_variants() {
        assert_eq!(to_half_width("ＡＢＣ１２３"), "ABC123");
        assert_eq!(to_half_width("（１２）"), "(12)");
    }

    /// **不转 `！` `？`** —— 它们本身就是中文标点，不是 ASCII 变体
    #[test]
    fn half_width_keeps_chinese_exclamation_question() {
        assert_eq!(to_half_width("真的吗？好！"), "真的吗？好！");
    }

    /// 不转全角逗号/句号/分号/冒号
    #[test]
    fn half_width_keeps_chinese_comma_period_semicolon_colon() {
        assert_eq!(to_half_width("一，二。三；四：五"), "一，二。三；四：五");
    }

    /// 全角空格转普通空格
    #[test]
    fn half_width_fullwidth_space() {
        assert_eq!(to_half_width("a\u{3000}b"), "a b");
    }

    /// 不动中文文字
    #[test]
    fn half_width_keeps_chinese_text() {
        assert_eq!(to_half_width("碳酸钙"), "碳酸钙");
    }

    /// **不动中文标点** —— 语文答案里标点可能是答案的一部分
    #[test]
    fn half_width_keeps_chinese_punctuation() {
        // 「，」U+FF0C 落在全角区间内，但绝不能转成 ','
        assert_eq!(to_half_width("他说，好。"), "他说，好。");
    }

    /* ------------------------------------------------------- 不可见字符清除 */

    /// 清除零宽字符
    #[test]
    fn strip_invisible_zero_width() {
        assert_eq!(strip_invisible("a\u{200b}b"), "ab");
        assert_eq!(strip_invisible("a\u{feff}b"), "ab");
    }

    /// 清除 PDF 软连字符
    #[test]
    fn strip_invisible_soft_hyphen() {
        assert_eq!(strip_invisible("碳\u{00ad}酸钙"), "碳酸钙");
    }

    /// 保留制表与换行（它们是可见的排版信息）
    #[test]
    fn strip_invisible_keeps_tab_newline() {
        assert_eq!(strip_invisible("a\tb\nc"), "a\tb\nc");
    }

    /// 清除 C0 控制字符
    #[test]
    fn strip_invisible_c0_control() {
        assert_eq!(strip_invisible("a\u{0001}b"), "ab");
    }

    /* ------------------------------------------------------- 答案归一化 */

    /// 默认忽略大小写与空白
    #[test]
    fn normalize_default_ignores_case_and_space() {
        assert_eq!(
            normalize_answer("  Apple  Pie ", &norm_default()),
            "applepie"
        );
    }

    /// 可保留大小写 —— 化学符号 "Co" 与 "CO" 是不同物质
    #[test]
    fn normalize_can_preserve_case() {
        let opts = NormalizeOptions {
            ignore_case: false,
            ..Default::default()
        };
        assert_eq!(normalize_answer("Co", &opts), "Co");
        assert_eq!(normalize_answer("CO", &opts), "CO");
        assert_ne!(
            normalize_answer("Co", &opts),
            normalize_answer("CO", &opts)
        );
    }

    /// 统一常见中英标点变体（只在比对时，不改原文）
    #[test]
    fn normalize_unifies_punctuation() {
        assert_eq!(
            normalize_answer("他说：好", &norm_default()),
            normalize_answer("他说:好", &norm_default())
        );
        assert_eq!(
            normalize_answer("（3）", &norm_default()),
            normalize_answer("(3)", &norm_default())
        );
        assert_eq!(
            normalize_answer("【甲】", &norm_default()),
            normalize_answer("[甲]", &norm_default())
        );
    }

    /// 不忽略空白时也要收敛连续空白
    #[test]
    fn normalize_collapses_space_when_not_ignoring() {
        let opts = NormalizeOptions {
            ignore_space: false,
            ..Default::default()
        };
        assert_eq!(normalize_answer("a  b", &opts), "a b");
        assert_eq!(normalize_answer(" a b ", &opts), "a b");
        assert_eq!(normalize_answer("a\t\tb", &opts), "a b");
    }

    /// 空答案归一化后仍为空 —— 全角空格/零宽字符不算内容
    #[test]
    fn is_blank_treats_invisible_as_empty() {
        let o = norm_default();
        assert!(is_blank("", &o));
        assert!(is_blank("   ", &o));
        assert!(is_blank("\u{3000}", &o));
        assert!(is_blank("\u{200b}\u{feff}", &o));
        assert!(!is_blank("a", &o));
    }

    /* ------------------------------------------------------- 比对：判对的情形 */

    /// 完全一致
    #[test]
    fn compare_exact_match() {
        let r = compare_objective("3.14", "3.14", &CompareOptions::default());
        assert_eq!(r.verdict, ObjectiveVerdict::Correct);
        assert!(r.awarded);
        assert!(!r.needs_review);
        assert_eq!(r.reason, "与标准答案一致");
        assert_eq!(r.normalized, "3.14");
        assert_eq!(r.expected, "3.14");
    }

    /// 大小写与空白差异不影响判定
    #[test]
    fn compare_case_and_space_insensitive() {
        assert!(compare_objective("  Apple ", "apple", &CompareOptions::default()).awarded);
        assert!(compare_objective("A B", "ab", &CompareOptions::default()).awarded);
    }

    /// 全角输入判对 —— 中文输入法手滑是最常见的"看起来一样却判错"
    #[test]
    fn compare_fullwidth_inputs() {
        // ３．１４ 中 ３ 与 ． 都在白名单，转成 3.14
        assert!(compare_objective("３．１４", "3.14", &CompareOptions::default()).awarded);
        assert!(compare_objective("（３）", "(3)", &CompareOptions::default()).awarded);
    }

    /// 带不可见字符判对 —— 复制粘贴常见
    #[test]
    fn compare_with_invisible_chars() {
        assert!(compare_objective("3.14\u{200b}", "3.14", &CompareOptions::default()).awarded);
        assert!(compare_objective("\u{feff}碳酸钙", "碳酸钙", &CompareOptions::default()).awarded);
    }

    /// 备选答案判对并说明来源
    #[test]
    fn compare_acceptable_alt() {
        let opts = CompareOptions {
            acceptable: vec!["三".into(), "叁".into()],
            ..Default::default()
        };
        let r = compare_objective("三", "3", &opts);
        assert_eq!(r.verdict, ObjectiveVerdict::CorrectAlt);
        assert!(r.awarded);
        assert!(!r.needs_review);
        assert!(r.reason.contains("备选答案"));
        assert_eq!(r.reason, "与备选答案「三」一致");
    }

    /// 中文标点差异判对
    #[test]
    fn compare_chinese_punctuation_difference() {
        assert!(compare_objective("他说，好", "他说,好", &CompareOptions::default()).awarded);
    }

    /* ------------------------------------------------------- 比对：绝不能判对的情形（安全性） */

    /// **空标准答案不得给分** —— 否则整题所有学生全对
    #[test]
    fn compare_empty_expected_never_awards() {
        let r = compare_objective("随便写的", "", &CompareOptions::default());
        assert!(!r.awarded);
        assert!(r.needs_review);
        assert_eq!(r.verdict, ObjectiveVerdict::Wrong);
        assert!(r.reason.contains("标准答案为空"));
        assert_eq!(r.reason, "标准答案为空，无法比对。请检查该题的答案是否已录入。");
    }

    /// **空学生答案不得给分**，哪怕标准答案也是空
    #[test]
    fn compare_empty_student_never_awards_even_if_expected_empty() {
        let o = CompareOptions::default();
        assert!(!compare_objective("", "", &o).awarded);
        assert!(!compare_objective("   ", "", &o).awarded);
        assert!(!compare_objective("\u{3000}", "", &o).awarded);
        // 空标准答案优先于「学生未作答」判定，避免把录题错误当成缺考
        assert_eq!(compare_objective("", "", &o).verdict, ObjectiveVerdict::Wrong);
        assert!(compare_objective("", "", &o).needs_review);
    }

    /// **只由不可见字符组成的学生答案不得给分**
    #[test]
    fn compare_invisible_only_student_never_awards() {
        let r = compare_objective("\u{200b}\u{200b}", "3.14", &CompareOptions::default());
        assert!(!r.awarded);
        assert_eq!(r.verdict, ObjectiveVerdict::Blank);
        assert_eq!(r.normalized, "");
        assert!(!r.needs_review);
    }

    /// 未作答与做错区分开 —— 缺考率与错误率是两回事
    #[test]
    fn compare_blank_vs_wrong() {
        let o = CompareOptions::default();
        let blank = compare_objective("", "3.14", &o);
        assert_eq!(blank.verdict, ObjectiveVerdict::Blank);
        assert_eq!(blank.reason, "学生未作答");
        assert!(!blank.awarded);
        let wrong = compare_objective("2.71", "3.14", &o);
        assert_eq!(wrong.verdict, ObjectiveVerdict::Wrong);
        assert!(!wrong.awarded);
        assert!(!wrong.needs_review);
        assert_eq!(wrong.reason, "与标准答案不一致（学生「2.71」≠ 标准「3.14」）");
    }

    /// 空答案不会命中备选答案
    #[test]
    fn compare_empty_student_does_not_hit_acceptable() {
        let opts = CompareOptions {
            acceptable: vec!["三".into(), "".into()],
            ..Default::default()
        };
        assert!(!compare_objective("", "3", &opts).awarded);
        assert_eq!(compare_objective("", "3", &opts).verdict, ObjectiveVerdict::Blank);
    }

    /// 近似但不同不得判对
    #[test]
    fn compare_near_miss_not_awarded() {
        let o = CompareOptions::default();
        assert!(!compare_objective("3.1", "3.14", &o).awarded);
        assert!(!compare_objective("碳酸钙啊", "碳酸钙", &o).awarded);
        assert_eq!(compare_objective("3.1", "3.14", &o).verdict, ObjectiveVerdict::Wrong);
    }

    /* ------------------------------------------------------- 比对：疑似情形 */

    /// 学生写选项内容而非字母 → 判 suspect 且**不给分**
    #[test]
    fn compare_option_text_is_suspect_not_awarded() {
        let opts = CompareOptions {
            option_text: vec![
                ("A".into(), "氧气".into()),
                ("B".into(), "二氧化碳".into()),
                ("C".into(), "氮气".into()),
            ],
            ..Default::default()
        };
        let r = compare_objective("二氧化碳", "B", &opts);
        assert_eq!(r.verdict, ObjectiveVerdict::Suspect);
        assert!(!r.awarded);
        assert!(r.needs_review);
        // 必须告诉教师"学生写的是什么、对应哪个选项"，否则无从确认
        assert!(r.reason.contains("B"));
        assert!(r.reason.contains("二氧化碳"));
        assert_eq!(
            r.reason,
            "学生写的是选项 B 的内容「二氧化碳」而非选项字母。本模块不自动给分——请人工确认。"
        );
    }

    /// 写选项内容但选项文字本身等于标准答案时，按精确一致判对
    #[test]
    fn compare_option_text_equal_expected_is_correct() {
        let opts = CompareOptions {
            option_text: vec![("A".into(), "氧气".into()), ("B".into(), "二氧化碳".into())],
            ..Default::default()
        };
        let r = compare_objective("二氧化碳", "二氧化碳", &opts);
        assert_eq!(r.verdict, ObjectiveVerdict::Correct);
        assert!(r.awarded);
        assert!(!r.needs_review);
    }

    /* ------------------------------------------------------- 选项字母反查 */

    fn options() -> Vec<(String, String)> {
        vec![
            ("A".into(), "氧气".into()),
            ("B".into(), "二氧化碳".into()),
            ("C".into(), "氮气".into()),
            ("D".into(), "氢气".into()),
        ]
    }

    /// 唯一命中时返回字母
    #[test]
    fn match_option_letter_unique_hit() {
        let r = match_option_letter("二氧化碳", &options(), &norm_default());
        assert_eq!(r.letter.as_deref(), Some("B"));
        assert!(!r.ambiguous);
    }

    /// 未命中返回 null 且不标歧义
    #[test]
    fn match_option_letter_no_hit() {
        let r = match_option_letter("氦气", &options(), &norm_default());
        assert_eq!(r.letter, None);
        assert!(!r.ambiguous);
    }

    /// 空输入返回 null
    #[test]
    fn match_option_letter_blank_student() {
        let r = match_option_letter("", &options(), &norm_default());
        assert_eq!(r.letter, None);
        assert!(!r.ambiguous);
        let r = match_option_letter("\u{3000}", &options(), &norm_default());
        assert_eq!(r.letter, None);
        assert!(!r.ambiguous);
    }

    /// **两个选项文字相同时标记歧义** —— 自动判定必然出错，必须交给人工
    #[test]
    fn match_option_letter_duplicate_text_is_ambiguous() {
        let opts = vec![
            ("A".into(), "未知".into()),
            ("B".into(), "未知".into()),
            ("C".into(), "已知".into()),
        ];
        let r = match_option_letter("未知", &opts, &norm_default());
        assert_eq!(r.letter, None);
        assert!(r.ambiguous);
    }

    /* ------------------------------------------------------- 批量比对 */

    fn batch_items() -> Vec<BatchItem> {
        vec![
            BatchItem { id: "q1".into(), student: "3.14".into(), expected: "3.14".into() },
            BatchItem { id: "q2".into(), student: "".into(), expected: "B".into() },
            BatchItem { id: "q3".into(), student: "A".into(), expected: "B".into() },
            BatchItem { id: "q4".into(), student: "三".into(), expected: "3".into() },
            BatchItem { id: "q5".into(), student: "二氧化碳".into(), expected: "B".into() },
        ]
    }

    fn batch_opts() -> CompareOptions {
        CompareOptions {
            acceptable: vec!["三".into()],
            option_text: vec![("A".into(), "氧气".into()), ("B".into(), "二氧化碳".into())],
            ..Default::default()
        }
    }

    /// 统计各判定计数，blank 与 wrong 分开
    #[test]
    fn compare_batch_counts() {
        let s = compare_batch(&batch_items(), &batch_opts());
        assert_eq!(s.total, 5);
        assert_eq!(s.counts.correct, 1);
        assert_eq!(s.counts.blank, 1);
        assert_eq!(s.counts.wrong, 1);
        assert_eq!(s.counts.correct_alt, 1);
        assert_eq!(s.counts.suspect, 1);
        assert_eq!(s.awarded_count, 2);
        // get() 与字段一致
        assert_eq!(s.counts.get(ObjectiveVerdict::CorrectAlt), 1);
        assert_eq!(s.counts.get(ObjectiveVerdict::Suspect), 1);
    }

    /// 需要复核的 id 被标出
    #[test]
    fn compare_batch_review_ids() {
        let opts = CompareOptions {
            option_text: vec![("B".into(), "二氧化碳".into())],
            ..Default::default()
        };
        let s = compare_batch(
            &[BatchItem { id: "q5".into(), student: "二氧化碳".into(), expected: "B".into() }],
            &opts,
        );
        assert_eq!(s.review_ids, vec!["q5".to_string()]);
    }

    /// 每一项都带上自己的 id，便于回填到答卷
    #[test]
    fn compare_batch_keeps_ids_in_order() {
        let s = compare_batch(&batch_items(), &CompareOptions::default());
        let ids: Vec<&str> = s.results.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["q1", "q2", "q3", "q4", "q5"]);
    }

    /// 空数组不炸
    #[test]
    fn compare_batch_empty() {
        let s = compare_batch(&[], &CompareOptions::default());
        assert_eq!(s.total, 0);
        assert_eq!(s.awarded_count, 0);
        assert!(s.review_ids.is_empty());
        assert!(s.results.is_empty());
        assert_eq!(s.counts, VerdictCounts::default());
    }

    /// 批量 200 题：纯函数、可复现（客观题必须 100% 可复现）
    #[test]
    fn compare_batch_large_and_repeatable() {
        let items: Vec<BatchItem> = (0..200)
            .map(|i| BatchItem {
                id: format!("q{i}"),
                student: if i % 3 == 0 { String::new() } else { format!("答案{i}") },
                expected: format!("答案{i}"),
            })
            .collect();
        let s = compare_batch(&items, &CompareOptions::default());
        assert_eq!(s.total, 200);
        assert_eq!(s.counts.blank, 67); // i = 0,3,...,198
        assert_eq!(s.counts.correct, 133);
        assert_eq!(s.awarded_count, 133);
        assert!(s.review_ids.is_empty());

        // 比对是纯函数：同样输入两次调用结果一致
        let a = compare_objective("ＡＢＣ １２３", "abc123", &CompareOptions::default());
        let b = compare_objective("ＡＢＣ １２３", "abc123", &CompareOptions::default());
        assert_eq!(a, b);
        assert!(a.awarded);
    }

    /* ------------------------------------------------------- 序列化与置信度 */

    /// verdict 序列化为 snake_case；结果字段为 camelCase
    #[test]
    fn verdict_serde_values() {
        assert_eq!(serde_json::to_string(&ObjectiveVerdict::Correct).unwrap(), "\"correct\"");
        assert_eq!(
            serde_json::to_string(&ObjectiveVerdict::CorrectAlt).unwrap(),
            "\"correct_alt\""
        );
        assert_eq!(serde_json::to_string(&ObjectiveVerdict::Blank).unwrap(), "\"blank\"");
        assert_eq!(serde_json::to_string(&ObjectiveVerdict::Wrong).unwrap(), "\"wrong\"");
        assert_eq!(serde_json::to_string(&ObjectiveVerdict::Suspect).unwrap(), "\"suspect\"");

        let r = compare_objective("二氧化碳", "B", &batch_opts());
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["verdict"], "suspect");
        assert_eq!(json["needsReview"], true);
        assert_eq!(json["awarded"], false);
        let back: ObjectiveResult = serde_json::from_value(json).unwrap();
        assert_eq!(back, r);
    }

    /// 置信度表：除 suspect 0.5 外均为 1.0
    #[test]
    fn verdict_confidence_values() {
        assert_eq!(ObjectiveVerdict::Correct.confidence(), 1.0);
        assert_eq!(ObjectiveVerdict::CorrectAlt.confidence(), 1.0);
        assert_eq!(ObjectiveVerdict::Blank.confidence(), 1.0);
        assert_eq!(ObjectiveVerdict::Wrong.confidence(), 1.0);
        assert_eq!(ObjectiveVerdict::Suspect.confidence(), 0.5);
        for (v, c) in VERDICT_CONFIDENCE {
            assert_eq!(verdict_confidence(v), c);
        }
    }

    /// toDetailFields：得分映射、命中/失分点与复核标记
    #[test]
    fn detail_fields_from_result() {
        let ok = to_detail_fields(&compare_objective("B", "B", &CompareOptions::default()));
        assert_eq!(ok.score, 1.0);
        assert_eq!(ok.confidence, 1.0);
        assert!(!ok.review_requested);
        assert_eq!(ok.hit_points, vec!["与标准答案一致".to_string()]);
        assert!(ok.missed_points.is_empty());
        assert!(ok.local);

        let suspect = to_detail_fields(&compare_objective("二氧化碳", "B", &batch_opts()));
        assert_eq!(suspect.score, 0.0);
        assert_eq!(suspect.confidence, 0.5);
        assert!(suspect.review_requested);
        assert!(suspect.hit_points.is_empty());
        assert_eq!(suspect.missed_points.len(), 1);
        assert!(suspect.local);
    }
}
