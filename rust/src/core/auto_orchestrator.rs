//! 连续阅卷的**执行层状态机**（纯逻辑，无 CDP、无网络、无计时器）。
//!
//! 移植自 Electron 版 `src/main/page/auto-orchestrator.ts`，对齐其阶段、
//! 动作、安全不变量、错误分类接入与 `tests/auto-orchestrator.test.ts` 的边界。
//!
//! ── 为什么再做一层状态机，而不是把 `autoloop` 直接接到 browser ───────────────
//!
//! `autoloop.rs` 只管"往一个输入框里填一个分数"这一件事，它不知道"一份卷子"
//! 是什么，也不知道"提交"存在。连续阅卷把单步操作编排成带跨份状态
//! （已提交集合、最近提交标识、跳过记录、失败计数）的流水线。
//!
//! ── 为什么是"一步一返回"而不是一个大循环 ──────────────────────────────────
//!
//! [`next_auto_step_with_rng`] 每次只返回**一个**要执行的动作，本身无副作用：
//! - 全部路径可在 `cargo test` 里走完
//! - 薄绑定只需写一个 `match` 去执行动作，没有并行逻辑
//! - 出问题时能一眼看出卡在哪一步
//!
//! ── 三条不可退让的安全不变量 ─────────────────────────────────────────────
//!
//! 1. **`standard` 模式永不填分；只有 `top` 模式能提交。** 所有走向 submit 的
//!    路径都必须先过 [`mode_submits`]。
//! 2. **同一个 `submission_id` 永不提交两次。** `last_submitted_id` 与
//!    `submitted_ids` 刻意不被 [`reset_paper_fields`] 清除。
//! 3. **一份失败不中断整轮（单份隔离）。** 只有开工前 `missing_picks`、
//!    `step_mismatch` 这类全局前提破坏才中止整轮。
//!
//! ── 诚实边界 ─────────────────────────────────────────────────────────────
//!
//! - 本模块是纯决策层，尚未替换 `ui/panels/browser.rs` 现有驱动状态机；
//!   也未在真实阅卷平台 + Chrome/Edge 上端到端验证。
//! - `next_auto_step` 使用固定中值 `0.5`（无抖动）以保证纯函数确定性；
//!   生产薄绑定应调用 [`next_auto_step_with_rng`] 注入随机源启用 ±20% 节流抖动。

use crate::core::autoloop::{clean_score_text, initial_fill_state, FillConfig, FillPhase, FillState};
use crate::core::geometry::{
    can_submit, classify_error, next_submit_state, throttled_delay, ClassifiedError,
    FillVerdict, PaperOutcome, SubmitEvent, SubmitState,
};
use crate::core::quality::QualityReport;
use crate::model::{AutoGradeConfig, GradeResult, GradingMode, PaperState, PickKind, PickResult};
use std::collections::BTreeSet;

pub use crate::core::autoloop::run_fill_loop;
pub use crate::core::geometry::{classify_error as classify_auto_error, AutoErrorKind, FillCheck};

/* ------------------------------------------------------------- 动作 */

/// 执行层要求薄绑定去做的动作。每个动作都必须有对应的 [`AutoStepResult`]。
#[derive(Debug, Clone, PartialEq)]
pub enum AutoStep {
    /// 等待若干毫秒（降低平台风控识别为机器人的概率）
    Wait { ms: u64 },
    /// 等到页面上出现下一份可批阅的卷子
    AwaitNextPaper { timeout_ms: u64 },
    /// 读当前这份卷子的唯一标识（考号 / 流水号），作为幂等判据
    CollectPaper,
    /// 截图题目区域，返回 base64（不含 data URI 前缀）
    CaptureQuestion,
    /// 图文评分（唯一会花钱的动作）
    Grade { paper_base64: String },
    /// 让老师确认后再继续（稳健模式）。`top` 模式不该出现这一步
    AwaitConfirm { reason: String },
    /// 在分数框上填分（内部自行重试并回读校验）
    FillScore { score: String, x: f64, y: f64 },
    /// 点提交按钮
    Submit { x: f64, y: f64 },
}

impl AutoStep {
    /// 与 TS `step.kind` 一致的标签。
    pub fn kind(&self) -> &'static str {
        match self {
            AutoStep::Wait { .. } => "wait",
            AutoStep::AwaitNextPaper { .. } => "awaitNextPaper",
            AutoStep::CollectPaper => "collectPaper",
            AutoStep::CaptureQuestion => "captureQuestion",
            AutoStep::Grade { .. } => "grade",
            AutoStep::AwaitConfirm { .. } => "awaitConfirm",
            AutoStep::FillScore { .. } => "fillScore",
            AutoStep::Submit { .. } => "submit",
        }
    }
}

/// 薄绑定执行动作后回填的结果。变体必须与上一步 [`AutoStep`] 对应。
#[derive(Debug, Clone)]
pub enum AutoStepResult {
    Wait,
    AwaitNextPaper {
        appeared: bool,
    },
    /// 读到的卷子标识。读不到就给空串——空串视为"无法幂等"，不会误拦
    CollectPaper {
        paper_id: String,
    },
    CaptureQuestion {
        base64: Option<String>,
        error: Option<String>,
        /// 图片质量报告。质量检查的目的是避免无意义的评分 API 调用。
        quality: Option<QualityReport>,
    },
    Grade {
        ok: bool,
        grade: Option<GradeResult>,
        error: Option<String>,
    },
    Confirm {
        ok: bool,
    },
    /// 填分结果。`state.phase == FillPhase::Done` 才算成功
    FillScore {
        state: FillState,
    },
    Submit {
        ok: bool,
        error: Option<String>,
    },
}

impl AutoStepResult {
    /// 与 TS `result.kind` 一致的标签。
    pub fn kind(&self) -> &'static str {
        match self {
            AutoStepResult::Wait => "wait",
            AutoStepResult::AwaitNextPaper { .. } => "awaitNextPaper",
            AutoStepResult::CollectPaper { .. } => "collectPaper",
            AutoStepResult::CaptureQuestion { .. } => "captureQuestion",
            AutoStepResult::Grade { .. } => "grade",
            AutoStepResult::Confirm { .. } => "confirm",
            AutoStepResult::FillScore { .. } => "fillScore",
            AutoStepResult::Submit { .. } => "submit",
        }
    }
}

/* ------------------------------------------------------------- 状态 */

/// 连续阅卷状态机阶段（与 TS `AutoPhase` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoPhase {
    /// 还没开工
    Idle,
    /// 开工前的等待（与 `AwaitingPaper` 分开，保证 `Wait` 结果只能喂给等待阶段）
    Settling,
    /// 一份处理完（或跳过）后的节流等待，然后去找下一份
    Resetting,
    /// 等下一份卷子出现
    AwaitingPaper,
    /// 读这一份的标识（幂等依据）
    Identifying,
    /// 截图题目区域
    Capturing,
    /// 图文评分
    Grading,
    /// 等老师确认
    AwaitingConfirm,
    /// 填分
    Filling,
    /// 提交
    Submitting,
    /// 本轮结束
    Done,
}

