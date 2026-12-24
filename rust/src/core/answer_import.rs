//! 批量上传答卷图片识别（旧 Electron 版 SPEC F3.4）—— 纯逻辑移植。
//!
//! 链路位置：选图 → 质量闸门 → 逐张视觉识别（薄绑定 `ai::vision_answers`，⚠ 未真机验证）
//! → **本模块**：解析 / 清洗 / 题号规范化 / 对齐 / 去重 / 人工核对草稿 → 整卷聚合。
//!
//! 三条纪律（与旧 `src/renderer/answer-import.ts` 一致）：
//! 1. 认不出的题号进 `unmatched`，绝不静默丢弃，也绝不猜一个题号（否则答案落错题、总分照算）。
//! 2. 姓名/考号认不出保留为空 + 由 `warnings`/`needs_review` 标记，不编造占位名。
//! 3. 缺答案 = “不在 answers 里 / 空白转录”，不是空字符串答案；`missing` 与 `unmatched` 分开。
//!
//! Rust 整卷评分走 `model::StudentResult`（分数）体系，没有 TS 的 `StudentSubmission`
//! 持久化结构；视觉导入是“识别文本、尚未评分”的更早阶段，故本模块自带导入期 DTO，
//! 不硬塞进评分模型，也不改持久化结构。人工核对草稿挂在 [`SheetAlignment::draft`]。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::QuestionMeta;

/* --------------------------------------------------------------- DTO */

/// 视觉模型返回的一条逐题转录（对应 VISION_JSON_SCHEMA）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawVisionAnswer {
    /// 题号原文；模型可能给数字或“第1题”，统一保留字符串。
    pub index: String,
    /// 保真转录文本；无法辨认处用 □，未作答为空。
    pub text: String,
}

/// 视觉模型对一整张答卷的识别结果（已清洗）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawVisionSheet {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub exam_no: String,
    pub answers: Vec<RawVisionAnswer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseOutcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sheet: Option<RawVisionSheet>,
    /// 必须展示：单条 answer 坏掉时整张卷子仍可用，但跳过条数与原因要让人看到。
    pub errors: Vec<String>,
}

/// 题号对不上时保留的原始记录，供人工定位，绝不丢弃。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnmatchedAnswer {
    pub raw_index: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedAnswer {
    pub question_id: String,
    pub text: String,
}

/// 一张答卷导入后的学生/答案标识（识别文本阶段，非评分结果）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedSubmission {
    pub id: String,
    pub name: String,
    pub exam_no: String,
    pub answers: Vec<ImportedAnswer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SheetAlignment {
    pub submission: ImportedSubmission,
    /// 试卷里有、但这张卷子没识别出答案的题（questionId 列表）。
    pub missing: Vec<String>,
    /// 识别出了、但对不上任何一题的答案（含题号原文与文本）。
    pub unmatched: Vec<UnmatchedAnswer>,
    /// 姓名/考号缺失、题号认不出、有缺题等都需人工核对，但不阻塞导入。
    pub needs_review: bool,
    pub warnings: Vec<String>,
    /// 「姓名,考号,列…」CSV 核对草稿（格子里是答案文本，不是分数）。
    pub draft: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchImportResult {
    pub submissions: Vec<ImportedSubmission>,
    pub alignments: Vec<SheetAlignment>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SheetFileSlot {
    pub file_name: String,
    /// 从 1 起，用于无标识卷子的 id。
    pub import_index: usize,
}

/// 声明本模块依赖但未在真机/真 Key 验证的边界，供 UI 与文档原样引用（诚实纪律）。
pub const IMPORT_UNVERIFIED_NOTE: &str = "图片识别的视觉模型调用未在真机验证过：需要真实 API Key 与支持视觉的模型。识别结果一律先进草稿供人工核对，不会直接进入评分。";

/* ----------------------------------------------------------- 中文数字 */

fn cn_digit(c: char) -> Option<u32> {
    match c {
        '零' => Some(0),
        '一' => Some(1),
        '二' | '两' => Some(2),
        '三' => Some(3),
        '四' => Some(4),
        '五' => Some(5),
        '六' => Some(6),
        '七' => Some(7),
        '八' => Some(8),
        '九' => Some(9),
        _ => None,
    }
}

/// 中文数字串 → 数值（支持 1..99）。认不出返回 None（“三三”这类非法组合、含非数字字符等）。
fn parse_chinese_number(input: &str) -> Option<u32> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let chars: Vec<char> = s.chars().collect();

    if s == "十" {
        return Some(10);
    }
    // 十一…十九；“十”开头
    if s.starts_with('十') {
        let rest: String = chars[1..].iter().collect();
        let rest = rest.trim();
        if rest.chars().count() == 1 {
            if let Some(c) = rest.chars().next() {
                if let Some(v) = cn_digit(c) {
                    return Some(10 + v);
                }
            }
        }
        return None;
    }

    // 二十、二十三…九十九（十位 + 可选个位）
    if let Some(shi) = s.find('十') {
        if shi > 0 {
            let head = &s[..shi];
            let tail = &s[shi + '十'.len_utf8()..];
            if head.chars().count() != 1 {
                return None;
            }
            let tens = cn_digit(head.chars().next().unwrap())?;
            if tens == 0 {
                return None; // “零十”非法
            }
            if tail.is_empty() {
                return Some(tens * 10);
            }
            if tail.chars().count() == 1 {
                if let Some(u) = cn_digit(tail.chars().next().unwrap()) {
                    return Some(tens * 10 + u);
                }
            }
            return None;
        }
    }

    // 纯个位（含“两”）
    if chars.len() == 1 {
        return cn_digit(chars[0]);
    }
    None
}

/// 数字串或中文数字串 → 正整数；≤0 或认不出返回 None。
fn to_positive_int(token: &str) -> Option<u32> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }
    if t.chars().all(|c| c.is_ascii_digit()) {
        return t.parse::<u32>().ok().filter(|&n| n > 0);
    }
    parse_chinese_number(t).filter(|&n| n > 0)
}

