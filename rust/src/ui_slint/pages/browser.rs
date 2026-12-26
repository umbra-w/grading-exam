//! 浏览器阅卷页（Slint 界面）。
//!
//! 这一面不维护自己的状态机：每拍调用 egui 版 `ui::panels::browser::poll`（取回后台
//! 浏览器线程的事件、推进「截图 → 评分 → 填分 → 提交」的流程），再把 `app.browser`
//! 同步到页面属性。按钮回调只做「发命令 + 改标志」；两个确认弹层的处理照搬那边的
//! `show_dialogs`，只是改由 Slint 绘制。

use super::super::{fmt_num, generated, notice, SharedState, AppWin};
use crate::model::*;
use crate::services::browser::BrowserCommand;
use crate::ui::panels::browser::{self as logic, ShotPurpose, Stage};
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::cell::RefCell;
use std::time::{Duration, Instant};

/// 本页在 Slint 外壳里的序号（与 `ui/app.slint` 的导航顺序一致）。
const PAGE_INDEX: i32 = 3;

fn page(ui: &AppWin) -> generated::BrowserPage<'_> {
    generated::BrowserPage::get(ui)
}

/// 文本框与状态之间的同步记账。定时器每 150ms 跑一次，需要分清「状态被程序改了」
/// （应写进文本框）和「文本框被用户改了」（应解析后写回状态），所以记下上一次对齐时的值。
#[derive(Default)]
struct Sync {
    url: String,
    question: String,
    full_score: String,
    reference: String,
    points: String,
    max_papers: String,
    throttle: String,
    timeout: String,
    manual: String,
    /// 最近一次解码成 Slint 图像的截图（base64 原文），用来避免每拍重新解码。
    shot: Option<String>,
    shot_ok: bool,
    /// 最近一次转成顶部提示条的 toast 的产生时刻。
    toast: Option<Instant>,
    /// 上一拍是否处于「等你确认提交」。
    awaiting: bool,
}

thread_local! {
    static SYNC: RefCell<Sync> = RefCell::new(Sync::default());
}

/// 文本框、状态值与「上次对齐值」三者的比较结果。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    /// 三者一致，什么都不用做。
    Same,
    /// 状态被程序改了（或刚进入页面）：把状态的值写进文本框。
    Push,
    /// 文本框被用户改了：解析后写回状态。
    Pull,
}

fn align(page_text: &str, state_text: &str, shadow: &mut String, force: bool) -> Align {
    if force || state_text != shadow.as_str() {
        *shadow = state_text.to_string();
        Align::Push
    } else if page_text != state_text {
        Align::Pull
    } else {
        Align::Same
    }
}

/// 闭区间内的有限数字。
fn number_in(text: &str, lo: f64, hi: f64) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= lo && *v <= hi)
}

/// 闭区间内的整数（不接受小数与指数写法）。
fn integer_in(text: &str, lo: u64, hi: u64) -> Option<u64> {
    let t = text.trim();
    if t.contains(['.', 'e', 'E']) {
        return None;
    }
    t.parse::<u64>().ok().filter(|v| *v >= lo && *v <= hi)
}

/// 数值框填错时在页面上显示的原因；为空表示全部合法。
#[derive(Default)]
struct Hints {
    full_score: Option<String>,
    params: Vec<String>,
}

