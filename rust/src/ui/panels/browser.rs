//! 浏览器阅卷：布局与结构对齐 Electron 版 `BrowserPanel.tsx`（notice → 阅卷平台 → 元素拾取 → 评分标准 → 批阅模式与运行）。
//! 驱动系统 Chrome/Edge + 原生 CDP；相对 Electron 版是简化流程（安全闸门、OOPIF 拾取、平台改版检测未移植），界面如实标注。

use crate::model::*;
use crate::core::auto_orchestrator::{self, AutoState};
use crate::core::geometry::{FillVerdict, classify_error, throttled_delay, verify_filled_value};
use crate::core::submit_guard::{GuardProbe, GuardState, TransactionalSubmitGuard};
use crate::services::ai;
use crate::services::browser::{BrowserCommand, BrowserEvent, BrowserHandle};
use crate::services::cdp;
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self, NoticeKind};
use crate::ui::GradingApp;
use eframe::egui::{self, CornerRadius, Margin, Response, RichText, Sense, Stroke, Ui};
use sha2::{Digest, Sha256};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(crate) const PRESETS: [(&str, &str, &str, u64); 4] = [
    ("智学网", "teacher.zhixue.com", "科大讯飞智学网：通常采用多重 iframe 嵌套与受控 input 监听。本版仅支持顶层文档拾取；建议节流 1.8s+。", 1800),
    ("好分数 / 易择阅卷", "mark.haofenshu.com", "好分数云阅卷：支持按小题分步打分与总分联动，提交时通常会触发焦点离焦校验；建议节流 2.0s+。", 2000),
    ("七天网络", "www.7net.cc", "七天网络：请填总入口 https://www.7net.cc/ 并在窗口里点「阅卷任务」；直接跳阅卷页会被来源校验拦截。", 1500),
    ("通用 / 其它网阅平台", "", "选择器一律靠拾取取得，不硬编码任何平台选择器；请遵守平台规则与节流要求。", 800),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Idle,
    Capturing,
    Grading,
    Filling,
    Submitting,
    AwaitingConfirm,
    WaitingNext,
}

#[derive(Clone)]
pub struct AiDecision {
    pub score: f64,
    pub comment: String,
    pub grade: GradeResult,
}

#[derive(Clone)]
pub struct PendingFill {
    pub(crate) score_text: String,
    pub(crate) decision: Option<AiDecision>,
    pub(crate) manual: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShotPurpose {
    Manual,
    Cycle,
    /// 填分前重新截图，核对卷面没有变化
    VerifyBeforeFill,
    /// 提交前重新截图，核对卷面没有变化
    VerifyBeforeSubmit,
    /// 点击提交后，用两次采样确认换到了新卷
    NextSample,
    /// 手动填分前先截一张，给当前卷上锁
    ManualArm,
}

/// 提交闸门流程中正在等待的浏览器回复。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GuardStep {
    #[default]
    None,
    /// 已发出 elementFromPoint 预检
    ProbeFill,
    /// 已发出失焦回读
    Readback,
    SubmitReadback,
    /// 已发出提交按钮状态查询
    ProbeSubmit,
    /// 已发出提交点击
    ClickSent,
    /// 等待下一份卷的第一次采样
    WaitNextFirst,
    /// 等待下一份卷的第二次采样
    WaitNextSecond,
}

/// 需要按「操作间隔」延后执行的动作。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Deferred {
    VerifyBeforeFill,
    ProbeFill,
    Fill,
    VerifyBeforeSubmit,
    QueryButton,
    ClickSubmit,
    NextSample,
}

pub struct BrowserState {
    pub handle: Option<BrowserHandle>,
    pub open: bool,
    pub connecting: bool,
    pub url_input: String,
    pub kernel: BrowserKernel,
    pub preset: usize,
    pub snapshot: BrowserStateSnapshot,
    pub mode: GradingMode,
    pub throttle_ms: u64,
    pub max_papers: u32,
    pub next_timeout_ms: u64,
    pub question: AutoGradeQuestion,
    pub score_input_text: String,
    pub last_readback: Option<String>,
    pub shot_b64: Option<String>,
    pub shot_texture: Option<egui::TextureHandle>,
    pub shot_preview: bool,
    pub last_ai: Option<AICallResult>,
    pub ai_rx: Option<mpsc::Receiver<AICallResult>>,
    pub ai_busy: bool,
    pub pending_fill: Option<PendingFill>,
    pub verify_result: Option<(bool, String)>,
    pub confirm_steady: Option<Option<AiDecision>>,
    pub confirm_top: bool,
    pub stage: Stage,
    pub loop_active: bool,
    pub handled: u32,
    pub next_action_at: Option<Instant>,
    pub prev_shot_hash: String,
    pub wait_attempts: u32,
    pub awaiting_fill: bool,
    pub awaiting_submit: bool,
    pub last_poll_at: Instant,
    pub last_error: Option<String>,
    pub shot_purpose: ShotPurpose,
    /// 最近一次「整个视口」截图及其 CSS 尺寸，供新界面的「在截图上点选坐标」使用。
    pub page_shot: Option<PageShot>,
    /// 提交闸门：卷面上锁、派发前预检、失焦回读、预写账本、换卷确认。
    pub guard: TransactionalSubmitGuard,
    pub guard_step: GuardStep,
    /// 当前卷的内容指纹（上锁时写入）
    pub guard_token: String,
    /// 失焦后回读到的值
    pub guard_settled: Option<String>,
    /// 本次填分期望的分数文本
    pub guard_expected: String,
    /// 停机原因（给界面看）
    pub guard_halted_text: String,
    /// 待按操作间隔执行的动作
    pub deferred: Option<Deferred>,
    /// 上一次浏览器动作的时间（操作间隔从这里起算）
    pub last_action_at: Option<Instant>,
    /// 换卷确认时的第一次采样指纹
    pub next_sample: Option<String>,
    /// 点击提交后等待确认换卷的截止时间
    pub wait_next_deadline: Option<Instant>,
    /// 连续阅卷状态机（提供模式守卫、开工前缺项校验、跨份 submitted_ids/last_submitted_id）
    pub orchestrator: Option<AutoState>,
    /// 轻量随机源状态，供节流 ±20% 抖动使用
    pub rng_state: u64,
}

/// 视口截图与它的 CSS 尺寸。截图是设备像素，尺寸是 CSS 像素，两者之比即 devicePixelRatio。
#[derive(Clone, Debug)]
pub struct PageShot {
    pub base64: String,
    pub vw: f64,
    pub vh: f64,
}