/* ------------------------------------------------------------- 题号 */

fn is_open_bracket(c: char) -> bool {
    matches!(c, '（' | '(' | '[' | '【')
}
fn is_close_bracket(c: char) -> bool {
    matches!(c, '）' | ')' | ']' | '】')
}
fn is_trailing_sep(c: char) -> bool {
    matches!(c, '.' | '、' | ',' | '，' | ':' | '：' | ')' | '）' | ']')
}

/// 规范化题号 → 正整数；认不出返回 None（**绝不猜一个兜底数字**，否则答案落错题、总分照算）。
pub fn normalize_question_no(input: &str) -> Option<u32> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }

    // ① 第 <数字/中文> [题]：整串锚定；外层空白可被 \s* 吃掉，但数字内部不允许空格
    //    （“第1 2题” 正则 group 匹配失败 → 不猜成 12）。
    if s.starts_with('第') {
        let body: String = s.chars().skip(1).collect();
        let body = body.trim();
        let body = body.strip_suffix('题').map(str::trim).unwrap_or(body);
        if let Some(n) = to_positive_int(body) {
            return Some(n);
        }
        // 格式不符则 fallthrough 到其余规则，最终大概率 None（与旧版正则不匹配一致）。
    }

    // ② <数字/中文> 题（1题 / 一题）；题 <数字>（题1）。“第一题”已在 ① 返回。
    if s.ends_with('题') {
        let stem = s[..s.len() - '题'.len_utf8()].trim();
        if let Some(n) = to_positive_int(stem) {
            return Some(n);
        }
    }
    if let Some(rest) = s.strip_prefix('题') {
        if let Some(n) = to_positive_int(rest.trim()) {
            return Some(n);
        }
    }

    // ③ 圆/方括号包裹：（1） (1) [1] 【1】，宽松不校验开闭配对（同旧版）。
    let first = s.chars().next().unwrap();
    let last = s.chars().last().unwrap();
    if is_open_bracket(first) && is_close_bracket(last) && s.chars().count() >= 2 {
        let inner: String = s.chars().skip(1).take(s.chars().count() - 2).collect();
        if let Some(n) = to_positive_int(inner.trim()) {
            return Some(n);
        }
    }

    // ④ 数字 + 单个尾随分隔符：1. / 1、 / 1, / 1) / 12]（分隔符与数字间允许少量空白）。
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        let after = s[digits.len()..].trim();
        if after.chars().count() == 1 {
            let c = after.chars().next().unwrap();
            if is_trailing_sep(c) {
                if let Some(n) = to_positive_int(&digits) {
                    return Some(n);
                }
            }
        }
    }

    // ⑤ 裸内容：含空白且没被上面整串规则认掉的（“1 2”“一 二”“1 和 2”）一律不猜。
    if s.contains(char::is_whitespace) {
        return None;
    }
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.chars().all(|c| c.is_ascii_digit()) {
        return to_positive_int(&compact);
    }
    if compact
        .chars()
        .all(|c| cn_digit(c).is_some() || c == '十')
    {
        return to_positive_int(&compact);
    }

    None
}