/// 把九个文本框和 `app.browser` 对齐。`force` 为真（刚进入页面）时一律以状态为准；
/// 否则只有「状态自己变了」才改写文本框，用户正在输入的内容不会被定时器冲掉。
/// 填错的数值不会静默变成 0：状态保持原值，并把原因写到页面上。
fn sync_texts(ui: &AppWin, app: &mut GradingApp, force: bool) {
    let p = page(ui);
    let mut hints = Hints::default();
    SYNC.with(|cell| {
        let mut s = cell.borrow_mut();
        let b = &mut app.browser;

        match align(p.get_url_text().as_str(), &b.url_input, &mut s.url, force) {
            Align::Push => p.set_url_text(b.url_input.clone().into()),
            Align::Pull => {
                b.url_input = p.get_url_text().to_string();
                s.url = b.url_input.clone();
            }
            Align::Same => {}
        }

        match align(p.get_question_text().as_str(), &b.question.stem, &mut s.question, force) {
            Align::Push => p.set_question_text(b.question.stem.clone().into()),
            Align::Pull => {
                b.question.stem = p.get_question_text().to_string();
                s.question = b.question.stem.clone();
            }
            Align::Same => {}
        }

        // 满分：0–200
        let shown = fmt_num(b.question.full_score);
        match align(p.get_full_score_text().as_str(), &shown, &mut s.full_score, force) {
            Align::Push => p.set_full_score_text(shown.into()),
            Align::Pull => match number_in(p.get_full_score_text().as_str(), 0.0, 200.0) {
                Some(v) => {
                    b.question.full_score = v;
                    s.full_score = fmt_num(v);
                }
                None => {
                    hints.full_score = Some(format!(
                        "满分需要是 0 到 200 之间的数字；当前输入没有生效，评分仍按 {} 分。",
                        fmt_num(b.question.full_score)
                    ))
                }
            },
            Align::Same => {}
        }

        match align(p.get_reference_text().as_str(), &b.question.reference_answer, &mut s.reference, force) {
            Align::Push => p.set_reference_text(b.question.reference_answer.clone().into()),
            Align::Pull => {
                b.question.reference_answer = p.get_reference_text().to_string();
                s.reference = b.question.reference_answer.clone();
            }
            Align::Same => {}
        }

        // 得分点：每行一条，空行忽略（与 egui 版一致）
        let joined = b.question.scoring_points.join("\n");
        match align(p.get_points_text().as_str(), &joined, &mut s.points, force) {
            Align::Push => p.set_points_text(joined.into()),
            Align::Pull => {
                b.question.scoring_points =
                    p.get_points_text().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                s.points = b.question.scoring_points.join("\n");
            }
            Align::Same => {}
        }

        // 连续处理份数上限：0–10000
        let shown = b.max_papers.to_string();
        match align(p.get_max_papers_text().as_str(), &shown, &mut s.max_papers, force) {
            Align::Push => p.set_max_papers_text(shown.into()),
            Align::Pull => match integer_in(p.get_max_papers_text().as_str(), 0, 10_000) {
                Some(v) => {
                    b.max_papers = v as u32;
                    s.max_papers = v.to_string();
                }
                None => hints.params.push(format!(
                    "「连续处理份数上限」需要是 0 到 10000 的整数；当前输入没有生效，仍按 {} 处理。",
                    b.max_papers
                )),
            },
            Align::Same => {}
        }

        // 每步操作间隔：200–30000 毫秒
        let shown = b.throttle_ms.to_string();
        match align(p.get_throttle_text().as_str(), &shown, &mut s.throttle, force) {
            Align::Push => p.set_throttle_text(shown.into()),
            Align::Pull => match integer_in(p.get_throttle_text().as_str(), 200, 30_000) {
                Some(v) => {
                    b.throttle_ms = v;
                    s.throttle = v.to_string();
                }
                None => hints.params.push(format!(
                    "「每步操作间隔」需要是 200 到 30000 的整数（毫秒）；当前输入没有生效，仍按 {} 处理。",
                    b.throttle_ms
                )),
            },
            Align::Same => {}
        }

        // 下一份等待超时：界面用秒（1–120），状态用毫秒
        let shown = fmt_num((b.next_timeout_ms as f64 / 1000.0).max(1.0));
        match align(p.get_timeout_text().as_str(), &shown, &mut s.timeout, force) {
            Align::Push => p.set_timeout_text(shown.into()),
            Align::Pull => match number_in(p.get_timeout_text().as_str(), 1.0, 120.0) {
                Some(v) => {
                    b.next_timeout_ms = (v * 1000.0).round() as u64;
                    s.timeout = fmt_num(b.next_timeout_ms as f64 / 1000.0);
                }
                None => hints.params.push(format!(
                    "「批完一份后等待多久再截下一份」需要是 1 到 120 之间的秒数；当前输入没有生效，仍按 {} 秒处理。",
                    fmt_num((b.next_timeout_ms as f64 / 1000.0).max(1.0))
                )),
            },
            Align::Same => {}
        }

        // 手动填分的分数
        match align(p.get_manual_score_text().as_str(), &b.score_input_text, &mut s.manual, force) {
            Align::Push => p.set_manual_score_text(b.score_input_text.clone().into()),
            Align::Pull => {
                b.score_input_text = p.get_manual_score_text().to_string();
                s.manual = b.score_input_text.clone();
            }
            Align::Same => {}
        }
    });
    p.set_full_score_hint(hints.full_score.unwrap_or_default().into());
    p.set_param_error(hints.params.join(" ").into());
}

