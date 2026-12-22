//! 智能阅卷面板：结构、文案、控件顺序对齐 Electron 版 `SinglePanel.tsx`（① 评分标准 / ② 学生答案 / ③ AI 评分）。

use crate::core::{objective, review};
use crate::model::*;
use crate::services::ai;
use crate::services::parse;
use crate::ui::theme::{self, Palette};
use crate::ui::widgets;
use crate::ui::GradingApp;
use base64::Engine;
use eframe::egui::{self, Ui};
use serde_json::Value;
use std::sync::mpsc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SingleTask {
    Grade,
    Multi,
    ParsePaper,
    Optimize,
}

pub struct SingleState {
    pub qtype: QuestionType,
    pub stem: String,
    pub full_score: f64,
    pub reference_answer: String,
    pub scoring_points: String,
    pub student_answer: String,
    pub student_name: String,
    pub student_exam_no: String,
    /// 录入方式：0 手动输入 / 1 上传试卷文件
    pub input_mode: usize,
    /// (文件名, data URL)
    pub images: Vec<(String, String)>,
    pub runs: u32,
    pub busy: bool,
    pub rx: Option<mpsc::Receiver<(SingleTask, AICallResult)>>,
    pub last: Option<AICallResult>,
    pub last_task: Option<SingleTask>,
    pub objective_result: Option<objective::ObjectiveResult>,
    pub raw_paper_text: String,
    pub optimize_raw: String,
    pub last_error: Option<String>,
}

impl Default for SingleState {
    fn default() -> Self {
        Self {
            qtype: QuestionType::Short,
            stem: String::new(),
            full_score: 10.0,
            reference_answer: String::new(),
            scoring_points: String::new(),
            student_answer: String::new(),
            student_name: String::new(),
            student_exam_no: String::new(),
            input_mode: 0,
            images: Vec::new(),
            runs: 3,
            busy: false,
            rx: None,
            last: None,
            last_task: None,
            objective_result: None,
            raw_paper_text: String::new(),
            optimize_raw: String::new(),
            last_error: None,
        }
    }
}