/* ------------------------------------------------------- 姓名 / 考号 */

const NAME_PREFIXES: &[&str] = &["学生姓名", "姓名", "名字", "学生"];
const EXAM_PREFIXES: &[&str] = &["准考证号", "考生号", "考号", "学号", "座号", "编号"];

const UNRECOGNIZED: &[&str] = &[
    "", "□", "?", "？", "-", "—", "无", "未", "未知", "不详", "none", "null", "n/a",
];

fn strip_prefix(raw: &str, prefixes: &[&str]) -> String {
    let s = raw.trim();
    let mut rest = s;
    let mut matched = false;
    for p in prefixes {
        if let Some(after) = s.strip_prefix(p) {
            rest = after;
            matched = true;
            break;
        }
    }
    if !matched {
        // 无前缀：原样返回（不擅自剥冒号），与旧版正则不匹配时 replace 无变化一致。
        return s.to_string();
    }
    let rest = rest.trim_start();
    let rest = rest
        .strip_prefix(':')
        .or_else(|| rest.strip_prefix('：'))
        .unwrap_or(rest);
    rest.trim().to_string()
}

fn is_unrecognized(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return true;
    }
    let low = t.to_lowercase();
    UNRECOGNIZED.iter().any(|u| *u == low.as_str() || *u == t)
}

/// 清洗姓名；认不出返回空串，由调用方标记待复核，不在此处编造占位名。
pub fn clean_name(raw: &str) -> String {
    let s = strip_prefix(raw, NAME_PREFIXES);
    if is_unrecognized(&s) { String::new() } else { s }
}

/// 清洗考号；规则同 [`clean_name`]。
pub fn clean_exam_no(raw: &str) -> String {
    let s = strip_prefix(raw, EXAM_PREFIXES);
    if is_unrecognized(&s) { String::new() } else { s }
}

/* ------------------------------------------------------- JSON 解析 */

fn extract_json(text: &str) -> Option<Value> {
    let t = text.trim();
    if let Ok(v) = serde_json::from_str::<Value>(t) {
        return Some(v);
    }
    // 裹着 markdown 代码块 / 前后杂字：截第一个 '{' 到最后一个 '}'。
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    if end > start {
        serde_json::from_str::<Value>(&t[start..=end]).ok()
    } else {
        None
    }
}

fn fail(msg: &str) -> ParseOutcome {
    ParseOutcome { ok: false, sheet: None, errors: vec![msg.to_string()] }
}

/// 宽进严出解析视觉模型对一张答卷的返回。单条 answer 坏掉只跳过并记 `errors`，不牵连整卷。
pub fn parse_vision_sheet(text: &str) -> ParseOutcome {
    let mut errors: Vec<String> = Vec::new();

    let data = match extract_json(text) {
        Some(v) => v,
        None => return fail("返回内容不是合法 JSON，无法解析"),
    };
    if !data.is_object() {
        return fail("返回内容不是对象结构");
    }
    let obj = match data.as_object() {
        Some(o) => o,
        None => return fail("返回内容不是对象结构"),
    };

    let arr = match obj.get("answers") {
        Some(Value::Array(a)) => a,
        Some(_) => return fail("缺少 answers 数组（提示词要求逐题列出，即使未作答）"),
        None => return fail("缺少 answers 数组（提示词要求逐题列出，即使未作答）"),
    };
    if arr.is_empty() {
        return fail("answers 是空数组 —— 这张图里没识别出任何题目");
    }

    let mut answers: Vec<RawVisionAnswer> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let n = i + 1;
        let Some(rec) = item.as_object() else {
            errors.push(format!("第 {n} 条 answer 不是对象，已跳过"));
            continue;
        };

        let index_str = match rec.get("index") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(num)) => {
                if let Some(i) = num.as_i64() {
                    i.to_string()
                } else if let Some(f) = num.as_f64() {
                    if f.fract() == 0.0 {
                        (f as i64).to_string()
                    } else {
                        num.to_string()
                    }
                } else {
                    num.to_string()
                }
            }
            _ => {
                errors.push(format!("第 {n} 条 answer 缺少可用的 index，已跳过"));
                continue;
            }
        };

        let Some(text) = rec.get("text").and_then(|t| t.as_str()) else {
            errors.push(format!("第 {n} 条 answer 的 text 不是字符串，已跳过"));
            continue;
        };

        answers.push(RawVisionAnswer { index: index_str, text: text.to_string() });
    }

    if answers.is_empty() {
        errors.push("所有 answer 都不合法，没有可用的题目转录".to_string());
        return ParseOutcome { ok: false, sheet: None, errors };
    }

    let name = clean_name(obj.get("name").and_then(|v| v.as_str()).unwrap_or(""));
    let exam_no = clean_exam_no(obj.get("examNo").and_then(|v| v.as_str()).unwrap_or(""));

    ParseOutcome {
        ok: true,
        sheet: Some(RawVisionSheet { name, exam_no, answers }),
        errors,
    }
}