/// 把状态写进页面的只读属性（不碰文本框）。
fn refresh(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let b = &app.browser;
    let picks = &b.snapshot.picks;

    // ── 阅卷平台
    p.set_win_open(b.open);
    p.set_connecting(b.connecting);
    p.set_win_badge(if b.connecting { "打开中…" } else if b.open { "窗口已打开" } else { "窗口未打开" }.into());
    p.set_can_open(!b.url_input.trim().is_empty() && !b.connecting);
    let busy = b.loop_active || b.ai_busy || b.stage != Stage::Idle;
    p.set_can_navigate(b.open && !busy);
    p.set_can_close(b.open);
    p.set_preset_hint(logic::PRESETS.get(b.preset).map(|x| x.2).unwrap_or_default().into());
    p.set_kernel(if b.kernel == BrowserKernel::Edge { 1 } else { 0 });
    p.set_preset((b.preset as i32).clamp(0, logic::PRESETS.len() as i32 - 1));

    // ── 元素拾取
    p.set_slot_question(pick_slot(PickKind::QuestionRegion, app));
    p.set_slot_score(pick_slot(PickKind::ScoreInput, app));
    p.set_slot_submit(pick_slot(PickKind::SubmitButton, app));
    let missing: Vec<&str> = [PickKind::QuestionRegion, PickKind::ScoreInput, PickKind::SubmitButton]
        .into_iter()
        .filter(|k| !picks.contains_key(k))
        .map(|k| k.label())
        .collect();
    p.set_pick_count(format!("{} / 3 已拾取", picks.len()).into());
    p.set_pick_note(if missing.is_empty() { String::new() } else { format!("还缺：{}", missing.join("、")) }.into());
    p.set_pick_done(missing.is_empty());
    p.set_picking(b.snapshot.pending_pick.is_some());
    p.set_can_pick(b.open && !b.loop_active && !b.ai_busy);
    p.set_has_shot(b.shot_b64.is_some());
    p.set_shot_preview(b.shot_preview);
    let shot_ok = SYNC.with(|c| c.borrow().shot_ok);
    p.set_shot_size(match &b.shot_b64 {
        Some(b64) if shot_ok => format!("截图 {} KB", b64.len() / 1024).into(),
        Some(_) => "截图无法解码，不能预览".into(),
        None => SharedString::default(),
    });

    // ── 批阅模式与运行
    p.set_mode(match b.mode {
        GradingMode::Trial => 0,
        GradingMode::Steady => 1,
        GradingMode::Top => 2,
        GradingMode::Standard => 3,
    });
    p.set_mode_locked(b.loop_active || b.stage != Stage::Idle);
    let can_start = can_start(app);
    p.set_can_start(can_start);
    p.set_running(b.loop_active || b.stage != Stage::Idle);
    let (label, kind) = stage_label(b.stage, b.loop_active);
    p.set_stage_text(label.into());
    p.set_stage_kind(kind.into());
    p.set_handled_text(if b.handled > 0 { format!("已处理 {} 份", b.handled) } else { String::new() }.into());
    p.set_start_hint(if can_start { String::new() } else { start_hint(app) }.into());

    // ── 评分结果与手动填分
    let show = b.last_ai.is_some() || b.last_error.is_some() || b.verify_result.is_some() || b.last_readback.is_some();
    p.set_show_result(show);
    let grade = b.last_ai.as_ref().and_then(|r| r.grade.as_ref());
    p.set_has_grade(grade.is_some());
    if let Some(g) = grade {
        p.set_res_score(format!("{:.1}", g.score).into());
        p.set_res_full(fmt_num(b.question.full_score).into());
        p.set_res_review(g.review_requested);
        p.set_res_confidence(format!("置信度 {:.2}", g.confidence).into());
        p.set_res_comment(g.comment.trim().into());
        p.set_res_hits(g.hit_points.join("、").into());
        p.set_res_missed(g.missed_points.join("、").into());
        p.set_res_raw(SharedString::default());
    } else {
        // 没有结构化结果时，把模型返回的原文截一段给用户看，方便判断是哪里出了问题。
        let raw = b.last_ai.as_ref().map(|r| r.text.chars().take(400).collect::<String>()).unwrap_or_default();
        p.set_res_score(SharedString::default());
        p.set_res_full(SharedString::default());
        p.set_res_review(false);
        p.set_res_confidence(SharedString::default());
        p.set_res_comment(SharedString::default());
        p.set_res_hits(SharedString::default());
        p.set_res_missed(SharedString::default());
        p.set_res_raw(raw.into());
    }
    p.set_res_error(b.last_error.clone().unwrap_or_default().into());
    match (&b.verify_result, &b.last_readback) {
        (Some((ok, text)), _) => {
            p.set_has_readback(true);
            p.set_readback_kind(if *ok { "green" } else { "red" }.into());
            p.set_readback_text(format!("{}：{text}", if *ok { "回读一致" } else { "回读不一致" }).into());
        }
        (None, Some(r)) => {
            p.set_has_readback(true);
            p.set_readback_kind("gray".into());
            p.set_readback_text(format!("最近回读：{r}").into());
        }
        (None, None) => p.set_has_readback(false),
    }
    p.set_can_fill(b.open && !b.ai_busy && b.stage == Stage::Idle && !b.awaiting_fill && picks.contains_key(&PickKind::ScoreInput));
    p.set_can_submit(logic::can_request_submit(app));
    let ai_ready = !app.db.settings.ai.base_url.trim().is_empty() && !app.db.settings.ai.model.trim().is_empty();
    let extracting = RUBRIC_RX.with(|c| c.borrow().is_some());
    p.set_extracting_rubric(extracting);
    p.set_can_extract_rubric(!extracting && ai_ready && b.shot_b64.is_some());
    p.set_guard_halted(b.guard.is_halted());
    p.set_guard_text(b.guard_halted_text.clone().into());

    // ── 确认弹层
    p.set_confirm_top(b.confirm_top);
    p.set_confirm_steady(b.confirm_steady.is_some());
    let decision = b.confirm_steady.as_ref().and_then(|d| d.as_ref());
    p.set_cs_has_decision(decision.is_some());
    if let Some(d) = decision {
        p.set_cs_score(format!("AI 建议分数：{:.1}", d.score).into());
        p.set_cs_comment(d.comment.trim().into());
        p.set_cs_review(d.grade.review_requested);
    } else {
        p.set_cs_score(SharedString::default());
        p.set_cs_comment(SharedString::default());
        p.set_cs_review(false);
    }
    p.set_cs_verify(b.verify_result.as_ref().map(|(_, text)| format!("回读校验：{text}")).unwrap_or_default().into());
    p.set_cs_verify_ok(b.verify_result.as_ref().map(|(ok, _)| *ok).unwrap_or(false));
}

/// 一个拾取格的显示数据。
fn pick_slot(kind: PickKind, app: &GradingApp) -> generated::PickSlot {
    let b = &app.browser;
    let pick = b.snapshot.picks.get(&kind);
    let pending = b.snapshot.pending_pick == Some(kind);
    let (detail, selector) = match pick {
        Some(pk) => {
            let tag = pk.tag.clone().unwrap_or_else(|| if pk.mode == PickMode::Coordinate { "坐标" } else { "元素" }.to_string());
            let iframe = if pk.in_iframe { " · iframe" } else { "" };
            (format!("x{:.0} y{:.0} · {tag}{iframe}", pk.top_x, pk.top_y), pk.selector.clone().unwrap_or_default())
        }
        None if pending => ("请在窗口中点击目标…".to_string(), String::new()),
        None => ("未拾取".to_string(), String::new()),
    };
    let button = match (pending, pick.is_some()) {
        (true, _) => "拾取中…".to_string(),
        (false, true) => "重拾".to_string(),
        (false, false) => "拾取".to_string(),
    };
    generated::PickSlot {
        name: kind.label().into(),
        detail: detail.into(),
        selector: selector.into(),
        in_iframe: pick.is_some_and(|pk| pk.in_iframe),
        picked: pick.is_some(),
        pending,
        button: button.into(),
    }
}

