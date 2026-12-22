//! 学情分析：结构、文案对齐 Electron 版 `AnalysisPanel.tsx`（单张卡片 + notice + 指标条 + 四个 result 区）。

use crate::core::analysis::{self, AdviceSeverity};
use crate::services::{export, store};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self, BadgeKind};
use crate::ui::GradingApp;
use eframe::egui::{self, Ui};

#[derive(Default)]
pub struct AnalysisState {
    pub export_msg: Option<(bool, String)>,
}

fn fmt_time(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    let report = app.last_report.clone().or_else(|| app.paper.report.clone());

    let Some(report) = report else {
        egui::ScrollArea::vertical().id_salt("analysis-scroll").auto_shrink([false, false]).show(ui, |ui| {
            widgets::card(ui, &p, |ui| {
                widgets::card_title(ui, &p, "学情分析");
                let go = widgets::empty_state(
                    ui,
                    &p,
                    None,
                    "还没有可分析的整卷数据",
                    "整卷阅卷负责产出数据，学情分析负责解读它。请先在「整卷阅卷」里定义题目、录入成绩并汇总，这里就会出现失分点排序、教学建议与报告导出。",
                    Some("去整卷阅卷"),
                );
                if go {
                    app.page = crate::ui::Page::Paper;
                }
            });
        });
        return;
    };

    let st = &report.stats;
    egui::ScrollArea::vertical().id_salt("analysis-scroll").auto_shrink([false, false]).show(ui, |ui| {
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "学情分析");
            widgets::notice(
                ui,
                &p,
                widgets::NoticeKind::Warn,
                "本页是对「整卷阅卷」汇总结果的解读，指标口径与该页一致（及格线按归一化得分率 60%）。客观题与主观题的判定方式不同，这里不把它们合并成一个总体准确率。",
            );
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                widgets::badge_default(ui, &p, &report.paper_title);
                widgets::dim_text(ui, &p, &format!("{} · {} 人", analysis::advice_summary(st), st.count));
                ui.add_space((ui.available_width() - 280.0).max(0.0));
                if widgets::secondary_button(ui, &p, "回到整卷阅卷").clicked() {
                    app.page = crate::ui::Page::Paper;
                }
                if widgets::secondary_button_enabled(ui, &p, "导出学情报告（Markdown）", true).clicked() {
                    let dir = store::export_dir(&app.db.settings, &app.data_dir);
                    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
                    let title = crate::core::exam::safe_file_name(&format!("{}_学情分析", if report.paper_title.trim().is_empty() { "整卷" } else { &report.paper_title }));
                    let path = dir.join(format!("{title}-{stamp}.md"));
                    match export::export_markdown(&report, &path) {
                        Ok(pth) => {
                            app.analysis.export_msg = Some((true, format!("已导出：{}", pth.display())));
                            app.log(crate::model::LogLevel::Ok, format!("学情分析报告已导出：{}", pth.display()));
                        }
                        Err(e) => {
                            app.analysis.export_msg = Some((false, format!("导出失败：{e}")));
                            app.log(crate::model::LogLevel::Error, format!("导出失败：{e}"));
                        }
                    }
                }
            });
            if let Some((ok, msg)) = &app.analysis.export_msg {
                widgets::dim_text(ui, &p, &format!("{}（{}）", msg, if *ok { "成功" } else { "失败" }));
            }
            ui.add_space(4.0);

            // 数据问题必须先摆出来
            let problems = analysis::describe_stats_problems(st);
            if !problems.is_empty() {
                let mut lines = vec!["⚠️ 本次数据存在问题：".to_string()];
                lines.extend(problems.iter().map(|x| format!("• {x}")));
                widgets::warn_line(ui, &p, &lines);
                ui.add_space(6.0);
            }

            // 教学建议
            widgets::result(ui, &p, |ui| {
                widgets::result_head(ui, &p, "教学建议", "每条都附带数据依据");
                let advice = analysis::build_teaching_advice(st);
                if advice.is_empty() {
                    widgets::dim_text(ui, &p, "暂无教学建议（样本不足或未触发规则）。");
                }
                for a in &advice {
                    let kind = match a.severity {
                        AdviceSeverity::High => BadgeKind::Red,
                        AdviceSeverity::Medium => BadgeKind::Amber,
                        AdviceSeverity::Low => BadgeKind::Default,
                    };
                    let label = match a.severity {
                        AdviceSeverity::High => "优先",
                        AdviceSeverity::Medium => "关注",
                        AdviceSeverity::Low => "参考",
                    };
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        widgets::badge_kind(ui, &p, kind, label);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(theme::strong(&a.title, 13.0, p.text));
                            ui.add(egui::Label::new(egui::RichText::new(&a.detail).size(12.5).color(p.text)).wrap());
                            ui.label(egui::RichText::new(format!("依据：{}", a.evidence)).font(egui::FontId::monospace(11.5)).color(p.text_dim));
                        });
                    });
                    ui.add_space(4.0);
                }
            });
            ui.add_space(10.0);

            // 失分点排行
            widgets::result(ui, &p, |ui| {
                widgets::result_head(ui, &p, "失分点排行", "按出现次数；同一次作答里的重复失分点只计一次");
                if st.loss_ranking.is_empty() {
                    widgets::dim_text(
                        ui,
                        &p,
                        "本次没有失分点记录。整卷手工录入的成绩没有逐点判定，因此不会产生失分点——需要通过 AI 批改（单题面板）或答卷图片识别才会有这类数据。",
                    );
                }
                for l in st.loss_ranking.iter().take(20) {
                    ui.horizontal(|ui| {
                        ui.label(&l.point);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(egui::RichText::new(if st.count > 0 { format!("{:.0}%", l.count as f64 / st.count as f64 * 100.0) } else { "—".into() }).size(12.0).color(p.text_dim));
                            ui.add_space(10.0);
                            ui.label(egui::RichText::new(format!("{} 次", l.count)).font(egui::FontId::monospace(11.5)).color(p.text));
                        });
                    });
                }
            });
            ui.add_space(10.0);

            // 分层统计
            widgets::result(ui, &p, |ui| {
                widgets::result_head(ui, &p, "分层统计", "只含本次实际出现过的题型");
                egui::Grid::new("analysis-bytype").num_columns(4).spacing([22.0, 5.0]).show(ui, |ui| {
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
                ui.add_space(4.0);
                widgets::dim_text(ui, &p, &format!("样本量下限 {} 份：低于它时得分率的随机波动大于真实的班级差异，因此不给教学结论。", analysis::MIN_SAMPLE_FOR_CONCLUSION));
            });
            ui.add_space(10.0);

            // 分数分布
            widgets::result(ui, &p, |ui| {
                widgets::result_head(ui, &p, "分数分布", "按得分率分箱，跨满分制可比");
                widgets::distribution_rows(ui, &p, &st.distribution);
            });
            ui.add_space(2.0);
            widgets::dim_text(ui, &p, &format!("报告生成于 {}", fmt_time(report.generated_at)));
        });
        ui.add_space(8.0);
    });
}

#[allow(dead_code)]
fn _unused(_: &mut Ui, _: &Palette) {}
