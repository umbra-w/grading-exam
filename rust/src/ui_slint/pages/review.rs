//! 复核队列页。

use super::super::{fmt_num, generated, notice, SharedState, AppWin};
use crate::core::review;
use crate::model::*;
use crate::ui::panels::review as logic;
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global, ModelRc, VecModel};

fn page(ui: &AppWin) -> generated::ReviewPage<'_> {
    generated::ReviewPage::get(ui)
}

fn status_label(s: ReviewStatus) -> (&'static str, &'static str) {
    match s {
        ReviewStatus::Pending => ("待复核", "amber"),
        ReviewStatus::Corrected => ("已修正", "blue"),
        ReviewStatus::Confirmed => ("已确认无误", "green"),
        ReviewStatus::Excluded => ("已排除", "gray"),
    }
}

fn to_ui_item(item: &ReviewItem) -> generated::ReviewItem {
    let (status, kind) = status_label(item.status);
    let q = item.question_no.trim();
    let title = if q.is_empty() { "未命名题目".to_string() } else if q.starts_with('第') { q.to_string() } else { format!("第{q}题") };
    let changed = (item.effective.score - item.original.score).abs() > 1e-9;
    let score_text = if changed {
        format!(
            "模型分 {} / {} · 当前分 {} · 置信度 {:.2}",
            fmt_num(item.original.score),
            fmt_num(item.full_score),
            fmt_num(item.effective.score),
            item.original.confidence
        )
    } else {
        format!("模型分 {} / {} · 置信度 {:.2}", fmt_num(item.original.score), fmt_num(item.full_score), item.original.confidence)
    };
    generated::ReviewItem {
        id: item.id.clone().into(),
        title: title.into(),
        subject: item.subject.trim().to_string().into(),
        status: status.into(),
        status_kind: kind.into(),
        reasons: item.reasons.iter().map(|r| review::reason_text(*r)).collect::<Vec<_>>().join(" · ").into(),
        score_text: score_text.into(),
        comment: item.original.comment.trim().to_string().into(),
        open: false,
    }
}

fn refresh(ui: &AppWin, app: &GradingApp) {
    let stats = review::queue_stats(&app.db.review_queue);
    let rate = stats.correction_rate.map(|r| format!("{:.0}%", r * 100.0)).unwrap_or_else(|| "—".into());
    page(ui).set_review_summary(
        format!("共 {} 条：待复核 {} · 已修正 {} · 已确认 {} · 已排除 {} · 修正率 {}", stats.total, stats.pending, stats.corrected, stats.confirmed, stats.excluded, rate).into(),
    );
    let rows: Vec<generated::ReviewItem> = review::sort_queue(&app.db.review_queue).iter().map(to_ui_item).collect();
    page(ui).set_review_items(ModelRc::new(VecModel::from(rows)));
}

/// 把当前展开条目的评分点填进页面属性，供展开区逐个翻转。
fn fill_points(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let id = generated::ReviewDraft::get(ui).get_open_id().to_string();
    let Some(item) = app.db.review_queue.iter().find(|x| x.id == id) else { return };
    p.set_hit_title(format!("已命中评分点（{}），点一下改为未命中", item.effective.hit_points.len()).into());
    p.set_hit_points(ModelRc::new(VecModel::from(item.effective.hit_points.iter().map(|x| x.as_str().into()).collect::<Vec<slint::SharedString>>())));
    p.set_missed_title(format!("未命中评分点（{}），点一下改为命中", item.effective.missed_points.len()).into());
    p.set_missed_points(ModelRc::new(VecModel::from(item.effective.missed_points.iter().map(|x| x.as_str().into()).collect::<Vec<slint::SharedString>>())));
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    page(ui).on_review_toggle({
        let weak = ui.as_weak();
        let state = state.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let id = id.to_string();
            let mut app = state.borrow_mut();
            let draft = generated::ReviewDraft::get(&ui);
            let opening = draft.get_open_id().as_str() != id.as_str();
            if opening {
                // 展开时把该条目的当前分数与备注带进草稿。
                let item = app.db.review_queue.iter().find(|x| x.id == id);
                let (score, note) = item.map(|x| (fmt_num(x.effective.score), x.note.clone().unwrap_or_default())).unwrap_or_default();
                let by = app.review.drafts.entry(id.clone()).or_default().by.clone();
                draft.set_score(score.into());
                draft.set_note(note.into());
                draft.set_by(by.into());
                draft.set_open_id(id.into());
                fill_points(&ui, &app);
            } else {
                draft.set_open_id("".into());
            }
        }
    });

    page(ui).on_review_toggle_point({
        let weak = ui.as_weak();
        let state = state.clone();
        move |point, to_hit| {
            let Some(ui) = weak.upgrade() else { return };
            let id = generated::ReviewDraft::get(&ui).get_open_id().to_string();
            let g = generated::ReviewDraft::get(&ui);
            let mut app = state.borrow_mut();
            let mut draft = app.review.drafts.entry(id.clone()).or_default().clone();
            draft.by = g.get_by().to_string();
            draft.note = g.get_note().to_string();
            app.review.drafts.insert(id.clone(), draft);
            logic::apply_action(&mut app, logic::Action::Toggle(id, point.to_string(), to_hit));
            fill_points(&ui, &app);
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_review_act({
        let weak = ui.as_weak();
        let state = state.clone();
        move |op, id| {
            let Some(ui) = weak.upgrade() else { return };
            let id = id.to_string();
            let mut app = state.borrow_mut();
            let g = generated::ReviewDraft::get(&ui);
            let mut draft = app.review.drafts.entry(id.clone()).or_default().clone();
            draft.score = g.get_score().to_string();
            draft.by = g.get_by().to_string();
            draft.note = g.get_note().to_string();
            app.review.drafts.insert(id.clone(), draft);
            let action = match op.as_str() {
                "confirm" => logic::Action::Confirm(id.clone()),
                "exclude" => logic::Action::Exclude(id.clone()),
                "remove" => logic::Action::Remove(id.clone()),
                _ => logic::Action::Save(id.clone()),
            };
            logic::apply_action(&mut app, action);
            let warning = app.review.warnings.get(&id).and_then(|v| v.first().cloned());
            drop(app);
            if let Some(w) = warning {
                notice(&ui, w, true);
            }
            g.set_open_id("".into());
            refresh(&ui, &state.borrow());
        }
    });
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    refresh(ui, app);
}

pub fn tick(_ui: &AppWin, _app: &mut GradingApp) {}
