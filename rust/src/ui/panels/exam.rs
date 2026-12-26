//! 阅卷任务：结构对齐 Electron 版 `ExamPanel.tsx` —— 单张大卡片「阅卷任务」内：
//! 阅卷任务列表 → 当前任务摘要 → 一、答卷管理 → 二、评分处理 → 三、成绩记录 → 四、结果查看与导出。

use crate::core::{exam, paper};
use crate::model::*;
use crate::services::{export, store};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self, NoticeKind};
use crate::ui::GradingApp;
use eframe::egui::{self, RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::collections::HashMap;

#[derive(Default)]
pub struct ExamState {
    pub summaries: Vec<ExamSummary>,
    pub(crate) ai_rx: Option<std::sync::mpsc::Receiver<(ExamArchive,TokenUsage,usize)>>,
    pub editing: Option<ExamArchive>,
    pub csv_text: String,
    pub msg: Option<(bool, String)>,
    pub selected_result: Option<String>,
    pub score_drafts: HashMap<(String, String), String>,
    pub new_name: String,
    pub new_exam_no: String,
    pub new_answers: String,
}

fn is_unused_sample(a: &ExamArchive) -> bool {
    a.exam.id == "bio-2024-yongzhou-2nd-mock"
        && a.exam.created_at == a.exam.updated_at
        && a.exam.created_at == a.updated_at
        && a.sheets.is_empty()
        && a.results.is_empty()
}

impl ExamState {
    pub fn refresh_from(&mut self, db: &PersistedDb) {
        let mut list: Vec<ExamSummary> = db
            .exams
            .values()
            .filter_map(|a| {
                // 旧版点击示例即保存。只隐藏从未改动的空样卷，不修改本机档案。
                if is_unused_sample(a) {
                    return None;
                }
                let valid = exam::validate_archive(a);
                if valid.is_empty() {
                    Some(exam::to_exam_summary(a))
                } else {
                    None
                }
            })
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        self.summaries = list;
    }
}

pub(crate) fn save_archive(app: &mut GradingApp, archive: ExamArchive, ok_msg: &str) -> bool {
    let errors = exam::validate_archive(&archive);
    if let Some(first) = errors.first() {
        app.exam.msg = Some((false, format!("档案校验未通过：{}", errors.iter().take(3).cloned().collect::<Vec<_>>().join("；"))));
        app.log(LogLevel::Error, format!("保存阅卷任务失败：{first}"));
        return false;
    }
    let id = archive.exam.id.clone();
    let previous=app.db.exams.insert(id.clone(), archive);
    if let Err(e)=store::save_db(&app.db,&app.data_dir) {
        if let Some(old)=previous{app.db.exams.insert(id,old);}else{app.db.exams.remove(&id);}
        app.exam.msg=Some((false,format!("保存失败：{e}")));
        return false;
    }
    app.exam.refresh_from(&app.db);
    app.exam.msg = Some((true, ok_msg.to_string()));
    true
}

pub(crate) fn make_new_archive() -> ExamArchive {
    let now = now_ms();
    ExamArchive {
        version: 1,
        exam: ExamDefinition {
            id: format!("exam-{}", &uuid::Uuid::new_v4().to_string()[..8]),
            title: "新建阅卷任务".into(),
            subject: String::new(),
            full_score: 0.0,
            questions: vec![],
            created_at: now,
            updated_at: now,
            source: None,
            note: None,
        },
        sheets: vec![],
        results: vec![],
        updated_at: now,
    }
}

pub(crate) fn sync_full_score(archive: &mut ExamArchive) {
    archive.exam.full_score = exam::sum_question_full_score(&archive.exam.questions);
}

pub(crate) fn export_exam(app: &mut GradingApp, archive: &ExamArchive, excel: bool) {
    if archive.results.is_empty() {
        app.exam.msg = Some((false, "还没有成绩可导出".into()));
        return;
    }
    let meta: Vec<QuestionMeta> = archive.exam.questions.iter().map(|q| QuestionMeta { question_id: q.question_id.clone(), kind: q.kind, full_score: q.full_score }).collect();
    let report = paper::aggregate(&archive.exam.id, &archive.exam.title, &archive.results, Some(&meta));
    let dir = store::export_dir(&app.db.settings, &app.data_dir);
    let title = exam::safe_file_name(&archive.exam.title);
    let (suffix, path) = if excel {
        ("成绩明细.xlsx", dir.join(format!("{title}-成绩明细.xlsx")))
    } else {
        ("阅卷报告.md", dir.join(format!("{title}-阅卷报告.md")))
    };
    let _ = suffix;
    let r = if excel { export::export_excel(&report, &path) } else { export::export_markdown(&report, &path) };
    match r {
        Ok(p) => {
            app.exam.msg = Some((true, format!("已导出：{}", p.display())));
            app.log(LogLevel::Ok, format!("阅卷任务已导出：{}", p.display()));
            app.toast(true, "导出完成");
        }
        Err(e) => {
            app.exam.msg = Some((false, format!("导出失败：{e}")));
            app.log(LogLevel::Error, format!("导出失败：{e}"));
        }
    }
}

fn fmt_time(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single().map(|d| d.format("%Y/%m/%d %H:%M:%S").to_string()).unwrap_or_default()
}

fn field(ui: &mut Ui, p: &Palette, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        widgets::field_label(ui, p, label);
        add(ui);
    });
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    egui::ScrollArea::vertical().id_salt("exam-scroll").auto_shrink([false, false]).show(ui, |ui| {
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "阅卷任务");
            widgets::notice(
                ui,
                &p,
                NoticeKind::Info,
                "本面板完成一场考试阅卷的完整流程：建档与答卷导入 → 评分处理（客观题本地比对判分，零网络；主观题标记为「待评」）→ 成绩记录（排名、逐题人工给分、改分留痕）→ 结果查看与导出（Excel / Markdown）。任务保存在本机，修改后请点「保存任务」落盘；主观题在本面板由人工给分，不调用 AI。",
            );
            ui.add_space(8.0);
            if let Some((ok, msg)) = &app.exam.msg {
                if *ok {
                    widgets::notice(ui, &p, NoticeKind::Ok, msg);
                } else {
                    widgets::notice(ui, &p, NoticeKind::Error, msg);
                }
                ui.add_space(6.0);
            }

            // ─────────────────────────── 阅卷任务列表
            ui.horizontal(|ui| {
                ui.label(theme::strong("阅卷任务列表", 12.5, p.text));
                ui.add_space((ui.available_width() - 128.0).max(0.0));
                if widgets::secondary_button(ui, &p, "新建自定义任务").clicked() {
                    let mut a = make_new_archive();
                    // 新建后立即带一个默认评分单元，避免空卷无法保存/导入
                    a.exam.questions.push(ExamQuestion { question_id: "1".into(), index: 1, kind: QuestionType::Short, full_score: 10.0, ..Default::default() });
                    sync_full_score(&mut a);
                    app.exam.editing = Some(a);
                    app.exam.csv_text.clear();
                    app.exam.new_answers.clear();
                    app.exam.selected_result = None;
                    app.exam.msg = None;
                }
            });
            ui.add_space(6.0);
            if app.exam.summaries.is_empty() {
                widgets::empty_state(
                    ui,
                    &p,
                    Some("▦"),
                    "还没有阅卷任务",
                    "点击「新建自定义任务」开始：先定义评分单元（题号/题型/满分/标准答案），再导入学生答卷。",
                    None,
                );
            } else {
                let mut open_id: Option<String> = None;
                let mut del_id: Option<String> = None;
                // 表头
                let hdr = ["任务 / 试卷", "学科", "评分单元", "满分", "答卷", "已评", "待评题次", "更新时间", "操作"];
                let widths = [230.0, 60.0, 62.0, 50.0, 46.0, 46.0, 66.0, 130.0, 110.0];
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    for (i, h) in hdr.iter().enumerate() {
                        ui.add_sized([widths[i], 18.0], egui::Label::new(theme::strong(*h, 11.5, p.text_mid)));
                    }
                });
                ui.separator();
                // 先克隆一次再遍历：写在 for 头部会变成"每行克隆一遍整个列表"。
                let summaries = app.exam.summaries.clone();
                for s in &summaries {
                    let is_open = app.exam.editing.as_ref().map(|a| a.exam.id == s.id).unwrap_or(false);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.allocate_ui_with_layout(egui::vec2(widths[0], 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(theme::strong(&s.title, 12.5, p.text)).truncate());
                            if is_open {
                                widgets::badge_kind(ui, &p, widgets::BadgeKind::Blue, "当前");
                            }
                        });
                        ui.add_sized([widths[1], 24.0], egui::Label::new(egui::RichText::new(if s.subject.is_empty() { "—" } else { &s.subject }).size(12.0).color(p.text)));
                        ui.add_sized([widths[2], 24.0], egui::Label::new(egui::RichText::new(s.question_count.to_string()).font(egui::FontId::monospace(11.5)).color(p.text)));
                        ui.add_sized([widths[3], 24.0], egui::Label::new(egui::RichText::new(format!("{:.0}", s.full_score)).font(egui::FontId::monospace(11.5)).color(p.text)));
                        ui.add_sized([widths[4], 24.0], egui::Label::new(egui::RichText::new(s.sheet_count.to_string()).font(egui::FontId::monospace(11.5)).color(p.text)));
                        ui.add_sized([widths[5], 24.0], egui::Label::new(egui::RichText::new(s.result_count.to_string()).font(egui::FontId::monospace(11.5)).color(p.text)));
                        ui.allocate_ui_with_layout(egui::vec2(widths[6], 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            if s.pending_count > 0 {
                                widgets::badge_kind(ui, &p, widgets::BadgeKind::Amber, &s.pending_count.to_string());
                            } else {
                                ui.label(RichText::new("—").size(12.0).color(p.text_dim));
                            }
                        });
                        ui.add_sized([widths[7], 24.0], egui::Label::new(egui::RichText::new(fmt_time(s.updated_at)).size(11.5).color(p.text_dim)));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if ui.small_button(if is_open { "已打开" } else { "打开" }).clicked() {
                                open_id = Some(s.id.clone());
                            }
                            if ui.small_button("删除").clicked() {
                                del_id = Some(s.id.clone());
                            }
                        });
                    });
                    ui.separator();
                }
                if let Some(id) = del_id {
                    app.db.exams.remove(&id);
                    if app.exam.editing.as_ref().map(|a| a.exam.id == id).unwrap_or(false) {
                        app.exam.editing = None;
                    }
                    app.persist();
                    app.exam.refresh_from(&app.db);
                    app.exam.msg = Some((true, "已删除阅卷任务".into()));
                    app.log(LogLevel::Info, format!("删除阅卷任务：{id}"));
                }
                if let Some(id) = open_id {
                    app.exam.editing = app.db.exams.get(&id).cloned();
                    app.exam.csv_text.clear();
                    app.exam.new_answers.clear();
                    app.exam.selected_result = None;
                    app.exam.msg = None;
                }
            }
            ui.add_space(10.0);

            let Some(mut archive) = app.exam.editing.clone() else {
                widgets::dim_text(ui, &p, "从上方打开一个阅卷任务，或点击「新建自定义任务」开始。");
                return;
            };
            let mut dirty = false;

            // ─────────────────────────── 当前任务摘要
            sync_full_score(&mut archive);
            let obj_n = archive.exam.questions.iter().filter(|q| exam::is_objective_type(q.kind)).count();
            let subj_n = archive.exam.questions.len().saturating_sub(obj_n);
            let pending_total: usize = archive.results.iter().map(|r| r.details.iter().filter(|d| d.pending.unwrap_or(false)).count()).sum();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(theme::strong(&format!("当前任务：{}", archive.exam.title), 13.0, p.text));
                if !archive.exam.subject.trim().is_empty() {
                    widgets::badge_slate(ui, &p, archive.exam.subject.trim());
                }
                widgets::badge_gray(ui, &p, &format!("{} 个评分单元（客观 {} / 主观 {}）", archive.exam.questions.len(), obj_n, subj_n));
                widgets::badge_gray(ui, &p, &format!("满分 {:.0}", archive.exam.full_score));
                if pending_total > 0 {
                    widgets::badge_kind(ui, &p, widgets::BadgeKind::Amber, &format!("待评 {pending_total} 题次"));
                }
                ui.add_space((ui.available_width() - 96.0).max(0.0));
                if widgets::secondary_button(ui, &p, "保存任务").clicked() {
                    if dirty {
                        archive.exam.updated_at = now_ms();
                        archive.updated_at = now_ms();
                    }
                    if save_archive(app, archive.clone(), "阅卷任务已保存") {
                        app.log(LogLevel::Ok, format!("保存阅卷任务：{}（{} 份答卷 / {} 条成绩）", archive.exam.title, archive.sheets.len(), archive.results.len()));
                    }
                    dirty = false;
                }
            });
            ui.add_space(8.0);

            // 试卷定义（Rust 版为可编辑表单；原版为任务内定义）
            widgets::section_card(ui, &p, "试卷定义", Some("评分单元"), |ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                ui.columns(2, |cols| {
                    field(&mut cols[0], &p, "任务名", |ui| {
                        let w = ui.available_width();
                        if widgets::text_input(ui, &p, &mut archive.exam.title, "", w).changed() {
                            dirty = true;
                        }
                    });
                    field(&mut cols[1], &p, "学科", |ui| {
                        let w = ui.available_width();
                        if widgets::text_input(ui, &p, &mut archive.exam.subject, "选填", w).changed() {
                            dirty = true;
                        }
                    });
                });
                ui.add_space(6.0);
                widgets::sub_label(
                    ui,
                    &p,
                    "评分单元 = 实际给分粒度（如 1、13、17-1），id 在卷内唯一；显示题号可留空（默认同 id）；题型为选择/判断/填空且填了标准答案时本地自动判分（填空支持「;」分隔的等价答案）；主观题由人工给分。",
                );
                ui.add_space(6.0);
                // 表头
                let hdr = ["id", "显示题号", "题型", "满分", "标准答案", "等价答案(;)", "部分分", "评分要点(;)", ""];
                let ws = [54.0, 66.0, 82.0, 74.0, 130.0, 130.0, 64.0, 160.0, 52.0];
                egui::ScrollArea::horizontal().id_salt("exam-q-hscroll").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        for (i, h) in hdr.iter().enumerate() {
                            ui.add_sized([ws[i], 18.0], egui::Label::new(theme::strong(*h, 11.5, p.text_mid)));
                        }
                    });
                    ui.separator();
                    let mut remove_q: Option<usize> = None;
                    for (i, q) in archive.exam.questions.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            dirty |= widgets::text_input(ui, &p, &mut q.question_id, "", 48.0).changed();
                            let mut label = q.label.clone().unwrap_or_default();
                            if widgets::text_input(ui, &p, &mut label, "同 id", 58.0).changed() {
                                q.label = if label.trim().is_empty() { None } else { Some(label) };
                                dirty = true;
                            }
                            let cur = q.kind.label();
                            widgets::combo(ui, &p, ("exam-q-type", i), cur, 72.0, |ui| {
                                for t in [QuestionType::Choice, QuestionType::Fill, QuestionType::Judge, QuestionType::Short, QuestionType::Calc, QuestionType::Essay] {
                                    if ui.selectable_value(&mut q.kind, t, t.label()).changed() {
                                        dirty = true;
                                    }
                                }
                            });
                            dirty |= widgets::number_box(ui, &p, &mut q.full_score, 68.0, 0.5, Some((0.0, 1000.0))).changed();
                            let mut ra = q.reference_answer.clone().unwrap_or_default();
                            if widgets::text_input(ui, &p, &mut ra, "", 120.0).changed() {
                                q.reference_answer = if ra.is_empty() { None } else { Some(ra) };
                                dirty = true;
                            }
                            let mut acc = q.acceptable_answers.clone().unwrap_or_default().join(";");
                            if widgets::text_input(ui, &p, &mut acc, "", 120.0).changed() {
                                let v: Vec<String> = acc.split([';', '；']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                                q.acceptable_answers = if v.is_empty() { None } else { Some(v) };
                                dirty = true;
                            }
                            let mut partial = q.partial_score.unwrap_or(0.0);
                            if ui.add_enabled(q.kind == QuestionType::Choice, egui::DragValue::new(&mut partial).range(0.0..=q.full_score.max(0.0)).speed(0.5)).changed() {
                                q.partial_score = if partial > 0.0 { Some(partial) } else { None };
                                dirty = true;
                            }
                            let mut sp = q.scoring_points.clone().unwrap_or_default().join("; ");
                            if widgets::text_input(ui, &p, &mut sp, "", 150.0).changed() {
                                let v: Vec<String> = sp.split([';', '；', '\n']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                                q.scoring_points = if v.is_empty() { None } else { Some(v) };
                                dirty = true;
                            }
                            if ui.small_button("删除").clicked() {
                                remove_q = Some(i);
                            }
                        });
                        ui.add_space(2.0);
                    }
                    if let Some(i) = remove_q {
                        archive.exam.questions.remove(i);
                        dirty = true;
                    }
                });
                ui.add_space(4.0);
                if widgets::secondary_button(ui, &p, "＋ 添加评分单元").clicked() {
                    let index = archive.exam.questions.len() as i64 + 1;
                    archive.exam.questions.push(ExamQuestion { question_id: index.to_string(), index, kind: QuestionType::Short, full_score: 10.0, ..Default::default() });
                    dirty = true;
                }
            });
            ui.add_space(12.0);

            // ─────────────────────────── 一、答卷管理
            widgets::section_card(ui, &p, "一、答卷管理", Some(&format!("当前 {} 份答卷", archive.sheets.len())), |ui| {
                let full = ui.available_width();
                let example = exam::format_answer_sheet_example(&archive.exam);
                field(ui, &p, "粘贴导入答卷（CSV / 制表符表格，首行表头，必须含「姓名」「考号」列）", |ui| {
                    widgets::text_area_mono(ui, &p, &mut app.exam.csv_text, &example, 5, full);
                    widgets::sub_label(ui, &p, "题目列的表头写评分单元 id（如 1、13、17-1），未作答留空即可。同一考号重复导入会被跳过，不会覆盖已有成绩。");
                });
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if widgets::secondary_button(ui, &p, "填入示例表头").clicked() {
                        app.exam.csv_text = exam::format_answer_sheet_example(&archive.exam);
                    }
                    let can_import = !app.exam.csv_text.trim().is_empty() && !archive.exam.questions.is_empty();
                    if widgets::primary_button(ui, &p, if archive.sheets.is_empty() { "解析并导入" } else { "解析并导入" }, can_import).clicked() {
                        let out = exam::parse_answer_sheet_csv(&app.exam.csv_text, &archive.exam, &exam::SheetImportOptions::default());
                        for w in &out.warnings {
                            app.log(LogLevel::Warn, w.clone());
                        }
                        for e in &out.errors {
                            app.log(LogLevel::Error, e.clone());
                        }
                        let mut added = 0;
                        let mut skipped = 0;
                        for s in out.sheets {
                            // 同一考号重复导入会被跳过（与原版一致）
                            if archive.sheets.iter().any(|x| x.exam_no == s.exam_no) {
                                skipped += 1;
                            } else {
                                archive.sheets.push(s);
                                added += 1;
                            }
                        }
                        if out.errors.is_empty() {
                            app.exam.msg = Some((true, format!("导入答卷完成：新增 {added} 份，跳过重复考号 {skipped} 份，当前共 {} 份", archive.sheets.len())));
                            dirty = true;
                        } else {
                            app.exam.msg = Some((false, format!("导入有 {} 条错误：{}", out.errors.len(), out.errors.iter().take(3).cloned().collect::<Vec<_>>().join("；"))));
                            if added > 0 {
                                dirty = true;
                            }
                        }
                    }
                });
                ui.add_space(10.0);
                // 手工新增答卷 grid3
                ui.spacing_mut().item_spacing.x = 18.0;
                ui.columns(3, |cols| {
                    field(&mut cols[0], &p, "手工新增答卷 · 姓名", |ui| {
                        let w = ui.available_width();
                        widgets::text_input(ui, &p, &mut app.exam.new_name, "学生姓名", w);
                    });
                    field(&mut cols[1], &p, "考号", |ui| {
                        let w = ui.available_width();
                        widgets::text_input(ui, &p, &mut app.exam.new_exam_no, "如 2024001", w);
                    });
                    field(&mut cols[2], &p, "逐题作答（可选，每行「题号=答案」）", |ui| {
                        let w = ui.available_width();
                        widgets::text_area(ui, &p, &mut app.exam.new_answers, "1=B\n13=AC\n17-1=叶绿体类囊体薄膜", 3, w);
                    });
                });
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let can_add = !app.exam.new_name.trim().is_empty() && !app.exam.new_exam_no.trim().is_empty() && !archive.exam.questions.is_empty();
                    if widgets::secondary_button_enabled(ui, &p, "新增这份答卷", can_add).clicked() {
                        let mut answers: HashMap<String, String> = HashMap::new();
                        for line in app.exam.new_answers.lines() {
                            if let Some((k, v)) = line.split_once('=') {
                                let k = k.trim();
                                if !k.is_empty() {
                                    answers.insert(k.to_string(), v.trim().to_string());
                                }
                            }
                        }
                        let sheet = exam::create_empty_sheet(
                            &archive.exam,
                            &exam::CreateSheetInput { name: app.exam.new_name.trim().to_string(), exam_no: app.exam.new_exam_no.trim().to_string(), answers: Some(answers) },
                            now_ms(),
                        );
                        archive.sheets.push(sheet);
                        app.exam.new_name.clear();
                        app.exam.new_exam_no.clear();
                        app.exam.new_answers.clear();
                        dirty = true;
                    }
                });
                ui.add_space(8.0);
                // 答卷表
                if archive.sheets.is_empty() {
                    widgets::dim_text(ui, &p, "还没有答卷。粘贴导入或手工新增一份学生答卷。");
                } else {
                    let mut del_sheet: Option<usize> = None;
                    TableBuilder::new(ui)
                        .id_salt("exam-sheets-table")
                        .striped(true)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(Column::auto().at_least(90.0))
                        .column(Column::auto().at_least(80.0))
                        .column(Column::auto().at_least(80.0))
                        .column(Column::auto().at_least(70.0))
                        .column(Column::auto().at_least(130.0))
                        .column(Column::auto().at_least(90.0))
                        .column(Column::remainder())
                        .header(22.0, |mut h| {
                            for title in ["姓名", "考号", "已填作答", "来源", "导入时间", "评分状态", "操作"] {
                                h.col(|ui| {
                                    ui.label(theme::strong(title, 11.5, p.text_mid));
                                });
                            }
                        })
                        .body(|mut body| {
                            for (i, s) in archive.sheets.iter().enumerate() {
                                body.row(22.0, |mut row| {
                                    row.col(|ui| {
                                        ui.label(&s.name);
                                    });
                                    row.col(|ui| {
                                        ui.label(egui::RichText::new(&s.exam_no).font(egui::FontId::monospace(11.5)).color(p.text));
                                    });
                                    row.col(|ui| {
                                        let filled = s.answers.values().filter(|v| !v.trim().is_empty()).count();
                                        ui.label(egui::RichText::new(format!("{filled} / {}", archive.exam.questions.len())).font(egui::FontId::monospace(11.5)).color(p.text));
                                    });
                                    row.col(|ui| {
                                        let src = match s.source.as_str() {
                                            "paste" => "粘贴导入",
                                            "image" => "图片识别",
                                            _ => "手工录入",
                                        };
                                        ui.label(src);
                                    });
                                    row.col(|ui| {
                                        ui.label(egui::RichText::new(fmt_time(s.imported_at)).size(11.5).color(p.text_dim));
                                    });
                                    row.col(|ui| {
                                        if let Some(r) = archive.results.iter().find(|r| r.exam_no == s.exam_no) {
                                            let pending = r.details.iter().filter(|d| d.pending.unwrap_or(false)).count();
                                            if pending > 0 {
                                                widgets::badge_kind(ui, &p, widgets::BadgeKind::Amber, &format!("待评 {pending}"));
                                            } else {
                                                widgets::badge_kind(ui, &p, widgets::BadgeKind::Green, "已评完");
                                            }
                                        } else {
                                            widgets::badge_kind(ui, &p, widgets::BadgeKind::Gray, "未判分");
                                        }
                                    });
                                    row.col(|ui| {
                                        if ui.small_button("删除").clicked() {
                                            del_sheet = Some(i);
                                        }
                                    });
                                });
                            }
                        });
                    if let Some(i) = del_sheet {
                        let exam_no = archive.sheets[i].exam_no.clone();
                        archive.sheets.remove(i);
                        archive.results.retain(|r| r.exam_no != exam_no);
                        dirty = true;
                    }
                }
            });
            ui.add_space(12.0);

            // ─────────────────────────── 二、评分处理
            widgets::section_card(ui, &p, "二、评分处理", Some(&format!("已判分 {} / {} 份", archive.results.len(), archive.sheets.len())), |ui| {
                widgets::dim_text(
                    ui,
                    &p,
                    "判分规则：单选题按标准答案本地比对；多选题全对得满分、选对但不全得部分分、有错选得 0 分；未作答记 0 分（不算错）；主观题没有 AI 分时记为待评（不是 0 分）。已人工给分/确认的题目在重算时保持不变（改分记录不会被覆盖）。",
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let can_grade = !archive.sheets.is_empty() && !archive.exam.questions.is_empty();
                    if widgets::primary_button(ui, &p, "重新判分（保留人工改分）", can_grade).clicked() {
                        let mut new_results = Vec::new();
                        let mut pending_n = 0;
                        for sheet in &archive.sheets {
                            let existing = archive.results.iter().find(|r| r.exam_no == sheet.exam_no && r.name == sheet.name);
                            let out = exam::grade_exam_sheet(sheet, &archive.exam, &exam::GradeSheetOptions { ai_grades: None, existing, now: None });
                            pending_n += out.pending.len();
                            new_results.push(out.result);
                        }
                        archive.results = new_results;
                        app.exam.selected_result = None;
                        app.exam.msg = Some((true, format!("判分完成：{} 名学生；主观题待人工给分 {} 题次", archive.results.len(), pending_n)));
                        app.log(LogLevel::Ok, format!("阅卷任务判分：{} 份，待人工给分 {} 题次", archive.results.len(), pending_n));
                        dirty = true;
                    }
                    widgets::dim_text(ui, &p, "客观题本地判分，零网络零 token；本面板不调用 AI，没有 API Key 也能用。");
                });
                ui.add_space(10.0);
                // 待评题次分布
                ui.label(theme::strong("待评题次分布", 12.5, p.text));
                ui.add_space(4.0);
                let mut rows: Vec<(String, QuestionType, f64, usize)> = Vec::new();
                for q in &archive.exam.questions {
                    let count = archive
                        .results
                        .iter()
                        .filter(|r| r.details.iter().any(|d| d.question_id == q.question_id && d.pending.unwrap_or(false)))
                        .count();
                    if count > 0 {
                        rows.push((q.display_label(), q.kind, q.full_score, count));
                    }
                }
                if rows.is_empty() {
                    widgets::dim_text(ui, &p, if archive.results.is_empty() { "尚未判分。" } else { "没有待评题次。" });
                } else {
                    egui::Grid::new("exam-pending-dist").num_columns(4).spacing([28.0, 4.0]).striped(true).show(ui, |ui| {
                        for h in ["题号", "题型", "满分", "待评人数"] {
                            ui.label(theme::strong(h, 11.5, p.text_mid));
                        }
                        ui.end_row();
                        for (label, kind, full, count) in &rows {
                            ui.label(egui::RichText::new(label).font(egui::FontId::monospace(11.5)).color(p.text));
                            ui.label(kind.label());
                            ui.label(egui::RichText::new(format!("{full:.0}")).font(egui::FontId::monospace(11.5)).color(p.text));
                            ui.label(egui::RichText::new(count.to_string()).font(egui::FontId::monospace(11.5)).color(p.text));
                            ui.end_row();
                        }
                    });
                }
            });
            ui.add_space(12.0);

            // ─────────────────────────── 三、成绩记录
            widgets::section_card(ui, &p, "三、成绩记录", Some(&format!("{} 条成绩", archive.results.len())), |ui| {
                if archive.results.is_empty() {
                    widgets::dim_text(ui, &p, "还没有成绩。先导入答卷并点「重新判分」。");
                } else {
                    let ranked = exam::rank_results(&archive.results);
                    let mut click_row: Option<String> = None;
                    TableBuilder::new(ui)
                        .id_salt("exam-rank-table")
                        .striped(true)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(Column::auto().at_least(40.0))
                        .column(Column::auto().at_least(80.0))
                        .column(Column::auto().at_least(80.0))
                        .column(Column::auto().at_least(120.0))
                        .column(Column::auto().at_least(56.0))
                        .column(Column::auto().at_least(60.0))
                        .column(Column::auto().at_least(70.0))
                        .column(Column::remainder())
                        .header(22.0, |mut h| {
                            for title in ["名次", "姓名", "考号", "总分", "待评", "需复核", "状态", "操作"] {
                                h.col(|ui| {
                                    ui.label(theme::strong(title, 11.5, p.text_mid));
                                });
                            }
                        })
                        .body(|mut body| {
                            for rr in &ranked {
                                let r = &rr.result;
                                let key = format!("{}|{}", r.exam_no, r.name);
                                let pending = r.details.iter().filter(|d| d.pending.unwrap_or(false)).count();
                                let review_n = r.details.iter().filter(|d| d.review_requested).count();
                                let selected = app.exam.selected_result.as_deref() == Some(key.as_str());
                                body.row(22.0, |mut row| {
                                    row.col(|ui| {
                                        ui.label(egui::RichText::new(rr.rank.to_string()).font(egui::FontId::monospace(11.5)).color(p.text));
                                    });
                                    row.col(|ui| {
                                        ui.label(&r.name);
                                    });
                                    row.col(|ui| {
                                        ui.label(egui::RichText::new(&r.exam_no).font(egui::FontId::monospace(11.5)).color(p.text));
                                    });
                                    row.col(|ui| {
                                        ui.label(egui::RichText::new(format!("{:.1} / {:.0}", r.total, r.full_total)).font(egui::FontId::monospace(11.5)).color(p.text));
                                        if pending > 0 {
                                            ui.label(egui::RichText::new("（非最终）").size(11.5).color(p.text_dim));
                                        }
                                    });
                                    row.col(|ui| {
                                        if pending > 0 {
                                            widgets::badge_kind(ui, &p, widgets::BadgeKind::Amber, &pending.to_string());
                                        } else {
                                            ui.label(RichText::new("0").size(12.0).color(p.text_dim));
                                        }
                                    });
                                    row.col(|ui| {
                                        ui.label(egui::RichText::new(review_n.to_string()).font(egui::FontId::monospace(11.5)).color(p.text));
                                    });
                                    row.col(|ui| {
                                        if pending > 0 {
                                            ui.label(RichText::new("待评").size(12.0).color(p.text));
                                        } else {
                                            ui.label(RichText::new("已评完").size(12.0).color(p.text));
                                        }
                                    });
                                    row.col(|ui| {
                                        if widgets::secondary_button(ui, &p, if selected { "正在查看" } else { "逐题查看 / 给分" }).clicked() {
                                            click_row = Some(key.clone());
                                        }
                                    });
                                });
                            }
                        });
                    if let Some(k) = click_row {
                        app.exam.selected_result = if app.exam.selected_result.as_deref() == Some(k.as_str()) { None } else { Some(k) };
                    }

                    // 选中学生：逐题查看 / 给分
                    if let Some(sel) = app.exam.selected_result.clone() {
                        if let Some(ri) = archive.results.iter().position(|r| format!("{}|{}", r.exam_no, r.name) == sel) {
                            let r_clone = archive.results[ri].clone();
                            ui.add_space(8.0);
                            widgets::result(ui, &p, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(theme::strong(&format!("{}（{}）逐题查看 / 给分", r_clone.name, r_clone.exam_no), 13.0, p.text));
                                    widgets::badge_default(ui, &p, &format!("{:.1} / {:.0}", r_clone.total, r_clone.full_total));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if widgets::link_button(ui, &p, "收起").clicked() {
                                            app.exam.selected_result = None;
                                        }
                                    });
                                });
                                ui.add_space(4.0);
                                egui::Grid::new("exam-details").num_columns(5).spacing([12.0, 6.0]).striped(true).show(ui, |ui| {
                                    for h in ["题号", "题型", "满分", "当前分 / 评语", "改分"] {
                                        ui.label(theme::strong(h, 11.5, p.text_mid));
                                    }
                                    ui.end_row();
                                    let mut close_after = false;
                                    let mut pending_msg: Option<(bool, String)> = None;
                                    for d in &r_clone.details {
                                        let q_label = archive.exam.questions.iter().find(|q| q.question_id == d.question_id).map(|q| q.display_label()).unwrap_or_else(|| d.question_id.clone());
                                        ui.label(egui::RichText::new(q_label).font(egui::FontId::monospace(11.5)).color(p.text));
                                        ui.label(d.kind.label());
                                        ui.label(egui::RichText::new(format!("{:.1}", d.full_score)).font(egui::FontId::monospace(11.5)).color(p.text));
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            if d.pending.unwrap_or(false) {
                                                widgets::badge_kind(ui, &p, widgets::BadgeKind::Amber, "待评");
                                            } else {
                                                let txt = format!("{:.1}", d.score);
                                                let _ = txt;
                                                ui.label(egui::RichText::new(format!("{:.1}", d.score)).font(egui::FontId::monospace(11.5)).color(p.text));
                                            }
                                            if !d.comment.is_empty() {
                                                ui.add(egui::Label::new(egui::RichText::new(&d.comment).size(11.5).color(p.text_mid)).wrap());
                                            }
                                        });
                                        let key = (sel.clone(), d.question_id.clone());
                                        let mut draft = app.exam.score_drafts.entry(key.clone()).or_insert_with(|| format!("{}", d.score)).clone();
                                        let mut outcome_opt: Option<exam::ManualOutcome> = None;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            ui.add(egui::TextEdit::singleline(&mut draft).desired_width(44.0));
                                            let save = ui.small_button("保存").on_hover_text("保存人工改分").clicked();
                                            let confirm = ui.small_button("确认").on_hover_text("保留当前分数并标记已确认").clicked();
                                            if save || confirm {
                                                outcome_opt = Some(if confirm {
                                                    exam::confirm_detail(&r_clone, &archive.exam, &d.question_id, &exam::ManualScoreOptions::default())
                                                } else {
                                                    match draft.trim().parse::<f64>() {
                                                        Ok(v) => exam::apply_manual_score(&r_clone, &archive.exam, &d.question_id, v, &exam::ManualScoreOptions::default()),
                                                        Err(_) => exam::ManualOutcome::Err { error: format!("'{}' 不是有效数字", draft) },
                                                    }
                                                });
                                            }
                                        });
                                        app.exam.score_drafts.insert(key.clone(), draft);
                                        if let Some(outcome) = outcome_opt {
                                            match outcome {
                                                exam::ManualOutcome::Ok { result, .. } => {
                                                    archive.results[ri] = result;
                                                    app.exam.score_drafts.remove(&key);
                                                    dirty = true;
                                                    pending_msg = Some((true, format!("已更新 {} 的 {} 题", r_clone.name, d.question_id)));
                                                }
                                                exam::ManualOutcome::Err { error } => {
                                                    pending_msg = Some((false, format!("改分失败：{error}")));
                                                    app.log(LogLevel::Warn, format!("改分失败：{error}"));
                                                }
                                            }
                                        }
                                        ui.end_row();
                                    }
                                    if let Some((ok, m)) = pending_msg {
                                        app.exam.msg = Some((ok, m));
                                        close_after = true;
                                    }
                                    let _ = close_after;
                                });
                            });
                        }
                    }
                }
            });
            ui.add_space(12.0);

            // ─────────────────────────── 四、结果查看与导出
            let pending_now: usize = archive.results.iter().map(|r| r.details.iter().filter(|d| d.pending.unwrap_or(false)).count()).sum();
            let badge = if archive.results.is_empty() {
                Some("尚无成绩".to_string())
            } else if pending_now > 0 {
                Some(format!("仍有 {pending_now} 题次待评"))
            } else {
                Some("已全部评完".to_string())
            };
            widgets::section_card(ui, &p, "四、结果查看与导出", badge.as_deref(), |ui| {
                let meta: Vec<QuestionMeta> = archive.exam.questions.iter().map(|q| QuestionMeta { question_id: q.question_id.clone(), kind: q.kind, full_score: q.full_score }).collect();
                let report = (!archive.results.is_empty()).then(|| paper::aggregate(&archive.exam.id, &archive.exam.title, &archive.results, Some(&meta)));
                let st = report.as_ref().map(|r| r.stats.clone());
                ui.spacing_mut().item_spacing.x = 18.0;
                ui.columns(3, |cols| {
                    field(&mut cols[0], &p, "参考人数", |ui| {
                        ui.label(egui::RichText::new(st.as_ref().map(|s| s.count.to_string()).unwrap_or_else(|| "—".into())).font(egui::FontId::monospace(17.0)).color(p.text));
                    });
                    field(&mut cols[1], &p, "平均分（含待评题按 0 分占位，仅供参考）", |ui| {
                        ui.label(egui::RichText::new(st.as_ref().and_then(|s| s.average).map(|v| format!("{v:.2}")).unwrap_or_else(|| "—".into())).font(egui::FontId::monospace(17.0)).color(p.text));
                    });
                    field(&mut cols[2], &p, "最高分 / 最低分", |ui| {
                        let txt = st.as_ref().map(|s| format!("{} / {}", s.max.map(|v| v.to_string()).unwrap_or_else(|| "—".into()), s.min.map(|v| v.to_string()).unwrap_or_else(|| "—".into()))).unwrap_or_else(|| "—".into());
                        ui.label(egui::RichText::new(txt).font(egui::FontId::monospace(17.0)).color(p.text));
                    });
                });
                if pending_now > 0 {
                    widgets::warn_line(ui, &p, &["当前统计含未完成的答卷：待评题在总分里按占位 0 分计。请先在「成绩记录」给待评题打分后再把统计结果作为最终依据。".to_string()]);
                }
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new("导出目录").size(12.0).color(p.text_mid));
                    let mut dir = app.db.settings.general.export_dir.clone();
                    if widgets::text_input(ui, &p, &mut dir, "留空则导出到 <数据目录>/exports", 280.0).changed() {
                        app.db.settings.general.export_dir = dir;
                        app.persist();
                    }
                    if widgets::secondary_button(ui, &p, "选择目录").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            app.db.settings.general.export_dir = d.display().to_string();
                            app.persist();
                        }
                    }
                    let has_results = !archive.results.is_empty();
                    if widgets::primary_button(ui, &p, "导出 Excel", has_results).clicked() {
                        export_exam(app, &archive, true);
                    }
                    if widgets::secondary_button_enabled(ui, &p, "导出 Markdown", has_results).clicked() {
                        export_exam(app, &archive, false);
                    }
                });
                widgets::dim_text(
                    ui,
                    &p,
                    "导出文件按任务名命名（<任务名>-成绩明细.xlsx / <任务名>-阅卷报告.md）；待评题在导出文件中显示为「待评」，不会写成 0 分。",
                );
                if let Some(st) = &st {
                    if !st.by_type.is_empty() {
                        ui.add_space(8.0);
                        TableBuilder::new(ui)
                            .id_salt("exam-bytype-table")
                            .striped(true)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(Column::auto().at_least(90.0))
                            .column(Column::auto().at_least(90.0))
                            .column(Column::auto().at_least(120.0))
                            .column(Column::remainder())
                            .header(22.0, |mut h| {
                                for title in ["题型", "题次数", "平均得分率", "需复核率"] {
                                    h.col(|ui| {
                                        ui.label(theme::strong(title, 11.5, p.text_mid));
                                    });
                                }
                            })
                            .body(|mut body| {
                                for t in &st.by_type {
                                    body.row(20.0, |mut row| {
                                        row.col(|ui| {
                                            ui.label(t.kind.label());
                                        });
                                        row.col(|ui| {
                                            ui.label(egui::RichText::new(t.count.to_string()).font(egui::FontId::monospace(11.5)).color(p.text));
                                        });
                                        row.col(|ui| {
                                            ui.label(egui::RichText::new(t.avg_score_rate.map(|v| format!("{:.1}%", v * 100.0)).unwrap_or_else(|| "—".into())).font(egui::FontId::monospace(11.5)).color(p.text));
                                        });
                                        row.col(|ui| {
                                            ui.label(egui::RichText::new(format!("{:.1}%", t.review_rate * 100.0)).font(egui::FontId::monospace(11.5)).color(p.text));
                                        });
                                    });
                                }
                            });
                    }
                }
            });

            // 回写编辑中的档案（防止切换面板丢输入）
            if dirty {
                archive.exam.updated_at = now_ms();
                archive.updated_at = now_ms();
            }
            app.exam.editing = Some(archive);
        });
        ui.add_space(8.0);
    });
}

#[test]
fn unused_sample_is_hidden_without_affecting_saved_work() {
    let mut archive = make_new_archive();
    archive.exam.questions.push(ExamQuestion {
        question_id: "1".into(), index: 1, kind: QuestionType::Short, full_score: 10., ..Default::default()
    });
    sync_full_score(&mut archive);
    let mut db = PersistedDb::default();
    db.exams.insert(archive.exam.id.clone(), archive.clone());
    let id = "bio-2024-yongzhou-2nd-mock".to_string();
    archive.exam.id = id.clone();
    db.exams.insert(id.clone(), archive.clone());
    let mut state = ExamState::default();
    state.refresh_from(&db);
    assert_eq!(state.summaries.len(), 1);
    assert_ne!(state.summaries[0].id, id);
    assert_eq!(db.exams.len(), 2);
    db.exams.get_mut(&id).unwrap().updated_at += 1;
    state.refresh_from(&db);
    assert_eq!(state.summaries.len(), 2);
    archive.sheets.push(AnswerSheet { id: "s1".into(), exam_id: id.clone(), ..Default::default() });
    assert!(!is_unused_sample(&archive));
    archive.sheets.clear();
    archive.results.push(StudentResult::default());
    assert!(!is_unused_sample(&archive));
}
