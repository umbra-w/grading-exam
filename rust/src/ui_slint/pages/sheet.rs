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
    let _ = write!(
        f,
        "{}|{}|{}|{}|{:?}",
        s.current,
        s.pages.len(),
        s.batch,
        s.importing.is_some(),
        s.grade_result.as_ref().map(|g| &g.questions)
    );
    for r in &s.regions {
        let _ = write!(f, "{},{},{:?},{},{},{},{:?}|", r.question_no, r.title, r.kind, r.full_score, r.standard_answer, r.option_count, r.rect);
    }
    f
}

use crate::services::sheets::{self, pending as needs_review};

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
        it.conf_text =
            if g.manual { "已复核".into() } else { format!("置信度 {:.0}%", (g.confidence * 100.0).clamp(0.0, 999.0)).into() };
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
    if busy(&app.sheet) || page(ui).get_locked() {
        return Ok(());
    }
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
        invalidate(&mut app.sheet);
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
    if p.get_current() != s.current as i32 || p.get_selected() != s.selected.map_or(-1, |i| i as i32) {
        p.set_score("".into());
    }
    p.set_locked(s.grade_result.is_some() || s.pages.iter().any(|p| p.grade.is_some()));
    p.set_selected(s.selected.map_or(-1, |i| i as i32));
    p.set_busy(busy(s));
    p.set_batch(s.batch);
    p.set_importing(s.importing.is_some());
    p.set_page_count(s.pages.len() as i32);
    p.set_current(s.current as i32);
    p.set_progress(progress(s).into());
    p.set_draw_mode(s.draw_mode);
    p.set_draw_label(if s.draw_mode { "✓ 完成框选" } else { "框选题区" }.into());
    p.set_has_result(s.grade_result.is_some());
    p.set_zoom(s.zoom);
    p.set_zoom_text(format!("{:.0}%", s.zoom * 100.0).into());
    p.set_count_text(format!("共 {} 道题", s.regions.len()).into());
    p.set_empty_hint(
        if img.is_some() {
            "在图片上拖出题区，拖动框内移动，拖动右下角调整大小。"
        } else {
            "导入答卷后，拖动框选题区。在这里填写答案或评分要点。"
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

use logic::SheetState;

fn busy(s: &SheetState) -> bool {
    s.ai_busy || s.batch || s.importing.is_some()
}

fn invalidate(s: &mut SheetState) {
    s.grade_result = None;
    s.objective_partial.clear();
    for page in &mut s.pages {
        page.grade = None;
    }
}

fn adjust(mut r: NormalizedRect, x: f64, y: f64, to_x: f64, to_y: f64) -> NormalizedRect {
    if x >= r.x + r.width * 0.8 && y >= r.y + r.height * 0.8 {
        r.width = (to_x - r.x).max(0.02).min(1. - r.x);
        r.height = (to_y - r.y).max(0.02).min(1. - r.y);
    } else {
        r.x = (r.x + to_x - x).max(0.).min(1. - r.width);
        r.y = (r.y + to_y - y).max(0.).min(1. - r.height);
    }
    r
}

fn result(s: &SheetState, i: usize) -> Option<&SheetGradeResult> {
    if s.current == i {
        s.grade_result.as_ref()
    } else {
        s.pages.get(i)?.grade.as_ref()
    }
}

fn progress(s: &SheetState) -> String {
    let done = (0..s.pages.len()).filter(|&i| result(s, i).is_some_and(|g| !g.questions.iter().any(needs_review))).count();
    let mut text = format!("已评完 {done} / {} 份", s.pages.len());
    if let Some(i) = s.selected {
        let mut count = 0;
        let mut total = 0.;
        for q in (0..s.pages.len()).filter_map(|p| result(s, p)?.questions.get(i)).filter(|q| !needs_review(q)) {
            total += q.awarded_score;
            count += 1;
        }
        if count > 0 {
            text += &format!("    本题平均 {} 分（{} 份）", fmt_num(total / count as f64), count);
        }
    }
    text
}

fn show(app: &mut GradingApp, index: usize) -> anyhow::Result<()> {
    let s = &mut app.sheet;
    let page = s.pages.get(index).ok_or_else(|| anyhow::anyhow!("找不到这份答卷"))?;
    let image = image::load_from_memory(&page.bytes)?.into_rgba8();
    let name = page.name.clone();
    s.pages[s.current].grade = s.grade_result.take();
    s.current = index;
    SYNCED_IMG.with_borrow_mut(|c| *c = None);
    SYNCED.with_borrow_mut(String::clear);
    logic::show_image(app, name, image);
    app.sheet.grade_result = app.sheet.pages[index].grade.take();
    app.sheet.msg = None;
    Ok(())
}

fn poll_import(app: &mut GradingApp) {
    let Some(rx) = &app.sheet.importing else { return };
    let out = match rx.try_recv() {
        Ok(v) => v,
        Err(std::sync::mpsc::TryRecvError::Empty) => return,
        Err(_) => Err("导入线程中断".into()),
    };
    app.sheet.importing = None;
    match out {
        Err(e) => app.sheet.msg = Some((false, e)),
        Ok(pages) => {
            let start = app.sheet.pages.len();
            app.sheet.pages.extend(pages);
            if let Err(e) = show(app, start) {
                app.sheet.pages.truncate(start);
                app.sheet.msg = Some((false, e.to_string()));
            }
        }
    }
}

fn advance_batch(app: &mut GradingApp) {
    let next = (0..app.sheet.pages.len()).find(|&i| result(&app.sheet, i).is_none());
    if let Some(i) = next {
        if let Err(e) = show(app, i) {
            app.sheet.batch = false;
            app.sheet.msg = Some((false, e.to_string()));
            return;
        }
        logic::start_grade(app);
        if !app.sheet.ai_busy && app.sheet.grade_result.is_none() {
            app.sheet.batch = false;
        }
    } else {
        app.sheet.batch = false;
        app.sheet.msg = Some((true, "批量批改结束，可用「下一份待评」定位缺分项。".into()));
    }
}

fn template(bytes: &[u8]) -> anyhow::Result<Vec<SheetRegionUi>> {
    let regions: Vec<SheetRegionUi> = serde_json::from_slice(bytes)?;
    anyhow::ensure!(!regions.is_empty(), "模板中没有题区");
    for (i, r) in regions.iter().enumerate() {
        let b = r.rect;
        anyhow::ensure!(
            !r.id.is_empty()
                && !r.question_no.trim().is_empty()
                && !regions[..i].iter().any(|prev| prev.id == r.id || prev.question_no == r.question_no)
                && (0.0..=999.).contains(&r.full_score)
                && (2..=8).contains(&r.option_count)
                && b.x >= 0.
                && b.y >= 0.
                && b.width > 0.
                && b.height > 0.
                && b.x + b.width <= 1.000001
                && b.y + b.height <= 1.000001,
            "模板第 {} 项题号、参数或位置无效",
            i + 1
        );
    }
    Ok(regions)
}

fn bind_batch(ui: &AppWin, state: &SharedState) {
    let p = page(ui);
    p.on_import_image({
        let state = state.clone();
        let weak = ui.as_weak();
        move || {
            let Some(paths) = rfd::FileDialog::new().add_filter("答卷", &["png", "jpg", "jpeg", "webp", "bmp", "pdf"]).pick_files()
            else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            if busy(&app.sheet) {
                return;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            app.sheet.importing = Some(rx);
            app.sheet.msg = None;
            std::thread::spawn(move || {
                let _ = tx.send(sheets::load(&paths).map_err(|e| format!("导入失败：{e}")));
            });
            sync(&ui, &app);
        }
    });
    p.on_action({
        let state = state.clone();
        let weak = ui.as_weak();
        move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let path = match action.as_str() {
                "save" => rfd::FileDialog::new().add_filter("题区模板", &["json"]).set_file_name("题区模板.json").save_file(),
                "load" => rfd::FileDialog::new().add_filter("题区模板", &["json"]).pick_file(),
                "ink" => rfd::FileDialog::new().add_filter("批注图片", &["png"]).set_file_name("批改.png").save_file(),
                _ => None,
            };
            if matches!(action.as_str(), "save" | "load" | "ink") && path.is_none() {
                return;
            }
            let mut app = state.borrow_mut();
            if action == "stop" {
                app.sheet.batch = false;
                sync(&ui, &app);
                return;
            }
            if busy(&app.sheet) {
                return;
            }
            let outcome = (|| -> anyhow::Result<()> {
                pull_edit(&ui, &mut app, true).map_err(anyhow::Error::msg)?;
                let s = &mut app.sheet;
                match action.as_str() {
                    "save" => {
                        let bytes = serde_json::to_vec_pretty(&s.regions)?;
                        template(&bytes)?;
                        std::fs::write(path.unwrap(), bytes)?;
                        s.msg = Some((true, "题区模板已保存".into()));
                    }
                    "load" => {
                        let regions = template(&std::fs::read(path.unwrap())?)?;
                        if regions != s.regions {
                            invalidate(s);
                        }
                        s.regions = regions;
                        s.selected = Some(0);
                        fill_edit(&ui, &app);
                    }
                    "ink" => {
                        let img = s.image.as_ref().unwrap();
                        let g = s.grade_result.as_ref().ok_or_else(|| anyhow::anyhow!("请先批改"))?;
                        sheets::annotate(img.rgba.clone(), img.width as u32, img.height as u32, g)?
                            .save_with_format(path.unwrap(), image::ImageFormat::Png)?;
                        s.msg = Some((true, "批注图已导出".into()));
                    }
                    "correct" => {
                        let i = s.selected.ok_or_else(|| anyhow::anyhow!("请先选题"))?;
                        let score = parse_number(page(&ui).get_score().as_str()).ok_or_else(|| anyhow::anyhow!("请输入有效分数"))?;
                        sheets::correct(s.grade_result.as_mut().ok_or_else(|| anyhow::anyhow!("请先批改"))?, i, score)?;
                        page(&ui).set_score("".into());
                        s.msg = Some((true, format!("第 {} 题已改为 {score} 分", s.regions[i].question_no)));
                    }
                    "batch" => {
                        s.batch = true;
                        advance_batch(&mut app);
                    }
                    "unlock" => {
                        invalidate(s);
                        s.msg = None;
                    }
                    "reset" => {
                        s.pages.clear();
                        s.current = 0;
                        s.image = None;
                        s.grade_result = None;
                        s.msg = None;
                        s.selected = None;
                        s.zoom = 1.;
                    }
                    _ => {
                        let n = s.pages.len();
                        let i = match action.as_str() {
                            "prev" => s.current.saturating_sub(1),
                            "next" => s.current + 1,
                            _ => {
                                let mut target = None;
                                for k in 1..=n {
                                    let i = (s.current + k) % n;
                                    if let Some(g) = result(s, i) {
                                        if let Some(q) = g.questions.iter().position(needs_review) {
                                            target = Some((i, Some(q)));
                                            break;
                                        }
                                    } else {
                                        target = Some((i, None));
                                        break;
                                    }
                                }
                                let (i, q) = target.ok_or_else(|| anyhow::anyhow!("没有待评答卷"))?;
                                if q.is_some() {
                                    s.selected = q;
                                }
                                i
                            }
                        };
                        show(&mut app, i)?;
                    }
                }
                Ok(())
            })();
            if let Err(e) = outcome {
                app.sheet.msg = Some((false, e.to_string()));
            }
            sync(&ui, &app);
        }
    });
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    let p = page(ui);

    bind_batch(ui, state);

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
            if busy(&app.sheet) || page(&ui).get_locked() || !app.sheet.draw_mode {
                return;
            }
            if on_region {
                if let Some(i) = app.sheet.selected {
                    let r = app.sheet.regions[i].rect;
                    if (x2 - x1).abs() + (y2 - y1).abs() > 0.002 {
                        app.sheet.regions[i].rect = adjust(r, x1, y1, x2, y2);
                        if app.sheet.regions[i].rect != r {
                            invalidate(&mut app.sheet);
                        }
                    }
                }
                drop(app);
                sync(&ui, &state.borrow());
                return;
            }
            let rect = core_sheet::sanitize_normalized_rect(NormalizedRect {
                x: x1.min(x2),
                y: y1.min(y2),
                width: (x2 - x1).abs(),
                height: (y2 - y1).abs(),
            });
            if rect.width > 0.02 && rect.height > 0.02 {
                let mut n = app.sheet.regions.len() + 1;
                while app.sheet.regions.iter().any(|r| r.question_no == n.to_string()) {
                    n += 1;
                }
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
                invalidate(&mut app.sheet);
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
                    invalidate(&mut app.sheet);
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
    poll_import(app);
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
    if app.sheet.batch && !app.sheet.ai_busy {
        advance_batch(app);
    }
    if ui.get_page() != 0 {
        return;
    }
    // 页面可见时把输入框里的内容写回状态；读输入框不会打断正在进行的输入。
    if !busy(&app.sheet) {
        let _ = pull_edit(ui, app, false);
    }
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

#[cfg(test)]
mod interaction {
    use super::super::single::test_support as hs;
    use super::*;
    use std::rc::Rc;
    #[test]
    fn slint_eight_panels_and_sheet_callbacks() {
        hs::install();
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let app = GradingApp::new_with(eframe::egui::Context::default(), dir.clone(), crate::services::store::StoreSource::Explicit);
        let state = Rc::new(RefCell::new(app));
        let ui = AppWin::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1280, 860));
        ui.show().unwrap();
        bind(&ui, &state);
        super::super::browser::bind(&ui, &state);
        super::super::exam::bind(&ui, &state);
        let render = |name: &str| {
            let pic = ui.window().take_snapshot().unwrap();
            assert!(pic.as_slice().iter().any(|p| p.r.abs_diff(pic.as_slice()[0].r) > 60));
            if let Some(folder) = std::env::var_os("STARPAPER_TEST_SHOTS") {
                let path = std::path::PathBuf::from(folder);
                std::fs::create_dir_all(&path).unwrap();
                image::save_buffer(
                    path.join(format!("{name}.png")),
                    pic.as_bytes(),
                    pic.width(),
                    pic.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
        };
        // 同一窗口反复拉伸。右侧 16px 处应保持页面底色，越界的卡片或文字会占用该留白。
        let resize = |width: u32, height: u32| {
            ui.window().set_size(slint::PhysicalSize::new(width, height));
            let pic = ui.window().take_snapshot().unwrap();
            assert_eq!((pic.width(), pic.height()), (width, height));
            for row in pic.as_slice().chunks_exact(width as usize).skip(62) {
                assert_eq!(row[row.len() - 16], pic.as_slice()[0], "页面 {}，{width} × {height}", ui.get_page());
            }
        };
        for p in super::super::ALL.iter().rev() {
            ui.set_page(p.index);
            (p.enter)(&ui, &mut state.borrow_mut());
            (p.tick)(&ui, &mut state.borrow_mut());
            resize(1040, 700);
            resize(1920, 700);
            resize(1040, 1080);
            resize(1280, 860);
            render(&format!("page{}", p.index));
        }

        // 最小窗口下检查长文件名、评分点和浮层，按钮必须在窗口内可点。
        let click = |x, y| {
            use slint::platform::{PointerEventButton, WindowEvent};
            let position = slint::LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
            ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        ui.window().set_size(slint::PhysicalSize::new(1040, 700));
        ui.set_theme_dark(true);
        ui.set_page(4);
        let single = generated::SinglePage::get(&ui);
        single.set_full_score_text("100.5".into());
        single.set_hint("".into());
        single.set_grade_visible(true);
        single.set_grade_score("0.0".into());
        single.set_grade_ungradable(true);
        single.set_shots(slint::ModelRc::new(slint::VecModel::from(vec![generated::SingleImageRow {
            name: "用来测试上传答案截图时是否会挤出评分栏的长文件名.png".into(),
            size: "1369 KB".into(),
        }])));
        // 保持最小宽度，增高窗口以显示答案截图列表。
        resize(1920, 1080);
        resize(1040, 950);
        let removed = Rc::new(std::cell::Cell::new(None));
        let result = removed.clone();
        single.on_remove_shot(move |idx| result.set(Some(idx)));
        render("narrow-single");
        click(620., 886.);
        assert_eq!(removed.get(), Some(0));
        ui.window().set_size(slint::PhysicalSize::new(1040, 700));
        ui.set_page(5);
        let review = generated::ReviewPage::get(&ui);
        review.set_review_items(slint::ModelRc::new(slint::VecModel::from(vec![generated::ReviewItem {
            id: "r1".into(),
            title: "测试复核记录".repeat(16).into(),
            status: "待复核".into(),
            score_text: "4 / 10".into(),
            ..Default::default()
        }])));
        let draft = generated::ReviewDraft::get(&ui);
        review.on_review_toggle({
            let weak = ui.as_weak();
            move |id| generated::ReviewDraft::get(&weak.unwrap()).set_open_id(id)
        });
        review.set_hit_title("已命中评分点".into());
        let point = "答案需要完整写出公式和推理过程。".repeat(6);
        review.set_hit_points(slint::ModelRc::new(slint::VecModel::from(vec![point.clone().into()])));
        let toggled = Rc::new(RefCell::new(None));
        let result = toggled.clone();
        review.on_review_toggle_point(move |label, hit| *result.borrow_mut() = Some((label.to_string(), hit)));
        render("narrow-review");
        click(970., 138.);
        assert_eq!(draft.get_open_id(), "r1");
        resize(1600, 900);
        resize(1040, 700);
        render("narrow-points");
        click(300., 266.); // 点击换行后的第二行，回调仍应收到完整评分点。
        assert_eq!(toggled.take(), Some((point, false)));
        ui.set_page(3);
        let browser = generated::BrowserPage::get(&ui);
        browser.set_pick_on_shot(true);
        browser.set_has_page_shot(true);
        browser.set_shot_target_name("题目区域".into());
        render("shot-popup");
        click(980., 652.);
        assert!(!browser.get_pick_on_shot());
        browser.set_has_page_shot(false);
        ui.set_theme_dark(false);
        ui.set_compact(true);
        ui.window().set_size(slint::PhysicalSize::new(524, 102));
        render("compact");
        ui.set_compact(false);
        ui.window().set_size(slint::PhysicalSize::new(1040, 700));
        ui.set_page(2);
        let exam = generated::ExamPage::get(&ui);
        assert!(!exam.get_has_open());
        assert!(state.borrow().db.exams.is_empty());
        render("narrow-tasks");
        click(952., 106.);
        assert!(exam.get_has_open());
        ui.window().set_size(slint::PhysicalSize::new(1280, 860));
        assert!(exam.get_e_subject().is_empty());
        assert!(state.borrow().db.exams.is_empty());
        let id = {
            let mut app = state.borrow_mut();
            let a = app.exam.editing.as_mut().unwrap();
            let q = &mut a.exam.questions[0];
            q.kind = QuestionType::Choice;
            q.reference_answer = Some("B".into());
            q.full_score = 2.;
            a.exam.id.clone()
        };
        exam.invoke_save_exam();
        assert!(state.borrow().db.exams.contains_key(&id));
        exam.set_e_title("本班试卷".into());
        exam.invoke_open_exam(id.clone().into());
        exam.invoke_open_exam(id.into());
        assert_eq!(exam.get_e_title().as_str(), "本班试卷");
        exam.set_new_name("学生甲".into());
        exam.set_new_exam_no("301".into());
        exam.set_new_answers("1=B".into());
        exam.invoke_add_sheet();
        exam.invoke_grade(false);
        let (from_disk, _) = crate::services::store::load_db(&dir);
        let saved = from_disk.exams.values().next().unwrap();
        assert_eq!(saved.results.len(), 1);
        assert_eq!(saved.results[0].total, 2.);
        assert_eq!(saved.exam.title, "本班试卷");
        exam.invoke_new_exam();
        exam.set_new_name("学生乙".into());
        exam.set_new_exam_no("302".into());
        exam.set_new_answers("1=自变量".into());
        exam.invoke_add_sheet();
        state.borrow_mut().exam.editing.as_mut().unwrap().exam.questions[0].reference_answer = Some("自变量".into());
        exam.invoke_grade(false);
        let rt = state.borrow().rt.handle().clone();
        let answer = serde_json::json!({"score":7,"confidence":0.96,"comment":"有依据"});
        let (cfg, _mock) = rt.block_on(crate::services::ai::tests::mock_grades(vec![answer]));
        state.borrow_mut().db.settings.ai = cfg;
        exam.invoke_grade_ai();
        for _ in 0..200 {
            super::super::exam::tick(&ui, &mut state.borrow_mut());
            if !exam.get_ai_busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!exam.get_ai_busy());
        assert!(exam.get_has_ai_scores());
        exam.set_new_name("学生丙".into());
        exam.set_new_exam_no("303".into());
        exam.set_new_answers("1=作答".into());
        exam.invoke_add_sheet();
        exam.invoke_grade(true);
        let (saved, _) = crate::services::store::load_db(&dir);
        let results = &saved.exams.values().find(|a| a.sheets.len() == 2).unwrap().results;
        assert_eq!(results[0].total, 7.);
        assert_eq!(results[1].details[0].pending, Some(true));
        ui.set_notice("".into());
        // 侧栏 208px + 表格宽度切换点 940px，来回跨过临界宽度。
        for width in [1149, 1148, 1147, 1040, 1148, 1920, 1040] {
            resize(width, 700);
        }
        render("narrow-exam");
        ui.window().set_size(slint::PhysicalSize::new(1280, 860));
        ui.set_page(0);
        let p = page(&ui);
        let mut data = std::io::Cursor::new(vec![]);
        image::RgbaImage::from_pixel(400, 600, image::Rgba([255; 4])).write_to(&mut data, image::ImageFormat::Png).unwrap();
        for _ in 0..2 {
            state.borrow_mut().sheet.pages.push(sheets::Scan {
                name: "同名.png".to_string(),
                bytes: data.get_ref().clone(),
                grade: None,
            });
        }
        show(&mut state.borrow_mut(), 0).unwrap();
        sync(&ui, &state.borrow());
        p.invoke_canvas_press(0.1, 0.1);
        p.invoke_canvas_release(0.1, 0.1, 0.5, 0.2);
        assert_eq!(p.get_selected(), 0);
        assert_eq!(p.get_e_no().as_str(), "1");
        p.set_e_answer("A".into());
        tick(&ui, &mut state.borrow_mut());
        render("selected");
        let bytes = serde_json::to_vec(&state.borrow().sheet.regions).unwrap();
        assert!(template(&bytes).unwrap() == state.borrow().sheet.regions);
        assert!(template(b"[]").is_err());
        p.invoke_canvas_press(0.2, 0.12);
        p.invoke_canvas_release(0.2, 0.12, 0.25, 0.17);
        assert!(state.borrow().sheet.regions[0].rect.x > 0.14);
        p.invoke_canvas_press(0.54, 0.24);
        p.invoke_canvas_release(0.54, 0.24, 0.9, 0.4);
        assert!(state.borrow().sheet.regions[0].rect.width > 0.7);
        p.invoke_grade();
        p.set_score("3.5".into());
        p.invoke_action("correct".into());
        p.invoke_grade();
        assert_eq!(state.borrow().sheet.grade_result.as_ref().unwrap().total_score, 3.5);
        p.invoke_action("pending".into());
        assert_eq!(p.get_current(), 1);
        assert!(!p.get_has_result());
        p.invoke_action("batch".into());
        tick(&ui, &mut state.borrow_mut());
        assert!(p.get_has_result());
        p.invoke_action("prev".into());
        assert_eq!(state.borrow().sheet.grade_result.as_ref().unwrap().total_score, 3.5);
        ui.set_theme_dark(true);
        resize(1040, 700);
        resize(1920, 1080);
        resize(1280, 860);
        render("marked");
        p.invoke_action("unlock".into());
        assert!(!p.get_locked());
        p.invoke_action("reset".into());
        assert!(!p.get_has_image());
        // 同名图片分别保留，重复运行同一图片仅更新一份。模型漏题必须保留待评。
        use crate::ui::panels::paper;
        use base64::Engine;
        let vision = serde_json::json!({"name":"同名","answers":[{"index":"第1题","text":"B"},{"index":1,"text":"A"}]});
        let (cfg, _vision) = rt.block_on(crate::services::ai::tests::mock_grades(vec![vision.clone(), vision.clone(), vision]));
        let mut app = state.borrow_mut();
        app.db.settings.ai = cfg;
        app.paper.questions[0].reference_answer = "B".into();
        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(include_bytes!("../../../assets/icon.png"))
        );
        for id in ["source1", "source2"] {
            app.paper.images.push(("同名.png".into(), url.clone(), id.into()));
        }
        for first in [true, false] {
            paper::start_batch(&mut app, first);
            for _ in 0..200 {
                paper::poll(&mut app);
                if !app.paper.batch_busy {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(!app.paper.batch_busy);
            assert_eq!(app.paper.results.len(), if first { 1 } else { 2 }, "{:?}", app.paper.batch_log);
        }
        assert!(app.paper.results.iter().all(|r| r.total == 5. && r.details[1].pending == Some(true)));
        assert!(app.paper.batch_log.iter().any(|l| l.contains("分别保留")));
        drop(app);
        ui.hide().unwrap();
        drop(state);
        if dir.exists() {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
