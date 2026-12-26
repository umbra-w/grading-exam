//! 阅卷任务 页。
//!
//! 业务逻辑全部走 `core::exam` / `core::paper`，落盘与导出复用 egui 版面板里的
//! `save_archive` / `export_exam` / `make_new_archive` / `sync_full_score`；这里只做两件事：
//! 把 `app.exam` 排成表格，把按钮点击翻译成对 `app.exam.editing` 的修改。
//! 本地判分后，教师可手动给分或发起待评主观题批改。

use super::super::{fmt_datetime, fmt_num, generated, notice, SharedState, AppWin};
use crate::core::{exam, paper};
use crate::model::*;
use crate::services::store;
use crate::ui::panels::exam::{export_exam, make_new_archive, save_archive, sync_full_score};
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

thread_local! {
    /// 自上次打开 / 保存以来，编辑中的档案是否被改过（决定是否显示「有未保存的修改」）。
    static DIRTY: Cell<bool> = const { Cell::new(false) };
    /// 上一拍是否停留在本页：用来在离开页面的那一拍发出「未保存」提示。
    static ON_PAGE: Cell<bool> = const { Cell::new(false) };
    /// 有未保存的修改时，打开或新建另一个任务要再点一次才生效；这里记下等待确认的目标
    ///（`new` 或任务 id），避免一次误点丢掉没保存的答卷与改分。
    static SWITCH_ARM: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn page(ui: &AppWin) -> generated::ExamPage<'_> {
    generated::ExamPage::get(ui)
}

/* ------------------------------------------------------------ 小工具 */

/// 一条成绩在页面里的唯一标识（与 egui 版 `selected_result` 的键一致）。
fn result_key(r: &StudentResult) -> String {
    format!("{}|{}", r.exam_no, r.name)
}

fn pending_of(r: &StudentResult) -> usize {
    r.details.iter().filter(|d| d.pending.unwrap_or(false)).count()
}

