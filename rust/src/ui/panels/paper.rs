//! 整卷阅卷（批量）：结构对齐 Electron 版 `PaperPanel.tsx` —— 单张大卡片内依次是
//! 诚实声明 → 试卷名称 → 题目定义 → 每题判分依据 → 批量图片导入 → 学生成绩录入 → 汇总/导出 → 结果面板。

use crate::core::{objective, paper, paper_entry, review};
use crate::model::*;
use crate::services::{ai, export, store};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self, NoticeKind};
use crate::ui::GradingApp;
use eframe::egui::{self, Ui};
use crate::core::{answer_import,sheet};
use std::collections::HashMap;
use std::sync::mpsc;

#[derive(Clone)]
pub struct PaperQ {
    pub id: String,
    pub kind: QuestionType,
    pub full_score: f64,
    pub reference_answer: String,
    pub scoring_points: String,
}

impl PaperQ {
    fn to_meta(&self) -> QuestionMeta {
        QuestionMeta { question_id: self.id.clone(), kind: self.kind, full_score: self.full_score }
    }
}

pub enum BatchEvent {
    Progress(String),
    Usage(TokenUsage),
    Sheet(StudentResult),
    Review(ReviewItem),
    Error(String),
    Done,
}

pub struct PaperState {
    pub paper_id: String,
    pub title: String,
    pub questions: Vec<PaperQ>,
    pub scores_text: String,
    pub parsed: Option<paper_entry::ParseOutcome>,
    pub results: Vec<StudentResult>,
    pub report: Option<PaperReport>,
    pub export_msg: Option<(bool, String)>,
    pub images: Vec<(String, String, String)>,
    pub batch_rx: Option<mpsc::Receiver<BatchEvent>>,
    pub batch_busy: bool,
    pub batch_log: Vec<String>,
}

impl Default for PaperState {
    fn default() -> Self {
        Self {
            paper_id: "paper-1".into(),
            title: "未命名试卷".into(),
            questions: vec![
                PaperQ { id: "Q1".into(), kind: QuestionType::Choice, full_score: 5.0, reference_answer: String::new(), scoring_points: String::new() },
                PaperQ { id: "Q2".into(), kind: QuestionType::Choice, full_score: 10.0, reference_answer: String::new(), scoring_points: String::new() },
            ],
            scores_text: String::new(),
            parsed: None,
            results: Vec::new(),
            report: None,
            export_msg: None,
            images: Vec::new(),
            batch_rx: None,
            batch_busy: false,
            batch_log: Vec::new(),
        }
    }
}

impl PaperState {
    pub fn sheet(&self) -> paper_entry::ScoreSheet {
        paper_entry::ScoreSheet::new(self.questions.iter().map(|q| q.to_meta()).collect())
    }
    fn meta(&self) -> Vec<QuestionMeta> {
        self.questions.iter().map(|q| q.to_meta()).collect()
    }
}

/// 由当前结果重建报告并同步到全局 last_report（学情分析消费）。
pub fn rebuild_report(app: &mut GradingApp) {
    let meta = app.paper.meta();
    let title = if app.paper.title.trim().is_empty() { "未命名试卷" } else { app.paper.title.trim() };
    let report = paper::aggregate(&app.paper.paper_id, title, &app.paper.results, Some(&meta));
    app.last_report = Some(report.clone());
    app.paper.report = Some(report);
}

