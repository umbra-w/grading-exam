//! 通用 UI 组件：按 Electron 版 `styles.css` 的卡片 / 徽章 / 提示条 / 按钮 / 空状态重绘。

use super::theme::{self, Palette};
use eframe::egui::{self, Color32, CornerRadius, Margin, Response, RichText, Sense, Stroke, Ui};

pub fn strong(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    theme::strong(text, size, color)
}

/// 卡片：白底、1px 边框、8px 圆角、18×20 内边距、微投影（对齐 `.card`）。
pub fn card<R>(ui: &mut Ui, p: &Palette, f: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::NONE
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(20, 16))
        .shadow(egui::Shadow { offset: [0, 1], blur: 2, spread: 0, color: p.shadow_soft })
        .show(ui, f)
        .inner
}

/// 嵌套子卡片（考试面板的「一、答卷管理」等）：微调内边距，避免双层投影过重。
pub fn section_card<R>(ui: &mut Ui, p: &Palette, title: &str, badge_text: Option<&str>, f: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::NONE
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(strong(title, 14.0, p.text));
                if let Some(b) = badge_text {
                    badge_gray(ui, p, b);
                }
            });
            ui.add_space(4.0);
            f(ui)
        })
        .inner
}

/// 卡片标题（`.card > h2`：14.5px、600、下方 6px）。
pub fn card_title(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(strong(text, 14.5, p.text));
    ui.add_space(2.0);
}

/// 卡片提示段落（`.hint`：12px、dim、行高 1.6、下方 14px）。自动换行。
pub fn hint(ui: &mut Ui, p: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(p.text_dim)).wrap());
}

/// 表单说明（`.sub`：11px、dim、行高 1.5）。
pub fn sub_label(ui: &mut Ui, p: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(11.0).color(p.text_dim)).wrap());
}

/// 字段标签（`.field label`：12px、600、正文色）。
pub fn field_label(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(strong(text, 12.0, p.text));
}

/// 普通段落（结果区说明）。
pub fn paragraph(ui: &mut Ui, p: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(13.0).color(p.text)).wrap());
}

/// 结果区说明文字（dim 12px）。
pub fn dim_text(ui: &mut Ui, p: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(p.text_dim)).wrap());
}

/* ------------------------------------------------------------ 徽章 */

#[derive(Clone, Copy)]
pub enum BadgeKind {
    Default,
    Green,
    Amber,
    Gray,
    Blue,
    Slate,
    Red,
    Pink,
}

/// 状态徽章（`.badge`：11px 等宽、4px 圆角、2×8 内边距、细边框）。
pub fn badge_kind(ui: &mut Ui, p: &Palette, kind: BadgeKind, text: &str) -> Response {
    let (fg, bg, line) = match kind {
        BadgeKind::Default => (p.text_mid, p.bg_deep, Color32::TRANSPARENT),
        BadgeKind::Green => (p.ok_text, p.ok_soft, theme::alpha(p.ok, 52)),
        BadgeKind::Amber => (p.warn_text, p.warn_soft, theme::alpha(p.warn, 52)),
        BadgeKind::Gray => (p.text_dim, p.bg_deep, Color32::TRANSPARENT),
        BadgeKind::Blue => (p.accent_deep, p.accent_soft, p.accent_line),
        BadgeKind::Slate => (p.text_mid, p.bg_deep, Color32::TRANSPARENT),
        BadgeKind::Red => (p.err_text, p.err_soft, theme::alpha(p.err, 52)),
        BadgeKind::Pink => (p.err_text, p.err_soft, Color32::TRANSPARENT),
    };
    egui::Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0, line))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.label(RichText::new(text).font(egui::FontId::new(11.0, egui::FontFamily::Monospace)).color(fg));
        })
        .response
        .interact(Sense::hover())
}

/// 通用徽章（自定义前景/背景色，供复核原因等处使用）。
pub fn badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.label(RichText::new(text).font(egui::FontId::new(11.0, egui::FontFamily::Monospace)).color(fg));
        })
        .response
        .interact(Sense::hover())
}

pub fn ok_badge(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge_kind(ui, p, BadgeKind::Green, text)
}
pub fn warn_badge(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge_kind(ui, p, BadgeKind::Amber, text)
}
pub fn err_badge(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge_kind(ui, p, BadgeKind::Red, text)
}
pub fn info_badge(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge_kind(ui, p, BadgeKind::Blue, text)
}
pub fn badge_gray(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge_kind(ui, p, BadgeKind::Gray, text)
}
pub fn badge_slate(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge_kind(ui, p, BadgeKind::Slate, text)
}
pub fn badge_default(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge_kind(ui, p, BadgeKind::Default, text)
}

/* ------------------------------------------------------------ 按钮 */

