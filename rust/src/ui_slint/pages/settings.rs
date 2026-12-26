//! 设置页。

use super::super::{generated, notice, SharedState, AppWin};
use crate::model::*;
use crate::services::store;
use crate::ui::GradingApp;
use slint::{ComponentHandle, Global};
use std::cell::RefCell;
use std::sync::mpsc;

fn page(ui: &AppWin) -> generated::SettingsPage<'_> {
    generated::SettingsPage::get(ui)
}

/// 读取表单并写入设置。数值解析失败时返回中文原因，不会把非法输入当成 0。
fn read_form(app: &mut GradingApp, ui: &AppWin) -> Result<(), String> {
    let p = page(ui);
    let parse = |what: &str, raw: &str| -> Result<f64, String> {
        raw.trim().parse::<f64>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("{what} 填的不是数字：{raw:?}"))
    };
    let provider = PROVIDER_PRESETS.get(p.get_s_provider().max(0) as usize).map(|x| x.id).unwrap_or(ProviderId::Deepseek);
    let mut ai = app.db.settings.ai.clone();
    ai.provider = provider;
    ai.base_url = p.get_s_base_url().trim().to_string();
    if ai.base_url.is_empty() {
        return Err("API 地址不能为空".into());
    }
    ai.api_key = p.get_s_api_key().to_string();
    ai.model = p.get_s_model().trim().to_string();
    if ai.model.is_empty() {
        return Err("模型名称不能为空".into());
    }
    ai.max_tokens = parse("max_tokens", p.get_max_tokens_text().as_str())? as u32;
    ai.temperature = parse("temperature", p.get_temperature_text().as_str())?;
    ai.timeout_ms = parse("超时", p.get_timeout_text().as_str())? as u64;
    if ai.timeout_ms < 1000 {
        return Err("超时至少 1000 毫秒".into());
    }
    ai.disable_thinking = p.get_s_disable_thinking();
    app.db.settings.ai = ai;

    let ad = &mut app.db.settings.auto_defaults;
    ad.mode = match p.get_s_auto_mode() {
        0 => GradingMode::Trial,
        1 => GradingMode::Steady,
        2 => GradingMode::Standard,
        _ => GradingMode::Top,
    };
    ad.throttle_ms = parse("操作间隔", p.get_throttle_text().as_str())? as u64;
    ad.max_papers = parse("连续处理上限", p.get_max_papers_text().as_str())? as u32;
    app.db.settings.general.export_dir = p.get_s_export_dir().trim().to_string();
    Ok(())
}

/// 把设置填进表单。只在进入页面与保存之后调用，不在定时同步里调用。
fn fill(ui: &AppWin, app: &GradingApp) {
    DATA_DIR.with(|c| *c.borrow_mut() = app.data_dir.display().to_string());
    let p = page(ui);
    let s = &app.db.settings;
    let idx = PROVIDER_PRESETS.iter().position(|x| x.id == s.ai.provider).unwrap_or(0) as i32;
    p.set_s_provider(idx);
    p.set_s_model(s.ai.model.clone().into());
    p.set_s_base_url(s.ai.base_url.clone().into());
    p.set_s_api_key(s.ai.api_key.clone().into());
    p.set_max_tokens_text(s.ai.max_tokens.to_string().into());
    p.set_temperature_text(s.ai.temperature.to_string().into());
    p.set_timeout_text(s.ai.timeout_ms.to_string().into());
    p.set_s_disable_thinking(s.ai.disable_thinking);
    p.set_s_auto_mode(match s.auto_defaults.mode {
        GradingMode::Trial => 0,
        GradingMode::Steady => 1,
        GradingMode::Standard => 2,
        GradingMode::Top => 3,
    });
    p.set_throttle_text(s.auto_defaults.throttle_ms.to_string().into());
    p.set_max_papers_text(s.auto_defaults.max_papers.to_string().into());
    p.set_s_export_dir(s.general.export_dir.clone().into());
    let info = store::app_info(&app.data_dir, app.store_source);
    p.set_s_data_info(format!("数据文件：{}（{}）", info.store_path, app.store_source.describe()).into());
    p.set_s_testing(app.settings.testing);
}