/* ------------------------------------------------- 排序 / 学生 id */

/// 自然排序比较（数字段按数值、其余按小写字符），复刻 numeric collator 的核心：
/// `photo2` 排在 `photo10` 前。中文拼音 collation 不引第三方依赖，按字符码位确定性近似；
/// 手机导出图多为同前缀 + 数字后缀，主要诉求（数字自然序）满足。
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let ac: Vec<char> = a.chars().flat_map(|c| c.to_lowercase()).collect();
    let bc: Vec<char> = b.chars().flat_map(|c| c.to_lowercase()).collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ac.len() && j < bc.len() {
        if ac[i].is_ascii_digit() && bc[j].is_ascii_digit() {
            let i0 = i;
            while i < ac.len() && ac[i].is_ascii_digit() {
                i += 1;
            }
            let j0 = j;
            while j < bc.len() && bc[j].is_ascii_digit() {
                j += 1;
            }
            let na: u64 = ac[i0..i].iter().collect::<String>().parse().unwrap_or(0);
            let nb: u64 = bc[j0..j].iter().collect::<String>().parse().unwrap_or(0);
            match na.cmp(&nb) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            }
        } else {
            let (ca, cb) = (ac[i], bc[j]);
            if ca != cb {
                return ca.cmp(&cb);
            }
            i += 1;
            j += 1;
        }
    }
    ac.len().cmp(&bc.len())
}

/// 文件名 → 待处理队列（自然排序，import_index 从 1 起）。不改入参。
pub fn enumerate_sheets(file_names: &[String]) -> Vec<SheetFileSlot> {
    let mut sorted = file_names.to_vec();
    sorted.sort_by(|a, b| natural_cmp(a, b));
    sorted
        .iter()
        .enumerate()
        .map(|(i, file_name)| SheetFileSlot { file_name: file_name.clone(), import_index: i + 1 })
        .collect()
}

/// 生成 submission id 并就地写入 `used` 去重。优先级：考号 → 姓名（重名 -2/-3）→ 导入序号。
/// 绝不覆盖已有学生（重名不合并，避免一个学生成绩消失）。
pub fn unique_submission_id(
    name: &str,
    exam_no: &str,
    import_index: usize,
    used: &mut HashSet<String>,
) -> String {
    let base = if !exam_no.is_empty() {
        exam_no.to_string()
    } else if !name.is_empty() {
        name.to_string()
    } else {
        format!("导入-{}", import_index)
    };
    let mut id = base.clone();
    let mut n = 1;
    while used.contains(&id) {
        n += 1;
        id = format!("{}-{}", base, n);
    }
    used.insert(id.clone());
    id
}

/* --------------------------------------------------------------- 对齐 */

fn has_visible_text(s: &str) -> bool {
    s.chars().any(|c| !c.is_whitespace())
}

fn find_question(questions: &[QuestionMeta], raw_index: &str, n: Option<u32>) -> Option<usize> {
    if let Some(i) = questions.iter().position(|q| q.question_id == raw_index) {
        return Some(i);
    }
    if let Some(n) = n {
        if n >= 1 && (n as usize) <= questions.len() {
            return Some((n - 1) as usize);
        }
    }
    None
}