impl BrowserState {
    pub fn new(data_dir: &std::path::Path, settings: &AppSettings) -> Self {
        let ad = &settings.auto_defaults;
        Self {
            handle: Some(BrowserHandle::new(data_dir.to_path_buf())),
            open: false,
            connecting: false,
            url_input: String::new(),
            kernel: cdp::detect_default_kernel(),
            preset: 3,
            snapshot: BrowserStateSnapshot::default(),
            mode: ad.mode,
            throttle_ms: ad.throttle_ms.max(800),
            max_papers: ad.max_papers,
            next_timeout_ms: ad.next_paper_timeout_ms.max(1000),
            question: AutoGradeQuestion { full_score: 10.0, ..Default::default() },
            score_input_text: String::new(),
            last_readback: None,
            shot_b64: None,
            shot_texture: None,
            shot_preview: false,
            last_ai: None,
            ai_rx: None,
            ai_busy: false,
            pending_fill: None,
            verify_result: None,
            confirm_steady: None,
            confirm_top: false,
            stage: Stage::Idle,
            loop_active: false,
            handled: 0,
            next_action_at: None,
            prev_shot_hash: String::new(),
            wait_attempts: 0,
            awaiting_fill: false,
            awaiting_submit: false,
            last_poll_at: Instant::now(),
            last_error: None,
            shot_purpose: ShotPurpose::Manual,
            page_shot: None,
            guard: TransactionalSubmitGuard::new(),
            guard_step: GuardStep::None,
            guard_token: String::new(),
            guard_settled: None,
            guard_expected: String::new(),
            guard_halted_text: String::new(),
            deferred: None,
            last_action_at: None,
            next_sample: None,
            wait_next_deadline: None,
            orchestrator: None,
            rng_state: (now_ms().max(1) as u64) ^ 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl Default for BrowserState {
    fn default() -> Self {
        Self::new(std::path::Path::new("data"), &AppSettings::default())
    }
}

/// 按拾取结果填分：有选择器时按选择器聚焦，坐标模式（在截图上点选得到的）按坐标聚焦。
/// 两种方式都会在浏览器线程里回读输入框的值，由调用方校验。
pub(crate) fn send_fill(app: &mut GradingApp, pick: &PickResult, text: String) {
    let Some(handle) = &app.browser.handle else { return };
    match (&pick.selector, pick.mode) {
        (Some(sel), _) => handle.send(BrowserCommand::FillScore { selector: sel.clone(), text }),
        (None, PickMode::Coordinate) => handle.send(BrowserCommand::FillScoreAt { x: pick.top_x, y: pick.top_y, text }),
        (None, _) => app.log(LogLevel::Warn, "分数输入框既没有选择器也没有坐标，无法填分"),
    }
}

/// 按拾取结果点击提交按钮：有选择器按选择器，坐标模式按坐标。
pub(crate) fn send_click(app: &mut GradingApp, pick: &PickResult) {
    let Some(handle) = &app.browser.handle else { return };
    match (&pick.selector, pick.mode) {
        (Some(sel), _) => handle.send(BrowserCommand::ClickSelector(sel.clone())),
        (None, PickMode::Coordinate) => handle.send(BrowserCommand::ClickAt { x: pick.top_x, y: pick.top_y }),
        (None, _) => app.log(LogLevel::Warn, "提交按钮既没有选择器也没有坐标，无法点击"),
    }
}

pub fn format_score(score: f64) -> String {
    if (score.fract()).abs() < 1e-9 {
        format!("{:.0}", score)
    } else {
        format!("{:.2}", score).trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn shot_hash(b64: &str) -> String {
    let mut h = Sha256::new();
    h.update(b64.as_bytes());
    format!("{:x}", h.finalize())[..16].to_string()
}

pub(crate) fn set_status(app: &mut GradingApp, stage: Stage) {
    app.browser.stage = stage;
}

pub(crate) fn stop_auto(app: &mut GradingApp, reason: &str) {
    app.browser.loop_active = false;
    app.browser.stage = Stage::Idle;
    app.browser.next_action_at = None;
    app.browser.deferred = None;
    app.browser.guard_step = GuardStep::None;
    app.browser.wait_next_deadline = None;
    app.browser.confirm_steady = None;
    app.browser.pending_fill = None;
    app.browser.guard_settled = None;
    app.browser.awaiting_fill = false;
    app.browser.awaiting_submit = false;
    if let Some(st) = app.browser.orchestrator.take() {
        let _ = auto_orchestrator::stop_auto_state(st);
    }
    app.log(LogLevel::Warn, format!("连续阅卷停止：{reason}"));
}

fn next_rng(app: &mut GradingApp) -> f64 {
    let mut x = app.browser.rng_state;
    if x == 0 {
        x = 0x9e37_79b9_7f4a_7c15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    app.browser.rng_state = x;
    ((x >> 11) as f64) / ((1u64 << 53) as f64)
}

/// 卷面内容指纹：对解码后的像素算 SHA-256，同一张图不同编码也得到同一个令牌。
/// 用内容而不是 URL 作为卷面身份，因为 URL 会随填分而变，不能代表"哪一份卷"。
pub fn content_token(b64: &str) -> String {
    use base64::Engine;
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
        if let Ok(img) = image::load_from_memory(&bytes) {
            let rgba = img.to_rgba8();
            let mut h = Sha256::new();
            h.update(rgba.width().to_le_bytes());
            h.update(rgba.height().to_le_bytes());
            h.update(rgba.as_raw());
            return format!("{:x}", h.finalize())[..16].to_string();
        }
    }
    shot_hash(b64)
}

/// 提交结果不明：停机，写盘，重启后仍保持停机，直到人工确认后放行。绝不自动重试。
fn enter_unknown_halt(app: &mut GradingApp, reason: &str) {
    stop_auto(app, reason);
    app.browser.guard = TransactionalSubmitGuard::restore(app.db.submit_wal.clone(), true);
    app.browser.guard_halted_text = reason.to_string();
    app.browser.last_error = Some(format!("提交结果不明：{reason}。已停机，不会重试；请到平台确认这份是否已经提交，再决定是否放行。"));
    app.db.guard_halted = true;
    app.persist();
    app.log(LogLevel::Error, format!("提交闸门停机：{reason}"));
    app.toast(false, format!("提交结果不明，已停机：{reason}"));
}

/// 人工确认平台状态后放行停机。已提交过的卷面仍留在账本里，不会被再次提交。
pub fn release_guard_halt(app: &mut GradingApp) {
    let d = app.browser.guard.release_halt(None);
    if d.ok {
        app.browser.guard_halted_text.clear();
        app.db.guard_halted = false;
        app.persist();
        app.browser.stage = Stage::Idle;
        app.browser.loop_active = false;
        app.log(LogLevel::Ok, "已人工确认平台状态，提交闸门放行（已提交过的卷面仍不会再提交）");
    } else {
        app.log(LogLevel::Warn, format!("放行失败：{}", d.detail.unwrap_or_default()));
    }
}

/// 按「操作间隔」排定下一步浏览器动作（叠加 ±20% 随机抖动，复用 `geometry::throttled_delay`）。
pub(crate) fn schedule(app: &mut GradingApp, d: Deferred) {
    let now = Instant::now();
    let delay = if app.browser.throttle_ms > 0 {
        let r = next_rng(app);
        throttled_delay(app.browser.throttle_ms, auto_orchestrator::THROTTLE_JITTER, || r)
    } else {
        0
    };
    let due = match app.browser.last_action_at {
        Some(t) if delay > 0 => t + Duration::from_millis(delay),
        _ => now,
    };
    if due > now {
        app.browser.deferred = Some(d);
        app.browser.next_action_at = Some(due);
    } else {
        execute_deferred(app, d);
    }
}

fn execute_deferred(app: &mut GradingApp, d: Deferred) {
    app.browser.last_action_at = Some(Instant::now());
    match d {
        Deferred::VerifyBeforeFill => {
            app.browser.stage = Stage::Filling;
            send_capture(app, ShotPurpose::VerifyBeforeFill);
        }
        Deferred::ProbeFill => {
            let Some(score) = app.browser.snapshot.picks.get(&PickKind::ScoreInput).cloned() else {
                stop_auto(app, "尚未拾取分数输入框，无法填分");
                return;
            };
            let submit = app.browser.snapshot.picks.get(&PickKind::SubmitButton).cloned();
            let (sub_sel, sub_x, sub_y) = match &submit {
                Some(s) => (s.selector.clone(), s.top_x, s.top_y),
                None => (None, -1.0, -1.0),
            };
            app.browser.guard_step = GuardStep::ProbeFill;
            if let Some(h) = &app.browser.handle {
                h.send(BrowserCommand::ProbePoint {
                    selector: score.selector.clone(),
                    x: score.top_x,
                    y: score.top_y,
                    submit_selector: sub_sel,
                    submit_x: sub_x,
                    submit_y: sub_y,
                });
            }
        }
        Deferred::Fill => {
            let Some(pf) = app.browser.pending_fill.clone() else {
                stop_auto(app, "没有待填的分数");
                return;
            };
            let Some(pick) = app.browser.snapshot.picks.get(&PickKind::ScoreInput).cloned() else {
                stop_auto(app, "尚未拾取分数输入框，无法填分");
                return;
            };
            app.browser.awaiting_fill = true;
            send_fill(app, &pick, pf.score_text);
        }
        Deferred::VerifyBeforeSubmit => {
            app.browser.stage = Stage::Submitting;
            send_capture(app, ShotPurpose::VerifyBeforeSubmit);
        }
        Deferred::QueryButton => {
            let Some(pick) = app.browser.snapshot.picks.get(&PickKind::SubmitButton).cloned() else {
                stop_auto(app, "尚未拾取提交按钮");
                return;
            };
            app.browser.guard_step = GuardStep::ProbeSubmit;
            if let Some(h) = &app.browser.handle {
                h.send(BrowserCommand::ButtonState { selector: pick.selector.clone(), x: pick.top_x, y: pick.top_y });
            }
        }
        Deferred::ClickSubmit => {
            let Some(pick) = app.browser.snapshot.picks.get(&PickKind::SubmitButton).cloned() else {
                enter_unknown_halt(app, "提交已授权但找不到提交按钮");
                return;
            };
            app.browser.awaiting_submit = true;
            app.browser.guard_step = GuardStep::ClickSent;
            app.browser.stage = Stage::Submitting;
            send_click(app, &pick);
        }
        Deferred::NextSample => {
            send_capture(app, ShotPurpose::NextSample);
        }
    }
}

/// 点击提交之后：连续两次采样一致、且确实换成了新的卷面，才确认提交成功。
/// 采不到新卷（超时、一直没变、一直在变）一律停机等人工确认，绝不补点第二下。
fn handle_next_sample(app: &mut GradingApp, b64: &str) {
    let token = content_token(b64);
    if let Some(dl) = app.browser.wait_next_deadline {
        if Instant::now() >= dl {
            enter_unknown_halt(app, "点击提交后在设定的等待时间内没有确认换到新的答卷（提交结果不明，已停机）");
            return;
        }
    }
    match app.browser.guard_step {
        GuardStep::WaitNextFirst => {
            app.browser.next_sample = Some(token);
            app.browser.guard_step = GuardStep::WaitNextSecond;
            // 第二次采样稍后再做，给页面留出渲染时间；两次之间至少隔 400ms
            let delay = app.browser.throttle_ms.max(400);
            app.browser.deferred = Some(Deferred::NextSample);
            app.browser.next_action_at = Some(Instant::now() + Duration::from_millis(delay));
        }
        GuardStep::WaitNextSecond => {
            let first = app.browser.next_sample.take().unwrap_or_default();
            if first != token {
                app.browser.wait_attempts += 1;
                app.browser.guard_step = GuardStep::WaitNextFirst;
                let delay = app.browser.throttle_ms.max(500);
                app.browser.deferred = Some(Deferred::NextSample);
                app.browser.next_action_at = Some(Instant::now() + Duration::from_millis(delay));
                app.log(LogLevel::Info, "下一份答卷还在加载（两次截图不一致），继续等待…");
                return;
            }
            let submitted: std::collections::BTreeSet<String> = app.db.submit_wal.iter().cloned().collect();
            let stable = TransactionalSubmitGuard::check_next_paper_stable(Some(&first), Some(&token), &submitted);
            let settled = app.browser.guard.settle_after_submit(Some(&token));
            if settled != GuardState::ConfirmedNext {
                enter_unknown_halt(app, "点击提交后页面仍停留在同一份答卷，无法确认平台是否已受理提交（结果不明，已停机）");
                return;
            }
            app.browser.guard_step = GuardStep::None;
            app.browser.wait_next_deadline = None;
            // 记录到 orchestrator 跨份幂等集合
            if let Some(st) = app.browser.orchestrator.as_mut() {
                let id = app.browser.guard_token.clone();
                if !id.is_empty() {
                    if !st.submitted_ids.contains(&id) {
                        st.submitted_ids.push(id.clone());
                    }
                    st.last_submitted_id = id;
                }
            }
            if !stable.ok {
                // 换到了新卷，但这张新卷的指纹已经在已提交账本里：不再处理它
                let detail = stable.detail.unwrap_or_else(|| "下一份卷无法确认".into());
                app.log(LogLevel::Warn, &detail);
                stop_auto(app, &detail);
                return;
            }
            app.log(LogLevel::Ok, "换卷确认：连续两次采样一致，且是一份新的答卷");
            if !app.browser.loop_active {
                app.browser.stage = Stage::Idle;
                return;
            }
            app.browser.handled += 1;
            let max = app.browser.max_papers;
            if max > 0 && app.browser.handled >= max {
                app.log(LogLevel::Ok, format!("已处理 {} 份，达到设定上限", app.browser.handled));
                app.browser.loop_active = false;
                app.browser.stage = Stage::Idle;
                return;
            }
            // 处理下一份：给新卷上锁，再评分
            let d = app.browser.guard.arm_paper(&token);
            if !d.ok {
                let msg = d.detail.unwrap_or_else(|| "提交闸门拒绝了下一份卷".into());
                app.browser.last_error = Some(msg.clone());
                stop_auto(app, &msg);
                return;
            }
            app.browser.guard_token = token.clone();
            app.browser.prev_shot_hash = token;
            app.browser.guard_settled = None;
            app.browser.guard_expected.clear();
            app.browser.verify_result = None;
            app.browser.pending_fill = None;
            app.browser.last_error = None;
            app.log(LogLevel::Info, format!("开始处理下一份答卷（已提交 {} 份）", app.browser.handled));
            start_ai_for_shot(app);
        }
        _ => {}
    }
}

/// 手动填分：先截图给当前卷上锁，再走与自动流程相同的预检、填分、失焦回读。
pub fn start_manual_fill(app: &mut GradingApp) -> Result<(), String> {
    let b = &mut app.browser;
    if !b.open {
        return Err("浏览器尚未打开".into());
    }
    if b.loop_active || b.ai_busy || b.stage != Stage::Idle || b.awaiting_fill {
        return Err("有正在进行的操作，请等它结束后再试".into());
    }
    if b.guard.is_halted() {
        return Err("提交状态待确认，已暂停填分".into());
    }
    let text = b.score_input_text.trim().to_string();
    if text.is_empty() {
        return Err("请先在「手动填分」里填写要填入的分数".into());
    }
    if !text.parse::<f64>().is_ok_and(|score| score.is_finite() && score >= 0. && score <= b.question.full_score) {
        return Err(format!("分数必须在 0 到 {} 之间", b.question.full_score));
    }
    if b.snapshot.picks.get(&PickKind::ScoreInput).is_none() {
        return Err("尚未拾取分数输入框".into());
    }
    b.pending_fill = Some(PendingFill { score_text: text.clone(), decision: None, manual: true });
    b.guard_expected = text;
    b.guard_settled = None;
    b.verify_result = None;
    b.last_readback = None;
    b.last_error = None;
    b.stage = Stage::Filling;
    send_capture(app, ShotPurpose::ManualArm);
    Ok(())
}

/// 是否已经具备提交的前提：本份卷已上锁、填分后失焦回读已通过。
pub(crate) fn can_request_submit(app: &GradingApp) -> bool {
    app.browser.open
        && app.browser.stage == Stage::Idle
        && !app.browser.loop_active
        && app.browser.confirm_steady.is_none()
        && app.browser.guard.state() == GuardState::Armed
        && app.browser.guard_settled.is_some()
        && !app.browser.guard_expected.is_empty()
}

/// 用户（在稳健模式确认弹窗里，或手动点「提交…」后）同意提交。
/// 通过闸门核对、先写账本再点击；任何一项不满足都不会点击。
pub fn request_submit(app: &mut GradingApp) {
    app.browser.confirm_steady = None;
    if app.browser.guard.is_halted() {
        let msg = "提交闸门处于停机状态：请先确认平台侧是否已收到上一次提交，再点「人工确认后放行」。".to_string();
        app.browser.last_error = Some(msg.clone());
        app.log(LogLevel::Warn, msg.clone());
        app.toast(false, msg);
        app.browser.stage = Stage::Idle;
        return;
    }
    if app.browser.guard.state() != GuardState::Armed || app.browser.guard_settled.is_none() || app.browser.guard_expected.is_empty() {
        let msg = "尚未完成本份卷子的填分与回读校验，不能提交。请先点「填入分数输入框」并等待回读一致。".to_string();
        app.browser.last_error = Some(msg.clone());
        app.log(LogLevel::Warn, msg.clone());
        app.toast(false, msg);
        app.browser.stage = Stage::Idle;
        return;
    }
    if app.browser.snapshot.picks.get(&PickKind::SubmitButton).is_none() {
        let msg = "尚未拾取提交按钮，无法提交".to_string();
        app.browser.last_error = Some(msg.clone());
        app.log(LogLevel::Warn, msg.clone());
        app.browser.stage = Stage::Idle;
        return;
    }
    app.browser.stage = Stage::Submitting;
    schedule(app, Deferred::VerifyBeforeSubmit);
}

/// 开始一轮（`looping = true` 为连续阅卷，`false` 为只批当前这份）：
/// 先经 `auto_orchestrator::missing_picks` 做开工前校验，再初始化状态机并截取题目区域。
pub fn start_cycle(app: &mut GradingApp, looping: bool) {
    let missing = auto_orchestrator::missing_picks(&app.browser.snapshot.picks, app.browser.mode);
    if !missing.is_empty() {
        let labels = missing.iter().map(|m| m.label()).collect::<Vec<_>>().join("、");
        let msg = format!("缺少必要拾取项：{labels}。请先完成拾取再启动。");
        app.browser.last_error = Some(msg.clone());
        app.log(LogLevel::Error, msg.clone());
        app.toast(false, msg);
        return;
    }
    let cfg = AutoGradeConfig {
        page_url: app.browser.snapshot.url.clone(),
        kernel: app.browser.kernel,
        mode: app.browser.mode,
        question_id: "当前题".to_string(),
        question: app.browser.question.clone(),
        picks: app.browser.snapshot.picks.clone(),
        throttle_ms: app.browser.throttle_ms,
        max_papers: app.browser.max_papers,
        next_paper_timeout_ms: app.browser.next_timeout_ms,
    };
    let st = auto_orchestrator::initial_auto_state(cfg);
    app.browser.orchestrator = Some(st);
    app.browser.loop_active = looping && app.browser.mode != GradingMode::Trial;
    app.browser.handled = 0;
    app.browser.prev_shot_hash.clear();
    send_capture(app, ShotPurpose::Cycle);
}

pub(crate) fn send_capture(app: &mut GradingApp, purpose: ShotPurpose) {
    let clip = app.browser.snapshot.picks.get(&PickKind::QuestionRegion).and_then(|p| {
        if p.width > 1.0 && p.height > 1.0 {
            Some((p.top_x - p.width / 2.0, p.top_y - p.height / 2.0, p.width, p.height))
        } else {
            None
        }
    });
    app.browser.shot_purpose = purpose;
    if purpose == ShotPurpose::Cycle {
        set_status(app, Stage::Capturing);
    }
    if clip.is_none() && matches!(purpose, ShotPurpose::Cycle | ShotPurpose::Manual) {
        app.log(LogLevel::Warn, "尚未拾取有效的题目区域，将截取整页（也可以先拾取题目区域）");
    }
    if let Some(handle) = &app.browser.handle {
        handle.send(BrowserCommand::Screenshot { clip });
    }
}

fn start_ai_for_shot(app: &mut GradingApp) {
    let Some(b64) = app.browser.shot_b64.clone() else {
        app.log(LogLevel::Warn, "没有可用的题目截图");
        return;
    };
    let cfg = app.db.settings.ai.clone();
    use crate::core::quality;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(&b64).unwrap_or_default();
    let size = quality::parse_png_size(&bytes);
    let logical = app.browser.snapshot.picks.get(&PickKind::QuestionRegion).map(|p| p.width).filter(|w| *w > 1.);
    let report = quality::classify_image_quality(&quality::QualityInput {
        width: size.as_ref().map(|s| s.width as f64),
        height: size.as_ref().map(|s| s.height as f64),
        device_pixel_ratio: size.as_ref().zip(logical).map_or(1., |(s, w)| s.width as f64 / w),
        encoded_bytes: Some(bytes.len() as f64),
    });
    if report.must_review {
        let g = quality::ungradable_result(&report, &app.browser.guard_token, app.browser.question.full_score, ai::prompt_set_hash());
        apply_grade(app, AICallResult { grade: Some(g), ..Default::default() });
        return;
    }
    let cfg_label = format!("{} / {}", cfg.model, cfg.base_url);
    let question = app.browser.question.clone();
    let (tx, rx) = mpsc::channel();
    app.browser.ai_rx = Some(rx);
    app.browser.ai_busy = true;
    set_status(app, Stage::Grading);
    let ctx = app.ctx.clone();
    app.rt.spawn(async move {
        let images = vec![ImagePart { data: b64, mime: "image/png".into() }];
        let mut r = ai::grade_question(&cfg, &question, "", &images).await;
        if report.should_review {
            if let Some(g) = r.grade.as_mut() {
                g.review_requested = true;
                g.warnings.extend(report.reasons);
            }
        }
        let _ = tx.send(r);
        ctx.request_repaint();
    });
    app.log(LogLevel::Info, format!("AI 评分中（{cfg_label}）…"));
}

fn finish_handled(app: &mut GradingApp, what: &str) {
    app.browser.handled += 1;
    app.browser.verify_result = None;
    app.browser.pending_fill = None;
    app.log(LogLevel::Ok, format!("{what}（已处理 {} 份）", app.browser.handled));
    let max = app.browser.max_papers;
    if app.browser.loop_active && (max == 0 || app.browser.handled < max) {
        app.browser.stage = Stage::WaitingNext;
        app.browser.wait_attempts = 0;
        app.browser.next_action_at = Some(Instant::now() + Duration::from_millis(app.browser.next_timeout_ms.max(500)));
    } else {
        app.browser.loop_active = false;
        app.browser.stage = Stage::Idle;
        app.browser.next_action_at = None;
    }
}

fn apply_grade(app: &mut GradingApp, r: AICallResult) {
    app.browser.ai_busy = false;
    let Some(grade) = r.grade.clone() else {
        let msg = format!("AI 评分失败：{}", r.diag.raw_snippet.clone().unwrap_or_else(|| r.text.chars().take(200).collect::<String>()));
        app.browser.last_error = Some(msg.clone());
        app.log(LogLevel::Error, msg.clone());
        app.browser.last_ai = Some(r);
        stop_auto(app, &msg);
        app.toast(false, msg);
        return;
    };
    app.db.usage_totals.add(&r.usage);
    app.persist();
    app.browser.last_ai = Some(r.clone());
    let decision = AiDecision { score: grade.score, comment: grade.comment.clone(), grade: grade.clone() };
    app.log(
        LogLevel::Info,
        format!("AI 建议：{:.1}/{} 分，置信度 {:.2}{}", grade.score, app.browser.question.full_score, grade.confidence, if grade.review_requested { "（建议人工复核）" } else { "" }),
    );

    let item = crate::core::review::enqueue_if_needed(
        &grade,
        &crate::core::review::EnqueueOptions {
            paper_id: app.browser.snapshot.url.clone(),
            question_no: "当前题".into(),
            subject: app.browser.question.subject.clone().unwrap_or_default(),
            full_score: app.browser.question.full_score,
            ..Default::default()
        },
    );
    if let Some(it) = item {
        crate::core::review::merge_into_queue(&mut app.db.review_queue, it);
        app.persist();
    }

    // 任务完成提示图：安全停止整轮（对齐 auto_orchestrator）
    if grade.paper_state == Some(PaperState::TaskFinished) {
        stop_auto(app, "平台提示任务已完成，已安全停止");
        app.toast(true, "平台提示任务已完成，已安全停止");
        return;
    }

    // 图片质量不合格：拒绝填分（绝不能把「没评分」当 0 分填进平台）
    if grade.ungradable == Some(true) {
        let detail = grade.warnings.first().map(String::as_str).unwrap_or("图片质量不合格");
        let msg = format!("拒绝填分：{detail}");
        app.browser.last_error = Some(msg.clone());
        stop_auto(app, &msg);
        app.toast(false, msg);
        return;
    }

    if !auto_orchestrator::mode_fills(app.browser.mode) {
        app.log(LogLevel::Ok, "standard 模式：只给出建议，不操作平台输入框");
        app.browser.stage = Stage::Idle;
        app.browser.loop_active = false;
    } else {
        let text = format_score(grade.score);
        app.browser.pending_fill = Some(PendingFill { score_text: text.clone(), decision: Some(decision), manual: false });
        app.browser.guard_expected = text;
        app.browser.guard_settled = None;
        app.browser.verify_result = None;
        app.browser.last_readback = None;
        app.browser.last_error = None;
        set_status(app, Stage::Filling);
        // 闸门流程：先核对卷面没有变化（重新截图比对指纹），再做填分前预检
        schedule(app, Deferred::VerifyBeforeFill);
    }
}

pub fn poll(app: &mut GradingApp) {
    let mut events = Vec::new();
    if let Some(h) = &app.browser.handle {
        while let Some(ev) = h.try_recv() {
            events.push(ev);
        }
    }
    for ev in events {
        match ev {
            BrowserEvent::Opened { ok, error, url, kernel } => {
                app.browser.open = ok;
                app.browser.connecting = false;
                if ok {
                    app.browser.last_error = None;
                    if !cdp::is_blank_or_internal_url(&url) || app.browser.url_input.trim().is_empty() {
                        app.browser.url_input = url.clone();
                    }
                    app.log(LogLevel::Ok, format!("阅卷浏览器已打开（{}）：{url}", kernel.label()));
                } else {
                    let msg = error.unwrap_or_else(|| "打开浏览器失败".into());
                    app.browser.last_error = Some(msg.clone());
                    app.log(LogLevel::Error, format!("打开浏览器失败：{msg}"));
                    app.toast(false, msg);
                }
            }
            BrowserEvent::Closed => {
                app.browser.open = false;
                app.browser.ai_busy = false;
                app.browser.pending_fill = None;
                app.browser.stage = Stage::Idle;
                app.browser.loop_active = false;
                app.browser.snapshot = BrowserStateSnapshot::default();
                app.log(LogLevel::Info, "阅卷浏览器已关闭");
            }
            BrowserEvent::State(s) => {
                let prev_url = app.browser.snapshot.url.clone();
                app.browser.open = s.open;
                // 浏览器里跳转到了新页面时，自动同步地址栏（但用户正在手动编辑时不冲掉输入）。
                if s.open
                    && !cdp::is_blank_or_internal_url(&s.url)
                    && s.url != prev_url
                    && (app.browser.url_input.trim().is_empty()
                        || cdp::is_blank_or_internal_url(&app.browser.url_input)
                        || app.browser.url_input == prev_url)
                {
                    app.browser.url_input = s.url.clone();
                }
                app.browser.snapshot = s;
            }
            BrowserEvent::Pick(pick) => {
                app.log(LogLevel::Ok, format!("已拾取{}：{}", pick.kind.label(), pick.selector.clone().unwrap_or_else(|| "(坐标)".into())));
                if pick.in_iframe {
                    app.log(LogLevel::Warn, "该元素位于 iframe 内：当前版本仅支持顶层坐标，请真机核验后再启用自动填分");
                }
                app.browser.verify_result = None;
            }
            BrowserEvent::Navigated { ok, url, error } => {
                if ok {
                    app.browser.last_error = None;
                    if !cdp::is_blank_or_internal_url(&url) {
                        app.browser.url_input = url.clone();
                    }
                    app.log(LogLevel::Info, format!("已导航到 {url}"));
                } else {
                    let msg = error.unwrap_or_else(|| "导航失败".into());
                    app.log(LogLevel::Error, msg.clone());
                    app.toast(false, msg);
                }
            }
            BrowserEvent::Screenshot { ok, base64, error } => {
                if !ok {
                    let msg = error.unwrap_or_else(|| "截图失败".into());
                    app.log(LogLevel::Error, format!("题目截图失败：{msg}"));
                    let after_submit = app.browser.guard.state() == GuardState::SubmitDispatched;
                    if after_submit {
                        enter_unknown_halt(app, &format!("点击提交后截图失败，无法确认是否换卷：{msg}"));
                    } else if app.browser.shot_purpose != ShotPurpose::Manual {
                        stop_auto(app, &msg);
                    }
                    continue;
                }
                let b64 = base64.unwrap_or_default();
                app.browser.shot_b64 = Some(b64.clone());
                app.browser.shot_preview = true;
                if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &b64) {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        let rgba = img.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                        app.browser.shot_texture = Some(app.ctx.load_texture("browser-question-shot", color, egui::TextureOptions::LINEAR));
                    }
                }
                match app.browser.shot_purpose {
                    ShotPurpose::Manual => {}
                    ShotPurpose::Cycle => {
                        // 闸门1：给当前卷上锁。令牌是截图内容指纹，不是 URL。
                        let token = content_token(&b64);
                        let d = app.browser.guard.arm_paper(&token);
                        if !d.ok {
                            let msg = d.detail.clone().unwrap_or_else(|| "提交闸门拒绝了当前卷".into());
                            app.browser.last_error = Some(msg.clone());
                            if app.browser.guard.is_halted() {
                                app.browser.guard_halted_text = msg.clone();
                            }
                            stop_auto(app, &msg);
                            app.toast(false, msg);
                            continue;
                        }
                        app.browser.guard_token = token.clone();
                        app.browser.prev_shot_hash = token.clone();
                        app.browser.guard_settled = None;
                        app.browser.guard_expected.clear();
                        app.browser.guard_step = GuardStep::None;
                        app.browser.verify_result = None;
                        app.browser.pending_fill = None;
                        app.browser.last_error = None;
                        app.log(LogLevel::Info, format!("已给当前卷上锁（卷面指纹 {token}）"));
                        start_ai_for_shot(app);
                    }
                    ShotPurpose::ManualArm => {
                        // 手动填分：刚截的这张就是当前卷，直接上锁后进入预检
                        let token = content_token(&b64);
                        let d = app.browser.guard.arm_paper(&token);
                        if !d.ok {
                            let msg = d.detail.clone().unwrap_or_else(|| "提交闸门拒绝了当前卷".into());
                            app.browser.last_error = Some(msg.clone());
                            if app.browser.guard.is_halted() {
                                app.browser.guard_halted_text = msg.clone();
                            }
                            stop_auto(app, &msg);
                            app.toast(false, msg);
                            continue;
                        }
                        app.browser.guard_token = token.clone();
                        app.browser.prev_shot_hash = token;
                        app.browser.guard_settled = None;
                        app.browser.guard_step = GuardStep::None;
                        schedule(app, Deferred::ProbeFill);
                    }
                    ShotPurpose::VerifyBeforeFill => {
                        // 闸门1复核：AI 评分期间页面可能被后台刷新/翻页，填分前必须还是同一张卷
                        let token = content_token(&b64);
                        if token != app.browser.guard_token {
                            let msg = "填分前发现卷面已变（后台刷新或已翻页），已阻止填分并停止。请核对后重试。".to_string();
                            let c = classify_error("PAPER_SWAPPED_BEFORE_FILL");
                            app.browser.verify_result = Some((false, format!("卷面指纹不一致（{}）", c.kind.as_str())));
                            app.browser.last_error = Some(msg.clone());
                            app.log(LogLevel::Error, msg.clone());
                            stop_auto(app, &msg);
                            app.toast(false, msg);
                            continue;
                        }
                        schedule(app, Deferred::ProbeFill);
                    }
                    ShotPurpose::VerifyBeforeSubmit => {
                        let token = content_token(&b64);
                        if token != app.browser.guard_token {
                            let msg = "提交前发现卷面已变，已阻止提交。请核对后重新开始。".to_string();
                            app.browser.verify_result = Some((false, "卷面指纹不一致，已阻止提交".into()));
                            app.browser.last_error = Some(msg.clone());
                            app.log(LogLevel::Error, msg.clone());
                            stop_auto(app, &msg);
                            app.toast(false, msg);
                            continue;
                        }
                        app.browser.guard_settled = None;
                        let Some(pick) = app.browser.snapshot.picks.get(&PickKind::ScoreInput) else {
                            stop_auto(app, "提交前找不到分数框");
                            continue;
                        };
                        app.browser.guard_step = GuardStep::SubmitReadback;
                        if let Some(h) = &app.browser.handle {
                            h.send(BrowserCommand::BlurReadback { selector: pick.selector.clone(), x: pick.top_x, y: pick.top_y });
                        }
                    }
                    ShotPurpose::NextSample => handle_next_sample(app, &b64),
                }
            }
            BrowserEvent::Eval { value, error } => {
                if let Some(e) = error {
                    let was_click = app.browser.awaiting_submit && app.browser.guard_step == GuardStep::ClickSent;
                    app.browser.last_error = Some(e.clone());
                    app.log(LogLevel::Error, format!("浏览器操作失败：{e}"));
                    app.browser.awaiting_fill = false;
                    app.browser.awaiting_submit = false;
                    app.browser.pending_fill = None;
                    if was_click {
                        // 点击提交已经授权（账本已写）。没能确认结果就是结果不明：停机，绝不重试。
                        enter_unknown_halt(app, &format!("点击提交后浏览器返回错误：{e}（提交结果不明）"));
                    } else if app.browser.loop_active || app.browser.stage != Stage::Idle {
                        stop_auto(app, &e);
                    } else {
                        set_status(app, Stage::Idle);
                        app.browser.guard_step = GuardStep::None;
                    }
                    app.toast(false, e);
                    continue;
                }
                if app.browser.awaiting_fill {
                    app.browser.awaiting_fill = false;
                    let actual = value.as_ref().and_then(|v| v.as_str()).map(|s| s.to_string());
                    app.browser.last_readback = actual.clone();
                    let Some(pf) = app.browser.pending_fill.clone() else {
                        app.browser.stage = Stage::Idle;
                        continue;
                    };
                    let check = verify_filled_value(&pf.score_text, actual.as_deref());
                    app.browser.verify_result = Some((check.verdict == FillVerdict::Ok, check.message.clone()));
                    if check.verdict != FillVerdict::Ok {
                        let msg = format!("填分后回读未通过：{}；已阻止提交并停止。", check.message);
                        app.log(LogLevel::Error, msg.clone());
                        app.browser.last_error = Some(msg.clone());
                        stop_auto(app, &msg);
                        app.toast(false, msg);
                        continue;
                    }
                    app.log(LogLevel::Ok, format!("填分立即回读一致：{}", pf.score_text));
                    // 闸门3：失焦结算后再按选择器（或坐标处的输入框）读一次，不以 activeElement 为准
                    if let Some(pick) = app.browser.snapshot.picks.get(&PickKind::ScoreInput).cloned() {
                        app.browser.guard_step = GuardStep::Readback;
                        if let Some(h) = &app.browser.handle {
                            h.send(BrowserCommand::BlurReadback { selector: pick.selector.clone(), x: pick.top_x, y: pick.top_y });
                        }
                    } else {
                        stop_auto(app, "找不到分数输入框");
                    }
                } else if app.browser.awaiting_submit {
                    app.browser.awaiting_submit = false;
                    // 点击已经发出。闸门5：只有之后确认换到新的、稳定的卷才算提交成功
                    app.browser.guard_step = GuardStep::WaitNextFirst;
                    app.browser.next_sample = None;
                    app.browser.wait_attempts = 0;
                    app.browser.wait_next_deadline = Some(Instant::now() + Duration::from_millis(app.browser.next_timeout_ms.max(1000)));
                    app.browser.stage = Stage::WaitingNext;
                    app.log(LogLevel::Info, "已点击提交按钮，等待页面换到下一份答卷…");
                    let delay = app.browser.throttle_ms.max(300);
                    app.browser.deferred = Some(Deferred::NextSample);
                    app.browser.next_action_at = Some(Instant::now() + Duration::from_millis(delay));
                } else if let Some(v) = value {
                    app.log(LogLevel::Info, format!("页面返回：{v}"));
                }
            }
            BrowserEvent::Probe { ok, hit_tag, hit_id, hit_is_submit, error } => {
                if app.browser.guard_step != GuardStep::ProbeFill {
                    continue;
                }
                app.browser.guard_step = GuardStep::None;
                if !ok {
                    let msg = format!("填分前预检失败：{}", error.unwrap_or_default());
                    app.log(LogLevel::Error, msg.clone());
                    app.browser.last_error = Some(msg.clone());
                    stop_auto(app, &msg);
                    app.toast(false, msg);
                    continue;
                }
                // 闸门2：elementFromPoint 命中必须是输入框，且绝不能是提交按钮
                let probe = GuardProbe {
                    live_paper_token: Some(app.browser.guard_token.clone()),
                    hit_tag,
                    hit_id,
                    hit_is_submit_button: hit_is_submit,
                    settled_input_value: None,
                    submit_btn_disabled: false,
                };
                let d = app.browser.guard.can_click_score_input(&probe);
                if !d.ok {
                    let reason = d.reason.map(|r| r.as_str()).unwrap_or("");
                    let msg = format!("填分前预检未通过（{reason}）：{}", d.detail.unwrap_or_default());
                    app.log(LogLevel::Error, msg.clone());
                    app.browser.last_error = Some(msg.clone());
                    app.browser.verify_result = Some((false, msg.clone()));
                    stop_auto(app, &msg);
                    app.toast(false, msg);
                    continue;
                }
                app.log(LogLevel::Info, "填分前预检通过：目标位置是输入框，不是提交按钮");
                schedule(app, Deferred::Fill);
            }
            BrowserEvent::Readback { value, .. } => {
                let submitting = app.browser.guard_step == GuardStep::SubmitReadback;
                if !submitting && app.browser.guard_step != GuardStep::Readback {
                    continue;
                }
                app.browser.guard_step = GuardStep::None;
                app.browser.last_readback = value.clone();
                let expected = app.browser.guard_expected.clone();
                // 闸门3：失焦后按精确选择器读回的值才算框架结算后的值
                let check = verify_filled_value(&expected, value.as_deref());
                app.browser.verify_result = Some((check.verdict == FillVerdict::Ok, check.message.clone()));
                if check.verdict != FillVerdict::Ok {
                    let msg = format!("失焦后回读未通过（{}）：已阻止提交并停止。", check.message);
                    app.log(LogLevel::Error, msg.clone());
                    app.browser.last_error = Some(msg.clone());
                    stop_auto(app, &msg);
                    app.toast(false, msg);
                    continue;
                }
                app.browser.guard_settled = value.clone();
                app.log(LogLevel::Ok, format!("失焦后回读一致：期望 {expected}，实际 {}", value.unwrap_or_default()));
                if submitting {
                    schedule(app, Deferred::QueryButton);
                    continue;
                }
                let manual = app.browser.pending_fill.as_ref().map(|p| p.manual).unwrap_or(false);
                if manual {
                    app.browser.pending_fill = None;
                    app.browser.stage = Stage::Idle;
                    app.log(LogLevel::Ok, "手动填分完成并通过回读校验；提交前仍需在确认弹窗里确认");
                    continue;
                }
                // 单一提交守卫：只有 auto_orchestrator::mode_submits 为真（Top）才自动进入提交核对。
                if auto_orchestrator::mode_submits(app.browser.mode) {
                    app.browser.pending_fill = None;
                    schedule(app, Deferred::VerifyBeforeSubmit);
                } else {
                    match app.browser.mode {
                        GradingMode::Trial => {
                            app.log(LogLevel::Ok, "试运行模式：已填分并完成回读校验，绝不提交");
                            app.browser.pending_fill = None;
                            app.browser.loop_active = false;
                            app.browser.stage = Stage::Idle;
                        }
                        GradingMode::Steady => {
                            let decision = app.browser.pending_fill.take().and_then(|p| p.decision);
                            app.browser.confirm_steady = Some(decision);
                            app.browser.stage = Stage::AwaitingConfirm;
                            app.log(LogLevel::Info, "等待你确认是否提交这份分数");
                        }
                        _ => {
                            app.browser.pending_fill = None;
                            app.browser.stage = Stage::Idle;
                        }
                    }
                }
            }
            BrowserEvent::Fingerprint { value, error } => {
                if let Some(e) = error {
                    let msg = format!("改版检测失败：{e}");
                    app.log(LogLevel::Warn, msg.clone());
                    app.toast(false, msg);
                    continue;
                }
                let current = value.unwrap_or_default();
                if app.browser.snapshot.fingerprint.is_empty() {
                    app.browser.snapshot.fingerprint = current;
                    let msg = "已记录当前页面结构指纹基线".to_string();
                    app.log(LogLevel::Ok, msg.clone());
                    app.toast(true, msg);
                    continue;
                }
                let profile = crate::core::picker::PickProfile {
                    picks: app.browser.snapshot.picks.clone(),
                    fingerprint: app.browser.snapshot.fingerprint.clone(),
                    url: app.browser.snapshot.url.clone(),
                    picked_at: 0,
                };
                let drift = crate::core::picker::detect_drift(&profile, &current);
                if drift.changed {
                    let msg = format!("检测到页面变化：{}", drift.details.join("；"));
                    app.log(LogLevel::Error, msg.clone());
                    app.toast(false, msg);
                } else {
                    let msg = "页面结构与基线一致".to_string();
                    app.log(LogLevel::Ok, msg.clone());
                    app.toast(true, msg);
                }
            }
            BrowserEvent::ButtonState { found, disabled } => {
                if app.browser.guard_step != GuardStep::ProbeSubmit {
                    continue;
                }
                app.browser.guard_step = GuardStep::None;
                if !found {
                    let msg = "页面上找不到提交按钮（可能已改版或换卷），已阻止提交。".to_string();
                    app.log(LogLevel::Error, msg.clone());
                    app.browser.last_error = Some(msg.clone());
                    stop_auto(app, &msg);
                    app.toast(false, msg);
                    continue;
                }
                // 闸门3+4：回读一致、按钮可用、卷面未变 → 先写账本再允许点击
                let probe = GuardProbe {
                    live_paper_token: Some(app.browser.guard_token.clone()),
                    submit_btn_disabled: disabled,
                    settled_input_value: app.browser.guard_settled.clone(),
                    ..Default::default()
                };
                let expected = app.browser.guard_expected.clone();
                let d = app.browser.guard.authorize_submit_click(&expected, &probe);
                if !d.ok {
                    let reason = d.reason.map(|r| r.as_str()).unwrap_or("");
                    let msg = format!("提交闸门未放行（{reason}）：{}", d.detail.unwrap_or_default());
                    app.log(LogLevel::Error, msg.clone());
                    app.browser.last_error = Some(msg.clone());
                    app.browser.verify_result = Some((false, msg.clone()));
                    stop_auto(app, &msg);
                    app.toast(false, msg);
                    continue;
                }
                // 预写账本：必须在物理点击之前落盘，否则崩溃后重跑就可能重复提交
                let persisted: Vec<String> = app.browser.guard.take_persist();
                for t in persisted {
                    if !app.db.submit_wal.contains(&t) {
                        app.db.submit_wal.push(t);
                    }
                }
                if let Err(e) = crate::services::store::save_db(&app.db, &app.data_dir) {
                    app.db.submit_wal.retain(|token| token != &app.browser.guard_token);
                    app.browser.guard = crate::core::submit_guard::TransactionalSubmitGuard::restore(app.db.submit_wal.clone(), false);
                    app.browser.guard_settled = None;
                    let msg = format!("账本写入失败，已阻止提交：{e}");
                    stop_auto(app, &msg);
                    app.browser.last_error = Some(msg.clone());
                    app.log(LogLevel::Error, msg);
                    continue;
                }
                app.log(LogLevel::Ok, "提交闸门放行：回读一致、按钮可用、卷面未变；已先写入账本落盘，即将点击提交");
                schedule(app, Deferred::ClickSubmit);
            }
            BrowserEvent::Log(m) => app.log(LogLevel::Info, m),
            BrowserEvent::ViewportShot { ok, base64, vw, vh, error } => {
                if ok {
                    app.browser.page_shot = Some(PageShot { base64: base64.clone().unwrap_or_default(), vw, vh });
                    app.log(LogLevel::Info, format!("已截取页面视口（{vw} × {vh}），请在截图上点选目标位置"));
                } else {
                    app.log(LogLevel::Error, format!("截取页面视口失败：{}", error.clone().unwrap_or_default()));
                }
            }
        }
    }

    let now = Instant::now();
    if app.browser.snapshot.pending_pick.is_some() && now.duration_since(app.browser.last_poll_at) > Duration::from_millis(250) {
        app.browser.last_poll_at = now;
        if let Some(h) = &app.browser.handle {
            h.send(BrowserCommand::PollPick);
        }
    }

    let mut results = Vec::new();
    if let Some(rx) = &app.browser.ai_rx {
        while let Ok(r) = rx.try_recv() {
            results.push(r);
        }
    }
    for r in results {
        app.browser.ai_rx = None;
        apply_grade(app, r);
    }

    // 到点的延后动作（操作间隔已到）
    if let Some(d) = app.browser.deferred {
        let due = app.browser.next_action_at.is_none_or(|at| Instant::now() >= at);
        if due {
            app.browser.deferred = None;
            app.browser.next_action_at = None;
            execute_deferred(app, d);
        }
    }
    if app.browser.stage != Stage::Idle {
        app.ctx.request_repaint_after(Duration::from_millis(150));
    }
}

/// 弹窗：top 模式开启前的风险确认、steady 模式提交确认。
pub fn show_dialogs(app: &mut GradingApp, ui: &mut egui::Ui, p: &Palette) {
    let ctx = ui.ctx().clone();
    if app.browser.confirm_top {
        let mut do_start = false;
        let mut cancel = false;
        egui::Window::new("开启自动提交（top 模式）")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(&ctx, |ui| {
                ui.set_max_width(460.0);
                widgets::notice(ui, p, NoticeKind::Warn, "top 模式会在填分并回读一致后自动点击你拾取的提交按钮，可能直接改变学生成绩。");
                ui.label("请确认：只在自己有账号且已获授权的平台上使用；已先在 trial 模式验证过拾取与填分；你愿意承担自动提交的后果。");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if widgets::danger_button(ui, p, "我已确认风险，开启", true).clicked() {
                        do_start = true;
                    }
                    if widgets::secondary_button(ui, p, "取消").clicked() {
                        cancel = true;
                    }
                });
            });
        if do_start {
            app.browser.confirm_top = false;
            app.browser.loop_active = true;
            app.browser.handled = 0;
            app.browser.prev_shot_hash.clear();
            app.browser.stage = Stage::Idle;
            app.log(LogLevel::Warn, "已开启 top 连续阅卷：填分校验通过后会自动提交");
            send_capture(app, ShotPurpose::Cycle);
        } else if cancel {
            app.browser.confirm_top = false;
        }
    }
    if let Some(decision) = app.browser.confirm_steady.clone() {
        let mut submit = false;
        let mut discard = false;
        egui::Window::new("确认提交这份分数")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(&ctx, |ui| {
                ui.set_max_width(460.0);
                if let Some(d) = &decision {
                    ui.label(theme::strong(format!("AI 建议分数：{:.1}", d.score), 16.0, p.text));
                    if !d.comment.is_empty() {
                        ui.label(format!("评语：{}", d.comment));
                    }
                    if d.grade.review_requested {
                        widgets::notice(ui, p, NoticeKind::Warn, "模型/规则建议人工复核这一条，请确认分数是否合理。");
                    }
                }
                if let Some((ok, text)) = &app.browser.verify_result {
                    widgets::notice(ui, p, if *ok { NoticeKind::Ok } else { NoticeKind::Warn }, &format!("回读校验：{text}"));
                }
                ui.label("确认后软件会点击你拾取的提交按钮。提交结果以平台页面为准，本软件无法替你核验平台是否保存成功。");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if widgets::primary_button(ui, p, "确认提交", true).clicked() {
                        submit = true;
                    }
                    if widgets::secondary_button(ui, p, "取消（不提交）").clicked() {
                        discard = true;
                    }
                });
            });
        if submit {
            request_submit(app);
        } else if discard {
            app.browser.confirm_steady = None;
            stop_auto(app, "用户取消提交");
        }
    }
}