fn button_with(ui: &mut Ui, text: &str, enabled: bool, fill: Color32, line: Color32, fg: Color32, bold: bool) -> Response {
    let rt = if bold { theme::strong(text, 13.0, fg) } else { RichText::new(text).size(13.0).color(fg) };
    let btn = egui::Button::new(rt).fill(fill).stroke(Stroke::new(1.0, line)).corner_radius(CornerRadius::same(6)).min_size(egui::vec2(0.0, 28.0));
    ui.add_enabled(enabled, btn)
}

/// 主按钮（`.primary`：accent 底、白字、600）。
pub fn primary_button(ui: &mut Ui, p: &Palette, text: &str, enabled: bool) -> Response {
    button_with(ui, text, enabled, p.accent, p.accent, Color32::WHITE, true)
}

/// 默认次按钮（白底、border-strong 描边、600 以内 500 字重）。
pub fn secondary_button(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    button_with(ui, text, true, p.panel, p.border_strong, p.text, false)
}

/// 可禁用的次按钮（禁用时自动降低不透明度）。
pub fn secondary_button_enabled(ui: &mut Ui, p: &Palette, text: &str, enabled: bool) -> Response {
    button_with(ui, text, enabled, p.panel, p.border_strong, p.text, false)
}

/// 危险按钮（`.danger`：err-soft 底、err-text 字、err 描边）。
pub fn danger_button(ui: &mut Ui, p: &Palette, text: &str, enabled: bool) -> Response {
    button_with(ui, text, enabled, p.err_soft, theme::alpha(p.err, 80), p.err_text, false)
}

/// 幽灵按钮（`.ghost`：透明底、accent 字）。
pub fn ghost_button(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    button_with(ui, text, true, Color32::TRANSPARENT, Color32::TRANSPARENT, p.accent, false)
}

/// 链接按钮（`.link-btn`：无边框、accent-deep 字）。
pub fn link_button(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    ui.add(egui::Button::new(RichText::new(text).size(12.5).color(p.accent_deep)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE).min_size(egui::vec2(0.0, 22.0)))
}

/// 拾取按钮：已拾取 = 绿底绿边；正在拾取 = 蓝底蓝边；未拾取 = 默认按钮。
pub fn pick_button(ui: &mut Ui, p: &Palette, text: &str, picked: bool, picking: bool, enabled: bool) -> Response {
    if picking {
        button_with(ui, text, enabled, p.accent_soft, p.accent, p.accent_deep, true)
    } else if picked {
        button_with(ui, text, enabled, p.ok_soft, p.ok, p.ok_text, true)
    } else {
        button_with(ui, text, enabled, p.panel, p.border_strong, p.text, false)
    }
}

/// 日志栏 / 顶栏小按钮（11px，2×8 内边距，4px 圆角）。
pub fn small_button(ui: &mut Ui, p: &Palette, text: &str, active: bool) -> Response {
    let (fill, line, fg) = if active { (p.accent_soft, p.accent_line, p.accent_deep) } else { (p.panel, p.border, p.text_mid) };
    let mut btn = egui::Button::new(RichText::new(text).size(11.0).color(fg))
        .fill(fill)
        .stroke(Stroke::new(1.0, line))
        .corner_radius(CornerRadius::same(4));
    // 11px 字体下压缩按钮内边距（默认 12×4.5 太高）
    btn = btn.min_size(egui::vec2(0.0, 20.0));
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = egui::vec2(8.0, 1.5);
        ui.add(btn)
    })
    .inner
}

/* ------------------------------------------------------------ 提示条 / 空状态 */

#[derive(Clone, Copy)]
pub enum NoticeKind {
    Info,
    Ok,
    Warn,
    Error,
}

/// 提示条（`.notice`：左侧 3px 色条 + 软色底、右侧圆角、12px 字、10×14 内边距）。
pub fn notice(ui: &mut Ui, p: &Palette, kind: NoticeKind, text: &str) {
    let (fg, bg, edge) = match kind {
        NoticeKind::Info => (p.accent_deep, p.accent_soft, p.accent),
        NoticeKind::Ok => (p.ok_text, p.ok_soft, p.ok),
        NoticeKind::Warn => (p.warn_text, p.warn_soft, p.warn),
        NoticeKind::Error => (p.err_text, p.err_soft, p.err),
    };
    let resp = egui::Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius { nw: 0, sw: 0, ne: 6, se: 6 })
        .inner_margin(Margin { left: 14, right: 12, top: 9, bottom: 9 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).size(12.0).color(fg)).wrap());
        })
        .response;
    // 左侧 3px 强调竖条
    let bar = egui::Rect::from_min_max(resp.rect.left_top(), egui::pos2(resp.rect.left() + 3.0, resp.rect.bottom()));
    ui.painter().rect_filled(bar, CornerRadius::same(0), edge);
    ui.add_space(2.0);
}

