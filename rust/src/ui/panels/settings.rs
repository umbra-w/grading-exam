//! 设置面板：结构、文案与间距对齐 Electron 版 `SettingsPanel.tsx` 的三张卡片。

use crate::model::*;
use crate::services::{ai, store};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets;
use crate::ui::GradingApp;
use eframe::egui::{self, Ui};
use std::sync::mpsc;

#[derive(Default)]
pub struct SettingsState {
    pub testing: bool,
    pub test_msg: Option<(bool, String)>,
    pub rx: Option<mpsc::Receiver<AICallResult>>,
    /// 草稿：原版是"改完点保存设置才落盘"，这里保持同样语义。
    pub draft: Option<AppSettings>,
}

impl GradingApp {
    pub fn settings_on_result(&mut self, r: AICallResult) {
        self.settings.testing = false;
        let msg = if r.ok {
            format!("连接成功（模型 {}，返回 {}）", r.diag.model, r.text.chars().take(40).collect::<String>())
        } else {
            format!("连接失败：{}", r.diag.raw_snippet.clone().or_else(|| r.diag.error_code.clone()).unwrap_or_else(|| "未知原因".into()))
        };
        self.settings.test_msg = Some((r.ok, msg.clone()));
        self.log(if r.ok { LogLevel::Ok } else { LogLevel::Error }, format!("AI 连接测试：{msg}"));
        if r.ok {
            self.db.usage_totals.add(&r.usage);
            self.persist();
        }
    }
}

/// 字段：标签在上、控件在下、5px 间距（`.field`）。
fn field(ui: &mut Ui, p: &Palette, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        widgets::field_label(ui, p, label);
        add(ui);
    });
}