fn stage_label(stage: Stage, looping: bool) -> (&'static str, &'static str) {
    match stage {
        Stage::Idle if looping => ("运行中", "green"),
        Stage::Idle => ("未运行", "gray"),
        Stage::Capturing => ("截取题目…", "blue"),
        Stage::Grading => ("AI 评分中…", "blue"),
        Stage::Filling => ("填分回读中…", "blue"),
        Stage::Submitting => ("点击提交…", "amber"),
        Stage::AwaitingConfirm => ("等待你确认提交", "amber"),
        Stage::WaitingNext => ("等待下一份答卷…", "blue"),
    }
}

/// 与 egui 版「开始连续阅卷 / 批阅当前这份」按钮的可用条件一致。
fn can_start(app: &GradingApp) -> bool {
    let b = &app.browser;
    let picks = &b.snapshot.picks;
    let ai_ready = !app.db.settings.ai.base_url.trim().is_empty() && !app.db.settings.ai.model.trim().is_empty();
    let busy = b.ai_busy || b.loop_active || b.stage != Stage::Idle || b.connecting;
    let has_picks = picks.contains_key(&PickKind::QuestionRegion) && picks.contains_key(&PickKind::ScoreInput);
    let needs_submit = matches!(b.mode, GradingMode::Steady | GradingMode::Top);
    b.open && !busy && ai_ready && has_picks && !b.guard.is_halted() && (!needs_submit || picks.contains_key(&PickKind::SubmitButton))
}

/// 不能开始时，告诉用户最先卡在哪一条。
fn start_hint(app: &GradingApp) -> String {
    let b = &app.browser;
    let picks = &b.snapshot.picks;
    let ai_ready = !app.db.settings.ai.base_url.trim().is_empty() && !app.db.settings.ai.model.trim().is_empty();
    if !ai_ready {
        return "请先在「设置」里配置 AI 接口地址与模型".into();
    }
    if b.guard.is_halted() {
        return "提交闸门处于停机状态：请先确认平台侧是否已收到上一次提交，再点页面上方的「人工确认后放行」".into();
    }
    if b.connecting {
        return "正在打开阅卷页面…".into();
    }
    if !b.open {
        return "请先填写网址并打开阅卷页面".into();
    }
    if b.ai_busy || b.loop_active || b.stage != Stage::Idle {
        return "上一次批阅还在进行中：等它结束，或点「停止」后再开始".into();
    }
    if !picks.contains_key(&PickKind::QuestionRegion) {
        return "开始前请先拾取题目区域".into();
    }
    if !picks.contains_key(&PickKind::ScoreInput) {
        return "开始前请先拾取分数输入框".into();
    }
    if matches!(b.mode, GradingMode::Steady | GradingMode::Top) && !picks.contains_key(&PickKind::SubmitButton) {
        return "稳健 / 自动模式会提交，还需要先拾取提交按钮".into();
    }
    String::new()
}

/// 开始一轮：`looping` 为真是连续阅卷，否则只批阅当前这份。
fn begin_run(app: &mut GradingApp, looping: bool) {
    logic::start_cycle(app, looping);
}

/// 把最新截图解码成 Slint 图像。同一张截图只解码一次；解码失败时界面如实写明不能预览。
fn sync_shot(ui: &AppWin, app: &GradingApp) {
    let Some(b64) = &app.browser.shot_b64 else { return };
    if SYNC.with(|c| c.borrow().shot.as_deref() == Some(b64.as_str())) {
        return;
    }
    let decoded = decode_shot(b64);
    let ok = decoded.is_some();
    if let Some(img) = decoded {
        page(ui).set_shot(img);
    }
    SYNC.with(|c| {
        let mut s = c.borrow_mut();
        s.shot = Some(b64.clone());
        s.shot_ok = ok;
    });
}

/// base64 PNG → RGBA → Slint 图像。
fn decode_shot(b64: &str) -> Option<Image> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let rgba = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
    Some(Image::from_rgba8(buf))
}

/// egui 版用右下角的 toast 提示浏览器线程报的错；Slint 外壳没有 toast，这里把它转成顶部的提示条。
/// 只转达新产生且未过期的 toast，并且只在浏览器有事在跑或本页可见时转达。
fn surface_toast(ui: &AppWin, app: &mut GradingApp) {
    let Some((msg, ok, at)) = app.toast.clone() else { return };
    if SYNC.with(|c| c.borrow().toast == Some(at)) {
        return;
    }
    SYNC.with(|c| c.borrow_mut().toast = Some(at));
    if at.elapsed() > Duration::from_secs(4) {
        return;
    }
    let b = &app.browser;
    let active = b.open || b.connecting || b.ai_busy || b.stage != Stage::Idle || b.snapshot.pending_pick.is_some();
    if ui.get_page() != PAGE_INDEX && !active {
        return;
    }
    app.toast = None;
    notice(ui, msg, !ok);
}