/// 把「a;b；c」这样的列表拆开：空项丢弃，全空返回 None（与数据模型里「没填 = None」一致）。
fn split_list(text: &str) -> Option<Vec<String>> {
    let list: Vec<String> = text.split([';', '；', '\n']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    (!list.is_empty()).then_some(list)
}

fn non_empty(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn parse_score(raw: &str, what: &str) -> Result<f64, String> {
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("{what}填的不是数字：{raw:?}"))
}

/// 题型下拉框的顺序与 exam.slint 里 `Select.options` 一致。
fn kind_index(k: QuestionType) -> i32 {
    match k {
        QuestionType::Choice => 0,
        QuestionType::Fill => 1,
        QuestionType::Judge => 2,
        QuestionType::Short => 3,
        QuestionType::Calc => 4,
        QuestionType::Essay => 5,
    }
}

fn kind_at(i: i32) -> QuestionType {
    match i {
        0 => QuestionType::Choice,
        1 => QuestionType::Fill,
        2 => QuestionType::Judge,
        4 => QuestionType::Calc,
        5 => QuestionType::Essay,
        _ => QuestionType::Short,
    }
}

/// 记一条失败结果：写进顶部消息条与日志，不改动数据。
fn fail(ui: &AppWin, app: &mut GradingApp, text: String) {
    app.log(LogLevel::Warn, text.clone());
    app.exam.msg = Some((false, text));
    sync_msg(ui, app);
}

fn sync_msg(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    match &app.exam.msg {
        Some((ok, m)) => {
            p.set_msg(m.clone().into());
            p.set_msg_error(!*ok);
        }
        None => p.set_msg("".into()),
    }
}

/// 改了编辑中的档案：刷新时间戳并记为「未保存」。
fn touch(archive: &mut ExamArchive) {
    let now = now_ms().max(archive.updated_at.saturating_add(1));
    archive.exam.updated_at = now;
    archive.updated_at = now;
    DIRTY.with(|d| d.set(true));
}

/// 把页面上的文本输入写回 `app.exam`（任务名、学科、CSV 框、手工新增答卷的三个框），
/// 并让卷面总分等于各评分单元满分之和。任何一个按钮被按下、以及离开本页时都会调用。
fn pull_form(ui: &AppWin, app: &mut GradingApp) {
    let p = page(ui);
    let title = p.get_e_title().trim().to_string();
    let subject = p.get_e_subject().trim().to_string();
    app.exam.csv_text = p.get_csv_text().to_string();
    app.exam.new_name = p.get_new_name().to_string();
    app.exam.new_exam_no = p.get_new_exam_no().to_string();
    app.exam.new_answers = p.get_new_answers().to_string();
    if let Some(a) = app.exam.editing.as_mut() {
        if a.exam.title != title || a.exam.subject != subject {
            touch(a);
        }
        a.exam.title = title;
        a.exam.subject = subject;
        sync_full_score(a);
    }
}

/// 反过来把 `app.exam` 里的输入态填进页面的输入框。只在进入页面、打开 / 新建任务时调用，
/// 不在刷新列表时调用，否则会打断正在输入的内容。
fn fill_form(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let (title, subject) = app.exam.editing.as_ref().map(|a| (a.exam.title.clone(), a.exam.subject.clone())).unwrap_or_default();
    p.set_e_title(title.into());
    p.set_e_subject(subject.into());
    p.set_csv_text(app.exam.csv_text.clone().into());
    p.set_new_name(app.exam.new_name.clone().into());
    p.set_new_exam_no(app.exam.new_exam_no.clone().into());
    p.set_new_answers(app.exam.new_answers.clone().into());
    p.set_score_draft("".into());
    p.set_edit_q(-1);
    p.set_draft_q(-1);
    p.set_del_arm("".into());
    p.set_sheet_arm(-1);
}

/// 把一个评分单元的当前值装进行内编辑区的草稿输入框。
fn fill_question_draft(ui: &AppWin, index: usize, q: &ExamQuestion) {
    let p = page(ui);
    p.set_edit_q(index as i32);
    p.set_q_id(q.question_id.clone().into());
    p.set_q_label(q.label.clone().unwrap_or_default().into());
    p.set_q_kind(kind_index(q.kind));
    p.set_q_full(fmt_num(q.full_score).into());
    p.set_q_ref(q.reference_answer.clone().unwrap_or_default().into());
    p.set_q_acc(q.acceptable_answers.clone().unwrap_or_default().join(";").into());
    p.set_q_partial(q.partial_score.filter(|v| *v > 0.0).map(fmt_num).unwrap_or_default().into());
    p.set_q_points(q.scoring_points.clone().unwrap_or_default().join("; ").into());
}

/// 逐题表第 `index` 行对应的成绩下标与题号。
fn locate_detail(app: &GradingApp, index: i32) -> Option<(usize, String)> {
    let selected = app.exam.selected_result.as_ref()?;
    let a = app.exam.editing.as_ref()?;
    let ri = a.results.iter().position(|r| result_key(r) == *selected)?;
    let d = a.results[ri].details.get(usize::try_from(index).ok()?)?;
    Some((ri, d.question_id.clone()))
}

/// 改分输入框上方的说明：草稿正在给哪道题、能填的范围。
fn sync_draft_label(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let index = p.get_draft_q();
    // index < 0 表示没有正在改分的题目；不能让它落到第 0 行上，否则提示会指向第 1 题。
    if index >= 0 {
        if let Some((ri, qid)) = locate_detail(app, index) {
            let a = app.exam.editing.as_ref().expect("locate_detail 已确认存在编辑中的任务");
            let r = &a.results[ri];
            let q = a.exam.questions.iter().find(|q| q.question_id == qid);
            let label = q.map(|q| q.display_label()).unwrap_or_else(|| qid.clone());
            let full = q.map(|q| q.full_score).unwrap_or(r.details[index as usize].full_score);
            p.set_draft_label(format!("给 {label} 题的分数（0 ~ {}）", fmt_num(full)).into());
            p.set_draft_hint(format!("正在给 {}（{}）的 {label} 题改分；改好后点该行的「保存改分」。", r.name, r.exam_no).into());
            return;
        }
    }
    p.set_draft_label("分数草稿".into());
    p.set_draft_hint("还没有选择题目：先点下表某题的「改分」或「给分」，当前分数会带到这里。".into());
}

/* ------------------------------------------------------------ 填充页面 */

/// 把 `app.exam` 重新排成各张表。只写只读属性，不碰输入框。
fn refresh(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    sync_msg(ui, app);

    let dirty = DIRTY.get();
    p.set_dirty(dirty);

    // ── 任务列表
    let open_id = app.exam.editing.as_ref().map(|a| a.exam.id.as_str());
    let exams: Vec<generated::ExamTaskRow> = app.exam.summaries.iter().map(|s| generated::ExamTaskRow {
        id: s.id.clone().into(),
        title: s.title.clone().into(),
        subject: non_empty(&s.subject).unwrap_or_else(|| "—".into()).into(),
        question_count: s.question_count.to_string().into(),
        full_score: fmt_num(s.full_score).into(),
        sheet_count: s.sheet_count.to_string().into(),
        graded_count: s.result_count.to_string().into(),
        pending: if s.pending_count > 0 { s.pending_count.to_string().into() } else { "".into() },
        updated: fmt_datetime(s.updated_at).into(),
        open: open_id == Some(s.id.as_str()),
    }).collect();
    p.set_exams(ModelRc::new(VecModel::from(exams)));

    let Some(a) = &app.exam.editing else {
        p.set_has_open(false);
        p.set_dirty_title("".into());
        return;
    };
    p.set_has_open(true);
    p.set_has_ai_scores(
        a.results
            .iter()
            .flat_map(|r| &r.details)
            .any(|d| d.local == Some(false) && d.pending != Some(true) && d.adjustments.as_ref().is_none_or(Vec::is_empty)),
    );
    if dirty {
        p.set_dirty_title(a.exam.title.trim().to_string().into());
    }

    // ── 试卷定义
    let objective_n = a.exam.questions.iter().filter(|q| exam::is_objective_type(q.kind)).count();
    let subjective_n = a.exam.questions.len().saturating_sub(objective_n);
    let pending_total: usize = a.results.iter().map(pending_of).sum();
    let mut summary = format!("{} 个评分单元（客观 {objective_n} / 主观 {subjective_n}）· 满分 {}", a.exam.questions.len(), fmt_num(a.exam.full_score));
    if pending_total > 0 {
        summary.push_str(&format!(" · 待评 {pending_total} 题次"));
    }
    p.set_open_summary(summary.into());

    let questions: Vec<generated::ExamUnitRow> = a.exam.questions.iter().map(|q| generated::ExamUnitRow {
        id: q.question_id.clone().into(),
        label: q.label.clone().unwrap_or_default().into(),
        kind: q.kind.label().into(),
        full_score: fmt_num(q.full_score).into(),
        reference: q.reference_answer.clone().unwrap_or_default().into(),
        acceptable: q.acceptable_answers.clone().unwrap_or_default().join(";").into(),
        partial: q.partial_score.filter(|v| *v > 0.0).map(fmt_num).unwrap_or_default().into(),
        points: q.scoring_points.clone().unwrap_or_default().join("; ").into(),
    }).collect();
    p.set_questions(ModelRc::new(VecModel::from(questions)));

    // ── 一、答卷管理
    let question_total = a.exam.questions.len();
    let sheets: Vec<generated::ExamSheetRow> = a.sheets.iter().map(|s| {
        let filled = s.answers.values().filter(|v| !v.trim().is_empty()).count();
        let source = match s.source.as_str() {
            "paste" => "粘贴导入",
            "image" => "图片识别",
            _ => "手工录入",
        };
        let (status, kind) = match a.results.iter().find(|r| r.exam_no == s.exam_no) {
            Some(r) if pending_of(r) > 0 => (format!("待评 {}", pending_of(r)), "amber"),
            Some(_) => ("已评完".to_string(), "green"),
            None => ("未判分".to_string(), "gray"),
        };
        generated::ExamSheetRow {
            name: s.name.clone().into(),
            exam_no: s.exam_no.clone().into(),
            filled: format!("{filled} / {question_total}").into(),
            source: source.into(),
            imported: fmt_datetime(s.imported_at).into(),
            status: status.into(),
            status_kind: kind.into(),
        }
    }).collect();
    p.set_sheets(ModelRc::new(VecModel::from(sheets)));
    p.set_sheet_count_text(format!("当前 {} 份答卷", a.sheets.len()).into());

    // ── 二、评分处理
    p.set_graded_text(format!("已判分 {} / {} 份", a.results.len(), a.sheets.len()).into());
    let pending_rows: Vec<generated::ExamPendingRow> = a.exam.questions.iter().filter_map(|q| {
        let count = a.results.iter().filter(|r| r.details.iter().any(|d| d.question_id == q.question_id && d.pending.unwrap_or(false))).count();
        (count > 0).then(|| generated::ExamPendingRow {
            label: q.display_label().into(),
            kind: q.kind.label().into(),
            full_score: fmt_num(q.full_score).into(),
            count: count.to_string().into(),
        })
    }).collect();
    p.set_pending_rows(ModelRc::new(VecModel::from(pending_rows)));
    p.set_pending_empty(if a.results.is_empty() { "尚未判分。" } else { "没有待评题次。" }.into());

    // ── 三、成绩记录
    p.set_result_count_text(format!("{} 条成绩", a.results.len()).into());
    let selected_key = app.exam.selected_result.clone();
    let ranks: Vec<generated::ExamRankRow> = exam::rank_results(&a.results).iter().map(|rr| {
        let r = &rr.result;
        let key = result_key(r);
        let pending = pending_of(r);
        let review = r.details.iter().filter(|d| d.review_requested).count();
        let mut total = format!("{} / {}", fmt_num(r.total), fmt_num(r.full_total));
        if pending > 0 {
            total.push_str("（非最终）");
        }
        generated::ExamRankRow {
            key: key.clone().into(),
            rank: rr.rank.to_string().into(),
            name: r.name.clone().into(),
            exam_no: r.exam_no.clone().into(),
            total: total.into(),
            pending: if pending > 0 { pending.to_string().into() } else { "".into() },
            review: review.to_string().into(),
            status: if pending > 0 { "待评" } else { "已评完" }.into(),
            status_kind: if pending > 0 { "amber" } else { "green" }.into(),
            selected: selected_key.as_deref() == Some(key.as_str()),
        }
    }).collect();
    p.set_ranks(ModelRc::new(VecModel::from(ranks)));

    let selected = selected_key.as_deref().and_then(|k| a.results.iter().find(|r| result_key(r) == k));
    p.set_has_detail(selected.is_some());
    match selected {
        Some(r) => {
            p.set_detail_title(format!("{}（{}）逐题查看 / 给分", r.name, r.exam_no).into());
            p.set_detail_total(format!("总分 {} / {}", fmt_num(r.total), fmt_num(r.full_total)).into());
            let details: Vec<generated::ExamDetailRow> = r.details.iter().map(|d| {
                let label = a.exam.questions.iter().find(|q| q.question_id == d.question_id).map(|q| q.display_label()).unwrap_or_else(|| d.question_id.clone());
                generated::ExamDetailRow {
                    question_id: d.question_id.clone().into(),
                    label: label.into(),
                    kind: d.kind.label().into(),
                    full_score: fmt_num(d.full_score).into(),
                    score: fmt_num(d.score).into(),
                    comment: d.comment.clone().into(),
                    pending: d.pending.unwrap_or(false),
                }
            }).collect();
            p.set_details(ModelRc::new(VecModel::from(details)));
        }
        None => {
            p.set_details(ModelRc::new(VecModel::from(Vec::<generated::ExamDetailRow>::new())));
            p.set_draft_q(-1);
        }
    }
    sync_draft_label(ui, app);

    // ── 四、结果查看与导出
    let has_results = !a.results.is_empty();
    p.set_has_results(has_results);
    p.set_stat_pending(has_results && pending_total > 0);
    p.set_pending_text(if !has_results {
        "尚无成绩"
    } else if pending_total > 0 {
        "仍有未评完的题"
    } else {
        "已全部评完"
    }.into());
    let meta: Vec<QuestionMeta> = a.exam.questions.iter().map(|q| QuestionMeta { question_id: q.question_id.clone(), kind: q.kind, full_score: q.full_score }).collect();
    let stats = has_results.then(|| paper::aggregate(&a.exam.id, &a.exam.title, &a.results, Some(&meta)).stats);
    p.set_stat_count(stats.as_ref().map(|s| s.count.to_string()).unwrap_or_else(|| "—".into()).into());
    p.set_stat_avg(stats.as_ref().and_then(|s| s.average).map(|v| format!("{v:.2}")).unwrap_or_else(|| "—".into()).into());
    p.set_stat_range(stats.as_ref().map(|s| format!("{} / {}", s.max.map(fmt_num).unwrap_or_else(|| "—".into()), s.min.map(fmt_num).unwrap_or_else(|| "—".into()))).unwrap_or_else(|| "—".into()).into());
    let by_type: Vec<generated::ExamTypeRow> = stats.iter().flat_map(|s| s.by_type.iter()).map(|t| generated::ExamTypeRow {
        kind: t.kind.label().into(),
        count: t.count.to_string().into(),
        avg_rate: t.avg_score_rate.map(|v| format!("{:.1}%", v * 100.0)).unwrap_or_else(|| "—".into()).into(),
        review_rate: format!("{:.1}%", t.review_rate * 100.0).into(),
    }).collect();
    p.set_by_type(ModelRc::new(VecModel::from(by_type)));
    p.set_export_dir_text(store::export_dir(&app.db.settings, &app.data_dir).display().to_string().into());
}

/* ------------------------------------------------------------ 动作 */

/// 打开（`target` = 任务 id）或新建（`target` = "new"）一个任务并把它设为编辑中的档案。
/// 当前任务有未保存的修改时，第一次点击只提示，再点一次才真的切换。
fn switch_exam(ui: &AppWin, app: &mut GradingApp, target: &str) {
    let armed = SWITCH_ARM.with_borrow(|s| s.as_deref() == Some(target));
    if DIRTY.get() && !armed {
        SWITCH_ARM.with_borrow_mut(|s| *s = Some(target.to_string()));
        let title = app.exam.editing.as_ref().map(|a| a.exam.title.trim().to_string()).unwrap_or_default();
        let text = format!("「{title}」有未保存的修改：先点「保存任务」；确实要放弃这些修改，请再点一次刚才的按钮。");
        app.log(LogLevel::Warn, text.clone());
        notice(ui, text, true);
        return;
    }
    SWITCH_ARM.with_borrow_mut(|s| *s = None);

    if target == "new" {
        let mut archive = make_new_archive();
        // 新建后立即带一个默认评分单元，避免空卷无法保存 / 导入。
        archive.exam.questions.push(ExamQuestion { question_id: "1".into(), index: 1, kind: QuestionType::Short, full_score: 10.0, ..Default::default() });
        sync_full_score(&mut archive);
        app.exam.editing = Some(archive);
        app.log(LogLevel::Info, "新建阅卷任务（尚未保存到磁盘）");
    } else {
        app.exam.editing = app.db.exams.get(target).cloned();
        if app.exam.editing.is_none() {
            notice(ui, "这个任务已经不存在了", true);
        }
    }
    app.exam.csv_text.clear();
    app.exam.new_answers.clear();
    app.exam.selected_result = None;
    // 改分草稿的键是「考号|姓名 + 题号」，换任务后可能与另一份档案里的同名成绩撞上，清掉。
    app.exam.score_drafts.clear();
    app.exam.msg = None;
    DIRTY.with(|d| d.set(target == "new"));
    fill_form(ui, app);
    refresh(ui, app);
}

/* ------------------------------------------------------------ 对外接口 */

pub fn bind(ui: &AppWin, state: &SharedState) {
    page(ui).on_preset({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_form(&ui, &mut app);
            let archive = biology_preset();
            let id = archive.exam.id.clone();
            if app.exam.editing.as_ref().is_some_and(|a| a.exam.id == id) {
                refresh(&ui, &app);
                return;
            }
            if !app.db.exams.contains_key(&id) && !save_archive(&mut app, archive, "已创建生物试卷") {
                refresh(&ui, &app);
                return;
            }
            switch_exam(&ui, &mut app, &id);
            if app.exam.editing.as_ref().is_some_and(|a| a.exam.id == id) {
                notice(&ui, "全卷 100 分，非选择题逐空分值为预设，可在导入答卷前调整", false);
            }
        }
    });
    page(ui).on_new_exam({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_form(&ui, &mut app);
            switch_exam(&ui, &mut app, "new");
        }
    });

    page(ui).on_open_exam({
        let weak = ui.as_weak();
        let state = state.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_form(&ui, &mut app);
            if app.exam.editing.as_ref().is_some_and(|a| a.exam.id == id.as_str()) {
                refresh(&ui, &app);
                return;
            }
            switch_exam(&ui, &mut app, id.as_str());
        }
    });

    page(ui).on_delete_exam({
        let weak = ui.as_weak();
        let state = state.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let id = id.to_string();
            let was_open = app.exam.editing.as_ref().map(|a| a.exam.id == id).unwrap_or(false);
            app.db.exams.remove(&id);
            if was_open {
                app.exam.editing = None;
                app.exam.selected_result = None;
                app.exam.score_drafts.clear();
                app.exam.msg = None;
                DIRTY.with(|d| d.set(false));
                SWITCH_ARM.with_borrow_mut(|s| *s = None);
                fill_form(&ui, &app);
            }
            app.persist();
            // refresh_from 要同时读 db 与写 exam：先还原成普通的可变引用，才能分开借两个字段。
            let app: &mut GradingApp = &mut app;
            app.exam.refresh_from(&app.db);
            if !was_open {
                app.exam.msg = Some((true, "已删除阅卷任务".into()));
            }
            app.log(LogLevel::Info, format!("删除阅卷任务：{id}"));
            page(&ui).set_del_arm("".into());
            refresh(&ui, &app);
        }
    });

    page(ui).on_save_exam({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_form(&ui, &mut app);
            let Some(mut archive) = app.exam.editing.clone() else { return };
            sync_full_score(&mut archive);
            if DIRTY.get() {
                let now = now_ms();
                archive.exam.updated_at = now;
                archive.updated_at = now;
            }
            let title = archive.exam.title.trim().to_string();
            let (sheets, results) = (archive.sheets.len(), archive.results.len());
            // 校验与落盘都在 save_archive 里；不通过时它会把原因写进 app.exam.msg。
            if save_archive(&mut app, archive.clone(), "阅卷任务已保存") {
                app.exam.editing = Some(archive);
                app.log(LogLevel::Ok, format!("保存阅卷任务：{title}（{sheets} 份答卷 / {results} 条成绩）"));
                DIRTY.with(|d| d.set(false));
                SWITCH_ARM.with_borrow_mut(|s| *s = None);
                page(&ui).set_e_title(title.into());
                notice(&ui, "阅卷任务已保存", false);
            }
            refresh(&ui, &app);
        }
    });

    page(ui).on_q_add({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let added = app.exam.editing.as_mut().map(|a| {
                // id 取下一个未占用的序号，index 取现有最大值加一，保证新单元排在最后。
                let mut n = a.exam.questions.len() + 1;
                while a.exam.questions.iter().any(|q| q.question_id == n.to_string()) {
                    n += 1;
                }
                let index = a.exam.questions.iter().map(|q| q.index).max().unwrap_or(0) + 1;
                a.exam.questions.push(ExamQuestion { question_id: n.to_string(), index, kind: QuestionType::Short, full_score: 10.0, ..Default::default() });
                touch(a);
                sync_full_score(a);
                a.exam.questions.last().cloned()
            });
            let Some(Some(q)) = added else { return };
            let index = app.exam.editing.as_ref().map(|a| a.exam.questions.len() - 1).unwrap_or(0);
            app.exam.msg = Some((true, format!("已添加评分单元 {}，请在下方填写后点「保存单元」。", q.question_id)));
            fill_question_draft(&ui, index, &q);
            refresh(&ui, &app);
        }
    });

    page(ui).on_q_edit({
        let weak = ui.as_weak();
        let state = state.clone();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let app = state.borrow_mut();
            let index = row.max(0) as usize;
            let Some(q) = app.exam.editing.as_ref().and_then(|a| a.exam.questions.get(index)).cloned() else { return };
            fill_question_draft(&ui, index, &q);
        }
    });

    page(ui).on_q_save({
        let weak = ui.as_weak();
        let state = state.clone();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let p = page(&ui);
            let index = row.max(0) as usize;

            let id = p.get_q_id().trim().to_string();
            let label = p.get_q_label().to_string();
            let full_text = p.get_q_full().to_string();
            let partial_text = p.get_q_partial().trim().to_string();
            let kind = kind_at(p.get_q_kind());

            // 逐项检查，任何一项不合法都不写入，并在顶部说明是哪一项。
            if id.is_empty() {
                fail(&ui, &mut app, "评分单元的 id 不能为空".into());
                return;
            }
            let duplicated = app.exam.editing.as_ref().map(|a| a.exam.questions.iter().enumerate().any(|(j, q)| j != index && q.question_id.trim() == id)).unwrap_or(false);
            if duplicated {
                fail(&ui, &mut app, format!("题号重复：已有另一个评分单元的 id 是「{id}」"));
                return;
            }
            let full = match parse_score(&full_text, "满分") {
                Ok(v) if v > 0.0 => v,
                Ok(_) => {
                    fail(&ui, &mut app, format!("评分单元「{id}」的满分必须是正数（当前 {full_text:?}）"));
                    return;
                }
                Err(e) => {
                    fail(&ui, &mut app, e);
                    return;
                }
            };
            let partial = if partial_text.is_empty() {
                None
            } else {
                match parse_score(&partial_text, "部分分") {
                    Ok(v) if v < 0.0 || v > full => {
                        fail(&ui, &mut app, format!("评分单元「{id}」的部分分必须在 0 ~ 满分（{}）之间", fmt_num(full)));
                        return;
                    }
                    Ok(v) => (v > 0.0).then_some(v),
                    Err(e) => {
                        fail(&ui, &mut app, e);
                        return;
                    }
                }
            };
            if partial.is_some() && kind != QuestionType::Choice {
                fail(&ui, &mut app, "部分分只对多选题有效；其他题型请把部分分留空".into());
                return;
            }
            let reference = non_empty(&p.get_q_ref().to_string());
            let acceptable = split_list(&p.get_q_acc().to_string());
            let points = split_list(&p.get_q_points().to_string());

            let saved = app.exam.editing.as_mut().map(|a| {
                let Some(q) = a.exam.questions.get_mut(index) else { return false };
                q.question_id = id.clone();
                q.label = non_empty(&label);
                q.kind = kind;
                q.full_score = full;
                q.reference_answer = reference;
                q.acceptable_answers = acceptable;
                q.partial_score = partial;
                q.scoring_points = points;
                touch(a);
                sync_full_score(a);
                true
            });
            if !saved.unwrap_or(false) {
                return;
            }
            app.exam.msg = Some((true, format!("评分单元「{id}」已更新；要点「保存任务」才会写入磁盘。")));
            p.set_edit_q(-1);
            refresh(&ui, &app);
        }
    });

    page(ui).on_q_cancel({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                page(&ui).set_edit_q(-1);
            }
        }
    });

    page(ui).on_q_delete({
        let weak = ui.as_weak();
        let state = state.clone();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let index = row.max(0) as usize;
            let removed = app.exam.editing.as_mut().and_then(|a| {
                if index >= a.exam.questions.len() {
                    return None;
                }
                let id = a.exam.questions.remove(index).question_id;
                touch(a);
                sync_full_score(a);
                Some(id)
            });
            page(&ui).set_edit_q(-1);
            let Some(id) = removed else { return };
            app.exam.msg = Some((true, format!("已删除评分单元「{id}」；它已有的成绩要等重新判分后才会消失。要点「保存任务」才会写入磁盘。")));
            refresh(&ui, &app);
        }
    });

    page(ui).on_fill_example({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let Some(example) = app.exam.editing.as_ref().map(|a| exam::format_answer_sheet_example(&a.exam)) else { return };
            app.exam.csv_text = example.clone();
            page(&ui).set_csv_text(example.into());
        }
    });

    page(ui).on_import_csv({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let p = page(&ui);
            pull_form(&ui, &mut app);
            let text = p.get_csv_text().to_string();
            if text.trim().is_empty() {
                fail(&ui, &mut app, "请先粘贴答卷表格，或点「填入示例表头」".into());
                return;
            }
            let Some(out) = app.exam.editing.as_ref().map(|a| exam::parse_answer_sheet_csv(&text, &a.exam, &exam::SheetImportOptions::default())) else { return };
            for w in &out.warnings {
                app.log(LogLevel::Warn, w.clone());
            }
            for e in &out.errors {
                app.log(LogLevel::Error, e.clone());
            }
            let (mut added, mut skipped) = (0usize, 0usize);
            if let Some(a) = app.exam.editing.as_mut() {
                for sheet in out.sheets {
                    // 同一考号重复导入会被跳过，不覆盖已有成绩（与 egui 版一致）。
                    if a.sheets.iter().any(|x| x.exam_no == sheet.exam_no) {
                        skipped += 1;
                    } else {
                        a.sheets.push(sheet);
                        added += 1;
                    }
                }
                if added > 0 {
                    touch(a);
                }
            }
            let total = app.exam.editing.as_ref().map(|a| a.sheets.len()).unwrap_or(0);
            app.exam.msg = Some(if out.errors.is_empty() {
                (true, format!("导入答卷完成：新增 {added} 份，跳过重复考号 {skipped} 份，当前共 {total} 份"))
            } else {
                (false, format!("导入有 {} 条错误：{}", out.errors.len(), out.errors.iter().take(3).cloned().collect::<Vec<_>>().join("；")))
            });
            refresh(&ui, &app);
        }
    });

    page(ui).on_add_sheet({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let p = page(&ui);
            pull_form(&ui, &mut app);
            let name = app.exam.new_name.trim().to_string();
            let exam_no = app.exam.new_exam_no.trim().to_string();
            if name.is_empty() || exam_no.is_empty() {
                fail(&ui, &mut app, "请填写学生姓名与考号".into());
                return;
            }
            // 每行一条「题号=答案」；没有等号的行直接忽略（没有题目可对应）。
            let mut answers: HashMap<String, String> = HashMap::new();
            for line in app.exam.new_answers.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let k = k.trim();
                    if !k.is_empty() {
                        answers.insert(k.to_string(), v.trim().to_string());
                    }
                }
            }
            let Some(sheet) = app.exam.editing.as_ref().map(|a| exam::create_empty_sheet(&a.exam, &exam::CreateSheetInput { name, exam_no, answers: Some(answers) }, now_ms())) else { return };
            // 成绩是按考号找答卷的，同一考号出现两份答卷会让「评分状态」对不上号。
            if app.exam.editing.as_ref().map(|a| a.sheets.iter().any(|x| x.exam_no == sheet.exam_no)).unwrap_or(false) {
                fail(&ui, &mut app, format!("考号「{}」已经有答卷了；要改作答请先删除原来那份。", sheet.exam_no));
                return;
            }
            let label = format!("{}（{}）", sheet.name, sheet.exam_no);
            if let Some(a) = app.exam.editing.as_mut() {
                a.sheets.push(sheet);
                touch(a);
            }
            app.exam.new_name.clear();
            app.exam.new_exam_no.clear();
            app.exam.new_answers.clear();
            p.set_new_name("".into());
            p.set_new_exam_no("".into());
            p.set_new_answers("".into());
            app.exam.msg = Some((true, format!("已新增答卷 {label}；要点「保存任务」才会写入磁盘。")));
            refresh(&ui, &app);
        }
    });

    page(ui).on_delete_sheet({
        let weak = ui.as_weak();
        let state = state.clone();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let index = row.max(0) as usize;
            let removed = app.exam.editing.as_mut().and_then(|a| {
                let (name, exam_no) = a.sheets.get(index).map(|s| (s.name.clone(), s.exam_no.clone()))?;
                a.sheets.remove(index);
                // 这份答卷的成绩一并删除，避免成绩表里留下找不到答卷的行。
                a.results.retain(|r| r.exam_no != exam_no);
                touch(a);
                Some((name, exam_no))
            });
            page(&ui).set_sheet_arm(-1);
            let Some((name, exam_no)) = removed else { return };
            app.exam.msg = Some((true, format!("已删除答卷 {name}（{exam_no}）及其成绩；要点「保存任务」才会写入磁盘。")));
            refresh(&ui, &app);
        }
    });

    page(ui).on_grade_ai({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            if app.exam.ai_rx.is_some() {
                return;
            }
            pull_form(&ui, &mut app);
            let Some(a) = app.exam.editing.clone() else { return };
            let cfg = app.db.settings.ai.clone();
            if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
                fail(&ui, &mut app, "请先到设置中配置 AI 服务".into());
                return;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            app.exam.ai_rx = Some(rx);
            page(&ui).set_ai_busy(true);
            app.rt.spawn(async move {
                let _ = tx.send(grade_pending(a, cfg).await);
            });
        }
    });
    page(ui).on_grade({
        let weak = ui.as_weak();
        let state = state.clone();
        move |only_new| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_form(&ui, &mut app);
            let nothing_to_grade = app.exam.editing.as_ref().map(|a| a.sheets.is_empty() || a.exam.questions.is_empty()).unwrap_or(true);
            if nothing_to_grade {
                fail(&ui, &mut app, "还没有答卷或评分单元，无法判分".into());
                return;
            }
            let graded = app.exam.editing.as_mut().map(|a| {
                let mut results = Vec::new();
                let mut pending = 0usize;
                for sheet in &a.sheets {
                    // 已有人工改分 / 确认记录的题目原样保留（口径由 grade_exam_sheet 保证）。
                    let existing = a.results.iter().find(|r| r.exam_no == sheet.exam_no && r.name == sheet.name);
                    if let Some(old) = existing.filter(|_| only_new) {
                        pending += pending_of(old);
                        results.push(old.clone());
                        continue;
                    }
                    let out = exam::grade_exam_sheet(sheet, &a.exam, &exam::GradeSheetOptions { ai_grades: None, existing, now: None });
                    pending += out.pending.len();
                    results.push(out.result);
                }
                a.results = results;
                touch(a);
                (a.results.len(), pending)
            });
            let Some((students, pending)) = graded else { return };
            app.exam.selected_result = None;
            // 分数已经变了，之前没保存的改分草稿不再对应任何题目。
            app.exam.score_drafts.clear();
            app.exam.msg = Some((true, format!("判分完成：{students} 名学生；主观题待人工给分 {pending} 题次")));
            app.log(LogLevel::Ok, format!("阅卷任务判分：{students} 份，待人工给分 {pending} 题次"));
            page(&ui).set_draft_q(-1);
            autosave(&mut app);
            refresh(&ui, &app);
        }
    });

    page(ui).on_toggle_result({
        let weak = ui.as_weak();
        let state = state.clone();
        move |key| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let key = key.to_string();
            let same = app.exam.selected_result.as_deref() == Some(key.as_str());
            app.exam.selected_result = if same { None } else { Some(key) };
            page(&ui).set_draft_q(-1);
            refresh(&ui, &app);
        }
    });

    page(ui).on_draft_start({
        let weak = ui.as_weak();
        let state = state.clone();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let p = page(&ui);
            pull_form(&ui, &mut app);
            let Some((ri, question_id)) = locate_detail(&app, row) else { return };
            let key = (result_key(&app.exam.editing.as_ref().expect("有编辑中的任务").results[ri]), question_id.clone());
            // 上次没保存成功的草稿优先，方便改一改再存；否则带出当前分数。
            let text = app.exam.score_drafts.get(&key).cloned().or_else(|| {
                app.exam.editing.as_ref().and_then(|a| a.results.get(ri)).map(|r| fmt_num(r.details[row as usize].score))
            }).unwrap_or_default();
            app.exam.selected_result = Some(key.0);
            p.set_score_draft(text.into());
            p.set_draft_q(row);
            sync_draft_label(&ui, &app);
        }
    });

    page(ui).on_draft_save({
        let weak = ui.as_weak();
        let state = state.clone();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let p = page(&ui);
            pull_form(&ui, &mut app);
            let Some((ri, question_id)) = locate_detail(&app, row) else { return };
            let key = (app.exam.selected_result.clone().unwrap_or_default(), question_id.clone());
            let draft = p.get_score_draft().to_string();
            // 草稿先存下来：保存失败时用户改过的数字不会丢。
            app.exam.score_drafts.insert(key.clone(), draft.clone());
            let value = match parse_score(&draft, "分数") {
                Ok(v) => v,
                Err(e) => {
                    let reason = if draft.trim().is_empty() { "分数草稿是空的：请先在输入框里填写分数".to_string() } else { e };
                    fail(&ui, &mut app, format!("改分失败：{reason}"));
                    return;
                }
            };
            let outcome = match app.exam.editing.as_ref() {
                Some(a) => exam::apply_manual_score(&a.results[ri], &a.exam, &question_id, value, &exam::ManualScoreOptions::default()),
                None => return,
            };
            match outcome {
                exam::ManualOutcome::Ok { result, .. } => {
                    let name = app.exam.editing.as_mut().map(|a| {
                        a.results[ri] = result;
                        touch(a);
                        a.results[ri].name.clone()
                    });
                    app.exam.score_drafts.remove(&key);
                    p.set_draft_q(-1);
                    app.exam.msg = Some((true, format!("已更新 {} 的 {question_id} 题；要点「保存任务」才会写入磁盘。", name.unwrap_or_default())));
                    autosave(&mut app);
                }
                exam::ManualOutcome::Err { error } => fail(&ui, &mut app, format!("改分失败：{error}")),
            }
            refresh(&ui, &app);
        }
    });

    page(ui).on_confirm({
        let weak = ui.as_weak();
        let state = state.clone();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let p = page(&ui);
            pull_form(&ui, &mut app);
            let Some((ri, question_id)) = locate_detail(&app, row) else { return };
            let outcome = match app.exam.editing.as_ref() {
                Some(a) => exam::confirm_detail(&a.results[ri], &a.exam, &question_id, &exam::ManualScoreOptions::default()),
                None => return,
            };
            match outcome {
                exam::ManualOutcome::Ok { result, .. } => {
                    let name = app.exam.editing.as_mut().map(|a| {
                        a.results[ri] = result;
                        touch(a);
                        a.results[ri].name.clone()
                    });
                    let selected = app.exam.selected_result.clone().unwrap_or_default();
                    app.exam.score_drafts.remove(&(selected, question_id.clone()));
                    p.set_draft_q(-1);
                    app.exam.msg = Some((true, format!("已确认 {} 的 {question_id} 题分数无误；要点「保存任务」才会写入磁盘。", name.unwrap_or_default())));
                    autosave(&mut app);
                }
                exam::ManualOutcome::Err { error } => fail(&ui, &mut app, format!("确认失败：{error}")),
            }
            refresh(&ui, &app);
        }
    });

    page(ui).on_export_file({
        let weak = ui.as_weak();
        let state = state.clone();
        move |excel| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_form(&ui, &mut app);
            let Some(archive) = app.exam.editing.clone() else { return };
            // 导出的是编辑中的档案（含未保存的改分），与 egui 版一致。
            export_exam(&mut app, &archive, excel);
            let (ok, msg) = app.exam.msg.clone().unwrap_or((false, String::new()));
            drop(app);
            if ok {
                notice(&ui, msg, false);
            }
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_pick_export_dir({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(dir) = rfd::FileDialog::new().pick_folder() else { return };
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let text = dir.display().to_string();
            app.db.settings.general.export_dir = text.clone();
            app.persist();
            app.log(LogLevel::Ok, format!("导出目录已改为：{text}"));
            refresh(&ui, &app);
        }
    });
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    ON_PAGE.with(|on| on.set(ui.get_page() == 2));
    // 任务列表可能已被旧界面或上一次编辑改过，进入时按数据库重新取一遍。
    app.exam.refresh_from(&app.db);
    fill_form(ui, app);
    refresh(ui, app);
}

