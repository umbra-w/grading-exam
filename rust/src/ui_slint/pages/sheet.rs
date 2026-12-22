//! 答题卡批改页（Slint 版）。
//!
//! 载图、客观题本地判分、主观题 AI 评分、Markdown 导出全部调用 egui 版
//! `ui::panels::sheet` 里的同一批函数，这里不重写算法。本文件只做两件事：
//! 把 `app.sheet` 的状态写进 `SheetPage` 全局，把界面上的操作写回 `app.sheet`。

use super::super::{fmt_num, generated, SharedState, AppWin};
use crate::core::sheet::{self as core_sheet, NormalizedRect, QuestionGradeResult, SheetGradeResult, SheetQuestionType};
use crate::model::*;
use crate::ui::panels::sheet::{SheetImage, SheetRegionUi};
use crate::ui::panels::sheet as logic;
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global, ModelRc, VecModel};
use std::cell::{Cell, RefCell};

// 生成类型的生命周期跟着窗口走，显式写出来，避免省略生命周期引起的编译警告。
fn page<'a>(ui: &'a AppWin) -> generated::SheetPage<'a> {
    generated::SheetPage::get(ui)
}

/// 还没有任何消息时显示的引导说明。
const DEFAULT_HINT: &str = "导入答题卡后，在图片空白处按下并拖动即可框出题区；客观题填写标准答案走本地识别，主观题填写评分要点后由 AI 评分。识别与 AI 评分结果都需人工复核。";

thread_local! {
    /// 上一次写进界面的状态指纹。相同时跳过刷新，避免每个定时周期都重建题区列表。
    static SYNCED: RefCell<String> = const { RefCell::new(String::new()) };
    /// 上一次回填编辑框时选中的题区；只有选中项变了才回填，避免打断正在输入的内容。
    static SYNCED_SEL: Cell<Option<usize>> = const { Cell::new(None) };
    /// 上一次生成显示用图片的文件；缩略图只在换图时生成一次。
    static SYNCED_IMG: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// 把会影响界面的字段拼成一个字符串，用来判断这一拍要不要刷新。
fn fingerprint(app: &GradingApp) -> String {
    use std::fmt::Write as _;
    let s = &app.sheet;
    let mut f = format!(
        "{:?}|{:?}|{}|{}|{:?}|{:?}|{:.2}|",
        s.image.as_ref().map(|i| (&i.name, i.width, i.height)),
        s.selected,
        s.ai_busy,
        s.draw_mode,
        s.msg,
        s.grade_result.as_ref().map(|r| (&r.graded_at, r.total_score, r.max_score)),
        s.zoom,
    );
    for r in &s.regions {
        let _ = write!(f, "{},{},{:?},{},{},{},{:?}|", r.question_no, r.title, r.kind, r.full_score, r.standard_answer, r.option_count, r.rect);
    }
    f
}

/// 这道题没有拿到有效分数（未配置标准答案、未配置 AI、AI 调用失败）。
/// 这类题记 0 分只是为了合计方便，界面上必须写明「未评分」，不能当成学生的 0 分。
fn needs_review(q: &QuestionGradeResult) -> bool {
    q.confidence <= 0.0
        && q.awarded_score <= 0.0
        && (q.comment.contains("未评分") || q.comment.contains("拒绝判分"))
}

/// 题区对应的批改结果：优先按「题号 + 位置」匹配，避免题号重复时串题。
fn find_grade<'a>(res: &'a SheetGradeResult, r: &SheetRegionUi) -> Option<&'a QuestionGradeResult> {
    res.questions
        .iter()
        .find(|q| q.question_no == r.question_no && q.rect == r.rect)
        .or_else(|| res.questions.iter().find(|q| q.question_no == r.question_no))
}