impl AutoPhase {
    pub fn key(self) -> &'static str {
        match self {
            AutoPhase::Idle => "idle",
            AutoPhase::Settling => "settling",
            AutoPhase::Resetting => "resetting",
            AutoPhase::AwaitingPaper => "awaitingPaper",
            AutoPhase::Identifying => "identifying",
            AutoPhase::Capturing => "capturing",
            AutoPhase::Grading => "grading",
            AutoPhase::AwaitingConfirm => "awaitingConfirm",
            AutoPhase::Filling => "filling",
            AutoPhase::Submitting => "submitting",
            AutoPhase::Done => "done",
        }
    }
}

/// 一份卷子被跳过的原因。跳过与失败**分开记**：处置完全不同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// 已提交过（幂等拦截）
    AlreadySubmitted,
    /// 本轮已达到 `max_papers` 上限
    LimitReached,
}

impl SkipReason {
    pub fn key(self) -> &'static str {
        match self {
            SkipReason::AlreadySubmitted => "already_submitted",
            SkipReason::LimitReached => "limit_reached",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoSkip {
    pub submission_id: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone)]
pub struct AutoState {
    pub mode: GradingMode,
    pub cfg: AutoGradeConfig,
    pub phase: AutoPhase,
    /// 当前正在处理的卷子标识
    pub submission_id: String,
    /// 本轮已处理（成功 + 失败）的份数，用于 `max_papers` 判定（不含 skip）
    pub handled: u32,
    /// 已提交的 `submission_id`（幂等依据）
    pub submitted_ids: Vec<String>,
    /// 最近一次成功提交的卷子标识。刻意不被 [`reset_paper_fields`] 清除，
    /// 防止页面未跳转时同一份被重复提交。
    pub last_submitted_id: String,
    pub outcomes: Vec<PaperOutcome>,
    pub skips: Vec<AutoSkip>,
    /// 当前这份卷子的模型分数（已清洗），`None` = 还没拿到
    pub last_score: Option<String>,
    pub last_comment: String,
    pub submit_state: SubmitState,
    /// 当前这份卷子的提交尝试次数
    pub submit_attempts: u32,
    /// 已截到、待评分的题目图
    pub paper_base64: Option<String>,
    /// 最近一次动作的可读说明（日志与界面共用）
    pub last_message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoOutcomeKind {
    Done,
    Stopped,
    Error,
}

impl AutoOutcomeKind {
    pub fn key(self) -> &'static str {
        match self {
            AutoOutcomeKind::Done => "done",
            AutoOutcomeKind::Stopped => "stopped",
            AutoOutcomeKind::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutoOutcome {
    pub kind: AutoOutcomeKind,
    pub handled: u32,
    pub outcomes: Vec<PaperOutcome>,
    pub skips: Vec<AutoSkip>,
    /// 已提交份数
    pub submitted: usize,
    /// 中止整轮的原因（仅 `kind == Error` 时有值）
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AutoStepReturn {
    /// 下一步动作。`None` 表示本轮结束（或这一份处理完毕且无后续动作）
    pub step: Option<AutoStep>,
    pub state: AutoState,
    pub outcome: Option<AutoOutcome>,
}

#[derive(Debug, Clone)]
pub struct AutoLoopResult {
    pub final_state: AutoState,
    pub outcome: AutoOutcome,
    pub steps: Vec<AutoStep>,
}

/* --------------------------------------------------------- 配置派生 */

/// 提交后等待下一份卷子的默认超时。60s 是"网络慢"与"真的没有下一份"的折中。
pub const DEFAULT_NEXT_PAPER_TIMEOUT_MS: u64 = 60_000;

/// 同一份卷子允许的提交尝试上限。超过就判这一份失败，避免反复点提交按钮。
pub const MAX_SUBMIT_ATTEMPTS: u32 = 2;

/// 节流抖动系数 ±20%，降低固定节奏被平台风控识别的概率。
pub const THROTTLE_JITTER: f64 = 0.2;

/// 该模式是否允许写分数框。`standard` 只评分不填分。
pub fn mode_fills(mode: GradingMode) -> bool {
    mode != GradingMode::Standard
}

/// 该模式是否允许点提交按钮。
///
/// **只有 `top`。** 这是安全不变量的**单一守卫点**：任何产生 `Submit` 步骤的
/// 分支都必须先过它。
pub fn mode_submits(mode: GradingMode) -> bool {
    mode == GradingMode::Top
}

fn valid_pick(p: Option<&PickResult>) -> bool {
    matches!(p, Some(pick) if pick.top_x.is_finite() && pick.top_y.is_finite())
}

/// 收集拾取配置里缺失的必填项。开工前查一次，缺了就整轮中止。
///
/// 坐标非法（NaN/Infinity）也算缺失，避免后续动作全失败且误导排查方向。
pub fn missing_picks(
    picks: &std::collections::HashMap<PickKind, PickResult>,
    mode: GradingMode,
) -> Vec<PickKind> {
    let mut missing = Vec::new();
    if mode_fills(mode) && !valid_pick(picks.get(&PickKind::ScoreInput)) {
        missing.push(PickKind::ScoreInput);
    }
    if mode_submits(mode) && !valid_pick(picks.get(&PickKind::SubmitButton)) {
        missing.push(PickKind::SubmitButton);
    }
    missing
}

fn pick_key(kind: PickKind) -> &'static str {
    match kind {
        PickKind::QuestionRegion => "questionRegion",
        PickKind::ScoreInput => "scoreInput",
        PickKind::SubmitButton => "submitButton",
    }
}

pub fn initial_auto_state(cfg: AutoGradeConfig) -> AutoState {
    let mode = cfg.mode;
    AutoState {
        mode,
        cfg,
        phase: AutoPhase::Idle,
        submission_id: String::new(),
        handled: 0,
        submitted_ids: Vec::new(),
        last_submitted_id: String::new(),
        outcomes: Vec::new(),
        skips: Vec::new(),
        last_score: None,
        last_comment: String::new(),
        submit_state: SubmitState::Idle,
        submit_attempts: 0,
        paper_base64: None,
        last_message: String::new(),
    }
}

/* ---------------------------------------------------- 内部小工具 */

/// 从拾取结果取顶层坐标；坐标非法返回 `None`，而不是当成 `(0, 0)` 点下去。
fn top_point(p: Option<&PickResult>) -> Option<(f64, f64)> {
    let pick = p?;
    if !pick.top_x.is_finite() || !pick.top_y.is_finite() {
        return None;
    }
    Some((pick.top_x, pick.top_y))
}

fn effective_max_papers(cfg: &AutoGradeConfig) -> u32 {
    if cfg.mode == GradingMode::Trial {
        1
    } else {
        cfg.max_papers
    }
}

/// 一份卷子失败后：等一个带抖动的间隔，再回到等下一份。
fn retry_after_failed(state: AutoState, rng: &mut impl FnMut() -> f64) -> AutoStepReturn {
    let ms = throttled_delay(state.cfg.throttle_ms, THROTTLE_JITTER, rng);
    AutoStepReturn {
        step: Some(AutoStep::Wait { ms }),
        state,
        outcome: None,
    }
}

/// 结束本轮。
fn end_run(
    mut state: AutoState,
    kind: AutoOutcomeKind,
    message: impl Into<String>,
    error: Option<String>,
) -> AutoStepReturn {
    state.phase = AutoPhase::Done;
    state.last_message = message.into();
    let outcome = AutoOutcome {
        kind,
        handled: state.handled,
        outcomes: state.outcomes.clone(),
        skips: state.skips.clone(),
        submitted: state.submitted_ids.len(),
        error,
    };
    AutoStepReturn {
        step: None,
        state,
        outcome: Some(outcome),
    }
}

/// 清掉"当前这份卷子"的临时状态。
///
/// 刻意**不清** `last_submitted_id` 与 `submitted_ids`：它们是跨份的幂等判据。
fn reset_paper_fields(state: &mut AutoState) {
    state.submission_id.clear();
    state.last_score = None;
    state.last_comment.clear();
    state.paper_base64 = None;
    state.submit_state = SubmitState::Idle;
    state.submit_attempts = 0;
}

/// 记一份失败并回到等待阶段（单份隔离）。
fn fail_paper(mut state: AutoState, err: ClassifiedError, detail: &str) -> AutoState {
    let sub_id = if state.submission_id.is_empty() {
        "(未识别)".to_string()
    } else {
        state.submission_id.clone()
    };
    let outcome = PaperOutcome {
        submission_id: sub_id,
        ok: false,
        error_kind: Some(err.kind),
        submitted: false,
    };
    reset_paper_fields(&mut state);
    state.phase = AutoPhase::Resetting;
    state.outcomes.push(outcome);
    state.handled += 1;
    state.last_message = format!("{}（{}）—— {}", err.message, detail, err.action);
    state
}

fn succeed_paper(mut state: AutoState, message: &str) -> AutoState {
    let submitted = state.submitted_ids.contains(&state.submission_id);
    let sub_id = if state.submission_id.is_empty() {
        "(未识别)".to_string()
    } else {
        state.submission_id.clone()
    };
    let outcome = PaperOutcome {
        submission_id: sub_id,
        ok: true,
        error_kind: None,
        submitted,
    };
    reset_paper_fields(&mut state);
    state.phase = AutoPhase::Resetting;
    state.outcomes.push(outcome);
    state.handled += 1;
    state.last_message = format!("{message}（第 {} 份）", state.handled);
    state
}

/* --------------------------------------------------------- 主状态机 */

/// 推进一步（确定性默认：`rng` 固定返回 `0.5`，无随机抖动）。
///
/// 生产薄绑定请调用 [`next_auto_step_with_rng`] 并传入随机源以启用 ±20% 节流抖动。
pub fn next_auto_step(state: AutoState, prev: Option<&AutoStepResult>) -> AutoStepReturn {
    next_auto_step_with_rng(state, prev, &mut || 0.5)
}

/// 推进一步，可注入节流抖动随机源。
///
/// `prev` 为上一步动作的执行结果；首次推进传 `None`，此时只做开工前检查
/// 并给出第一个动作。
pub fn next_auto_step_with_rng(
    mut state: AutoState,
    prev: Option<&AutoStepResult>,
    rng: &mut impl FnMut() -> f64,
) -> AutoStepReturn {
    // ── 开工前检查：缺拾取配置是"注定失败"，必须整轮中止
    if state.phase == AutoPhase::Idle {
        let missing = missing_picks(&state.cfg.picks, state.cfg.mode);
        if !missing.is_empty() {
            let labels = missing.iter().map(|m| m.label()).collect::<Vec<_>>().join("、");
            let keys = missing.iter().map(|m| pick_key(*m)).collect::<Vec<_>>().join(",");
            return end_run(
                state,
                AutoOutcomeKind::Error,
                format!("缺少必要配置：{labels}。请先完成拾取再启动连续阅卷。"),
                Some(format!("missing_picks:{keys}")),
            );
        }
        let max_limit = effective_max_papers(&state.cfg);
        if max_limit > 0 && state.handled >= max_limit {
            let msg = if state.cfg.mode == GradingMode::Trial {
                "试运行已完成 1 份验证。".to_string()
            } else {
                format!("已达到设定的 {} 份上限。", state.cfg.max_papers)
            };
            return end_run(state, AutoOutcomeKind::Done, msg, None);
        }
        // 第一份也先等一等：页面没加载好就截图会拿到空白图
        let ms = throttled_delay(state.cfg.throttle_ms, THROTTLE_JITTER, rng);
        state.phase = AutoPhase::Settling;
        state.last_message = format!("启动连续阅卷（{} 模式）。", state.cfg.mode.key());
        return AutoStepReturn {
            step: Some(AutoStep::Wait { ms }),
            state,
            outcome: None,
        };
    }

    // ── 等待阶段（开工前 / 份间重置）
    if matches!(state.phase, AutoPhase::Settling | AutoPhase::Resetting) {
        if let Some(p) = prev {
            if !matches!(p, AutoStepResult::Wait) {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：等待时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            }
        }
        let timeout_ms = state.cfg.next_paper_timeout_ms;
        state.phase = AutoPhase::AwaitingPaper;
        state.last_message = "等待可批阅的卷子…".to_string();
        return AutoStepReturn {
            step: Some(AutoStep::AwaitNextPaper { timeout_ms }),
            state,
            outcome: None,
        };
    }

    match state.phase {
        AutoPhase::AwaitingPaper => {
            let Some(p) = prev else {
                let timeout_ms = state.cfg.next_paper_timeout_ms;
                state.last_message = "等待下一份可批阅的卷子…".to_string();
                return AutoStepReturn {
                    step: Some(AutoStep::AwaitNextPaper { timeout_ms }),
                    state,
                    outcome: None,
                };
            };
            let AutoStepResult::AwaitNextPaper { appeared } = p else {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：等待卷子时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            };
            if !*appeared {
                let secs = ((state.cfg.next_paper_timeout_ms as f64 / 1000.0) + 0.5).floor() as u64;
                return end_run(
                    state,
                    AutoOutcomeKind::Done,
                    format!("等待 {secs} 秒仍未见新卷子，本轮结束。"),
                    None,
                );
            }
            // 与旧版相比，这里对 trial 同样执行 max_limit=1，防止试运行模式
            // 在页面持续出现新卷子时进入第 2 份。
            let max_limit = effective_max_papers(&state.cfg);
            if max_limit > 0 && state.handled >= max_limit {
                let msg = if state.cfg.mode == GradingMode::Trial {
                    "试运行已完成 1 份验证。".to_string()
                } else {
                    format!("已达到设定的 {} 份上限。", state.cfg.max_papers)
                };
                return end_run(state, AutoOutcomeKind::Done, msg, None);
            }
            state.phase = AutoPhase::Identifying;
            state.last_message = "识别当前卷子…".to_string();
            AutoStepReturn {
                step: Some(AutoStep::CollectPaper),
                state,
                outcome: None,
            }
        }

        AutoPhase::Identifying => {
            let Some(p) = prev else {
                return AutoStepReturn {
                    step: Some(AutoStep::CollectPaper),
                    state,
                    outcome: None,
                };
            };
            let AutoStepResult::CollectPaper { paper_id } = p else {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：识别卷子时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            };
            let trimmed = paper_id.trim().to_string();
            state.submission_id = trimmed.clone();

            // 幂等：这份和刚提交过的那份是同一个 → 跳过，不重复提交。
            // 不计入 handled，避免 max_papers 提前到点少批卷子。
            if !trimmed.is_empty() && trimmed == state.last_submitted_id {
                let ms = throttled_delay(state.cfg.throttle_ms, THROTTLE_JITTER, rng);
                reset_paper_fields(&mut state);
                state.phase = AutoPhase::Resetting;
                state.skips.push(AutoSkip {
                    submission_id: trimmed.clone(),
                    reason: SkipReason::AlreadySubmitted,
                });
                state.last_message = format!("跳过刚提交过的「{trimmed}」，避免重复提交。");
                return AutoStepReturn {
                    step: Some(AutoStep::Wait { ms }),
                    state,
                    outcome: None,
                };
            }

            state.phase = AutoPhase::Capturing;
            state.last_message = "截取题目区域…".to_string();
            AutoStepReturn {
                step: Some(AutoStep::CaptureQuestion),
                state,
                outcome: None,
            }
        }

        AutoPhase::Capturing => {
            let Some(p) = prev else {
                return AutoStepReturn {
                    step: Some(AutoStep::CaptureQuestion),
                    state,
                    outcome: None,
                };
            };
            let AutoStepResult::CaptureQuestion { base64, error, .. } = p else {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：截图时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            };
            let Some(img) = base64.as_deref().filter(|s| !s.is_empty()) else {
                let detail = error.as_deref().unwrap_or("截图返回空");
                let failed = fail_paper(
                    state,
                    classify_error("ELEMENT_NOT_FOUND: 题目区域截图失败（元素不可用/不可见）"),
                    detail,
                );
                return retry_after_failed(failed, rng);
            };
            let img_owned = img.to_string();
            state.phase = AutoPhase::Grading;
            state.paper_base64 = Some(img_owned.clone());
            state.last_message = if mode_fills(state.cfg.mode) {
                "调用 AI 评分…".to_string()
            } else {
                "调用 AI 评分（仅评分模式）…".to_string()
            };
            AutoStepReturn {
                step: Some(AutoStep::Grade { paper_base64: img_owned }),
                state,
                outcome: None,
            }
        }

        AutoPhase::Grading => {
            let Some(p) = prev else {
                let paper_base64 = state.paper_base64.clone().unwrap_or_default();
                return AutoStepReturn {
                    step: Some(AutoStep::Grade { paper_base64 }),
                    state,
                    outcome: None,
                };
            };
            let AutoStepResult::Grade { ok, grade, error } = p else {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：评分时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            };
            if !*ok {
                let detail = error.as_deref().unwrap_or("AI 评分失败");
                let failed = fail_paper(state, classify_error("AI_FAILED"), detail);
                return retry_after_failed(failed, rng);
            }
            let Some(grade) = grade else {
                let detail = error.as_deref().unwrap_or("AI 评分失败");
                let failed = fail_paper(state, classify_error("AI_FAILED"), detail);
                return retry_after_failed(failed, rng);
            };

            if grade.paper_state == Some(PaperState::TaskFinished) {
                return end_run(
                    state,
                    AutoOutcomeKind::Done,
                    "阅卷平台画面为任务完成或无待阅卷指示图，连续批改已安全停止。",
                    None,
                );
            }

            // ★ 安全门：图片质量不合格 → 拒绝填分（绝不能把"没评分"当 0 分）
            if grade.ungradable == Some(true) {
                let detail = grade
                    .warnings
                    .first()
                    .map(String::as_str)
                    .unwrap_or("图片质量不合格");
                let failed = fail_paper(
                    state,
                    classify_error("VALUE_UNREADABLE: 图片质量不合格，拒绝填分"),
                    detail,
                );
                return retry_after_failed(failed, rng);
            }

            let score = clean_score_text(&grade.score.to_string());
            state.last_score = Some(score.clone());
            state.last_comment = grade.comment.clone();
            state.last_message = format!("模型给分 {score}。");

            // standard 模式：到此为止，只评分不填分
            if !mode_fills(state.cfg.mode) {
                let next = succeed_paper(state, "评分完成，未填分。");
                return AutoStepReturn {
                    step: None,
                    state: next,
                    outcome: None,
                };
            }

            // 稳健模式：填分前先让老师过一眼
            if state.cfg.mode == GradingMode::Steady {
                state.phase = AutoPhase::AwaitingConfirm;
                return AutoStepReturn {
                    step: Some(AutoStep::AwaitConfirm {
                        reason: format!("模型给分 {score}，确认后填入平台（不会自动提交）。"),
                    }),
                    state,
                    outcome: None,
                };
            }

            let Some((x, y)) = top_point(state.cfg.picks.get(&PickKind::ScoreInput)) else {
                let failed = fail_paper(state, classify_error("PICK_MISSING"), "分数框坐标无效");
                return retry_after_failed(failed, rng);
            };
            state.phase = AutoPhase::Filling;
            AutoStepReturn {
                step: Some(AutoStep::FillScore { score, x, y }),
                state,
                outcome: None,
            }
        }

        AutoPhase::AwaitingConfirm => {
            let Some(p) = prev else {
                let score_disp = state.last_score.as_deref().unwrap_or("?");
                return AutoStepReturn {
                    step: Some(AutoStep::AwaitConfirm {
                        reason: format!("模型给分 {score_disp}，确认后继续。"),
                    }),
                    state,
                    outcome: None,
                };
            };
            let AutoStepResult::Confirm { ok } = p else {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：等待确认时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            };
            if !*ok {
                let failed = fail_paper(state, classify_error("CANCELLED: 老师未确认"), "跳过这份");
                return retry_after_failed(failed, rng);
            }
            // 注意：这里用 mode_fills 而不是 mode_submits；steady 确认后应填分但不提交。
            if !mode_fills(state.cfg.mode) {
                let next = succeed_paper(state, "老师已确认（仅评分模式，不填分）。");
                return AutoStepReturn {
                    step: None,
                    state: next,
                    outcome: None,
                };
            }
            let Some((x, y)) = top_point(state.cfg.picks.get(&PickKind::ScoreInput)) else {
                let failed = fail_paper(state, classify_error("PICK_MISSING"), "分数框坐标无效");
                return retry_after_failed(failed, rng);
            };
            let score = state.last_score.clone().unwrap_or_default();
            state.phase = AutoPhase::Filling;
            AutoStepReturn {
                step: Some(AutoStep::FillScore { score, x, y }),
                state,
                outcome: None,
            }
        }

        AutoPhase::Filling => {
            let Some(p) = prev else {
                let Some((x, y)) = top_point(state.cfg.picks.get(&PickKind::ScoreInput)) else {
                    let failed = fail_paper(state, classify_error("PICK_MISSING"), "分数框坐标无效");
                    return retry_after_failed(failed, rng);
                };
                let score = state.last_score.clone().unwrap_or_default();
                return AutoStepReturn {
                    step: Some(AutoStep::FillScore { score, x, y }),
                    state,
                    outcome: None,
                };
            };
            let AutoStepResult::FillScore { state: fill_state } = p else {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：填分时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            };
            if fill_state.phase != FillPhase::Done {
                let verdict = fill_state.last_check.as_ref().map(|c| c.verdict);
                let err = if matches!(verdict, Some(FillVerdict::Unreadable | FillVerdict::Empty)) {
                    classify_error("VALUE_UNREADABLE: 回读不到值或写入未生效")
                } else {
                    classify_error("VALUE_MISMATCH: 填分后回读未能确认")
                };
                let detail = fill_state
                    .last_check
                    .as_ref()
                    .map(|c| c.message.as_str())
                    .unwrap_or("回读未能确认写入");
                let failed = fail_paper(state, err, detail);
                return retry_after_failed(failed, rng);
            }

            // ★ 安全不变量：只有 top 模式提交
            if !mode_submits(state.cfg.mode) {
                let msg = if state.cfg.mode == GradingMode::Trial {
                    "试运行成功：第 1 份已完成评分与填分验证，未提交。"
                } else {
                    "分数已填入，未提交（需人工提交）。"
                };
                let next = succeed_paper(state, msg);
                return AutoStepReturn {
                    step: None,
                    state: next,
                    outcome: None,
                };
            }

            let Some((x, y)) = top_point(state.cfg.picks.get(&PickKind::SubmitButton)) else {
                let failed = fail_paper(state, classify_error("PICK_MISSING"), "提交按钮坐标无效");
                return retry_after_failed(failed, rng);
            };

            // ★ 安全不变量：同一份永不提交两次
            let submitted_set: BTreeSet<String> = state.submitted_ids.iter().cloned().collect();
            if !can_submit(SubmitState::Idle, &state.submission_id, &submitted_set) {
                let sub_disp = if state.submission_id.is_empty() {
                    "(未识别)".to_string()
                } else {
                    state.submission_id.clone()
                };
                let failed = fail_paper(
                    state,
                    classify_error("SUBMIT_FAILED: 该份已在本次运行中提交过，拒绝重复提交"),
                    &format!("submissionId={sub_disp}"),
                );
                return retry_after_failed(failed, rng);
            }

            state.phase = AutoPhase::Submitting;
            state.submit_state = next_submit_state(SubmitState::Idle, SubmitEvent::Start);
            state.submit_attempts += 1;
            state.last_message = "点击提交…".to_string();
            AutoStepReturn {
                step: Some(AutoStep::Submit { x, y }),
                state,
                outcome: None,
            }
        }

        AutoPhase::Submitting => {
            let Some(p) = prev else {
                let Some((x, y)) = top_point(state.cfg.picks.get(&PickKind::SubmitButton)) else {
                    let failed = fail_paper(state, classify_error("PICK_MISSING"), "提交按钮坐标无效");
                    return retry_after_failed(failed, rng);
                };
                return AutoStepReturn {
                    step: Some(AutoStep::Submit { x, y }),
                    state,
                    outcome: None,
                };
            };
            let AutoStepResult::Submit { ok, error } = p else {
                let kind = p.kind();
                return end_run(
                    state,
                    AutoOutcomeKind::Error,
                    format!("状态与动作不匹配：提交时收到 {kind}。"),
                    Some("step_mismatch".to_string()),
                );
            };

            if *ok {
                if !state.submission_id.is_empty() {
                    state.submitted_ids.push(state.submission_id.clone());
                    state.last_submitted_id = state.submission_id.clone();
                }
                state.submit_state = next_submit_state(state.submit_state, SubmitEvent::Ok);
                let sub_disp = if state.submission_id.is_empty() {
                    "(未识别)".to_string()
                } else {
                    state.submission_id.clone()
                };
                let msg = format!("已提交「{sub_disp}」。");
                let ms = throttled_delay(state.cfg.throttle_ms, THROTTLE_JITTER, rng);
                let next = succeed_paper(state, &msg);
                return AutoStepReturn {
                    step: Some(AutoStep::Wait { ms }),
                    state: next,
                    outcome: None,
                };
            }

            let raw_err = error.as_deref().unwrap_or("SUBMIT_FAILED");
            let err = classify_error(raw_err);
            state.submit_state = next_submit_state(state.submit_state, SubmitEvent::Fail);
            if err.fatal || state.submit_attempts >= MAX_SUBMIT_ATTEMPTS {
                let fallback = format!("提交失败（已尝试 {} 次，不再重试）", state.submit_attempts);
                let detail = error.as_deref().unwrap_or(&fallback);
                let failed = fail_paper(state, err, detail);
                return retry_after_failed(failed, rng);
            }
            let Some((x, y)) = top_point(state.cfg.picks.get(&PickKind::SubmitButton)) else {
                let failed = fail_paper(state, classify_error("PICK_MISSING"), "提交按钮坐标无效");
                return retry_after_failed(failed, rng);
            };
            state.submit_attempts += 1;
            state.last_message = format!("{}，第 {} 次重试。", err.message, state.submit_attempts);
            AutoStepReturn {
                step: Some(AutoStep::Submit { x, y }),
                state,
                outcome: None,
            }
        }

        AutoPhase::Done => end_run(state, AutoOutcomeKind::Done, "本轮已结束。", None),

        // 已在上方处理
        AutoPhase::Idle | AutoPhase::Settling | AutoPhase::Resetting => unreachable!(),
    }
}

/* ------------------------------------------------- 便捷：跑到结束 */

/// 请求停止：由薄绑定在收到停止请求时调用，状态机据此转向 `Idle`。
pub fn stop_auto_state(mut state: AutoState) -> AutoState {
    state.phase = AutoPhase::Idle;
    state.last_message = "已被用户停止。".to_string();
    state
}

/// 把整轮跑完（供测试与无副作用模拟使用）。
pub fn run_auto_loop(
    state: AutoState,
    mut execute: impl FnMut(&AutoStep, &AutoState) -> AutoStepResult,
    max_steps: usize,
) -> AutoLoopResult {
    let mut steps = Vec::new();
    let mut cur = state;
    let mut prev: Option<AutoStepResult> = None;
    let mut idle_rounds = 0u32;

    for _ in 0..max_steps {
        let r = next_auto_step(cur, prev.as_ref());
        cur = r.state;

        // 先判 outcome，避免终态被当成无动作继续循环
        if let Some(outcome) = r.outcome {
            return AutoLoopResult {
                final_state: cur,
                outcome,
                steps,
            };
        }

        let Some(step) = r.step else {
            prev = None;
            idle_rounds += 1;
            if idle_rounds > 4 {
                let outcome = AutoOutcome {
                    kind: AutoOutcomeKind::Error,
                    handled: cur.handled,
                    outcomes: cur.outcomes.clone(),
                    skips: cur.skips.clone(),
                    submitted: cur.submitted_ids.len(),
                    error: Some(format!("连续 {idle_rounds} 轮既无动作也无结果，状态机卡住了（这本身是个 bug）")),
                };
                return AutoLoopResult {
                    final_state: cur,
                    outcome,
                    steps,
                };
            }
            continue;
        };

        idle_rounds = 0;
        let result = execute(&step, &cur);
        steps.push(step);
        prev = Some(result);
    }

    let outcome = AutoOutcome {
        kind: AutoOutcomeKind::Error,
        handled: cur.handled,
        outcomes: cur.outcomes.clone(),
        skips: cur.skips.clone(),
        submitted: cur.submitted_ids.len(),
        error: Some(format!("状态机在 {max_steps} 步内未结束，已强制停止（这本身是个 bug）")),
    };
    AutoLoopResult {
        final_state: cur,
        outcome,
        steps,
    }
}

/// 填分动作的便捷构造器，给薄绑定用。
pub fn fill_config_of(score: &str, x: f64, y: f64) -> (FillState, FillConfig) {
    let cfg = FillConfig::at(x, y);
    let state = initial_fill_state(score, &cfg);
    (state, cfg)
}

/* --------------------------------------------------------- 单元测试 */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AutoGradeQuestion, BrowserKernel, PickMode};
    use std::collections::HashMap;