pub(crate) fn export_report(app: &mut GradingApp, excel: bool) {
    let Some(report) = app.paper.report.clone() else {
        app.paper.export_msg = Some((false, "还没有可导出的报告，请先汇总统计".into()));
        return;
    };
    let dir = store::export_dir(&app.db.settings, &app.data_dir);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let title = crate::core::exam::safe_file_name(if app.paper.title.trim().is_empty() { "整卷成绩" } else { &app.paper.title });
    let ext = if excel { "xlsx" } else { "md" };
    let path = dir.join(format!("{title}-{stamp}.{ext}"));
    let r = if excel { export::export_excel(&report, &path) } else { export::export_markdown(&report, &path) };
    match r {
        Ok(p) => {
            app.paper.export_msg = Some((true, format!("已导出：{}", p.display())));
            app.log(LogLevel::Ok, format!("已导出 {}：{}", if excel { "Excel" } else { "Markdown" }, p.display()));
            app.toast(true, "导出完成");
        }
        Err(e) => {
            app.paper.export_msg = Some((false, format!("导出失败：{e}")));
            app.log(LogLevel::Error, format!("导出失败：{e}"));
            app.toast(false, format!("导出失败：{e}"));
        }
    }
}

fn check_scan(data:&str)->Result<(),String>{
    use base64::Engine;
    let (_,encoded)=data.split_once(',').ok_or("无效的图片数据")?;
    let bytes=base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|_|"图片编码错误")?;
    let img=image::load_from_memory(&bytes).map_err(|_|"图片解码失败")?.into_rgba8();
    let stats=sheet::stats_from_image_data(img.as_raw(),None);
    if sheet::classify_blank_paper(stats.as_ref())==sheet::BlankVerdict::Blank{
        return Err("疑似空白卷".into());
    }
    Ok(())
}

#[test]
fn white_photo_blocked_before_network(){
    use base64::Engine;
    let mut bytes=std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(300,300,image::Rgba([255;4])).write_to(&mut bytes,image::ImageFormat::Png).unwrap();
    let url=format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()));
    assert_eq!(check_scan(&url).unwrap_err(),"疑似空白卷");
}