fn to_item(r: &SheetRegionUi, g: Option<&QuestionGradeResult>) -> generated::SheetRegionItem {
    let objective = matches!(r.kind, SheetQuestionType::Objective);
    let kind = if objective { "客观" } else { "主观" };
    let full = fmt_num(r.full_score);
    let mut it = generated::SheetRegionItem {
        x: r.rect.x as f32,
        y: r.rect.y as f32,
        w: r.rect.width as f32,
        h: r.rect.height as f32,
        is_objective: objective,
        label: format!("{} [{kind}] {full}分", r.question_no).into(),
        line1: format!("{}. {}", r.question_no, r.title).into(),
        kind_text: format!("[{kind}] {full}分").into(),
        full_text: format!("{full}分").into(),
        graded: g.is_some(),
        unscored: false,
        full: false,
        awarded_text: "".into(),
        conf_text: "".into(),
        comment: "".into(),
        badge: "".into(),
    };
    let Some(g) = g else { return it };
    it.comment = g.comment.clone().into();
    if needs_review(g) {
        it.unscored = true;
        it.badge = "未评".into();
    } else {
        it.awarded_text = fmt_num(g.awarded_score).into();
        it.conf_text = format!("置信度 {:.0}%", (g.confidence * 100.0).clamp(0.0, 999.0)).into();
        it.full = (g.awarded_score - g.full_score).abs() < 1e-9;
        it.badge = format!("{}/{}", fmt_num(g.awarded_score), fmt_num(g.full_score)).into();
    }
    it
}

/// 生成显示用的缩略图。识别与 AI 切片仍然使用原图像素；这里缩小只为了
/// 软件渲染器不必在每一帧重新采样整张扫描件。
fn photo_of(img: &SheetImage) -> Option<slint::Image> {
    let src = image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.rgba.clone())?;
    let longest = img.width.max(img.height) as u32;
    const MAX_SIDE: u32 = 1600;
    let scaled = if longest > MAX_SIDE {
        let ratio = MAX_SIDE as f64 / longest as f64;
        image::imageops::resize(
            &src,
            ((img.width as f64 * ratio).round() as u32).max(1),
            ((img.height as f64 * ratio).round() as u32).max(1),
            image::imageops::FilterType::Triangle,
        )
    } else {
        src
    };
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(scaled.as_raw(), scaled.width(), scaled.height());
    Some(slint::Image::from_rgba8(buf))
}

/// 把编辑区的输入框内容填成当前选中题区的值。只在进入页面与选中项变化时调用。
fn fill_edit(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let Some(r) = app.sheet.selected.and_then(|i| app.sheet.regions.get(i)) else {
        p.set_edit_heading("".into());
        return;
    };
    p.set_e_kind(if matches!(r.kind, SheetQuestionType::Subjective) { 1 } else { 0 });
    p.set_e_full_score(fmt_num(r.full_score).into());
    p.set_e_no(r.question_no.clone().into());
    p.set_e_title(r.title.clone().into());
    p.set_e_answer(r.standard_answer.clone().into());
    p.set_e_options(r.option_count.to_string().into());
    p.set_e_rubric(r.rubric.clone().into());
    p.set_edit_heading(format!("编辑第 {} 题参数", r.question_no).into());
}