    fn mk_pick(kind: PickKind, x: f64, y: f64) -> PickResult {
        PickResult {
            kind,
            mode: PickMode::Element,
            top_x: x,
            top_y: y,
            local_x: x,
            local_y: y,
            frame_path: vec![],
            selector: Some(format!("#{}", pick_key(kind))),
            candidates: None,
            width: 120.0,
            height: 28.0,
            tag: Some("input".to_string()),
            in_iframe: false,
            picked_at: 1_700_000_000_000,
        }
    }

    fn mk_cfg(mode: GradingMode) -> AutoGradeConfig {
        let mut picks = HashMap::new();
        picks.insert(PickKind::ScoreInput, mk_pick(PickKind::ScoreInput, 500.0, 300.0));
        picks.insert(PickKind::SubmitButton, mk_pick(PickKind::SubmitButton, 900.0, 700.0));
        picks.insert(PickKind::QuestionRegion, mk_pick(PickKind::QuestionRegion, 400.0, 200.0));
        AutoGradeConfig {
            page_url: "https://platform.example.com/grade".to_string(),
            kernel: BrowserKernel::Chrome,
            mode,
            question_id: "Q17".to_string(),
            question: AutoGradeQuestion {
                stem: "计算碳酸钙的摩尔质量".to_string(),
                full_score: 10.0,
                reference_answer: "100 g/mol".to_string(),
                scoring_points: vec!["写出公式".to_string(), "代入计算".to_string()],
                subject: None,
            },
            picks,
            throttle_ms: 0,
            max_papers: 0,
            next_paper_timeout_ms: DEFAULT_NEXT_PAPER_TIMEOUT_MS,
        }
    }