pub fn bind(ui: &AppWin, state: &SharedState) {
    page(ui).on_appearance_changed({
        let weak = ui.as_weak();
        let state = state.clone();
        move |style, mode| {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            let general = &mut app.db.settings.general;
            general.follow_system_theme = mode == 2;
            if !general.follow_system_theme {
                general.theme = if mode == 1 { Theme::Dark } else { Theme::Light };
            }
            general.theme_style = STYLE_KEYS[style.clamp(0, 2) as usize].to_string();
            super::super::sync_theme(&ui, &app);
            app.persist();
        }
    });

    page(ui).on_open_data_dir(move || {
        // 直接在系统文件管理器里打开，方便用户备份或迁移数据。
        let _ = std::process::Command::new("explorer.exe").arg(&data_dir_path()).spawn();
    });

    page(ui).on_provider_changed({
        let weak = ui.as_weak();
        move |idx| {
            if let (Some(ui), Some(preset)) = (weak.upgrade(), PROVIDER_PRESETS.get(idx.max(0) as usize)) {
                let p = page(&ui);
                p.set_s_base_url(preset.base_url.to_string().into());
                p.set_s_model(preset.default_model.to_string().into());
                p.set_s_disable_thinking(preset.disable_thinking);
            }
        }
    });

    page(ui).on_save_settings({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            match read_form(&mut app, &ui) {
                Ok(()) => {
                    app.persist();
                    app.log(LogLevel::Ok, "设置已保存");
                    fill(&ui, &app);
                    notice(&ui, "设置已保存", false);
                }
                Err(e) => {
                    notice(&ui, e.clone(), true);
                    app.log(LogLevel::Warn, format!("设置未保存：{e}"));
                }
            }
        }
    });

    page(ui).on_test_connection({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let p = page(&ui);
            let mut draft = state.borrow().db.settings.ai.clone();
            // 测试的是表单里当前的值，而不是上次保存的值。
            draft.base_url = p.get_s_base_url().trim().to_string();
            draft.model = p.get_s_model().trim().to_string();
            draft.api_key = p.get_s_api_key().to_string();
            if draft.base_url.is_empty() || draft.model.is_empty() {
                notice(&ui, "请先填写 API 地址和模型名称", true);
                return;
            }
            let mut app = state.borrow_mut();
            let (tx, rx) = mpsc::channel();
            app.settings.rx = Some(rx);
            app.settings.testing = true;
            app.settings.test_msg = None;
            drop(app);
            p.set_s_testing(true);
            p.set_s_test_msg("".into());
            let mut app = state.borrow_mut();
            app.log(LogLevel::Info, format!("开始测试 AI 连接：{} / {}", draft.base_url, draft.model));
            let ctx = app.ctx.clone();
            app.rt.spawn(async move {
                let r = crate::services::ai::test_connection(&draft).await;
                let _ = tx.send(r);
                ctx.request_repaint();
            });
        }
    });

    page(ui).on_pick_export_dir({
        let weak = ui.as_weak();
        move || {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                if let Some(ui) = weak.upgrade() {
                    page(&ui).set_s_export_dir(dir.display().to_string().into());
                }
            }
        }
    });

    page(ui).on_reset_usage({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let mut app = state.borrow_mut();
            app.db.usage_totals = TokenUsage::default();
            app.persist();
            drop(app);
            if let Some(ui) = weak.upgrade() {
                notice(&ui, "已重置用量统计", false);
            }
        }
    });
}

pub fn enter(ui: &AppWin, app: &mut GradingApp) {
    fill(ui, app);
}

pub fn tick(ui: &AppWin, app: &mut GradingApp) {
    // 取回"测试连接"的结果（离开页面也要取，否则状态会停在"测试中"）。
    let mut finished = Vec::new();
    if let Some(rx) = &app.settings.rx {
        while let Ok(r) = rx.try_recv() {
            finished.push(r);
        }
    }
    if finished.is_empty() && !app.settings.testing {
        return;
    }
    for r in finished {
        app.settings_on_result(r);
    }
    if ui.get_page() == 7 {
        let p = page(ui);
        p.set_s_testing(app.settings.testing);
        if let Some((_, msg)) = &app.settings.test_msg {
            p.set_s_test_msg(msg.clone().into());
        }
        let u = &app.db.usage_totals;
        p.set_usage_text(format!("当前累计 {} tok（提示 {} / 输出 {}）", u.total, u.prompt, u.completion).into());
    }
}

const STYLE_KEYS: [&str; 3] = ["indigo", "azure", "violet"];

thread_local! {
    static DATA_DIR: RefCell<String> = const { RefCell::new(String::new()) };
}

fn data_dir_path() -> String {
    DATA_DIR.with(|c| c.borrow().clone())
}
