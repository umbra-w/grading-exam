//! 视觉主题：逐值对齐 Electron 版 `src/renderer/styles.css` 的 Windows 11 Fluent 设计令牌。

use crate::model::Theme;
use eframe::egui;
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: egui::Color32,
    pub bg_deep: egui::Color32,
    pub panel: egui::Color32,
    pub panel_soft: egui::Color32,
    pub border: egui::Color32,
    pub border_strong: egui::Color32,
    /// rgba(0,0,0,.08) 的近似实色
    pub text: egui::Color32,
    pub text_mid: egui::Color32,
    pub text_dim: egui::Color32,
    pub accent: egui::Color32,
    pub accent_deep: egui::Color32,
    pub accent_soft: egui::Color32,
    pub accent_line: egui::Color32,
    pub ok: egui::Color32,
    pub ok_soft: egui::Color32,
    pub ok_text: egui::Color32,
    pub warn: egui::Color32,
    pub warn_soft: egui::Color32,
    pub warn_text: egui::Color32,
    pub err: egui::Color32,
    pub err_soft: egui::Color32,
    pub err_text: egui::Color32,
    pub input_bg: egui::Color32,
    pub hover: egui::Color32,
    pub nav_active_bg: egui::Color32,
    pub shadow_soft: egui::Color32,
    pub shadow_strong: egui::Color32,
}

const fn rgb(hex: u32) -> egui::Color32 {
    egui::Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub fn palette(theme: Theme) -> Palette {
    match theme {
        Theme::Light => Palette {
            bg: rgb(0xf3f3f3),
            bg_deep: rgb(0xe8e8e8),
            panel: rgb(0xffffff),
            panel_soft: rgb(0xfafafa),
            border: rgb(0xe6e6e6),
            border_strong: rgb(0xd6d6d6),
            text: rgb(0x1b1b1b),
            text_mid: rgb(0x5c5c5c),
            text_dim: rgb(0x888888),
            accent: rgb(0x2563eb),
            accent_deep: rgb(0x1d4ed8),
            accent_soft: rgb(0xeff6ff),
            accent_line: rgb(0xbfdbfe),
            ok: rgb(0x0f7b0f),
            ok_soft: rgb(0xecfdf5),
            ok_text: rgb(0x0e6b0e),
            warn: rgb(0xb45309),
            warn_soft: rgb(0xfef3c7),
            warn_text: rgb(0x92400e),
            err: rgb(0xc42b1c),
            err_soft: rgb(0xfef2f2),
            err_text: rgb(0x991b1b),
            input_bg: rgb(0xffffff),
            hover: rgb(0xfafafa),
            nav_active_bg: rgb(0xffffff),
            shadow_soft: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 14),
            shadow_strong: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 24),
        },
        Theme::Dark => Palette {
            bg: rgb(0x1f1f1f),
            bg_deep: rgb(0x161616),
            panel: rgb(0x2b2b2b),
            panel_soft: rgb(0x323232),
            border: rgb(0x3a3a3a),
            border_strong: rgb(0x4b4b4b),
            text: rgb(0xf3f3f3),
            text_mid: rgb(0xcccccc),
            text_dim: rgb(0x8e8e8e),
            accent: rgb(0x38bdf8),
            accent_deep: rgb(0x0ea5e9),
            accent_soft: rgb(0x162c38),
            accent_line: rgb(0x2c5368),
            ok: rgb(0x34d399),
            ok_soft: rgb(0x173328),
            ok_text: rgb(0x6ee7b7),
            warn: rgb(0xfbbf24),
            warn_soft: rgb(0x3a2c16),
            warn_text: rgb(0xfde68a),
            err: rgb(0xf87171),
            err_soft: rgb(0x3a2222),
            err_text: rgb(0xfca5a5),
            input_bg: rgb(0x2b2b2b),
            hover: rgb(0x323232),
            nav_active_bg: rgb(0x2b2b2b),
            shadow_soft: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 70),
            shadow_strong: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 110),
        },
    }
}

/// 自定义"加粗"字族：egui 默认不合成粗体，这里把 Segoe UI Semibold / 微软雅黑粗体
/// 作为独立字族，供标题、标签、强调文字使用，外观对齐 CSS 的 font-weight: 600。
pub fn bold_family() -> egui::FontFamily {
    egui::FontFamily::Name(Arc::from("bold"))
}

pub fn bold_text_color() -> egui::TextFormat {
    egui::TextFormat::default()
}