fn parse_number(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// 把编辑区输入框里的内容写回当前选中的题区。
///
/// - 满分、选项数填得不合法时保留原值，不把非法输入当成 0；
/// - 题号留空或与其他题区重复时不写入，因为批改结果按题号匹配；
/// - 参数确实变了，就清掉旧的批改结果，避免界面继续显示与当前模板对不上的分数；
/// - `strict`（点「批改当前试卷」）时，不合法的满分与选项数直接报错并中止。
fn pull_edit(ui: &AppWin, app: &mut GradingApp, strict: bool) -> Result<(), String> {
    let p = page(ui);
    let Some(sel) = app.sheet.selected else { return Ok(()) };
    if sel >= app.sheet.regions.len() {
        return Ok(());
    }
    let kind = if p.get_e_kind() == 1 { SheetQuestionType::Subjective } else { SheetQuestionType::Objective };
    let full_raw = p.get_e_full_score().to_string();
    let full = parse_number(&full_raw).filter(|v| (0.0..=999.0).contains(v));
    let no = p.get_e_no().trim().to_string();
    let title = p.get_e_title().trim().to_string();
    let answer = p.get_e_answer().trim().to_uppercase();
    let options_raw = p.get_e_options().to_string();
    let options = options_raw.trim().parse::<usize>().ok().filter(|n| (2..=8).contains(n));
    let rubric = p.get_e_rubric().to_string();

    let dup_no = app.sheet.regions.iter().enumerate().any(|(i, x)| i != sel && x.question_no == no);
    let mut changed = false;
    if let Some(r) = app.sheet.regions.get_mut(sel) {
        if r.kind != kind {
            r.kind = kind;
            changed = true;
        }
        if let Some(v) = full {
            if (r.full_score - v).abs() > 1e-9 {
                r.full_score = v;
                changed = true;
            }
        }
        if !no.is_empty() && !dup_no && no != r.question_no {
            r.question_no = no.clone();
            changed = true;
        }
        if title != r.title {
            r.title = title;
            changed = true;
        }
        if kind == SheetQuestionType::Objective {
            if answer != r.standard_answer {
                r.standard_answer = answer;
                changed = true;
            }
            if let Some(n) = options {
                if r.option_count != n {
                    r.option_count = n;
                    changed = true;
                }
            }
        } else if rubric != r.rubric {
            r.rubric = rubric;
            changed = true;
        }
    }
    if changed {
        app.sheet.grade_result = None;
        app.sheet.objective_partial.clear();
    }
    if strict {
        if full.is_none() {
            return Err(format!("第 {} 题的满分填的不是数字：{full_raw:?}，请改成 0 到 999 之间的数", app.sheet.regions[sel].question_no));
        }
        if kind == SheetQuestionType::Objective && options.is_none() {
            return Err(format!("第 {} 题的选项数填的不是 2 到 8 的整数：{options_raw:?}", app.sheet.regions[sel].question_no));
        }
        if no.is_empty() || dup_no {
            return Err(format!("第 {} 题的题号为空或与其他题区重复，批改结果按题号对应，请改成不同的题号", app.sheet.regions[sel].question_no));
        }
    }
    Ok(())
}

/// 把 `app.sheet` 的状态写进界面。状态与上一次相同时不做任何事。
fn sync(ui: &AppWin, app: &GradingApp) {
    let fp = fingerprint(app);
    if SYNCED.with(|c| *c.borrow() == fp) {
        return;
    }
    SYNCED.with(|c| *c.borrow_mut() = fp);
    let p = page(ui);
    let s = &app.sheet;
    let img = s.image.as_ref();

    p.set_has_image(img.is_some());
    let img_key = img.map(|i| format!("{}|{}|{}|{}", i.name, i.width, i.height, i.rgba.len()));
    if SYNCED_IMG.with(|c| c.borrow().as_deref() != img_key.as_deref()) {
        SYNCED_IMG.with(|c| *c.borrow_mut() = img_key);
        p.set_photo(img.and_then(photo_of).unwrap_or_default());
        p.set_img_aspect(img.map(|i| i.width as f32 / i.height as f32).unwrap_or(1.0));
    }
    p.set_file_text(
        img.map(|i| format!("试卷：{}（{}×{}）", i.name, i.width, i.height))
            .unwrap_or_else(|| "试卷：未导入".to_string())
            .into(),
    );
    p.set_busy(s.ai_busy);
    p.set_draw_mode(s.draw_mode);
    p.set_draw_label(if s.draw_mode { "✓ 完成框选" } else { "框选题区" }.into());
    p.set_has_result(s.grade_result.is_some());
    p.set_zoom(s.zoom);
    p.set_zoom_text(format!("{:.0}%", s.zoom * 100.0).into());
    p.set_count_text(format!("共 {} 道题", s.regions.len()).into());
    p.set_empty_hint(
        if img.is_some() {
            "还没有题区。上方按钮显示「✓ 完成框选」时正处于框选模式，在左侧图片的空白处按下并拖动即可框出题目区域。"
        } else {
            "导入答题卡图片后，在左侧图片的空白处按下并拖动即可框出题目区域。"
        }
        .into(),
    );

    let (kind, text) = match &s.msg {
        Some((false, m)) => ("err", m.clone()),
        Some((true, m)) => ("ok", m.clone()),
        None => ("info", DEFAULT_HINT.to_string()),
    };
    p.set_status_kind(kind.into());
    p.set_status_text(text.into());

    let res = s.grade_result.as_ref();
    let items: Vec<generated::SheetRegionItem> =
        s.regions.iter().map(|r| to_item(r, res.and_then(|g| find_grade(g, r)))).collect();
    p.set_regions(ModelRc::new(VecModel::from(items)));

    if let Some(res) = res {
        let unscored = res.questions.iter().filter(|q| needs_review(q)).count();
        p.set_total_text(format!("{} / {}", fmt_num(res.total_score), fmt_num(res.max_score)).into());
        p.set_total_warn(unscored > 0);
        p.set_total_note(
            if unscored > 0 {
                format!("其中 {unscored} 道题未评分，需人工复核。上面的总分只含已评分的题，未评分的题不计为 0 分，这也不是最终成绩。")
            } else {
                "客观题：本地填涂识别 + 标准答案比对；主观题：AI 建议分。两类结果都需人工复核。".to_string()
            }
            .into(),
        );
    }

    let sel = s.selected;
    if SYNCED_SEL.with(|c| c.get()) != sel {
        SYNCED_SEL.with(|c| c.set(sel));
        fill_edit(ui, app);
    }
}

/// 选中的题区里有几道主观题，以及 AI 是否已配置（地址与模型都填了）。
fn subjective_and_ai(app: &GradingApp) -> (usize, bool) {
    let cfg = &app.db.settings.ai;
    let subjective = app.sheet.regions.iter().filter(|r| matches!(r.kind, SheetQuestionType::Subjective)).count();
    let ai_ready = !cfg.base_url.trim().is_empty() && !cfg.model.trim().is_empty();
    (subjective, ai_ready)
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    let p = page(ui);

    p.on_import_image({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            // 对话框打开期间不占用状态锁，定时器回调照常运行。
            let Some(path) = rfd::FileDialog::new().add_filter("答题卡图片", &["png", "jpg", "jpeg", "webp", "bmp"]).pick_file() else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            if app.sheet.ai_busy {
                return;
            }
            logic::load_image(&mut app, &path);
            drop(app);
            sync(&ui, &state.borrow());
        }
    });

    p.on_toggle_draw({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let mut app = state.borrow_mut();
            if !app.sheet.ai_busy {
                app.sheet.draw_mode = !app.sheet.draw_mode;
            }
            drop(app);
            if let Some(ui) = weak.upgrade() {
                sync(&ui, &state.borrow());
            }
        }
    });

    p.on_grade({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            if let Err(e) = pull_edit(&ui, &mut app, true) {
                app.sheet.msg = Some((false, e));
                drop(app);
                sync(&ui, &state.borrow());
                return;
            }
            let (subjective, ai_ready) = subjective_and_ai(&app);
            logic::start_grade(&mut app);
            // 没有主观题要走 AI 时，start_grade 直接汇总并用「批改完成」覆盖了
            // 「未配置 AI」的提示。这里按实际情况补回来，避免把未评分说成 0 分。
            if !app.sheet.ai_busy && subjective > 0 && !ai_ready {
                if let Some(res) = &app.sheet.grade_result {
                    app.sheet.msg = Some((
                        false,
                        format!(
                            "客观题已完成本地识别；{subjective} 道主观题因未配置 AI 保持「未评分（需人工复核）」，不代表 0 分。已评分部分 {} / {}。",
                            fmt_num(res.total_score),
                            fmt_num(res.max_score)
                        ),
                    ));
                }
            }
            drop(app);
            sync(&ui, &state.borrow());
        }
    });

    p.on_export_md({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let _ = pull_edit(&ui, &mut app, false);
            logic::export_sheet_markdown(&mut app);
            drop(app);
            sync(&ui, &state.borrow());
        }
    });

    p.on_zoom_in({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let mut app = state.borrow_mut();
            app.sheet.zoom = (app.sheet.zoom + 0.15).min(2.5);
            drop(app);
            if let Some(ui) = weak.upgrade() {
                sync(&ui, &state.borrow());
            }
        }
    });

    p.on_zoom_out({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let mut app = state.borrow_mut();
            app.sheet.zoom = (app.sheet.zoom - 0.15).max(0.4);
            drop(app);
            if let Some(ui) = weak.upgrade() {
                sync(&ui, &state.borrow());
            }
        }
    });

    p.on_zoom_reset({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let mut app = state.borrow_mut();
            app.sheet.zoom = 1.0;
            drop(app);
            if let Some(ui) = weak.upgrade() {
                sync(&ui, &state.borrow());
            }
        }
    });

    // 画布上按下：点在已有题区内就选中它；点在空白处则允许开始拖拽框选。
    p.on_canvas_press({
        let weak = ui.as_weak();
        let state = state.clone();
        move |nx, ny| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let _ = pull_edit(&ui, &mut app, false);
            let hit = app.sheet.regions.iter().position(|r| core_sheet::is_point_in_rect(nx as f64, ny as f64, r.rect));
            app.sheet.selected = hit;
            drop(app);
            page(&ui).set_drag_on_empty(hit.is_none());
            sync(&ui, &state.borrow());
        }
    });

    // 画布上松开：从空白处拖出的矩形（归一化宽高都大于 0.02）成为新题区。
    p.on_canvas_release({
        let weak = ui.as_weak();
        let state = state.clone();
        move |x1, y1, x2, y2| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let (x1, y1, x2, y2) = (x1 as f64, y1 as f64, x2 as f64, y2 as f64);
            let on_region = app.sheet.regions.iter().any(|r| core_sheet::is_point_in_rect(x1, y1, r.rect));
            if on_region || !app.sheet.draw_mode {
                return;
            }
            let rect = core_sheet::sanitize_normalized_rect(NormalizedRect {
                x: x1.min(x2),
                y: y1.min(y2),
                width: (x2 - x1).abs(),
                height: (y2 - y1).abs(),
            });
            if rect.width > 0.02 && rect.height > 0.02 {
                let n = app.sheet.regions.len() + 1;
                app.sheet.regions.push(SheetRegionUi {
                    id: format!("r-{}", &uuid::Uuid::new_v4().to_string()[..8]),
                    question_no: n.to_string(),
                    title: format!("第{n}题"),
                    kind: SheetQuestionType::Objective,
                    full_score: 5.0,
                    rect,
                    standard_answer: String::new(),
                    option_count: 4,
                    rubric: String::new(),
                });
                app.sheet.selected = Some(app.sheet.regions.len() - 1);
                app.sheet.grade_result = None;
                app.sheet.objective_partial.clear();
                app.sheet.msg = Some((true, format!("已框出第 {n} 题的题区，请在右侧设置题型、满分与标准答案。")));
                app.log(LogLevel::Info, format!("答题卡：新增题区 第{n}题"));
                drop(app);
                sync(&ui, &state.borrow());
            }
        }
    });

    p.on_pick({
        let weak = ui.as_weak();
        let state = state.clone();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            // 先把当前题区的编辑内容存好，再切换选中。
            let _ = pull_edit(&ui, &mut app, false);
            let i = i.max(0) as usize;
            app.sheet.selected = if i < app.sheet.regions.len() { Some(i) } else { None };
            drop(app);
            sync(&ui, &state.borrow());
        }
    });

    p.on_delete_region({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let _ = pull_edit(&ui, &mut app, false);
            if let Some(sel) = app.sheet.selected.take() {
                if let Some(r) = app.sheet.regions.get(sel) {
                    let no = r.question_no.clone();
                    app.sheet.regions.remove(sel);
                    app.sheet.grade_result = None;
                    app.sheet.objective_partial.clear();
                    app.sheet.msg = Some((true, format!("已删除第 {no} 题的题区。")));
                    app.log(LogLevel::Info, format!("答题卡：删除题区 第{no}题"));
                }
            }
            drop(app);
            sync(&ui, &state.borrow());
        }
    });

    p.on_edit_kind({
        let weak = ui.as_weak();
        let state = state.clone();
        move |_kind| {
            let Some(ui) = weak.upgrade() else { return };
            // 下拉框已经把 e-kind 改好，这里写回题区，让画布与列表的颜色跟着变。
            let mut app = state.borrow_mut();
            let _ = pull_edit(&ui, &mut app, false);
            drop(app);
            sync(&ui, &state.borrow());
        }
    });
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    // 进入页面：清掉指纹，强制把全部状态与编辑框重新写一遍。
    SYNCED.with(|c| c.borrow_mut().clear());
    sync(ui, app);
    fill_edit(ui, app);
}

