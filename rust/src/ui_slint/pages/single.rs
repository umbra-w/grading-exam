//! 智能阅卷页（单题试评）。
//!
//! 表单放在 Slint 全局 `SinglePage` 里；发起任务、取回结果、读取截图这三件事直接复用
//! egui 版面板的函数（`ui::panels::single`），两个界面因此共享同一套状态 `app.single`
//! 与同一份结果处理，不会出现"两个界面对同一个结果给出不同解释"。

use super::super::{fmt_num, generated, notice, SharedState, AppWin};
use crate::core::objective;
use crate::model::*;
use crate::services::parse;
use crate::ui::panels::single as logic;
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global, ModelRc, SharedString, VecModel};

fn page(ui: &AppWin) -> generated::SinglePage<'_> {
    generated::SinglePage::get(ui)
}

/// 题型下拉框的顺序，与 `single.slint` 里的 options 一一对应。
const QTYPES: [QuestionType; 6] =
    [QuestionType::Choice, QuestionType::Judge, QuestionType::Fill, QuestionType::Short, QuestionType::Calc, QuestionType::Essay];

/// 结果区里原文最多显示的字符数：模型原始响应可能很长，全部铺开会让页面高得离谱。
const RAW_LIMIT: usize = 1500;

fn qtype_index(t: QuestionType) -> i32 {
    QTYPES.iter().position(|x| *x == t).unwrap_or(3) as i32
}

/// 满分必须是 0 到 1000 之间的数字；其它输入不采用，也不悄悄当成 0。
fn parse_score(raw: &str) -> Option<f64> {
    let v = raw.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0 && *v <= 1000.0)?;
    Some(v)
}

fn cut(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

fn verdict_label(v: objective::ObjectiveVerdict) -> &'static str {
    use objective::ObjectiveVerdict::*;
    match v {
        Correct => "正确",
        CorrectAlt => "等价写法，正确",
        Blank => "空白作答",
        Wrong => "错误",
        Suspect => "疑似写法差异，需复核",
    }
}

/// 一致性的原始取值是英文代码，界面上换成中文，并写明"一致"不等于"正确"。
fn agreement_text(code: &str) -> &'static str {
    match code {
        "consistent" => "各轮一致（不代表正确）",
        "minor" => "小幅分歧",
        "major" => "明显分歧",
        "contradictory" => "互相矛盾",
        _ => "有效轮数不足，无法判断",
    }
}

fn paper_state_text(state: PaperState) -> String {
    match state {
        PaperState::Normal => String::new(),
        PaperState::Blank => "空白卷".into(),
        PaperState::TaskFinished => "卷面显示已交卷".into(),
        PaperState::Mismatched => "卷面与题目不匹配".into(),
    }
}

fn strs(v: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(|s| SharedString::from(s.as_str())).collect::<Vec<_>>()))
}

fn empty_model() -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(Vec::<SharedString>::new()))
}

/// 把界面上的表单收进 `app.single`。发起任务前、以及取回结果的那一拍都会调用，
/// 后者是为了不把"等待期间用户继续输入的内容"用旧值覆盖掉。
fn pull_form(ui: &AppWin, app: &mut GradingApp) {
    let p = page(ui);
    let s = &mut app.single;
    s.qtype = QTYPES[p.get_qtype().clamp(0, 5) as usize];
    if let Some(v) = parse_score(p.get_full_score_text().as_str()) {
        s.full_score = v;
    }
    s.input_mode = p.get_input_mode().clamp(0, 1) as usize;
    s.stem = p.get_stem().to_string();
    s.reference_answer = p.get_reference_answer().to_string();
    s.scoring_points = p.get_scoring_points().to_string();
    s.raw_paper_text = p.get_raw_paper_text().to_string();
    s.student_name = p.get_student_name().to_string();
    s.student_exam_no = p.get_student_exam_no().to_string();
    s.student_answer = p.get_student_answer().to_string();
    s.runs = (p.get_runs_idx().clamp(0, 3) + 2) as u32;
}

/// 把 `app.single` 的表单写回界面。只在进入页面、以及任务改写了表单之后调用。
fn push_form(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let s = &app.single;
    p.set_qtype(qtype_index(s.qtype));
    if parse_score(p.get_full_score_text().as_str()) != Some(s.full_score) {
        p.set_full_score_text(fmt_num(s.full_score).into());
    }
    p.set_input_mode(s.input_mode.clamp(0, 1) as i32);
    p.set_stem(s.stem.clone().into());
    p.set_reference_answer(s.reference_answer.clone().into());
    p.set_scoring_points(s.scoring_points.clone().into());
    p.set_raw_paper_text(s.raw_paper_text.clone().into());
    p.set_student_name(s.student_name.clone().into());
    p.set_student_exam_no(s.student_exam_no.clone().into());
    p.set_student_answer(s.student_answer.clone().into());
    p.set_runs_idx(s.runs.clamp(2, 5) as i32 - 2);
}

