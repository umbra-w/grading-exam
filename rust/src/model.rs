//! 领域数据模型 —— 与 Electron 版 `src/shared/types.ts` 的形状保持一一对应。
//!
//! 所有结构通过 camelCase 序列化，旧版 `starpaper.json` 里已有的数据
//! （设置、复核队列、考试档案、用量）可以直接被新版读取。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// 当前时间（毫秒时间戳），与 Electron 版 `Date.now()` 对齐。
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/* ------------------------------------------------------------- 日志 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    #[default]
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub ts: i64,
    pub level: LogLevel,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}

/* ------------------------------------------------------------- AI 配置 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    #[default]
    Openai,
    Deepseek,
    Qwen,
    Zhipu,
    Kimi,
    Custom,
}

#[derive(Debug, Clone)]
pub struct ProviderPreset {
    pub id: ProviderId,
    pub label: &'static str,
    pub base_url: &'static str,
    pub default_model: &'static str,
    pub disable_thinking: bool,
    pub vision: bool,
    pub sample_models: &'static [&'static str],
}

/// 与 `src/shared/provider-presets.ts` 同步的唯一预设来源。
pub const PROVIDER_PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: ProviderId::Openai,
        label: "OpenAI",
        base_url: "https://api.openai.com/v1",
        default_model: "gpt-4o",
        disable_thinking: false,
        vision: true,
        sample_models: &["gpt-4o", "gpt-4o-mini", "gpt-4.1"],
    },
    ProviderPreset {
        id: ProviderId::Deepseek,
        label: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        default_model: "deepseek-flash",
        disable_thinking: true,
        vision: true,
        sample_models: &["deepseek-flash", "deepseek-v4", "deepseek-chat"],
    },
    ProviderPreset {
        id: ProviderId::Qwen,
        label: "通义千问",
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        default_model: "qwen-plus",
        disable_thinking: true,
        vision: true,
        sample_models: &["qwen-plus", "qwen-max", "qwen-vl-max", "qwen2.5-vl-72b-instruct"],
    },
    ProviderPreset {
        id: ProviderId::Zhipu,
        label: "智谱",
        base_url: "https://open.bigmodel.cn/api/paas/v4",
        default_model: "glm-4-plus",
        disable_thinking: true,
        vision: true,
        sample_models: &["glm-4-plus", "glm-4v-plus", "glm-4.1v"],
    },
    ProviderPreset {
        id: ProviderId::Kimi,
        label: "Kimi",
        base_url: "https://api.moonshot.cn/v1",
        default_model: "moonshot-v1-32k",
        disable_thinking: true,
        vision: true,
        sample_models: &["moonshot-v1-32k", "kimi-latest", "moonshot-v1-8k-vision-preview"],
    },
    ProviderPreset {
        id: ProviderId::Custom,
        label: "自定义（OpenAI 兼容）",
        base_url: "http://127.0.0.1:11434/v1",
        default_model: "qwen2.5:7b",
        disable_thinking: false,
        vision: false,
        sample_models: &[],
    },
];

pub fn provider_preset(id: ProviderId) -> &'static ProviderPreset {
    PROVIDER_PRESETS
        .iter()
        .find(|p| p.id == id)
        .unwrap_or(&PROVIDER_PRESETS[0])
}

/// 已知支持视觉的模型名前缀白名单（与 `VISION_MODEL_PREFIXES` 同步）。
pub const VISION_MODEL_PREFIXES: &[&str] = &[
    "gpt-4o",
    "gpt-4.1",
    "gpt-5",
    "o4",
    "claude-3",
    "claude-4",
    "gemini-1.5",
    "gemini-2",
    "qwen-vl",
    "qwen2.5-vl",
    "qwen3-vl",
    "glm-4v",
    "glm-4.1v",
    "internvl",
    "llava",
    "deepseek-vl",
    "deepseek-flash",
    "deepseek-v4-flash",
    "deepseek-v4.1-flash",
    "deepseek-v4.1-flash-1017",
    "deepseek-v4.1-flash-1214",
    "yi-vision",
    "moonshot-v1-8k-vision",
    "kimi-latest",
];

pub const DEFAULT_MAX_TOKENS: u32 = 8000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AIConfig {
    pub provider: ProviderId,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub disable_thinking: bool,
    pub max_tokens: u32,
    pub temperature: f64,
    pub timeout_ms: u64,
}

impl Default for AIConfig {
    fn default() -> Self {
        let p = provider_preset(ProviderId::Deepseek);
        Self {
            provider: ProviderId::Deepseek,
            base_url: p.base_url.to_string(),
            api_key: String::new(),
            model: p.default_model.to_string(),
            disable_thinking: true,
            max_tokens: DEFAULT_MAX_TOKENS,
            temperature: 0.1,
            timeout_ms: 120_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub prompt: u64,
    pub completion: u64,
    pub total: u64,
    pub cost_cny: f64,
}

impl TokenUsage {
    pub fn add(&mut self, other: &TokenUsage) {
        self.prompt += other.prompt;
        self.completion += other.completion;
        self.total += other.total;
        self.cost_cny += other.cost_cny;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImagePart {
    /// data URL 或纯 base64（不含前缀）
    pub data: String,
    pub mime: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ImagePart>>,
}

/* ------------------------------------------------------------- 评分结果 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaperState {
    #[default]
    Normal,
    Blank,
    TaskFinished,
    Mismatched,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MathIntegritySummary {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr_sum: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_sum: Option<f64>,
    #[serde(default)]
    pub total_score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_score: Option<f64>,
    #[serde(default)]
    pub discrepancy: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EnsembleSummary {
    pub runs: u32,
    #[serde(default)]
    pub scores: Vec<f64>,
    #[serde(default)]
    pub disagreement: f64,
    /// consistent | minor | major | contradictory | insufficient
    #[serde(default)]
    pub agreement: String,
    #[serde(default)]
    pub common_misses: Vec<String>,
    #[serde(default)]
    pub contradictory_points: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GradeResult {
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub hit_points: Vec<String>,
    #[serde(default)]
    pub missed_points: Vec<String>,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub review_requested: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_state: Option<PaperState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_scores: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcripts: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub math_expression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub math_integrity: Option<MathIntegritySummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ungradable: Option<bool>,
    #[serde(default)]
    pub prompt_version: String,
    #[serde(default)]
    pub prompt_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ensemble: Option<EnsembleSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AICallDiag {
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_reasoning_fallback: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_disabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AICallResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub usage: TokenUsage,
    #[serde(default)]
    pub diag: AICallDiag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<GradeResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/* ------------------------------------------------------------- 复核队列 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReviewStatus {
    #[default]
    Pending,
    Corrected,
    Confirmed,
    Excluded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewReason {
    LowConfidence,
    OutputWarnings,
    EnsembleDisagreement,
    PoorImage,
    ObjectiveSuspect,
    ExtremeScore,
    ModelRequested,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionRecord {
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub from_score: f64,
    #[serde(default)]
    pub to_score: f64,
    #[serde(default)]
    pub marked_hit: Vec<String>,
    #[serde(default)]
    pub marked_missed: Vec<String>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewItem {
    pub id: String,
    #[serde(default)]
    pub paper_id: String,
    #[serde(default)]
    pub question_no: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    pub original: GradeResult,
    pub effective: GradeResult,
    #[serde(default)]
    pub reasons: Vec<ReviewReason>,
    #[serde(default)]
    pub status: ReviewStatus,
    #[serde(default)]
    pub history: Vec<CorrectionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default)]
    pub full_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReviewStats {
    pub total: usize,
    pub pending: usize,
    pub corrected: usize,
    pub confirmed: usize,
    pub excluded: usize,
    pub correction_rate: Option<f64>,
    pub net_score_delta: f64,
}

/* ------------------------------------------------------------- 试卷与成绩 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum QuestionType {
    #[default]
    Choice,
    Fill,
    Judge,
    Short,
    Calc,
    Essay,
}

impl QuestionType {
    pub fn label(self) -> &'static str {
        match self {
            QuestionType::Choice => "选择",
            QuestionType::Fill => "填空",
            QuestionType::Judge => "判断",
            QuestionType::Short => "简答",
            QuestionType::Calc => "计算",
            QuestionType::Essay => "论述",
        }
    }
    /// 客观题由本地确定性比对判分（choice 在有标准答案时也算客观）。
    pub fn is_objective_typed(self) -> bool {
        matches!(self, QuestionType::Choice | QuestionType::Fill | QuestionType::Judge)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScoreAdjustment {
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub from: f64,
    #[serde(default)]
    pub to: f64,
    #[serde(default)]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GradingDetail {
    #[serde(default)]
    pub question_id: String,
    #[serde(default)]
    pub index: i64,
    #[serde(rename = "type", default)]
    pub kind: QuestionType,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub full_score: f64,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub hit_points: Vec<String>,
    #[serde(default)]
    pub missed_points: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<bool>,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub review_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjustments: Option<Vec<ScoreAdjustment>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GradingDetailInput {
    pub question_id: String,
    pub index: i64,
    #[serde(rename = "type")]
    pub kind: QuestionType,
    pub score: f64,
    pub full_score: f64,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub hit_points: Vec<String>,
    #[serde(default)]
    pub missed_points: Vec<String>,
    #[serde(default)]
    pub local: Option<bool>,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub review_requested: bool,
    #[serde(default)]
    pub pending: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StudentResult {
    #[serde(default)]
    pub submission_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub exam_no: String,
    #[serde(default)]
    pub details: Vec<GradingDetail>,
    #[serde(default)]
    pub total: f64,
    #[serde(default)]
    pub full_total: f64,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub graded_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StratifiedStat {
    #[serde(rename = "type")]
    pub kind: QuestionType,
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub avg_score_rate: Option<f64>,
    #[serde(default)]
    pub review_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BucketCount {
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PointCount {
    #[serde(default)]
    pub point: String,
    #[serde(default)]
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PaperStats {
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub average: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub pass_rate: Option<f64>,
    #[serde(default)]
    pub full_total: f64,
    #[serde(default)]
    pub mixed_full_score: bool,
    #[serde(default)]
    pub number_valid: bool,
    #[serde(default)]
    pub distribution: Vec<BucketCount>,
    #[serde(default)]
    pub loss_ranking: Vec<PointCount>,
    #[serde(default)]
    pub by_type: Vec<StratifiedStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuestionMeta {
    pub question_id: String,
    #[serde(rename = "type")]
    pub kind: QuestionType,
    pub full_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PaperReport {
    #[serde(default)]
    pub paper_id: String,
    #[serde(default)]
    pub paper_title: String,
    #[serde(default)]
    pub results: Vec<StudentResult>,
    #[serde(default)]
    pub stats: PaperStats,
    #[serde(default)]
    pub generated_at: i64,
}

/* ------------------------------------------------------------- 考试档案 */

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExamQuestion {
    #[serde(default)]
    pub question_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(default)]
    pub index: i64,
    #[serde(rename = "type", default)]
    pub kind: QuestionType,
    #[serde(default)]
    pub full_score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptable_answers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scoring_points: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stem: Option<String>,
}

