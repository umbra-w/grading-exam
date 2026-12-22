//! 浏览器阅卷：布局与结构对齐 Electron 版 `BrowserPanel.tsx`（notice → 阅卷平台 → 元素拾取 → 评分标准 → 批阅模式与运行）。
//! 驱动系统 Chrome/Edge + 原生 CDP；相对 Electron 版是简化流程（安全闸门、OOPIF 拾取、平台改版检测未移植），界面如实标注。

use crate::model::*;
use crate::services::ai;
use crate::services::browser::{BrowserCommand, BrowserEvent, BrowserHandle};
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

pub struct PendingFill {
    pub(crate) score_text: String,
    pub(crate) decision: Option<AiDecision>,
    pub(crate) manual: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShotPurpose {
    Manual,
    Cycle,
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
            kernel: BrowserKernel::Chrome,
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
    app.browser.confirm_steady = None;
    app.browser.pending_fill = None;
    app.browser.awaiting_fill = false;
    app.browser.awaiting_submit = false;
    app.log(LogLevel::Warn, format!("连续阅卷停止：{reason}"));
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
    if clip.is_none() {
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
    let cfg_label = format!("{} / {}", cfg.model, cfg.base_url);
    let question = app.browser.question.clone();
    let (tx, rx) = mpsc::channel();
    app.browser.ai_rx = Some(rx);
    app.browser.ai_busy = true;
    set_status(app, Stage::Grading);
    let ctx = app.ctx.clone();
    app.rt.spawn(async move {
        let images = vec![ImagePart { data: b64, mime: "image/png".into() }];
        let r = ai::grade_question(&cfg, &question, "", &images).await;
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

    match app.browser.mode {
        GradingMode::Standard => {
            app.log(LogLevel::Ok, "standard 模式：只给出建议，不操作平台输入框");
            app.browser.stage = Stage::Idle;
            app.browser.loop_active = false;
        }
        _ => {
            let Some(pick) = app.browser.snapshot.picks.get(&PickKind::ScoreInput).cloned() else {
                let msg = "尚未拾取分数输入框，无法填分";
                app.log(LogLevel::Error, msg);
                app.browser.last_error = Some(msg.into());
                stop_auto(app, msg);
                return;
            };
            let text = format_score(grade.score);
            app.browser.pending_fill = Some(PendingFill { score_text: text.clone(), decision: Some(decision), manual: false });
            app.browser.awaiting_fill = true;
            app.browser.awaiting_submit = false;
            app.browser.verify_result = None;
            set_status(app, Stage::Filling);
            if let Some(handle) = &app.browser.handle {
                send_fill(app, &pick, text);
            }
        }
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
                    app.browser.url_input = url.clone();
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
                app.browser.open = s.open;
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
                    if app.browser.shot_purpose == ShotPurpose::Cycle {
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
                if app.browser.shot_purpose == ShotPurpose::Cycle {
                    let hash = shot_hash(&b64);
                    let is_next = !app.browser.prev_shot_hash.is_empty();
                    if is_next && hash == app.browser.prev_shot_hash {
                        app.browser.wait_attempts += 1;
                        if app.browser.wait_attempts < 20 {
                            app.browser.stage = Stage::WaitingNext;
                            app.browser.next_action_at = Some(Instant::now() + Duration::from_millis(700));
                            app.log(LogLevel::Info, "页面题目未变化，继续等待下一份答卷…");
                        } else {
                            stop_auto(app, "等待超时：未检测到新的答卷");
                        }
                        continue;
                    }
                    app.browser.prev_shot_hash = hash;
                    app.browser.wait_attempts = 0;
                    start_ai_for_shot(app);
                }
            }
            BrowserEvent::Eval { value, error } => {
                if let Some(e) = error {
                    app.browser.last_error = Some(e.clone());
                    app.log(LogLevel::Error, format!("浏览器操作失败：{e}"));
                    app.browser.awaiting_fill = false;
                    app.browser.awaiting_submit = false;
                    app.browser.pending_fill = None;
                    if app.browser.loop_active {
                        stop_auto(app, &e);
                    } else {
                        set_status(app, Stage::Idle);
                    }
                    app.toast(false, e);
                    continue;
                }
                if app.browser.awaiting_fill {
                    app.browser.awaiting_fill = false;
                    let readback = value.as_ref().and_then(|v| v.as_str()).unwrap_or("").to_string();
                    app.browser.last_readback = Some(readback.clone());
                    let pending = app.browser.pending_fill.take();
                    match pending {
                        Some(pf) => {
                            let want = pf.score_text.trim().to_string();
                            let got = readback.trim().to_string();
                            let ok = !got.is_empty() && (got == want || got.parse::<f64>().ok().zip(want.parse::<f64>().ok()).map(|(a, b)| (a - b).abs() < 1e-6).unwrap_or(false));
                            app.browser.verify_result = Some((ok, format!("写入 {want}，回读 {got}")));
                            if ok {
                                app.log(LogLevel::Ok, format!("填分回读一致：{want}"));
                                if pf.manual {
                                    app.browser.stage = Stage::Idle;
                                } else {
                                    match app.browser.mode {
                                        GradingMode::Trial => {
                                            app.log(LogLevel::Ok, "trial 模式：已填分并回读一致，绝不提交");
                                            app.browser.loop_active = false;
                                            app.browser.stage = Stage::Idle;
                                        }
                                        GradingMode::Steady => {
                                            app.browser.confirm_steady = Some(pf.decision);
                                            app.browser.stage = Stage::AwaitingConfirm;
                                        }
                                        GradingMode::Top => {
                                            let Some(pick) = app.browser.snapshot.picks.get(&PickKind::SubmitButton).cloned() else {
                                                stop_auto(app, "尚未拾取提交按钮");
                                                continue;
                                            };
                                            app.browser.awaiting_submit = true;
                                            set_status(app, Stage::Submitting);
                                            if let Some(h) = &app.browser.handle {
                                                send_click(app, &pick);
                                            }
                                        }
                                        GradingMode::Standard => {}
                                    }
                                }
                            } else {
                                let msg = format!("填分回读不一致（写入 {want}，读到 {got}）——已阻止提交");
                                app.log(LogLevel::Error, msg.clone());
                                app.browser.last_error = Some(msg.clone());
                                stop_auto(app, &msg);
                                app.toast(false, msg);
                            }
                        }
                        None => {
                            app.browser.stage = Stage::Idle;
                        }
                    }
                } else if app.browser.awaiting_submit {
                    app.browser.awaiting_submit = false;
                    finish_handled(app, "已点击提交按钮（平台是否受理请人工确认）");
                } else if let Some(v) = value {
                    app.log(LogLevel::Info, format!("页面返回：{}", v));
                }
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

    if app.browser.stage == Stage::WaitingNext {
        if let Some(at) = app.browser.next_action_at {
            if Instant::now() >= at {
                app.browser.next_action_at = None;
                send_capture(app, ShotPurpose::Cycle);
            }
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
            app.browser.confirm_steady = None;
            if let Some(pick) = app.browser.snapshot.picks.get(&PickKind::SubmitButton).cloned() {
                app.browser.awaiting_submit = true;
                set_status(app, Stage::Submitting);
                if let Some(h) = &app.browser.handle {
                    send_click(app, &pick);
                }
            } else {
                app.log(LogLevel::Error, "尚未拾取提交按钮");
            }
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
                                app.browser.kernel = k;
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
                    widgets::hint(ui, &p, "适当间隔可降低被平台判为机器人的概率。");
                });
                field_stack(&mut cols[2], &p, "下一份等待超时（秒）", |ui| {
                    let w = ui.available_width();
                    let mut secs = (app.browser.next_timeout_ms as f64 / 1000.0).max(1.0);
                    if widgets::number_box(ui, &p, &mut secs, w, 1.0, Some((1.0, 120.0))).changed() {
                        app.browser.next_timeout_ms = (secs * 1000.0) as u64;
                    }
                    widgets::hint(ui, &p, "超时按\"批完了\"处理，并会如实说明是等超时结束的。");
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
                        if let Some(pick) = app.browser.snapshot.picks.get(&PickKind::ScoreInput).cloned() {
                            let text = app.browser.score_input_text.trim().to_string();
                            app.browser.pending_fill = Some(PendingFill { score_text: text.clone(), decision: None, manual: true });
                            app.browser.awaiting_fill = true;
                            set_status(app, Stage::Filling);
                            if let Some(h) = &app.browser.handle {
                                send_fill(app, &pick, text);
                            }
                        } else {
                            app.log(LogLevel::Warn, "尚未拾取分数输入框");
                        }
                    }
                    let can_submit_manual = app.browser.open && app.browser.stage == Stage::Idle && !app.browser.loop_active && app.browser.confirm_steady.is_none();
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
