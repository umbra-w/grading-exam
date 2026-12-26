//! AI 调用服务 —— Electron 版 `src/main/ai/{client,compat,prompts}.ts` 的移植。
//!
//! 分层与 TS 版一致：
//!   - 纯函数：请求体构造、响应抽取、诊断、提示词模板、评分 JSON 清洗；
//!   - 异步薄绑定：[`call_ai`] 发 OpenAI 兼容 `/chat/completions` 请求，
//!     [`grade_question`] / [`grade_multi`] / [`parse_paper`] 等组装业务调用。
//!
//! 所有失败都编码进 [`AICallResult`]（`ok: false` + 中文诊断），不向上抛异常；
//! 模型返回的分数必须经过 [`sanitize_grade_result`]，坏 JSON / 非数字分数拒绝记分，
//! 绝不静默编造 0 分或满分。

use crate::core::ensemble::{
    judge_ensemble_with_options, merge_ensemble, EnsembleOptions, EnsembleVerdict,
};
use crate::model::{
    AICallDiag, AICallResult, AIConfig, AutoGradeQuestion, ChatMessage, ExtractedRubric,
    GradeResult, ImagePart, MathIntegritySummary, OptimizedCriteriaResult, PaperState, ProviderId,
    QuestionType, TokenUsage, VISION_MODEL_PREFIXES,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;
use std::time::Duration;

pub use crate::model::DEFAULT_MAX_TOKENS;

/* ============================================================ 提示词模板 */

/// 修改任何提示词文本时必须同步提升此版本号。
pub const PROMPT_VERSION: &str = "2.0.0";
/// 低置信度阈值：低于此值强制入复核队列（与 PLAN v2.0 一致）。
pub const LOW_CONFIDENCE_THRESHOLD: f64 = 0.75;

pub const GRADING_SYSTEM: &str = r#"你是一位严谨专业的中小学教师，正在批改学生答卷。你必须遵守以下核心纪律：

1. 【试卷状态判定】
   首先观察答卷整体与题目配套情况，在 paperState 中给出判定：
   - "normal"（正常卷）：学生正常作答，按评分细则严格打分。
   - "blank"（空白卷）：答题区完全没有动笔痕迹、无手写内容，总分给 0 分。
   - "task_finished"（任务完成）：图片是明确的阅卷平台结束提示（如"当前已无待评试卷"、"任务已完成"或无学生卷的系统图），总分给 0 分。
   - "mismatched"（错位答卷）：学生明显在回答其他题目或答卷贴错位置，总分给 0 分并请求复核。
   注意：把握不足时，务必保守判定为 "normal" 按正常卷裁决，严禁误杀正常作答。

2. 【严禁擅自纠错篡改】
   当学生答案存在错别字、科学表述错误或计算漏洞时，**绝对不要**进行任何替学生润色、修正、补全或篡改！保真评估其实际作答水平。

3. 【涂改作废与重写提取】
   以清晰有效的手写体为准。被单线、双线、斜线划掉的内容一律作废，不再作为有效答案；
   学生在涂改区域附近若写有新答案，必须准确提取新答案进行评定。若图片仅有印刷体题号或空白横线，判定为未作答。

4. 【只依据给定标准】
   只能根据"参考答案"和"评分要点"给分，不得引入你自己的解题偏好或额外要求。

5. 【逐点判定与分题得分】
   对每个评分要点分别判定是否达成，并在 subScores 数组中按顺序给出各要点/小题得分（列表长度与要点数一致）。

6. 【算式对账与分值守恒】
   在 mathExpression 中给出总分求和计算式（例如 "1+2+2+0=5" 或 "2+3=5"），禁止多余文字。
   算式加和必须与总分 score 严格绝对相等；score 必须落在 [0, fullScore] 内。

7. 【边界从严】
   当学生答案处于给分与不给分的边界时，取不给分，并降低 confidence。

8. 【置信度诚实】
   confidence 是你对自己给分的把握程度（0~1）：
   - 0.9 以上：答案清晰、要点全部明确可判
   - 0.75~0.9：存在小歧义但仍可判定
   - 0.75 以下：答案模糊、潦草、有歧义、题目错位或评分要点不足以覆盖
   凡 confidence < 0.75，必须把 reviewRequested 设为 true。

9. 【言语克制】
   comment 用中文直接说明得失分理由，2~3 句，客观中立，不评价学生本人。

只输出 JSON，不要输出任何解释性文字或 Markdown 代码块。"#;

pub const GRADE_JSON_SCHEMA: &str = r#"{
  "paperState": "normal" | "blank" | "task_finished" | "mismatched",
  "score": 数字，学生得分，必须落在 [0, fullScore] 内，
  "subScores": [数字]，各个得分点/小题分值列表，
  "mathExpression": "加法表达式如 1+2+2+0=5",
  "comment": 字符串，中文评语，2~3 句，
  "hitPoints": 字符串数组，已达成的评分要点（原文照抄要点文字），
  "missedPoints": 字符串数组，未达成的评分要点（原文照抄要点文字），
  "confidence": 数字，0~1，你对自己给分的把握程度，
  "reviewRequested": 布尔值，是否建议人工复核
}"#;

pub const PAPER_JSON_SCHEMA: &str = r#"{
  "title": 字符串，试卷标题，无法判断则为空串,
  "subject": 字符串，学科，无法判断则为空串,
  "questions": [
    {
      "index": 数字，题号（从 1 开始）,
      "type": 字符串，取值之一："choice" | "fill" | "judge" | "short" | "calc" | "essay",
      "stem": 字符串，题干原文，保真录入，不做改写,
      "fullScore": 数字，该题满分；原文未标注则为 0,
      "referenceAnswer": 字符串，参考答案，无则为空串,
      "scoringPoints": 字符串数组，得分点；无则为空数组,
      "objectiveAnswer": 字符串，客观题标准答案（choice/fill/judge 时给出），主观题省略
    }
  ]
}"#;

pub const VISION_JSON_SCHEMA: &str = r#"{
  "name": 字符串，学生姓名，识别不到则为空串,
  "examNo": 字符串，考号/学号，识别不到则为空串,
  "answers": [
    { "index": 数字，题号, "text": 字符串，该题学生作答内容，保真转录 }
  ]
}"#;

pub const EXTRACT_RUBRIC_SCHEMA: &str = r#"{
  "stem": "题目题干文本或设问",
  "questionType": "choice" | "judge" | "fill" | "short" | "calc" | "essay",
  "fullScore": 10,
  "referenceAnswer": "标准参考答案",
  "scoringPoints": ["得分点1（X分）", "得分点2（X分）"]
}"#;

pub const OPTIMIZE_CRITERIA_SCHEMA: &str = r#"{
  "scoringPoints": ["1. 采分点一描述（分值）", "2. 采分点二描述（分值）"],
  "supplementaryCorrect": ["允许的等价表述或同义词", "其他正确的解法步骤说明"],
  "supplementaryIncorrect": ["常见混淆概念不给分情形", "步骤缺失或无单位扣分说明"]
}"#;

#[derive(Debug, Clone, PartialEq)]
pub struct GradePromptInput {
    pub question_text: String,
    pub full_score: f64,
    pub reference_answer: String,
    pub scoring_points: Vec<String>,
    pub answer_text: String,
    /// 学科，可空；仅作语气参考，不影响给分标准。
    pub subject: Option<String>,
}

pub fn build_grade_prompt(input: &GradePromptInput) -> String {
    let points = if !input.scoring_points.is_empty() {
        input
            .scoring_points
            .iter()
            .enumerate()
            .map(|(i, p)| format!("  {}. {}", i + 1, p))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        "  （未提供评分要点，请依据参考答案自行拆分要点，并在 comment 中说明你拆出了哪几点）"
            .to_string()
    };
    let subject_line = match input.subject.as_deref() {
        Some(s) if !s.is_empty() => format!("学科：{}\n", s),
        _ => String::new(),
    };
    let reference_answer = if input.reference_answer.is_empty() {
        "（未提供，请依据评分要点判定）"
    } else {
        input.reference_answer.as_str()
    };
    let answer_text = if input.answer_text.is_empty() {
        "（学生未作答）"
    } else {
        input.answer_text.as_str()
    };

    format!(
        "请批改下面这道题。\n\n{subject_line}满分：{full_score} 分\n\n【题目】\n{question_text}\n\n【参考答案】\n{reference_answer}\n\n【评分要点】\n{points}\n\n【学生答案】\n{answer_text}\n\n请严格按评分要点逐点判定，然后输出 JSON：\n\n{GRADE_JSON_SCHEMA}",
        full_score = js_num_to_string(input.full_score),
        question_text = input.question_text,
    )
}

pub fn build_parse_paper_prompt(raw_text: &str, subject: Option<&str>) -> String {
    let subject_block = match subject {
        Some(s) if !s.is_empty() => format!("已知学科：{}\n", s),
        _ => String::new(),
    };
    format!(
        concat!(
            "下面是一份试卷的文本内容（可能来自 docx/pdf/txt，格式不规整）。\n",
            "请把它解析成结构化数据。\n",
            "\n",
            "要求：\n",
            "1. 题干**保真录入**，不要改写、不要纠错、不要补全。\n",
            "2. 题号以原文为准；原文若无明确题号，按出现顺序从 1 编号。\n",
            "3. 题型按题意判断：\n",
            "   - \"choice\"：选择题　\"fill\"：填空题　\"judge\"：判断题\n",
            "   - \"short\"：简答题　\"calc\"：计算题　\"essay\"：论述题\n",
            "4. 满分若原文标注了（如\"（6 分）\"）就填；没标注填 0，不要猜测。\n",
            "5. 评分要点若原文给出就逐条拆分；没给出就留空数组，不要自己编造。\n",
            "\n",
            "{subject_block}【试卷文本】\n",
            "{raw_text}\n",
            "\n",
            "请输出 JSON：\n",
            "\n",
            "{PAPER_JSON_SCHEMA}"
        ),
        subject_block = subject_block,
        raw_text = raw_text,
        PAPER_JSON_SCHEMA = PAPER_JSON_SCHEMA
    )
}

pub fn build_vision_answers_prompt(question_count: u32) -> String {
    format!(
        "这是一份学生答卷的照片。请完成两件事：\n\
\n\
1. 从页首区域识别学生**姓名**与**考号**。识别不到就留空串，**不要猜测**。\n\
2. 逐题转录学生作答内容。\n\
\n\
转录要求（很重要）：\n\
- **保真转录**：包括错别字、涂抹、未完成的句子，都按原样转出来。\n\
- 公式用简单线性文本表示（如 x^2、sqrt(3)、1/2），不要用 LaTeX。\n\
- 潦草到无法辨认的字用「□」占位，**不要凭上下文编造**。\n\
- 学生未作答的题目，仍然列出该题号，text 留空串。\n\
- 试卷共 {question_count} 题，answers 应覆盖 1 到 {question_count} 题。\n\
\n\
请输出 JSON：\n\
\n\
{VISION_JSON_SCHEMA}"
    )
}

pub fn build_ping_prompt() -> String {
    "这是一次连通性测试。请只回复两个字：可用。不要添加任何其他内容。".to_string()
}

pub fn build_extract_rubric_prompt(subject: Option<&str>) -> String {
    let subject_block = match subject {
        Some(s) if !s.is_empty() => format!("已知学科：{}\n", s),
        _ => String::new(),
    };
    format!(
        "这是一张教师阅卷的题目评分标准/参考答案截图。\n\
请识别其中的题目内容、题型、分值、标准答案以及评分得分点细则，并整理成规范的 JSON。\n\
\n\
要求：\n\
1. \"stem\": 识别出的题干内容或设问。\n\
2. \"questionType\": 题型推断（choice/judge/fill/short/calc/essay）。\n\
3. \"fullScore\": 题目满分数值（如 10）。若图中未标明，默认填 10。\n\
4. \"referenceAnswer\": 参考答案或标准解法。\n\
5. \"scoringPoints\": 字符串数组，列出具体的步骤得分点与给分细则。\n\
\n\
{subject_block}只输出合法的 JSON，不要输出任何多余解释：\n\
{EXTRACT_RUBRIC_SCHEMA}"
    )
}

pub fn build_optimize_criteria_prompt(
    raw_criteria: &str,
    subject: Option<&str>,
    full_score: Option<f64>,
) -> String {
    let subject_line = match subject {
        Some(s) if !s.is_empty() => format!("学科：{}\n", s),
        _ => String::new(),
    };
    let score_line = match full_score {
        Some(s) if s > 0.0 => format!("满分：{} 分\n", js_num_to_string(s)),
        _ => String::new(),
    };
    format!(
        "你负责将教师输入的粗略题目参考答案与评分说明，提炼并扩充为严谨、结构化的 AI 智能阅卷细则。\n\
\n\
{subject_line}{score_line}【教师原始评分说明/参考答案】\n\
{raw_criteria}\n\
\n\
请按要求将其拆解并补全为三大块内容并输出 JSON：\n\
1. \"scoringPoints\": 标准采分要点数组，明确每个踩分点的要求与建议分值（各项加和应等于满分）。\n\
2. \"supplementaryCorrect\": 补充正确情形（包括学生可能使用的同义词、白话表述、等价代数解法等给分依据）。\n\
3. \"supplementaryIncorrect\": 补充错误情形（包括常见学生概念混淆、未化简、缺单位、逻辑跳步等扣分规则）。\n\
\n\
只输出合法 JSON，不要代码块或任何解释：\n\
{OPTIMIZE_CRITERIA_SCHEMA}"
    )
}

/* ------------------------------------------------------------ 哈希登记 */

fn fnv1a64_utf16(s: &str) -> String {
    // 与 Node 版 `charCodeAt` 一致：按 UTF-16 码元计算，而不是 UTF-8 字节。
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let prime: u64 = 0x0000_0100_0000_01b3;
    for unit in s.encode_utf16() {
        h ^= unit as u64;
        h = h.wrapping_mul(prime);
    }
    format!("{:016x}", h)
}

/// 提示词集合的内容哈希（FNV-1a 64，与 TS `PROMPT_SET_HASH` 相同）。
pub fn prompt_set_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        let grading_user = [
            "请批改下面这道题。",
            "满分：{fullScore}",
            "【题目】{questionText}",
            "【参考答案】{referenceAnswer}",
            "【评分要点】{scoringPoints}",
            "【学生答案】{answerText}",
        ]
        .join("\n");
        let entries: [(&str, String); 5] = [
            ("grading.system", GRADING_SYSTEM.to_string()),
            ("grading.user", grading_user),
            (
                "paper.user",
                build_parse_paper_prompt("{rawText}", Some("{subject}")),
            ),
            ("vision.user", build_vision_answers_prompt(0)),
            ("ping.user", build_ping_prompt()),
        ];
        let payload = entries
            .iter()
            .map(|(id, template)| format!("{}\u{0000}{}", id, template))
            .collect::<Vec<_>>()
            .join("\u{0001}");
        fnv1a64_utf16(&payload)
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct PromptStamp {
    pub version: &'static str,
    pub hash: &'static str,
    pub low_confidence_threshold: f64,
}

pub fn prompt_stamp() -> PromptStamp {
    PromptStamp {
        version: PROMPT_VERSION,
        hash: prompt_set_hash(),
        low_confidence_threshold: LOW_CONFIDENCE_THRESHOLD,
    }
}

/* ============================================================ 兼容层 */

/// 判断模型是否具备视觉能力（白名单前缀匹配，故意宽松，避免误杀）。
pub fn model_supports_vision(model: &str) -> bool {
    let m = model.to_lowercase();
    VISION_MODEL_PREFIXES
        .iter()
        .any(|prefix| m.starts_with(prefix))
}