    fn mk_grade(score: f64) -> GradeResult {
        GradeResult {
            score,
            comment: "步骤基本完整".to_string(),
            hit_points: vec!["写出公式".to_string()],
            missed_points: vec!["代入计算".to_string()],
            confidence: 0.9,
            review_requested: false,
            warnings: vec![],
            paper_state: None,
            sub_scores: None,
            transcripts: None,
            math_expression: None,
            math_integrity: None,
            ungradable: None,
            prompt_version: "v1".to_string(),
            prompt_hash: "abc".to_string(),
            ensemble: None,
        }
    }

    fn done_fill(score: &str) -> FillState {
        let mut st = initial_fill_state(score, &FillConfig::at(500.0, 300.0));
        st.phase = FillPhase::Done;
        st.attempts = 1;
        st
    }

    fn failed_fill(score: &str, verdict: FillVerdict, msg: &str) -> FillState {
        let mut st = initial_fill_state(score, &FillConfig::at(500.0, 300.0));
        st.phase = FillPhase::GaveUp;
        st.attempts = 3;
        st.last_check = Some(FillCheck {
            verdict,
            expected: score.to_string(),
            actual: Some(String::new()),
            message: msg.to_string(),
        });
        st
    }

    struct Scenario {
        papers: usize,
        submit_ok: bool,
        submit_error: Option<&'static str>,
        submit_ok_on_attempt: Option<usize>,
        grade_ok: bool,
        grade_score: f64,
        ungradable: bool,
        task_finished_on: Option<usize>,
        capture_ok: bool,
        fill_ok: bool,
        fill_fail_verdict: FillVerdict,
        confirm_ok: bool,
        ids: Vec<&'static str>,
    }