/// `.mode-card`：白底描边卡片，激活为蓝底蓝边蓝标题，含 ○/◉ 单选符号、标题、说明、可选警告徽标。
fn mode_card(ui: &mut Ui, p: &Palette, active: bool, title: &str, desc: &str, warn: Option<&str>, width: f32) -> Response {
    let resp = egui::Frame::NONE
        .fill(if active { p.accent_soft } else { p.panel })
        .stroke(Stroke::new(1.0, if active { p.accent } else { p.border_strong }))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width((width - 30.0).max(80.0));
            ui.set_min_height(62.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(if active { "◉" } else { "○" }).size(13.0).color(if active { p.accent } else { p.text_mid }));
                    ui.label(theme::strong(title, 13.0, if active { p.accent_deep } else { p.text }));
                    if let Some(w) = warn {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            widgets::badge_kind(ui, p, widgets::BadgeKind::Amber, w);
                        });
                    }
                });
                ui.add(egui::Label::new(RichText::new(desc).size(11.0).color(p.text_dim)).wrap());
            });
        })
        .response
        .interact(Sense::click());
    if resp.hovered() && !active {
        ui.painter().rect_stroke(resp.rect, CornerRadius::same(6), Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
    }
    resp
}

/// `.pick-slot`：底色 panel-soft / ok-soft / accent-soft，名称行 + 等宽细节行。
fn pick_slot(ui: &mut Ui, p: &Palette, icon: &str, name: &str, pick: Option<&PickResult>, pending: bool, width: f32) {
    let (bg, line) = if pick.is_some() {
        (p.ok_soft, p.ok)
    } else if pending {
        (p.accent_soft, p.accent)
    } else {
        (p.panel_soft, p.border)
    };
    egui::Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0, line))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width((width - 26.0).max(100.0));
            ui.set_min_height(48.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(icon).size(13.0).color(p.text));
                    ui.label(theme::strong(name, 12.0, p.text));
                    if pick.is_some() {
                        widgets::badge_kind(ui, p, widgets::BadgeKind::Green, "已拾取");
                    }
                });
                let detail_color = if pick.is_some() { p.ok_text } else { p.text_dim };
                match pick {
                    Some(pk) => {
                        let tag = pk.tag.clone().unwrap_or_else(|| if pk.mode == PickMode::Coordinate { "坐标".into() } else { "元素".into() });
                        ui.label(RichText::new(format!("x{:.0} y{:.0} · {}", pk.top_x, pk.top_y, tag)).font(egui::FontId::monospace(10.5)).color(detail_color));
                        if let Some(sel) = &pk.selector {
                            ui.add(egui::Label::new(RichText::new(sel.as_str()).font(egui::FontId::monospace(10.5)).color(detail_color)).wrap());
                        }
                    }
                    None => {
                        ui.label(RichText::new(if pending { "请在阅卷窗口里点击目标位置…" } else { "尚未拾取" }).font(egui::FontId::monospace(10.5)).color(detail_color));
                    }
                }
            });
        });
}