/// 把一张答卷对齐到试卷题目定义；answers/missing/unmatched 三分离，unmatched 绝不丢。
pub fn align_sheet(
    raw: &RawVisionSheet,
    questions: &[QuestionMeta],
    import_index: usize,
    used: &mut HashSet<String>,
) -> SheetAlignment {
    let mut warnings: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut unmatched: Vec<UnmatchedAnswer> = Vec::new();
    let mut answers: Vec<ImportedAnswer> = Vec::new();
    let mut filled: HashSet<String> = HashSet::new();

    for item in &raw.answers {
        let raw_index = item.index.clone();
        let n = normalize_question_no(&item.index);

        let Some(n) = n else {
            unmatched.push(UnmatchedAnswer { raw_index: raw_index.clone(), text: item.text.clone() });
            warnings.push(format!("题号「{}」认不出对应哪一题，已保留原文待人工核对", raw_index));
            continue;
        };

        let qi = match find_question(questions, &raw_index, Some(n)) {
            Some(i) => i,
            None => {
                unmatched.push(UnmatchedAnswer { raw_index: raw_index.clone(), text: item.text.clone() });
                warnings.push(format!(
                    "题号「{}」超出试卷题目范围（试卷共 {} 题）",
                    raw_index,
                    questions.len()
                ));
                continue;
            }
        };

        let qid = questions[qi].question_id.clone();

        if filled.contains(&qid) {
            warnings.push(format!("第 {} 题（{}）出现重复转录，已保留第一次的结果", n, qid));
            continue;
        }

        if !has_visible_text(&item.text) {
            // 空白转录 = 没识别出/未作答：计缺失，不是“答了空”。
            missing.push(qid.clone());
            filled.insert(qid);
            continue;
        }

        filled.insert(qid.clone());
        answers.push(ImportedAnswer { question_id: qid, text: item.text.clone() });
    }

    // 试卷里完全没提到、也没记为空白缺失的题 → missing。
    for q in questions {
        if !filled.contains(&q.question_id) && !missing.contains(&q.question_id) {
            missing.push(q.question_id.clone());
        }
    }
    missing.sort_by_key(|qid| {
        questions.iter().position(|q| q.question_id == *qid).unwrap_or(usize::MAX)
    });

    let name_missing = raw.name.is_empty();
    let exam_missing = raw.exam_no.is_empty();
    if name_missing {
        warnings.push("姓名未能识别，需人工补填后再汇总（不能拿图片序号当姓名）".to_string());
    }
    if exam_missing {
        warnings.push("考号未能识别，建议人工补填以便与平台名单对应".to_string());
    }

    let id = unique_submission_id(&raw.name, &raw.exam_no, import_index, used);
    let draft = build_draft_text(raw, questions);
    let needs_review =
        name_missing || exam_missing || !unmatched.is_empty() || !missing.is_empty();

    SheetAlignment {
        submission: ImportedSubmission {
            id,
            name: raw.name.clone(),
            exam_no: raw.exam_no.clone(),
            answers,
        },
        missing,
        unmatched,
        needs_review,
        warnings,
        draft,
    }
}

/* ------------------------------------------------------------- 草稿 */