/// 空状态（`.empty-state`：居中、上下留白大、可选按钮）。返回按钮是否被点击。
pub fn empty_state(ui: &mut Ui, p: &Palette, glyph: Option<&str>, title: &str, desc: &str, button: Option<&str>) -> bool {
    let mut clicked = false;
    ui.add_space(22.0);
    ui.vertical_centered(|ui| {
        if let Some(g) = glyph {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), Sense::hover());
            // 居中：在父 ui 宽度中画方块
            let cx = ui.max_rect().center().x;
            let rect = egui::Rect::from_center_size(egui::pos2(cx, rect.center().y), egui::vec2(48.0, 48.0));
            ui.painter().rect_filled(rect, CornerRadius::same(6), p.bg_deep);
            ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, g, egui::FontId::proportional(22.0), p.text_mid);
            ui.add_space(4.0);
        }
        ui.label(strong(title, 14.0, p.text));
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(desc).size(12.0).color(p.text_dim)).wrap());
        if let Some(b) = button {
            ui.add_space(4.0);
            if secondary_button(ui, p, b).clicked() {
                clicked = true;
            }
        }
        ui.add_space(18.0);
    });
    clicked
}

/* ------------------------------------------------------------ 结果区 / 统计 */

/// 结果面板（`.result`：panel-soft 底、细边框、6px 圆角、14×16 内边距）。
pub fn result<R>(ui: &mut Ui, p: &Palette, f: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::NONE
        .fill(p.panel_soft)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            f(ui)
        })
        .inner
}

/// 结果区标题行：加粗标题 + 说明文字。
pub fn result_head(ui: &mut Ui, p: &Palette, title: &str, note: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(strong(title, 13.0, p.text));
        if !note.is_empty() {
            ui.label(RichText::new(note).size(12.0).color(p.text_dim));
        }
    });
    ui.add_space(3.0);
}

/// 警告细线（`.warn-line`：左 2px 警告色竖线 + 警告文字）。
pub fn warn_line(ui: &mut Ui, p: &Palette, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let resp = ui
        .scope(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for l in lines {
                ui.add(egui::Label::new(RichText::new(l).size(12.0).color(p.warn_text)).wrap());
            }
        })
        .response;
    let bar = egui::Rect::from_min_max(egui::pos2(resp.rect.left() - 8.0, resp.rect.top() + 2.0), egui::pos2(resp.rect.left() - 6.0, resp.rect.bottom()));
    ui.painter().rect_filled(bar, 0.0, p.warn);
}

/// 分数分布：按原版用「█」字符条展示，跨满分制可比、无额外图形依赖。
pub fn distribution_rows(ui: &mut Ui, p: &Palette, rows: &[crate::model::BucketCount]) {
    if rows.is_empty() {
        dim_text(ui, p, "暂无分布数据（还没有可用的成绩）");
        return;
    }
    for row in rows {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(RichText::new(&row.bucket).font(egui::FontId::monospace(11.5)).color(p.text));
            let blocks = "█".repeat(row.count.min(40));
            ui.label(RichText::new(blocks).font(egui::FontId::monospace(11.5)).color(p.text_dim));
            ui.label(RichText::new(format!("{} 人", row.count)).font(egui::FontId::monospace(11.5)).color(p.text));
        });
    }
}

/// 兼容旧名。
pub fn distribution_bars(ui: &mut Ui, p: &Palette, rows: &[crate::model::BucketCount]) {
    distribution_rows(ui, p, rows);
}

/// 日志级别颜色。
pub fn log_color(p: &Palette, level: crate::model::LogLevel) -> Color32 {
    use crate::model::LogLevel::*;
    match level {
        Info => p.text,
        Ok => p.ok_text,
        Warn => p.warn_text,
        Error => p.err_text,
    }
}

/// 日志级别标签（INFO / OK / WARN / ERR）。
pub fn log_tag(p: &Palette, level: crate::model::LogLevel) -> (&'static str, Color32, Color32) {
    use crate::model::LogLevel::*;
    match level {
        Info => ("INFO", p.accent_deep, p.accent_soft),
        Ok => ("OK", p.ok_text, p.ok_soft),
        Warn => ("WARN", p.warn_text, p.warn_soft),
        Error => ("ERR", p.err_text, p.err_soft),
    }
}

/// KV 行：dim 名 + 加粗等宽值（状态栏 / 元信息用）。
pub fn kv(ui: &mut Ui, p: &Palette, key: &str, value: &str) {
    ui.label(RichText::new(key).size(11.5).color(p.text_dim));
    ui.label(RichText::new(value).size(11.5).font(egui::FontId::monospace(11.5)).color(p.text));
}

/* ------------------------------------------------------------ 输入控件（对齐 CSS input / textarea 规则） */