pub fn tick(ui: &AppWin, app: &mut GradingApp) {
    // 取回主观题的 AI 评分结果。页面不可见时也要取，否则状态会停在「批改中」。
    let was_busy = app.sheet.ai_busy;
    logic::poll(app);
    if was_busy && !app.sheet.ai_busy {
        if let Some(res) = &app.sheet.grade_result {
            let n = res.questions.iter().filter(|q| needs_review(q)).count();
            if n > 0 {
                app.sheet.msg = Some((
                    false,
                    format!(
                        "批改结束：{n} 道题没有拿到有效分数，保持「未评分（需人工复核）」，不计为 0 分；已评分部分 {} / {}。",
                        fmt_num(res.total_score),
                        fmt_num(res.max_score)
                    ),
                ));
            }
        }
    }
    if ui.get_page() != 0 {
        return;
    }
    // 页面可见时把输入框里的内容写回状态；读输入框不会打断正在进行的输入。
    let _ = pull_edit(ui, app, false);
    sync(ui, app);
}

#[cfg(test)]
mod tests {
    //! 界面数据通路的纯函数部分：哪些题显示成「未评分」、徽标与列表行怎么拼、
    //! 题号重复时结果怎么对回题区。不创建窗口，不涉及渲染。
    use super::*;

    fn omr(answer: &str) -> core_sheet::OmrResult {
        core_sheet::OmrResult {
            question_no: String::new(),
            recognized_answer: answer.into(),
            options: Vec::new(),
            confidence: 0.9,
            is_blank: answer.is_empty(),
        }
    }