/// 加粗富文本。
pub fn strong(text: impl Into<String>, size: f32, color: egui::Color32) -> egui::RichText {
    egui::RichText::new(text).font(egui::FontId::new(size, bold_family())).color(color)
}

fn read_font(windir: &std::path::Path, names: &[&str], index: u32) -> Option<Vec<u8>> {
    for n in names {
        let p = windir.join("Fonts").join(n);
        if let Ok(bytes) = std::fs::read(&p) {
            let _ = index;
            return Some(bytes);
        }
    }
    None
}

/// 挂载系统字体：Segoe UI / 微软雅黑 / 符号与 Emoji 回退。
/// Segoe UI Semibold + 微软雅黑粗体组成 "bold" 字族；标题、标签用它。
pub fn setup_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};
    let mut fonts = FontDefinitions::default();
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let windir = std::path::PathBuf::from(windir);

    let mut add = |family: FontFamily, name: &str, bytes: Vec<u8>, index: u32| {
        let data = FontData::from_blob(Arc::new(bytes), index);
        fonts.font_data.insert(name.to_string(), Arc::new(data));
        fonts.families.entry(family).or_default().push(name.to_string());
    };

    // 拉丁界面字体（放在比例字体链最前，与 CSS 的 Segoe UI 栈一致）
    let ui = read_font(&windir, &["SegUIVar.ttf", "segoeui.ttf"], 0);
    // Segoe UI Variable 是可变字体，默认实例是 Regular；放进粗体字族会让拉丁文标题"名为粗体、实为常规"。
    // 因此粗体字族优先取静态的 Segoe UI Semibold，中文取微软雅黑粗体。
    let ui_bold = read_font(&windir, &["seguisb.ttf", "segoeuib.ttf", "segoeui.ttf"], 0);
    // 中文回退
    let cjk = read_font(&windir, &["msyh.ttc", "msyh.ttf", "simhei.ttf", "simsun.ttc", "Deng.ttf"], 0);
    let cjk_bold = read_font(&windir, &["msyhbd.ttc", "simhei.ttf", "msyh.ttc"], 0);
    // 符号 / Emoji（原版侧栏图标 ❐ ▤ ▦ ◈ ✎ ☑ ◔ ⚙ 与按钮里的 emoji）
    let sym = read_font(&windir, &["seguisym.ttf", "SegUISym.ttf"], 0);
    let emoji = read_font(&windir, &["seguiemj.ttf", "SegUIEmj.ttf"], 0);
    let mono = read_font(&windir, &["CascadiaMono.ttf", "consola.ttf", "lucon.ttf"], 0);

    let mut any = false;
    if let Some(b) = ui {
        add(FontFamily::Proportional, "segoe-ui", b, 0);
        any = true;
    }
    if let Some(b) = cjk.clone() {
        add(FontFamily::Proportional, "cjk-ui", b, 0);
        any = true;
    }
    if let Some(b) = sym.clone() {
        add(FontFamily::Proportional, "segoe-sym", b, 0);
    }
    if let Some(b) = emoji.clone() {
        add(FontFamily::Proportional, "segoe-emoji", b, 0);
    }
    if let Some(b) = ui_bold {
        add(bold_family(), "segoe-ui-bold", b, 0);
    }
    if let Some(b) = cjk_bold.or(cjk.clone()) {
        add(bold_family(), "cjk-bold", b, 0);
    }
    if let Some(b) = sym.clone() {
        add(bold_family(), "segoe-sym-bold", b, 0);
    }
    if let Some(b) = emoji.clone() {
        add(bold_family(), "segoe-emoji-bold", b, 0);
    }
    if let Some(b) = mono {
        add(FontFamily::Monospace, "cascadia-mono", b, 0);
        any = true;
    }
    if let Some(b) = cjk {
        add(FontFamily::Monospace, "cjk-mono", b, 0);
    }
    if let Some(b) = sym {
        add(FontFamily::Monospace, "segoe-sym-mono", b, 0);
    }
    if let Some(b) = emoji {
        add(FontFamily::Monospace, "segoe-emoji-mono", b, 0);
    }
    if !any {
        eprintln!("警告：未找到系统界面/中文字体，界面可能显示为方框");
    }
    ctx.set_fonts(fonts);
}

