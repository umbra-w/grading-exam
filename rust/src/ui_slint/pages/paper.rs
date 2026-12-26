//! 整卷阅卷页（Slint）。
//!
//! 业务逻辑全部复用既有实现：成绩文本的解析与组装在 `core::paper_entry`，聚合在
//! `core::paper`，批量识别、结果轮询与导出是 egui 版 `ui::panels::paper` 里的函数。
//! 这里只做两件事：把 `app.paper` 的状态格式化后搬进 `PaperPage` 全局属性；把按钮点击
//! 翻译成对上述函数的调用。

use super::super::{fmt_datetime, fmt_num, generated, notice, SharedState, AppWin};
use crate::core::paper_entry;
use crate::model::{LogLevel, QuestionType};
use crate::services::{export, store};
use crate::ui::panels::paper::{export_report, poll, rebuild_report, start_batch, PaperQ};
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global, ModelRc, SharedString, VecModel};
use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// 题型下拉的顺序，与 `paper.slint` 里编辑区的 `Select.options` 一致。
const KINDS: [QuestionType; 6] =
    [QuestionType::Choice, QuestionType::Judge, QuestionType::Fill, QuestionType::Short, QuestionType::Calc, QuestionType::Essay];
/// 解析错误 / 提醒在页面上最多逐条显示的条数；其余只写进控制台。
const MAX_LINES: usize = 12;
/// 高频失分点最多显示的条数（与 egui 版一致）。
const MAX_LOSS: usize = 12;
/// 分数分布的条最多由多少个「█」组成；人数更多时按比例缩放，人数见行尾。
const MAX_BLOCKS: usize = 24;

fn page(ui: &AppWin) -> generated::PaperPage<'_> {
    generated::PaperPage::get(ui)
}