fn sync_shots(ui: &AppWin, app: &GradingApp) {
    let shots: Vec<generated::SingleImageRow> = app
        .single
        .images
        .iter()
        .map(|(name, url)| generated::SingleImageRow { name: cut(name, 26).into(), size: format!("{} KB", url.len() / 1024).into() })
        .collect();
    page(ui).set_shots(ModelRc::new(VecModel::from(shots)));
}

/// 把评分状态、错误与各类结果写进只读属性。只在页面可见、且状态刚刚变化时调用。
fn sync(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let single = &app.single;
    p.set_busy(single.busy);
    p.set_last_error(single.last_error.clone().unwrap_or_default().into());

    match single.objective_result.as_ref() {
        None => p.set_obj_visible(false),
        Some(o) => {
            // 与 egui 版同一套配色：给分用绿；没给分时，需要复核用琥珀，明确判错用红。
            let tone = if o.awarded { "ok" } else if o.needs_review { "warn" } else { "danger" };
            p.set_obj_visible(true);
            p.set_obj_score(if o.awarded { fmt_num(single.full_score.max(1.0)) } else { "0".to_string() }.into());
            p.set_obj_verdict(verdict_label(o.verdict).into());
            p.set_obj_tone(tone.into());
            p.set_obj_reason(o.reason.clone().into());
            p.set_obj_norm(format!("归一化后比对：学生「{}」 vs 标准「{}」", o.normalized, o.expected).into());
        }
    }

    // 只有评分类任务的结果才进评分区；解析、优化的结果放在原文区。
    let is_grading = matches!(single.last_task, Some(logic::SingleTask::Grade) | Some(logic::SingleTask::Multi));
    let grade = single.last.as_ref().filter(|_| is_grading).and_then(|r| r.grade.as_ref().map(|g| (r, g)));
    match grade {
        None => {
            p.set_grade_visible(false);
            p.set_hit_points(empty_model());
            p.set_missed_points(empty_model());
            p.set_grade_warnings(empty_model());
        }
        Some((res, g)) => {
            p.set_grade_visible(true);
            p.set_grade_score(format!("{:.1}", g.score).into());
            p.set_grade_meta(format!("置信度 {:.2}（模型自评） · 模型 {} · 本次用量 {} tok", g.confidence, res.diag.model, res.usage.total).into());
            p.set_grade_review(g.review_requested);
            p.set_grade_ungradable(g.ungradable.unwrap_or(false));
            p.set_grade_paper_state(g.paper_state.map(paper_state_text).unwrap_or_default().into());
            p.set_grade_comment(g.comment.trim().to_string().into());
            p.set_hit_points(strs(&g.hit_points));
            p.set_missed_points(strs(&g.missed_points));
            p.set_grade_warnings(strs(&g.warnings));
            match &g.ensemble {
                None => p.set_grade_ensemble("".into()),
                Some(e) => {
                    p.set_ensemble_ok(e.agreement == "consistent");
                    p.set_grade_ensemble(
                        format!(
                            "多次评分：{} 轮有效，{}，分歧度 {:.2}；各轮共同未命中：{}",
                            e.runs,
                            agreement_text(&e.agreement),
                            e.disagreement,
                            if e.common_misses.is_empty() { "无".to_string() } else { e.common_misses.join("、") }
                        )
                        .into(),
                    );
                }
            }
        }
    }

    match (single.last_task, single.last.as_ref()) {
        (Some(logic::SingleTask::ParsePaper), Some(r)) => {
            p.set_raw_visible(true);
            p.set_raw_title("AI 解析结果（模型返回的原文；表单已按其中的第一道题回填）".into());
            p.set_raw_text(if r.text.trim().is_empty() { "模型没有返回可显示的文本。".to_string() } else { cut(&r.text, RAW_LIMIT) }.into());
        }
        (Some(logic::SingleTask::Optimize), Some(r)) => {
            p.set_raw_visible(true);
            p.set_raw_title("AI 优化结果".into());
            p.set_raw_text(
                if r.text.trim().is_empty() { "模型返回了结构化结果，优化后的得分点已写回左侧。".to_string() } else { cut(&r.text, RAW_LIMIT) }.into(),
            );
        }
        _ => p.set_raw_visible(false),
    }

    let hint = if single.busy {
        "正在调用模型，结果会显示在这里…"
    } else if single.last.is_none() && single.objective_result.is_none() {
        "填好左侧的评分标准与学生答案，再点「AI 评分」；客观题填了标准答案后可以点「本地比对」。结果会显示在这里。"
    } else {
        ""
    };
    p.set_hint(hint.into());
}