    impl Default for Scenario {
        fn default() -> Self {
            Self {
                papers: 1,
                submit_ok: true,
                submit_error: None,
                submit_ok_on_attempt: None,
                grade_ok: true,
                grade_score: 6.0,
                ungradable: false,
                task_finished_on: None,
                capture_ok: true,
                fill_ok: true,
                fill_fail_verdict: FillVerdict::Empty,
                confirm_ok: true,
                ids: vec!["S-001", "S-002", "S-003"],
            }
        }
    }

    struct RunStats {
        res: AutoLoopResult,
        submit_count: usize,
        fill_count: usize,
        grade_count: usize,
        filled_scores: Vec<String>,
    }

    fn run_scenario(sc: Scenario, cfg: AutoGradeConfig) -> RunStats {
        let mut paper_index = 0usize;
        let mut submit_count = 0usize;
        let mut fill_count = 0usize;
        let mut grade_count = 0usize;
        let mut filled_scores = Vec::new();

        let res = run_auto_loop(
            initial_auto_state(cfg),
            |step, _state| match step {
                AutoStep::Wait { .. } => AutoStepResult::Wait,
                AutoStep::AwaitNextPaper { .. } => {
                    if paper_index < sc.papers {
                        paper_index += 1;
                        AutoStepResult::AwaitNextPaper { appeared: true }
                    } else {
                        AutoStepResult::AwaitNextPaper { appeared: false }
                    }
                }
                AutoStep::CollectPaper => {
                    let idx = paper_index.saturating_sub(1).min(sc.ids.len() - 1);
                    AutoStepResult::CollectPaper {
                        paper_id: sc.ids[idx].to_string(),
                    }
                }
                AutoStep::CaptureQuestion => {
                    if sc.capture_ok {
                        AutoStepResult::CaptureQuestion {
                            base64: Some("BASE64DEMO".to_string()),
                            error: None,
                            quality: None,
                        }
                    } else {
                        AutoStepResult::CaptureQuestion {
                            base64: None,
                            error: Some("截图失败：元素不可用".to_string()),
                            quality: None,
                        }
                    }
                }
                AutoStep::Grade { .. } => {
                    grade_count += 1;
                    if !sc.grade_ok {
                        return AutoStepResult::Grade {
                            ok: false,
                            grade: None,
                            error: Some("评分失败：上游 500".to_string()),
                        };
                    }
                    if sc.task_finished_on == Some(grade_count) {
                        let mut g = mk_grade(0.0);
                        g.paper_state = Some(PaperState::TaskFinished);
                        return AutoStepResult::Grade {
                            ok: true,
                            grade: Some(g),
                            error: None,
                        };
                    }
                    if sc.ungradable {
                        let mut g = mk_grade(0.0);
                        g.confidence = 0.0;
                        g.review_requested = true;
                        g.warnings = vec!["题目区域逻辑尺寸仅 120×60，文字无法辨认".to_string()];
                        g.hit_points.clear();
                        g.missed_points.clear();
                        g.ungradable = Some(true);
                        return AutoStepResult::Grade {
                            ok: true,
                            grade: Some(g),
                            error: None,
                        };
                    }
                    AutoStepResult::Grade {
                        ok: true,
                        grade: Some(mk_grade(sc.grade_score)),
                        error: None,
                    }
                }
                AutoStep::AwaitConfirm { .. } => AutoStepResult::Confirm { ok: sc.confirm_ok },
                AutoStep::FillScore { score, .. } => {
                    fill_count += 1;
                    filled_scores.push(score.clone());
                    let st = if sc.fill_ok {
                        done_fill(score)
                    } else {
                        failed_fill(score, sc.fill_fail_verdict, "回读为空")
                    };
                    AutoStepResult::FillScore { state: st }
                }
                AutoStep::Submit { .. } => {
                    submit_count += 1;
                    let ok = match sc.submit_ok_on_attempt {
                        Some(n) => submit_count == n + 1,
                        None => sc.submit_ok,
                    };
                    if ok {
                        AutoStepResult::Submit { ok: true, error: None }
                    } else {
                        AutoStepResult::Submit {
                            ok: false,
                            error: Some(sc.submit_error.unwrap_or("SUBMIT_FAILED: 平台返回 500").to_string()),
                        }
                    }
                }
            },
            512,
        );

        RunStats {
            res,
            submit_count,
            fill_count,
            grade_count,
            filled_scores,
        }
    }

