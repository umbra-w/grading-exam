//! 答题卡批改：按 Electron 版 `SheetPanel.tsx` 的布局重绘 —— 顶部操作条卡片、状态提示条、左侧深色画布 + 右侧 340px 题区面板。
//! 已移植：图片载入、拖拽框选题区、客观题本地 OMR + 标准答案判分、主观题裁图 AI 评分、汇总与 Markdown 导出。
//! 未移植（界面标明）：PDF 逐页渲染、红笔批注图片导出、多份答卷切换、缩放拖拽。

use crate::core::sheet::{
    self as core_sheet, GradeStatus, NormalizedRect, PixelRect, QuestionGradeResult, SheetGradeResult, SheetQuestionType, SheetRegion,
};
use crate::model::*;
use crate::services::{ai, store};
use crate::ui::theme;
use crate::ui::widgets;
use crate::ui::GradingApp;
use base64::Engine;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Sense, Stroke, Ui};
use std::sync::mpsc;
use std::time::Duration;

pub struct SheetImage {
    pub name: String,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub texture: egui::TextureHandle,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SheetRegionUi {
    pub id: String,
    pub question_no: String,
    pub title: String,
    pub kind: SheetQuestionType,
    pub full_score: f64,
    pub rect: NormalizedRect,
    pub standard_answer: String,
    pub option_count: usize,
    pub rubric: String,
}

pub struct SheetState {
    pub pages: Vec<crate::services::sheets::Scan>,
    pub current: usize,
    pub importing: Option<mpsc::Receiver<Result<Vec<crate::services::sheets::Scan>, String>>>,
    pub batch: bool,
    pub image: Option<SheetImage>,
    pub regions: Vec<SheetRegionUi>,
    pub selected: Option<usize>,
    pub drag_start: Option<egui::Pos2>,
    pub drag_cur: Option<egui::Pos2>,
    pub grade_result: Option<SheetGradeResult>,
    pub objective_partial: Vec<(String, QuestionGradeResult)>,
    pub ai_rx: Option<mpsc::Receiver<(Vec<QuestionGradeResult>, TokenUsage)>>,
    pub ai_busy: bool,
    pub msg: Option<(bool, String)>,
    /// 是否处于框选模式（对应原版 ✏️ 框选题区 / ✓ 完成框选）
    pub draw_mode: bool,
    pub zoom: f32,
}

impl Default for SheetState {
    fn default() -> Self {
        Self {
            pages: vec![],
            current: 0,
            importing: None,
            batch: false,
            image: None,
            regions: Vec::new(),
            selected: None,
            drag_start: None,
            drag_cur: None,
            grade_result: None,
            objective_partial: Vec::new(),
            ai_rx: None,
            ai_busy: false,
            msg: None,
            draw_mode: true,
            zoom: 1.0,
        }
    }
}

fn core_region(r: &SheetRegionUi) -> SheetRegion {
    SheetRegion {
        id: r.id.clone(),
        question_no: r.question_no.clone(),
        title: r.title.clone(),
        kind: r.kind.clone(),
        full_score: r.full_score,
        rect: r.rect,
        standard_answer: if r.standard_answer.trim().is_empty() { None } else { Some(r.standard_answer.clone()) },
        option_count: Some(r.option_count.max(1)),
        rubric: if r.rubric.trim().is_empty() { None } else { Some(r.rubric.clone()) },
    }
}

fn crop_rgba(img: &SheetImage, pr: &PixelRect) -> Option<(Vec<u8>, usize, usize)> {
    let x = pr.x as usize;
    let y = pr.y as usize;
    let w = pr.width as usize;
    let h = pr.height as usize;
    if w == 0 || h == 0 || x + w > img.width || y + h > img.height {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for row in y..(y + h) {
        let start = (row * img.width + x) * 4;
        out.extend_from_slice(&img.rgba[start..start + w * 4]);
    }
    Some((out, w, h))
}

fn grade_objective_region_ui(img: &SheetImage, r: &SheetRegionUi) -> QuestionGradeResult {
    let region = core_region(r);
    let pr = core_sheet::to_pixel_rect(region.rect, img.width as f64, img.height as f64);
    match crop_rgba(img, &pr) {
        Some((cropped, w, h)) => {
            let matrix = core_sheet::image_data_to_grayscale_matrix(&cropped, w, h);
            core_sheet::grade_objective_region_from_matrix(&region, &matrix)
        }
        None => core_sheet::failed_subjective_region(&region),
    }
}

fn is_subjective(r: &SheetRegionUi) -> bool {
    matches!(r.kind, SheetQuestionType::Subjective)
}

fn assemble(app: &mut GradingApp, subjective: &[(String, QuestionGradeResult)]) {
    let Some(img) = &app.sheet.image else { return };
    let mut questions: Vec<QuestionGradeResult> = Vec::new();
    for r in &app.sheet.regions {
        if let Some(q) = app.sheet.grade_result.as_ref().and_then(|g| {
            g.questions.iter().find(|q| {
                q.manual && q.question_no == r.question_no && q.rect == r.rect && q.kind == r.kind && q.full_score == r.full_score
            })
        }) {
            questions.push(q.clone());
            continue;
        }
        if is_subjective(r) {
            if let Some((_, q)) = subjective.iter().find(|(id, _)| id == &r.id) {
                questions.push(q.clone());
            } else if let Some((_, q)) = app.sheet.objective_partial.iter().find(|(id, _)| id == &r.id) {
                questions.push(q.clone());
            } else {
                questions.push(core_sheet::failed_subjective_region(&core_region(r)));
            }
        } else if let Some((_, q)) = app.sheet.objective_partial.iter().find(|(id, _)| id == &r.id) {
            questions.push(q.clone());
        } else {
            questions.push(grade_objective_region_ui(img, r));
        }
    }
    let result = SheetGradeResult::from_questions(
        format!("sheet-{}", now_ms()),
        img.name.clone(),
        questions,
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    );
    app.sheet.msg = Some((true, format!("批改完成：总分 {:.1}/{}", result.total_score, result.max_score)));
    app.log(LogLevel::Ok, format!("答题卡批改完成：{} 总分 {:.1}/{}", result.file_name, result.total_score, result.max_score));
    app.sheet.grade_result = Some(result);
}

/// Slint 版答题卡页（`ui_slint::pages::sheet`）直接调用这一份，不另写判分流程。
pub(crate) fn start_grade(app: &mut GradingApp) {
    let Some(img) = app.sheet.image.as_ref() else {
        app.sheet.msg = Some((false, "请先导入答题卡图片".into()));
        return;
    };
    if app.sheet.regions.is_empty() {
        app.sheet.msg = Some((false, "还没有题区。请切到「框选题区」，在图片上拖拽框出题目区域，并在右侧设置题型、满分与标准答案。".into()));
        return;
    }
    let objective_results: Vec<(String, QuestionGradeResult)> = app
        .sheet
        .regions
        .iter()
        .filter(|r| !is_subjective(r))
        .map(|r| (r.id.clone(), grade_objective_region_ui(img, r)))
        .collect();
    app.sheet.objective_partial = objective_results;

    let cfg = app.db.settings.ai.clone();
    let subjective_regions: Vec<(String, SheetRegion, Vec<u8>, usize, usize)> = app
        .sheet
        .regions
        .iter()
        .filter(|r| {
            is_subjective(r)
                && !app.sheet.grade_result.as_ref().is_some_and(|g| {
                    g.questions.iter().any(|q| {
                        q.manual
                            && q.question_no == r.question_no
                            && q.rect == r.rect
                            && q.kind == r.kind
                            && q.full_score == r.full_score
                    })
                })
        })
        .filter_map(|r| {
            let cr = core_region(r);
            let pr = core_sheet::to_pixel_rect(cr.rect, img.width as f64, img.height as f64);
            let (cropped, w, h) = crop_rgba(img, &pr)?;
            Some((r.id.clone(), cr, cropped, w, h))
        })
        .collect();
    let ai_ready = !cfg.base_url.trim().is_empty() && !cfg.model.trim().is_empty();
    if subjective_regions.is_empty() || !ai_ready {
        if !subjective_regions.is_empty() {
            app.sheet.msg = Some((false, "未配置 AI：主观题将保持「未评分（需人工复核）」，不代表 0 分。客观题已完成本地识别。".into()));
        }
        assemble(app, &[]);
        return;
    }
    let (tx, rx) = mpsc::channel();
    app.sheet.ai_rx = Some(rx);
    app.sheet.ai_busy = true;
    app.sheet.msg = Some((true, format!("客观题已本地判分，{} 道主观题等待 AI 评分…", subjective_regions.len())));
    let ctx = app.ctx.clone();
    app.rt.spawn(async move {
        let mut out: Vec<QuestionGradeResult> = Vec::new();
        let mut usage = TokenUsage::default();
        for (_id, region, cropped, w, h) in subjective_regions {
            let rgba_img = match image::RgbaImage::from_raw(w as u32, h as u32, cropped) {
                Some(i) => i,
                None => {
                    out.push(core_sheet::failed_subjective_region(&region));
                    continue;
                }
            };
            let mut bytes: Vec<u8> = Vec::new();
            let mut ok = false;
            {
                let mut cur = std::io::Cursor::new(&mut bytes);
                if rgba_img.write_to(&mut cur, image::ImageFormat::Png).is_ok() {
                    ok = true;
                }
            }
            if !ok || bytes.is_empty() {
                out.push(core_sheet::failed_subjective_region(&region));
                continue;
            }
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let images = vec![ImagePart { data: format!("data:image/png;base64,{b64}"), mime: "image/png".to_string() }];
            let rubric_text = region.rubric.clone().unwrap_or_default();
            let q = AutoGradeQuestion {
                stem: if region.title.trim().is_empty() { region.question_no.clone() } else { region.title.clone() },
                full_score: region.full_score,
                reference_answer: if rubric_text.trim().is_empty() { "请按作答质量给分".into() } else { rubric_text.clone() },
                scoring_points: if rubric_text.trim().is_empty() { vec!["作答要点完整性".into()] } else { vec![rubric_text] },
                subject: None,
            };
            let g = ai::grade_question(&cfg, &q, "", &images).await;
            usage.add(&g.usage);
            let qr = match g.grade.filter(|g| g.ungradable != Some(true)) {
                Some(gr) => core_sheet::grade_subjective_region(&region, Some(gr.score), Some(&gr.comment), Some(gr.confidence)),
                None => core_sheet::failed_subjective_region(&region),
            };
            out.push(qr);
        }
        let _ = tx.send((out, usage));
        ctx.request_repaint();
    });
}

pub fn poll(app: &mut GradingApp) {
    let mut got = None;
    if let Some(rx) = &app.sheet.ai_rx {
        if let Ok(v) = rx.try_recv() {
            got = Some(v);
        }
    }
    if let Some((v, usage)) = got {
        app.db.usage_totals.add(&usage);
        app.persist();
        app.sheet.ai_rx = None;
        app.sheet.ai_busy = false;
        let mut subj: Vec<(String, QuestionGradeResult)> = Vec::new();
        for r in &app.sheet.regions {
            if is_subjective(r) {
                if let Some(q) = v.iter().find(|q| q.question_no == r.question_no).cloned() {
                    subj.push((r.id.clone(), q));
                }
            }
        }
        assemble(app, &subj);
    }
    if app.sheet.ai_busy {
        app.ctx.request_repaint_after(Duration::from_millis(200));
    }
}

/// Slint 版答题卡页直接调用这一份，导出内容两版保持一致。
pub(crate) fn export_sheet_markdown(app: &mut GradingApp) {
    let Some(res) = app.sheet.grade_result.clone() else {
        app.sheet.msg = Some((false, "还没有批改结果可导出".into()));
        return;
    };
    let dir = store::export_dir(&app.db.settings, &app.data_dir);
    let stem = std::path::Path::new(&res.file_name).file_stem().and_then(|s| s.to_str()).unwrap_or("答题卡");
    let path = dir.join(format!("批改_{}_{}.md", crate::core::exam::safe_file_name(stem), chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let mut md = String::new();
    if res.questions.iter().any(crate::services::sheets::pending) {
        md.push_str("> 存在未评题，合计仅含已评分部分。\n\n");
    }
    md.push_str(&format!(
        "# 答题卡批改报告\n\n- 文件：{}\n- 批改时间：{}\n- 总分：{} / {}\n\n",
        res.file_name, res.graded_at, res.total_score, res.max_score
    ));
    md.push_str("| 题号 | 题型 | 得分 | 满分 | 状态 | 学生作答 | 评语 |\n|---|---|---|---|---|---|---|\n");
    for q in &res.questions {
        let kind = match q.kind {
            SheetQuestionType::Objective => "客观",
            SheetQuestionType::Subjective => "主观",
        };
        let status = match q.status {
            GradeStatus::Full => "满分",
            GradeStatus::Partial => "部分得分",
            GradeStatus::Zero if crate::services::sheets::pending(q) => "未评",
            GradeStatus::Zero => "零分",
        };
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            q.question_no,
            kind,
            if crate::services::sheets::pending(q) { "—".into() } else { q.awarded_score.to_string() },
            q.full_score,
            status,
            q.student_answer.replace('|', "\\|"),
            q.comment.replace('|', "\\|").replace('\n', " ")
        ));
    }
    md.push_str("\n> 说明：客观题由本地 OMR 填涂识别与标准答案比对；主观题由 AI 建议、需人工复核。两者分开报告。\n");
    match std::fs::write(&path, md) {
        Ok(_) => {
            app.sheet.msg = Some((true, format!("已导出批改报告：{}", path.display())));
            app.log(LogLevel::Ok, format!("答题卡批改结果已导出：{}", path.display()));
        }
        Err(e) => {
            app.sheet.msg = Some((false, format!("导出失败：{e}")));
            app.log(LogLevel::Error, format!("答题卡导出失败：{e}"));
        }
    }
}

/// Slint 版答题卡页直接调用这一份：解码后的原始像素同时供 OMR、AI 切片与界面显示使用。
pub(crate) fn load_image(app: &mut GradingApp, path: &std::path::Path) {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            app.sheet.msg = Some((false, format!("读取图片失败：{e}")));
            return;
        }
    };
    let img = match image::load_from_memory(&bytes) {
        Ok(i) => i.to_rgba8(),
        Err(e) => {
            app.sheet.msg = Some((false, format!("图片解码失败（仅支持 PNG/JPG/WebP/BMP）：{e}")));
            return;
        }
    };
    let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    show_image(app, name, img);
}