/// 是否应该发送关闭思考模式的开关。
/// 只对「已知会默认思考」的供应商/模型发送，避免给不认识的商家塞未知字段。
pub fn should_disable_thinking(cfg: &AIConfig) -> bool {
    if !cfg.disable_thinking {
        return false;
    }
    let m = cfg.model.to_lowercase();
    static THINKING_MODEL_RE: OnceLock<Regex> = OnceLock::new();
    let re = THINKING_MODEL_RE.get_or_init(|| {
        // 等价于 TS 的 /\b(v4|r1|reasoner|thinking|qwq|o[1-9])\b/i：
        // JS 的 \b 只把 ASCII 字母数字下划线当单词字符，中文「模型v4」也应命中。
        Regex::new(r"(?:^|[^a-z0-9_])(v4|r1|reasoner|thinking|qwq|o[1-9])(?:$|[^a-z0-9_])").unwrap()
    });
    matches!(
        cfg.provider,
        ProviderId::Deepseek | ProviderId::Qwen | ProviderId::Zhipu | ProviderId::Kimi
    ) || re.is_match(&m)
        || m.contains("-r1")
        || m.contains("reasoner")
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BuildBodyOptions {
    pub json: bool,
    pub temperature: Option<f64>,
}

/// 组装 OpenAI 兼容的请求体（含多模态与思考开关）。
pub fn build_request_body(
    cfg: &AIConfig,
    messages: &[ChatMessage],
    opts: BuildBodyOptions,
) -> Value {
    let disable_thinking = should_disable_thinking(cfg);

    let message_values: Vec<Value> = messages
        .iter()
        .map(|m| match &m.images {
            Some(images) if !images.is_empty() => {
                let mut content = Vec::with_capacity(images.len() + 1);
                content.push(json!({ "type": "text", "text": m.content }));
                for img in images {
                    let url = if img.data.starts_with("data:") {
                        img.data.clone()
                    } else {
                        format!("data:{};base64,{}", img.mime, img.data)
                    };
                    content.push(json!({
                        "type": "image_url",
                        "image_url": { "url": url }
                    }));
                }
                json!({ "role": m.role, "content": Value::Array(content) })
            }
            _ => json!({ "role": m.role, "content": m.content }),
        })
        .collect();

    let max_tokens = if cfg.max_tokens > 0 {
        cfg.max_tokens
    } else {
        DEFAULT_MAX_TOKENS
    };

    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(cfg.model.clone()));
    body.insert("max_tokens".to_string(), json!(max_tokens));
    body.insert(
        "temperature".to_string(),
        json!(opts.temperature.unwrap_or(cfg.temperature)),
    );
    body.insert("messages".to_string(), Value::Array(message_values));

    if disable_thinking {
        // DeepSeek 兼容写法；Zhipu/Qwen 的兼容端点会忽略未知字段，无副作用。
        body.insert("thinking".to_string(), json!({ "type": "disabled" }));
        body.insert("enable_thinking".to_string(), json!(false));
        // vLLM / 自建网关只认 chat_template_kwargs；官方 API 不塞，避免严格校验拒绝。
        if !cfg.base_url.to_lowercase().contains("api.deepseek.com") {
            body.insert(
                "chat_template_kwargs".to_string(),
                json!({ "enable_thinking": false, "thinking": false }),
            );
        }
    }

    if opts.json {
        body.insert(
            "response_format".to_string(),
            json!({ "type": "json_object" }),
        );
    }

    Value::Object(body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractResult {
    pub text: String,
    pub used_reasoning_fallback: bool,
    pub finish_reason: Option<String>,
    /// 模型主动拒绝或额度耗尽等服务质量问题。
    pub degenerate: bool,
}

const REASONING_KEYS: [&str; 4] = ["reasoning_content", "reasoning", "thinking", "thought"];

/// 从响应 JSON 中抽取正文 —— 空响应兜底的核心。
/// 顺序：choices[0].message.content → 各 reasoning 字段 → choices[0].text（补全式端点）。
pub fn extract_content(json: &Value) -> ExtractResult {
    let Some(choice) = json
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
    else {
        return ExtractResult {
            text: String::new(),
            used_reasoning_fallback: false,
            finish_reason: None,
            degenerate: true,
        };
    };

    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let message = choice.get("message");

    let mut content = String::new();
    match message.and_then(|m| m.get("content")) {
        Some(Value::String(s)) => content.push_str(s),
        Some(Value::Array(parts)) => {
            for p in parts {
                match p {
                    Value::String(s) => content.push_str(s),
                    _ => {
                        if let Some(t) = p.get("text") {
                            // 与 TS `p?.text ?? ''` + Array.join 的字符串化保持一致。
                            if !t.is_null() {
                                content.push_str(&js_string(t));
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    if !content.trim().is_empty() {
        return ExtractResult {
            text: content.trim().to_string(),
            used_reasoning_fallback: false,
            finish_reason,
            degenerate: false,
        };
    }

    // 正文为空 → 回退读思考字段（v1.2.10 的修复）。
    if let Some(msg) = message {
        for key in REASONING_KEYS {
            if let Some(v) = msg.get(key).and_then(|v| v.as_str()) {
                if !v.trim().is_empty() {
                    return ExtractResult {
                        text: v.trim().to_string(),
                        used_reasoning_fallback: true,
                        finish_reason,
                        degenerate: false,
                    };
                }
            }
        }
    }

    // 补全式端点。
    if let Some(t) = choice.get("text").and_then(|v| v.as_str()) {
        if !t.trim().is_empty() {
            return ExtractResult {
                text: t.trim().to_string(),
                used_reasoning_fallback: false,
                finish_reason,
                degenerate: false,
            };
        }
    }

    ExtractResult {
        text: String::new(),
        used_reasoning_fallback: false,
        finish_reason,
        degenerate: true,
    }
}

/// 把失败原因翻译成能让人一眼看懂的中文诊断。
pub fn diagnose_empty(res: &ExtractResult, http_status: Option<u16>) -> String {
    let fr = res.finish_reason.as_deref();
    if fr == Some("length") {
        return format!(
            "模型输出被 max_tokens 截断（finish_reason=length，当前 {} 起）。若为思考型模型，请在设置中开启「关闭思考模式」。",
            DEFAULT_MAX_TOKENS
        );
    }
    if fr == Some("content_filter") {
        return "输出被内容安全策略拦截（finish_reason=content_filter）。请检查题目内容或更换服务商。".to_string();
    }
    if http_status == Some(401) {
        return "API Key 无效或过期（HTTP 401）。".to_string();
    }
    if http_status == Some(403) {
        return "无权访问该模型（HTTP 403）。请确认账号已开通该模型。".to_string();
    }
    if http_status == Some(429) {
        return "触发限流或余额不足（HTTP 429）。".to_string();
    }
    if let Some(status) = http_status {
        if status >= 500 {
            return format!("服务商侧错误（HTTP {}），稍后重试。", status);
        }
    }
    format!(
        "服务商返回了空内容（finish_reason={}）。常见原因：思考模式耗尽输出额度、模型不支持图片输入。",
        fr.unwrap_or("unknown")
    )
}

/// 从响应里取 token 用量；不同商家字段名略有差异，做兼容。
pub fn extract_usage(json: &Value) -> TokenUsage {
    let usage = json.get("usage");
    let num = |key: &str| -> f64 {
        usage
            .and_then(|u| u.get(key))
            .and_then(|v| v.as_f64())
            .filter(|x| x.is_finite())
            .unwrap_or(0.0)
    };
    let prompt_raw = {
        let a = num("prompt_tokens");
        if a != 0.0 {
            a
        } else {
            num("input_tokens")
        }
    };
    let completion_raw = {
        let a = num("completion_tokens");
        if a != 0.0 {
            a
        } else {
            num("output_tokens")
        }
    };
    let to_u64 = |x: f64| -> u64 {
        if x.is_finite() && x > 0.0 {
            x as u64
        } else {
            0
        }
    };
    let prompt = to_u64(prompt_raw);
    let completion = to_u64(completion_raw);
    let total_raw = num("total_tokens");
    let total = if total_raw != 0.0 {
        to_u64(total_raw)
    } else {
        prompt.saturating_add(completion)
    };
    TokenUsage {
        prompt,
        completion,
        total,
        cost_cny: 0.0,
    }
}

/* -------------------------------------------------------------- 归一化 */

/// 近似 `String.prototype.normalize('NFKC')` 的常用子集：
/// 全角 ASCII（U+FF01..U+FF5E）与全角空格。项目不引入额外 unicode 依赖。
fn nfkc_approx(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            let code = c as u32;
            match code {
                0xFF01..=0xFF5E => char::from_u32(code - 0xFEE0).unwrap_or(c),
                0x3000 => ' ',
                _ => c,
            }
        })
        .collect()
}

/// 客观题答案归一化：去空格、去标点、统一大小写、全角转半角。
/// 纯本地运算，不消耗任何 token。
pub fn normalize_answer(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    static SPACE_RE: OnceLock<Regex> = OnceLock::new();
    static PUNCT_RE: OnceLock<Regex> = OnceLock::new();
    static TRUE_RE: OnceLock<Regex> = OnceLock::new();
    static FALSE_RE: OnceLock<Regex> = OnceLock::new();

    let mut s = nfkc_approx(input);
    let space_re = SPACE_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    s = space_re.replace_all(&s, "").into_owned();
    let punct_re = PUNCT_RE.get_or_init(|| {
        Regex::new(r#"[.,;:!?'"`~\-_/\\|()\[\]{}<>，。、；：！？…—“”‘’《》（）【】〔〕·]"#).unwrap()
    });
    s = punct_re.replace_all(&s, "").into_owned();
    let true_re = TRUE_RE.get_or_init(|| Regex::new(r"(?i)^(正确|对|是|true|t|v|√|✓)$").unwrap());
    let false_re =
        FALSE_RE.get_or_init(|| Regex::new(r"(?i)^(错误|错|否|false|f|x|×|✗)$").unwrap());
    if true_re.is_match(&s) {
        s = "T".to_string();
    } else if false_re.is_match(&s) {
        s = "F".to_string();
    }
    s.to_uppercase()
}

/// 严格顺序比对（产品说明的默认行为）。
pub fn compare_objective(stu: &str, std: &str) -> bool {
    normalize_answer(stu) == normalize_answer(std)
}

/// 宽松比对：多选题忽略选项顺序。
pub fn compare_objective_loose(stu: &str, std: &str) -> bool {
    let a = normalize_answer(stu);
    let b = normalize_answer(std);
    if a == b {
        return true;
    }
    let both_letters = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_uppercase());
    if both_letters(&a) && both_letters(&b) {
        let mut ca: Vec<char> = a.chars().collect();
        let mut cb: Vec<char> = b.chars().collect();
        ca.sort_unstable();
        cb.sort_unstable();
        return ca == cb;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudentHeader {
    pub name: String,
    pub exam_no: String,
    pub rest: String,
}

/// 从识别文本首行提取姓名 / 考号（对应 F2.3 与 FAQ Q3）。
pub fn parse_student_header(text: &str) -> StudentHeader {
    static SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    static NO_RE: OnceLock<Regex> = OnceLock::new();
    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    static BARE_NO_RE: OnceLock<Regex> = OnceLock::new();
    static BARE_NAME_RE: OnceLock<Regex> = OnceLock::new();

    let split_re = SPLIT_RE.get_or_init(|| Regex::new(r"\r?\n").unwrap());
    let lines: Vec<&str> = split_re.split(text).collect();
    let no_re = NO_RE.get_or_init(|| {
        Regex::new(r"(?:考号|学号|准考证号|编号)\s*[:：]?\s*([A-Za-z0-9-]{3,})").unwrap()
    });
    let name_re = NAME_RE.get_or_init(|| {
        Regex::new(r"(?:姓名|学生|名字)\s*[:：]?\s*([\u{4e00}-\u{9fa5}·]{2,10})").unwrap()
    });
    let bare_no_re = BARE_NO_RE.get_or_init(|| Regex::new(r"^([A-Za-z0-9]{6,})$").unwrap());
    let bare_name_re =
        BARE_NAME_RE.get_or_init(|| Regex::new(r"^([\u{4e00}-\u{9fa5}·]{2,4})$").unwrap());

    let mut name = String::new();
    let mut exam_no = String::new();
    let mut consumed: usize = 0;

    // 最多看前 3 行，姓名/考号顺序不定。
    for i in 0..lines.len().min(3) {
        let line = lines[i].trim();
        if line.is_empty() {
            consumed = i + 1;
            continue;
        }
        if let Some(caps) = no_re.captures(line) {
            exam_no = caps[1].to_string();
            consumed = i + 1;
        } else if let Some(caps) = name_re.captures(line) {
            name = caps[1].to_string();
            consumed = i + 1;
        } else if let Some(caps) = bare_no_re.captures(line) {
            if exam_no.is_empty() {
                exam_no = caps[1].to_string();
                consumed = i + 1;
            } else {
                break;
            }
        } else if let Some(caps) = bare_name_re.captures(line) {
            if name.is_empty() {
                name = caps[1].to_string();
                consumed = i + 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }

    let rest = lines.get(consumed..).unwrap_or(&[]).join("\n");
    StudentHeader {
        name,
        exam_no,
        rest,
    }
}

/* ============================================================ 数值助手 */

fn js_num_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    if x == 0.0 {
        // JS String(-0) === "0"
        return "0".to_string();
    }
    if x.fract() == 0.0 && x.abs() < 1e21 {
        return format!("{:.0}", x);
    }
    x.to_string()
}

fn js_number_value_to_string(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else if let Some(f) = n.as_f64() {
        js_num_to_string(f)
    } else {
        n.to_string()
    }
}

fn js_round(x: f64) -> f64 {
    // JS Math.round：.5 向 +∞ 取整（Rust f64::round 是远离 0）。
    (x + 0.5).floor()
}

fn slice_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn is_js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|x| x != 0.0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn as_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => js_number_value_to_string(n),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// JS `String(v)` 语义（用于 rubric 的 scoringPoints 等宽松转换）。
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_number_value_to_string(n),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(arr) => arr
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                _ => js_string(x),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn as_string_array(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|x| as_string(Some(x)))
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => s
            .split(|c| c == ';' || c == '\n' || c == '；')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn as_number(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => {
            let cleaned: String = s
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                .collect();
            // 必须至少含一个数字字符，否则 'abc' 清洗后变空串会被当成 0。
            if !cleaned.chars().any(|c| c.is_ascii_digit()) {
                return None;
            }
            let normalized = if let Some(rest) = cleaned.strip_prefix("-.") {
                format!("-0.{}", rest)
            } else if let Some(rest) = cleaned.strip_prefix('.') {
                format!("0.{}", rest)
            } else {
                cleaned
            };
            normalized.parse::<f64>().ok().filter(|x| x.is_finite())
        }
        _ => None,
    }
}

/* ============================================================ JSON 清洗 */

#[derive(Debug, Clone, PartialEq)]
pub struct LooseJson {
    pub value: Value,
    pub strategy: String,
}

/// 从模型输出里宽松地取出 JSON：
/// 1. 纯 JSON；2. ``` / ```json 包裹；3. 前后有解释性文字（取首 `{` 到末 `}`）。
pub fn parse_json_loose(text: &str) -> Option<LooseJson> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(LooseJson {
            value,
            strategy: "direct".to_string(),
        });
    }

    static FENCE_RE: OnceLock<Regex> = OnceLock::new();
    let fence_re = FENCE_RE.get_or_init(|| Regex::new(r"(?is)```(?:json)?\s*(.*?)```").unwrap());
    if let Some(caps) = fence_re.captures(trimmed) {
        if let Some(inner) = caps.get(1) {
            let inner = inner.as_str().trim();
            if !inner.is_empty() {
                if let Ok(value) = serde_json::from_str::<Value>(inner) {
                    return Some(LooseJson {
                        value,
                        strategy: "fenced".to_string(),
                    });
                }
            }
        }
    }

    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end > start {
            if let Ok(value) = serde_json::from_str::<Value>(&trimmed[start..=end]) {
                return Some(LooseJson {
                    value,
                    strategy: "bracketed".to_string(),
                });
            }
        }
    }

    None
}

/// 严格分数提取（用于 score / subScores）。
///
/// 只接受：纯数值；分子/分母（仅当分母等于该题满分时取分子）；带单位（分 / pt / pts / point / points）。
/// 其余一律 None，绝不把 "8/10" 拼成 810。
pub fn parse_strict_score(v: &Value, full_score: Option<f64>) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(raw) => {
            static UNIT_RE: OnceLock<Regex> = OnceLock::new();
            static FRAC_RE: OnceLock<Regex> = OnceLock::new();
            static SCORE_RE: OnceLock<Regex> = OnceLock::new();

            let converted: String = raw
                .chars()
                .map(|c| {
                    let code = c as u32;
                    if (0xFF10..=0xFF19).contains(&code) {
                        char::from_u32(code - 0xFEE0).unwrap_or(c)
                    } else if c == '．' || c == '。' {
                        '.'
                    } else {
                        c
                    }
                })
                .collect();
            let unit_re =
                UNIT_RE.get_or_init(|| Regex::new(r"(?i)\s*(分|pts?|points?)\s*$").unwrap());
            let without_unit = unit_re.replace(&converted, "");
            let s = without_unit.trim();
            if s.is_empty() {
                return None;
            }

            let frac_re = FRAC_RE
                .get_or_init(|| Regex::new(r"^(-?\d+(?:\.\d+)?)\s*/\s*(\d+(?:\.\d+)?)$").unwrap());
            if let Some(caps) = frac_re.captures(s) {
                let num = caps[1].parse::<f64>().ok().filter(|x| x.is_finite())?;
                let den = caps[2].parse::<f64>().ok()?;
                if let Some(fs) = full_score {
                    if (den - fs).abs() > 1e-6 {
                        return None;
                    }
                }
                return Some(num);
            }

            let score_re = SCORE_RE.get_or_init(|| Regex::new(r"^-?\d+(?:\.\d+)?$").unwrap());
            if !score_re.is_match(s) {
                return None;
            }
            s.parse::<f64>().ok().filter(|x| x.is_finite())
        }
        _ => None,
    }
}

/// 试卷状态解析：白名单精确匹配，否定词优先；未知状态一律保守归 normal。
pub fn parse_paper_state(raw: &Value) -> PaperState {
    let raw_str = match raw {
        Value::String(s) => s.as_str(),
        _ => "",
    };
    let s = raw_str.trim().to_lowercase();
    if s.is_empty() {
        return PaperState::Normal;
    }
    static NEG_RE: OnceLock<Regex> = OnceLock::new();
    let neg_re = NEG_RE.get_or_init(|| Regex::new(r"(未|没|非|不|not_|un|incomplete)").unwrap());
    if neg_re.is_match(&s) {
        return PaperState::Normal;
    }
    match s.as_str() {
        "normal" | "正常" | "正常卷" => PaperState::Normal,
        "blank" | "空白" | "空白卷" => PaperState::Blank,
        "task_finished" | "已完成" | "阅卷完成" | "无待评试卷" => {
            PaperState::TaskFinished
        }
        "mismatched" | "错位" | "错位答卷" => PaperState::Mismatched,
        _ => PaperState::Normal,
    }
}

/// 按 0.5 分粒度吸附，避免出现 5.3 这种不符合阅卷惯例的分数。
pub fn snap_to_granularity(score: f64, granularity: f64) -> f64 {
    if granularity <= 0.0 {
        return score;
    }
    js_round(score / granularity) * granularity
}

/* ---------------------------------------------------- 四则运算对账（本地） */

#[derive(Debug, Clone, PartialEq)]
struct MathExpressionParseResult {
    #[allow(dead_code)]
    operands: Vec<f64>,
    declared_result: f64,
    actual_sum: f64,
    is_self_consistent: bool,
}

fn normalize_math_string(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    static PLUS_RE: OnceLock<Regex> = OnceLock::new();
    static EQ_RE: OnceLock<Regex> = OnceLock::new();
    static ADD_RE: OnceLock<Regex> = OnceLock::new();
    static SPACE_RE: OnceLock<Regex> = OnceLock::new();

    let mut s = raw.trim().to_string();
    s = PLUS_RE
        .get_or_init(|| Regex::new(r"[＋﹢]").unwrap())
        .replace_all(&s, "+")
        .into_owned();
    s = EQ_RE
        .get_or_init(|| Regex::new(r"[＝﹦]").unwrap())
        .replace_all(&s, "=")
        .into_owned();
    s = s.replace("等于", "=");
    s = ADD_RE
        .get_or_init(|| Regex::new(r"加|与").unwrap())
        .replace_all(&s, "+")
        .into_owned();
    s = SPACE_RE
        .get_or_init(|| Regex::new(r"\s+").unwrap())
        .replace_all(&s, "")
        .into_owned();
    s
}

fn js_number_from_str(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        // JS Number('') === 0
        return Some(0.0);
    }
    t.parse::<f64>().ok().filter(|x| x.is_finite())
}

fn parse_math_expression(raw: &str) -> Option<MathExpressionParseResult> {
    let normalized = normalize_math_string(raw);
    if normalized.is_empty() {
        return None;
    }

    let mut left_part = normalized.as_str();
    let mut right_part: Option<&str> = None;
    if normalized.contains('=') {
        let parts: Vec<&str> = normalized.split('=').collect();
        if parts.len() == 2 {
            left_part = parts[0];
            right_part = Some(parts[1]);
        } else {
            return None;
        }
    }

    let operand_strs: Vec<&str> = left_part.split('+').filter(|s| !s.is_empty()).collect();
    if operand_strs.is_empty() {
        return None;
    }
    let mut operands = Vec::with_capacity(operand_strs.len());
    for s in operand_strs {
        let n = js_number_from_str(s)?;
        operands.push(n);
    }

    let raw_sum: f64 = operands.iter().copied().sum();
    let actual_sum = js_round(raw_sum * 100.0) / 100.0;

    let mut declared_result = actual_sum;
    let mut is_self_consistent = true;
    if let Some(right) = right_part {
        if let Some(declared) = js_number_from_str(right) {
            declared_result = declared;
            is_self_consistent = (declared - actual_sum).abs() < 0.001;
        } else {
            is_self_consistent = false;
        }
    }

    Some(MathExpressionParseResult {
        operands,
        declared_result,
        actual_sum,
        is_self_consistent,
    })
}

fn verify_math_integrity(
    score: f64,
    sub_scores: Option<&[f64]>,
    math_expression: Option<&str>,
) -> MathIntegritySummary {
    let mut expr_sum: Option<f64> = None;
    let mut sub_sum: Option<f64> = None;
    let mut is_expr_ok = true;
    let mut is_sub_ok = true;
    let mut failure_reasons: Vec<String> = Vec::new();

    if let Some(expr) = math_expression {
        if !expr.trim().is_empty() {
            match parse_math_expression(expr) {
                None => {
                    failure_reasons.push(format!("加法表达式 \"{}\" 格式无法解析", expr));
                    is_expr_ok = false;
                }
                Some(parsed) => {
                    expr_sum = Some(parsed.actual_sum);
                    if !parsed.is_self_consistent {
                        failure_reasons.push(format!(
                            "算术表达式自相矛盾：各小项加和为 {}，但等号右边写为 {}",
                            js_num_to_string(parsed.actual_sum),
                            js_num_to_string(parsed.declared_result)
                        ));
                        is_expr_ok = false;
                    }
                    if (parsed.actual_sum - score).abs() >= 0.001 {
                        failure_reasons.push(format!(
                            "算式加和 ({}) 与总得分 ({}) 不一致",
                            js_num_to_string(parsed.actual_sum),
                            js_num_to_string(score)
                        ));
                        is_expr_ok = false;
                    }
                }
            }
        }
    }

    if let Some(subs) = sub_scores {
        if !subs.is_empty() {
            let raw_sub_sum: f64 = subs
                .iter()
                .map(|s| if s.is_finite() { *s } else { 0.0 })
                .sum();
            let rounded = js_round(raw_sub_sum * 100.0) / 100.0;
            sub_sum = Some(rounded);
            if (rounded - score).abs() >= 0.001 {
                failure_reasons.push(format!(
                    "小题分列表求和 [{}] = {}，与总得分 {} 不一致",
                    subs.iter()
                        .map(|s| js_num_to_string(*s))
                        .collect::<Vec<_>>()
                        .join(", "),
                    js_num_to_string(rounded),
                    js_num_to_string(score)
                ));
                is_sub_ok = false;
            }
            if let Some(expr_sum_value) = expr_sum {
                if (rounded - expr_sum_value).abs() >= 0.001 {
                    failure_reasons.push(format!(
                        "小题列表和 ({}) 与算式加和 ({}) 不一致",
                        js_num_to_string(rounded),
                        js_num_to_string(expr_sum_value)
                    ));
                    is_sub_ok = false;
                }
            }
        }
    }

    let ok = is_expr_ok && is_sub_ok;
    let suggested = sub_sum.or(expr_sum);
    let discrepancy = match suggested {
        Some(s) => js_round((score - s) * 100.0) / 100.0,
        None => 0.0,
    };
    MathIntegritySummary {
        ok,
        expr_sum,
        sub_sum,
        total_score: score,
        suggested_score: if ok { None } else { suggested },
        discrepancy,
        reason: if ok {
            None
        } else {
            Some(failure_reasons.join("；"))
        },
    }
}

/* ---------------------------------------------------------- 评分清洗 */

/// 清洗模型的评分输出 —— 拦住所有「静默错误」。
///
/// - JSON 缺少可用 score 且非特殊状态 → None（调用方判失败，绝不猜分数）
/// - score 越界 → 夹到 [0, fullScore] 并记警告
/// - score 非 0.5 倍数 → 吸附到 0.5 并记警告
/// - confidence 缺失/非法 → 保守值 0.5，低置信强制 reviewRequested
/// - 算术对账失败 → 降置信、强制复核并记警告
pub fn sanitize_grade_result(raw: &Value, full_score: f64) -> Option<GradeResult> {
    let mut warnings: Vec<String> = Vec::new();
    let obj = raw.as_object()?;

    // 1. 提取试卷四状态（正常/空白/任务完成/错位），否定词优先。
    let state_raw = obj
        .get("paperState")
        .filter(|v| !v.is_null())
        .or_else(|| obj.get("试卷状态").filter(|v| !v.is_null()));
    let paper_state = parse_paper_state(state_raw.unwrap_or(&Value::Null));
    if paper_state == PaperState::TaskFinished {
        warnings.push("检测到平台阅卷已完成指示图".to_string());
    }
    if paper_state == PaperState::Mismatched {
        warnings.push("检测到疑似错位答卷或答非所问，强制置入复核队列".to_string());
    }

    let is_special_state = matches!(
        paper_state,
        PaperState::Blank | PaperState::TaskFinished | PaperState::Mismatched
    );
    let raw_score = obj
        .get("score")
        .and_then(|v| parse_strict_score(v, Some(full_score)));
    if raw_score.is_none() && !is_special_state {
        return None;
    }

    let mut score = raw_score.unwrap_or(0.0);
    if is_special_state {
        score = 0.0;
    }

    if score < 0.0 {
        warnings.push(format!(
            "模型给出负分 {}，已夹到 0",
            js_num_to_string(score)
        ));
        score = 0.0;
    }
    if score > full_score {
        warnings.push(format!(
            "模型给出 {} 分，超过满分 {}，已夹到满分",
            js_num_to_string(score),
            js_num_to_string(full_score)
        ));
        score = full_score;
    }

    let snapped = snap_to_granularity(score, 0.5);
    if (snapped - score).abs() > 1e-9 {
        warnings.push(format!(
            "分数 {} 非 0.5 的整数倍，已吸附为 {}",
            js_num_to_string(score),
            js_num_to_string(snapped)
        ));
        score = snapped;
    }

    let mut confidence = match as_number(obj.get("confidence")) {
        Some(c) => c,
        None => {
            warnings.push("模型未返回 confidence，按保守值 0.5 处理并强制复核".to_string());
            0.5
        }
    };
    if confidence > 1.0 {
        if confidence <= 100.0 {
            warnings.push(format!(
                "confidence={} 疑似百分制，已归一化为 {:.2}",
                js_num_to_string(confidence),
                confidence / 100.0
            ));
            confidence /= 100.0;
        } else {
            warnings.push(format!(
                "confidence={} 超出 [0,1]，按保守值 0.5 处理",
                js_num_to_string(confidence)
            ));
            confidence = 0.5;
        }
    }
    if confidence < 0.0 {
        warnings.push(format!(
            "confidence={} 为负，按保守值 0 处理",
            js_num_to_string(confidence)
        ));
        confidence = 0.0;
    }

    let mut review_requested = obj.get("reviewRequested") == Some(&Value::Bool(true));
    match paper_state {
        PaperState::Mismatched => {
            confidence = confidence.min(0.3);
            review_requested = true;
        }
        PaperState::TaskFinished => {
            review_requested = false;
        }
        PaperState::Blank => {
            if confidence < 0.85 {
                review_requested = true;
                warnings.push(format!(
                    "空白卷但 confidence={:.2} < 0.85，保留人工复核（防误判空白直接 0 分）",
                    confidence
                ));
            } else {
                review_requested = false;
            }
        }
        PaperState::Normal => {}
    }

    // 2. 四则运算对账（sizhejisuan）。
    let sub_scores: Option<Vec<f64>> = match obj.get("subScores") {
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .map(|v| parse_strict_score(v, Some(full_score)).unwrap_or(0.0))
                .collect(),
        ),
        _ => None,
    };
    let math_expression = {
        let chosen = if is_js_truthy(obj.get("mathExpression")) {
            obj.get("mathExpression")
        } else {
            obj.get("分数计算")
        };
        as_string(chosen)
    };
    let math_integrity = verify_math_integrity(
        score,
        sub_scores.as_deref(),
        if math_expression.is_empty() {
            None
        } else {
            Some(math_expression.as_str())
        },
    );

    if !math_integrity.ok && paper_state == PaperState::Normal {
        if let Some(reason) = &math_integrity.reason {
            warnings.push(format!("[算术对账] {}", reason));
        }
        confidence = confidence.min(0.6);
        review_requested = true;
    }

    if confidence < LOW_CONFIDENCE_THRESHOLD
        && !review_requested
        && paper_state != PaperState::TaskFinished
        && paper_state != PaperState::Blank
    {
        warnings.push(format!(
            "confidence={:.3} 低于阈值 0.75，已强制置 reviewRequested=true",
            confidence
        ));
        review_requested = true;
    }

    let mut comment = as_string(obj.get("comment"));
    if comment.is_empty() {
        comment = match paper_state {
            PaperState::Blank => "学生未作答（空白卷）".to_string(),
            PaperState::Mismatched => "答非所问/疑似错位答卷".to_string(),
            _ => String::new(),
        };
    }

    Some(GradeResult {
        score,
        comment,
        hit_points: as_string_array(obj.get("hitPoints")),
        missed_points: as_string_array(obj.get("missedPoints")),
        confidence,
        review_requested,
        warnings,
        paper_state: Some(paper_state),
        sub_scores,
        math_expression: if math_expression.is_empty() {
            None
        } else {
            Some(math_expression)
        },
        math_integrity: Some(math_integrity),
        prompt_version: PROMPT_VERSION.to_string(),
        prompt_hash: prompt_set_hash().to_string(),
        ..Default::default()
    })
}

/* ============================================================ 底层调用 */

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CallOptions {
    pub json: bool,
    /// 覆盖本次请求的超时；None 时使用 cfg.timeout_ms（<=0 则 60000）。
    pub timeout_ms: Option<u64>,
    /// 网络类失败与空响应的重试次数（4xx 不重试）；None 默认 2。
    pub retries: Option<u32>,
    /// 覆盖本次请求的采样温度（多次运行分歧度需要每次不同温度）。
    pub temperature: Option<f64>,
}

fn empty_failure(model: &str, error_code: &str, raw_snippet: String) -> AICallResult {
    AICallResult {
        ok: false,
        text: String::new(),
        usage: TokenUsage::default(),
        diag: AICallDiag {
            model: model.to_string(),
            error_code: Some(error_code.to_string()),
            raw_snippet: Some(raw_snippet),
            ..Default::default()
        },
        grade: None,
        data: None,
    }
}

fn safe_json(text: &str) -> Value {
    serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::Object(Map::new()))
}

/// 发一次 chat completion 请求。
///
/// 不在 HTTP 层抛异常——所有失败都编码进 [`AICallResult`]：
/// 2xx 成功抽取正文（含 reasoning 回退）；非 2xx 返回 `HTTP_<status>`（4xx 不重试）；
/// 空正文返回 `EMPTY_CONTENT` 并重试；超时 `TIMEOUT`、网络错误 `NETWORK_ERROR`。
/// 含图 + 非视觉模型在发请求前返回 `VISION_UNSUPPORTED`；缺 API Key 返回 `NO_API_KEY`。
pub async fn call_ai(cfg: &AIConfig, messages: &[ChatMessage], opts: CallOptions) -> AICallResult {
    let timeout_ms = opts.timeout_ms.unwrap_or(if cfg.timeout_ms > 0 {
        cfg.timeout_ms
    } else {
        60_000
    });
    let retries = opts.retries.unwrap_or(2);

    let has_image = messages
        .iter()
        .any(|m| m.images.as_ref().map(|v| !v.is_empty()).unwrap_or(false));
    if has_image && !model_supports_vision(&cfg.model) {
        return empty_failure(
            &cfg.model,
            "VISION_UNSUPPORTED",
            format!(
                "模型 {} 不在视觉模型白名单内，无法处理图片输入。请在设置中改用支持视觉的模型。",
                cfg.model
            ),
        );
    }

    if cfg.api_key.trim().is_empty() {
        return empty_failure(&cfg.model, "NO_API_KEY", "未填写 API Key。".to_string());
    }

    let body = build_request_body(
        cfg,
        messages,
        BuildBodyOptions {
            json: opts.json,
            temperature: opts.temperature,
        },
    );
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let body_str = body.to_string();

    let client = match reqwest::Client::builder().build() {
        Ok(c) => c,
        Err(err) => {
            return empty_failure(
                &cfg.model,
                "NETWORK_ERROR",
                format!("网络请求失败：{}。已重试 0 次。", err),
            );
        }
    };

    let mut last: Option<AICallResult> = None;

    for attempt in 0..=retries {
        let request = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", cfg.api_key),
            )
            .body(body_str.clone());

        let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms), async move {
            let response = request.send().await?;
            let status = response.status();
            let raw_text = response.text().await?;
            Ok::<(reqwest::StatusCode, String), reqwest::Error>((status, raw_text))
        })
        .await;

        let (status, raw_text) = match outcome {
            Err(_elapsed) => {
                last = Some(AICallResult {
                    ok: false,
                    text: String::new(),
                    usage: TokenUsage::default(),
                    diag: AICallDiag {
                        model: cfg.model.clone(),
                        error_code: Some("TIMEOUT".to_string()),
                        raw_snippet: Some(format!(
                            "请求超时（{} ms）。已重试 {} 次。",
                            timeout_ms, attempt
                        )),
                        ..Default::default()
                    },
                    grade: None,
                    data: None,
                });
                continue;
            }
            Ok(Err(err)) => {
                last = Some(AICallResult {
                    ok: false,
                    text: String::new(),
                    usage: TokenUsage::default(),
                    diag: AICallDiag {
                        model: cfg.model.clone(),
                        error_code: Some("NETWORK_ERROR".to_string()),
                        raw_snippet: Some(format!(
                            "网络请求失败：{}。已重试 {} 次。",
                            err, attempt
                        )),
                        ..Default::default()
                    },
                    grade: None,
                    data: None,
                });
                continue;
            }
            Ok(Ok((status, raw_text))) => (status, raw_text),
        };

        let http_status = status.as_u16();

        if !status.is_success() {
            let parsed = safe_json(&raw_text);
            let err_msg = parsed
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .filter(|s| !s.is_empty());
            let snippet = match err_msg {
                Some(msg) => msg.to_string(),
                None => slice_chars(&raw_text, 400),
            };
            let result = AICallResult {
                ok: false,
                text: String::new(),
                usage: TokenUsage::default(),
                diag: AICallDiag {
                    model: cfg.model.clone(),
                    http_status: Some(http_status),
                    error_code: Some(format!("HTTP_{}", http_status)),
                    raw_snippet: Some(snippet),
                    ..Default::default()
                },
                grade: None,
                data: None,
            };
            last = Some(result);
            // 4xx 是配置/权限问题，重试无意义。
            if (400..500).contains(&http_status) {
                return last.unwrap();
            }
            continue;
        }

        let json = safe_json(&raw_text);
        let extracted = extract_content(&json);

        if extracted.text.is_empty() {
            last = Some(AICallResult {
                ok: false,
                text: String::new(),
                usage: extract_usage(&json),
                diag: AICallDiag {
                    model: cfg.model.clone(),
                    http_status: Some(http_status),
                    finish_reason: extracted.finish_reason.clone(),
                    error_code: Some("EMPTY_CONTENT".to_string()),
                    raw_snippet: Some(diagnose_empty(&extracted, Some(http_status))),
                    thinking_disabled: Some(cfg.disable_thinking),
                    ..Default::default()
                },
                grade: None,
                data: None,
            });
            // 空响应值得重试。
            continue;
        }

        let raw_snippet = if extracted.used_reasoning_fallback {
            Some("正文为空，已回退读取思考字段（reasoning_content）。".to_string())
        } else {
            None
        };

        return AICallResult {
            ok: true,
            text: extracted.text,
            usage: extract_usage(&json),
            diag: AICallDiag {
                model: cfg.model.clone(),
                http_status: Some(http_status),
                finish_reason: extracted.finish_reason,
                used_reasoning_fallback: Some(extracted.used_reasoning_fallback),
                thinking_disabled: Some(cfg.disable_thinking),
                raw_snippet,
                ..Default::default()
            },
            grade: None,
            data: None,
        };
    }

    last.unwrap_or_else(|| empty_failure(&cfg.model, "UNKNOWN", "未发起任何请求。".to_string()))
}