    fn kinds_of(steps: &[AutoStep]) -> Vec<&'static str> {
        steps.iter().map(AutoStep::kind).collect()
    }

    #[test]
    fn mode_capability_matrix() {
        assert!(!mode_fills(GradingMode::Standard));
        assert!(mode_fills(GradingMode::Steady));
        assert!(mode_fills(GradingMode::Trial));
        assert!(mode_fills(GradingMode::Top));

        assert!(!mode_submits(GradingMode::Standard));
        assert!(!mode_submits(GradingMode::Steady));
        assert!(!mode_submits(GradingMode::Trial));
        assert!(mode_submits(GradingMode::Top));
    }

    #[test]
    fn missing_picks_checks_mode_and_finite_coords() {
        let empty = HashMap::new();
        assert_eq!(missing_picks(&empty, GradingMode::Top), vec![PickKind::ScoreInput, PickKind::SubmitButton]);
        assert_eq!(missing_picks(&empty, GradingMode::Standard), vec![]);
        assert_eq!(missing_picks(&empty, GradingMode::Steady), vec![PickKind::ScoreInput]);
        assert_eq!(missing_picks(&empty, GradingMode::Trial), vec![PickKind::ScoreInput]);

        let mut cfg = mk_cfg(GradingMode::Top);
        assert!(missing_picks(&cfg.picks, GradingMode::Top).is_empty());

        cfg.picks.get_mut(&PickKind::ScoreInput).unwrap().top_x = f64::NAN;
        assert!(missing_picks(&cfg.picks, GradingMode::Top).contains(&PickKind::ScoreInput));

        cfg.picks.get_mut(&PickKind::SubmitButton).unwrap().top_y = f64::INFINITY;
        assert!(missing_picks(&cfg.picks, GradingMode::Top).contains(&PickKind::SubmitButton));
    }