/// 发起 AI 评分前在 Rust 侧再校验一次：界面上的可用条件只看"是否非空"，
/// 去掉首尾空白后其实是空的情况要在这里拦住，并说明原因。
fn check_can_grade(app: &GradingApp) -> Result<(), String> {
    if app.single.busy {
        return Err("上一个任务还没有结束，请稍等".into());
    }
    if app.single.stem.trim().is_empty() {
        return Err("请先填写题干".into());
    }
    if app.single.student_answer.trim().is_empty() && app.single.images.is_empty() {
        return Err("请先填写学生答案，或添加答案截图".into());
    }
    if !(app.single.full_score.is_finite() && app.single.full_score > 0.0) {
        return Err("满分必须是大于 0 的数字".into());
    }
    Ok(())
}

/// 按钮回调的共同步骤：先收表单；`check_score` 为真时还要求满分是合法数字；
/// 然后执行动作，结束时把状态同步回界面。全程只借用一次应用状态。
fn act(ui: &AppWin, state: &SharedState, check_score: bool, f: impl FnOnce(&mut GradingApp)) {
    let mut app = state.borrow_mut();
    pull_form(ui, &mut app);
    if check_score && parse_score(page(ui).get_full_score_text().as_str()).is_none() {
        drop(app);
        notice(ui, "满分要填 0 到 1000 之间的数字", true);
        return;
    }
    f(&mut app);
    sync(ui, &app);
}

/// 清掉上一轮结果并发起评分任务。新任务的结果到达前，结果区不显示旧的分数。
fn start_grading(app: &mut GradingApp, task: logic::SingleTask) {
    match check_can_grade(app) {
        Err(e) => app.single.last_error = Some(e),
        Ok(()) => {
            app.single.last = None;
            app.single.objective_result = None;
            app.single.last_error = None;
            logic::spawn_task(app, task);
        }
    }
}