fn field_stack(ui: &mut Ui, p: &Palette, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        widgets::field_label(ui, p, label);
        add(ui);
    });
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    poll(app);

    // 题目截图预览窗口
    if let Some(tex) = &app.browser.shot_texture {
        if app.browser.shot_preview {
            let mut open = true;
            let mut close_now = false;
            egui::Window::new("题目截图预览").open(&mut open).default_size([520.0, 400.0]).show(ui.ctx(), |ui| {
                let avail = ui.available_size();
                let sz = tex.resolution_vec2();
                let scale = (avail.x / sz.x).min((avail.y - 40.0).max(120.0) / sz.y).min(1.0).max(0.05);
                ui.add(egui::Image::new(egui::load::SizedTexture::new(tex.id(), sz * scale)).max_size(sz * scale));
                if widgets::secondary_button(ui, &p, "关闭预览").clicked() {
                    close_now = true;
                }
            });
            if !open || close_now {
                app.browser.shot_preview = false;
            }
        }
    }

    egui::ScrollArea::vertical().id_salt("browser-scroll").auto_shrink([false, false]).show(ui, |ui| {
        // 顶部 info 提示条
        widgets::notice(
            ui,
            &p,
            NoticeKind::Info,
            "所有自动化动作都只作用于你自己的账号。本版是简化流程：拾取配置仅保存在当前会话；跨域 iframe 拾取、平台改版检测与原版五道提交安全闸门尚未移植；未在真实阅卷平台验证——首次使用请从试运行模式开始，验证前不要开启自动提交。",
        );
        ui.add_space(10.0);

        // ───────────────────────────── 阅卷平台
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "阅卷平台");
            widgets::hint(ui, &p, "选择器一律靠拾取取得，不硬编码任何平台选择器。");
            ui.add_space(10.0);
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(3, |cols| {
                // 浏览器内核
                field_stack(&mut cols[0], &p, "浏览器内核", |ui| {
                    let w = ui.available_width();
                    let cur = app.browser.kernel;
                    widgets::combo(ui, &p, "browser-kernel", cur.label(), w, |ui| {
                        for k in [BrowserKernel::Chrome, BrowserKernel::Edge] {
                            if ui.selectable_label(app.browser.kernel == k, k.label()).clicked() {
                                if app.browser.kernel != k {
                                    app.browser.kernel = k;
                                    app.browser.last_error = None;
                                }
                            }
                        }
                    });
                });
                // 网阅平台预设
                field_stack(&mut cols[1], &p, "网阅平台预设（节流建议）", |ui| {
                    let w = ui.available_width();
                    let cur = app.browser.preset.min(PRESETS.len() - 1);
                    widgets::combo(ui, &p, "browser-preset", PRESETS[cur].0, w, |ui| {
                        for (i, preset) in PRESETS.iter().enumerate() {
                            if ui.selectable_label(app.browser.preset == i, preset.0).clicked() && app.browser.preset != i {
                                app.browser.preset = i;
                                app.browser.throttle_ms = preset.3;
                                if app.browser.url_input.trim().is_empty() && !preset.1.is_empty() {
                                    app.browser.url_input = format!("https://{}", preset.1);
                                }
                            }
                        }
                    });
                    widgets::hint(ui, &p, PRESETS[cur].2);
                });
                // 网址
                field_stack(&mut cols[2], &p, "阅卷平台网址", |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let btn_label = if app.browser.open { "重新打开" } else { "打开页面" };
                        let w_in = (ui.available_width() - 108.0).max(120.0);
                        widgets::text_input(ui, &p, &mut app.browser.url_input, "https://YOUR_PLATFORM/…", w_in);
                        let can_open = !app.browser.url_input.trim().is_empty() && !app.browser.connecting;
                        if widgets::primary_button(ui, &p, if app.browser.connecting { "打开中…" } else { btn_label }, can_open).clicked() {
                            if let Some(h) = &app.browser.handle {
                                app.browser.prev_shot_hash.clear();
                                app.browser.last_error = None;
                                app.browser.connecting = true;
                                h.send(BrowserCommand::Open { url: app.browser.url_input.clone(), kernel: app.browser.kernel });
                            }
                        }
                    });
                });
            });
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let has_open = app.browser.open;
                let busy = app.browser.loop_active || app.browser.ai_busy || app.browser.stage != Stage::Idle;
                if widgets::secondary_button_enabled(ui, &p, "跳转", has_open && !busy).clicked() {
                    if let Some(h) = &app.browser.handle {
                        h.send(BrowserCommand::Navigate(app.browser.url_input.clone()));
                    }
                }
                if widgets::secondary_button_enabled(ui, &p, "关闭窗口", has_open).clicked() {
                    stop_auto(app, "关闭浏览器");
                    if let Some(h) = &app.browser.handle {
                        h.send(BrowserCommand::Close);
                    }
                }
                ui.add_space((ui.available_width() - 150.0).max(0.0));
                if has_open {
                    widgets::badge_kind(ui, &p, widgets::BadgeKind::Green, "窗口已打开");
                } else {
                    widgets::badge_kind(ui, &p, widgets::BadgeKind::Gray, "窗口未打开");
                }
            });
        });
        ui.add_space(16.0);

        // ───────────────────────────── 元素拾取
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "元素拾取");
            widgets::hint(ui, &p, "点击按钮后到阅卷窗口里点一下目标位置。三项都拾取完才算配置完成。");
            ui.add_space(8.0);
            let can_pick = app.browser.open && !app.browser.loop_active && !app.browser.ai_busy;
            let pending_pick = app.browser.snapshot.pending_pick;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for kind in [PickKind::QuestionRegion, PickKind::ScoreInput, PickKind::SubmitButton] {
                    let picked = app.browser.snapshot.picks.contains_key(&kind);
                    let picking = pending_pick == Some(kind);
                    let label = if picking { format!("正在拾取{}…", kind.label()) } else if picked { format!("✓ {}", kind.label()) } else { format!("拾取{}", kind.label()) };
                    if widgets::pick_button(ui, &p, &label, picked, picking, can_pick).clicked() {
                        if let Some(h) = &app.browser.handle {
                            h.send(BrowserCommand::StartPick(kind));
                            app.log(LogLevel::Info, format!("请到浏览器窗口里点击{}", kind.label()));
                        }
                    }
                }
                if pending_pick.is_some() {
                    if widgets::secondary_button(ui, &p, "取消拾取").clicked() {
                        if let Some(h) = &app.browser.handle {
                            h.send(BrowserCommand::CancelPick);
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = app.browser.snapshot.picks.len();
                    widgets::badge_kind(ui, &p, if n == 3 { widgets::BadgeKind::Green } else { widgets::BadgeKind::Gray }, &format!("{n} / 3 已拾取"));
                });
            });
            ui.add_space(8.0);
            // pick-grid
            let colw = (ui.available_width() - 20.0) / 3.0;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let picks = &app.browser.snapshot.picks;
                pick_slot(ui, &p, "▣", "题目区域", picks.get(&PickKind::QuestionRegion), pending_pick == Some(PickKind::QuestionRegion), colw);
                pick_slot(ui, &p, "◫", "分数输入框", picks.get(&PickKind::ScoreInput), pending_pick == Some(PickKind::ScoreInput), colw);
                pick_slot(ui, &p, "◉", "提交按钮", picks.get(&PickKind::SubmitButton), pending_pick == Some(PickKind::SubmitButton), colw);
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if widgets::secondary_button_enabled(ui, &p, "截取题目区域", app.browser.open).clicked() {
                    send_capture(app, ShotPurpose::Manual);
                }
                if app.browser.shot_b64.is_some() {
                    if widgets::secondary_button(ui, &p, if app.browser.shot_preview { "隐藏题目截图" } else { "查看题目截图" }).clicked() {
                        app.browser.shot_preview = !app.browser.shot_preview;
                    }
                    widgets::dim_text(ui, &p, &format!("截图 {} KB", app.browser.shot_b64.as_ref().map(|s| s.len() / 1024).unwrap_or(0)));
                }
            });
        });
        ui.add_space(16.0);

        // ───────────────────────────── 评分标准
        widgets::card(ui, &p, |ui| {
            ui.horizontal(|ui| {
                widgets::card_title(ui, &p, "评分标准");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let _ = widgets::secondary_button_enabled(ui, &p, "📸 截图一键提取细则", false)
                        .on_disabled_hover_text("截图提取评分细则服务已移植，但尚未接入本面板按钮");
                });
            });
            let full = ui.available_width();
            field_stack(ui, &p, "题目", |ui| {
                widgets::text_area(ui, &p, &mut app.browser.question.stem, "题干原文", 2, full);
            });
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(2, |cols| {
                field_stack(&mut cols[0], &p, "满分", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut app.browser.question.full_score, w, 0.5, Some((0.0, 200.0)));
                });
                field_stack(&mut cols[1], &p, "参考答案", |ui| {
                    let w = ui.available_width();
                    widgets::text_input(ui, &p, &mut app.browser.question.reference_answer, "", w);
                });
            });
            ui.add_space(8.0);
            field_stack(ui, &p, "得分点（每行一条）", |ui| {
                let mut sp = app.browser.question.scoring_points.join("\n");
                if widgets::text_area(ui, &p, &mut sp, "1. 正确列出方程 2 分\n\n2. 求解过程正确 3 分\n\n3. 结果带单位 1 分", 4, full).changed() {
                    app.browser.question.scoring_points = sp.lines().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                }
            });
        });
        ui.add_space(16.0);

        // ───────────────────────────── 批阅模式与运行
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "批阅模式与运行");
            widgets::hint(ui, &p, "默认稳健模式。提交动作不可逆，所以默认让机器等你。");
            ui.add_space(10.0);
            // 第一行 3 张模式卡
            let colw = (ui.available_width() - 20.0) / 3.0;
            let mut select_mode: Option<GradingMode> = None;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let cards: [(GradingMode, &str, &str, Option<&str>); 3] = [
                    (GradingMode::Trial, "🧪 试运行模式", "试改 1 份：填分并回读校验，等待你确认，绝不自动提交。首次在平台批阅强烈推荐！", None),
                    (GradingMode::Steady, "🛡️ 稳健模式", "填分后停下来等你确认提交；软件不会替你自动提交，由你在确认弹窗里决定。默认推荐。", None),
                    (GradingMode::Top, "⚡ 自动模式", "截图 → 评分 → 填分 → 按下平台的提交按钮，连续无人值守。限已充分验证的平台。", Some("会真实提交")),
                ];
                for (m, title, desc, warn) in cards {
                    if mode_card(ui, &p, app.browser.mode == m, title, desc, warn, colw).clicked() {
                        select_mode = Some(m);
                    }
                }
            });
            ui.add_space(10.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if mode_card(ui, &p, app.browser.mode == GradingMode::Standard, "仅评分模式", "仅 AI 评分，不自动填分。结果需要你自己动手录入。", None, colw).clicked() {
                    select_mode = Some(GradingMode::Standard);
                }
                ui.add_space(colw);
                ui.add_space(10.0);
            });
            if let Some(m) = select_mode {
                if !app.browser.loop_active && app.browser.stage == Stage::Idle {
                    app.browser.mode = m;
                } else {
                    app.log(LogLevel::Warn, "运行中不能切换批阅模式，请先停止");
                }
            }
            ui.add_space(10.0);

            // grid3 参数
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(3, |cols| {
                field_stack(&mut cols[0], &p, "连续处理份数上限", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut app.browser.max_papers, w, 1.0, Some((0.0, 10_000.0)));
                    widgets::hint(ui, &p, "0 = 不限，直到等不到下一份为止。");
                });
                field_stack(&mut cols[1], &p, "每步操作间隔（毫秒）", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut app.browser.throttle_ms, w, 50.0, Some((200.0, 30_000.0)));
                    widgets::hint(ui, &p, "填分、提交、每次核对之间至少间隔这么久；适当间隔可降低被平台判为机器人的概率。");
                });
                field_stack(&mut cols[2], &p, "下一份等待超时（秒）", |ui| {
                    let w = ui.available_width();
                    let mut secs = (app.browser.next_timeout_ms as f64 / 1000.0).max(1.0);
                    if widgets::number_box(ui, &p, &mut secs, w, 1.0, Some((1.0, 120.0))).changed() {
                        app.browser.next_timeout_ms = (secs * 1000.0) as u64;
                    }
                    widgets::hint(ui, &p, "超时仍未确认换到新答卷，会判为“提交结果不明”并停机，不会重试。");
                });
            });
            ui.add_space(10.0);

            // 运行按钮行
            let ai_ready = !app.db.settings.ai.base_url.trim().is_empty() && !app.db.settings.ai.model.trim().is_empty();
            let busy = app.browser.ai_busy || app.browser.loop_active || app.browser.stage != Stage::Idle || app.browser.connecting;
            let has_picks = app.browser.snapshot.picks.contains_key(&PickKind::QuestionRegion) && app.browser.snapshot.picks.contains_key(&PickKind::ScoreInput);
            let needs_submit = matches!(app.browser.mode, GradingMode::Steady | GradingMode::Top);
            let can_start = app.browser.open && !busy && ai_ready && has_picks && (!needs_submit || app.browser.snapshot.picks.contains_key(&PickKind::SubmitButton));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if widgets::primary_button(ui, &p, "开始连续阅卷", can_start).clicked() {
                    if app.browser.mode == GradingMode::Top {
                        app.browser.confirm_top = true;
                    } else {
                        app.browser.loop_active = true;
                        app.browser.handled = 0;
                        app.browser.prev_shot_hash.clear();
                        send_capture(app, ShotPurpose::Cycle);
                    }
                }
                if widgets::secondary_button_enabled(ui, &p, "批阅当前这份", can_start).clicked() {
                    app.browser.handled = 0;
                    app.browser.prev_shot_hash.clear();
                    app.browser.loop_active = false;
                    send_capture(app, ShotPurpose::Cycle);
                }
                let running = app.browser.loop_active || app.browser.stage != Stage::Idle;
                if widgets::danger_button(ui, &p, "停止", running).clicked() {
                    stop_auto(app, "用户点击停止");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, kind) = match app.browser.stage {
                        Stage::Idle if app.browser.loop_active => ("运行中", widgets::BadgeKind::Green),
                        Stage::Idle => ("未运行", widgets::BadgeKind::Gray),
                        Stage::Capturing => ("截取题目…", widgets::BadgeKind::Blue),
                        Stage::Grading => ("AI 评分中…", widgets::BadgeKind::Blue),
                        Stage::Filling => ("填分回读中…", widgets::BadgeKind::Blue),
                        Stage::Submitting => ("点击提交…", widgets::BadgeKind::Amber),
                        Stage::AwaitingConfirm => ("等待你确认提交", widgets::BadgeKind::Amber),
                        Stage::WaitingNext => ("等待下一份答卷…", widgets::BadgeKind::Blue),
                    };
                    widgets::badge_kind(ui, &p, kind, label);
                    if app.browser.handled > 0 {
                        widgets::badge_kind(ui, &p, widgets::BadgeKind::Gray, &format!("已处理 {} 份", app.browser.handled));
                    }
                });
            });
            if !ai_ready {
                widgets::sub_label(ui, &p, "请先在「设置」里配置 AI 接口地址与模型");
            } else if !has_picks {
                widgets::sub_label(ui, &p, "开始前请先打开页面并拾取题目区域与分数输入框（稳健 / 自动模式还需提交按钮）");
            }
            ui.add_space(4.0);
            widgets::hint(
                ui,
                &p,
                "单份失败只告警不中断（拾取配置缺失除外——那会整轮中止）。steady 模式不会自动提交，提交由你在确认弹窗里决定；top 模式会真的按下提交按钮。自动提交依赖真实阅卷平台，本机无法验证，请先小份数试跑并抽检平台结果。",
            );
        });
        ui.add_space(16.0);

        // ───────────────────────────── 评分结果与手动填分（有结果/截图/错误时才显示）
        let show_result = app.browser.last_ai.is_some() || app.browser.last_error.is_some() || app.browser.verify_result.is_some() || app.browser.last_readback.is_some();
        if show_result {
            widgets::card(ui, &p, |ui| {
                widgets::card_title(ui, &p, "评分结果与手动填分");
                if let Some(ai_res) = app.browser.last_ai.clone() {
                    if let Some(g) = &ai_res.grade {
                        widgets::result(ui, &p, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(format!("{:.1}", g.score)).font(egui::FontId::new(22.0, theme::bold_family())).color(p.accent_deep));
                                ui.label(egui::RichText::new(format!("/ {}", app.browser.question.full_score)).size(12.5).color(p.text_mid));
                                if g.review_requested {
                                    widgets::warn_badge(ui, &p, "建议人工复核");
                                } else {
                                    widgets::ok_badge(ui, &p, "可直接采用");
                                }
                                widgets::dim_text(ui, &p, &format!("置信度 {:.2}", g.confidence));
                            });
                            if !g.comment.is_empty() {
                                ui.add_space(3.0);
                                widgets::paragraph(ui, &p, &g.comment);
                            }
                            if !g.hit_points.is_empty() || !g.missed_points.is_empty() {
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    for pt in &g.hit_points {
                                        widgets::ok_badge(ui, &p, &format!("✓ {pt}"));
                                    }
                                    for pt in &g.missed_points {
                                        widgets::err_badge(ui, &p, &format!("✗ {pt}"));
                                    }
                                });
                            }
                        });
                        ui.add_space(8.0);
                    } else if !ai_res.text.is_empty() {
                        widgets::paragraph(ui, &p, &ai_res.text.chars().take(400).collect::<String>());
                        ui.add_space(8.0);
                    }
                }
                if let Some(e) = &app.browser.last_error {
                    widgets::notice(ui, &p, NoticeKind::Error, e);
                    ui.add_space(8.0);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    widgets::sub_label(ui, &p, "手动填分");
                    let mut text = app.browser.score_input_text.clone();
                    if widgets::text_input(ui, &p, &mut text, "例如 8", 80.0).changed() {
                        app.browser.score_input_text = text;
                    }
                    let can_fill = app.browser.open && !app.browser.ai_busy && app.browser.stage == Stage::Idle && !app.browser.awaiting_fill;
                    if widgets::secondary_button_enabled(ui, &p, "填入分数输入框", can_fill).clicked() {
                        if let Err(e) = start_manual_fill(app) {
                            app.browser.last_error = Some(e.clone());
                            app.log(LogLevel::Warn, e);
                        }
                    }
                    let can_submit_manual = can_request_submit(app);
                    if widgets::secondary_button_enabled(ui, &p, "提交…", can_submit_manual).clicked() {
                        app.browser.confirm_steady = Some(None);
                    }
                    if let Some((ok, text)) = &app.browser.verify_result {
                        if *ok {
                            widgets::ok_badge(ui, &p, &format!("回读一致：{text}"));
                        } else {
                            widgets::err_badge(ui, &p, &format!("回读不一致：{text}"));
                        }
                    }
                    if let Some(r) = &app.browser.last_readback {
                        if app.browser.verify_result.is_none() {
                            widgets::dim_text(ui, &p, &format!("最近回读：{r}"));
                        }
                    }
                });
            });
            ui.add_space(8.0);
        }
    });
}