pub(crate) fn start_batch(app: &mut GradingApp, only_first: bool) {
    let cfg = app.db.settings.ai.clone();
    if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
        app.paper.batch_log.push("请先在「设置」里填写 AI 接口地址与模型".into());
        app.paper.export_msg = Some((false, "请先在「设置」里填写 AI 接口地址与模型".into()));
        return;
    }
    let qs = app.paper.questions.clone();
    let mut imgs = app.paper.images.clone();
    if only_first {
        imgs.truncate(1);
    }
    if qs.is_empty() || imgs.is_empty() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    app.paper.batch_rx = Some(rx);
    app.paper.batch_busy = true;
    app.paper.batch_log.clear();
    let ctx = app.ctx.clone();
    app.log(LogLevel::Info, format!("开始识别 {} 张答卷（{} 题）…", imgs.len(), qs.len()));
    app.rt.spawn(async move {
        let meta:Vec<_>=qs.iter().map(PaperQ::to_meta).collect();
        let mut used=std::collections::HashSet::new();
        for (i,(file, data_url, source_id)) in imgs.into_iter().enumerate() {
            if let Err(e)=check_scan(&data_url){
                let _=tx.send(BatchEvent::Error(format!("{file}：{e}，未调用 AI")));
                continue;
            }
            let _ = tx.send(BatchEvent::Progress(format!("识别 {file} …")));
            ctx.request_repaint();
            let mime = data_url.strip_prefix("data:").and_then(|r| r.split(';').next()).unwrap_or("image/png").to_string();
            let images = vec![ImagePart { data: data_url.clone(), mime }];
            let r = ai::vision_answers(&cfg, &images, qs.len() as u32).await;
            let _=tx.send(BatchEvent::Usage(r.usage.clone()));
            if !r.ok {
                let msg = format!("{file}：视觉识别失败（{}）", r.diag.raw_snippet.clone().unwrap_or_else(|| r.text.chars().take(120).collect()));
                let _ = tx.send(BatchEvent::Error(msg.clone()));
                let _ = tx.send(BatchEvent::Progress(format!("✗ {msg}")));
                ctx.request_repaint();
                continue;
            }
            let parsed=answer_import::parse_vision_sheet(&r.data.unwrap_or_default().to_string());
            for warning in parsed.errors {
                let _=tx.send(BatchEvent::Progress(format!("{file}：{warning}")));
            }
            let Some(raw)=parsed.sheet else{
                let _=tx.send(BatchEvent::Error(format!("{file}：没有可用的转录结果")));
                continue;
            };
            let aligned=answer_import::align_sheet(&raw,&meta,i,&mut used);
            for warning in aligned.warnings {
                let _=tx.send(BatchEvent::Progress(format!("{file}：{warning}")));
            }
            for item in aligned.unmatched{
                let _=tx.send(BatchEvent::Progress(format!("{file} 未匹配 {}：{}",item.raw_index,item.text)));
            }
            let name=raw.name;
            let exam_no=raw.exam_no;
            let answers: HashMap<_,_>=aligned.submission.answers.into_iter().map(|a|(a.question_id,a.text)).collect();
            let _ = tx.send(BatchEvent::Progress(format!(
                "识别到 {}，{}（{} 个作答）",
                if name.is_empty() { "未识别姓名" } else { &name },
                if exam_no.is_empty() { "无考号" } else { &exam_no },
                answers.len()
            )));
            ctx.request_repaint();
            let mut details: Vec<GradingDetail> = Vec::new();
            let mut review_items: Vec<ReviewItem> = Vec::new();
            for (idx, q) in qs.iter().enumerate() {
                let Some(text)=answers.get(&q.id) else {
                    details.push(GradingDetail{
                        question_id:q.id.clone(),index:idx as i64,kind:q.kind,full_score:q.full_score,
                        pending:Some(true),review_requested:true,comment:"缺少有效转录，待人工核对".into(),..Default::default()
                    });
                    continue;
                };
                let objective_ready = q.kind.is_objective_typed() && !q.reference_answer.trim().is_empty();
                if objective_ready {
                    let opts = objective::CompareOptions::default();
                    let res = objective::compare_objective(&text, &q.reference_answer, &opts);
                    let score = if res.awarded { q.full_score } else { 0.0 };
                    let conf = objective::verdict_confidence(res.verdict);
                    details.push(GradingDetail {
                        question_id: q.id.clone(),
                        index: idx as i64,
                        kind: q.kind,
                        score,
                        full_score: q.full_score,
                        comment: res.reason.clone(),
                        hit_points: vec![],
                        missed_points: vec![],
                        local: Some(true),
                        confidence: conf,
                        review_requested: res.needs_review,
                        pending: None,
                        adjustments: None,
                        original_score: None,
                    });
                } else {
                    let aq = AutoGradeQuestion {
                        stem: format!("第 {} 题", q.id),
                        full_score: q.full_score,
                        reference_answer: q.reference_answer.clone(),
                        scoring_points: q.scoring_points.split(['\n', ';', '；']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
                        subject: None,
                    };
                    let g = ai::grade_question(&cfg, &aq, &text, &[]).await;
                    let _=tx.send(BatchEvent::Usage(g.usage.clone()));
                    match g.grade.filter(|g|g.ungradable!=Some(true)) {
                        Some(gr) => {
                            if let Some(it) = review::enqueue_if_needed(
                                &gr,
                                &review::EnqueueOptions { paper_id: file.clone(), question_no: q.id.clone(), subject: String::new(), full_score: q.full_score, ..Default::default() },
                            ) {
                                review_items.push(it);
                            }
                            details.push(GradingDetail {
                                question_id: q.id.clone(),
                                index: idx as i64,
                                kind: q.kind,
                                score: gr.score,
                                full_score: q.full_score,
                                comment: gr.comment.clone(),
                                hit_points: gr.hit_points.clone(),
                                missed_points: gr.missed_points.clone(),
                                local: None,
                                confidence: gr.confidence,
                                review_requested: gr.review_requested,
                                pending: None,
                                adjustments: None,
                                original_score: None,
                            });
                        }
                        None => {
                            details.push(GradingDetail {
                                question_id: q.id.clone(),
                                index: idx as i64,
                                kind: q.kind,
                                score: 0.0,
                                full_score: q.full_score,
                                comment: format!("AI 未返回有效评分（{}），本题待评，不代表学生得 0 分", g.diag.error_code.clone().unwrap_or_else(|| "调用失败".into())),
                                hit_points: vec![],
                                missed_points: vec![],
                                local: None,
                                confidence: 0.0,
                                review_requested: true,
                                pending: Some(true),
                                adjustments: None,
                                original_score: None,
                            });
                        }
                    }
                }
            }
            for it in review_items {
                let _ = tx.send(BatchEvent::Review(it));
            }
            let total = details.iter().map(|d| d.score).sum();
            let full_total = details.iter().map(|d| d.full_score).sum();
            let sheet = StudentResult {
                submission_id: source_id,
                name: if name.is_empty() { file.clone() } else { name },
                exam_no,
                details,
                total,
                full_total,
                comment: String::new(),
                graded_at: now_ms(),
            };
            let _ = tx.send(BatchEvent::Progress(format!("✓ 完成 {}", sheet.name)));
            let _ = tx.send(BatchEvent::Sheet(sheet));
            ctx.request_repaint();
        }
        let _ = tx.send(BatchEvent::Done);
        ctx.request_repaint();
    });
}