/* ============================================================ 业务封装 */

async fn grade_question_with_temperature(
    cfg: &AIConfig,
    question: &AutoGradeQuestion,
    answer_text: &str,
    images: &[ImagePart],
    temperature: Option<f64>,
) -> AICallResult {
    let input = GradePromptInput {
        question_text: question.stem.clone(),
        full_score: question.full_score,
        reference_answer: question.reference_answer.clone(),
        scoring_points: question.scoring_points.clone(),
        answer_text: answer_text.to_string(),
        subject: question.subject.clone(),
    };
    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: GRADING_SYSTEM.to_string(),
            images: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: build_grade_prompt(&input),
            images: if images.is_empty() {
                None
            } else {
                Some(images.to_vec())
            },
        },
    ];

    let call = call_ai(
        cfg,
        &messages,
        CallOptions {
            json: true,
            temperature,
            ..Default::default()
        },
    )
    .await;

    if !call.ok {
        return AICallResult {
            ok: false,
            text: call.text,
            usage: call.usage,
            diag: call.diag,
            grade: None,
            data: None,
        };
    }

    let parsed = match parse_json_loose(&call.text) {
        Some(p) => p,
        None => {
            let mut diag = call.diag;
            diag.error_code = Some("BAD_JSON".to_string());
            diag.raw_snippet = Some(format!(
                "模型返回的内容不是合法 JSON，已拒绝记分。原始片段：{}",
                slice_chars(&call.text, 200)
            ));
            return AICallResult {
                ok: false,
                text: call.text,
                usage: call.usage,
                diag,
                grade: None,
                data: None,
            };
        }
    };

    let mut result = match sanitize_grade_result(&parsed.value, question.full_score) {
        Some(r) => r,
        None => {
            let mut diag = call.diag;
            diag.error_code = Some("MISSING_SCORE".to_string());
            diag.raw_snippet = Some(format!(
                "模型 JSON 中缺少可用的 score 字段，已拒绝记分。原始片段：{}",
                slice_chars(&call.text, 200)
            ));
            return AICallResult {
                ok: false,
                text: call.text,
                usage: call.usage,
                diag,
                grade: None,
                data: None,
            };
        }
    };

    if parsed.strategy != "direct" {
        result.warnings.insert(
            0,
            format!("JSON 经 {} 策略提取（模型未输出纯 JSON）", parsed.strategy),
        );
    }

    AICallResult {
        ok: true,
        text: call.text,
        usage: call.usage,
        diag: call.diag,
        grade: Some(result),
        data: None,
    }
}