/// 注册一个「取到可变状态 → 执行动作 → 刷新页面」的回调。动作里拿到的是普通的
/// `&mut GradingApp`，不能再借用状态；动作结束后先放掉可变借用，再以只读方式刷新页面属性。
macro_rules! action {
    ($ui:expr, $state:expr, $register:ident($arg:pat), $ui2:ident, $app:ident, $body:expr) => {{
        let weak = $ui.as_weak();
        let state = $state.clone();
        page($ui).$register(move |$arg| {
            let Some($ui2) = weak.upgrade() else { return };
            let mut guard = state.borrow_mut();
            let $app: &mut GradingApp = &mut guard;
            $body;
            drop(guard);
            refresh(&$ui2, &state.borrow());
        });
    }};
    ($ui:expr, $state:expr, $register:ident, $ui2:ident, $app:ident, $body:expr) => {{
        let weak = $ui.as_weak();
        let state = $state.clone();
        page($ui).$register(move || {
            let Some($ui2) = weak.upgrade() else { return };
            let mut guard = state.borrow_mut();
            let $app: &mut GradingApp = &mut guard;
            $body;
            drop(guard);
            refresh(&$ui2, &state.borrow());
        });
    }};
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    // 平台预设的名称只在一处定义（egui 版的 PRESETS），下拉框选项从这里带出。
    page(ui).set_preset_options(ModelRc::new(VecModel::from(
        logic::PRESETS.iter().map(|x| SharedString::from(x.0)).collect::<Vec<_>>(),
    )));

    // ── 阅卷平台
    action!(ui, state, on_open_clicked, ui, app, {
        let b = &mut app.browser;
        b.url_input = page(&ui).get_url_text().to_string();
        if b.url_input.trim().is_empty() || b.connecting {
            return;
        }
        b.prev_shot_hash.clear();
        b.last_error = None;
        b.connecting = true;
        let (url, kernel) = (b.url_input.clone(), b.kernel);
        b.handle.as_ref().map(|h| h.send(BrowserCommand::Open { url, kernel }));
    });
    action!(ui, state, on_navigate_clicked, ui, app, {
        let b = &mut app.browser;
        b.url_input = page(&ui).get_url_text().to_string();
        if !b.open {
            return;
        }
        b.last_error = None;
        let url = b.url_input.clone();
        b.handle.as_ref().map(|h| h.send(BrowserCommand::Navigate(url)));
    });
    action!(ui, state, on_close_clicked, ui, app, {
        logic::stop_auto(app, "关闭浏览器");
        app.browser.handle.as_ref().map(|h| h.send(BrowserCommand::Close));
    });
    action!(ui, state, on_kernel_changed(i), ui, app, {
        let next = if i == 1 { BrowserKernel::Edge } else { BrowserKernel::Chrome };
        if app.browser.kernel != next {
            app.browser.kernel = next;
            app.browser.last_error = None;
        }
    });
    action!(ui, state, on_preset_changed(i), ui, app, {
        let b = &mut app.browser;
        let idx = i.max(0) as usize;
        let Some(preset) = logic::PRESETS.get(idx) else { return };
        if b.preset != idx {
            b.preset = idx;
            b.throttle_ms = preset.3;
            if b.url_input.trim().is_empty() && !preset.1.is_empty() {
                b.url_input = format!("https://{}", preset.1);
            }
        }
    });

    // ── 元素拾取
    action!(ui, state, on_pick_clicked(i), ui, app, {
        let Some(kind) = kind_index(i) else { return };
        let can_pick = app.browser.open && !app.browser.loop_active && !app.browser.ai_busy;
        if !can_pick {
            return;
        }
        let sent = app.browser.handle.as_ref().map(|h| h.send(BrowserCommand::StartPick(kind))).is_some();
        if sent {
            app.log(LogLevel::Info, format!("请到浏览器窗口里点击{}", kind.label()));
        }
    });
    action!(ui, state, on_cancel_pick, ui, app, {
        app.browser.handle.as_ref().map(|h| h.send(BrowserCommand::CancelPick));
    });
    action!(ui, state, on_capture_clicked, ui, app, {
        if !app.browser.open {
            return;
        }
        logic::send_capture(app, ShotPurpose::Manual);
    });
    action!(ui, state, on_toggle_shot, ui, app, {
        let b = &mut app.browser;
        b.shot_preview = !b.shot_preview && b.shot_b64.is_some();
    });
    action!(ui, state, on_close_shot, ui, app, {
        app.browser.shot_preview = false;
    });

    // ── 页面改版检测（对比已拾取元素的结构指纹）
    action!(ui, state, on_check_drift_clicked, ui, app, {
        if !app.browser.open {
            notice(&ui, "请先打开阅卷页面", true);
            return;
        }
        let mut selectors = serde_json::Map::new();
        for (kind, key) in [
            (PickKind::QuestionRegion, "questionRegion"),
            (PickKind::ScoreInput, "scoreInput"),
            (PickKind::SubmitButton, "submitButton"),
        ] {
            let val = app
                .browser
                .snapshot
                .picks
                .get(&kind)
                .and_then(|pk| pk.selector.clone());
            selectors.insert(
                key.to_string(),
                match val {
                    Some(s) => serde_json::Value::String(s),
                    None => serde_json::Value::Null,
                },
            );
        }
        let selectors_json = serde_json::Value::Object(selectors).to_string();
        if let Some(h) = &app.browser.handle {
            h.send(BrowserCommand::Fingerprint { selectors_json });
            app.log(LogLevel::Info, "正在检查页面结构指纹…");
        }
    });

    // ── 截图一键提取评分细则（复用 services::ai::extract_rubric）
    action!(ui, state, on_extract_rubric_clicked, ui, app, {
        if RUBRIC_RX.with(|c| c.borrow().is_some()) {
            return;
        }
        let Some(b64) = app.browser.shot_b64.clone() else {
            notice(&ui, "请先截取题目区域", true);
            return;
        };
        let cfg = app.db.settings.ai.clone();
        if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
            notice(&ui, "请先在「设置」里配置 AI 接口与模型", true);
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        RUBRIC_RX.with(|c| *c.borrow_mut() = Some(rx));
        app.log(LogLevel::Info, "正在用截图提取评分细则…");
        app.rt.spawn(async move {
            let img = ImagePart { data: b64, mime: "image/png".to_string() };
            let r = crate::services::ai::extract_rubric(&cfg, &img, None).await;
            let _ = tx.send(r);
        });
    });

    // ── 在页面截图上点选坐标
    action!(ui, state, on_shot_pick_clicked(i), ui, app, {
        if !app.browser.open {
            notice(&ui, "请先打开阅卷页面，再在截图上点选", true);
            return;
        }
        let kind = match i {
            0 => PickKind::QuestionRegion,
            1 => PickKind::ScoreInput,
            _ => PickKind::SubmitButton,
        };
        SHOT_KIND.with(|c| *c.borrow_mut() = Some(kind));
        page(&ui).set_shot_target_name(kind.label().into());
        app.log(LogLevel::Info, format!("正在截取页面，请在截图上点选{}", kind.label()));
        if let Some(h) = &app.browser.handle {
            h.send(BrowserCommand::ViewportShot);
        }
    });

    {
        let weak = ui.as_weak();
        let state = state.clone();
        page(&ui).on_shot_drag(move |x1, y1, x2, y2| {
            let Some(ui) = weak.upgrade() else { return };
            let mut guard = state.borrow_mut();
            let app: &mut GradingApp = &mut guard;
            let Some(ps) = app.browser.page_shot.clone() else { return };
            let Some(kind) = SHOT_KIND.with(|c| c.borrow_mut().take()) else { return };
            page(&ui).set_pick_on_shot(false);
            let (x1, y1, x2, y2) = (x1 as f64, y1 as f64, x2 as f64, y2 as f64);
            let (xa, xb) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
            let (ya, yb) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
            let mut w = (xb - xa) * ps.vw;
            let mut h = (yb - ya) * ps.vh;
            // 拖动范围很小就是「点了一下」：只记中心点，不记矩形。
            if w < 6.0 && h < 6.0 {
                w = 0.0;
                h = 0.0;
            }
            let cx = (xa + xb) / 2.0 * ps.vw;
            let cy = (ya + yb) / 2.0 * ps.vh;
            app.log(
                LogLevel::Ok,
                format!(
                    "已在截图上点选{}：页面坐标 ({cx:.0}, {cy:.0}){}",
                    kind.label(),
                    if w > 0.0 { format!("，范围 {w:.0} × {h:.0}") } else { String::new() }
                ),
            );
            if let Some(handle) = &app.browser.handle {
                handle.send(BrowserCommand::Coordinate { kind, x: cx, y: cy, w, h });
            }
            drop(guard);
            refresh(&ui, &state.borrow());
        });
    }

    action!(ui, state, on_cancel_shot_pick, ui, app, {
        SHOT_KIND.with(|c| *c.borrow_mut() = None);
        page(&ui).set_pick_on_shot(false);
    });

    // ── 批阅模式与运行
    action!(ui, state, on_mode_selected(i), ui, app, {
        let mode = match i {
            0 => GradingMode::Trial,
            1 => GradingMode::Steady,
            2 => GradingMode::Top,
            _ => GradingMode::Standard,
        };
        // 运行中不允许换模式：中途换模式会让同一轮里的提交策略前后不一致。
        let locked = app.browser.loop_active || app.browser.stage != Stage::Idle;
        if locked {
            app.log(LogLevel::Warn, "运行中不能切换批阅模式，请先停止");
            notice(&ui, "运行中不能切换批阅模式，请先停止", true);
        } else {
            app.browser.mode = mode;
        }
    });
    action!(ui, state, on_start_clicked, ui, app, {
        if !can_start(app) {
            return;
        }
        if app.browser.mode == GradingMode::Top {
            // 自动提交必须二次确认：这里只弹出确认层，点了「我已确认风险」才真正开始。
            app.browser.confirm_top = true;
        } else {
            begin_run(app, true);
        }
    });
    action!(ui, state, on_grade_one_clicked, ui, app, {
        if !can_start(app) {
            return;
        }
        begin_run(app, false);
    });
    action!(ui, state, on_stop_clicked, ui, app, {
        logic::stop_auto(app, "用户点击停止");
    });

    // ── 手动填分
    action!(ui, state, on_fill_clicked, ui, app, {
        app.browser.score_input_text = page(&ui).get_manual_score_text().trim().to_string();
        if let Err(e) = logic::start_manual_fill(app) {
            notice(&ui, e, true);
        }
    });
    action!(ui, state, on_submit_clicked, ui, app, {
        if logic::can_request_submit(app) {
            app.browser.confirm_steady = Some(None);
        } else if app.browser.guard.is_halted() {
            notice(&ui, "提交闸门处于停机状态：请先确认平台侧状态，再点「人工确认后放行」", true);
        } else {
            notice(&ui, "尚未完成本份卷子的填分与回读校验，不能提交。请先点「填入分数输入框」并通过失焦回读。", true);
        }
    });
    action!(ui, state, on_release_halt_clicked, ui, app, {
        logic::release_guard_halt(app);
    });

    // ── 确认弹层（处理逻辑与 egui 版 show_dialogs 一致）
    action!(ui, state, on_confirm_top_ok, ui, app, {
        if !app.browser.confirm_top {
            return;
        }
        app.browser.confirm_top = false;
        app.browser.stage = Stage::Idle;
        app.log(LogLevel::Warn, "已开启 top 连续阅卷：填分校验通过后会自动提交");
        begin_run(app, true);
    });
    action!(ui, state, on_confirm_top_cancel, ui, app, {
        app.browser.confirm_top = false;
    });
    action!(ui, state, on_confirm_steady_ok, ui, app, {
        if app.browser.confirm_steady.is_none() {
            return;
        }
        logic::request_submit(app);
    });
    action!(ui, state, on_confirm_steady_cancel, ui, app, {
        if app.browser.confirm_steady.is_none() {
            return;
        }
        app.browser.confirm_steady = None;
        logic::stop_auto(app, "用户取消提交");
    });
}

