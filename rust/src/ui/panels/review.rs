//! 复核队列：结构对齐 Electron 版 `ReviewPanel.tsx`（汇总卡 + 每条一张卡片、行内徽章、「处理」展开）。

use crate::core::review;
use crate::model::*;
use crate::ui::theme;
use crate::ui::widgets::{self, BadgeKind};
use crate::ui::GradingApp;
use eframe::egui;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub struct Draft {
    pub score: String,
    pub note: String,
    pub by: String,
}

#[derive(Default)]
pub struct ReviewState {
    pub open_id: Option<String>,
    pub drafts: HashMap<String, Draft>,
    pub warnings: HashMap<String, Vec<String>>,
    pub last_refreshed: i64,
}

impl ReviewState {
    pub fn refresh_from(&mut self, _db: &PersistedDb) {
        self.last_refreshed = now_ms();
    }
}

pub fn poll(_app: &mut GradingApp) {}

pub(crate) enum Action {
    Save(String),
    Toggle(String, String, bool),
    Confirm(String),
    Exclude(String),
    Remove(String),
    ToggleOpen(String),
}

fn status_label(s: ReviewStatus) -> &'static str {
    match s {
        ReviewStatus::Pending => "待复核",
        ReviewStatus::Corrected => "已修正",
        ReviewStatus::Confirmed => "已确认无误",
        ReviewStatus::Excluded => "已排除",
    }
}