fn csv_cell(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// 人工核对草稿（RFC4180 CSV）。表头与整卷录入共用「姓名,考号,列…」，但格子里是答案文本不是分数。
pub fn build_draft_text(raw: &RawVisionSheet, questions: &[QuestionMeta]) -> String {
    let mut map: HashMap<String, String> = HashMap::new();
    for item in &raw.answers {
        let Some(n) = normalize_question_no(&item.index) else { continue };
        let Some(qi) = find_question(questions, &item.index, Some(n)) else { continue };
        let qid = questions[qi].question_id.clone();
        if map.contains_key(&qid) || !has_visible_text(&item.text) {
            continue;
        }
        map.insert(qid, item.text.clone());
    }

    let mut header = vec!["姓名".to_string(), "考号".to_string()];
    header.extend(questions.iter().map(|q| q.question_id.clone()));

    let mut row = vec![csv_cell(&raw.name), csv_cell(&raw.exam_no)];
    for q in questions {
        row.push(csv_cell(map.get(&q.question_id).map(String::as_str).unwrap_or("")));
    }

    format!("{}\n{}", header.join(","), row.join(","))
}

/* --------------------------------------------------- 批量 / 质量文案 */

/// 汇总已识别好的答卷（纯函数，不调 API）。单张差不中断整批；空批次给错误而非“成功但为空”。
pub fn build_batch_import(
    sheets: &[RawVisionSheet],
    questions: &[QuestionMeta],
    paper_id: &str,
) -> BatchImportResult {
    let mut used: HashSet<String> = HashSet::new();
    let mut submissions: Vec<ImportedSubmission> = Vec::new();
    let mut alignments: Vec<SheetAlignment> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for (i, raw) in sheets.iter().enumerate() {
        let a = align_sheet(raw, questions, i + 1, &mut used);
        let nu = a.unmatched.len();
        let nm = a.missing.len();
        if nu > 0 {
            warnings.push(format!("第 {} 张：有 {} 条答案对不上题目，已保留原文", i + 1, nu));
        }
        if nm > 0 {
            warnings.push(format!("第 {} 张：有 {} 道题没有识别出答案", i + 1, nm));
        }
        submissions.push(a.submission.clone());
        alignments.push(a);
    }

    if sheets.is_empty() {
        errors.push(format!(
            "试卷 {}：没有可导入的答卷（未选中图片，或全部识别失败）",
            paper_id
        ));
    }

    BatchImportResult { submissions, alignments, errors, warnings }
}

/// 图片质量判定文案（与旧 quality.ts verdict 对应）；未知/缺省不冒充“可用”。
pub fn describe_import_gate(verdict: Option<&str>) -> &'static str {
    match verdict {
        Some("ok") => "图片质量可用",
        Some("marginal") => "图片偏小/偏糊，识别结果可能有误，建议核对",
        Some("poor") => "图片质量差，识别结果不可靠，建议重拍",
        Some("insufficient") => "图片信息不足，无法判断质量，识别结果需人工核对",
        _ => "未做质量检查（直接提交给模型）",
    }
}