impl SingleState {
    fn scoring_points_vec(&self) -> Vec<String> {
        self.scoring_points
            .lines()
            .map(|s| s.trim().trim_start_matches(['-', '•', '*', ' ']).trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    }
    fn question(&self) -> AutoGradeQuestion {
        AutoGradeQuestion {
            stem: self.stem.clone(),
            full_score: self.full_score,
            reference_answer: self.reference_answer.clone(),
            scoring_points: self.scoring_points_vec(),
            subject: None,
        }
    }
    fn image_parts(&self) -> Vec<ImagePart> {
        self.images
            .iter()
            .map(|(_, url)| {
                let mime = url.strip_prefix("data:").and_then(|r| r.split(';').next()).unwrap_or("image/png").to_string();
                ImagePart { data: url.clone(), mime }
            })
            .collect()
    }
}

pub fn image_mime_from_path(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref() {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        _ => "image/png",
    }
}

pub fn read_image_as_data_url(path: &std::path::Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取图片失败：{e}"))?;
    if bytes.len() > 20 * 1024 * 1024 {
        return Err("图片超过 20 MB，请压缩后再导入".into());
    }
    let mime = image_mime_from_path(path);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

/// 发起一次后台 AI 任务。`pub(crate)`：Slint 版智能阅卷页（`ui_slint::pages::single`）复用它，
/// 结果统一由 [`poll`] 取回。
pub(crate) fn spawn_task(app: &mut GradingApp, task: SingleTask) {
    let cfg = app.db.settings.ai.clone();
    if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
        app.single.last_error = Some("请先在「设置」里填写 AI 接口地址与模型名称".into());
        app.log(LogLevel::Warn, "AI 调用被拦截：缺少接口地址或模型");
        return;
    }
    let (tx, rx) = mpsc::channel();
    app.single.rx = Some(rx);
    app.single.busy = true;
    app.single.last_task = Some(task);
    app.single.last_error = None;
    let ctx = app.ctx.clone();
    let cfg_label = cfg.model.clone();
    let question = app.single.question();
    let answer = app.single.student_answer.clone();
    let images = app.single.image_parts();
    let runs = app.single.runs.clamp(1, 5);
    let raw_text = app.single.raw_paper_text.clone();
    let optimize_raw = app.single.optimize_raw.clone();
    app.rt.spawn(async move {
        let result = match task {
            SingleTask::Grade => ai::grade_question(&cfg, &question, &answer, &images).await,
            SingleTask::Multi => ai::grade_multi(&cfg, &question, &answer, &images, runs).await,
            SingleTask::ParsePaper => ai::parse_paper(&cfg, &raw_text, None).await,
            SingleTask::Optimize => ai::optimize_criteria(&cfg, &optimize_raw, None, Some(question.full_score)).await,
        };
        let _ = tx.send((task, result));
        ctx.request_repaint();
    });
    let what = match task {
        SingleTask::Grade => format!("单次评分（{cfg_label}）"),
        SingleTask::Multi => format!("多次评分 {} 轮（{cfg_label}）", runs),
        SingleTask::ParsePaper => format!("AI 解析试卷（{cfg_label}）"),
        SingleTask::Optimize => format!("AI 优化评分细则（{cfg_label}）"),
    };
    app.log(LogLevel::Info, format!("已发起：{what}"));
}

pub fn poll(app: &mut GradingApp) {
    let mut results = Vec::new();
    if let Some(rx) = &app.single.rx {
        while let Ok(r) = rx.try_recv() {
            results.push(r);
        }
    }
    for (task, r) in results {
        app.single.rx = None;
        app.single.busy = false;
        app.db.usage_totals.add(&r.usage);
        app.persist();
        match task {
            SingleTask::Grade | SingleTask::Multi => {
                if r.ok {
                    if let Some(g) = &r.grade {
                        app.log(
                            LogLevel::Ok,
                            format!("评分完成：{:.1}/{}，置信度 {:.2}，{}", g.score, app.single.full_score, g.confidence, if g.review_requested { "建议人工复核" } else { "可直接采用" }),
                        );
                        let item = review::enqueue_if_needed(
                            g,
                            &review::EnqueueOptions {
                                paper_id: "智能阅卷".into(),
                                question_no: if app.single.stem.trim().is_empty() { "当前题".into() } else { app.single.stem.trim().chars().take(12).collect::<String>() },
                                subject: String::new(),
                                full_score: app.single.full_score,
                                ..Default::default()
                            },
                        );
                        if let Some(it) = item {
                            review::merge_into_queue(&mut app.db.review_queue, it);
                            app.persist();
                            app.log(LogLevel::Warn, "该结果已入复核队列，可在「复核队列」里改分或确认");
                        }
                    }
                    app.single.last = Some(r);
                } else {
                    let msg = r
                        .diag
                        .error_code
                        .clone()
                        .map(|c| format!("{c}：{}", r.diag.raw_snippet.clone().unwrap_or_default()))
                        .unwrap_or_else(|| r.text.chars().take(300).collect());
                    app.single.last = Some(r);
                    app.single.last_error = Some(format!("AI 调用失败：{msg}"));
                    app.log(LogLevel::Error, format!("AI 评分失败：{msg}"));
                }
            }
            SingleTask::ParsePaper => {
                if !r.ok {
                    let msg = format!("解析试卷失败：{}", r.diag.raw_snippet.clone().unwrap_or_else(|| r.text.chars().take(200).collect::<String>()));
                    app.single.last_error = Some(msg.clone());
                    app.log(LogLevel::Error, msg);
                } else {
                    let data = r.data.clone().unwrap_or(Value::Null);
                    let pick = data.get("questions").and_then(|q| q.as_array()).and_then(|a| a.first().cloned()).unwrap_or(data.clone());
                    let mut filled = 0;
                    if let Some(stem) = pick.get("stem").and_then(|v| v.as_str()) {
                        if !stem.is_empty() {
                            app.single.stem = stem.to_string();
                            filled += 1;
                        }
                    }
                    if let Some(fs) = pick.get("fullScore").or_else(|| pick.get("full_score")).and_then(|v| v.as_f64()) {
                        app.single.full_score = fs;
                        filled += 1;
                    }
                    if let Some(ra) = pick.get("referenceAnswer").or_else(|| pick.get("reference_answer")).and_then(|v| v.as_str()) {
                        app.single.reference_answer = ra.to_string();
                        filled += 1;
                    }
                    if let Some(sp) = pick.get("scoringPoints").or_else(|| pick.get("scoring_points")).and_then(|v| v.as_array()) {
                        app.single.scoring_points = sp.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n");
                        filled += 1;
                    }
                    if let Some(qt) = pick.get("type").or_else(|| pick.get("questionType")).and_then(|v| v.as_str()) {
                        app.single.qtype = match qt {
                            "choice" => QuestionType::Choice,
                            "judge" => QuestionType::Judge,
                            "fill" => QuestionType::Fill,
                            "calc" => QuestionType::Calc,
                            "essay" => QuestionType::Essay,
                            _ => QuestionType::Short,
                        };
                    }
                    app.single.input_mode = 0;
                    app.log(if filled > 0 { LogLevel::Ok } else { LogLevel::Warn }, format!("AI 解析试卷完成，回填了 {filled} 个字段"));
                    app.single.last = Some(r);
                }
            }
            SingleTask::Optimize => {
                if r.ok {
                    let data = r.data.clone().unwrap_or(Value::Null);
                    if let Some(sp) = data.get("scoringPoints").or_else(|| data.get("scoring_points")).and_then(|v| v.as_array()) {
                        app.single.scoring_points = sp.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n");
                        app.log(LogLevel::Ok, "已用 AI 优化后的评分要点替换表单内容");
                    } else if !r.text.is_empty() {
                        app.single.scoring_points = r.text.clone();
                    }
                    app.single.last = Some(r);
                } else {
                    let msg = format!("优化评分细则失败：{}", r.diag.raw_snippet.clone().unwrap_or_else(|| r.text.chars().take(200).collect::<String>()));
                    app.single.last_error = Some(msg.clone());
                    app.log(LogLevel::Error, msg);
                }
            }
        }
    }
}

fn field(ui: &mut Ui, p: &Palette, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        widgets::field_label(ui, p, label);
        add(ui);
    });
    ui.add_space(9.0);
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    egui::ScrollArea::vertical().id_salt("single-scroll").auto_shrink([false, false]).show(ui, |ui| {
        // ── 说明卡
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "智能阅卷（单题批改）");
            widgets::hint(
                ui,
                &p,
                "客观题走本地比对（零网络、零 token、结果可复现）；主观题走 AI 评分（消耗 token，返回置信度与复核建议）。两条路径分开，是为了让你清楚每次操作花了什么。",
            );
        });
        ui.add_space(16.0);

        // ── ① 评分标准
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "① 评分标准");
            let full = ui.available_width();

            field(ui, &p, "题型", |ui| {
                let mut sel = app.single.qtype;
                widgets::combo(ui, &p, "single-qtype", &format!("{}（{}）", sel.label(), if sel.is_objective_typed() { "本地比对" } else { "AI 评分" }), full, |ui| {
                    for (t, l) in [
                        (QuestionType::Choice, "选择（本地比对）"),
                        (QuestionType::Judge, "判断（本地比对）"),
                        (QuestionType::Fill, "填空（本地比对）"),
                        (QuestionType::Short, "简答（AI 评分）"),
                        (QuestionType::Calc, "计算（AI 评分）"),
                        (QuestionType::Essay, "论述（AI 评分）"),
                    ] {
                        if ui.selectable_label(app.single.qtype == t, l).clicked() {
                            sel = t;
                        }
                    }
                });
                app.single.qtype = sel;
            });

            field(ui, &p, "满分", |ui| {
                widgets::number_box(ui, &p, &mut app.single.full_score, full, 0.5, Some((0.0, 1000.0)));
            });

            field(ui, &p, "录入方式", |ui| {
                if let Some(i) = widgets::segmented(ui, &p, &["手动输入", "上传试卷文件", "AI 拆题后编辑"], app.single.input_mode) {
                    if i < 2 {
                        app.single.input_mode = i;
                    }
                }
                widgets::hint(ui, &p, "切换录入方式不会清空已填内容。");
            });

            if app.single.input_mode == 0 {
                field(ui, &p, "题干", |ui| {
                    widgets::text_area(ui, &p, &mut app.single.stem, "例如：求碳酸钙（CaCO₃）的摩尔质量，写出计算过程。", 3, full);
                });
                field(ui, &p, "参考答案", |ui| {
                    widgets::text_area(ui, &p, &mut app.single.reference_answer, "完整的参考答案", 2, full);
                });
                // 得分点标题行：标签 + 右侧 AI 扩充按钮
                ui.spacing_mut().item_spacing.y = 5.0;
                ui.horizontal(|ui| {
                    widgets::field_label(ui, &p, "得分点（每行一个）");
                    let w_text = "✨ AI 智能扩充细则";
                    let btn_w = 128.0;
                    ui.add_space((ui.available_width() - btn_w).max(0.0));
                    if widgets::secondary_button_enabled(ui, &p, w_text, !app.single.busy && !app.single.scoring_points.trim().is_empty()).clicked() {
                        app.single.optimize_raw = app.single.scoring_points.clone();
                        spawn_task(app, SingleTask::Optimize);
                    }
                });
                widgets::text_area(ui, &p, &mut app.single.scoring_points, "写出 M(CaCO₃) = 40+12+16×3 的算式\n\n正确计算得 100\n\n标注单位 g/mol", 6, full);
                ui.add_space(2.0);
            } else {
                field(ui, &p, "试卷文件（.txt / .md / .docx / 文字版 .pdf）", |ui| {
                    ui.horizontal(|ui| {
                        if widgets::secondary_button(ui, &p, "选择试卷文件…").clicked() {
                            if let Some(path) = rfd::FileDialog::new().add_filter("试卷文件", &["txt", "md", "docx", "pdf"]).pick_file() {
                                let r = parse::parse_file(&path);
                                if r.ok {
                                    app.single.raw_paper_text = r.text.unwrap_or_default();
                                    app.log(LogLevel::Ok, format!("已读取 {}（{} 字符）", r.name, app.single.raw_paper_text.chars().count()));
                                } else {
                                    let msg = format!("解析失败：{} {}", r.code.map(|c| c.as_str()).unwrap_or(""), r.message.unwrap_or_default());
                                    app.single.last_error = Some(msg.clone());
                                    app.log(LogLevel::Error, msg);
                                }
                            }
                        }
                        widgets::sub_label(ui, &p, "扫描件 PDF 会被明确拒绝，不会返回空文本");
                    });
                });
                field(ui, &p, "试卷文本", |ui| {
                    widgets::text_area(ui, &p, &mut app.single.raw_paper_text, "或直接粘贴试卷文本，再点下方按钮解析", 8, full);
                });
                ui.horizontal(|ui| {
                    if widgets::primary_button(ui, &p, "AI 解析并回填题目", !app.single.busy && !app.single.raw_paper_text.trim().is_empty()).clicked() {
                        spawn_task(app, SingleTask::ParsePaper);
                    }
                });
                ui.add_space(8.0);
            }
        });
        ui.add_space(16.0);

        // ── ② 学生答案
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "② 学生答案");
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(2, |cols| {
                field(&mut cols[0], &p, "姓名（选填）", |ui| {
                    let w = ui.available_width();
                    widgets::text_input(ui, &p, &mut app.single.student_name, "张三", w);
                });
                field(&mut cols[1], &p, "考号（选填）", |ui| {
                    let w = ui.available_width();
                    widgets::text_input(ui, &p, &mut app.single.student_exam_no, "20260101", w);
                });
            });
            widgets::hint(ui, &p, "姓名与考号不填也能评分，只是导出的表格里没有归属。");
            let full = ui.available_width();
            field(ui, &p, "答案文本", |ui| {
                widgets::text_area(ui, &p, &mut app.single.student_answer, "粘贴或手打学生答案。客观题请只填答案本身。", 4, full);
            });
            ui.horizontal_wrapped(|ui| {
                if widgets::secondary_button(ui, &p, "添加答案截图").clicked() {
                    if let Some(paths) = rfd::FileDialog::new().add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"]).pick_files() {
                        for path in paths {
                            match read_image_as_data_url(&path) {
                                Ok(url) => {
                                    let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                                    app.single.images.push((name, url));
                                }
                                Err(e) => app.log(LogLevel::Error, e),
                            }
                        }
                    }
                }
                let mut remove_idx = None;
                for (i, (name, url)) in app.single.images.iter().enumerate() {
                    widgets::badge_default(ui, &p, &format!("{name} · {} KB", url.len() / 1024));
                    if ui.small_button("移除").clicked() {
                        remove_idx = Some(i);
                    }
                }
                if let Some(i) = remove_idx {
                    app.single.images.remove(i);
                }
            });
            ui.add_space(2.0);
        });
        ui.add_space(16.0);

        // ── ③ AI 评分
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "③ AI 评分");
            let busy = app.single.busy;
            let has_answer = !app.single.student_answer.trim().is_empty() || !app.single.images.is_empty();
            let is_obj = app.single.qtype.is_objective_typed() && !app.single.reference_answer.trim().is_empty() && app.single.images.is_empty();
            ui.horizontal_wrapped(|ui| {
                let can_grade = !busy && has_answer && !app.single.stem.trim().is_empty();
                if widgets::primary_button(ui, &p, if busy { "评分中…" } else { "AI 评分" }, can_grade).clicked() {
                    app.single.last = None;
                    app.single.objective_result = None;
                    spawn_task(app, SingleTask::Grade);
                }
                if is_obj {
                    if widgets::secondary_button_enabled(ui, &p, "本地比对（0 token）", !busy).clicked() {
                        let opts = objective::CompareOptions { acceptable: vec![], option_text: vec![], ..Default::default() };
                        let r = objective::compare_objective(&app.single.student_answer, &app.single.reference_answer, &opts);
                        app.log(if r.awarded { LogLevel::Ok } else { LogLevel::Warn }, format!("客观题本地比对：{:?} · {}", r.verdict, r.reason));
                        app.single.objective_result = Some(r);
                        app.single.last = None;
                    }
                }
                widgets::sub_label(ui, &p, "多次评分（轮数）");
                widgets::number_box(ui, &p, &mut app.single.runs, 64.0, 0.2, Some((2.0, 5.0)));
                let can_multi = !busy && has_answer && !app.single.stem.trim().is_empty();
                if widgets::secondary_button_enabled(ui, &p, "多次评分", can_multi).clicked() {
                    app.single.last = None;
                    app.single.objective_result = None;
                    spawn_task(app, SingleTask::Multi);
                }
            });
            if app.single.qtype.is_objective_typed() && app.single.reference_answer.trim().is_empty() {
                widgets::sub_label(ui, &p, "客观题需要填写标准答案才能本地比对；否则请用 AI 评分（会消耗 token）");
            }
            ui.add_space(6.0);

            if let Some(e) = &app.single.last_error {
                widgets::notice(ui, &p, widgets::NoticeKind::Error, e);
                ui.add_space(4.0);
            }
            if let Some(obj) = &app.single.objective_result {
                widgets::result(ui, &p, |ui| {
                    let (label, kind) = match obj.verdict {
                        objective::ObjectiveVerdict::Correct => ("✓ 正确", 0),
                        objective::ObjectiveVerdict::CorrectAlt => ("✓ 等价写法，正确", 0),
                        objective::ObjectiveVerdict::Blank => ("空白作答", 1),
                        objective::ObjectiveVerdict::Wrong => ("✗ 错误", 1),
                        objective::ObjectiveVerdict::Suspect => ("？ 疑似写法差异，需复核", 1),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(theme::strong(if obj.awarded { format!("{:.1}", app.single.full_score.max(1.0)) } else { "0".into() }, 22.0, p.accent_deep));
                        if kind == 0 {
                            widgets::ok_badge(ui, &p, label);
                        } else if obj.needs_review {
                            widgets::warn_badge(ui, &p, label);
                        } else {
                            widgets::err_badge(ui, &p, label);
                        }
                        widgets::dim_text(ui, &p, "本地比对 · 未消耗 token");
                    });
                    widgets::paragraph(ui, &p, &obj.reason);
                    widgets::dim_text(ui, &p, &format!("归一化：学生「{}」 vs 标准「{}」", obj.normalized, obj.expected));
                });
            }
            if let Some(res) = &app.single.last {
                let task = app.single.last_task;
                widgets::result(ui, &p, |ui| {
                    match task {
                        Some(SingleTask::ParsePaper) | Some(SingleTask::Optimize) => {
                            widgets::result_head(ui, &p, if task == Some(SingleTask::ParsePaper) { "AI 解析结果" } else { "AI 优化结果" }, "");
                            if !res.text.is_empty() {
                                egui::ScrollArea::vertical().id_salt("single-raw").max_height(260.0).show(ui, |ui| {
                                    ui.add(egui::Label::new(egui::RichText::new(&res.text).font(egui::FontId::monospace(11.5)).color(p.text_mid)).wrap());
                                });
                            }
                        }
                        _ => {
                            if let Some(g) = &res.grade {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(egui::RichText::new(format!("{:.1}", g.score)).font(egui::FontId::new(22.0, theme::bold_family())).color(p.accent_deep));
                                    ui.label(egui::RichText::new(format!("/ {}", app.single.full_score)).size(12.5).color(p.text_mid));
                                    if g.review_requested {
                                        widgets::warn_badge(ui, &p, "建议人工复核");
                                    } else {
                                        widgets::ok_badge(ui, &p, "模型判断可直接采用");
                                    }
                                    if g.ungradable.unwrap_or(false) {
                                        widgets::err_badge(ui, &p, "无法评分（不是 0 分）");
                                    }
                                    widgets::dim_text(ui, &p, &format!("置信度 {:.2} · 模型 {}", g.confidence, res.diag.model));
                                });
                                if let Some(state) = g.paper_state {
                                    if state != PaperState::Normal {
                                        widgets::warn_badge(ui, &p, &format!("卷面状态：{state:?}"));
                                    }
                                }
                                if !g.comment.is_empty() {
                                    ui.add_space(4.0);
                                    widgets::paragraph(ui, &p, &g.comment);
                                }
                                if !g.hit_points.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(theme::strong("已命中评分点", 12.5, p.text));
                                    for pt in &g.hit_points {
                                        ui.label(egui::RichText::new(format!("✓ {pt}")).size(12.5).color(p.ok_text));
                                    }
                                }
                                if !g.missed_points.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(theme::strong("未命中评分点", 12.5, p.text));
                                    for pt in &g.missed_points {
                                        ui.label(egui::RichText::new(format!("✗ {pt}")).size(12.5).color(p.err_text));
                                    }
                                }
                                if let Some(ens) = &g.ensemble {
                                    let txt = format!(
                                        "多次评分：{} 轮有效，一致性 {}，分歧度 {:.2}；共同未命中：{}",
                                        ens.runs,
                                        ens.agreement,
                                        ens.disagreement,
                                        if ens.common_misses.is_empty() { "无".into() } else { ens.common_misses.join("、") }
                                    );
                                    ui.add_space(4.0);
                                    widgets::notice(ui, &p, if ens.agreement == "consistent" { widgets::NoticeKind::Ok } else { widgets::NoticeKind::Warn }, &txt);
                                }
                                for w in &g.warnings {
                                    widgets::sub_label(ui, &p, &format!("⚠ {w}"));
                                }
                            }
                        }
                    }
                });
            } else if app.single.objective_result.is_none() && !busy {
                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    widgets::dim_text(ui, &p, "填好上面的内容后点按钮，结果会显示在这里。");
                });
                ui.add_space(6.0);
            } else if busy {
                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    widgets::dim_text(ui, &p, "正在调用模型，结果会显示在这里…");
                });
                ui.add_space(6.0);
            }
        });
        ui.add_space(8.0);
    });
}