/// 把选中的图片读成数据地址并加入答案截图。读取失败只记日志，不影响其余图片。
fn add_images(app: &mut GradingApp, paths: impl IntoIterator<Item = std::path::PathBuf>) {
    for path in paths {
        match logic::read_image_as_data_url(&path) {
            Ok(url) => {
                let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                app.single.images.push((name, url));
            }
            Err(e) => app.log(LogLevel::Error, e),
        }
    }
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    // 文件对话框自带嵌套消息循环，期间定时器仍会触发并借用应用状态，所以必须先关掉对话框再借用。
    page(ui).on_pick_paper_file({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(path) = rfd::FileDialog::new().add_filter("试卷文件", &["txt", "md", "docx", "pdf"]).pick_file() else { return };
            let Some(ui) = weak.upgrade() else { return };
            let r = parse::parse_file(&path);
            let mut app = state.borrow_mut();
            if r.ok {
                app.single.raw_paper_text = r.text.clone().unwrap_or_default();
                let chars = app.single.raw_paper_text.chars().count();
                app.log(LogLevel::Ok, format!("已读取 {}（{chars} 字符）", r.name));
                // 上一步常见的错误就是"请先选择试卷文件"，文件读进来之后它不再成立。
                app.single.last_error = None;
            } else {
                let msg = format!("解析失败：{} {}", r.code.map(|c| c.as_str()).unwrap_or(""), r.message.clone().unwrap_or_default());
                app.single.last_error = Some(msg.clone());
                app.log(LogLevel::Error, msg);
            }
            page(&ui).set_paper_file_name(if r.ok { r.name.clone().into() } else { "".into() });
            push_form(&ui, &app);
            sync(&ui, &app);
        }
    });

    page(ui).on_parse_paper({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            act(&ui, &state, true, |app| {
                if app.single.raw_paper_text.trim().is_empty() {
                    app.single.last_error = Some("请先选择试卷文件，或粘贴试卷文本".into());
                    return;
                }
                if app.single.busy {
                    app.single.last_error = Some("上一个任务还没有结束，请稍等".into());
                    return;
                }
                app.single.last_error = None;
                logic::spawn_task(app, logic::SingleTask::ParsePaper);
            });
        }
    });

    page(ui).on_optimize({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            act(&ui, &state, true, |app| {
                if app.single.scoring_points.trim().is_empty() {
                    app.single.last_error = Some("请先填写得分点，再让 AI 扩充".into());
                    return;
                }
                if app.single.busy {
                    app.single.last_error = Some("上一个任务还没有结束，请稍等".into());
                    return;
                }
                app.single.optimize_raw = app.single.scoring_points.clone();
                app.single.last_error = None;
                logic::spawn_task(app, logic::SingleTask::Optimize);
            });
        }
    });

    page(ui).on_add_shots({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(paths) = rfd::FileDialog::new().add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"]).pick_files() else { return };
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            add_images(&mut app, paths);
            sync_shots(&ui, &app);
        }
    });

    page(ui).on_remove_shot({
        let weak = ui.as_weak();
        let state = state.clone();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            if i >= 0 {
                app.single.images.remove(i as usize);
            }
            sync_shots(&ui, &app);
        }
    });

    let grading = |task: logic::SingleTask| {
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            act(&ui, &state, true, |app| start_grading(app, task));
        }
    };
    page(ui).on_grade(grading(logic::SingleTask::Grade));
    page(ui).on_grade_multi(grading(logic::SingleTask::Multi));

    page(ui).on_grade_local({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            act(&ui, &state, false, |app| {
                // 「本地比对」按钮只在客观题、有标准答案、没有截图时出现；这里再挡一次，
                // 因为按钮的可用条件看的是界面文本，而比对用的是收进来的表单。
                let s = &app.single;
                let refused = if s.busy {
                    Some("请等当前任务结束后再比对")
                } else if !s.qtype.is_objective_typed() {
                    Some("本地比对只适用于选择、判断、填空题")
                } else if s.reference_answer.trim().is_empty() {
                    Some("客观题需要先填写标准答案")
                } else if !s.images.is_empty() {
                    Some("添加了截图时不能用本地比对，请先移除截图")
                } else {
                    None
                };
                if let Some(msg) = refused {
                    app.single.last_error = Some(msg.into());
                    return;
                }
                app.single.last_error = None;
                let opts = objective::CompareOptions::default();
                let r = objective::compare_objective(&app.single.student_answer, &app.single.reference_answer, &opts);
                app.log(
                    if r.awarded { LogLevel::Ok } else { LogLevel::Warn },
                    format!("客观题本地比对：{} · {}", verdict_label(r.verdict), r.reason),
                );
                app.single.objective_result = Some(r);
                app.single.last = None;
            });
        }
    });
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    push_form(ui, app);
    sync_shots(ui, app);
    sync(ui, app);
}

pub fn tick(ui: &AppWin, app: &mut GradingApp) {
    // 离开页面也要取回结果，否则 busy 会一直停在 true、复核队列也不会更新。
    let visible = ui.get_page() == 4;
    let in_flight = app.single.busy;
    logic::poll(app);
    if !visible || in_flight == app.single.busy {
        return;
    }
    if in_flight {
        // 先收下等待期间用户继续输入的内容，再把任务改写过的字段写回界面。
        pull_form(ui, app);
        push_form(ui, app);
    }
    sync(ui, app);
}

#[cfg(test)]
pub(crate) mod test_support {
    //! 无头渲染：把 Slint 窗口画进内存，不创建系统窗口。设置环境变量
    //! `GRADING_EXAM_SLINT_SHOT_DIR=<目录>` 时，每张图还会存成 PNG 供人工或像素脚本检查。

    use super::AppWin;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use slint::{ComponentHandle, PhysicalSize, SharedPixelBuffer};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// 与真实窗口一致的客户区大小。
    pub const SIZE: (u32, u32) = (1280, 860);

