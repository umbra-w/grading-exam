//! 学情分析页：把整卷汇总结果（`PaperStats`）解读成教学建议、失分点排行、分层统计与分数分布。
//!
//! 计算（`core::analysis`）与导出（`services::export`）沿用 egui 版已有的函数，这里只负责
//! 把结果拼成显示字符串，并在进入页面时刷新。没有后台任务，离开页面后什么都不做。

use super::super::{generated, notice, SharedState, AppWin};
use crate::core::analysis;
use crate::model::*;
use crate::services::{export, store};
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global, ModelRc, SharedString, VecModel};

/// 分数分布里「█」条的最大格数：再长就会把一行撑出内容区。
const MAX_BLOCKS: usize = 24;

/// 学情分析取哪份报告：优先用最近一次汇总的结果，其次是整卷页当前保留的报告。
fn current_report(app: &GradingApp) -> Option<PaperReport> {
    app.last_report.clone().or_else(|| app.paper.report.clone())
}

fn page(ui: &AppWin) -> generated::AnalysisPage<'_> {
    generated::AnalysisPage::get(ui)
}

fn pct(v: Option<f64>) -> String {
    v.map(|x| format!("{:.1}%", x * 100.0)).unwrap_or_else(|| "—".into())
}

fn s(text: impl AsRef<str>) -> SharedString {
    SharedString::from(text.as_ref())
}