/// 单行输入框：白底、7×11 内边距、6px 圆角、占位符 dim。
pub fn text_input(ui: &mut Ui, p: &Palette, value: &mut String, hint: &str, width: f32) -> Response {
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(RichText::new(hint).size(13.0).color(p.text_dim))
            .desired_width(width)
            .margin(Margin::symmetric(11, 6)),
    )
}

/// 密码输入框（`type=password`）。
pub fn password_input(ui: &mut Ui, p: &Palette, value: &mut String, hint: &str, width: f32) -> Response {
    ui.add(
        egui::TextEdit::singleline(value)
            .password(true)
            .hint_text(RichText::new(hint).size(13.0).color(p.text_dim))
            .desired_width(width)
            .margin(Margin::symmetric(11, 6)),
    )
}

/// 多行输入框（`textarea`：最小行高 72px、行距 1.6）。
pub fn text_area(ui: &mut Ui, p: &Palette, value: &mut String, hint: &str, rows: usize, width: f32) -> Response {
    ui.add(
        egui::TextEdit::multiline(value)
            .hint_text(RichText::new(hint).size(13.0).color(p.text_dim))
            .desired_rows(rows)
            .desired_width(width)
            .margin(Margin::symmetric(11, 7)),
    )
}

/// 等宽多行输入框（成绩粘贴区 / CSV）。
pub fn text_area_mono(ui: &mut Ui, p: &Palette, value: &mut String, hint: &str, rows: usize, width: f32) -> Response {
    ui.add(
        egui::TextEdit::multiline(value)
            .font(egui::TextStyle::Monospace)
            .hint_text(RichText::new(hint).font(egui::FontId::monospace(11.5)).color(p.text_dim))
            .desired_rows(rows)
            .desired_width(width)
            .margin(Margin::symmetric(11, 7)),
    )
}

/// 外观为白底描边输入框的数值控件（`<input type=number>`）：包一层 Frame 的 DragValue。
pub fn number_box<T: egui::emath::Numeric>(
    ui: &mut Ui,
    _p: &Palette,
    value: &mut T,
    width: f32,
    speed: f64,
    range: Option<(f64, f64)>,
) -> Response {
    // DragValue 自身就是一个带底色和描边的 Button；再包一层 Frame 会出现"框中框"。
    // 这里只调内边距与高度，让它与 text_input 的 7×11 内边距、6px 圆角对齐。
    ui.scope(|ui| {
        ui.set_width(width.max(28.0));
        ui.spacing_mut().button_padding = egui::vec2(10.0, 5.5);
        let mut inner = egui::DragValue::new(value).speed(speed);
        if let Some((lo, hi)) = range {
            inner = inner.range(lo..=hi);
        }
        ui.add(inner)
    })
    .inner
}

/// 下拉选择框外观的 ComboBox（`select`）。
pub fn combo<'a>(ui: &mut Ui, p: &Palette, id: impl std::hash::Hash + std::fmt::Debug, selected: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(RichText::new(selected).size(13.0).color(p.text))
        .width(width)
        .show_ui(ui, add);
}

/// 分段控件（`.segmented`）：深底槽 + 2px 间隙 + 激活项白底蓝字。
pub fn segmented(ui: &mut Ui, p: &Palette, items: &[&str], selected: usize) -> Option<usize> {
    let mut clicked = None;
    egui::Frame::NONE
        .fill(p.bg_deep)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 0.0);
            ui.horizontal(|ui| {
                for (i, item) in items.iter().enumerate() {
                    let active = i == selected;
                    let (fg, fill, line) = if active { (p.accent_deep, p.panel, p.border) } else { (p.text_mid, Color32::TRANSPARENT, Color32::TRANSPARENT) };
                    let text = if active { theme::strong(*item, 12.0, fg) } else { RichText::new(*item).size(12.0).color(fg) };
                    let mut btn = egui::Button::new(text).fill(fill).stroke(Stroke::new(1.0, line)).corner_radius(CornerRadius::same(4));
                    btn = btn.min_size(egui::vec2(0.0, 24.0));
                    let r = ui.scope(|ui| {
                        ui.spacing_mut().button_padding = egui::vec2(12.0, 3.0);
                        ui.add(btn)
                    }).inner;
                    if r.clicked() {
                        clicked = Some(i);
                    }
                }
            });
        });
    clicked
}

/// 小标签胶囊（导航未读数等）。
pub fn pill(ui: &mut Ui, _p: &Palette, text: &str, fg: Color32, bg: Color32) -> Response {
    badge(ui, text, fg, bg)
}

/// 供旧面板过渡用的占位（新界面不再使用页头大标题）。
#[allow(dead_code)]
pub fn page_header(_ui: &mut Ui, _p: &Palette, _title: &str, _desc: &str) {}