fn strings(lines: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(lines.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// 日志只展示最后几行，前面的折成一行说明；完整记录在控制台里。
fn tail_lines(lines: &[String], keep: usize) -> String {
    if lines.len() <= keep {
        return lines.join("\n");
    }
    let mut out = vec![format!("…（前面 {} 行省略，完整记录见控制台）", lines.len() - keep)];
    out.extend(lines[lines.len() - keep..].iter().cloned());
    out.join("\n")
}

/// 把输入框里正在编辑的内容写回状态。试卷标题与成绩文本直接绑定全局属性，Rust 侧
/// 只有在这里才看得到用户的最新输入。每拍都调用；页面不可见时值不会变，所以不写。
fn pull_inputs(ui: &AppWin, app: &mut GradingApp) {
    let p = page(ui);
    let title = p.get_title();
    if title.as_str() != app.paper.title {
        app.paper.title = title.to_string();
    }
    let text = p.get_scores_text();
    if text.as_str() != app.paper.scores_text {
        app.paper.scores_text = text.to_string();
    }
}

/// 页面上显示内容的指纹。后台识别每拍都可能推进，只有指纹变了才重新填一遍全局属性，
/// 避免每 150ms 无意义地重写属性、重绘页面。
fn signature(app: &GradingApp) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let ps = &app.paper;
    ps.title.hash(&mut h);
    ps.questions.len().hash(&mut h);
    for q in &ps.questions {
        q.id.hash(&mut h);
        q.kind.hash(&mut h);
        q.full_score.to_bits().hash(&mut h);
    }
    match &ps.parsed {
        None => 0u8.hash(&mut h),
        Some(o) => {
            o.errors.hash(&mut h);
            o.warnings.hash(&mut h);
            o.students.len().hash(&mut h);
        }
    }
    ps.images.len().hash(&mut h);
    for (name, url, _) in &ps.images {
        name.hash(&mut h);
        url.len().hash(&mut h);
    }
    ps.batch_busy.hash(&mut h);
    ps.batch_log.hash(&mut h);
    ps.results.len().hash(&mut h);
    for r in &ps.results {
        r.name.hash(&mut h);
        r.exam_no.hash(&mut h);
        r.total.to_bits().hash(&mut h);
        r.full_total.to_bits().hash(&mut h);
        for d in &r.details {
            d.review_requested.hash(&mut h);
            d.pending.hash(&mut h);
        }
    }
    ps.report.as_ref().map(|r| r.generated_at).hash(&mut h);
    ps.export_msg.hash(&mut h);
    h.finish()
}

thread_local! {
    /// 上一次填进全局属性时的指纹。
    static LAST_SIG: Cell<u64> = const { Cell::new(0) };
    /// 「清空结果」第一次被点下的时刻；超过 `CLEAR_ARM_WINDOW` 没有再点就取消确认状态。
    static CLEAR_ARMED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

const CLEAR_ARM_WINDOW: Duration = Duration::from_secs(5);

/// 把 `app.paper` 的全部内容格式化后写进页面全局属性。不碰输入框绑定的两个属性
/// （试卷标题、成绩文本），它们只在进入页面时填写。
fn refresh(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let ps = &app.paper;

    // ── 诚实声明
    p.set_disclaimer(strings(vec![
        "本页有两路录入：在下方粘贴成绩（逐行校验），或添加答卷图片识别答案并自动判分。识别与 AI 评分的结果都需要人工核对。".into(),
        "⚠ 图片识别与 AI 评分未在真实答卷上验证过（需要真实 API Key 与支持视觉的模型），也没有在真实答卷照片上标定准确率。客观题填了参考答案时走本地比对，其余题目走 AI 评分；调用失败会标为「待评」，不会静默记 0 分。".into(),
    ]));

    // ── 题目定义
    let n = ps.questions.len();
    let rows: Vec<generated::PaperQuestion> = ps
        .questions
        .iter()
        .map(|q| {
            let objective = q.kind.is_objective_typed();
            let raw = if objective { q.reference_answer.trim() } else { q.scoring_points.trim() };
            let label = if objective { "参考答案" } else { "评分要点" };
            let (basis, warn) = if raw.is_empty() {
                if objective {
                    ("未填（AI 评）".to_string(), true)
                } else {
                    (format!("{label}：未填"), false)
                }
            } else {
                (format!("{label}：{raw}"), false)
            };
            generated::PaperQuestion {
                id: q.id.clone().into(),
                kind: q.kind.label().into(),
                full_score: fmt_num(q.full_score).into(),
                basis: basis.into(),
                basis_warn: warn,
                removable: n > 1,
            }
        })
        .collect();
    p.set_questions(ModelRc::new(VecModel::from(rows)));
    let full: f64 = ps.questions.iter().map(|q| q.full_score).sum();
    p.set_questions_note(format!("共 {n} 题 · 满分合计 {}", fmt_num(full)).into());
    let ids: Vec<&str> = ps.questions.iter().map(|q| q.id.as_str()).collect();
    p.set_entry_hint(format!(
        "每行一份成绩：姓名,考号,{}（未填的题留空或写 -，会按「未录入」标记需复核，不会被悄悄当成 0 分）",
        ids.join(",")
    ).into());

    // ── 成绩文本的解析结果：错误与提醒逐条显示
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut summary = String::new();
    let mut summary_kind = "ok";
    if let Some(parsed) = &ps.parsed {
        if !parsed.errors.is_empty() {
            errors.push(format!("发现 {} 处错误，有错误的行没有计入成绩；修正后再解析：", parsed.errors.len()));
            errors.extend(parsed.errors.iter().take(MAX_LINES).cloned());
            if parsed.errors.len() > MAX_LINES {
                errors.push(format!("（其余 {} 处省略，全部见控制台）", parsed.errors.len() - MAX_LINES));
            }
        }
        if !parsed.warnings.is_empty() {
            let head = if parsed.errors.is_empty() {
                format!("{} 处提醒，对应题目已按「未录入」标记需复核：", parsed.warnings.len())
            } else {
                format!("{} 处提醒（本次因有错误行没有生成成绩）：", parsed.warnings.len())
            };
            warnings.push(head);
            warnings.extend(parsed.warnings.iter().take(MAX_LINES).cloned());
            if parsed.warnings.len() > MAX_LINES {
                warnings.push(format!("（其余 {} 处省略，全部见控制台）", parsed.warnings.len() - MAX_LINES));
            }
        }
        if parsed.errors.is_empty() {
            if parsed.students.is_empty() {
                summary = "没有读到任何成绩行：每行应是「姓名,考号,第 1 题分,第 2 题分…」。".into();
                summary_kind = "warn";
            } else {
                summary = format!("已解析 {} 份成绩，并已生成整卷报告。", parsed.students.len());
            }
        }
    }
    p.set_entry_errors(strings(errors));
    p.set_entry_warnings(strings(warnings));
    p.set_entry_summary(summary.into());
    p.set_entry_summary_kind(summary_kind.into());

    // ── 答卷图片与识别日志
    let imgs: Vec<generated::PaperImageRow> = ps
        .images
        .iter()
        .map(|(name, url, _)| generated::PaperImageRow {
            name: name.clone().into(),
            size: format!("{} KB", url.len() / 1024).into(),
        })
        .collect();
    p.set_images(ModelRc::new(VecModel::from(imgs)));
    p.set_images_note(format!("已选图片（{} 张）", ps.images.len()).into());
    p.set_batch_busy(ps.batch_busy);
    p.set_batch_log(tail_lines(&ps.batch_log, 10).into());

    // ── 报告
    let Some(report) = &ps.report else {
        p.set_has_report(false);
        p.set_rep_students(ModelRc::default());
        return;
    };
    let st = &report.stats;
    p.set_has_report(true);
    p.set_rep_title(format!("{} · 生成于 {}", report.paper_title, fmt_datetime(report.generated_at)).into());

    let mut warns = export::stats_warnings(st);
    let pending_students =
        report.results.iter().filter(|r| r.details.iter().any(|d| d.pending.unwrap_or(false))).count();
    if pending_students > 0 {
        warns.push(format!(
            "有 {pending_students} 名学生的答卷里有「待评」的题目：这些题还没有分数，对应学生的总分偏低，仅供参考。"
        ));
    }
    p.set_rep_warnings(strings(warns));

    p.set_rep_count(format!("{} 人", st.count).into());
    p.set_rep_average(st.average.map(|v| format!("{v:.2}")).unwrap_or_else(|| "—".into()).into());
    p.set_rep_range(format!(
        "{} / {}",
        st.max.map(fmt_num).unwrap_or_else(|| "—".into()),
        st.min.map(fmt_num).unwrap_or_else(|| "—".into())
    ).into());
    p.set_rep_pass(export::fmt_pct(st.pass_rate).into());
    p.set_rep_full(fmt_num(st.full_total).into());

    let max_count = st.distribution.iter().map(|b| b.count).max().unwrap_or(0);
    let dist: Vec<generated::PaperDistRow> = st
        .distribution
        .iter()
        .map(|b| {
            let blocks = if max_count == 0 || b.count == 0 {
                0
            } else if max_count <= MAX_BLOCKS {
                b.count
            } else {
                (b.count as f64 / max_count as f64 * MAX_BLOCKS as f64).ceil() as usize
            };
            generated::PaperDistRow {
                bucket: b.bucket.clone().into(),
                bar: "█".repeat(blocks).into(),
                count: format!("{} 人", b.count).into(),
            }
        })
        .collect();
    p.set_rep_dist(ModelRc::new(VecModel::from(dist)));

    let types: Vec<generated::PaperTypeRow> = st
        .by_type
        .iter()
        .map(|row| generated::PaperTypeRow {
            kind: row.kind.label().into(),
            count: row.count.to_string().into(),
            rate: export::fmt_pct(row.avg_score_rate).into(),
            review: export::fmt_pct(Some(row.review_rate)).into(),
        })
        .collect();
    p.set_rep_types(ModelRc::new(VecModel::from(types)));

    let loss: Vec<generated::PaperLossRow> = st
        .loss_ranking
        .iter()
        .take(MAX_LOSS)
        .map(|l| generated::PaperLossRow { point: l.point.clone().into(), count: format!("{} 次", l.count).into() })
        .collect();
    p.set_rep_loss_note(if st.loss_ranking.is_empty() {
        "暂无失分点数据（手工录入的成绩不带得分点，只有 AI 评分的题目才会产生）。".into()
    } else {
        format!("按出现次数排序，最多显示 {MAX_LOSS} 条。").into()
    });
    p.set_rep_loss(ModelRc::new(VecModel::from(loss)));

    let students: Vec<generated::PaperStudentRow> = report
        .results
        .iter()
        .map(|r| {
            let pending = r.details.iter().filter(|d| d.pending.unwrap_or(false)).count();
            let review = r.details.iter().filter(|d| d.review_requested).count();
            let total = if pending > 0 {
                format!("{} / {}（{pending} 题待评）", fmt_num(r.total), fmt_num(r.full_total))
            } else {
                format!("{} / {}", fmt_num(r.total), fmt_num(r.full_total))
            };
            generated::PaperStudentRow {
                name: r.name.clone().into(),
                exam_no: if r.exam_no.is_empty() { "—".into() } else { r.exam_no.clone().into() },
                total: total.into(),
                review: if review > 0 { format!("{review} 题").into() } else { "—".into() },
                pending: pending > 0,
                flagged: review > 0,
            }
        })
        .collect();
    p.set_rep_students(ModelRc::new(VecModel::from(students)));

    if let Some((ok, msg)) = &ps.export_msg {
        p.set_export_ok(*ok);
        p.set_export_msg(msg.clone().into());
    } else {
        p.set_export_msg("".into());
    }
    p.set_export_dir_note(format!("导出位置：{}", store::export_dir(&app.db.settings, &app.data_dir).display()).into());
}

/// 满分输入框的校验：填的不是数字、不是正数都原样报错，不会悄悄当成 0。
fn parse_full_score(raw: &str) -> Result<f64, String> {
    let raw = raw.trim();
    let v: f64 = raw.parse().map_err(|_| format!("满分填的不是数字：{raw:?}"))?;
    if !v.is_finite() || v <= 0.0 {
        return Err("满分必须大于 0。".into());
    }
    if v > 1000.0 {
        return Err("满分不能超过 1000。".into());
    }
    Ok(v)
}

/// 把第 `index` 题的当前值复制到编辑区的草稿属性上并展开编辑区。
fn open_editor(ui: &AppWin, app: &GradingApp, index: usize) -> bool {
    let Some(q) = app.paper.questions.get(index) else { return false };
    let p = page(ui);
    p.set_q_edit_heading(format!("编辑第 {} 题", index + 1).into());
    p.set_q_edit_id(q.id.clone().into());
    p.set_q_edit_kind(KINDS.iter().position(|k| *k == q.kind).unwrap_or(0) as i32);
    p.set_q_edit_full(fmt_num(q.full_score).into());
    p.set_q_edit_ref(q.reference_answer.clone().into());
    p.set_q_edit_points(q.scoring_points.clone().into());
    p.set_q_edit_error("".into());
    p.set_q_edit_index(index as i32);
    true
}

fn export_closure(ui: &AppWin, state: &SharedState, excel: bool) -> impl Fn() + 'static {
    let weak = ui.as_weak();
    let state = state.clone();
    move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut app = state.borrow_mut();
        export_report(&mut app, excel);
        // egui 版用 toast 提示结果；Slint 界面看不到 toast，这里改用顶部提示条。
        let (ok, msg) = app.paper.export_msg.clone().unwrap_or_else(|| (false, "导出没有产生任何结果。".into()));
        drop(app);
        notice(&ui, msg, !ok);
        refresh(&ui, &state.borrow());
    }
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    page(ui).on_add_question({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let next = app.paper.questions.len() + 1;
            app.paper.questions.push(PaperQ {
                id: format!("Q{next}"),
                kind: QuestionType::Choice,
                full_score: 5.0,
                reference_answer: String::new(),
                scoring_points: String::new(),
            });
            let idx = app.paper.questions.len() - 1;
            // 题目变了，之前对成绩文本的校验结果不再对应当前的题目。
            app.paper.parsed = None;
            open_editor(&ui, &app, idx);
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_edit_question({
        let weak = ui.as_weak();
        let state = state.clone();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let app = state.borrow_mut();
            let ok = usize::try_from(i).ok().is_some_and(|idx| open_editor(&ui, &app, idx));
            drop(app);
            if !ok {
                page(&ui).set_q_edit_index(-1);
            }
        }
    });

    page(ui).on_cancel_edit({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                page(&ui).set_q_edit_index(-1);
            }
        }
    });

    page(ui).on_save_question({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let p = page(&ui);
            let Ok(index) = usize::try_from(p.get_q_edit_index()) else { return };
            let mut app = state.borrow_mut();
            if index >= app.paper.questions.len() {
                drop(app);
                p.set_q_edit_index(-1);
                return;
            }
            let id = p.get_q_edit_id().trim().to_string();
            let kind = usize::try_from(p.get_q_edit_kind()).ok().and_then(|k| KINDS.get(k).copied()).unwrap_or(QuestionType::Choice);
            // 先校验再写回：有任何一项不合法就停在编辑区，原题目保持不变。
            let problem = if id.is_empty() {
                Some("题号不能为空。".to_string())
            } else if app.paper.questions.iter().enumerate().any(|(j, other)| j != index && other.id.trim() == id) {
                Some(format!("题号「{id}」与另一道题重复，成绩表的列会分不清。"))
            } else {
                parse_full_score(p.get_q_edit_full().as_str()).err()
            };
            if let Some(msg) = problem {
                drop(app);
                p.set_q_edit_error(msg.into());
                return;
            }
            let full_score = parse_full_score(p.get_q_edit_full().as_str()).unwrap_or(5.0);
            let q = &mut app.paper.questions[index];
            q.id = id;
            q.kind = kind;
            q.full_score = full_score;
            if kind.is_objective_typed() {
                q.reference_answer = p.get_q_edit_ref().trim().to_string();
            } else {
                q.scoring_points = p.get_q_edit_points().trim().to_string();
            }
            app.paper.parsed = None;
            drop(app);
            p.set_q_edit_index(-1);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_remove_question({
        let weak = ui.as_weak();
        let state = state.clone();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let removed = match usize::try_from(i) {
                // 与 egui 版一致：至少保留一题，否则成绩表没有列可对应。
                Ok(idx) if app.paper.questions.len() > 1 && idx < app.paper.questions.len() => {
                    let q = app.paper.questions.remove(idx);
                    Some(q.id)
                }
                _ => None,
            };
            if let Some(id) = &removed {
                app.log(LogLevel::Info, format!("已删除题目 {id}"));
                app.paper.parsed = None;
            }
            drop(app);
            // 删除后下标会前移，编辑区一律收起，避免改到别的题目。
            page(&ui).set_q_edit_index(-1);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_fill_example({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_inputs(&ui, &mut app);
            app.paper.scores_text = paper_entry::format_sheet_example(&app.paper.sheet());
            page(&ui).set_scores_text(app.paper.scores_text.clone().into());
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_clear_scores({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            app.paper.scores_text = String::new();
            app.paper.parsed = None;
            page(&ui).set_scores_text("".into());
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_parse_scores({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            pull_inputs(&ui, &mut app);
            let sheet = app.paper.sheet();
            let out = paper_entry::parse_scores_text(&app.paper.scores_text, &sheet);
            for w in &out.warnings {
                app.log(LogLevel::Warn, w.clone());
            }
            for e in &out.errors {
                app.log(LogLevel::Error, e.clone());
            }
            if out.errors.is_empty() && !out.students.is_empty() {
                // 缺分的题目由 build_results 标记 review_requested 并写明「未录入」，不会当成 0 分混过去。
                let built = paper_entry::build_results(&out.students, &sheet);
                let n = built.len();
                app.paper.results = built;
                app.paper.parsed = Some(out);
                rebuild_report(&mut app);
                app.paper.export_msg = None;
                app.log(LogLevel::Ok, format!("已解析 {n} 名学生并生成整卷报告"));
            } else {
                // 有错误的行不进入成绩；错误明细留在页面上让人逐条修正。
                if !out.errors.is_empty() {
                    app.log(LogLevel::Warn, "成绩文本校验未通过：有错误的行未计入，修正后再解析");
                }
                app.paper.parsed = Some(out);
            }
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_add_images({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            // 文件对话框是阻塞调用，打开期间不能持有状态借用。
            let picked = rfd::FileDialog::new().add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"]).pick_files();
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let mut added = 0usize;
            let mut failed = 0usize;
            for file in picked.unwrap_or_default() {
                // 同步的 FileDialog::pick_files 返回的是路径，不是 FileHandle。
                let name = file.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                match crate::ui::panels::single::read_image_as_data_url(&file) {
                    Ok(url) => {
                        app.paper.images.push((name, url,uuid::Uuid::new_v4().to_string()));
                        added += 1;
                    }
                    Err(e) => {
                        failed += 1;
                        app.log(LogLevel::Error, format!("{name}：{e}"));
                    }
                }
            }
            if added > 0 {
                app.log(LogLevel::Info, format!("已添加 {added} 张答卷图片"));
            }
            drop(app);
            if failed > 0 {
                notice(&ui, format!("{failed} 张图片读取失败，详见控制台"), true);
            }
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_try_first({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            start_batch(&mut app, true);
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_recognize_all({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            start_batch(&mut app, false);
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_remove_image({
        let weak = ui.as_weak();
        let state = state.clone();
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            if let Ok(idx) = usize::try_from(i) {
                if app.paper.batch_busy {
                    // 识别进行中不动列表：后台任务拿着的是开始时的图片副本。
                    drop(app);
                    notice(&ui, "识别进行中，结束后才能移除图片", true);
                    return;
                }
                if idx < app.paper.images.len() {
                    app.paper.images.remove(idx);
                }
            }
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_export_excel(export_closure(ui, state, true));
    page(ui).on_export_markdown(export_closure(ui, state, false));

    page(ui).on_open_export_dir({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let dir = store::export_dir(&app.db.settings, &app.data_dir);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                let msg = format!("无法创建导出目录：{e}");
                app.log(LogLevel::Error, msg.clone());
                drop(app);
                notice(&ui, msg, true);
                return;
            }
            app.log(LogLevel::Info, format!("打开导出目录：{}", dir.display()));
            drop(app);
            // 直接在系统文件管理器里打开，方便找到导出的文件。
            let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
        }
    });

    page(ui).on_rebuild({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            rebuild_report(&mut app);
            app.log(LogLevel::Ok, "已根据当前成绩重新汇总统计");
            drop(app);
            refresh(&ui, &state.borrow());
        }
    });

    page(ui).on_clear_results({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let p = page(&ui);
            if !p.get_clear_armed() {
                // 第一次点击只进入确认状态，不动数据。
                p.set_clear_armed(true);
                CLEAR_ARMED_AT.with(|c| c.set(Some(Instant::now())));
                return;
            }
            let mut app = state.borrow_mut();
            app.paper.results.clear();
            app.paper.parsed = None;
            app.paper.report = None;
            app.paper.export_msg = None;
            app.last_report = None;
            app.log(LogLevel::Info, "已清空整卷阅卷的当前结果");
            drop(app);
            p.set_clear_armed(false);
            CLEAR_ARMED_AT.with(|c| c.set(None));
            refresh(&ui, &state.borrow());
        }
    });
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    let p = page(ui);
    p.set_title(app.paper.title.clone().into());
    p.set_scores_text(app.paper.scores_text.clone().into());
    // 编辑区的草稿只存在于全局属性里，切走再切回不打断；只有指向的题目已不存在时才收起。
    if p.get_q_edit_index() >= app.paper.questions.len() as i32 {
        p.set_q_edit_index(-1);
    }
    LAST_SIG.with(|s| s.set(signature(app)));
    refresh(ui, app);
}

pub fn tick(ui: &AppWin, app: &mut GradingApp) {
    // 批量识别在后台线程里跑：无论本页是否可见都要收结果，否则日志与成绩会停在半路。
    poll(app);
    pull_inputs(ui, app);
    if ui.get_page() != 1 {
        return;
    }
    let expired = CLEAR_ARMED_AT.with(|c| c.get().is_some_and(|t| t.elapsed() >= CLEAR_ARM_WINDOW));
    if expired {
        CLEAR_ARMED_AT.with(|c| c.set(None));
        page(ui).set_clear_armed(false);
    }
    let sig = signature(app);
    if LAST_SIG.with(|s| s.get()) != sig {
        LAST_SIG.with(|s| s.set(sig));
        refresh(ui, app);
    }
}