/// 刷新页面。没有报告时只切换到空状态；有报告时把各区块的数据拼好写进去。
fn refresh(ui: &AppWin, app: &GradingApp) {
    let p = page(ui);
    let export_msg = app.analysis.export_msg.clone();
    let Some(report) = current_report(app) else {
        p.set_has_report(false);
        p.set_export_msg("".into());
        return;
    };
    let st = &report.stats;
    p.set_has_report(true);
    p.set_paper_title(s(if report.paper_title.trim().is_empty() { "未命名试卷" } else { report.paper_title.trim() }));
    p.set_summary(s(analysis::advice_summary(st)));
    p.set_count_text(s(format!("{} 人", st.count)));
    use chrono::TimeZone;
    p.set_generated(s(format!(
        "报告生成于 {}",
        chrono::Local
            .timestamp_millis_opt(report.generated_at)
            .single()
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default()
    )));
    match &export_msg {
        Some((ok, msg)) => {
            p.set_export_ok(*ok);
            p.set_export_msg(s(msg));
        }
        None => p.set_export_msg("".into()),
    }

    // 数据质量问题排在最前面：数据不可信时，下面的结论都要打折看。
    p.set_problems(ModelRc::new(VecModel::from(
        analysis::describe_stats_problems(st).iter().map(|x| s(x.as_str())).collect::<Vec<_>>(),
    )));

    let advice = analysis::build_teaching_advice(st);
    let rows: Vec<generated::AnalysisAdviceRow> = advice
        .iter()
        .map(|a| {
            let (badge, tone) = match a.severity {
                analysis::AdviceSeverity::High => ("优先", "danger"),
                analysis::AdviceSeverity::Medium => ("关注", "warn"),
                analysis::AdviceSeverity::Low => ("参考", "neutral"),
            };
            generated::AnalysisAdviceRow {
                badge: s(badge),
                tone: s(tone),
                title: s(&a.title),
                detail: s(&a.detail),
                evidence: s(&a.evidence),
            }
        })
        .collect();
    p.set_advices(ModelRc::new(VecModel::from(rows)));
    p.set_advice_empty(if advice.is_empty() { s("暂无教学建议：样本不足，或没有触发任何规则。") } else { s("") });

    // 失分点排行按出现次数；占比以答卷数为分母。
    let losses: Vec<generated::AnalysisLossRow> = st
        .loss_ranking
        .iter()
        .take(20)
        .map(|l| generated::AnalysisLossRow {
            point: s(&l.point),
            count: s(format!("{} 次", l.count)),
            pct: s(if st.count > 0 { format!("{:.0}%", l.count as f64 / st.count as f64 * 100.0) } else { "—".to_string() }),
        })
        .collect();
    p.set_losses(ModelRc::new(VecModel::from(losses)));
    p.set_loss_empty(if st.loss_ranking.is_empty() {
        s("本次没有失分点记录。整卷手工录入的成绩没有逐点判定，因此不会产生失分点；只有经过 AI 批改、并记下了未命中得分点的答卷才会贡献这类数据。")
    } else {
        s("")
    });

    let types: Vec<generated::AnalysisTypeRow> = st
        .by_type
        .iter()
        .map(|t| generated::AnalysisTypeRow {
            kind: s(t.kind.label()),
            count: s(t.count.to_string()),
            rate: s(pct(t.avg_score_rate)),
            review: s(format!("{:.1}%", t.review_rate * 100.0)),
        })
        .collect();
    p.set_types(ModelRc::new(VecModel::from(types)));
    p.set_sample_note(s(format!(
        "样本量下限 {} 份：低于它时得分率的随机波动大于真实的班级差异，因此不给教学结论。",
        analysis::MIN_SAMPLE_FOR_CONCLUSION
    )));

    // 分数分布：按最大箱归一到 MAX_BLOCKS 格；有人的箱至少画一格，空箱不画。
    let max_count = st.distribution.iter().map(|b| b.count).max().unwrap_or(0);
    let scale = if max_count == 0 { 0.0 } else { MAX_BLOCKS as f64 / max_count as f64 };
    let dists: Vec<generated::AnalysisDistRow> = st
        .distribution
        .iter()
        .map(|b| {
            let blocks = if b.count == 0 { 0 } else { ((b.count as f64 * scale).round() as usize).clamp(1, MAX_BLOCKS) };
            generated::AnalysisDistRow {
                bucket: s(&b.bucket),
                bar: s("█".repeat(blocks)),
                count: s(format!("{} 人", b.count)),
            }
        })
        .collect();
    p.set_dists(ModelRc::new(VecModel::from(dists)));
    p.set_dist_empty(if st.distribution.is_empty() { s("暂无分布数据（还没有可用的成绩）。") } else { s("") });
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    // 两个按钮都切换到整卷阅卷页。走 Slint 的 navigate 回调而不是直接改页码，
    // 这样目标页面会照常收到"进入页面"的通知并刷新数据。
    let go_paper = {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_navigate(1);
            }
        }
    };
    page(ui).on_go_paper(go_paper.clone());
    page(ui).on_export_md({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let Some(report) = current_report(&app) else { return };
            let dir = store::export_dir(&app.db.settings, &app.data_dir);
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
            let title = crate::core::exam::safe_file_name(&format!(
                "{}_学情分析",
                if report.paper_title.trim().is_empty() { "整卷" } else { report.paper_title.trim() }
            ));
            let path = dir.join(format!("{title}-{stamp}.md"));
            let outcome = export::export_markdown(&report, &path);
            match &outcome {
                Ok(pth) => {
                    app.analysis.export_msg = Some((true, format!("已导出：{}", pth.display())));
                    app.log(LogLevel::Ok, format!("学情分析报告已导出：{}", pth.display()));
                }
                Err(e) => {
                    app.analysis.export_msg = Some((false, format!("导出失败：{e}")));
                    app.log(LogLevel::Error, format!("导出失败：{e}"));
                }
            }
            let (ok, msg) = app.analysis.export_msg.clone().unwrap_or_default();
            let p = page(&ui);
            p.set_export_ok(ok);
            p.set_export_msg(s(msg));
            if let Err(e) = &outcome {
                drop(app);
                notice(&ui, format!("导出失败：{e}"), true);
            }
        }
    });
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    refresh(ui, app);
}