pub(crate) fn show_image(app: &mut GradingApp, name: String, img: image::RgbaImage) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let rgba = img.into_raw();
    let color = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
    let texture = app.ctx.load_texture(format!("sheet-{}", now_ms()), color, egui::TextureOptions::LINEAR);
    app.sheet.image = Some(SheetImage { name: name.clone(), width: w, height: h, rgba, texture });
    app.sheet.grade_result = None;
    app.sheet.objective_partial.clear();
    app.sheet.msg = Some((true, format!("已载入答题卡 {name}（{w}×{h}）。题区模板已保留，可直接批改下一张同版式答卷。")));
    app.log(LogLevel::Info, format!("载入答题卡图片：{name}（{w}×{h}）"));
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    poll(app);
    let avail_w = ui.available_width();
    let avail_h = ui.available_height();
    ui.spacing_mut().item_spacing.y = 12.0;

    // ───────────────────────────── 顶部操作条（padding 10×16 的卡片）
    egui::Frame::NONE
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(16, 9))
        .shadow(egui::Shadow { offset: [0, 1], blur: 2, spread: 0, color: p.shadow_soft })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let busy = app.sheet.ai_busy;
                if widgets::primary_button(ui, &p, "📁 导入答卷（图片）", !busy).clicked() {
                    if let Some(path) = rfd::FileDialog::new().add_filter("答题卡图片", &["png", "jpg", "jpeg", "webp", "bmp"]).pick_file() {
                        load_image(app, &path);
                    }
                }
                ui.add_space(4.0);
                ui.label(RichText::new("试卷：").size(13.0).color(p.text));
                let _ = widgets::secondary_button_enabled(ui, &p, "◀ 上一份", false);
                ui.label(theme::strong(if app.sheet.image.is_some() { "1 / 1" } else { "未导入" }, 13.0, p.text));
                let _ = widgets::secondary_button_enabled(ui, &p, "下一份 ▶", false);
                if let Some(img) = &app.sheet.image {
                    ui.label(RichText::new(&img.name).size(12.0).color(p.text_mid));
                }
                ui.add_space(10.0);
                // 右侧操作组
                let draw = app.sheet.draw_mode;
                if draw {
                    if widgets::primary_button(ui, &p, "✓ 完成框选", !busy).clicked() {
                        app.sheet.draw_mode = false;
                    }
                } else if widgets::secondary_button(ui, &p, "✏️ 框选题区").clicked() {
                    app.sheet.draw_mode = true;
                }
                let can_grade = app.sheet.image.is_some() && !app.sheet.regions.is_empty() && !busy;
                if widgets::primary_button(ui, &p, if busy { "批改中…" } else { "⚡ 批改当前试卷" }, can_grade).clicked() {
                    start_grade(app);
                }
                if widgets::secondary_button_enabled(ui, &p, "💾 导出批改报告", app.sheet.grade_result.is_some()).clicked() {
                    export_sheet_markdown(app);
                }
            });
        });

    // ───────────────────────────── 状态与提示栏
    egui::Frame::NONE
        .fill(p.panel_soft)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(14, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (txt, is_err) = match &app.sheet.msg {
                Some((false, m)) => (format!("ℹ️ {m}"), true),
                Some((true, m)) => (format!("ℹ️ {m}"), false),
                None => ("ℹ️ 导入答题卡后切到「框选题区」拖拽框出题区；客观题填写标准答案走本地 OMR，主观题填写评分要点后由 AI 评分。本版未移植 PDF 渲染与红笔批注图导出，OMR 阈值未在真实扫描件上重新标定。".to_string(), false),
            };
            ui.add(egui::Label::new(RichText::new(txt).size(12.0).color(if is_err { p.err_text } else { p.text_mid })).wrap());
        });

    // ───────────────────────────── 主工作区：左侧画布 + 右侧 340px 面板
    let right_w = 340.0_f32.min((avail_w * 0.42).max(280.0));
    let left_w = (avail_w - right_w - 12.0).max(320.0);
    let main_h = (avail_h - 62.0 - 34.0 - 24.0).max(360.0) - 12.0;

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;

        // ── 左：深色画布卡片
        let canvas_bg = Color32::from_rgb(0x33, 0x38, 0x42);
        egui::Frame::NONE
            .fill(canvas_bg)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(left_w - 24.0);
                ui.set_height(main_h - 24.0);
                let avail = ui.available_size();
                let (area, _) = ui.allocate_exact_size(avail, Sense::hover());
                let painter = ui.painter_at(area);

                if let Some(img) = &app.sheet.image {
                    let zoom = app.sheet.zoom.clamp(0.4, 2.5);
                    let fit = (avail.x / img.width as f32).min(avail.y / img.height as f32) * 0.96;
                    let scale = (fit * zoom).max(0.02);
                    let img_rect = egui::Rect::from_center_size(area.center(), egui::vec2(img.width as f32 * scale, img.height as f32 * scale));
                    // 图片投影
                    painter.rect_filled(img_rect.expand(3.0), CornerRadius::same(4), Color32::from_rgba_unmultiplied(0, 0, 0, 90));
                    painter.image(img.texture.id(), img_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);

                    let to_screen = |nx: f64, ny: f64| egui::pos2(img_rect.min.x + nx as f32 * img_rect.width(), img_rect.min.y + ny as f32 * img_rect.height());
                    let to_norm = |pos: egui::Pos2| -> (f64, f64) {
                        (((pos.x - img_rect.min.x) / img_rect.width()).clamp(0.0, 1.0) as f64, ((pos.y - img_rect.min.y) / img_rect.height()).clamp(0.0, 1.0) as f64)
                    };
                    // 题区框
                    for (i, r) in app.sheet.regions.iter().enumerate() {
                        let a = to_screen(r.rect.x, r.rect.y);
                        let b = to_screen(r.rect.x + r.rect.width, r.rect.y + r.rect.height);
                        let rr = egui::Rect::from_two_pos(a, b);
                        let selected = app.sheet.selected == Some(i);
                        let color = if matches!(r.kind, SheetQuestionType::Objective) { Color32::from_rgb(0x10, 0xb9, 0x81) } else { Color32::from_rgb(0x63, 0x66, 0xf1) };
                        painter.rect_filled(rr, 0.0, theme::alpha(color, if selected { 38 } else { 14 }));
                        painter.rect_stroke(rr, 0.0, Stroke::new(if selected { 3.0 } else { 1.5 }, color), egui::StrokeKind::Inside);
                        // 标签（等宽小字，带深色底便于辨识）
                        let label = format!("{} [{}] {:.0}分", r.question_no, if matches!(r.kind, SheetQuestionType::Objective) { "客观" } else { "主观" }, r.full_score);
                        let galley = painter.layout_no_wrap(label, egui::FontId::monospace(11.0), color);
                        let tag_rect = egui::Rect::from_min_size(rr.left_top(), galley.size() + egui::vec2(6.0, 2.0));
                        painter.rect_filled(tag_rect, 2.0, Color32::from_rgba_unmultiplied(0, 0, 0, 170));
                        painter.galley(rr.left_top() + egui::vec2(3.0, 1.0), galley, color);
                    }
                    // 批改结果得分角标
                    if let Some(res) = &app.sheet.grade_result {
                        for q in &res.questions {
                            let a = to_screen(q.rect.x, q.rect.y);
                            let b = to_screen(q.rect.x + q.rect.width, q.rect.y + q.rect.height);
                            let rr = egui::Rect::from_two_pos(a, b);
                            let txt = format!("{:.1}/{:.1}", q.awarded_score, q.full_score);
                            let galley = painter.layout_no_wrap(txt, egui::FontId::monospace(11.5), Color32::WHITE);
                            let badge = egui::Rect::from_min_size(rr.right_top() - egui::vec2(galley.size().x + 10.0, 0.0), egui::vec2(galley.size().x + 10.0, 18.0));
                            painter.rect_filled(badge, 3.0, Color32::from_rgb(0xd9, 0x26, 0x26));
                            painter.galley(badge.center() - galley.size() / 2.0, galley, Color32::WHITE);
                        }
                    }
                    // 交互
                    let resp = ui.interact(img_rect, ui.make_persistent_id("sheet-canvas"), Sense::click_and_drag());
                    if app.sheet.draw_mode {
                        if resp.drag_started() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                let (nx, ny) = to_norm(pos);
                                let inside = app.sheet.regions.iter().position(|r| core_sheet::is_point_in_rect(nx, ny, r.rect));
                                if let Some(i) = inside {
                                    app.sheet.selected = Some(i);
                                } else {
                                    app.sheet.drag_start = Some(pos);
                                    app.sheet.drag_cur = Some(pos);
                                }
                            }
                        }
                        if resp.dragged() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                if app.sheet.drag_start.is_some() {
                                    app.sheet.drag_cur = Some(pos);
                                }
                            }
                        }
                        if resp.drag_stopped() {
                            if let (Some(a), Some(b)) = (app.sheet.drag_start.take(), app.sheet.drag_cur.take()) {
                                let (x1, y1) = to_norm(a);
                                let (x2, y2) = to_norm(b);
                                let rect_n = core_sheet::sanitize_normalized_rect(NormalizedRect { x: x1.min(x2), y: y1.min(y2), width: (x2 - x1).abs(), height: (y2 - y1).abs() });
                                if rect_n.width > 0.02 && rect_n.height > 0.02 {
                                    let n = app.sheet.regions.len() + 1;
                                    app.sheet.regions.push(SheetRegionUi {
                                        id: format!("r-{}", &uuid::Uuid::new_v4().to_string()[..8]),
                                        question_no: n.to_string(),
                                        title: format!("第{n}题"),
                                        kind: SheetQuestionType::Objective,
                                        full_score: 5.0,
                                        rect: rect_n,
                                        standard_answer: String::new(),
                                        option_count: 4,
                                        rubric: String::new(),
                                    });
                                    app.sheet.selected = Some(app.sheet.regions.len() - 1);
                                    app.sheet.grade_result = None;
                                }
                            }
                        }
                    }
                    if resp.clicked() {
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let (nx, ny) = to_norm(pos);
                            app.sheet.selected = app.sheet.regions.iter().position(|r| core_sheet::is_point_in_rect(nx, ny, r.rect));
                        }
                    }
                    if let (Some(a), Some(b)) = (app.sheet.drag_start, app.sheet.drag_cur) {
                        let rr = egui::Rect::from_two_pos(a.min(b), a.max(b));
                        painter.rect_stroke(rr, 0.0, Stroke::new(2.5, Color32::from_rgb(0xf5, 0x9e, 0x0b)), egui::StrokeKind::Inside);
                    }
                } else {
                    // 无图片时的占位（对应原版深色画布上的空状态）
                    let c = area.center();
                    painter.text(c - egui::vec2(0.0, 36.0), egui::Align2::CENTER_CENTER, "📄", egui::FontId::proportional(36.0), Color32::from_gray(0xaa));
                    painter.text(c - egui::vec2(0.0, 2.0), egui::Align2::CENTER_CENTER, "请点击上方按钮导入答题卡图片", egui::FontId::proportional(13.0), Color32::from_gray(0xcc));
                    painter.text(c + egui::vec2(0.0, 20.0), egui::Align2::CENTER_CENTER, "支持自动客观题 OMR 填涂判定、主观题切片评分；PDF 导入与红笔批注图导出尚未移植", egui::FontId::proportional(11.5), Color32::from_gray(0x8a));
                }

                // 浮动缩放条（原版在右下角，白底半透明）
                if app.sheet.image.is_some() {
                    let strip = egui::Rect::from_min_size(egui::pos2(area.right() - 168.0, area.bottom() - 40.0), egui::vec2(160.0, 30.0));
                    painter.rect_filled(strip, CornerRadius::same(8), Color32::from_rgba_unmultiplied(255, 255, 255, 235));
                    let mut zui = ui.new_child(
                        egui::UiBuilder::new().max_rect(strip.shrink2(egui::vec2(8.0, 3.0))).layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    zui.spacing_mut().item_spacing.x = 4.0;
                    let small = |ui: &mut Ui, text: &str| -> bool {
                        ui.spacing_mut().button_padding = egui::vec2(6.0, 1.0);
                        ui.add(egui::Button::new(RichText::new(text).size(11.5).color(Color32::from_rgb(0x1b, 0x1b, 0x1b))).fill(Color32::WHITE).stroke(Stroke::new(1.0, Color32::from_rgb(0xd6, 0xd6, 0xd6))).corner_radius(CornerRadius::same(4))).clicked()
                    };
                    if small(&mut zui, "+") {
                        app.sheet.zoom = (app.sheet.zoom + 0.15).min(2.5);
                    }
                    zui.label(RichText::new(format!("{:.0}%", app.sheet.zoom * 100.0)).size(11.5).color(Color32::from_rgb(0x1b, 0x1b, 0x1b)));
                    if small(&mut zui, "-") {
                        app.sheet.zoom = (app.sheet.zoom - 0.15).max(0.4);
                    }
                    if small(&mut zui, "重置") {
                        app.sheet.zoom = 1.0;
                    }
                }
            });

        // ── 右：题区模板与批改详情（340px 卡片）
        egui::Frame::NONE
            .fill(p.panel)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(16, 14))
            .shadow(egui::Shadow { offset: [0, 1], blur: 2, spread: 0, color: p.shadow_soft })
            .show(ui, |ui| {
                ui.set_width(right_w - 32.0);
                ui.set_height(main_h - 28.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.horizontal(|ui| {
                        ui.label(theme::strong("题区模板与批改详情", 14.0, p.text));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(format!("共 {} 道题", app.sheet.regions.len())).size(12.0).color(p.text_mid));
                        });
                    });
                    egui::ScrollArea::vertical().id_salt("sheet-side-scroll").auto_shrink([false, false]).show(ui, |ui| {
                        // 题区列表
                        if app.sheet.regions.is_empty() {
                            widgets::dim_text(ui, &p, if app.sheet.image.is_some() { "还没有题区。切到「✏️ 框选题区」在图片上拖拽框出题目区域。" } else { "导入答题卡图片后，在上方切到「✏️ 框选题区」拖拽框出题目区域。" });
                            ui.add_space(4.0);
                        }
                        let mut pick_region: Option<usize> = None;
                        for (i, r) in app.sheet.regions.iter().enumerate() {
                            let selected = app.sheet.selected == Some(i);
                            let grade = app.sheet.grade_result.as_ref().and_then(|res| res.questions.iter().find(|q| q.question_no == r.question_no));
                            let resp = egui::Frame::NONE
                                .fill(if selected { p.accent_soft } else { p.panel })
                                .stroke(Stroke::new(1.5, if selected { p.accent } else { p.border }))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(theme::strong(format!("{}. {}", r.question_no, r.title), 12.5, p.text));
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            let (kind_label, color) = if matches!(r.kind, SheetQuestionType::Objective) { ("客观", p.ok_text) } else { ("主观", p.accent_deep) };
                                            ui.label(RichText::new(format!("[{kind_label}] {:.0}分", r.full_score)).size(12.0).color(color));
                                        });
                                    });
                                    if let Some(g) = grade {
                                        ui.add_space(2.0);
                                        ui.separator();
                                        ui.horizontal(|ui| {
                                            let good = (g.awarded_score - g.full_score).abs() < 1e-9;
                                            ui.label(RichText::new("得分：").size(12.0).color(p.text));
                                            ui.label(theme::strong(format!("{:.1}", g.awarded_score), 12.0, if good { p.ok_text } else { p.err_text }));
                                            ui.label(RichText::new(format!("/ {:.1}", g.full_score)).size(12.0).color(p.text));
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.label(RichText::new(format!("置信度 {:.0}%", g.confidence * 100.0)).size(11.5).color(p.text_dim));
                                            });
                                        });
                                        if !g.comment.is_empty() {
                                            ui.add(egui::Label::new(RichText::new(&g.comment).size(11.5).color(p.text_mid)).wrap());
                                        }
                                    }
                                })
                                .response
                                .interact(Sense::click());
                            if resp.clicked() {
                                pick_region = Some(i);
                            }
                            ui.add_space(2.0);
                        }
                        if let Some(i) = pick_region {
                            app.sheet.selected = Some(i);
                        }

                        // 选中题区编辑
                        if let Some(sel) = app.sheet.selected {
                            if let Some(r) = app.sheet.regions.get_mut(sel) {
                                ui.add_space(4.0);
                                ui.separator();
                                ui.add_space(4.0);
                                ui.label(theme::strong(format!("编辑第 {} 题参数", r.question_no), 13.0, p.text));
                                ui.spacing_mut().item_spacing.y = 6.0;
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let w_type = (ui.available_width() - 86.0).max(100.0);
                                    let label = if matches!(r.kind, SheetQuestionType::Objective) { "客观题 (OMR 填涂)" } else { "主观题 (AI 细则评分)" };
                                    widgets::combo(ui, &p, "sheet-region-type", label, w_type, |ui| {
                                        if ui.selectable_label(matches!(r.kind, SheetQuestionType::Objective), "客观题 (OMR 填涂)").clicked() {
                                            r.kind = SheetQuestionType::Objective;
                                        }
                                        if ui.selectable_label(matches!(r.kind, SheetQuestionType::Subjective), "主观题 (AI 细则评分)").clicked() {
                                            r.kind = SheetQuestionType::Subjective;
                                        }
                                    });
                                    widgets::number_box(ui, &p, &mut r.full_score, 76.0, 0.5, Some((0.0, 200.0)));
                                });
                                ui.horizontal(|ui| {
                                    widgets::sub_label(ui, &p, "题号");
                                    let mut qn = r.question_no.clone();
                                    if widgets::text_input(ui, &p, &mut qn, "", 64.0).changed() {
                                        r.question_no = qn;
                                    }
                                    widgets::sub_label(ui, &p, "标题");
                                    let mut title = r.title.clone();
                                    if widgets::text_input(ui, &p, &mut title, "", 160.0).changed() {
                                        r.title = title;
                                    }
                                });
                                if matches!(r.kind, SheetQuestionType::Objective) {
                                    let mut ans = r.standard_answer.clone();
                                    if widgets::text_input(ui, &p, &mut ans, "标准答案 (如 B 或 ACD)", ui.available_width()).changed() {
                                        r.standard_answer = ans.to_uppercase();
                                    }
                                    ui.horizontal(|ui| {
                                        widgets::sub_label(ui, &p, "选项数");
                                        widgets::number_box(ui, &p, &mut r.option_count, 76.0, 0.2, Some((2.0, 8.0)));
                                    });
                                } else {
                                    let mut rub = r.rubric.clone();
                                    if widgets::text_area(ui, &p, &mut rub, "评分要点/得分点细则", 3, ui.available_width()).changed() {
                                        r.rubric = rub;
                                    }
                                }
                                if widgets::secondary_button(ui, &p, "🗑️ 删除此题区").clicked() {
                                    app.sheet.regions.remove(sel);
                                    app.sheet.selected = None;
                                    app.sheet.grade_result = None;
                                }
                            }
                        }

                        // 总分汇总
                        if let Some(res) = &app.sheet.grade_result {
                            ui.add_space(6.0);
                            widgets::result(ui, &p, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(theme::strong("总分", 13.0, p.text));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(egui::RichText::new(format!("{:.1} / {:.1}", res.total_score, res.max_score)).font(egui::FontId::monospace(17.0)).color(p.accent_deep));
                                    });
                                });
                                widgets::dim_text(ui, &p, "客观题：本地 OMR + 标准答案比对；主观题：AI 建议分，需人工复核。");
                            });
                        }
                    });
                });
            });
    });
}