    fn core_region(r: &SheetRegionUi) -> core_sheet::SheetRegion {
        core_sheet::SheetRegion {
            id: r.id.clone(),
            question_no: r.question_no.clone(),
            title: r.title.clone(),
            kind: r.kind,
            full_score: r.full_score,
            rect: r.rect,
            standard_answer: if r.standard_answer.trim().is_empty() { None } else { Some(r.standard_answer.clone()) },
            option_count: Some(r.option_count),
            rubric: None,
        }
    }

    fn region(no: &str, x: f64) -> SheetRegionUi {
        SheetRegionUi {
            id: format!("r-{no}-{x}"),
            question_no: no.into(),
            title: format!("第{no}题"),
            kind: SheetQuestionType::Objective,
            full_score: 5.0,
            rect: NormalizedRect { x, y: 0.1, width: 0.2, height: 0.1 },
            standard_answer: "B".into(),
            option_count: 4,
            rubric: String::new(),
        }
    }

    #[test]
    fn unscored_questions_are_flagged_instead_of_counted_as_zero() {
        let subj = core_sheet::SheetRegion { question_no: "3".into(), kind: SheetQuestionType::Subjective, full_score: 10.0, ..Default::default() };
        // AI 没跑、AI 没返回分数：都是「未评分」
        assert!(needs_review(&core_sheet::failed_subjective_region(&subj)));
        assert!(needs_review(&core_sheet::grade_subjective_region(&subj, None, None, None)));
        // 客观题没填标准答案：拒绝判分
        let no_key = core_sheet::grade_objective_region(&core_sheet::SheetRegion { standard_answer: None, ..subj.clone() }, &omr("B"));
        assert!(needs_review(&no_key));

        // 学生确实没作答、或 AI 明确给了 0 分：这是真实的 0 分，不能标成未评分
        let blank = core_sheet::grade_objective_region(&core_sheet::SheetRegion { standard_answer: Some("B".into()), ..subj.clone() }, &omr(""));
        assert!(!needs_review(&blank));
        assert_eq!(blank.awarded_score, 0.0);
        let given_zero = core_sheet::grade_subjective_region(&subj, Some(0.0), Some("答非所问"), Some(0.0));
        assert!(!needs_review(&given_zero));
    }