pub fn tick(ui: &AppWin, _app: &mut GradingApp) {
    // 没有后台任务；页面不可见时什么都不做，可见时也没有需要定时刷新的内容。
    if ui.get_page() != 6 {
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::super::single::test_support as hs;
    use super::*;
    use crate::core::paper;
    use crate::services::store::StoreSource;
    use slint::Model;

    const ACCENT: [u8; 3] = [0x35, 0x54, 0xC9];
    const ACCENT_SOFT: [u8; 3] = [0xE8, 0xEC, 0xFB];
    const WARNING: [u8; 3] = [0xA8, 0x6A, 0x12];
    const WARNING_SOFT: [u8; 3] = [0xFA, 0xEF, 0xD9];
    const DANGER_SOFT: [u8; 3] = [0xFB, 0xE7, 0xE4];

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("grading-exam-slint-analysis-{tag}-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn detail(id: &str, index: i64, kind: QuestionType, score: f64, full_score: f64, missed: &[&str]) -> GradingDetail {
        GradingDetail {
            question_id: id.into(),
            index,
            kind,
            score,
            full_score,
            missed_points: missed.iter().map(|s| s.to_string()).collect(),
            review_requested: score < full_score * 0.5,
            ..Default::default()
        }
    }

    /// 30 份答卷：一道选择题（5 分）和一道简答题（10 分）。简答题按得分分成三档，
    /// 让分布、分层统计和失分点排行都有数据。
    fn sample_report() -> PaperReport {
        let results: Vec<StudentResult> = (0..30)
            .map(|i| {
                let (q2, missed): (f64, &[&str]) = match i % 3 {
                    0 => (9.0, &[]),
                    1 => (6.0, &["结果未标注单位", "没有写出计算过程"][..]),
                    _ => (3.0, &["没有写出计算过程", "公式使用错误"][..]),
                };
                let details = vec![
                    detail("Q1", 1, QuestionType::Choice, if i % 4 == 0 { 0.0 } else { 5.0 }, 5.0, if i % 4 == 0 { &["选项判断错误"][..] } else { &[] }),
                    detail("Q2", 2, QuestionType::Short, q2, 10.0, missed),
                ];
                StudentResult {
                    submission_id: format!("s{i}"),
                    name: format!("学生{}", i + 1),
                    exam_no: format!("{:04}", i + 1),
                    details: details.clone(),
                    total: details.iter().map(|d| d.score).sum(),
                    full_total: 15.0,
                    ..Default::default()
                }
            })
            .collect();
        paper::aggregate("paper-ui-test", "高二化学单元测验", &results, None)
    }

    #[test]
    fn analysis_page_renders_empty_state_and_report() {
        hs::install();
        let dir = temp_dir("states");
        let mut app = GradingApp::new_with(eframe::egui::Context::default(), dir.clone(), StoreSource::Explicit);
        let ui = AppWin::new().unwrap();
        ui.show().unwrap();
        ui.set_page(6);

        // ① 没有报告：说明原因并给出「去整卷阅卷」。
        enter(&ui, &mut app);
        let empty = hs::render(&ui, "analysis-empty-headless");
        assert!(page(&ui).get_has_report() == false);
        assert!(hs::count_near(&empty, ACCENT, 30) > 1000, "「去整卷阅卷」按钮没有画出来");
        assert_eq!(hs::count_near(&empty, WARNING_SOFT, 3), 0, "没有报告时不应出现数据警告");

        // ② 有报告：说明条、教学建议、失分点、分层统计、分数分布都要出现。
        app.last_report = Some(sample_report());
        let stats = app.last_report.as_ref().unwrap().stats.clone();
        enter(&ui, &mut app);
        assert!(page(&ui).get_has_report());
        let advice = analysis::build_teaching_advice(&stats);
        assert!(!advice.is_empty(), "样本充足且有薄弱题型，核心逻辑应给出教学建议");
        assert_eq!(page(&ui).get_advices().row_count(), advice.len(), "界面上的建议条数应与核心逻辑算出的一致");
        assert!(page(&ui).get_losses().row_count() >= 3, "应列出三个失分点");
        assert_eq!(page(&ui).get_types().row_count(), 2, "应按题型分成两行");
        assert_eq!(page(&ui).get_dists().row_count(), 5, "分数分布应有五个区间");
        let report = hs::render(&ui, "analysis-report-headless");
        assert!(hs::count_near(&report, WARNING, 30) > 200, "说明条的警告色文字没有画出来");
        assert!(hs::count_near(&report, ACCENT, 30) > 200, "分数分布的「█」条没有画出来");
        // 每条建议前的徽章按严重程度着色：有哪一级，图里就应有哪一级的底色；没有的级别不应出现。
        let has = |sev: analysis::AdviceSeverity| advice.iter().any(|a| a.severity == sev);
        for (level, color, name) in [(analysis::AdviceSeverity::High, DANGER_SOFT, "优先"), (analysis::AdviceSeverity::Medium, WARNING_SOFT, "关注"), (analysis::AdviceSeverity::Low, ACCENT_SOFT, "参考")] {
            // 只看内容区（侧栏的当前页高亮也用主题浅色），并且只数足够长的实色游程，排除文字抗锯齿的零星像素。
            let n = hs::solid_runs(&report, color, 3, (208, 64, 1280, 826), 12);
            if has(level) {
                assert!(n >= 8, "有「{name}」级建议，但没有画出对应颜色的徽章");
            } else {
                assert_eq!(n, 0, "没有「{name}」级建议，却出现了这种颜色的徽章");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