/// 单题评分：组装提示 → 调用 → 清洗。
///
/// 成功时 `grade: Some(GradeResult)`，`text` 保留模型原始响应；
/// 底层失败/坏 JSON/缺可用 score 时 `ok: false`、`grade: None`，诊断在 `diag`。
pub async fn grade_question(
    cfg: &AIConfig,
    question: &AutoGradeQuestion,
    answer_text: &str,
    images: &[ImagePart],
) -> AICallResult {
    grade_question_with_temperature(cfg, question, answer_text, images, None).await
}

/// 多次运行评分（自一致性）：每次用不同温度 [0, 0.7, 1.0]，循环取用。
///
/// 部分失败不整体失败，只要取得 ≥1 次有效结果就合并；全部失败才 `ok: false`。
/// 合并结果在 `grade`，`data` 附 `{"verdict": {agreement, disagreement, median, usableRuns}}`。
pub async fn grade_multi(
    cfg: &AIConfig,
    question: &AutoGradeQuestion,
    answer_text: &str,
    images: &[ImagePart],
    runs: u32,
) -> AICallResult {
    let runs = runs.max(1);
    let temperatures = [0.0_f64, 0.7, 1.0];

    let mut results: Vec<GradeResult> = Vec::new();
    let mut total_usage = TokenUsage::default();
    let mut failures: Vec<String> = Vec::new();
    let mut last_diag = AICallDiag {
        model: cfg.model.clone(),
        ..Default::default()
    };
    let mut last_text = String::new();

    for i in 0..runs {
        let temperature = temperatures[(i as usize) % temperatures.len()];
        let attempt =
            grade_question_with_temperature(cfg, question, answer_text, images, Some(temperature))
                .await;
        total_usage.add(&attempt.usage);
        last_diag = attempt.diag.clone();
        last_text = attempt.text.clone();
        match attempt.grade {
            Some(grade) => results.push(grade),
            None => {
                let code = last_diag.error_code.as_deref().unwrap_or("未知原因");
                failures.push(format!("第 {} 次运行失败：{}", i + 1, code));
            }
        }
    }

    if results.is_empty() {
        let mut diag = last_diag;
        if diag.error_code.is_none() {
            diag.error_code = Some("ALL_RUNS_FAILED".to_string());
        }
        diag.raw_snippet = Some(failures.join("；"));
        return AICallResult {
            ok: false,
            text: last_text,
            usage: total_usage,
            diag,
            grade: None,
            data: None,
        };
    }

    // 注意：TS judgeEnsemble(results, fullScore, ensCfg) 会用每次运行 confidence 的最小值
    // 参与复核判定。只看分数的 `judge_ensemble(&[f64], _)` 会丢失该信号；按其所有者
    // core-review-ensemble 的确认，这里调用 `judge_ensemble_with_options`（返回同一个
    // EnsembleVerdict），并把本次 runs / 温度表传进去，其余字段取默认值。
    let verdict: EnsembleVerdict = judge_ensemble_with_options(
        &results,
        question.full_score,
        &EnsembleOptions {
            runs: Some(runs as usize),
            temperatures: Some(temperatures.to_vec()),
            disagreement_threshold: None,
        },
    );
    let mut merged = merge_ensemble(&results, &verdict);

    if !failures.is_empty() {
        // 对应 TS `merged.warnings.unshift(...failures)`。
        let mut new_warnings = failures;
        new_warnings.extend(merged.warnings.drain(..));
        merged.warnings = new_warnings;
    }

    if let Some(ensemble) = &merged.ensemble {
        if !ensemble.common_misses.is_empty() {
            merged.warnings.push(format!(
                "各次运行共同未命中的得分点：{}（系统性盲区线索，非随机波动，建议检查该得分点表述或提示词）",
                ensemble.common_misses.join("、")
            ));
        }
        if !ensemble.contradictory_points.is_empty() {
            merged.warnings.push(format!(
                "各次运行判断矛盾的得分点：{}",
                ensemble.contradictory_points.join("、")
            ));
        }
    }

    let disagreement = if verdict.disagreement.is_finite() {
        json!(verdict.disagreement)
    } else {
        Value::Null
    };
    let median = if verdict.median.is_finite() {
        json!(verdict.median)
    } else {
        Value::Null
    };
    let verdict_json = json!({
        "agreement": verdict.agreement.clone(),
        "disagreement": disagreement,
        "median": median,
        "usableRuns": verdict.usable_runs,
    });

    AICallResult {
        ok: true,
        text: last_text,
        usage: total_usage,
        diag: last_diag,
        grade: Some(merged),
        data: Some(json!({ "verdict": verdict_json })),
    }
}

/// 连通性测试：最小请求验证 baseUrl / apiKey / model，不重试、超时封顶 30s。
pub async fn test_connection(cfg: &AIConfig) -> AICallResult {
    let messages = vec![ChatMessage {
        role: "user".to_string(),
        content: build_ping_prompt(),
        images: None,
    }];
    let base_timeout = if cfg.timeout_ms > 0 {
        cfg.timeout_ms
    } else {
        60_000
    };
    call_ai(
        cfg,
        &messages,
        CallOptions {
            json: false,
            retries: Some(0),
            timeout_ms: Some(base_timeout.min(30_000)),
            temperature: None,
        },
    )
    .await
}

/// 试卷解析：原始文本 → 结构化题目 JSON（`data: Some(...)`）。
pub async fn parse_paper(cfg: &AIConfig, raw_text: &str, subject: Option<&str>) -> AICallResult {
    let messages = vec![ChatMessage {
        role: "user".to_string(),
        content: build_parse_paper_prompt(raw_text, subject),
        images: None,
    }];
    let call = call_ai(
        cfg,
        &messages,
        CallOptions {
            json: true,
            ..Default::default()
        },
    )
    .await;
    if !call.ok {
        return AICallResult {
            ok: false,
            text: call.text,
            usage: call.usage,
            diag: call.diag,
            grade: None,
            data: None,
        };
    }

    match parse_json_loose(&call.text) {
        Some(parsed) => AICallResult {
            ok: true,
            text: call.text,
            usage: call.usage,
            diag: call.diag,
            grade: None,
            data: Some(parsed.value),
        },
        None => {
            let mut diag = call.diag;
            diag.error_code = Some("BAD_JSON".to_string());
            diag.raw_snippet = Some(slice_chars(&call.text, 300));
            AICallResult {
                ok: false,
                text: call.text,
                usage: call.usage,
                diag,
                grade: None,
                data: None,
            }
        }
    }
}

/// 答卷识别（视觉）：图片 → 姓名/考号 + 逐题作答 JSON（`data: Some(...)`）。
pub async fn vision_answers(
    cfg: &AIConfig,
    images: &[ImagePart],
    question_count: u32,
) -> AICallResult {
    let messages = vec![ChatMessage {
        role: "user".to_string(),
        content: build_vision_answers_prompt(question_count),
        images: Some(images.to_vec()),
    }];
    let call = call_ai(
        cfg,
        &messages,
        CallOptions {
            json: true,
            ..Default::default()
        },
    )
    .await;
    if !call.ok {
        return AICallResult {
            ok: false,
            text: call.text,
            usage: call.usage,
            diag: call.diag,
            grade: None,
            data: None,
        };
    }

    match parse_json_loose(&call.text) {
        Some(parsed) => AICallResult {
            ok: true,
            text: call.text,
            usage: call.usage,
            diag: call.diag,
            grade: None,
            data: Some(parsed.value),
        },
        None => {
            let mut diag = call.diag;
            diag.error_code = Some("BAD_JSON".to_string());
            diag.raw_snippet = Some(slice_chars(&call.text, 300));
            AICallResult {
                ok: false,
                text: call.text,
                usage: call.usage,
                diag,
                grade: None,
                data: None,
            }
        }
    }
}