/// 应用主题、圆角、字号与间距（对应 styles.css 的 :root 与控件规则）。
pub fn apply(ctx: &egui::Context, theme: Theme) {
    let p = palette(theme);
    let pref = match theme {
        Theme::Light => egui::ThemePreference::Light,
        Theme::Dark => egui::ThemePreference::Dark,
    };
    ctx.set_theme(pref);

    ctx.all_styles_mut(|style| {
        use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};
        style.visuals.dark_mode = theme == Theme::Dark;
        style.visuals.override_text_color = Some(p.text);
        style.visuals.panel_fill = p.bg;
        style.visuals.window_fill = p.panel;
        style.visuals.window_stroke = Stroke::new(1.0, p.border_strong);
        style.visuals.window_corner_radius = CornerRadius::same(8);
        style.visuals.menu_corner_radius = CornerRadius::same(6);
        style.visuals.extreme_bg_color = p.input_bg;
        style.visuals.faint_bg_color = p.panel_soft;
        style.visuals.selection.bg_fill = p.accent;
        style.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        style.visuals.warn_fg_color = p.warn_text;
        style.visuals.error_fg_color = p.err_text;
        style.visuals.hyperlink_color = p.accent;
        if theme == Theme::Dark {
            style.visuals.popup_shadow = egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: p.shadow_strong };
        } else {
            style.visuals.popup_shadow = egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: p.shadow_soft };
        }

        let r = CornerRadius::same(6);
        let r_small = CornerRadius::same(4);
        // 按钮 / 输入框：白底、1px 深一档描边、6px 圆角、无膨胀。
        style.visuals.widgets.inactive.bg_fill = p.panel;
        style.visuals.widgets.inactive.weak_bg_fill = p.panel;
        style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border_strong);
        style.visuals.widgets.inactive.corner_radius = r;
        style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
        style.visuals.widgets.inactive.expansion = 0.0;
        style.visuals.widgets.hovered.bg_fill = p.panel_soft;
        style.visuals.widgets.hovered.weak_bg_fill = p.panel_soft;
        style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
        style.visuals.widgets.hovered.corner_radius = r;
        style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);
        style.visuals.widgets.hovered.expansion = 0.0;
        style.visuals.widgets.active.bg_fill = p.bg_deep;
        style.visuals.widgets.active.weak_bg_fill = p.bg_deep;
        style.visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
        style.visuals.widgets.active.corner_radius = r;
        style.visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.text);
        style.visuals.widgets.active.expansion = 0.0;
        style.visuals.widgets.open.bg_fill = p.panel;
        style.visuals.widgets.open.weak_bg_fill = p.panel_soft;
        style.visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.border_strong);
        style.visuals.widgets.open.corner_radius = r;
        style.visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.text);
        style.visuals.widgets.open.expansion = 0.0;
        style.visuals.widgets.noninteractive.bg_fill = p.panel;
        style.visuals.widgets.noninteractive.weak_bg_fill = p.panel;
        // TextEdit / ComboBox / 分隔线都取这一档描边；用 border（#e6e6e6）在白卡片上几乎看不见，
        // 与原版 `--border-strong: rgba(0,0,0,.16)` 的输入框描边不符。
        style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border_strong);
        style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
        style.visuals.widgets.noninteractive.corner_radius = r;
        style.visuals.widgets.noninteractive.expansion = 0.0;

        // 字体：13px 正文，11px 说明，14.5px 标题，11.5px 等宽
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(14.5, bold_family())),
            (TextStyle::Monospace, FontId::new(11.5, FontFamily::Monospace)),
        ]
        .into();

        // 间距：对应 --r-sm 4px、按钮 padding 6px 14px、行间距 10px、字段间距 12px
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 4.5);
        style.spacing.interact_size = egui::vec2(36.0, 29.0);
        style.spacing.window_margin = egui::Margin::same(10);
        style.spacing.menu_margin = egui::Margin::same(4);
        style.spacing.indent = 16.0;
        style.spacing.combo_width = 150.0;
        style.spacing.text_edit_width = 200.0;
        // 滚动条：对应原版 `::-webkit-scrollbar`（8px 轨道、半透明灰细滑块、圆角）。
        // egui 非 floating 模式的滑块是不透明的文本色实心条，过于扎眼，这里改用细浮动样式。
        style.spacing.scroll.floating = true;
        style.spacing.scroll.bar_width = 10.0;
        style.spacing.scroll.floating_width = 4.0;
        style.spacing.scroll.floating_allocated_width = 8.0;
        style.spacing.scroll.bar_inner_margin = 4.0;
        style.spacing.scroll.bar_outer_margin = 0.0;
        style.spacing.scroll.handle_min_length = 36.0;
        style.spacing.scroll.dormant_handle_opacity = 0.28;
        let _ = r_small;
    });
}

/// 颜色→半透明辅助。
pub fn alpha(c: egui::Color32, a: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}