    #[test]
    fn standard_mode_never_fills_or_submits() {
        let s = run_scenario(Scenario { papers: 3, ..Default::default() }, mk_cfg(GradingMode::Standard));
        let k = kinds_of(&s.res.steps);
        assert!(!k.contains(&"submit"));
        assert!(!k.contains(&"fillScore"));
        assert_eq!(s.submit_count, 0);
        assert_eq!(s.fill_count, 0);
        assert_eq!(s.grade_count, 3);
        assert_eq!(s.res.outcome.kind, AutoOutcomeKind::Done);
        assert_eq!(s.res.outcome.handled, 3);
    }

    #[test]
    fn steady_mode_fills_after_confirm_but_never_submits() {
        let s = run_scenario(
            Scenario { papers: 2, confirm_ok: true, ..Default::default() },
            mk_cfg(GradingMode::Steady),
        );
        let k = kinds_of(&s.res.steps);
        assert!(k.contains(&"awaitConfirm"));
        assert!(k.contains(&"fillScore"));
        assert!(!k.contains(&"submit"));
        assert_eq!(s.submit_count, 0);
        assert_eq!(s.fill_count, 2);
        assert_eq!(s.res.outcome.handled, 2);
    }

    #[test]
    fn steady_mode_cancel_records_cancelled_and_isolates() {
        let s = run_scenario(
            Scenario { papers: 1, confirm_ok: false, ..Default::default() },
            mk_cfg(GradingMode::Steady),
        );
        assert_eq!(s.submit_count, 0);
        assert_eq!(s.res.outcome.handled, 1);
        assert!(!s.res.outcome.outcomes[0].ok);
        assert_eq!(s.res.outcome.outcomes[0].error_kind, Some(AutoErrorKind::Cancelled));
    }

    #[test]
    fn trial_mode_stops_after_one_paper_and_never_submits() {
        let s = run_scenario(
            Scenario { papers: 3, ..Default::default() },
            mk_cfg(GradingMode::Trial),
        );
        assert_eq!(s.grade_count, 1);
        assert_eq!(s.fill_count, 1);
        assert_eq!(s.submit_count, 0);
        assert_eq!(s.res.outcome.kind, AutoOutcomeKind::Done);
        assert_eq!(s.res.outcome.handled, 1);
    }

    #[test]
    fn top_mode_submits_each_paper_once_in_order() {
        let s = run_scenario(
            Scenario { papers: 3, ..Default::default() },
            mk_cfg(GradingMode::Top),
        );
        assert_eq!(s.submit_count, 3);
        assert_eq!(s.res.outcome.submitted, 3);
        assert_eq!(s.res.outcome.handled, 3);
        assert_eq!(s.res.outcome.kind, AutoOutcomeKind::Done);

        let k = kinds_of(&s.res.steps);
        let cap = k.iter().position(|x| *x == "captureQuestion").unwrap();
        let grd = k.iter().position(|x| *x == "grade").unwrap();
        let fl = k.iter().position(|x| *x == "fillScore").unwrap();
        let sub = k.iter().position(|x| *x == "submit").unwrap();
        assert!(cap < grd && grd < fl && fl < sub);
    }

    #[test]
    fn missing_picks_aborts_whole_run_immediately() {
        let mut cfg = mk_cfg(GradingMode::Top);
        cfg.picks.clear();
        let s = run_scenario(Scenario { papers: 3, ..Default::default() }, cfg);
        assert_eq!(s.res.outcome.kind, AutoOutcomeKind::Error);
        assert_eq!(s.res.outcome.error.as_deref(), Some("missing_picks:scoreInput,submitButton"));
        assert!(s.res.steps.is_empty());
        assert_eq!(s.submit_count, 0);
    }

    #[test]
    fn idempotency_skips_duplicate_last_submitted_id() {
        let s = run_scenario(
            Scenario { papers: 3, ids: vec!["S-SAME", "S-SAME", "S-SAME"], ..Default::default() },
            mk_cfg(GradingMode::Top),
        );
        assert_eq!(s.submit_count, 1);
        assert_eq!(s.res.outcome.submitted, 1);
        assert_eq!(s.res.outcome.skips.len(), 2);
        assert!(s.res.outcome.skips.iter().all(|sk| sk.reason == SkipReason::AlreadySubmitted));
        assert_eq!(s.res.outcome.handled, 1, "跳过不计入 handled");
    }

    #[test]
    fn max_papers_and_timeout_message() {
        let mut cfg = mk_cfg(GradingMode::Top);
        cfg.max_papers = 2;
        let s = run_scenario(Scenario { papers: 5, ..Default::default() }, cfg);
        assert_eq!(s.res.outcome.handled, 2);
        assert_eq!(s.submit_count, 2);
        assert_eq!(s.res.outcome.kind, AutoOutcomeKind::Done);

        let mut cfg_t = mk_cfg(GradingMode::Top);
        cfg_t.next_paper_timeout_ms = 3000;
        let s_t = run_scenario(Scenario { papers: 1, ..Default::default() }, cfg_t);
        assert!(s_t.res.final_state.last_message.contains("3 秒"));
        assert!(s_t.res.final_state.last_message.contains("未见新卷子"));
    }