pub fn tick(ui: &AppWin, app: &mut GradingApp) {
    let on = ui.get_page() == 2;
    if let Some(rx) = &app.exam.ai_rx {
        match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            out => {
                app.exam.ai_rx = None;
                page(ui).set_ai_busy(false);
                if on {
                    pull_form(ui, app);
                }
                if let Ok((mut archive, usage, n)) = out {
                    app.db.usage_totals.add(&usage);
                    if app.exam.editing.as_ref().is_some_and(|a| a.exam.id == archive.exam.id && a.updated_at == archive.updated_at) {
                        let left: usize = archive.results.iter().map(pending_of).sum();
                        touch(&mut archive);
                        app.exam.editing = Some(archive);
                        app.exam.msg = Some((
                            n > 0,
                            format!("AI 已评分 {n} 题次，剩余 {left} 题次待评。空答案、缺评分依据或请求失败的题目保留待评。"),
                        ));
                        autosave(app);
                    } else {
                        app.persist();
                        notice(ui, "批改期间任务已切换或修改，未覆盖现有成绩", true);
                    }
                } else {
                    notice(ui, "AI 批改中断，原成绩已保留", true);
                }
                if on {
                    refresh(ui, app);
                }
            }
        }
    }
    let was = ON_PAGE.with(|cell| cell.replace(on));
    if on || !was {
        return;
    }
    // 刚离开本页：把输入框里的内容收进状态，并提醒还有没保存的修改。
    // 导航回调在外壳里，页面拦不到「切换之前」的那一刻，所以提示在这一拍（≤150ms）发出。
    pull_form(ui, app);
    if DIRTY.get() {
        let title = app.exam.editing.as_ref().map(|a| a.exam.title.trim().to_string()).unwrap_or_default();
        let text = format!("「{title}」有未保存的修改：回到「阅卷任务」页点「保存任务」才会写入磁盘。");
        app.log(LogLevel::Warn, text.clone());
        notice(ui, text, true);
    }
}