/// 页面上三个拾取按钮的序号 → 拾取类型。
fn kind_index(i: i32) -> Option<PickKind> {
    match i {
        0 => Some(PickKind::QuestionRegion),
        1 => Some(PickKind::ScoreInput),
        2 => Some(PickKind::SubmitButton),
        _ => None,
    }
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    // 进入页面时文本框一律以状态为准。
    sync_shot(ui, app);
    sync_texts(ui, app, true);
    refresh(ui, app);
}

pub fn tick(ui: &AppWin, app: &mut GradingApp) {
    // 浏览器线程在页面不可见时也在工作，事件必须持续取回，否则流程会卡在半路。
    logic::poll(app);
    poll_extract_rubric(ui, app);
    surface_toast(ui, app);
    notice_awaiting_confirm(ui, app);
    restore_or_save_picks(app);
    if ui.get_page() != PAGE_INDEX {
        return;
    }
    sync_shot(ui, app);
    sync_page_shot(ui, app);
    sync_texts(ui, app, false);
    refresh(ui, app);
}

thread_local! {
    /// 正在通过「截图点选」拾取的目标。
    static SHOT_KIND: RefCell<Option<PickKind>> = const { RefCell::new(None) };
    /// 异步提取评分细则的回传通道。
    static RUBRIC_RX: RefCell<Option<std::sync::mpsc::Receiver<AICallResult>>> = const { RefCell::new(None) };
    /// 上次同步到页面的视口截图长度，用来避免重复解码同一张图。
    static PAGE_SEEN: RefCell<Option<usize>> = const { RefCell::new(None) };
    /// 上次保存到配置文件的拾取结果指纹。
    static PICKS_SEEN: RefCell<u64> = const { RefCell::new(0) };
    /// 上一拍浏览器窗口是否已打开，用来发现「刚打开」这个时刻。
    static OPEN_SEEN: RefCell<bool> = const { RefCell::new(false) };
}