fn fmt_time(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%Y/%m/%d, %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn fmt_num(v: f64) -> String {
    if (v.fract()).abs() < 1e-9 {
        format!("{:.0}", v)
    } else {
        v.to_string()
    }
}

fn reason_badge_kind(r: ReviewReason) -> BadgeKind {
    match r {
        ReviewReason::ModelRequested => BadgeKind::Blue,
        ReviewReason::ExtremeScore => BadgeKind::Slate,
        _ => BadgeKind::Amber,
    }
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    let stats = review::queue_stats(&app.db.review_queue);
    let pending = stats.pending;

    // 顶部汇总卡
    widgets::card(ui, &p, |ui| {
        widgets::card_title(ui, &p, "复核队列");
        widgets::hint(
            ui,
            &p,
            &format!(
                "低置信度、有输出警示、多次运行不一致的评分会进入这里。队列里的分数已经存在，但尚未经过人工确认。共 {} 条，待复核 {} 条。",
                stats.total, pending
            ),
        );
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            widgets::badge_kind(ui, &p, if pending > 0 { BadgeKind::Blue } else { BadgeKind::Default }, &format!("待复核 {pending}"));
            widgets::badge_default(ui, &p, &format!("已修正 {}", stats.corrected));
            widgets::badge_default(ui, &p, &format!("已确认 {}", stats.confirmed));
            widgets::badge_default(ui, &p, &format!("已排除 {}", stats.excluded));
            widgets::badge_slate(ui, &p, &format!("修正率 {}", stats.correction_rate.map(|r| format!("{:.0}%", r * 100.0)).unwrap_or_else(|| "—".into())));
            if stats.net_score_delta.abs() > 1e-9 {
                widgets::badge_slate(ui, &p, &format!("净变化 {:+.1}", stats.net_score_delta));
            }
        });
        ui.add_space(8.0);
        if widgets::secondary_button(ui, &p, "刷新队列").clicked() {
            app.review.refresh_from(&app.db);
        }
    });
    ui.add_space(16.0);

    if app.db.review_queue.is_empty() {
        widgets::card(ui, &p, |ui| {
            widgets::empty_state(
                ui,
                &p,
                Some("☑"),
                "队列里还没有待复核的评分",
                "AI 评分低于置信度阈值、带输出告警、多次评分分歧或图片质量差时会自动入队（见「智能阅卷」「浏览器阅卷」）。",
                None,
            );
        });
        return;
    }

    let sorted = review::sort_queue(&app.db.review_queue);
    let mut actions: Vec<Action> = Vec::new();
    for item in &sorted {
        let open = app.review.open_id.as_deref() == Some(item.id.as_str());
        let mut draft = app.review.drafts.get(&item.id).cloned().unwrap_or_else(|| Draft {
            score: fmt_num(item.effective.score),
            note: item.note.clone().unwrap_or_default(),
            by: String::new(),
        });
        let mut draft_changed = false;
        let warns = app.review.warnings.get(&item.id).cloned().unwrap_or_default();

        widgets::card(ui, &p, |ui| {
            // 标题行：第 N 题 · 学科 · 状态 · 处理
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let q = item.question_no.trim();
                let q_label = if q.starts_with('第') || q.is_empty() { q.to_string() } else { format!("第{q}题") };
                ui.label(theme::strong(if q_label.is_empty() { "未命名题目" } else { &q_label }, 14.0, p.text));
                if !item.subject.trim().is_empty() {
                    widgets::badge_slate(ui, &p, item.subject.trim());
                }
                let kind = match item.status {
                    ReviewStatus::Pending => BadgeKind::Amber,
                    _ => BadgeKind::Blue,
                };
                widgets::badge_kind(ui, &p, kind, status_label(item.status));
                ui.add_space((ui.available_width() - 46.0).max(0.0));
                if widgets::link_button(ui, &p, if open { "收起" } else { "处理" }).clicked() {
                    actions.push(Action::ToggleOpen(item.id.clone()));
                }
            });
            ui.add_space(4.0);
            // 入队原因徽章
            if !item.reasons.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for r in &item.reasons {
                        widgets::badge_kind(ui, &p, reason_badge_kind(*r), review::reason_text(*r));
                    }
                });
                ui.add_space(3.0);
            }
            // 分数与置信度
            let mut meta = format!(
                "模型分 {} / {} · 模型置信度 {:.2} · 入队 {}",
                fmt_num(item.original.score),
                fmt_num(item.full_score),
                item.original.confidence,
                fmt_time(item.created_at)
            );
            if (item.effective.score - item.original.score).abs() > 1e-9 {
                meta = format!(
                    "模型分 {} / {} · 当前分 {} · 模型置信度 {:.2} · 入队 {}",
                    fmt_num(item.original.score),
                    fmt_num(item.full_score),
                    fmt_num(item.effective.score),
                    item.original.confidence,
                    fmt_time(item.created_at)
                );
            }
            widgets::hint(ui, &p, &meta);
            let comment = if item.original.comment.trim().is_empty() { item.effective.comment.trim() } else { item.original.comment.trim() };
            if !comment.is_empty() {
                widgets::hint(ui, &p, &format!("模型评语：{comment}"));
            }

            if open {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
                // 评分点：点一下翻转
                widgets::field_label(ui, &p, &format!("已命中评分点（{}）— 点一下改为未命中", item.effective.hit_points.len()));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if item.effective.hit_points.is_empty() {
                        widgets::dim_text(ui, &p, "（无）");
                    }
                    for point in &item.effective.hit_points {
                        if widgets::pick_button(ui, &p, &format!("✓ {point}"), false, false, true).on_hover_text("改为未命中").clicked() {
                            actions.push(Action::Toggle(item.id.clone(), point.clone(), false));
                        }
                    }
                });
                ui.add_space(4.0);
                widgets::field_label(ui, &p, &format!("未命中评分点（{}）— 点一下改为命中", item.effective.missed_points.len()));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if item.effective.missed_points.is_empty() {
                        widgets::dim_text(ui, &p, "（无）");
                    }
                    for point in &item.effective.missed_points {
                        if widgets::secondary_button(ui, &p, &format!("✗ {point}")).on_hover_text("改为命中").clicked() {
                            actions.push(Action::Toggle(item.id.clone(), point.clone(), true));
                        }
                    }
                });
                ui.add_space(8.0);
                let full = ui.available_width();
                ui.spacing_mut().item_spacing.x = 18.0;
                ui.columns(2, |cols| {
                    cols[0].vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 5.0;
                        widgets::field_label(ui, &p, "修正后分数");
                        let w = ui.available_width();
                        draft_changed |= widgets::text_input(ui, &p, &mut draft.score, "", w.min(160.0)).changed();
                    });
                    cols[1].vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 5.0;
                        widgets::field_label(ui, &p, "复核人（选填）");
                        let w = ui.available_width();
                        draft_changed |= widgets::text_input(ui, &p, &mut draft.by, "姓名或工号", w).changed();
                    });
                });
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    widgets::field_label(ui, &p, "修正理由（选填，但建议填写）");
                    draft_changed |= widgets::text_input(ui, &p, &mut draft.note, "例如：单位换算正确，应给分", full).changed();
                });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if widgets::primary_button(ui, &p, "保存修正", true).clicked() {
                        actions.push(Action::Save(item.id.clone()));
                    }
                    if widgets::secondary_button(ui, &p, "确认模型没错").clicked() {
                        actions.push(Action::Confirm(item.id.clone()));
                    }
                    if widgets::secondary_button(ui, &p, "排除（不参与统计）").clicked() {
                        actions.push(Action::Exclude(item.id.clone()));
                    }
                    if widgets::danger_button(ui, &p, "移除", true).clicked() {
                        actions.push(Action::Remove(item.id.clone()));
                    }
                });
                ui.add_space(6.0);
                for w in &warns {
                    widgets::warn_line(ui, &p, std::slice::from_ref(w));
                }
                if !item.history.is_empty() {
                    ui.label(theme::strong(&format!("处理历史（{} 次）", item.history.len()), 12.0, p.text_mid));
                    for h in &item.history {
                        let marked = if h.marked_hit.is_empty() && h.marked_missed.is_empty() {
                            String::new()
                        } else {
                            format!("；改判命中 {:?}，改判未命中 {:?}", h.marked_hit, h.marked_missed)
                        };
                        widgets::hint(
                            ui,
                            &p,
                            &format!(
                                "{} {} → {}{} {}",
                                fmt_time(h.at),
                                fmt_num(h.from_score),
                                fmt_num(h.to_score),
                                marked,
                                if h.note.is_empty() { String::new() } else { format!("（{}）", h.note) }
                            ),
                        );
                    }
                }
            }
        });
        ui.add_space(16.0);
        if draft_changed {
            app.review.drafts.insert(item.id.clone(), draft);
        }
    }

    for action in actions {
        apply_action(app, action);
    }
}