    thread_local! {
        static LAST_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    struct Headless;

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            LAST_WINDOW.with(|c| *c.borrow_mut() = Some(w.clone()));
            Ok(w)
        }
    }

    /// 安装无头平台。Slint 的平台与字体集合按线程管理，所以每个测试线程各安装一次。
    /// 字体不需要另外注册：无头窗口与真实窗口共用同一份字体集合，会自动发现系统字体。
    pub fn install() {
        if INSTALLED.with(|c| c.replace(true)) {
            return;
        }
        {
            // 平台一个线程只能设置一次。若别的测试先设置了自己的平台，这里的窗口不会被创建，
            // render() 会带着说明失败，而不是悄悄跳过。
            let _ = slint::platform::set_platform(Box::new(Headless));
        }
    }

    /// 把窗口画成 SIZE 大小的 RGB 图像。`name` 只用于保存文件。
    pub fn render(ui: &AppWin, name: &str) -> image::RgbImage {
        let win = LAST_WINDOW.with(|c| c.borrow().clone()).expect("无头窗口没有创建：测试进程里已有别的平台先注册，Headless 平台没有生效");
        win.set_size(PhysicalSize::new(SIZE.0, SIZE.1));
        slint::platform::update_timers_and_animations();
        ui.window().request_redraw();
        let mut buf = SharedPixelBuffer::<slint::Rgb8Pixel>::new(SIZE.0, SIZE.1);
        assert!(win.draw_if_needed(|r| {
            r.render(buf.make_mut_slice(), SIZE.0 as usize);
        }), "窗口没有请求重绘");
        let img = image::RgbImage::from_raw(SIZE.0, SIZE.1, buf.as_bytes().to_vec()).expect("像素缓冲尺寸不对");
        if let Ok(dir) = std::env::var("GRADING_EXAM_SLINT_SHOT_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = img.save(std::path::Path::new(&dir).join(format!("{name}.png")));
        }
        img
    }

    /// 图中与 `color` 各通道相差都不超过 `tol` 的像素个数。用来确认某个带颜色的区块确实画出来了。
    pub fn count_near(img: &image::RgbImage, color: [u8; 3], tol: u8) -> usize {
        count_near_in(img, color, tol, (0, 0, img.width(), img.height()))
    }

    /// 长游程的条数：区域内每一行里，连续至少 `min_len` 个像素都接近 `color` 就算一条。
    /// 徽章、提示条这类实色区块每行都会贡献一条；文字抗锯齿只产生一两个像素宽的边缘，算不出一条。
    pub fn solid_runs(img: &image::RgbImage, color: [u8; 3], tol: u8, region: (u32, u32, u32, u32), min_len: u32) -> usize {
        let (x0, y0, x1, y1) = region;
        let (x1, y1) = (x1.min(img.width()), y1.min(img.height()));
        let near = |x: u32, y: u32| {
            let p = img.get_pixel(x, y).0;
            (p[0] as i16 - color[0] as i16).abs() <= tol as i16 && (p[1] as i16 - color[1] as i16).abs() <= tol as i16 && (p[2] as i16 - color[2] as i16).abs() <= tol as i16
        };
        (y0..y1)
            .map(|y| {
                let (mut run, mut total) = (0, 0);
                for x in x0..x1 {
                    if near(x, y) {
                        run += 1;
                    } else {
                        if run >= min_len {
                            total += 1;
                        }
                        run = 0;
                    }
                }
                if run >= min_len {
                    total += 1;
                }
                total
            })
            .sum()
    }

    /// 同 [`count_near`]，但只统计矩形区域 `(x0, y0, x1, y1)` 内（右、下边界不含）。
    pub fn count_near_in(img: &image::RgbImage, color: [u8; 3], tol: u8, region: (u32, u32, u32, u32)) -> usize {
        let (x0, y0, x1, y1) = region;
        (y0..y1.min(img.height())).flat_map(|y| (x0..x1.min(img.width())).map(move |x| (x, y))).filter(|(x, y)| {
            let p = img.get_pixel(*x, *y).0;
            (p[0] as i16 - color[0] as i16).abs() <= tol as i16 && (p[1] as i16 - color[1] as i16).abs() <= tol as i16 && (p[2] as i16 - color[2] as i16).abs() <= tol as i16
        }).count()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support as hs;
    use super::*;
    use crate::services::store::StoreSource;

    const ACCENT: [u8; 3] = [0x35, 0x54, 0xC9];
    const TEXT: [u8; 3] = [0x22, 0x25, 0x2B];
    const SUCCESS_SOFT: [u8; 3] = [0xE3, 0xF4, 0xEC];
    const WARNING_SOFT: [u8; 3] = [0xFA, 0xEF, 0xD9];
    const DANGER: [u8; 3] = [0xC0, 0x39, 0x2B];
    const DANGER_SOFT: [u8; 3] = [0xFB, 0xE7, 0xE4];

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("grading-exam-slint-single-{tag}-{}", crate::model::now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 内容区最右侧 12px 里不能出现正文色的像素：那说明有文字被窗口右边缘裁掉了。
    fn assert_nothing_clipped_at_right(img: &image::RgbImage) {
        let (w, h) = (img.width(), img.height());
        let clipped = (w - 12..w)
            .flat_map(|x| (64..h - 34).map(move |y| (x, y)))
            .filter(|(x, y)| {
                let p = img.get_pixel(*x, *y).0;
                (p[0] as i16 - TEXT[0] as i16).abs() <= 30 && (p[1] as i16 - TEXT[1] as i16).abs() <= 30 && (p[2] as i16 - TEXT[2] as i16).abs() <= 30
            })
            .count();
        assert_eq!(clipped, 0, "内容区右侧 12px 内出现了正文色像素");
    }

    #[test]
    fn single_page_renders_empty_local_and_ai_results() {
        hs::install();
        let dir = temp_dir("states");
        let mut app = GradingApp::new_with(eframe::egui::Context::default(), dir.clone(), StoreSource::Explicit);
        let ui = AppWin::new().unwrap();
        ui.show().unwrap();
        ui.set_page(4);

        // ① 刚进页面：没有结果，显示提示块。
        enter(&ui, &mut app);
        let empty = hs::render(&ui, "single-empty-headless");
        assert!(hs::count_near(&empty, [0xFA, 0xF9, 0xF6], 3) > 10_000, "没有结果时的提示块没有画出来");
        assert_nothing_clipped_at_right(&empty);

        // ② 客观题本地比对（与界面上的「本地比对」按钮走同一个函数）。
        app.single.qtype = QuestionType::Choice;
        app.single.stem = "下列物质中，摩尔质量为 100 g/mol 的是（ ）".into();
        app.single.reference_answer = "B".into();
        app.single.student_answer = "b".into();
        let r = objective::compare_objective(&app.single.student_answer, &app.single.reference_answer, &objective::CompareOptions::default());
        assert!(r.awarded);
        app.single.objective_result = Some(r);
        enter(&ui, &mut app);
        let local = hs::render(&ui, "single-local-headless");
        assert!(hs::count_near(&local, ACCENT, 30) > 400, "表单填好后「AI 评分」主按钮应变为可用");
        assert!(hs::count_near(&local, SUCCESS_SOFT, 3) > 300, "本地比对结果的绿色徽章没有画出来");
        assert_nothing_clipped_at_right(&local);

        // ③ 多次评分的结果：建议复核、有分歧、有未命中点、有告警。
        let grade = GradeResult {
            score: 7.0,
            comment: "思路正确，计算过程的最后一步漏了单位。".into(),
            hit_points: vec!["列出 CaCO₃ 的摩尔质量算式".into(), "代入原子量".into()],
            missed_points: vec!["结果未标注单位 g/mol".into()],
            confidence: 0.62,
            review_requested: true,
            warnings: vec!["模型输出里有一处分数与评语不一致".into()],
            ensemble: Some(EnsembleSummary {
                runs: 3,
                scores: vec![7.0, 6.5, 7.5],
                disagreement: 0.71,
                agreement: "minor".into(),
                common_misses: vec!["结果未标注单位 g/mol".into()],
                contradictory_points: vec![],
            }),
            ..Default::default()
        };
        app.single.objective_result = None;
        app.single.last = Some(AICallResult {
            ok: true,
            text: "{}".into(),
            usage: TokenUsage { prompt: 900, completion: 120, total: 1020, cost_cny: 0.0 },
            diag: AICallDiag { model: "示例模型".into(), ..Default::default() },
            grade: Some(grade),
            data: None,
        });
        app.single.last_task = Some(logic::SingleTask::Multi);
        enter(&ui, &mut app);
        let ai = hs::render(&ui, "single-ai-headless");
        assert!(hs::count_near(&ai, WARNING_SOFT, 3) > 300, "「建议人工复核」徽章与多次评分提示没有画出来");
        assert!(hs::count_near(&ai, DANGER, 30) > 20, "未命中评分点没有画出来");
        assert!(hs::count_near(&ai, DANGER_SOFT, 3) < 300, "没有出错时不应出现错误条");
        assert_nothing_clipped_at_right(&ai);

        // ④ AI 调用失败：错误条必须出现。
        app.single.last = None;
        app.single.last_error = Some("AI 调用失败：HTTP 401：无效的 API Key".into());
        enter(&ui, &mut app);
        let failed = hs::render(&ui, "single-error-headless");
        assert!(hs::count_near(&failed, DANGER_SOFT, 3) > 2000, "错误条没有画出来");
        assert_nothing_clipped_at_right(&failed);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