pub fn poll(app: &mut GradingApp) {
    let mut events = Vec::new();
    if let Some(rx) = &app.paper.batch_rx {
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
    }
    let mut got_sheet = false;
    for e in events {
        match e {
            BatchEvent::Usage(u)=>app.db.usage_totals.add(&u),
            BatchEvent::Progress(m) => {
                app.paper.batch_log.push(m.clone());
                app.log(LogLevel::Info, m);
            }
            BatchEvent::Error(m) => {
                app.paper.batch_log.push(format!("✗ {m}"));
                app.log(LogLevel::Error, m);
            }
            BatchEvent::Review(it) => {
                review::merge_into_queue(&mut app.db.review_queue, it);
                app.persist();
            }
            BatchEvent::Sheet(s) => {
                // 试一张后重跑按图片条目更新。同名同号的其他图片保留给教师复核。
                if app.paper.results.iter().any(|r|r.submission_id!=s.submission_id && r.name==s.name && r.exam_no==s.exam_no) {
                    let msg=format!("{}（{}）有多份答卷，已分别保留，请核对身份",s.name,s.exam_no);
                    app.paper.batch_log.push(msg.clone());
                    app.log(LogLevel::Warn,msg);
                }
                if let Some(pos) = app.paper.results.iter().position(|r|r.submission_id==s.submission_id) {
                    app.paper.results[pos] = s;
                } else {
                    app.paper.results.push(s);
                }
                got_sheet = true;
            }
            BatchEvent::Done => {
                app.persist();
                app.paper.batch_busy = false;
                app.paper.batch_rx = None;
                if got_sheet || !app.paper.results.is_empty() {
                    rebuild_report(app);
                }
                app.log(LogLevel::Ok, format!("批量识别结束：当前共 {} 份成绩", app.paper.results.len()));
            }
        }
    }
    if got_sheet {
        rebuild_report(app);
    }
}