pub(crate) fn apply_action(app: &mut GradingApp, action: Action) {
    let is_confirm = matches!(&action, Action::Confirm(_));
    match action {
        Action::ToggleOpen(id) => {
            app.review.open_id = if app.review.open_id.as_deref() == Some(id.as_str()) { None } else { Some(id) };
        }
        Action::Save(id) => {
            let draft = app.review.drafts.get(&id).cloned().unwrap_or_default();
            let score = match draft.score.trim().parse::<f64>() {
                Ok(v) if v.is_finite() => v,
                _ => {
                    app.log(LogLevel::Warn, format!("改分失败：'{}' 不是有效数字", draft.score));
                    return;
                }
            };
            if let Some(item) = app.db.review_queue.iter_mut().find(|x| x.id == id) {
                let input = review::CorrectionInput {
                    score: Some(score),
                    mark_hit: vec![],
                    mark_missed: vec![],
                    point_scores: None,
                    note: if draft.note.trim().is_empty() { None } else { Some(draft.note.clone()) },
                    by: if draft.by.trim().is_empty() { None } else { Some(draft.by.clone()) },
                    now: None,
                };
                let outcome = review::apply_manual_correction(item, &input);
                let warnings = outcome.warnings.clone();
                *item = outcome.item;
                app.review.warnings.insert(id.clone(), warnings.clone());
                for w in &warnings {
                    app.log(LogLevel::Warn, w.clone());
                }
                app.log(LogLevel::Ok, format!("复核改分：{id} → {score}"));
                app.persist();
            }
        }
        Action::Toggle(id, point, to_hit) => {
            let draft = app.review.drafts.get(&id).cloned().unwrap_or_default();
            if let Some(item) = app.db.review_queue.iter_mut().find(|x| x.id == id) {
                let input = review::CorrectionInput {
                    score: None,
                    mark_hit: if to_hit { vec![point.clone()] } else { vec![] },
                    mark_missed: if to_hit { vec![] } else { vec![point.clone()] },
                    point_scores: None,
                    note: if draft.note.trim().is_empty() { None } else { Some(draft.note.clone()) },
                    by: if draft.by.trim().is_empty() { None } else { Some(draft.by.clone()) },
                    now: None,
                };
                let outcome = review::apply_manual_correction(item, &input);
                let warnings = outcome.warnings.clone();
                *item = outcome.item;
                app.review.warnings.insert(id.clone(), warnings.clone());
                for w in &warnings {
                    app.log(LogLevel::Warn, w.clone());
                }
                app.log(LogLevel::Ok, format!("复核改判评分点：{id} · {point} → {}", if to_hit { "命中" } else { "未命中" }));
                app.persist();
            }
        }
        Action::Confirm(id) | Action::Exclude(id) => {
            let status = if is_confirm { ReviewStatus::Confirmed } else { ReviewStatus::Excluded };
            let draft = app.review.drafts.get(&id).cloned().unwrap_or_default();
            if let Some(item) = app.db.review_queue.iter_mut().find(|x| x.id == id) {
                match review::apply_manual_verdict(
                    item,
                    status,
                    if draft.note.trim().is_empty() { None } else { Some(&draft.note) },
                    if draft.by.trim().is_empty() { None } else { Some(&draft.by) },
                ) {
                    Ok(_) => {
                        app.log(LogLevel::Ok, format!("复核标记：{id} → {}", status_label(status)));
                        app.persist();
                    }
                    Err(e) => {
                        app.log(LogLevel::Warn, format!("复核标记失败：{e}"));
                    }
                }
            }
        }
        Action::Remove(id) => {
            app.db.review_queue.retain(|x| x.id != id);
            app.review.drafts.remove(&id);
            app.review.warnings.remove(&id);
            if app.review.open_id.as_deref() == Some(id.as_str()) {
                app.review.open_id = None;
            }
            app.log(LogLevel::Info, format!("已从复核队列移除：{id}"));
            app.persist();
        }
    }
}