pub fn show(app: &mut GradingApp, ui: &mut egui::Ui) {
    let p = theme::palette(app.db.settings.general.theme);
    let mut results = Vec::new();
    if let Some(rx) = &app.settings.rx {
        while let Ok(r) = rx.try_recv() {
            results.push(r);
        }
    }
    for r in results {
        app.settings_on_result(r);
    }

    let cur_theme = app.db.settings.general.theme;
    let mut draft = app.settings.draft.take().unwrap_or_else(|| app.db.settings.clone());
    draft.general.theme = cur_theme;

    egui::ScrollArea::vertical().id_salt("settings-scroll").auto_shrink([false, false]).show(ui, |ui| {
        // ───────────────────────────── AI 服务
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "AI 服务");
            widgets::hint(ui, &p, "密钥仅保存在本机（grading-exam.json），不上传任何服务器。软件本身无后端。");
            ui.add_space(10.0);

            // grid2: 供应商预设 / 模型名称
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(2, |cols| {
                let c0 = &mut cols[0];
                field(c0, &p, "供应商预设", |ui| {
                    let cur = provider_preset(draft.ai.provider);
                    let mut changed_to: Option<ProviderId> = None;
                    let w = ui.available_width();
                    widgets::combo(ui, &p, "provider-preset", cur.label, w, |ui| {
                        for preset in PROVIDER_PRESETS {
                            if ui.selectable_label(draft.ai.provider == preset.id, preset.label).clicked() && draft.ai.provider != preset.id {
                                changed_to = Some(preset.id);
                            }
                        }
                    });
                    if let Some(id) = changed_to {
                        let pr = provider_preset(id);
                        draft.ai.provider = id;
                        draft.ai.base_url = pr.base_url.to_string();
                        draft.ai.model = pr.default_model.to_string();
                        draft.ai.disable_thinking = pr.disable_thinking;
                        app.log(LogLevel::Info, format!("已切换供应商预设：{}（{}）", pr.label, pr.default_model));
                    }
                    widgets::sub_label(
                        ui,
                        &p,
                        if cur.vision { "该预设 支持图片输入" } else { "该预设 不支持图片输入（截图评分会失败）" },
                    );
                });
                let c1 = &mut cols[1];
                field(c1, &p, "模型名称", |ui| {
                    let w = ui.available_width();
                    widgets::text_input(ui, &p, &mut draft.ai.model, "", w);
                    widgets::sub_label(ui, &p, "截图评分需选用视觉模型，如 gpt-4o、qwen-vl 系列、glm-4v 等");
                });
            });
            ui.add_space(8.0);

            let full = ui.available_width();
            field(ui, &p, "API 地址", |ui| {
                widgets::text_input(ui, &p, &mut draft.ai.base_url, "", full);
            });
            field(ui, &p, "API Key", |ui| {
                ui.horizontal(|ui| {
                    widgets::password_input(ui, &p, &mut draft.ai.api_key, "sk-...", full);
                });
            });

            // grid3: max_tokens / temperature / 超时
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(3, |cols| {
                field(&mut cols[0], &p, "max_tokens", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut draft.ai.max_tokens, w, 128.0, Some((256.0, 128_000.0)));
                    widgets::sub_label(ui, &p, "默认 8000；给太小会导致正文为空");
                });
                field(&mut cols[1], &p, "temperature", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut draft.ai.temperature, w, 0.05, Some((0.0, 2.0)));
                    widgets::sub_label(ui, &p, "评分任务建议 0.1");
                });
                field(&mut cols[2], &p, "超时（毫秒）", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut draft.ai.timeout_ms, w, 1000.0, Some((5_000.0, 600_000.0)));
                });
            });
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.add_space(2.0);

            // 关闭思考模式
            ui.horizontal(|ui| {
                ui.checkbox(&mut draft.ai.disable_thinking, "");
                widgets::field_label(ui, &p, "关闭思考模式");
                widgets::sub_label(ui, &p, "DeepSeek v4 / 国产推理模型必须开启，否则思考耗尽 token 导致正文为空");
            });
            ui.add_space(10.0);

            // 保存 / 测试
            ui.horizontal(|ui| {
                if widgets::primary_button(ui, &p, "保存设置", true).clicked() {
                    draft.general.theme = app.db.settings.general.theme;
                    app.db.settings = draft.clone();
                    app.persist();
                    app.toast(true, "设置已保存");
                    app.log(LogLevel::Ok, "设置已保存");
                }
                let can_test = !app.settings.testing;
                if widgets::secondary_button_enabled(ui, &p, if app.settings.testing { "测试中…" } else { "测试连接" }, can_test).clicked() {
                    app.settings.testing = true;
                    app.settings.test_msg = None;
                    let cfg = draft.ai.clone();
                    let (tx, rx) = mpsc::channel();
                    app.settings.rx = Some(rx);
                    let ctx = app.ctx.clone();
                    app.rt.spawn(async move {
                        let r = ai::test_connection(&cfg).await;
                        let _ = tx.send(r);
                        ctx.request_repaint();
                    });
                    app.log(LogLevel::Info, "开始测试 AI 连接…");
                }
                if let Some((ok, msg)) = &app.settings.test_msg {
                    ui.add(egui::Label::new(egui::RichText::new(msg).size(11.5).color(if *ok { p.ok_text } else { p.err_text })).wrap());
                }
            });
        });
        ui.add_space(16.0);

        // ───────────────────────────── 自动化与合规
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "自动化与合规");
            widgets::hint(ui, &p, "仅限用户自有账号、自有平台、已获授权场景使用。无人值守模式须显式确认，并自行承担平台风控风险。");
            ui.add_space(10.0);
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(3, |cols| {
                field(&mut cols[0], &p, "默认批阅模式", |ui| {
                    let mode = draft.auto_defaults.mode;
                    let label = match mode {
                        GradingMode::Standard => "标准模式（仅 AI 评分，不填分）",
                        GradingMode::Steady => "稳健模式（人工确认后填分）",
                        GradingMode::Top => "顶尖模式（全自动，风险自负）",
                        GradingMode::Trial => "试运行模式（试改 1 份，绝不提交）",
                    };
                    let w = ui.available_width();
                    widgets::combo(ui, &p, "auto-mode", label, w, |ui| {
                        for (m, l) in [
                            (GradingMode::Standard, "标准模式（仅 AI 评分，不填分）"),
                            (GradingMode::Steady, "稳健模式（人工确认后填分）"),
                            (GradingMode::Top, "顶尖模式（全自动，风险自负）"),
                            (GradingMode::Trial, "试运行模式（试改 1 份，绝不提交）"),
                        ] {
                            if ui.selectable_label(mode == m, l).clicked() {
                                draft.auto_defaults.mode = m;
                            }
                        }
                    });
                    widgets::sub_label(ui, &p, "默认稳健模式；顶尖模式须显式开启");
                });
                field(&mut cols[1], &p, "操作间隔（毫秒）", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut draft.auto_defaults.throttle_ms, w, 50.0, Some((200.0, 30_000.0)));
                    widgets::sub_label(ui, &p, "节流以降低平台风控概率");
                });
                field(&mut cols[2], &p, "连续处理上限（0 = 不限）", |ui| {
                    let w = ui.available_width();
                    widgets::number_box(ui, &p, &mut draft.auto_defaults.max_papers, w, 1.0, Some((0.0, 10_000.0)));
                });
            });
        });
        ui.add_space(16.0);

        // ───────────────────────────── 数据与用量
        widgets::card(ui, &p, |ui| {
            widgets::card_title(ui, &p, "数据与用量");
            let full = ui.available_width();
            field(ui, &p, "导出目录", |ui| {
                ui.horizontal(|ui| {
                    let w = (full - 92.0).max(120.0);
                    widgets::text_input(ui, &p, &mut draft.general.export_dir, "未设置（默认使用 <数据目录>/exports）", w);
                    if widgets::secondary_button(ui, &p, "选择…").clicked() {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            draft.general.export_dir = dir.display().to_string();
                        }
                    }
                });
            });
            ui.horizontal(|ui| {
                if widgets::secondary_button(ui, &p, "重置用量统计").clicked() {
                    app.db.usage_totals = TokenUsage::default();
                    app.persist();
                    app.log(LogLevel::Info, "已重置 Token 用量统计");
                }
                widgets::sub_label(ui, &p, "本机累计 token 与估算成本，可随时清零");
                let u = &app.db.usage_totals;
                widgets::sub_label(ui, &p, &format!("当前：总 {} tok（提示 {} / 输出 {}）", u.total, u.prompt, u.completion));
            });
            ui.add_space(6.0);
            let info = store::app_info(&app.data_dir, app.store_source);
            widgets::sub_label(ui, &p, &format!("数据文件：{}（{}）", info.store_path, app.store_source.describe()));
        });
        ui.add_space(8.0);
    });

    app.settings.draft = Some(draft);
}