    #[test]
    fn rows_carry_a_score_badge_only_after_grading() {
        let reg = region("1", 0.1);
        let pending = to_item(&reg, None);
        assert!(!pending.graded);
        assert_eq!(pending.badge.as_str(), "");
        assert_eq!(pending.label.as_str(), "1 [客观] 5分");
        assert_eq!(pending.line1.as_str(), "1. 第1题");

        let full = core_sheet::grade_objective_region(&core_region(&reg), &omr("B"));
        let got = to_item(&reg, Some(&full));
        assert!(got.graded && got.full && !got.unscored);
        assert_eq!(got.badge.as_str(), "5/5");
        assert_eq!(got.awarded_text.as_str(), "5");
        assert_eq!(got.conf_text.as_str(), "置信度 90%");

        let wrong = core_sheet::grade_objective_region(&core_region(&reg), &omr("A"));
        let zero = to_item(&reg, Some(&wrong));
        assert!(zero.graded && !zero.full && !zero.unscored);
        assert_eq!(zero.badge.as_str(), "0/5");

        let subj = SheetRegionUi { kind: SheetQuestionType::Subjective, ..region("2", 0.4) };
        let failed = core_sheet::failed_subjective_region(&core_region(&subj));
        let row = to_item(&subj, Some(&failed));
        assert!(row.graded && row.unscored);
        assert_eq!(row.badge.as_str(), "未评");
        assert_eq!(row.awarded_text.as_str(), "");
        assert_eq!(row.kind_text.as_str(), "[主观] 5分");
    }

    #[test]
    fn results_match_regions_by_position_when_numbers_repeat() {
        let a = region("1", 0.1);
        let b = region("1", 0.6);
        let res = SheetGradeResult::from_questions(
            "sheet-1",
            "scan.png",
            vec![
                core_sheet::grade_objective_region(&core_region(&a), &omr("B")),
                core_sheet::grade_objective_region(&core_region(&b), &omr("A")),
            ],
            "now",
        );
        // 两个题区题号相同：各自对回自己位置上的结果，而不是都取第一个。
        assert_eq!(find_grade(&res, &a).map(|q| q.awarded_score), Some(5.0));
        assert_eq!(find_grade(&res, &b).map(|q| q.awarded_score), Some(0.0));
    }
}