/* =================================================================== */
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::QuestionType;

    fn q(id: &str) -> QuestionMeta {
        QuestionMeta { question_id: id.to_string(), kind: QuestionType::Choice, full_score: 10.0 }
    }
    fn qs3() -> Vec<QuestionMeta> {
        vec![q("1"), q("2"), q("3")]
    }
    fn ans(index: &str, text: &str) -> RawVisionAnswer {
        RawVisionAnswer { index: index.to_string(), text: text.to_string() }
    }
    fn sheet(name: &str, exam: &str, answers: Vec<RawVisionAnswer>) -> RawVisionSheet {
        RawVisionSheet { name: name.to_string(), exam_no: exam.to_string(), answers }
    }

    #[test]
    fn normalize_basic_and_affixes() {
        assert_eq!(normalize_question_no("1"), Some(1));
        assert_eq!(normalize_question_no(" 3 "), Some(3));
        assert_eq!(normalize_question_no("第1题"), Some(1));
        assert_eq!(normalize_question_no("第 12 题"), Some(12));
        assert_eq!(normalize_question_no("第一题"), Some(1));
        assert_eq!(normalize_question_no("十一"), Some(11));
        assert_eq!(normalize_question_no("二十三"), Some(23));
        assert_eq!(normalize_question_no("1."), Some(1));
        assert_eq!(normalize_question_no("1、"), Some(1));
        assert_eq!(normalize_question_no("（1）"), Some(1));
        assert_eq!(normalize_question_no("(1)"), Some(1));
        assert_eq!(normalize_question_no("[1]"), Some(1));
        assert_eq!(normalize_question_no("1题"), Some(1));
        assert_eq!(normalize_question_no("题1"), Some(1));
    }

    #[test]
    fn normalize_rejects_guesses() {
        for bad in ["", "附加题", "作文", "abc", "0", "-1", "1 2", "1.0", "第", "三三"] {
            assert_eq!(normalize_question_no(bad), None, "should reject {:?}", bad);
        }
    }

    #[test]
    fn chinese_number_edge() {
        assert_eq!(parse_chinese_number("十"), Some(10));
        assert_eq!(parse_chinese_number("二十"), Some(20));
        assert_eq!(parse_chinese_number("两"), Some(2));
        assert_eq!(parse_chinese_number("零十"), None);
    }

    #[test]
    fn clean_identity_fields() {
        assert_eq!(clean_name("姓名：张三"), "张三");
        assert_eq!(clean_name("学生姓名: 阿依 古丽 "), "阿依 古丽"); // 保留中间空格
        assert_eq!(clean_exam_no("考号 001"), "001");
        assert_eq!(clean_name("姓名：□"), "");
        assert_eq!(clean_name("未知"), "");
        assert_eq!(clean_name("none"), "");
        assert_eq!(clean_exam_no("考号：不详"), "");
    }

    #[test]
    fn parse_sheet_ok_and_fence() {
        let json = r#"{"name":"姓名：李四","examNo":"考号 007","answers":[{"index":1,"text":"A"},{"index":"2","text":"B"}]}"#;
        let o = parse_vision_sheet(json);
        assert!(o.ok, "errors={:?}", o.errors);
        let s = o.sheet.unwrap();
        assert_eq!(s.name, "李四");
        assert_eq!(s.exam_no, "007");
        assert_eq!(s.answers.len(), 2);
        assert_eq!(s.answers[0].index, "1");

        let fenced = "```json\n{\"answers\":[{\"index\":\"1\",\"text\":\"x\"}]}\n```";
        assert!(parse_vision_sheet(fenced).ok);
        let noisy = "识别如下：{\"answers\":[{\"index\":\"1\",\"text\":\"x\"}]} 谢谢";
        assert!(parse_vision_sheet(noisy).ok);
    }

    #[test]
    fn parse_sheet_failures_and_bad_item_skipped() {
        assert!(!parse_vision_sheet("not json").ok);
        assert!(!parse_vision_sheet(r#"{"name":"x"}"#).ok); // 缺 answers
        assert!(!parse_vision_sheet(r#"{"answers":[]}"#).ok); // 空
        assert!(!parse_vision_sheet(r#"[1,2]"#).ok); // 非对象

        // 一条坏 index + 一条好：ok，好的保留，errors 提到跳过。
        let mixed = r#"{"answers":[{"text":"无 index"},{"index":"2","text":"B"}]}"#;
        let o = parse_vision_sheet(mixed);
        assert!(o.ok);
        let s = o.sheet.unwrap();
        assert_eq!(s.answers.len(), 1);
        assert_eq!(s.answers[0].index, "2");
        assert!(o.errors.iter().any(|e| e.contains("index")));

        // 全坏 → ok:false
        let all_bad = r#"{"answers":[{"text":"a"},{"index":2}]}"#; // 第一条缺 index，第二条缺 text
        let o2 = parse_vision_sheet(all_bad);
        assert!(!o2.ok);
        assert!(o2.sheet.is_none());
    }

    #[test]
    fn natural_order_and_slots() {
        let names: Vec<String> = ["photo10.jpg", "photo2.jpg", "photo1.jpg", "a10.png", "a2.png"]
            .iter().map(|s| s.to_string()).collect();
        let slots = enumerate_sheets(&names);
        let order: Vec<&str> = slots.iter().map(|s| s.file_name.as_str()).collect();
        assert_eq!(order, vec!["a2.png", "a10.png", "photo1.jpg", "photo2.jpg", "photo10.jpg"]);
        assert_eq!(slots[0].import_index, 1);
        assert!(enumerate_sheets(&[]).is_empty());
    }

    #[test]
    fn unique_id_priority_and_dedup() {
        let mut used = HashSet::new();
        assert_eq!(unique_submission_id("张三", "001", 1, &mut used), "001"); // 考号优先
        assert_eq!(unique_submission_id("张三", "", 1, &mut used), "张三");
        assert_eq!(unique_submission_id("张三", "", 2, &mut used), "张三-2"); // 重名不合并
        assert_eq!(unique_submission_id("", "", 3, &mut used), "导入-3");
        // 考号也参与去重
        assert_eq!(unique_submission_id("李四", "001", 4, &mut used), "001-2");
    }

    #[test]
    fn align_happy_path_and_missing_out_of_range_unmatched() {
        let qs = qs3();
        let mut used = HashSet::new();

        // 正常 1/2/3
        let raw = sheet("张三", "001", vec![ans("1", "A"), ans("2", "B"), ans("3", "C")]);
        let a = align_sheet(&raw, &qs, 1, &mut used);
        assert_eq!(a.submission.answers.len(), 3);
        assert!(a.missing.is_empty() && a.unmatched.is_empty());
        assert!(!a.needs_review);

        // 跳号：只认出 1 和 3 → 2 进 missing，不填空答案
        let mut u2 = HashSet::new();
        let raw2 = sheet("", "", vec![ans("1", "A"), ans("3", "C")]);
        let a2 = align_sheet(&raw2, &qs, 2, &mut u2);
        assert!(a2.missing.contains(&"2".to_string()));
        assert_eq!(a2.submission.answers.len(), 2);
        assert!(a2.needs_review); // 缺姓名/考号 + missing

        // 超范围 9 → unmatched + warning，不丢
        let mut u3 = HashSet::new();
        let raw3 = sheet("王五", "", vec![ans("9", "X")]);
        let a3 = align_sheet(&raw3, &qs, 3, &mut u3);
        assert_eq!(a3.unmatched.len(), 1);
        assert_eq!(a3.unmatched[0].raw_index, "9");
        assert!(a3.warnings.iter().any(|w| w.contains("超出试卷题目范围")));

        // 认不出的题号 → unmatched（§6.1 绝不静默丢弃）
        let mut u4 = HashSet::new();
        let raw4 = sheet("赵六", "004", vec![ans("附加题", "Y")]);
        let a4 = align_sheet(&raw4, &qs, 4, &mut u4);
        assert_eq!(a4.unmatched.len(), 1);
        assert!(a4.warnings.iter().any(|w| w.contains("认不出")));
    }

    #[test]
    fn align_blank_dup_review_and_draft() {
        let qs = qs3();
        let mut used = HashSet::new();
        // 2 空白转录 → missing 而非空答案；1 重复两次保留第一
        // 故意缺姓名（考号保留）：这组同时覆盖“姓名未能识别”待复核 warning；
        // 重复转录、空白计缺失、草稿转义由其余答案与下方孙八用例覆盖。
        let raw = sheet("", "007", vec![
            ans("1", "A"), ans("1", "A-dup"), ans("2", "   "), ans("3", "C"),
        ]);
        let a = align_sheet(&raw, &qs, 1, &mut used);
        let q1 = a.submission.answers.iter().find(|x| x.question_id == "1").unwrap();
        assert_eq!(q1.text, "A"); // 保留第一次
        assert!(a.warnings.iter().any(|w| w.contains("重复转录")));
        assert!(a.missing.contains(&"2".to_string())); // 空白计缺失
        assert!(!a.submission.answers.iter().any(|x| x.question_id == "2"));
        assert!(a.needs_review); // missing 非空

        // 缺名 warning（不拿序号当姓名）
        assert!(a.warnings.iter().any(|w| w.contains("姓名未能识别")));

        // draft 表头 + 答案文本（非分数），含逗号转义
        let mut used2 = HashSet::new();
        let raw2 = sheet("孙八", "008", vec![ans("1", "a,b"), ans("2", "他说\"好\""), ans("3", "line\nbreak")]);
        let a2 = align_sheet(&raw2, &qs, 2, &mut used2);
        let d = &a2.draft;
        assert!(d.starts_with("姓名,考号,1,2,3"));
        assert!(d.contains("孙八,008"));
        assert!(d.contains("\"a,b\""));
        assert!(d.contains("\"他说\"\"好\"\"\""));
        assert!(d.contains("\"line\nbreak\""));
    }

    #[test]
    fn batch_summary_dedup_and_empty_error() {
        let qs = qs3();
        let s1 = sheet("张三", "", vec![ans("1", "A")]);
        let s2 = sheet("张三", "", vec![ans("1", "B"), ans("9", "Z")]); // 同名无考号 → -2；含 unmatched
        let res = build_batch_import(&[s1, s2], &qs, "P-1");
        assert_eq!(res.submissions.len(), 2);
        assert_eq!(res.alignments.len(), 2);
        let ids: Vec<&str> = res.submissions.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(&"张三"));
        assert!(ids.contains(&"张三-2")); // 重名不合并
        assert!(res.warnings.iter().any(|w| w.contains("第 2 张"))); // unmatched/missing 汇总

        let empty = build_batch_import(&[], &qs, "P-EMPTY");
        assert!(!empty.errors.is_empty());
        assert!(empty.errors[0].contains("P-EMPTY"));
        assert!(empty.submissions.is_empty());
    }

    #[test]
    fn gate_wording_never_claims_ok_for_unknown() {
        assert_eq!(describe_import_gate(Some("ok")), "图片质量可用");
        assert!(describe_import_gate(Some("marginal")).contains("偏糊"));
        assert!(describe_import_gate(Some("poor")).contains("重拍"));
        assert!(describe_import_gate(Some("insufficient")).contains("人工核对"));
        let unknown = describe_import_gate(Some("weird"));
        assert!(unknown.contains("未做质量检查"));
        assert!(!unknown.contains("可用")); // 未知不冒充可用
        assert!(describe_import_gate(None).contains("未做质量检查"));
    }
}