fn field_label_wrap(ui: &mut Ui, p: &Palette, text: &str) {
    ui.add(egui::Label::new(theme::strong(text, 12.0, p.text)).wrap());
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    poll(app);
    egui::ScrollArea::vertical().id_salt("paper-scroll").auto_shrink([false, false]).show(ui, |ui| {
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "整卷阅卷（批量）");
            widgets::notice(
                ui,
                &p,
                NoticeKind::Info,
                "本面板支持两路录入：粘贴成绩（下方，逐条校验）或上传答卷图片识别答案并自动判分（本区，识别与评分结果需人工核对）。⚠ 图片识别的视觉模型调用未在真机验证过（需要真实 API Key 与支持视觉的模型）；客观题走本地比对，其余未配置评分要点的题目走 AI 评分，失败会标为「待评」，不会静默记 0 分。",
            );
            ui.add_space(8.0);

            // 试卷名称
            let full = ui.available_width();
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                widgets::field_label(ui, &p, "试卷名称");
                widgets::text_input(ui, &p, &mut app.paper.title, "例如：高一数学第一次月考", full);
            });
            ui.add_space(12.0);

            // 题目定义
            ui.horizontal(|ui| {
                ui.label(theme::strong("题目定义", 12.5, p.text));
                ui.add_space((ui.available_width() - 64.0).max(0.0));
                if widgets::secondary_button(ui, &p, "加一题").clicked() {
                    let next = app.paper.questions.len() + 1;
                    app.paper.questions.push(PaperQ {
                        id: format!("Q{next}"),
                        kind: QuestionType::Choice,
                        full_score: 5.0,
                        reference_answer: String::new(),
                        scoring_points: String::new(),
                    });
                }
            });
            ui.add_space(6.0);
            let mut remove_q: Option<usize> = None;
            let qn = app.paper.questions.len();
            for (i, q) in app.paper.questions.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    widgets::text_input(ui, &p, &mut q.id, "Q1", 96.0);
                    let labels = ["选择", "判断", "填空", "简答", "计算", "论述"];
                    let kinds = [QuestionType::Choice, QuestionType::Judge, QuestionType::Fill, QuestionType::Short, QuestionType::Calc, QuestionType::Essay];
                    let cur_label = labels[kinds.iter().position(|k| *k == q.kind).unwrap_or(0)];
                    widgets::combo(ui, &p, ("pq-type", i), cur_label, 96.0, |ui| {
                        for (k, l) in kinds.iter().zip(labels.iter()) {
                            ui.selectable_value(&mut q.kind, *k, *l);
                        }
                    });
                    widgets::number_box(ui, &p, &mut q.full_score, 86.0, 0.5, Some((0.0, 1000.0)));
                    if widgets::secondary_button_enabled(ui, &p, "删除", qn > 1).clicked() {
                        remove_q = Some(i);
                    }
                });
                ui.add_space(4.0);
            }
            if let Some(i) = remove_q {
                app.paper.questions.remove(i);
                app.paper.parsed = None;
            }
            ui.add_space(2.0);
            // 每题第二行：判分依据（与原版一致：客观题填参考答案，主观题填评分要点）
            let meta_width = (ui.available_width() - 118.0).max(120.0);
            for (i, q) in app.paper.questions.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if q.kind.is_objective_typed() {
                        ui.add_sized([74.0, 20.0], egui::Label::new(egui::RichText::new("参考答案").size(12.0).color(p.text_dim)));
                        widgets::text_input(ui, &p, &mut q.reference_answer, "如 B / 对 / 3（不填则该题无法自动判分）", meta_width);
                    } else {
                        ui.add_sized([74.0, 20.0], egui::Label::new(egui::RichText::new("评分要点").size(12.0).color(p.text_dim)));
                        widgets::text_input(ui, &p, &mut q.scoring_points, "用；分隔，可留空（缺失时 AI 评分依据不足，会提示）", meta_width);
                    }
                    let _ = i;
                });
                ui.add_space(4.0);
            }
            ui.add_space(6.0);

            // 批量图片导入
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(theme::strong("批量图片导入（识别答案并自动判分）", 12.5, p.text));
                ui.add_space((ui.available_width() - 330.0).max(0.0));
                let busy = app.paper.batch_busy;
                if widgets::secondary_button_enabled(ui, &p, if busy { "处理中…" } else { "选择答卷图片…" }, !busy).clicked() {
                    if let Some(paths) = rfd::FileDialog::new().add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"]).pick_files() {
                        for path in paths {
                            match super::single::read_image_as_data_url(&path) {
                                Ok(url) => app.paper.images.push((path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), url,uuid::Uuid::new_v4().to_string())),
                                Err(e) => app.log(LogLevel::Error, e),
                            }
                        }
                    }
                }
                let has_imgs = !app.paper.images.is_empty();
                if widgets::secondary_button_enabled(ui, &p, "先试一张", !busy && has_imgs).clicked() {
                    start_batch(app, true);
                }
                if widgets::secondary_button_enabled(ui, &p, "识别全部", !busy && has_imgs).clicked() {
                    start_batch(app, false);
                }
            });
            if !app.paper.images.is_empty() {
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    widgets::field_label(ui, &p, "已选图片");
                    let mut remove_idx = None;
                    for (i, (name, url, _)) in app.paper.images.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            widgets::badge_default(ui, &p, name);
                            widgets::dim_text(ui, &p, &format!("{} KB", url.len() / 1024));
                            if ui.small_button("移除").clicked() {
                                remove_idx = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove_idx {
                        app.paper.images.remove(i);
                    }
                    widgets::sub_label(ui, &p, "每张图片识别为一名学生（姓名/考号识别不到时用文件名）。未在真实答卷照片上标定准确率。");
                });
            }
            if !app.paper.batch_log.is_empty() {
                ui.add_space(4.0);
                egui::ScrollArea::vertical().id_salt("batch-log").max_height(90.0).show(ui, |ui| {
                    for m in &app.paper.batch_log {
                        widgets::dim_text(ui, &p, m);
                    }
                });
            }
            ui.add_space(10.0);

            // 学生成绩录入
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(theme::strong("学生成绩录入", 12.5, p.text));
                ui.add_space((ui.available_width() - 230.0).max(0.0));
                if widgets::secondary_button(ui, &p, "填入格式示例").clicked() {
                    app.paper.scores_text = paper_entry::format_sheet_example(&app.paper.sheet());
                }
                if widgets::secondary_button(ui, &p, "校验并解析").clicked() {
                    let sheet = app.paper.sheet();
                    let out = paper_entry::parse_scores_text(&app.paper.scores_text, &sheet);
                    for w in &out.warnings {
                        app.log(LogLevel::Warn, w.clone());
                    }
                    for e in &out.errors {
                        app.log(LogLevel::Error, e.clone());
                    }
                    if out.errors.is_empty() && !out.students.is_empty() {
                        let built = paper_entry::build_results(&out.students, &sheet);
                        let n = built.len();
                        app.paper.results = built;
                        app.paper.parsed = Some(out);
                        rebuild_report(app);
                        app.paper.export_msg = None;
                        app.log(LogLevel::Ok, format!("已解析 {n} 名学生并生成整卷报告"));
                    } else {
                        // 有错误时阻止汇总（与原版一致），但仍展示错误明细。
                        app.paper.parsed = Some(out);
                        app.log(LogLevel::Warn, "成绩文本校验未通过：有错误的行未计入，修正后再解析");
                    }
                }
            });
            ui.add_space(8.0);
            let ids: Vec<String> = app.paper.questions.iter().map(|q| q.id.clone()).collect();
            let example = paper_entry::format_sheet_example(&app.paper.sheet());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                field_label_wrap(
                    ui,
                    &p,
                    &format!("每行一份成绩：姓名,考号,{}（未填的题留空或写 -，会按\"未录入\"标记需复核）", ids.join(",")),
                );
                widgets::text_area_mono(ui, &p, &mut app.paper.scores_text, &example, 8, ui.available_width());
            });

            // 解析结果 / 错误明细
            if let Some(parsed) = app.paper.parsed.clone() {
                ui.add_space(6.0);
                if !parsed.errors.is_empty() {
                    let mut lines = vec![format!("⚠️ 发现 {} 处错误（已阻止汇总）：", parsed.errors.len())];
                    lines.extend(parsed.errors.iter().take(8).cloned().map(|e| format!("• {e}")));
                    if parsed.errors.len() > 8 {
                        lines.push("（其余省略）".into());
                    }
                    widgets::warn_line(ui, &p, &lines);
                } else if !parsed.warnings.is_empty() {
                    let mut lines = vec![format!("{} 处提醒：", parsed.warnings.len())];
                    lines.extend(parsed.warnings.iter().take(8).cloned().map(|e| format!("• {e}")));
                    widgets::warn_line(ui, &p, &lines);
                }
                if parsed.errors.is_empty() {
                    widgets::dim_text(ui, &p, &format!("已解析 {} 份成绩。", parsed.students.len()));
                }
            }
            ui.add_space(8.0);

            // 汇总 / 导出
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if widgets::secondary_button_enabled(ui, &p, "汇总统计", !app.paper.results.is_empty()).clicked() {
                    rebuild_report(app);
                    app.log(LogLevel::Ok, "已根据当前成绩重新汇总统计");
                }
                let has_report = app.paper.report.is_some();
                if widgets::secondary_button_enabled(ui, &p, "导出 Excel", has_report).clicked() {
                    export_report(app, true);
                }
                if widgets::secondary_button_enabled(ui, &p, "导出 Markdown", has_report).clicked() {
                    export_report(app, false);
                }
                if app.paper.results.len() > 0 {
                    if widgets::secondary_button(ui, &p, "清空当前结果").clicked() {
                        app.paper.results.clear();
                        app.paper.parsed = None;
                        app.paper.report = None;
                        app.paper.export_msg = None;
                        app.last_report = None;
                    }
                }
                if let Some((_, msg)) = &app.paper.export_msg {
                    ui.add(egui::Label::new(egui::RichText::new(msg).size(12.0).color(p.text_dim)).wrap());
                }
            });
            ui.add_space(8.0);

            // 报告展示
            if let Some(report) = app.paper.report.clone() {
                let st = &report.stats;
                let mut warns = Vec::new();
                if !st.number_valid {
                    warns.push("存在总分超出 [0, 满分] 的答卷，平均值不可信。".to_string());
                }
                if st.mixed_full_score {
                    warns.push(format!("本次答卷的满分不一致，统计以满分 {} 为基准。", st.full_total));
                }
                for w in export::stats_warnings(st) {
                    if !warns.contains(&w) {
                        warns.push(w);
                    }
                }
                if !warns.is_empty() {
                    widgets::warn_line(ui, &p, &warns);
                    ui.add_space(4.0);
                }

                // 总览
                widgets::result(ui, &p, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::strong("总览", 13.0, p.text));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            widgets::badge_default(ui, &p, &format!("{} 人", st.count));
                        });
                    });
                    ui.add_space(6.0);
                    ui.spacing_mut().item_spacing.x = 18.0;
                    ui.columns(3, |cols| {
                        let items: [(&str, String); 3] = [
                            ("平均分", st.average.map(|v| format!("{v:.2}")).unwrap_or_else(|| "—".into())),
                            ("最高 / 最低", format!("{} / {}", st.max.map(|v| v.to_string()).unwrap_or_else(|| "—".into()), st.min.map(|v| v.to_string()).unwrap_or_else(|| "—".into()))),
                            ("及格率", st.pass_rate.map(|v| format!("{:.1}%", v * 100.0)).unwrap_or_else(|| "—".into())),
                        ];
                        for (i, (label, value)) in items.iter().enumerate() {
                            cols[i].label(egui::RichText::new(*label).size(12.0).color(p.text_dim));
                            cols[i].label(egui::RichText::new(value).font(egui::FontId::monospace(19.0)).color(p.text));
                        }
                    });
                });
                ui.add_space(10.0);

                // 分数分布
                widgets::result(ui, &p, |ui| {
                    widgets::result_head(ui, &p, "分数分布", "（按得分率分箱，跨满分制可比）");
                    widgets::distribution_rows(ui, &p, &st.distribution);
                });
                ui.add_space(10.0);

                // 分层统计
                widgets::result(ui, &p, |ui| {
                    widgets::result_head(ui, &p, "分层统计（按题型）", "客观题与主观题不合并为一个准确率");
                    egui::Grid::new("paper-bytype").num_columns(4).spacing([24.0, 5.0]).show(ui, |ui| {
                        for h in ["题型", "题次数", "平均得分率", "需复核率"] {
                            ui.label(theme::strong(h, 11.5, p.text_mid));
                        }
                        ui.end_row();
                        for row in &st.by_type {
                            ui.label(egui::RichText::new(row.kind.label()).font(egui::FontId::monospace(11.5)).color(p.text));
                            ui.label(egui::RichText::new(row.count.to_string()).font(egui::FontId::monospace(11.5)).color(p.text));
                            ui.label(egui::RichText::new(row.avg_score_rate.map(|v| format!("{:.1}%", v * 100.0)).unwrap_or_else(|| "—".into())).font(egui::FontId::monospace(11.5)).color(p.text));
                            ui.label(egui::RichText::new(format!("{:.1}%", row.review_rate * 100.0)).font(egui::FontId::monospace(11.5)).color(p.text));
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(10.0);

                if !st.loss_ranking.is_empty() {
                    widgets::result(ui, &p, |ui| {
                        widgets::result_head(ui, &p, "高频失分点", "");
                        for l in st.loss_ranking.iter().take(12) {
                            ui.horizontal(|ui| {
                                ui.label(&l.point);
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(egui::RichText::new(format!("{} 次", l.count)).font(egui::FontId::monospace(11.5)).color(p.text));
                                });
                            });
                        }
                    });
                    ui.add_space(10.0);
                }

                // 学生成绩明细（保留 Rust 版可读性，用 egui_extras 表格）
                ui.add_space(2.0);
                ui.label(theme::strong(&format!("学生成绩（{}）", report.results.len()), 13.0, p.text));
                ui.add_space(4.0);
                use egui_extras::{Column, TableBuilder};
                let max_h = 240.0_f32.min(88.0 + 24.0 * report.results.len() as f32);
                TableBuilder::new(ui)
                    .id_salt("paper-results-grid")
                    .striped(true)
                    .max_scroll_height(max_h)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::auto().at_least(110.0))
                    .column(Column::auto().at_least(90.0))
                    .column(Column::auto().at_least(120.0))
                    .column(Column::remainder())
                    .header(22.0, |mut header| {
                        for h in ["姓名", "考号", "总分", "需复核题"] {
                            header.col(|ui| {
                                ui.label(theme::strong(h, 11.5, p.text_mid));
                            });
                        }
                    })
                    .body(|mut body| {
                        for r in &report.results {
                            body.row(20.0, |mut row| {
                                row.col(|ui| {
                                    ui.label(&r.name);
                                });
                                row.col(|ui| {
                                    ui.label(egui::RichText::new(&r.exam_no).font(egui::FontId::monospace(11.5)).color(p.text));
                                });
                                row.col(|ui| {
                                    let pending = r.details.iter().filter(|d| d.pending.unwrap_or(false)).count();
                                    let mut txt = format!("{:.1} / {:.0}", r.total, r.full_total);
                                    if pending > 0 {
                                        txt.push_str(&format!("（{} 题待评）", pending));
                                    }
                                    ui.label(egui::RichText::new(txt).font(egui::FontId::monospace(11.5)).color(p.text));
                                });
                                row.col(|ui| {
                                    let review = r.details.iter().filter(|d| d.review_requested).count();
                                    ui.label(if review > 0 { format!("{review} 题") } else { "—".into() });
                                });
                            });
                        }
                    });
                ui.add_space(4.0);
            } else {
                ui.add_space(4.0);
                widgets::empty_state(
                    ui,
                    &p,
                    None,
                    "还没有汇总结果",
                    "定义题目 → 录入成绩 → 校验解析 → 汇总统计。汇总后可导出 Excel 或 Markdown。",
                    None,
                );
            }
        });
        ui.add_space(8.0);
    });
}