fn poll_extract_rubric(ui: &AppWin, app: &mut GradingApp) {
    let outcome = RUBRIC_RX.with(|cell| {
        let mut guard = cell.borrow_mut();
        let rx = guard.as_ref()?;
        match rx.try_recv() {
            Ok(r) => {
                *guard = None;
                Some(r)
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                *guard = None;
                None
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        }
    });
    let Some(r) = outcome else { return };
    app.db.usage_totals.add(&r.usage);
    if !r.ok {
        let msg = r
            .diag
            .raw_snippet
            .clone()
            .unwrap_or_else(|| r.text.chars().take(120).collect());
        let full = format!("提取细则失败：{msg}");
        app.log(LogLevel::Error, full.clone());
        notice(ui, full, true);
        return;
    }
    let Some(data) = r.data else {
        notice(ui, "提取细则失败：未返回结构化数据", true);
        return;
    };
    let Ok(rubric) = serde_json::from_value::<ExtractedRubric>(data) else {
        notice(ui, "提取细则失败：结果格式异常", true);
        return;
    };
    if !rubric.stem.trim().is_empty() {
        app.browser.question.stem = rubric.stem;
    }
    if rubric.full_score > 0.0 {
        app.browser.question.full_score = rubric.full_score;
    }
    if !rubric.reference_answer.trim().is_empty() {
        app.browser.question.reference_answer = rubric.reference_answer;
    }
    if !rubric.scoring_points.is_empty() {
        app.browser.question.scoring_points = rubric.scoring_points;
    }
    app.persist();
    let msg = "已从截图提取评分细则，请人工核对".to_string();
    app.log(LogLevel::Ok, msg.clone());
    notice(ui, msg, false);
}

/// 把后台取回的视口截图显示到「截图点选」浮层。
fn sync_page_shot(ui: &AppWin, app: &GradingApp) {
    let Some(ps) = &app.browser.page_shot else { return };
    if PAGE_SEEN.with(|c| *c.borrow() == Some(ps.base64.len())) {
        return;
    }
    PAGE_SEEN.with(|c| *c.borrow_mut() = Some(ps.base64.len()));
    let Some(img) = decode_shot(&ps.base64) else {
        notice(ui, "页面截图解码失败，请重试", true);
        return;
    };
    let p = page(ui);
    p.set_page_shot(img);
    p.set_page_shot_ratio((ps.vh / ps.vw.max(1.0)) as f32);
    p.set_has_page_shot(true);
    if SHOT_KIND.with(|c| c.borrow().is_some()) {
        p.set_pick_on_shot(true);
    }
}

fn picks_fingerprint(app: &GradingApp) -> u64 {
    let mut fp: u64 = 1469598103934665603;
    for (kind, pick) in &app.browser.snapshot.picks {
        for v in [format!("{kind:?}"), pick.top_x.to_string(), pick.top_y.to_string(), pick.selector.clone().unwrap_or_default()] {
            for b in v.bytes() {
                fp ^= b as u64;
                fp = fp.wrapping_mul(1099511628211);
            }
        }
    }
    fp
}

/// 拾取配置的保存与恢复：刚打开某个平台时恢复上次保存的结果，拾取有变化时保存。
/// 配置按「协议 + 域名 + 路径」区分平台，与原版的做法一致。
pub fn restore_or_save_picks(app: &mut GradingApp) {
    let open = app.browser.open;
    let was_open = OPEN_SEEN.with(|c| c.replace(open));
    let key = crate::services::browser::pick_profile_key(&app.browser.snapshot.url);
    if open && !was_open && !key.is_empty() && app.browser.snapshot.picks.is_empty() {
        if let Some(saved) = app.db.pick_profiles.get(&key) {
            if let Ok(picks) = serde_json::from_value::<std::collections::HashMap<PickKind, PickResult>>(saved.clone()) {
                if !picks.is_empty() {
                    app.log(LogLevel::Info, format!("已恢复这个平台上次保存的拾取配置（{} 项）", picks.len()));
                    if let Some(h) = &app.browser.handle {
                        h.send(BrowserCommand::SetPicks { picks });
                    }
                }
            }
        }
    }
    let fp = picks_fingerprint(app);
    let prev = PICKS_SEEN.with(|c| c.replace(fp));
    if fp != prev && !app.browser.snapshot.picks.is_empty() && !key.is_empty() {
        if let Ok(value) = serde_json::to_value(&app.browser.snapshot.picks) {
            app.db.pick_profiles.insert(key, value);
            app.persist();
            app.log(LogLevel::Info, format!("拾取配置已保存（{} 项），下次打开同一平台会自动恢复", app.browser.snapshot.picks.len()));
        }
    }
}

/// 稳健模式的「等你确认提交」弹层只画在本页。老师如果正好切到了别的页面，
/// 流程会安静地停在那里，所以在刚进入这个状态时用外壳顶部的提示条叫一下。
fn notice_awaiting_confirm(ui: &AppWin, app: &GradingApp) {
    let awaiting = app.browser.confirm_steady.is_some();
    let was = SYNC.with(|c| c.borrow().awaiting);
    SYNC.with(|c| c.borrow_mut().awaiting = awaiting);
    if awaiting && !was && ui.get_page() != PAGE_INDEX {
        notice(ui, "有一份分数已填好并回读一致，等你确认是否提交：请回到「浏览器阅卷」页", false);
    }
}

#[test]
fn pick_card_buttons_stay_aligned() {
    use super::single::test_support as hs;
    use slint::platform::{PointerEventButton, WindowEvent};
    use std::{cell::Cell, rc::Rc};

    hs::install();
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let app = GradingApp::new_with(eframe::egui::Context::default(), dir.clone(), crate::services::store::StoreSource::Explicit);
    let state = Rc::new(RefCell::new(app));
    let ui = AppWin::new().unwrap();
    bind(&ui, &state);
    ui.set_page(PAGE_INDEX);
    ui.set_theme_style(2);
    ui.show().unwrap();
    let clicked = Rc::new(Cell::new(None));
    let result = clicked.clone();
    page(&ui).on_pick_clicked(move |idx| result.set(Some(idx)));
    let kind = PickKind::QuestionRegion;
    state.borrow_mut().browser.snapshot.picks.insert(
        kind,
        PickResult {
            kind,
            top_x: 476.,
            top_y: 450.,
            tag: Some("img".into()),
            selector: Some("img.papimg".into()),
            ..Default::default()
        },
    );
    for (width, height, open, name) in [
        (1280, 860, false, "picks"),
        (1040, 700, true, "picks-min"),
        (1920, 700, true, "picks-wide"),
        (1040, 1080, true, "picks-narrow"),
        (1280, 860, true, "picks-restored"),
    ] {
        let mut app = state.borrow_mut();
        app.browser.open = open;
        if open {
            app.browser.snapshot.picks.get_mut(&kind).unwrap().selector = Some("div.long-selector > ".repeat(30));
            app.browser.snapshot.pending_pick = Some(PickKind::ScoreInput);
        }
        ui.set_theme_dark(!open);
        ui.window().set_size(slint::PhysicalSize::new(width, height));
        enter(&ui, &mut app);
        drop(app);
        let pic = ui.window().take_snapshot().unwrap();
        if let Some(folder) = std::env::var_os("STARPAPER_TEST_SHOTS") {
            std::fs::create_dir_all(&folder).unwrap();
            let path = std::path::PathBuf::from(folder).join(format!("{name}.png"));
            image::save_buffer(path, pic.as_bytes(), pic.width(), pic.height(), image::ColorType::Rgba8).unwrap();
        }
        // 卡片行左右边距分别为 246、38，含两个 10px 列间距。点击各列右侧的同一位置。
        let step = (width as f32 - 246. - 38. + 10.) / 3.;
        for index in 0..3 {
            let right = 246. + step * (index + 1) as f32 - 10.;
            // 两侧内缘都应可点，按钮与卡片右边框之间须留白。
            for offset in [84., 16., 6.] {
                let position = slint::LogicalPosition::new(right - offset, 309.);
                let button = PointerEventButton::Left;
                ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
                ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
                assert_eq!(clicked.take(), (open && offset > 12.).then_some(index));
            }
        }
    }
    drop(ui);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}