    #[test]
    fn single_paper_failure_isolation() {
        let g = run_scenario(Scenario { papers: 3, grade_ok: false, ..Default::default() }, mk_cfg(GradingMode::Top));
        assert_eq!(g.submit_count, 0);
        assert_eq!(g.res.outcome.handled, 3);
        assert!(g.res.outcome.outcomes.iter().all(|o| !o.ok && o.error_kind == Some(AutoErrorKind::AiFailed)));

        let c = run_scenario(Scenario { papers: 2, capture_ok: false, ..Default::default() }, mk_cfg(GradingMode::Standard));
        assert_eq!(c.grade_count, 0);
        assert!(c.res.outcome.outcomes.iter().all(|o| o.error_kind == Some(AutoErrorKind::ElementNotFound)));

        let f = run_scenario(Scenario { papers: 3, fill_ok: false, fill_fail_verdict: FillVerdict::Empty, ..Default::default() }, mk_cfg(GradingMode::Top));
        assert_eq!(f.submit_count, 0);
        assert!(f.res.outcome.outcomes.iter().all(|o| o.error_kind == Some(AutoErrorKind::ValueUnreadable)));

        let fm = run_scenario(Scenario { papers: 1, fill_ok: false, fill_fail_verdict: FillVerdict::Mismatch, ..Default::default() }, mk_cfg(GradingMode::Top));
        assert_eq!(fm.res.outcome.outcomes[0].error_kind, Some(AutoErrorKind::ValueMismatch));
    }

    #[test]
    fn submit_retry_and_limit() {
        let fail = run_scenario(Scenario { papers: 1, submit_ok: false, ..Default::default() }, mk_cfg(GradingMode::Top));
        assert_eq!(fail.submit_count, MAX_SUBMIT_ATTEMPTS as usize);
        assert_eq!(fail.res.outcome.outcomes[0].error_kind, Some(AutoErrorKind::SubmitFailed));
        assert_eq!(fail.res.outcome.submitted, 0);

        let retry_ok = run_scenario(
            Scenario { papers: 1, submit_ok_on_attempt: Some(1), ..Default::default() },
            mk_cfg(GradingMode::Top),
        );
        assert_eq!(retry_ok.submit_count, 2);
        assert_eq!(retry_ok.res.outcome.submitted, 1);
        assert!(retry_ok.res.outcome.outcomes[0].ok);
    }

    #[test]
    fn ungradable_never_fills_or_confirms_or_reports_ai_failed() {
        for mode in [GradingMode::Top, GradingMode::Steady, GradingMode::Standard] {
            let s = run_scenario(
                Scenario { papers: 2, ungradable: true, ..Default::default() },
                mk_cfg(mode),
            );
            assert_eq!(s.fill_count, 0);
            assert_eq!(s.submit_count, 0);
            assert!(!kinds_of(&s.res.steps).contains(&"awaitConfirm"));
            assert_eq!(s.res.outcome.handled, 2);
            assert!(s.res.outcome.outcomes.iter().all(|o| o.error_kind == Some(AutoErrorKind::ValueUnreadable)));
        }
    }

    #[test]
    fn task_finished_stops_run_cleanly() {
        let s = run_scenario(
            Scenario { papers: 5, task_finished_on: Some(2), ..Default::default() },
            mk_cfg(GradingMode::Top),
        );
        assert_eq!(s.res.outcome.kind, AutoOutcomeKind::Done);
        assert_eq!(s.res.outcome.handled, 1);
        assert_eq!(s.submit_count, 1);
        assert!(s.res.final_state.last_message.contains("任务完成"));
    }

    #[test]
    fn contract_settling_mismatch_done_and_score_cleaning() {
        let r = next_auto_step(initial_auto_state(mk_cfg(GradingMode::Top)), None);
        assert_eq!(r.step.as_ref().map(AutoStep::kind), Some("wait"));
        assert_eq!(r.state.phase, AutoPhase::Settling);

        let mut st = initial_auto_state(mk_cfg(GradingMode::Top));
        st.phase = AutoPhase::Capturing;
        let bad = next_auto_step(st, Some(&AutoStepResult::Submit { ok: true, error: None }));
        assert_eq!(bad.outcome.as_ref().map(|o| o.kind), Some(AutoOutcomeKind::Error));
        assert_eq!(bad.outcome.as_ref().and_then(|o| o.error.as_deref()), Some("step_mismatch"));

        let mut done = initial_auto_state(mk_cfg(GradingMode::Top));
        done.phase = AutoPhase::Done;
        for _ in 0..3 {
            let dr = next_auto_step(done, None);
            assert!(dr.step.is_none());
            assert_eq!(dr.outcome.as_ref().map(|o| o.kind), Some(AutoOutcomeKind::Done));
            done = dr.state;
        }

        let sc = run_scenario(Scenario { papers: 1, grade_score: 6.5, ..Default::default() }, mk_cfg(GradingMode::Top));
        assert_eq!(sc.filled_scores, vec!["6.5"]);

        let sc_int = run_scenario(Scenario { papers: 1, grade_score: 10.0, ..Default::default() }, mk_cfg(GradingMode::Top));
        assert_eq!(sc_int.filled_scores, vec!["10"]);
    }

    #[test]
    fn jitter_uses_injected_rng_and_stop_resets_phase() {
        let mut cfg = mk_cfg(GradingMode::Top);
        cfg.throttle_ms = 1000;
        let r_low = next_auto_step_with_rng(initial_auto_state(cfg.clone()), None, &mut || 0.0);
        assert_eq!(r_low.step, Some(AutoStep::Wait { ms: 800 }));
        let r_high = next_auto_step_with_rng(initial_auto_state(cfg), None, &mut || 1.0);
        assert_eq!(r_high.step, Some(AutoStep::Wait { ms: 1200 }));

        let stopped = stop_auto_state(r_low.state);
        assert_eq!(stopped.phase, AutoPhase::Idle);
        assert!(stopped.last_message.contains("停止"));
    }

    #[test]
    fn empty_paper_id_is_not_skipped_and_max_steps_guards_loop() {
        let s = run_scenario(
            Scenario { papers: 2, ids: vec!["", ""], ..Default::default() },
            mk_cfg(GradingMode::Top),
        );
        assert_eq!(s.submit_count, 2, "空标识视为无法幂等，不会误拦");
        assert!(s.res.outcome.skips.is_empty());

        let r = run_auto_loop(
            initial_auto_state(mk_cfg(GradingMode::Top)),
            |step, _| match step {
                AutoStep::Wait { .. } => AutoStepResult::Wait,
                AutoStep::AwaitNextPaper { .. } => AutoStepResult::AwaitNextPaper { appeared: true },
                AutoStep::CollectPaper => AutoStepResult::CollectPaper { paper_id: String::new() },
                AutoStep::CaptureQuestion => AutoStepResult::CaptureQuestion {
                    base64: Some("X".to_string()),
                    error: None,
                    quality: None,
                },
                AutoStep::Grade { .. } => AutoStepResult::Grade {
                    ok: true,
                    grade: Some(mk_grade(5.0)),
                    error: None,
                },
                AutoStep::FillScore { score, .. } => AutoStepResult::FillScore { state: done_fill(score) },
                AutoStep::Submit { .. } => AutoStepResult::Submit { ok: true, error: None },
                AutoStep::AwaitConfirm { .. } => AutoStepResult::Confirm { ok: true },
            },
            20,
        );
        assert_eq!(r.outcome.kind, AutoOutcomeKind::Error);
        assert!(r.outcome.error.as_deref().unwrap_or("").contains("20 步"));
    }
}