fn autosave(app: &mut GradingApp) {
    let Some(archive) = app.exam.editing.clone() else { return };
    let mut msg = app.exam.msg.clone().unwrap_or((true, String::new()));
    msg.1 = msg.1.replace("；要点「保存任务」才会写入磁盘。", "");
    msg.1.push_str(" · 任务已保存");
    if save_archive(app, archive, &msg.1) {
        DIRTY.set(false);
        app.exam.msg = Some(msg);
        SWITCH_ARM.with_borrow_mut(|a| *a = None);
    }
}

async fn grade_pending(mut a: ExamArchive, cfg: AIConfig) -> (ExamArchive, TokenUsage, usize) {
    let mut usage = TokenUsage::default();
    let mut count = 0;
    for r in &mut a.results {
        let Some(sheet) = a.sheets.iter().find(|s| s.id == r.submission_id && s.exam_no == r.exam_no) else { continue };
        let mut grades = HashMap::new();
        for d in r.details.iter().filter(|d| d.pending == Some(true)) {
            let Some(q) = a.exam.questions.iter().find(|q| q.question_id == d.question_id && !exam::is_objective_type(q.kind)) else {
                continue;
            };
            let Some(answer) = sheet.answers.get(&q.question_id).filter(|a| !a.trim().is_empty()) else { continue };
            let question = AutoGradeQuestion {
                stem: q.stem.clone().or_else(|| q.label.clone()).unwrap_or_else(|| q.question_id.clone()),
                full_score: q.full_score,
                reference_answer: q.reference_answer.clone().unwrap_or_default(),
                scoring_points: q.scoring_points.clone().unwrap_or_default(),
                subject: non_empty(&a.exam.subject),
            };
            if question.reference_answer.trim().is_empty() && question.scoring_points.is_empty() {
                continue;
            }
            let response = crate::services::ai::grade_question(&cfg, &question, answer, &[]).await;
            usage.add(&response.usage);
            if let Some(g) = response.grade.filter(|g| response.ok && g.ungradable != Some(true)) {
                grades.insert(q.question_id.clone(), g);
            }
        }
        if !grades.is_empty() {
            let next = exam::fill_pending(sheet, &a.exam, r, &grades);
            count += pending_of(r) - pending_of(&next);
            *r = next;
        }
    }
    (a, usage, count)
}

// 由 src/shared/biology-yongzhou2024.ts 的 buildYongzhou2024BioExam(0) 导出。
fn biology_preset() -> ExamArchive {
    let mut exam: ExamDefinition = serde_json::from_str(include_str!("../../../assets/yongzhou-bio.json")).expect("内置试卷结构错误");
    let now = now_ms();
    exam.created_at = now;
    exam.updated_at = now;
    ExamArchive { version: 1, exam, updated_at: now, ..Default::default() }
}
#[test]
fn preset_matches_original() {
    let a = biology_preset();
    assert!(exam::validate_archive(&a).is_empty());
    assert_eq!(a.exam.questions.len(), 38);
    assert_eq!(exam::sum_question_full_score(&a.exam.questions), 100.);
    assert_eq!(a.exam.questions[12].partial_score, Some(2.));
}