impl ExamQuestion {
    pub fn display_label(&self) -> String {
        self.label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.question_id.clone())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExamDefinition {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub full_score: f64,
    #[serde(default)]
    pub questions: Vec<ExamQuestion>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AnswerSheet {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub exam_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub exam_no: String,
    #[serde(default)]
    pub answers: HashMap<String, String>,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default)]
    pub imported_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExamArchive {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub exam: ExamDefinition,
    #[serde(default)]
    pub sheets: Vec<AnswerSheet>,
    #[serde(default)]
    pub results: Vec<StudentResult>,
    #[serde(default)]
    pub updated_at: i64,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExamSummary {
    pub id: String,
    pub title: String,
    pub subject: String,
    pub question_count: usize,
    pub full_score: f64,
    pub sheet_count: usize,
    pub result_count: usize,
    pub pending_count: usize,
    pub updated_at: i64,
}

/* ------------------------------------------------------------- 设置 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GradingMode {
    Top,
    #[default]
    Steady,
    Standard,
    Trial,
}

impl GradingMode {
    pub fn label(self) -> &'static str {
        match self {
            GradingMode::Top => "top（填分并自动提交）",
            GradingMode::Steady => "steady（填分后等你确认）",
            GradingMode::Standard => "standard（只给建议，不碰输入框）",
            GradingMode::Trial => "trial（试改 1 份，绝不提交）",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            GradingMode::Top => "top",
            GradingMode::Steady => "steady",
            GradingMode::Standard => "standard",
            GradingMode::Trial => "trial",
        }
    }
    pub fn from_key(s: &str) -> Self {
        match s {
            "top" => GradingMode::Top,
            "standard" => GradingMode::Standard,
            "trial" => GradingMode::Trial,
            _ => GradingMode::Steady,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneralSettings {
    pub theme: Theme,
    /// 跟随系统时保留上次的手选值，系统外观不可用时回退到该值。
    #[serde(default)]
    pub follow_system_theme: bool,
    /// 界面风格：indigo（靛墨）/ azure（黛蓝）/ violet（绛紫）。旧配置没有这一项时取默认值。
    #[serde(default = "default_theme_style")]
    pub theme_style: String,
    pub export_dir: String,
    pub poll_interval_ms: u64,
}

fn default_theme_style() -> String {
    "indigo".to_string()
}

impl GeneralSettings {
    /// 把风格名规范成三个已知值之一；无法识别时回到默认，避免界面查不到对应配色。
    pub fn style_key(&self) -> &'static str {
        match self.theme_style.as_str() {
            "azure" => "azure",
            "violet" => "violet",
            _ => "indigo",
        }
    }
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            theme: Theme::Light,
            follow_system_theme: false,
            theme_style: default_theme_style(),
            export_dir: String::new(),
            poll_interval_ms: 400,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoDefaults {
    pub mode: GradingMode,
    pub throttle_ms: u64,
    pub max_papers: u32,
    pub next_paper_timeout_ms: u64,
}

impl Default for AutoDefaults {
    fn default() -> Self {
        Self {
            mode: GradingMode::Steady,
            throttle_ms: 600,
            max_papers: 0,
            next_paper_timeout_ms: 15_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub ai: AIConfig,
    #[serde(default)]
    pub general: GeneralSettings,
    #[serde(default)]
    pub auto_defaults: AutoDefaults,
}

/* ------------------------------------------------------------- 浏览器自动化 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BrowserKernel {
    #[default]
    Chrome,
    Edge,
}

impl BrowserKernel {
    pub fn label(self) -> &'static str {
        match self {
            BrowserKernel::Chrome => "Chrome",
            BrowserKernel::Edge => "Edge",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PickKind {
    #[default]
    QuestionRegion,
    ScoreInput,
    SubmitButton,
}

impl PickKind {
    pub fn label(self) -> &'static str {
        match self {
            PickKind::QuestionRegion => "题目区域",
            PickKind::ScoreInput => "分数输入框",
            PickKind::SubmitButton => "提交按钮",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PickMode {
    #[default]
    Element,
    Coordinate,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SelectorCandidateLite {
    pub kind: String,
    pub selector: String,
    #[serde(default)]
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PickResult {
    pub kind: PickKind,
    #[serde(default)]
    pub mode: PickMode,
    #[serde(default)]
    pub top_x: f64,
    #[serde(default)]
    pub top_y: f64,
    #[serde(default)]
    pub local_x: f64,
    #[serde(default)]
    pub local_y: f64,
    #[serde(default)]
    pub frame_path: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<SelectorCandidateLite>>,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default)]
    pub in_iframe: bool,
    #[serde(default)]
    pub picked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStateSnapshot {
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub kernel: BrowserKernel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_pick: Option<PickKind>,
    #[serde(default)]
    pub picks: HashMap<PickKind, PickResult>,
    #[serde(default)]
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AutoGradeQuestion {
    #[serde(default)]
    pub stem: String,
    #[serde(default)]
    pub full_score: f64,
    #[serde(default)]
    pub reference_answer: String,
    #[serde(default)]
    pub scoring_points: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AutoGradeConfig {
    #[serde(default)]
    pub page_url: String,
    #[serde(default)]
    pub kernel: BrowserKernel,
    #[serde(default)]
    pub mode: GradingMode,
    #[serde(default)]
    pub question_id: String,
    #[serde(default)]
    pub question: AutoGradeQuestion,
    #[serde(default)]
    pub picks: HashMap<PickKind, PickResult>,
    #[serde(default)]
    pub throttle_ms: u64,
    #[serde(default)]
    pub max_papers: u32,
    #[serde(default)]
    pub next_paper_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySession {
    #[serde(default)]
    pub timestamp: i64,
    #[serde(default)]
    pub active_tab: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsaved_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LoopProgress {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub handled: u32,
    #[serde(default)]
    pub current: u32,
    #[serde(default)]
    pub last_score: Option<f64>,
    /// ok | mismatch | skipped | none
    #[serde(default)]
    pub last_verify: String,
}

/* ------------------------------------------------------------- 其他 AI 辅助 */

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OptimizedCriteriaResult {
    #[serde(default)]
    pub scoring_points: Vec<String>,
    #[serde(default)]
    pub supplementary_correct: Vec<String>,
    #[serde(default)]
    pub supplementary_incorrect: Vec<String>,
    #[serde(default)]
    pub raw_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedRubric {
    #[serde(default)]
    pub stem: String,
    #[serde(rename = "questionType", default)]
    pub question_type: QuestionType,
    #[serde(default)]
    pub full_score: f64,
    #[serde(default)]
    pub reference_answer: String,
    #[serde(default)]
    pub scoring_points: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImportedImage {
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub data_url: String,
    #[serde(default)]
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReadImagesResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub images: Vec<ImportedImage>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/* ------------------------------------------------------------- 持久化 */

/// 落盘文件 `starpaper.json` 的完整形状（与 Electron 版 electron-store 对齐）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersistedDb {
    #[serde(default)]
    pub settings: AppSettings,
    #[serde(default)]
    pub pick_profiles: HashMap<String, Value>,
    #[serde(default)]
    pub freeze_manifest: HashMap<String, Value>,
    #[serde(default)]
    pub review_queue: Vec<ReviewItem>,
    #[serde(default)]
    pub usage_totals: TokenUsage,
    #[serde(default)]
    pub exams: HashMap<String, ExamArchive>,
    /// 已授权提交的卷面令牌（预写账本）。点击提交前写入，之后同一份卷面永不再提交。
    #[serde(default)]
    pub submit_wal: Vec<String>,
    /// 上次运行在"点击提交后未能确认换卷"时停机，重启后仍保持停机直到人工确认放行。
    #[serde(default)]
    pub guard_halted: bool,
}