/// 截图提取评分细则（Phase B3）；成功时 `data` 为序列化后的 [`ExtractedRubric`]。
pub async fn extract_rubric(
    cfg: &AIConfig,
    image: &ImagePart,
    subject: Option<&str>,
) -> AICallResult {
    let messages = vec![ChatMessage {
        role: "user".to_string(),
        content: build_extract_rubric_prompt(subject),
        images: Some(vec![image.clone()]),
    }];
    let call = call_ai(
        cfg,
        &messages,
        CallOptions {
            json: true,
            ..Default::default()
        },
    )
    .await;
    if !call.ok {
        let mut diag = call.diag;
        if diag.raw_snippet.is_none() {
            diag.raw_snippet = Some("调用失败".to_string());
        }
        return AICallResult {
            ok: false,
            text: call.text,
            usage: call.usage,
            diag,
            grade: None,
            data: None,
        };
    }

    let parsed = match parse_json_loose(&call.text) {
        Some(p) if p.value.is_object() || p.value.is_array() => p,
        _ => {
            let mut diag = call.diag;
            diag.error_code = Some("BAD_JSON".to_string());
            diag.raw_snippet = Some("未能从模型响应解析出结构化 JSON".to_string());
            return AICallResult {
                ok: false,
                text: call.text,
                usage: call.usage,
                diag,
                grade: None,
                data: None,
            };
        }
    };

    let val = &parsed.value;
    let stem = val
        .get("stem")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let question_type = match val.get("questionType").and_then(|v| v.as_str()) {
        Some("choice") => QuestionType::Choice,
        Some("judge") => QuestionType::Judge,
        Some("fill") => QuestionType::Fill,
        Some("short") => QuestionType::Short,
        Some("calc") => QuestionType::Calc,
        Some("essay") => QuestionType::Essay,
        _ => QuestionType::Short,
    };
    let full_score = match val.get("fullScore").and_then(|v| v.as_f64()) {
        Some(n) if n > 0.0 => n,
        _ => 10.0,
    };
    let reference_answer = val
        .get("referenceAnswer")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let scoring_points = match val.get("scoringPoints").and_then(|v| v.as_array()) {
        Some(arr) => arr
            .iter()
            .map(|pt| js_string(pt).trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        None => Vec::new(),
    };

    let rubric = ExtractedRubric {
        stem,
        question_type,
        full_score,
        reference_answer,
        scoring_points,
    };
    let data = serde_json::to_value(&rubric).unwrap_or(Value::Null);
    AICallResult {
        ok: true,
        text: call.text,
        usage: call.usage,
        diag: call.diag,
        grade: None,
        data: Some(data),
    }
}

/// 生成审计用的运行 id（对应 TS `newRunId`）。
pub fn new_run_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 细则结构化扩充优化器（借鉴木鱼 youhua_prompt）。
/// 成功时 `data` 为序列化后的 [`OptimizedCriteriaResult`]。
pub async fn optimize_criteria(
    cfg: &AIConfig,
    raw_criteria: &str,
    subject: Option<&str>,
    full_score: Option<f64>,
) -> AICallResult {
    if raw_criteria.trim().is_empty() {
        return empty_failure(
            &cfg.model,
            "EMPTY_CRITERIA",
            "原始评分细则不能为空".to_string(),
        );
    }

    let prompt = build_optimize_criteria_prompt(raw_criteria, subject, full_score);
    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content:
                "你是一位精通国家命题与中高考阅卷标准的资深学科专家，擅长将简要答案拆解为评分细则。"
                    .to_string(),
            images: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: prompt,
            images: None,
        },
    ];
    let call_res = call_ai(
        cfg,
        &messages,
        CallOptions {
            temperature: Some(0.2),
            ..Default::default()
        },
    )
    .await;

    if !call_res.ok {
        let mut diag = call_res.diag;
        if diag
            .raw_snippet
            .as_deref()
            .map(|s| s.is_empty())
            .unwrap_or(true)
        {
            diag.raw_snippet = Some("调用大模型扩充细则失败".to_string());
        }
        return AICallResult {
            ok: false,
            text: call_res.text,
            usage: call_res.usage,
            diag,
            grade: None,
            data: None,
        };
    }

    let parsed = match parse_json_loose(&call_res.text) {
        Some(p) if p.value.is_object() || p.value.is_array() => p,
        _ => {
            let mut diag = call_res.diag;
            diag.error_code = Some("BAD_JSON".to_string());
            diag.raw_snippet = Some(format!(
                "模型返回内容无法解析为细则 JSON: {}",
                slice_chars(&call_res.text, 100)
            ));
            return AICallResult {
                ok: false,
                text: call_res.text,
                usage: call_res.usage,
                diag,
                grade: None,
                data: None,
            };
        }
    };

    let val = &parsed.value;
    let mut scoring_points = as_string_array(val.get("scoringPoints"));
    if scoring_points.is_empty() {
        scoring_points = vec![raw_criteria.trim().to_string()];
    }
    let supplementary_correct = as_string_array(val.get("supplementaryCorrect"));
    let supplementary_incorrect = as_string_array(val.get("supplementaryIncorrect"));
    let raw_text = call_res.text.clone();

    let result = OptimizedCriteriaResult {
        scoring_points,
        supplementary_correct,
        supplementary_incorrect,
        raw_text,
    };
    let data = serde_json::to_value(&result).unwrap_or(Value::Null);
    AICallResult {
        ok: true,
        text: call_res.text,
        usage: call_res.usage,
        diag: call_res.diag,
        grade: None,
        data: Some(data),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /* ---------------------------------------------------------- 测试助手 */

    fn base_cfg() -> AIConfig {
        AIConfig {
            provider: ProviderId::Deepseek,
            base_url: "https://api.example.com/v1".to_string(),
            api_key: "sk-test".to_string(),
            model: "deepseek-chat".to_string(),
            disable_thinking: true,
            max_tokens: 8000,
            temperature: 0.1,
            timeout_ms: 5000,
        }
    }

    fn http_cfg(base_url: &str, model: &str, provider: ProviderId) -> AIConfig {
        let mut c = base_cfg();
        c.base_url = base_url.to_string();
        c.model = model.to_string();
        c.provider = provider;
        c.timeout_ms = 5000;
        c
    }

    fn user_msg(content: &str) -> ChatMessage {
        ChatMessage {
            role: "user".to_string(),
            content: content.to_string(),
            images: None,
        }
    }

    fn sample_question() -> AutoGradeQuestion {
        AutoGradeQuestion {
            stem: "求 4 秒末速度".to_string(),
            full_score: 6.0,
            reference_answer: "v = 2 + 1.5×4 = 8 m/s".to_string(),
            scoring_points: vec![
                "列方程 2 分".to_string(),
                "求解正确 3 分".to_string(),
                "带单位 1 分".to_string(),
            ],
            subject: None,
        }
    }

    fn completion(payload: Value, usage: Value) -> String {
        json!({
            "id": "x",
            "choices": [{ "index": 0, "message": payload, "finish_reason": "stop" }],
            "usage": usage
        })
        .to_string()
    }

    fn completion_default(payload: Value) -> String {
        completion(
            payload,
            json!({ "prompt_tokens": 100, "completion_tokens": 50, "total_tokens": 150 }),
        )
    }

    pub(crate) async fn mock_grades(messages: Vec<Value>) -> (AIConfig, impl Drop) {
        let responses = messages.into_iter().map(|v| (200, completion_default(json!({"content":v.to_string()})))).collect();
        let server = MockServer::start(responses).await;
        (http_cfg(&server.base_url, "gpt-4o", ProviderId::Custom), server)
    }

    struct MockServer {
        base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    impl MockServer {
        async fn start(responses: Vec<(u16, String)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let requests_clone = Arc::clone(&requests);
            let handle = tokio::spawn(async move {
                let mut index: usize = 0;
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let body = read_http_request(&mut socket).await;
                    requests_clone.lock().unwrap().push(body);
                    let (status, resp_body) = responses
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| (500, "extra request".to_string()));
                    index += 1;
                    let reason = match status {
                        200 => "OK",
                        400 => "Bad Request",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        429 => "Too Many Requests",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let response = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        reason,
                        resp_body.as_bytes().len(),
                        resp_body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            });
            Self {
                base_url: format!("http://{}/v1", addr),
                requests,
                handle,
            }
        }
    }

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut buf: Vec<u8> = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut header_end: Option<usize> = None;
        while header_end.is_none() {
            let n = match socket.read(&mut tmp).await {
                Ok(n) => n,
                Err(_) => return String::new(),
            };
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == &b"\r\n\r\n"[..]) {
                header_end = Some(pos + 4);
            }
        }
        let Some(end) = header_end else {
            return String::new();
        };
        let headers = String::from_utf8_lossy(&buf[..end]).to_lowercase();
        let content_length: usize = headers
            .lines()
            .find_map(|line| {
                line.strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while buf.len() < end + content_length {
            let n = match socket.read(&mut tmp).await {
                Ok(n) => n,
                Err(_) => break,
            };
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body_end = (end + content_length).min(buf.len());
        String::from_utf8_lossy(&buf[end..body_end]).to_string()
    }

    fn request_json(server: &MockServer, index: usize) -> Value {
        let reqs = server.requests.lock().unwrap();
        serde_json::from_str(&reqs[index]).unwrap()
    }

    /* ------------------------------------------------ 提示词模板（纯函数） */

    #[test]
    fn prompt_hash_and_stamp_match_typescript_oracle() {
        assert_eq!(prompt_set_hash(), "142cef9855269b00");
        assert_eq!(prompt_set_hash().len(), 16);
        assert_eq!(prompt_set_hash(), prompt_set_hash());
        assert_eq!(PROMPT_VERSION, "2.0.0");
        assert_eq!(LOW_CONFIDENCE_THRESHOLD, 0.75);
        let s = prompt_stamp();
        assert_eq!(s.version, PROMPT_VERSION);
        assert_eq!(s.hash, prompt_set_hash());
        assert_eq!(s.low_confidence_threshold, 0.75);
    }

    #[test]
    fn grade_prompt_contains_all_key_elements() {
        let p = build_grade_prompt(&GradePromptInput {
            question_text: "题干X".to_string(),
            full_score: 6.0,
            reference_answer: "答案Y".to_string(),
            scoring_points: vec!["要点1".to_string(), "要点2".to_string()],
            answer_text: "学生Z".to_string(),
            subject: Some("数学".to_string()),
        });
        for s in [
            "题干X",
            "6 分",
            "答案Y",
            "要点1",
            "要点2",
            "学生Z",
            "数学",
            "confidence",
            "reviewRequested",
            "  1. 要点1",
            "  2. 要点2",
        ] {
            assert!(p.contains(s), "缺少 {}", s);
        }
        assert!(GRADING_SYSTEM.contains("评分要点"));
        assert!(GRADING_SYSTEM.contains("reviewRequested"));
    }

    #[test]
    fn grade_prompt_without_points_and_answers_has_placeholders() {
        let p = build_grade_prompt(&GradePromptInput {
            question_text: "x".to_string(),
            full_score: 6.0,
            reference_answer: "y".to_string(),
            scoring_points: vec![],
            answer_text: String::new(),
            subject: None,
        });
        assert!(p.contains("未提供评分要点"));
        assert!(p.contains("说明你拆出了哪几点"));
        assert!(p.contains("学生未作答"));
        assert!(!p.contains("学科："));
    }

    #[test]
    fn grade_prompt_missing_reference_has_placeholder() {
        let p = build_grade_prompt(&GradePromptInput {
            question_text: "x".to_string(),
            full_score: 6.0,
            reference_answer: String::new(),
            scoring_points: vec!["a".to_string()],
            answer_text: "z".to_string(),
            subject: Some(String::new()),
        });
        assert!(p.contains("（未提供，请依据评分要点判定）"));
        assert!(!p.contains("学科："));
    }

    #[test]
    fn parse_paper_prompt_requires_fidelity_and_no_fabrication() {
        let p = build_parse_paper_prompt("试卷原文", Some("数学"));
        assert!(p.contains("保真录入"));
        assert!(p.contains("不要自己编造"));
        assert!(p.contains("试卷原文"));
        assert!(p.contains("已知学科：数学\n"));
        let p2 = build_parse_paper_prompt("原文2", None);
        assert!(!p2.contains("已知学科："));
        let p3 = build_parse_paper_prompt("原文3", Some(""));
        assert!(!p3.contains("已知学科："));
    }

    #[test]
    fn vision_prompt_full_coverage_and_no_guessing() {
        let p = build_vision_answers_prompt(20);
        assert!(p.contains("1 到 20 题"));
        assert!(p.contains("不要凭上下文编造"));
        assert!(p.contains('□'));
        assert!(p.contains("不要猜测"));
    }

    #[test]
    fn extract_rubric_and_optimize_prompts() {
        let p = build_extract_rubric_prompt(Some("数学"));
        assert!(p.contains("已知学科：数学\n"));
        assert!(p.contains(EXTRACT_RUBRIC_SCHEMA));
        assert!(!build_extract_rubric_prompt(None).contains("已知学科："));

        let o = build_optimize_criteria_prompt("粗略说明", Some("物理"), Some(12.0));
        assert!(o.contains("学科：物理\n"));
        assert!(o.contains("满分：12 分\n"));
        assert!(o.contains("【教师原始评分说明/参考答案】\n粗略说明"));
        assert!(o.contains(OPTIMIZE_CRITERIA_SCHEMA));
        let o2 = build_optimize_criteria_prompt("粗略说明", None, Some(0.0));
        assert!(!o2.contains("学科："));
        assert!(!o2.contains("满分："));
        assert!(!build_optimize_criteria_prompt("粗略说明", Some(""), None).contains("学科："));
    }

    #[test]
    fn ping_prompt_is_minimal() {
        assert_eq!(
            build_ping_prompt(),
            "这是一次连通性测试。请只回复两个字：可用。不要添加任何其他内容。"
        );
    }

    /* ---------------------------------------------- 兼容层（纯函数/请求体） */

    #[test]
    fn vision_whitelist_allows_deepseek_flash_and_blocks_chat() {
        assert!(model_supports_vision("deepseek-flash"));
        assert!(model_supports_vision("deepseek-v4.1-flash-1214"));
        assert!(model_supports_vision("GPT-4O"));
        assert!(!model_supports_vision("deepseek-chat"));
        assert!(!model_supports_vision(""));
    }

    #[test]
    fn thinking_disable_only_for_known_providers_or_models() {
        let mut c = base_cfg();
        assert!(should_disable_thinking(&c));
        c.disable_thinking = false;
        assert!(!should_disable_thinking(&c));

        let mut custom = base_cfg();
        custom.provider = ProviderId::Custom;
        custom.model = "qwen2.5:7b".to_string();
        custom.disable_thinking = true;
        assert!(!should_disable_thinking(&custom));

        custom.model = "deepseek-v4".to_string();
        assert!(should_disable_thinking(&custom));
        custom.model = "模型v4".to_string();
        assert!(should_disable_thinking(&custom));
        custom.model = "some-r1-distill".to_string();
        assert!(should_disable_thinking(&custom));
        custom.model = "o1-mini".to_string();
        assert!(should_disable_thinking(&custom));
    }

    #[test]
    fn request_body_deepseek_disables_thinking_and_sets_defaults() {
        let cfg = base_cfg();
        let body = build_request_body(&cfg, &[user_msg("x")], BuildBodyOptions::default());
        assert_eq!(body["model"], json!("deepseek-chat"));
        assert_eq!(body["max_tokens"], json!(8000));
        assert_eq!(body["temperature"], json!(0.1));
        assert_eq!(body["thinking"], json!({ "type": "disabled" }));
        assert_eq!(body["enable_thinking"], json!(false));
        assert_eq!(
            body["chat_template_kwargs"],
            json!({ "enable_thinking": false, "thinking": false })
        );
        assert!(body.get("response_format").is_none());
        assert_eq!(
            body["messages"],
            json!([{ "role": "user", "content": "x" }])
        );
    }

    #[test]
    fn request_body_official_deepseek_endpoint_omits_chat_template_kwargs() {
        let mut cfg = base_cfg();
        cfg.base_url = "https://api.deepseek.com/v1".to_string();
        let body = build_request_body(&cfg, &[user_msg("x")], BuildBodyOptions::default());
        assert_eq!(body["thinking"], json!({ "type": "disabled" }));
        assert!(body.get("chat_template_kwargs").is_none());

        cfg.base_url = "https://API.DEEPSEEK.COM/v1".to_string();
        let body2 = build_request_body(&cfg, &[user_msg("x")], BuildBodyOptions::default());
        assert!(body2.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn request_body_custom_provider_does_not_add_thinking_fields() {
        let mut cfg = base_cfg();
        cfg.provider = ProviderId::Custom;
        cfg.model = "qwen2.5:7b".to_string();
        cfg.disable_thinking = true;
        let body = build_request_body(&cfg, &[user_msg("x")], BuildBodyOptions::default());
        assert!(body.get("thinking").is_none());
        assert!(body.get("enable_thinking").is_none());
        assert!(body.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn request_body_multimodal_messages_become_image_url_array() {
        let mut cfg = base_cfg();
        cfg.provider = ProviderId::Openai;
        cfg.model = "gpt-4o".to_string();
        let msg = ChatMessage {
            role: "user".to_string(),
            content: "看图".to_string(),
            images: Some(vec![ImagePart {
                data: "AAAA".to_string(),
                mime: "image/png".to_string(),
            }]),
        };
        let body = build_request_body(&cfg, &[msg], BuildBodyOptions::default());
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content[0], json!({ "type": "text", "text": "看图" }));
        assert_eq!(
            content[1],
            json!({
                "type": "image_url",
                "image_url": { "url": "data:image/png;base64,AAAA" }
            })
        );
        assert!(body.get("thinking").is_none());
        let text = body.to_string();
        assert!(text.contains("data:image/png;base64,AAAA"));
    }

    #[test]
    fn request_body_keeps_data_url_and_options() {
        let cfg = base_cfg();
        let msg = ChatMessage {
            role: "user".to_string(),
            content: "看图".to_string(),
            images: Some(vec![ImagePart {
                data: "data:image/jpeg;base64,BBBB".to_string(),
                mime: "image/png".to_string(),
            }]),
        };
        let body = build_request_body(
            &cfg,
            &[msg],
            BuildBodyOptions {
                json: true,
                temperature: Some(0.7),
            },
        );
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["url"],
            json!("data:image/jpeg;base64,BBBB")
        );
        assert_eq!(body["temperature"], json!(0.7));
        assert_eq!(body["response_format"], json!({ "type": "json_object" }));
    }

    #[test]
    fn request_body_max_tokens_falls_back_to_8000_when_unset() {
        let mut cfg = base_cfg();
        cfg.max_tokens = 0;
        let body = build_request_body(&cfg, &[user_msg("x")], BuildBodyOptions::default());
        assert_eq!(body["max_tokens"], json!(8000));
    }

    #[test]
    fn extract_content_string_and_array_and_reasoning_fallback() {
        let r = extract_content(&json!({ "choices": [{ "message": { "content": " 可用 " } }] }));
        assert_eq!(r.text, "可用");
        assert!(!r.used_reasoning_fallback);
        assert!(!r.degenerate);

        let r2 = extract_content(&json!({
            "choices": [{ "message": { "content": [{ "text": "a" }, { "text": "b" }] } }]
        }));
        assert_eq!(r2.text, "ab");

        let r3 = extract_content(&json!({
            "choices": [{ "message": { "content": "", "reasoning_content": "思考后的结论：6 分" }, "finish_reason": "stop" }]
        }));
        assert_eq!(r3.text, "思考后的结论：6 分");
        assert!(r3.used_reasoning_fallback);
        assert_eq!(r3.finish_reason.as_deref(), Some("stop"));

        for key in ["reasoning", "thinking", "thought"] {
            let mut message = Map::new();
            message.insert("content".to_string(), json!(""));
            message.insert(key.to_string(), json!("回退内容"));
            let r4 =
                extract_content(&json!({ "choices": [{ "message": Value::Object(message) }] }));
            assert_eq!(r4.text, "回退内容");
            assert!(r4.used_reasoning_fallback);
        }

        let r5 = extract_content(&json!({ "choices": [{ "text": "补全文本" }] }));
        assert_eq!(r5.text, "补全文本");
        assert!(!r5.used_reasoning_fallback);

        let r6 = extract_content(&json!({}));
        assert!(r6.degenerate);
        assert_eq!(r6.text, "");
        assert!(r6.finish_reason.is_none());

        let r7 = extract_content(
            &json!({ "choices": [{ "message": { "content": "" }, "finish_reason": "length" }] }),
        );
        assert!(r7.degenerate);
        assert_eq!(r7.finish_reason.as_deref(), Some("length"));
    }

    #[test]
    fn diagnose_empty_messages_cover_all_cases() {
        let length = ExtractResult {
            text: String::new(),
            used_reasoning_fallback: false,
            finish_reason: Some("length".to_string()),
            degenerate: true,
        };
        let msg = diagnose_empty(&length, Some(200));
        assert!(msg.contains("max_tokens"));
        assert!(msg.contains("思考"));

        let filtered = ExtractResult {
            finish_reason: Some("content_filter".to_string()),
            ..length.clone()
        };
        assert!(diagnose_empty(&filtered, Some(200)).contains("内容安全策略"));

        assert!(diagnose_empty(&length_with(None), Some(401)).contains("API Key 无效"));
        assert!(diagnose_empty(&length_with(None), Some(403)).contains("无权访问"));
        assert!(diagnose_empty(&length_with(None), Some(429)).contains("限流或余额不足"));
        assert!(diagnose_empty(&length_with(None), Some(502)).contains("服务商侧错误（HTTP 502）"));
        assert!(diagnose_empty(&length_with(None), Some(200)).contains("finish_reason=unknown"));
        let stopped = length_with(Some("stop"));
        assert!(diagnose_empty(&stopped, Some(200)).contains("finish_reason=stop"));
    }

    fn length_with(finish_reason: Option<&str>) -> ExtractResult {
        ExtractResult {
            text: String::new(),
            used_reasoning_fallback: false,
            finish_reason: finish_reason.map(|s| s.to_string()),
            degenerate: true,
        }
    }

    #[test]
    fn extract_usage_handles_provider_aliases_and_missing_fields() {
        let u = extract_usage(&json!({
            "usage": { "prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12 }
        }));
        assert_eq!(u.prompt, 10);
        assert_eq!(u.completion, 2);
        assert_eq!(u.total, 12);
        assert_eq!(u.cost_cny, 0.0);

        let u2 = extract_usage(&json!({
            "usage": { "input_tokens": 7, "output_tokens": 3 }
        }));
        assert_eq!(u2.prompt, 7);
        assert_eq!(u2.completion, 3);
        assert_eq!(u2.total, 10);

        let u3 = extract_usage(&json!({}));
        assert_eq!(u3.prompt, 0);
        assert_eq!(u3.completion, 0);
        assert_eq!(u3.total, 0);

        let u4 = extract_usage(&json!({ "usage": { "prompt_tokens": "10", "total_tokens": 0 } }));
        assert_eq!(u4.prompt, 0);
        assert_eq!(u4.total, 0);
    }

    #[test]
    fn objective_answer_normalization_and_comparison() {
        assert_eq!(normalize_answer(" Ａ， B "), "AB");
        assert_eq!(normalize_answer("正确"), "T");
        assert_eq!(normalize_answer("对"), "T");
        assert_eq!(normalize_answer("true"), "T");
        assert_eq!(normalize_answer("×"), "F");
        assert_eq!(normalize_answer("错误"), "F");
        assert_eq!(normalize_answer("false"), "F");
        assert_eq!(normalize_answer("a,c,b"), "ACB");
        assert_eq!(normalize_answer(""), "");

        assert!(compare_objective(" A,B ", "A,B"));
        assert!(!compare_objective("B,A", "A,B"));
        assert!(compare_objective_loose("B,A", "A,B"));
        assert!(compare_objective_loose("A,B", "A,B"));
        assert!(!compare_objective_loose("AB", "ABC"));
        assert!(!compare_objective_loose("12", "21"));
    }

    #[test]
    fn student_header_extraction_handles_labeled_and_bare_lines() {
        let h = parse_student_header("姓名：张三\n考号：2024001\n第一题：略");
        assert_eq!(h.name, "张三");
        assert_eq!(h.exam_no, "2024001");
        assert_eq!(h.rest, "第一题：略");

        let h2 = parse_student_header("2024001\n张三\n第一题\n第二题");
        assert_eq!(h2.exam_no, "2024001");
        assert_eq!(h2.name, "张三");
        assert_eq!(h2.rest, "第一题\n第二题");

        let h3 = parse_student_header("第一题：略\n第二题：略");
        assert_eq!(h3.name, "");
        assert_eq!(h3.exam_no, "");
        assert_eq!(h3.rest, "第一题：略\n第二题：略");
    }

    /* ------------------------------------------------- JSON 宽松解析 */

    #[test]
    fn parse_json_loose_handles_three_dirty_shapes() {
        let direct = parse_json_loose("{\"score\":5}").unwrap();
        assert_eq!(direct.value, json!({ "score": 5 }));
        assert_eq!(direct.strategy, "direct");

        let fenced = parse_json_loose("```json\n{\"score\":5}\n```").unwrap();
        assert_eq!(fenced.value, json!({ "score": 5 }));
        assert_eq!(fenced.strategy, "fenced");

        let fenced_plain = parse_json_loose("```\n{\"score\":5}\n```").unwrap();
        assert_eq!(fenced_plain.strategy, "fenced");

        let bracketed =
            parse_json_loose("好的，以下是评分结果：\n{\"score\":5}\n以上就是我的判断。").unwrap();
        assert_eq!(bracketed.value, json!({ "score": 5 }));
        assert_eq!(bracketed.strategy, "bracketed");

        let nested = parse_json_loose("结果：{\"score\":5,\"nested\":{\"a\":[1,2]}} 完毕").unwrap();
        assert_eq!(
            nested.value,
            json!({ "score": 5, "nested": { "a": [1, 2] } })
        );
        assert_eq!(nested.strategy, "bracketed");
    }

    #[test]
    fn parse_json_loose_refuses_non_json_and_empty_input() {
        assert!(parse_json_loose("我觉得这道题应该给 5 分吧").is_none());
        assert!(parse_json_loose("").is_none());
        assert!(parse_json_loose("   ").is_none());
        assert!(parse_json_loose("{坏掉的").is_none());
    }

    /* ------------------------------------------- 分数清洗（核心防线） */

    #[test]
    fn sanitize_normal_input_passes_through_with_prompt_stamp() {
        let r = sanitize_grade_result(
            &json!({
                "score": 5, "comment": "步骤完整", "hitPoints": ["列方程"],
                "missedPoints": ["单位"], "confidence": 0.95, "reviewRequested": false
            }),
            6.0,
        )
        .unwrap();
        assert_eq!(r.score, 5.0);
        assert_eq!(r.confidence, 0.95);
        assert!(!r.review_requested);
        assert!(r.warnings.is_empty());
        assert_eq!(r.comment, "步骤完整");
        assert_eq!(r.hit_points, vec!["列方程"]);
        assert_eq!(r.missed_points, vec!["单位"]);
        assert_eq!(r.paper_state, Some(PaperState::Normal));
        assert_eq!(r.prompt_version, PROMPT_VERSION);
        assert_eq!(r.prompt_hash, prompt_set_hash());
        assert!(r.math_integrity.as_ref().unwrap().ok);
    }

    #[test]
    fn sanitize_missing_or_non_numeric_score_returns_none() {
        assert!(sanitize_grade_result(&json!({ "comment": "写得不错" }), 6.0).is_none());
        assert!(sanitize_grade_result(&json!({ "score": "abc" }), 6.0).is_none());
        assert!(sanitize_grade_result(&json!({ "score": null }), 6.0).is_none());
        for bad in ["abc", "良好", "待定", "N/A", "-", ".", "分", "", "   "] {
            assert!(
                sanitize_grade_result(&json!({ "score": bad }), 6.0).is_none(),
                "score={:?} 应被拒绝",
                bad
            );
        }
    }

    #[test]
    fn sanitize_non_object_input_returns_none() {
        assert!(sanitize_grade_result(&Value::Null, 6.0).is_none());
        assert!(sanitize_grade_result(&json!("5"), 6.0).is_none());
        assert!(sanitize_grade_result(&json!([]), 6.0).is_none());
        assert!(sanitize_grade_result(&json!(5), 6.0).is_none());
    }

    #[test]
    fn sanitize_symbol_only_confidence_becomes_conservative_half_and_review() {
        let r = sanitize_grade_result(&json!({ "score": 5, "confidence": "abc" }), 6.0).unwrap();
        assert_eq!(r.confidence, 0.5);
        assert!(r.review_requested);
        assert!(r.warnings.join("").contains("未返回 confidence"));
    }

    #[test]
    fn sanitize_clamps_out_of_range_scores_and_snaps_to_half_point() {
        let over = sanitize_grade_result(&json!({ "score": 8 }), 6.0).unwrap();
        assert_eq!(over.score, 6.0);
        assert!(over.warnings.join("").contains("超过满分"));

        let negative = sanitize_grade_result(&json!({ "score": -3 }), 6.0).unwrap();
        assert_eq!(negative.score, 0.0);
        assert!(negative.warnings.join("").contains("负分"));

        let snapped = sanitize_grade_result(&json!({ "score": 5.3 }), 6.0).unwrap();
        assert_eq!(snapped.score, 5.5);
        assert!(snapped.warnings.join("").contains("吸附"));

        let unit = sanitize_grade_result(&json!({ "score": "5.5 分" }), 6.0).unwrap();
        assert_eq!(unit.score, 5.5);
    }

    #[test]
    fn sanitize_confidence_defaults_to_low_value_and_forces_review() {
        let missing = sanitize_grade_result(&json!({ "score": 5 }), 6.0).unwrap();
        assert_eq!(missing.confidence, 0.5);
        assert!(missing.review_requested);
        assert!(missing.warnings.join("").contains("未返回 confidence"));

        let low = sanitize_grade_result(
            &json!({ "score": 5, "confidence": 0.6, "reviewRequested": false }),
            6.0,
        )
        .unwrap();
        assert!(low.review_requested);
        assert!(low.warnings.join("").contains("强制"));

        let at_threshold = sanitize_grade_result(
            &json!({ "score": 5, "confidence": LOW_CONFIDENCE_THRESHOLD, "reviewRequested": false }),
            6.0,
        )
        .unwrap();
        assert!(!at_threshold.review_requested);
    }

    #[test]
    fn sanitize_confidence_percent_and_out_of_range_are_normalized() {
        let percent = sanitize_grade_result(&json!({ "score": 5, "confidence": 90 }), 6.0).unwrap();
        assert!((percent.confidence - 0.9).abs() < 1e-9);
        assert!(percent.warnings.join("").contains("百分制"));

        let too_big =
            sanitize_grade_result(&json!({ "score": 5, "confidence": 500 }), 6.0).unwrap();
        assert_eq!(too_big.confidence, 0.5);
        assert!(too_big.review_requested);

        let negative =
            sanitize_grade_result(&json!({ "score": 5, "confidence": -1 }), 6.0).unwrap();
        assert_eq!(negative.confidence, 0.0);
        assert!(negative.review_requested);
    }

    #[test]
    fn sanitize_turns_string_points_into_list_and_filters_empties() {
        let r = sanitize_grade_result(
            &json!({
                "score": 5, "confidence": 0.9,
                "hitPoints": "列方程；求解正确", "missedPoints": ["单位"]
            }),
            6.0,
        )
        .unwrap();
        assert_eq!(r.hit_points, vec!["列方程", "求解正确"]);
        assert_eq!(r.missed_points, vec!["单位"]);

        let r2 = sanitize_grade_result(
            &json!({ "score": 5, "confidence": 0.9, "hitPoints": ["ok", "", null, 123] }),
            6.0,
        )
        .unwrap();
        assert_eq!(r2.hit_points, vec!["ok", "123"]);
    }

    #[test]
    fn sanitize_blank_low_confidence_keeps_review_and_fills_comment() {
        let r = sanitize_grade_result(
            &json!({ "paperState": "blank", "score": 0, "confidence": 0.5, "comment": "" }),
            12.0,
        )
        .unwrap();
        assert!(r.review_requested);
        assert_eq!(r.comment, "学生未作答（空白卷）");
        assert!(r.warnings.join("").contains("空白卷但 confidence=0.50"));

        let r2 = sanitize_grade_result(
            &json!({ "paperState": "blank", "score": 0, "confidence": 0.95, "comment": "" }),
            12.0,
        )
        .unwrap();
        assert!(!r2.review_requested);
    }

    #[test]
    fn sanitize_special_states_allow_missing_score_and_force_review() {
        let finished = sanitize_grade_result(
            &json!({ "paperState": "task_finished", "confidence": 0.99, "reviewRequested": true }),
            6.0,
        )
        .unwrap();
        assert_eq!(finished.score, 0.0);
        assert!(!finished.review_requested);
        assert_eq!(finished.paper_state, Some(PaperState::TaskFinished));
        assert!(finished.warnings.join("").contains("已完成指示图"));

        let mismatched = sanitize_grade_result(
            &json!({ "paperState": "mismatched", "confidence": 0.99, "reviewRequested": false }),
            6.0,
        )
        .unwrap();
        assert_eq!(mismatched.score, 0.0);
        assert!(mismatched.review_requested);
        assert!(mismatched.confidence <= 0.3);
        assert_eq!(mismatched.comment, "答非所问/疑似错位答卷");
        assert!(mismatched.warnings.join("").contains("错位"));
    }

    #[test]
    fn sanitize_math_integrity_mismatch_lowers_confidence_and_warns() {
        let r = sanitize_grade_result(
            &json!({
                "score": 5, "confidence": 0.9, "reviewRequested": false,
                "subScores": [2, 2], "mathExpression": "2+2=4"
            }),
            6.0,
        )
        .unwrap();
        assert!(r.review_requested);
        assert!(r.confidence <= 0.6);
        assert!(r.warnings.join("").contains("[算术对账]"));
        let m = r.math_integrity.unwrap();
        assert!(!m.ok);
        assert_eq!(m.sub_sum, Some(4.0));
        assert_eq!(m.expr_sum, Some(4.0));
        assert_eq!(m.suggested_score, Some(4.0));
        assert!((m.discrepancy - 1.0).abs() < 1e-9);
        assert!(m.reason.unwrap().contains("与总得分 5 不一致"));
        assert_eq!(r.math_expression.as_deref(), Some("2+2=4"));
    }

    #[test]
    fn sanitize_math_integrity_accepts_consistent_sub_scores_and_chinese_expression() {
        let r = sanitize_grade_result(
            &json!({
                "score": 5, "confidence": 0.9, "reviewRequested": false,
                "subScores": [2, 3], "mathExpression": "2+3=5"
            }),
            6.0,
        )
        .unwrap();
        assert!(!r.warnings.join("").contains("[算术对账]"));
        assert!(!r.review_requested);
        assert_eq!(r.sub_scores, Some(vec![2.0, 3.0]));
        assert!(r.math_integrity.unwrap().ok);

        let r2 = sanitize_grade_result(
            &json!({ "score": 3, "confidence": 0.9, "分数计算": "1加2等于3" }),
            6.0,
        )
        .unwrap();
        assert!(r2.math_integrity.unwrap().ok);
        assert_eq!(r2.math_expression.as_deref(), Some("1加2等于3"));

        let r3 = sanitize_grade_result(
            &json!({ "score": 2, "confidence": 0.9, "subScores": ["2", "abc"] }),
            6.0,
        )
        .unwrap();
        assert_eq!(r3.sub_scores, Some(vec![2.0, 0.0]));
        // 无效小题分按 0 结算；[2, 0] 之和与总分 2 一致，不触发算术对账告警。
        assert!(r3.math_integrity.as_ref().unwrap().ok);
    }

    #[test]
    fn snap_to_granularity_rounds_to_half_point() {
        assert_eq!(snap_to_granularity(5.3, 0.5), 5.5);
        assert_eq!(snap_to_granularity(5.2, 0.5), 5.0);
        assert_eq!(snap_to_granularity(5.25, 0.5), 5.5);
        assert_eq!(snap_to_granularity(5.3, 0.0), 5.3);
        assert_eq!(snap_to_granularity(5.3, -1.0), 5.3);
    }

    #[test]
    fn strict_score_parser_only_accepts_exact_values() {
        assert_eq!(parse_strict_score(&json!("8"), None), Some(8.0));
        assert_eq!(parse_strict_score(&json!("8.5"), None), Some(8.5));
        assert_eq!(parse_strict_score(&json!("8分"), None), Some(8.0));
        assert_eq!(parse_strict_score(&json!("8 pts"), None), Some(8.0));
        assert_eq!(parse_strict_score(&json!(7), None), Some(7.0));
        assert_eq!(parse_strict_score(&json!("５．５分"), None), Some(5.5));
        assert_eq!(parse_strict_score(&json!("8/10"), Some(10.0)), Some(8.0));
        assert_eq!(parse_strict_score(&json!("8/10"), Some(12.0)), None);
        assert_eq!(parse_strict_score(&json!("8/10"), None), Some(8.0));
        assert_eq!(parse_strict_score(&json!("abc"), None), None);
        assert_eq!(parse_strict_score(&json!(""), None), None);
        assert_eq!(parse_strict_score(&json!("满分"), None), None);
        assert_eq!(parse_strict_score(&Value::Null, None), None);
        assert_eq!(parse_strict_score(&json!(true), None), None);
        assert_eq!(parse_strict_score(&json!([8]), None), None);
    }

    #[test]
    fn paper_state_parser_prefers_negation_and_whitelist() {
        assert_eq!(parse_paper_state(&json!("未完成")), PaperState::Normal);
        assert_eq!(parse_paper_state(&json!("非空白")), PaperState::Normal);
        assert_eq!(parse_paper_state(&json!("没有错位")), PaperState::Normal);
        assert_eq!(parse_paper_state(&json!("blank")), PaperState::Blank);
        assert_eq!(parse_paper_state(&json!("空白")), PaperState::Blank);
        assert_eq!(parse_paper_state(&json!("空白卷")), PaperState::Blank);
        assert_eq!(
            parse_paper_state(&json!("已完成")),
            PaperState::TaskFinished
        );
        assert_eq!(
            parse_paper_state(&json!("task_finished")),
            PaperState::TaskFinished
        );
        assert_eq!(
            parse_paper_state(&json!("无待评试卷")),
            PaperState::TaskFinished
        );
        assert_eq!(parse_paper_state(&json!("错位")), PaperState::Mismatched);
        assert_eq!(parse_paper_state(&json!("乱写的状态")), PaperState::Normal);
        assert_eq!(parse_paper_state(&json!("")), PaperState::Normal);
        assert_eq!(parse_paper_state(&json!(123)), PaperState::Normal);
        assert_eq!(parse_paper_state(&Value::Null), PaperState::Normal);
    }

    #[test]
    fn math_expression_parser_and_verifier_cover_edge_cases() {
        assert_eq!(normalize_math_string(" 1 ＋ 2 等于 3"), "1+2=3");

        let p = parse_math_expression("1+2+2+0=5").unwrap();
        assert_eq!(p.operands, vec![1.0, 2.0, 2.0, 0.0]);
        assert_eq!(p.actual_sum, 5.0);
        assert_eq!(p.declared_result, 5.0);
        assert!(p.is_self_consistent);

        let bad = parse_math_expression("1+2=4").unwrap();
        assert_eq!(bad.actual_sum, 3.0);
        assert_eq!(bad.declared_result, 4.0);
        assert!(!bad.is_self_consistent);

        let decimals = parse_math_expression("0.1+0.2=0.3").unwrap();
        assert_eq!(decimals.actual_sum, 0.3);
        assert!(decimals.is_self_consistent);

        assert!(parse_math_expression("1=2=3").is_none());
        assert!(parse_math_expression("abc").is_none());
        assert!(parse_math_expression("").is_none());

        let v = verify_math_integrity(3.0, Some(&[1.0, 2.0]), Some("1+2=3"));
        assert!(v.ok);
        assert_eq!(v.suggested_score, None);
        assert_eq!(v.discrepancy, 0.0);
        assert!(v.reason.is_none());

        let v2 = verify_math_integrity(5.0, Some(&[2.0, 2.0]), None);
        assert!(!v2.ok);
        assert_eq!(v2.sub_sum, Some(4.0));
        assert_eq!(v2.suggested_score, Some(4.0));
        assert_eq!(v2.discrepancy, 1.0);
        assert!(v2.reason.unwrap().contains("小题分列表求和"));
    }

    /* ---------------------------------------------- 异步前置校验（零网络） */

    #[tokio::test]
    async fn call_ai_rejects_missing_api_key_without_request() {
        let mut cfg = base_cfg();
        cfg.api_key = "   ".to_string();
        let r = call_ai(
            &cfg,
            &[user_msg("hi")],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(!r.ok);
        assert_eq!(r.diag.error_code.as_deref(), Some("NO_API_KEY"));
        assert_eq!(r.diag.raw_snippet.as_deref(), Some("未填写 API Key。"));
        assert!(r.text.is_empty());
        assert_eq!(r.usage.total, 0);
        assert!(r.grade.is_none());
    }

    #[tokio::test]
    async fn call_ai_rejects_image_with_non_vision_model_before_request() {
        let cfg = base_cfg(); // deepseek-chat 非视觉模型
        let msg = ChatMessage {
            role: "user".to_string(),
            content: "看图".to_string(),
            images: Some(vec![ImagePart {
                data: "AAAA".to_string(),
                mime: "image/png".to_string(),
            }]),
        };
        let r = call_ai(
            &cfg,
            &[msg],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(!r.ok);
        assert_eq!(r.diag.error_code.as_deref(), Some("VISION_UNSUPPORTED"));
        let snippet = r.diag.raw_snippet.unwrap();
        assert!(snippet.contains("deepseek-chat"));
        assert!(snippet.contains("不在视觉模型白名单内"));
    }

    #[tokio::test]
    async fn authenticate_failure_is_encoded_as_network_error_not_panic() {
        let mut cfg = base_cfg();
        cfg.base_url = "not-a-url".to_string();
        let r = call_ai(
            &cfg,
            &[user_msg("x")],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(!r.ok);
        assert_eq!(r.diag.error_code.as_deref(), Some("NETWORK_ERROR"));
        assert!(r.diag.raw_snippet.unwrap().starts_with("网络请求失败："));
    }

    /* ------------------------------------------------ 本地 mock HTTP 端到端 */

    #[tokio::test]
    async fn call_ai_success_returns_text_usage_and_diag() {
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": "可用" })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = call_ai(
            &cfg,
            &[user_msg("hi")],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(r.ok);
        assert_eq!(r.text, "可用");
        assert_eq!(r.usage.prompt, 100);
        assert_eq!(r.usage.completion, 50);
        assert_eq!(r.usage.total, 150);
        assert_eq!(r.usage.cost_cny, 0.0);
        assert_eq!(r.diag.http_status, Some(200));
        assert_eq!(r.diag.finish_reason.as_deref(), Some("stop"));
        assert_eq!(r.diag.model, "deepseek-chat");
        assert_eq!(r.diag.used_reasoning_fallback, Some(false));
        assert_eq!(r.diag.thinking_disabled, Some(true));
        assert!(r.diag.raw_snippet.is_none());
        assert!(r.grade.is_none());
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        let req = request_json(&server, 0);
        assert_eq!(req["model"], json!("deepseek-chat"));
        assert_eq!(req["thinking"], json!({ "type": "disabled" }));
    }

    #[tokio::test]
    async fn call_ai_reasoning_fallback_is_marked_in_diag() {
        let raw = json!({
            "choices": [{
                "message": { "content": "", "reasoning_content": "思考后的结论：6 分" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 900, "total_tokens": 910 }
        })
        .to_string();
        let server = MockServer::start(vec![(200, raw)]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = call_ai(
            &cfg,
            &[user_msg("x")],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(r.ok);
        assert_eq!(r.text, "思考后的结论：6 分");
        assert_eq!(r.diag.used_reasoning_fallback, Some(true));
        assert!(r.diag.raw_snippet.unwrap().contains("reasoning_content"));
        assert_eq!(r.usage.total, 910);
    }

    #[tokio::test]
    async fn call_ai_empty_full_response_returns_empty_content_diag() {
        let server =
            MockServer::start(vec![(200, completion_default(json!({ "content": "" })))]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = call_ai(
            &cfg,
            &[user_msg("x")],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(!r.ok);
        assert_eq!(r.diag.error_code.as_deref(), Some("EMPTY_CONTENT"));
        let snippet = r.diag.raw_snippet.unwrap();
        assert!(snippet.contains("空内容"));
        assert_eq!(r.diag.finish_reason.as_deref(), Some("stop"));
    }

    #[tokio::test]
    async fn call_ai_length_finish_reason_points_to_max_tokens_and_thinking() {
        let raw = json!({
            "choices": [{ "message": { "content": "" }, "finish_reason": "length" }],
            "usage": {}
        })
        .to_string();
        let server = MockServer::start(vec![(200, raw)]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = call_ai(
            &cfg,
            &[user_msg("x")],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(!r.ok);
        assert_eq!(r.diag.error_code.as_deref(), Some("EMPTY_CONTENT"));
        let snippet = r.diag.raw_snippet.unwrap();
        assert!(snippet.contains("max_tokens"));
        assert!(snippet.contains("思考"));
        assert_eq!(r.diag.finish_reason.as_deref(), Some("length"));
        assert_eq!(r.usage.total, 0);
    }

    #[tokio::test]
    async fn call_ai_http_401_does_not_retry() {
        let server = MockServer::start(vec![(
            401,
            json!({ "error": { "message": "bad key" } }).to_string(),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = call_ai(
            &cfg,
            &[user_msg("x")],
            CallOptions {
                retries: Some(3),
                ..Default::default()
            },
        )
        .await;
        assert!(!r.ok);
        assert_eq!(r.diag.http_status, Some(401));
        assert_eq!(r.diag.error_code.as_deref(), Some("HTTP_401"));
        assert_eq!(r.diag.raw_snippet.as_deref(), Some("bad key"));
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn call_ai_http_500_retries_to_limit() {
        let server = MockServer::start(vec![
            (500, "boom".to_string()),
            (500, "boom".to_string()),
            (500, "boom".to_string()),
        ])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = call_ai(
            &cfg,
            &[user_msg("x")],
            CallOptions {
                retries: Some(2),
                ..Default::default()
            },
        )
        .await;
        assert!(!r.ok);
        assert_eq!(r.diag.error_code.as_deref(), Some("HTTP_500"));
        assert_eq!(r.diag.http_status, Some(500));
        assert_eq!(r.diag.raw_snippet.as_deref(), Some("boom"));
        assert_eq!(server.requests.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn call_ai_missing_usage_fields_default_to_zero() {
        let raw = json!({ "choices": [{ "message": { "content": "ok" } }] }).to_string();
        let server = MockServer::start(vec![(200, raw)]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = call_ai(
            &cfg,
            &[user_msg("x")],
            CallOptions {
                retries: Some(0),
                ..Default::default()
            },
        )
        .await;
        assert!(r.ok);
        assert_eq!(r.usage.prompt, 0);
        assert_eq!(r.usage.completion, 0);
        assert_eq!(r.usage.total, 0);
        assert_eq!(r.usage.cost_cny, 0.0);
    }

    #[tokio::test]
    async fn grade_question_success_returns_sanitized_result_and_expected_prompt() {
        let content = json!({
            "score": 6, "comment": "完整", "hitPoints": ["列方程 2 分"],
            "missedPoints": [], "confidence": 0.92, "reviewRequested": false
        })
        .to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let q = sample_question();
        let r = grade_question(&cfg, &q, "v=8m/s", &[]).await;
        assert!(r.ok);
        assert!(r.text.contains("完整"));
        let g = r.grade.as_ref().unwrap();
        assert_eq!(g.score, 6.0);
        assert!((g.confidence - 0.92).abs() < 1e-9);
        assert!(!g.review_requested);
        assert_eq!(g.comment, "完整");

        let req = request_json(&server, 0);
        let messages = req["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], json!("system"));
        assert!(messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("评分要点"));
        assert_eq!(messages[1]["role"], json!("user"));
        let user_content = messages[1]["content"].as_str().unwrap();
        assert!(user_content.contains("求 4 秒末速度"));
        assert!(user_content.contains("列方程 2 分"));
        assert_eq!(req["thinking"], json!({ "type": "disabled" }));
        assert_eq!(req["enable_thinking"], json!(false));
        assert_eq!(req["max_tokens"], json!(8000));
        assert_eq!(req["response_format"], json!({ "type": "json_object" }));
    }

    #[tokio::test]
    async fn grade_question_non_json_is_rejected_as_bad_json() {
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": "这道题我给 6 分。" })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_question(&cfg, &sample_question(), "v=8m/s", &[]).await;
        assert!(!r.ok);
        assert!(r.grade.is_none());
        assert_eq!(r.diag.error_code.as_deref(), Some("BAD_JSON"));
        assert!(r.diag.raw_snippet.unwrap().contains("不是合法 JSON"));
        assert!(r.text.contains("6 分"));
        assert_eq!(r.usage.total, 150);
    }

    #[tokio::test]
    async fn grade_question_missing_score_is_rejected_as_missing_score() {
        let content = json!({ "comment": "不错", "confidence": 0.9 }).to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_question(&cfg, &sample_question(), "v=8m/s", &[]).await;
        assert!(!r.ok);
        assert!(r.grade.is_none());
        assert_eq!(r.diag.error_code.as_deref(), Some("MISSING_SCORE"));
        assert!(r.diag.raw_snippet.unwrap().contains("缺少可用的 score"));
    }

    #[tokio::test]
    async fn grade_question_clamps_out_of_range_score_end_to_end() {
        let content = json!({ "score": 99, "comment": "x", "confidence": 0.9 }).to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_question(&cfg, &sample_question(), "v=8m/s", &[]).await;
        assert!(r.ok);
        let g = r.grade.unwrap();
        assert_eq!(g.score, 6.0);
        assert!(g.warnings.join("").contains("超过满分"));
    }

    #[tokio::test]
    async fn grade_question_fenced_json_is_accepted_with_extraction_warning() {
        let content = "```json\n{\"score\":5,\"confidence\":0.9}\n```".to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_question(&cfg, &sample_question(), "v=8m/s", &[]).await;
        assert!(r.ok);
        let g = r.grade.unwrap();
        assert_eq!(g.score, 5.0);
        assert!(g.warnings.join("").contains("fenced"));
    }

    #[tokio::test]
    async fn grade_question_low_confidence_overrides_model_review_false() {
        let content =
            json!({ "score": 4, "confidence": 0.6, "reviewRequested": false }).to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_question(&cfg, &sample_question(), "v=8m/s", &[]).await;
        assert!(r.ok);
        let g = r.grade.unwrap();
        assert!(g.review_requested);
        assert!(g.warnings.join("").contains("强制"));
    }

    #[tokio::test]
    async fn grade_question_passes_through_http_failure_diag() {
        let server = MockServer::start(vec![(403, "nope".to_string())]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_question(&cfg, &sample_question(), "v=8m/s", &[]).await;
        assert!(!r.ok);
        assert!(r.grade.is_none());
        assert_eq!(r.diag.http_status, Some(403));
        assert_eq!(r.diag.error_code.as_deref(), Some("HTTP_403"));
    }

    #[tokio::test]
    async fn test_connection_does_not_retry() {
        let server = MockServer::start(vec![(500, "{}".to_string())]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = test_connection(&cfg).await;
        assert!(!r.ok);
        assert_eq!(r.diag.http_status, Some(500));
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        let req = request_json(&server, 0);
        assert!(req["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("连通性测试"));
    }

    #[tokio::test]
    async fn parse_paper_parses_json_and_reports_bad_json() {
        let ok_body = json!({ "content": "```json\n{\"title\":\"数学\",\"questions\":[]}\n```" });
        let server = MockServer::start(vec![(200, completion_default(ok_body.clone()))]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = parse_paper(&cfg, "试卷原文", Some("数学")).await;
        assert!(r.ok);
        assert_eq!(r.data.as_ref().unwrap()["title"], json!("数学"));
        let req = request_json(&server, 0);
        assert_eq!(req["messages"].as_array().unwrap().len(), 1);
        assert_eq!(req["messages"][0]["role"], json!("user"));
        let prompt = req["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("试卷原文"));
        assert!(prompt.contains("已知学科：数学"));
        assert_eq!(req["response_format"], json!({ "type": "json_object" }));

        drop(server);
        let server2 = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": "不是 JSON" })),
        )])
        .await;
        let cfg2 = http_cfg(&server2.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r2 = parse_paper(&cfg2, "试卷原文", None).await;
        assert!(!r2.ok);
        assert!(r2.data.is_none());
        assert_eq!(r2.diag.error_code.as_deref(), Some("BAD_JSON"));
        assert_eq!(r2.diag.raw_snippet.as_deref(), Some("不是 JSON"));
    }

    #[tokio::test]
    async fn vision_answers_sends_image_array_and_returns_data() {
        let content = json!({
            "name": "张三", "examNo": "2024001",
            "answers": [{ "index": 1, "text": "x=2" }]
        })
        .to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "gpt-4o", ProviderId::Openai);
        let image = ImagePart {
            data: "AAAA".to_string(),
            mime: "image/png".to_string(),
        };
        let r = vision_answers(&cfg, &[image], 20).await;
        assert!(r.ok);
        let data = r.data.unwrap();
        assert_eq!(data["name"], json!("张三"));
        assert_eq!(data["examNo"], json!("2024001"));
        assert_eq!(data["answers"][0]["text"], json!("x=2"));
        assert!(r.grade.is_none());

        let req = request_json(&server, 0);
        let content_arr = req["messages"][0]["content"].as_array().unwrap();
        let prompt = content_arr[0]["text"].as_str().unwrap();
        assert!(prompt.contains("1 到 20 题"));
        assert_eq!(
            content_arr[1]["image_url"]["url"],
            json!("data:image/png;base64,AAAA")
        );
        assert_eq!(req["response_format"], json!({ "type": "json_object" }));
    }

    #[tokio::test]
    async fn vision_answers_bad_json_is_reported() {
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": "识别失败" })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "gpt-4o", ProviderId::Openai);
        let image = ImagePart {
            data: "AAAA".to_string(),
            mime: "image/png".to_string(),
        };
        let r = vision_answers(&cfg, &[image], 5).await;
        assert!(!r.ok);
        assert!(r.data.is_none());
        assert_eq!(r.diag.error_code.as_deref(), Some("BAD_JSON"));
        assert_eq!(r.diag.raw_snippet.as_deref(), Some("识别失败"));
    }

    #[tokio::test]
    async fn extract_rubric_parses_fields_and_defaults() {
        let content = json!({
            "stem": "题干", "questionType": "calc", "fullScore": 8,
            "referenceAnswer": "答案", "scoringPoints": ["步骤1（4分）", "", 2]
        })
        .to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "gpt-4o", ProviderId::Openai);
        let image = ImagePart {
            data: "AAAA".to_string(),
            mime: "image/png".to_string(),
        };
        let r = extract_rubric(&cfg, &image, Some("数学")).await;
        assert!(r.ok);
        let data = r.data.unwrap();
        assert_eq!(data["stem"], json!("题干"));
        assert_eq!(data["questionType"], json!("calc"));
        assert_eq!(data["fullScore"], json!(8.0));
        assert_eq!(data["referenceAnswer"], json!("答案"));
        assert_eq!(data["scoringPoints"], json!(["步骤1（4分）", "2"]));

        let req = request_json(&server, 0);
        let arr = req["messages"][0]["content"].as_array().unwrap();
        assert!(arr[0]["text"].as_str().unwrap().contains("已知学科：数学"));
        assert_eq!(
            arr[1]["image_url"]["url"],
            json!("data:image/png;base64,AAAA")
        );
    }

    #[tokio::test]
    async fn extract_rubric_defaults_unknown_fields_and_rejects_bad_json() {
        let content = json!({ "questionType": "unknown", "fullScore": 0 }).to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "gpt-4o", ProviderId::Openai);
        let image = ImagePart {
            data: "AAAA".to_string(),
            mime: "image/png".to_string(),
        };
        let r = extract_rubric(&cfg, &image, None).await;
        assert!(r.ok);
        let data = r.data.unwrap();
        assert_eq!(data["questionType"], json!("short"));
        assert_eq!(data["fullScore"], json!(10.0));
        assert_eq!(data["stem"], json!(""));
        assert_eq!(data["scoringPoints"], json!([]));

        drop(server);
        let server2 = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": "无 JSON" })),
        )])
        .await;
        let cfg2 = http_cfg(&server2.base_url, "gpt-4o", ProviderId::Openai);
        let r2 = extract_rubric(&cfg2, &image, None).await;
        assert!(!r2.ok);
        assert!(r2.data.is_none());
        assert_eq!(r2.diag.error_code.as_deref(), Some("BAD_JSON"));
        assert_eq!(
            r2.diag.raw_snippet.as_deref(),
            Some("未能从模型响应解析出结构化 JSON")
        );
        assert_eq!(r2.text, "无 JSON");
    }

    #[tokio::test]
    async fn extract_rubric_blocks_non_vision_model() {
        let cfg = base_cfg(); // deepseek-chat
        let image = ImagePart {
            data: "AAAA".to_string(),
            mime: "image/png".to_string(),
        };
        let r = extract_rubric(&cfg, &image, None).await;
        assert!(!r.ok);
        assert!(r.data.is_none());
        assert_eq!(r.diag.error_code.as_deref(), Some("VISION_UNSUPPORTED"));
    }

    #[tokio::test]
    async fn optimize_criteria_empty_input_fails_without_call() {
        let cfg = base_cfg();
        let r = optimize_criteria(&cfg, "   ", Some("数学"), Some(10.0)).await;
        assert!(!r.ok);
        assert!(r.data.is_none());
        assert_eq!(r.diag.error_code.as_deref(), Some("EMPTY_CRITERIA"));
        assert_eq!(r.diag.raw_snippet.as_deref(), Some("原始评分细则不能为空"));
    }

    #[tokio::test]
    async fn optimize_criteria_parses_arrays_and_sends_expected_prompt() {
        let content = json!({
            "scoringPoints": ["1. 步骤（5分）"],
            "supplementaryCorrect": ["同义"],
            "supplementaryIncorrect": ["混淆"]
        })
        .to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = optimize_criteria(&cfg, "粗略", Some("数学"), Some(10.0)).await;
        assert!(r.ok);
        let data = r.data.unwrap();
        assert_eq!(data["scoringPoints"], json!(["1. 步骤（5分）"]));
        assert_eq!(data["supplementaryCorrect"], json!(["同义"]));
        assert_eq!(data["supplementaryIncorrect"], json!(["混淆"]));
        assert!(data["rawText"].as_str().unwrap().contains("步骤"));

        let req = request_json(&server, 0);
        assert_eq!(req["temperature"], json!(0.2));
        assert_eq!(req["messages"].as_array().unwrap().len(), 2);
        assert_eq!(req["messages"][0]["role"], json!("system"));
        let user = req["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("学科：数学"));
        assert!(user.contains("满分：10 分"));
        assert!(req.get("response_format").is_none());
    }

    #[tokio::test]
    async fn optimize_criteria_falls_back_to_raw_criteria_and_handles_bad_json() {
        let body = json!({ "supplementaryCorrect": [] }).to_string();
        let server =
            MockServer::start(vec![(200, completion_default(json!({ "content": body })))]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = optimize_criteria(&cfg, "  粗略说明  ", None, None).await;
        assert!(r.ok);
        let data = r.data.unwrap();
        assert_eq!(data["scoringPoints"], json!(["粗略说明"]));
        let req = request_json(&server, 0);
        let user = req["messages"][1]["content"].as_str().unwrap();
        assert!(!user.contains("学科："));
        assert!(!user.contains("满分："));

        drop(server);
        let server2 = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": "不是细则" })),
        )])
        .await;
        let cfg2 = http_cfg(&server2.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r2 = optimize_criteria(&cfg2, "粗略", None, None).await;
        assert!(!r2.ok);
        assert!(r2.data.is_none());
        assert_eq!(r2.diag.error_code.as_deref(), Some("BAD_JSON"));
        assert!(r2
            .diag
            .raw_snippet
            .unwrap()
            .starts_with("模型返回内容无法解析为细则 JSON: "));
    }

    #[tokio::test]
    async fn grade_multi_consistent_runs_merge_with_median_and_varied_temperatures() {
        let content = json!({
            "score": 5, "comment": "ok", "confidence": 0.9, "reviewRequested": false
        })
        .to_string();
        let resp = completion_default(json!({ "content": content }));
        let server =
            MockServer::start(vec![(200, resp.clone()), (200, resp.clone()), (200, resp)]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_multi(&cfg, &sample_question(), "v=8m/s", &[], 3).await;
        assert!(r.ok);
        let g = r.grade.as_ref().unwrap();
        assert_eq!(g.score, 5.0);
        assert!(!g.review_requested);
        let ensemble = g.ensemble.as_ref().unwrap();
        assert_eq!(ensemble.runs, 3);
        assert_eq!(ensemble.agreement, "consistent");
        assert_eq!(ensemble.disagreement, 0.0);
        let data = r.data.unwrap();
        assert_eq!(data["verdict"]["agreement"], json!("consistent"));
        assert_eq!(data["verdict"]["usableRuns"], json!(3));
        assert_eq!(data["verdict"]["median"], json!(5.0));

        let reqs = server.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 3);
        let temps: Vec<f64> = reqs
            .iter()
            .map(|body| {
                let v: Value = serde_json::from_str(body).unwrap();
                v["temperature"].as_f64().unwrap()
            })
            .collect();
        assert_eq!(temps, vec![0.0, 0.7, 1.0]);
    }

    #[tokio::test]
    async fn grade_multi_partial_failure_merges_valid_runs_and_warns_common_misses() {
        let low = completion_default(json!({
            "content": json!({
                "score": 4, "comment": "偏低", "confidence": 0.8,
                "missedPoints": ["单位"], "reviewRequested": false
            }).to_string()
        }));
        let high = completion_default(json!({
            "content": json!({
                "score": 6, "comment": "偏高", "confidence": 0.8,
                "missedPoints": ["单位"], "reviewRequested": false
            }).to_string()
        }));
        let server =
            MockServer::start(vec![(200, low), (200, high), (500, "boom".to_string())]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_multi(&cfg, &sample_question(), "v=8m/s", &[], 3).await;
        assert!(r.ok);
        let g = r.grade.as_ref().unwrap();
        assert_eq!(g.score, 5.0);
        assert!(g.review_requested);
        let ensemble = g.ensemble.as_ref().unwrap();
        assert_eq!(ensemble.runs, 2);
        assert_eq!(ensemble.agreement, "contradictory");
        let warnings = g.warnings.join("|");
        assert!(warnings.contains("第 3 次运行失败：HTTP_500"));
        assert!(warnings.contains("各次运行共同未命中的得分点：单位"));
        let data = r.data.unwrap();
        assert_eq!(data["verdict"]["usableRuns"], json!(2));
        assert_eq!(data["verdict"]["agreement"], json!("contradictory"));
    }

    #[tokio::test]
    async fn grade_multi_all_runs_failed_returns_false_with_joined_diag() {
        let server =
            MockServer::start(vec![(500, "boom".to_string()), (500, "boom".to_string())]).await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_multi(&cfg, &sample_question(), "v=8m/s", &[], 2).await;
        assert!(!r.ok);
        assert!(r.grade.is_none());
        assert!(r.data.is_none());
        assert_eq!(r.diag.error_code.as_deref(), Some("HTTP_500"));
        assert_eq!(
            r.diag.raw_snippet.as_deref(),
            Some("第 1 次运行失败：HTTP_500；第 2 次运行失败：HTTP_500")
        );
        // gradeQuestion 对 500 默认重试 2 次：每次运行 3 个请求，两次运行共 6 个。
        assert_eq!(server.requests.lock().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn grade_multi_single_run_is_insufficient_and_requires_review() {
        let content = json!({
            "score": 5, "comment": "ok", "confidence": 0.95, "reviewRequested": false
        })
        .to_string();
        let server = MockServer::start(vec![(
            200,
            completion_default(json!({ "content": content })),
        )])
        .await;
        let cfg = http_cfg(&server.base_url, "deepseek-chat", ProviderId::Deepseek);
        let r = grade_multi(&cfg, &sample_question(), "v=8m/s", &[], 0).await; // runs=0 → max(1)
        assert!(r.ok);
        let g = r.grade.as_ref().unwrap();
        assert_eq!(g.score, 5.0);
        assert!(g.review_requested);
        assert_eq!(g.ensemble.as_ref().unwrap().agreement, "insufficient");
        let data = r.data.unwrap();
        assert_eq!(data["verdict"]["agreement"], json!("insufficient"));
        assert_eq!(data["verdict"]["usableRuns"], json!(1));
        assert!(data["verdict"]["disagreement"].is_null());
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn new_run_id_is_uuid_shaped_and_unique() {
        let a = new_run_id();
        let b = new_run_id();
        assert_eq!(a.len(), 36);
        assert_ne!(a, b);
        assert_eq!(a.chars().filter(|c| *c == '-').count(), 4);
    }
}
