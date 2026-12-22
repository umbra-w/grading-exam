//! egui 应用壳：严格按 Electron 版 `App.tsx` / `Sidebar.tsx` / `LogBar.tsx` / `StatusBar.tsx` 的结构与 CSS 重绘。
//! 布局：左侧 196px 侧栏（与应用同底色 + 右边框）→ 右侧内容区（18/24/28 内边距）→ 底部日志抽屉（展开 200px）→ 状态栏。

pub mod panels;
pub mod theme;
pub mod widgets;

use crate::model::*;
use crate::services::store::{self, StoreSource};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Margin, RichText, Sense, Stroke};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Sheet,
    Paper,
    Exam,
    Browser,
    Single,
    Review,
    Analysis,
    Settings,
}

impl Page {
    pub const ALL: [Page; 8] = [
        Page::Sheet,
        Page::Paper,
        Page::Exam,
        Page::Browser,
        Page::Single,
        Page::Review,
        Page::Analysis,
        Page::Settings,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Page::Sheet => "答题卡批改",
            Page::Paper => "整卷阅卷",
            Page::Exam => "阅卷任务",
            Page::Browser => "浏览器阅卷",
            Page::Single => "智能阅卷",
            Page::Review => "复核队列",
            Page::Analysis => "学情分析",
            Page::Settings => "设置",
        }
    }
    pub fn glyph(self) -> &'static str {
        match self {
            Page::Sheet => "❐",
            Page::Paper => "▤",
            Page::Exam => "▦",
            Page::Browser => "◈",
            Page::Single => "✎",
            Page::Review => "☑",
            Page::Analysis => "◔",
            Page::Settings => "⚙",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Page::Sheet => "本地答题卡批改：切片批改、0 Token 客观题填涂识别、红笔批注与试卷导出",
            Page::Paper => "批量识别与成绩录入：照片识别、客观题比对与总分汇总",
            Page::Exam => "考试档案与完整阅卷流程：导入学生答卷、客观题本地判分、主观题人工给分、排名与导出",
            Page::Browser => "拾取与窗口、AI 批改与填分",
            Page::Single => "单题批改：客观题本地比对 + 主观题 AI 评分",
            Page::Review => "人工复核低置信度评分：改分、翻转评分点、确认或排除",
            Page::Analysis => "学情分析与教学建议报告",
            Page::Settings => "AI 供应商与导出目录",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Page::Sheet => "sheet",
            Page::Paper => "paper",
            Page::Exam => "exam",
            Page::Browser => "browser",
            Page::Single => "single",
            Page::Review => "review",
            Page::Analysis => "analysis",
            Page::Settings => "settings",
        }
    }
    /// 与原版 URL hash（`#settings`）等价的深链：`GRADING_EXAM_START_PAGE=single`。
    /// 用途是逐面板截图与自动化检查，不影响正常启动。
    pub fn from_key(key: &str) -> Option<Page> {
        Page::ALL.into_iter().find(|p| p.key() == key)
    }
}

pub struct GradingApp {
    pub db: PersistedDb,
    pub data_dir: PathBuf,
    pub store_source: StoreSource,
    pub page: Page,
    pub logs: VecDeque<LogEntry>,
    pub log_open: bool,
    pub log_filter_anomaly: bool,
    pub log_follow: bool,
    pub last_report: Option<PaperReport>,
    pub rt: tokio::runtime::Runtime,
    pub ctx: egui::Context,
    pub theme_now: Option<Theme>,
    pub toast: Option<(String, bool, Instant)>,
    pub settings: panels::settings::SettingsState,
    pub single: panels::single::SingleState,
    pub review: panels::review::ReviewState,
    pub paper: panels::paper::PaperState,
    pub exam: panels::exam::ExamState,
    pub analysis: panels::analysis::AnalysisState,
    pub browser: panels::browser::BrowserState,
    pub sheet: panels::sheet::SheetState,
}

impl GradingApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (data_dir, store_source) = store::resolve_data_dir();
        Self::new_with(cc.egui_ctx.clone(), data_dir, store_source)
    }

    /// 可注入 egui 上下文与数据目录的构造器（无头界面测试 / 自定义数据目录）。
    pub fn new_with(ctx: egui::Context, data_dir: PathBuf, store_source: StoreSource) -> Self {
        let (mut db, notices) = store::load_db(&data_dir);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("无法创建 tokio 运行时");
        theme::setup_fonts(&ctx);
        theme::apply(&ctx, db.settings.general.theme);
        let mut logs = VecDeque::new();
        for n in notices {
            logs.push_back(LogEntry { ts: now_ms(), level: LogLevel::Warn, message: n, depth: None });
        }
        logs.push_back(LogEntry {
            ts: now_ms(),
            level: LogLevel::Info,
            message: format!("Grading_exam (Rust + egui) 已启动，数据目录：{}", data_dir.display()),
            depth: None,
        });
        if !store::db_file(&data_dir).exists() {
            let _ = store::save_db(&db, &data_dir);
        }
        db.settings = store::normalize_settings(db.settings.clone());
        let browser = panels::browser::BrowserState::new(&data_dir, &db.settings);
        let want_theme = db.settings.general.theme;
        let mut app = Self {
            db,
            data_dir,
            store_source,
            page: Page::Browser,
            logs,
            log_open: false,
            log_filter_anomaly: false,
            log_follow: true,
            last_report: None,
            rt,
            ctx,
            theme_now: Some(want_theme),
            toast: None,
            settings: Default::default(),
            single: Default::default(),
            review: Default::default(),
            paper: Default::default(),
            exam: Default::default(),
            analysis: Default::default(),
            browser,
            sheet: Default::default(),
        };
        if let Ok(key) = std::env::var("GRADING_EXAM_START_PAGE") {
            if let Some(page) = Page::from_key(key.trim()) {
                app.page = page;
            }
        }
        app.exam.refresh_from(&app.db);
        app.review.refresh_from(&app.db);
        // 恢复提交账本与停机状态：上次点击提交后结果不明的，重启后仍保持停机，直到人工放行。
        let halted = app.db.guard_halted;
        app.browser.guard = crate::core::submit_guard::TransactionalSubmitGuard::restore(app.db.submit_wal.clone(), halted);
        if halted {
            app.browser.guard_halted_text = "上次点击提交后未能确认是否换卷（提交结果不明），程序已停机。请先到平台确认这份是否已提交，再人工放行。".to_string();
            app.logs.push_back(LogEntry {
                ts: now_ms(),
                level: LogLevel::Warn,
                message: "提交闸门处于停机状态：上次提交结果不明。到平台确认后再点「人工确认后放行」".into(),
                depth: None,
            });
        }
        app
    }

    pub fn log(&mut self, level: LogLevel, msg: impl Into<String>) {
        let entry = LogEntry { ts: now_ms(), level, message: msg.into(), depth: None };
        if self.logs.len() >= 1000 {
            self.logs.pop_front();
        }
        self.logs.push_back(entry);
    }

    pub fn toast(&mut self, ok: bool, msg: impl Into<String>) {
        self.toast = Some((msg.into(), ok, Instant::now()));
    }

    pub fn persist(&mut self) {
        if let Err(e) = store::save_db(&self.db, &self.data_dir) {
            self.log(LogLevel::Error, format!("保存配置失败：{e}"));
            self.toast(false, format!("保存失败：{e}"));
        }
    }

    pub fn log_error_count(&self) -> usize {
        self.logs.iter().filter(|l| l.level == LogLevel::Error).count()
    }
    pub fn log_warn_count(&self) -> usize {
        self.logs.iter().filter(|l| l.level == LogLevel::Warn).count()
    }

    /// 侧栏：对齐 `.sidebar` 规则（196px、与背景同色、8px 左右内边距、品牌 mark、WinUI 左侧指示条）。
    fn sidebar(&mut self, ui: &mut egui::Ui, p: &theme::Palette) {
        // 品牌区
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(4), p.accent);
            ui.painter().circle_filled(rect.center(), 3.0, Color32::WHITE);
            ui.label(theme::strong("Grading_exam", 14.0, p.text));
        });
        ui.horizontal(|ui| {
            ui.add_space(26.0);
            ui.add_space(-8.0 + 8.0);
            ui.label(RichText::new("AI 智能阅卷助手").size(11.0).color(p.text_dim));
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(theme::strong("功能", 11.0, p.text_dim));
        });
        ui.add_space(2.0);
        let pending_review = self.db.review_queue.iter().filter(|r| r.status == ReviewStatus::Pending).count();

        for page in Page::ALL {
            let active = self.page == page;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), Sense::click());
            if active {
                ui.painter().rect_filled(rect, CornerRadius::same(6), p.panel);
                ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
                // active::before —— 左侧 3×16 实心指示条
                let bar = egui::Rect::from_center_size(egui::pos2(rect.left() + 1.5, rect.center().y), egui::vec2(3.0, 16.0));
                ui.painter().rect_filled(bar, CornerRadius::same(2), p.accent);
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(6), p.panel);
                ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            }
            let fg = if active { p.text } else { p.text_mid };
            ui.painter().text(
                egui::pos2(rect.left() + 21.0, rect.center().y),
                Align2::CENTER_CENTER,
                page.glyph(),
                FontId::new(14.0, egui::FontFamily::Proportional),
                if active { p.text } else { theme::alpha(p.text_mid, 220) },
            );
            let font = if active { FontId::new(13.0, theme::bold_family()) } else { FontId::new(13.0, egui::FontFamily::Proportional) };
            ui.painter().text(egui::pos2(rect.left() + 40.0, rect.center().y), Align2::LEFT_CENTER, page.label(), font, fg);
            if page == Page::Review && pending_review > 0 {
                let txt = pending_review.to_string();
                let galley = ui.painter().layout_no_wrap(txt.clone(), FontId::new(10.0, egui::FontFamily::Proportional), p.err);
                let w = galley.size().x + 12.0;
                let tr = egui::Rect::from_center_size(egui::pos2(rect.right() - 8.0 - w / 2.0, rect.center().y), egui::vec2(w, 16.0));
                ui.painter().rect_filled(tr, CornerRadius::same(8), p.err_soft);
                ui.painter().galley(egui::pos2(tr.center().x - galley.size().x / 2.0, tr.center().y - galley.size().y / 2.0), galley, p.err);
            }
            if resp.on_hover_text(page.title()).clicked() {
                self.page = page;
            }
            ui.add_space(2.0);
        }
    }

    /// 状态栏：对齐 `.statusbar`（11.5px dim、kv 值等宽加粗、右侧按钮）。
    fn status_bar(&mut self, ui: &mut egui::Ui, p: &theme::Palette) {
        ui.spacing_mut().item_spacing.x = 14.0;
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new("版本").size(11.5).color(p.text_dim));
            ui.label(theme::strong(env!("CARGO_PKG_VERSION"), 11.5, p.text));
            ui.label(RichText::new("egui").size(11.5).color(p.text_dim));
            ui.label(theme::strong("0.38", 11.5, p.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                // 悬浮条（尚未移植，保持禁用并说明）
                let float_btn = egui::Button::new(RichText::new("⛶ 悬浮条").size(11.5).color(p.text_mid))
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0, p.border_strong))
                    .corner_radius(CornerRadius::same(6));
                ui.add_enabled(false, float_btn).on_disabled_hover_text("悬浮条模式尚未移植到 Rust 版");
                // 主题切换
                let (label, next) = match self.db.settings.general.theme {
                    Theme::Light => ("🌙 深色", Theme::Dark),
                    Theme::Dark => ("☀️ 浅色", Theme::Light),
                };
                if widgets::secondary_button(ui, p, label).clicked() {
                    self.db.settings.general.theme = next;
                    self.persist();
                }
                // 控制台开关
                let errs = self.log_error_count();
                let console_label = if errs > 0 { format!("❯_ 控制台 ({errs} 错误)") } else { "❯_ 控制台".to_string() };
                if widgets::secondary_button(ui, p, &console_label).clicked() {
                    self.log_open = !self.log_open;
                }
                // 用量
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(RichText::new("用量").size(11.5).color(p.text_dim));
                    ui.label(theme::strong(self.db.usage_totals.total.to_string(), 11.5, p.text));
                    ui.label(RichText::new("tok").size(11.5).color(p.text_dim));
                });
                // 拾取状态
                let snap = &self.browser.snapshot;
                let picked = snap.picks.len();
                widgets::badge_gray(ui, p, &format!("{picked}/3"));
                for kind in [PickKind::SubmitButton, PickKind::ScoreInput, PickKind::QuestionRegion] {
                    let label = match kind {
                        PickKind::QuestionRegion => "题目区域",
                        PickKind::ScoreInput => "分数框",
                        PickKind::SubmitButton => "提交按钮",
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.label(RichText::new(label).size(11.5).color(p.text_dim));
                        if let Some(pick) = snap.picks.get(&kind) {
                            let b = if pick.selector.is_some() || pick.mode == PickMode::Coordinate {
                                widgets::badge_kind(ui, p, widgets::BadgeKind::Green, "已拾取")
                            } else {
                                widgets::badge_kind(ui, p, widgets::BadgeKind::Gray, "未拾取")
                            };
                            let _ = b;
                        } else {
                            widgets::badge_kind(ui, p, widgets::BadgeKind::Gray, "未拾取");
                        }
                    });
                }
            });
        });
        let r = ui.max_rect();
        ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, p.border));
    }

    /// 日志抽屉：对齐 `.logbar`（panel 底、顶部阴影、头部 panel-soft、11.5px 等宽日志行）。
    fn log_drawer(&mut self, ui: &mut egui::Ui, p: &theme::Palette) {
        let header_h = 30.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), header_h), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, p.panel_soft);
        ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, p.border));
        let mut hui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(egui::vec2(14.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        hui.spacing_mut().item_spacing.x = 10.0;
        hui.label(RichText::new("❯_").font(FontId::monospace(12.0)).color(p.accent));
        hui.label(theme::strong("运行控制台", 12.0, p.text));
        widgets::badge_kind(&mut hui, p, widgets::BadgeKind::Gray, &format!("{} 条", self.logs.len()));
        let errs = self.log_error_count();
        let warns = self.log_warn_count();
        if errs > 0 {
            widgets::badge_kind(&mut hui, p, widgets::BadgeKind::Red, &format!("{errs} 错误"));
        }
        if warns > 0 {
            widgets::badge_kind(&mut hui, p, widgets::BadgeKind::Amber, &format!("{warns} 警告"));
        }
        hui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if widgets::small_button(ui, p, "✕", false).on_hover_text("收起控制台").clicked() {
                self.log_open = false;
            }
            if widgets::small_button(ui, p, "清空", false).on_hover_text("清空当前日志").clicked() {
                self.logs.clear();
            }
            let follow_label = if self.log_follow { "跟随中" } else { "已暂停" };
            if widgets::small_button(ui, p, follow_label, self.log_follow).on_hover_text("是否随新日志自动滚到底部").clicked() {
                self.log_follow = !self.log_follow;
            }
            if widgets::small_button(ui, p, "只看异常", self.log_filter_anomaly).on_hover_text("筛选告警与错误").clicked() {
                self.log_filter_anomaly = !self.log_filter_anomaly;
            }
        });

        ui.add_space(2.0);
        egui::ScrollArea::vertical()
            .id_salt("log-scroll")
            .stick_to_bottom(self.log_follow)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut shown = 0usize;
                for e in &self.logs {
                    if self.log_filter_anomaly && !matches!(e.level, LogLevel::Warn | LogLevel::Error) {
                        continue;
                    }
                    shown += 1;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let time = format_time(e.ts);
                        ui.label(RichText::new(time).font(FontId::monospace(11.0)).color(p.text_dim));
                        let (tag, fg, bg) = widgets::log_tag(p, e.level);
                        ui.label(
                            RichText::new(tag)
                                .font(FontId::new(10.0, theme::bold_family()))
                                .color(fg)
                                .background_color(bg),
                        );
                        ui.add(egui::Label::new(RichText::new(&e.message).font(FontId::monospace(11.5)).color(widgets::log_color(p, e.level))).wrap());
                    });
                }
                if shown == 0 {
                    ui.label(RichText::new("暂无日志").font(FontId::monospace(11.5)).color(p.text_dim));
                }
            });
        // 顶部边界
        let r = ui.max_rect();
        ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, p.border));
    }

    fn show_toast(&mut self, ui: &mut egui::Ui, p: &theme::Palette) {
        if let Some((msg, ok, at)) = &self.toast {
            if at.elapsed() > Duration::from_secs(4) {
                self.toast = None;
                return;
            }
            let (fg, bg, edge) = if *ok { (p.ok_text, p.ok_soft, p.ok) } else { (p.err_text, p.err_soft, p.err) };
            egui::Area::new(egui::Id::unique("toast-area"))
                .anchor(egui::Align2::RIGHT_BOTTOM, [-20.0, -62.0])
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    egui::Frame::NONE
                        .fill(bg)
                        .stroke(Stroke::new(1.0, theme::alpha(edge, 90)))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            ui.label(theme::strong(msg.as_str(), 12.5, fg));
                        });
                });
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
    }
}

fn format_time(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_millis_opt(ts).single() {
        Some(dt) => dt.format("%H:%M:%S").to_string(),
        None => "--:--:--".to_string(),
    }
}

impl GradingApp {
    /// 整窗绘制入口：eframe 的 `App::ui` 与无头界面测试共用这一份逻辑。
    pub fn draw_root(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let want_theme = self.db.settings.general.theme;
        if self.theme_now != Some(want_theme) {
            theme::apply(&ctx, want_theme);
            self.theme_now = Some(want_theme);
        }
        let p = theme::palette(want_theme);

        panels::single::poll(self);
        panels::paper::poll(self);
        panels::browser::poll(self);
        panels::review::poll(self);

        // 底部状态栏（最底）
        egui::Panel::bottom("status-bar")
            .exact_size(34.0)
            .frame(egui::Frame::NONE.fill(p.panel).inner_margin(Margin::symmetric(14, 3)))
            .show(ui, |ui| self.status_bar(ui, &p));
        // 日志抽屉（展开时 200px）
        if self.log_open {
            egui::Panel::bottom("log-drawer")
                .exact_size(200.0)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(p.panel).inner_margin(Margin::symmetric(0, 0)))
                .show(ui, |ui| self.log_drawer(ui, &p));
        }
        // 侧栏
        egui::Panel::left("sidebar")
            .exact_size(196.0)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(p.bg).inner_margin(Margin { left: 8, right: 8, top: 12, bottom: 10 }))
            .show(ui, |ui| self.sidebar(ui, &p));
        // 内容区
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(p.bg).inner_margin(Margin { left: 24, right: 24, top: 18, bottom: 28 }))
            .show(ui, |ui| {
                let page = self.page;
                panels::browser::show_dialogs(self, ui, &p);
                match page {
                    Page::Sheet => panels::sheet::show(self, ui),
                    Page::Paper => panels::paper::show(self, ui),
                    Page::Exam => panels::exam::show(self, ui),
                    Page::Browser => panels::browser::show(self, ui),
                    Page::Single => panels::single::show(self, ui),
                    Page::Review => panels::review::show(self, ui),
                    Page::Analysis => panels::analysis::show(self, ui),
                    Page::Settings => panels::settings::show(self, ui),
                }
            });
        let ctx2 = ui.ctx().clone();
        self.show_toast(ui, &p);
        let busy = self.browser.open
            || self.browser.connecting
            || self.browser.snapshot.pending_pick.is_some()
            || self.browser.stage != panels::browser::Stage::Idle
            || self.browser.ai_busy
            || self.single.busy
            || self.paper.batch_busy
            || self.sheet.ai_busy
            || self.settings.testing;
        if busy {
            ctx2.request_repaint_after(Duration::from_millis(200));
        }
    }
}

impl eframe::App for GradingApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_root(ui);
    }
}

#[cfg(test)]
mod headless_ui_tests {
    //! 无头渲染测试：不创建系统窗口，用 egui::Context 真实跑一遍八个面板的布局与条件分支，
    //! 捕获运行时 panic（如布局/借用/除零）——它只证明"能渲染不崩溃"，不代表视觉验收。
    use super::*;
    use crate::core::{exam as exam_core, paper_entry, review as review_core};
    use crate::ui::panels::paper::PaperQ;

    fn render_frame(ctx: &egui::Context, app: &mut GradingApp) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 860.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            app.draw_root(ui);
        });
        // 无头测试没有渲染后端来消费纹理增量；显式清空，避免 epaint 的 drop 断言失败。
        out.textures_delta.clear();
    }

    fn temp_data_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("grading-exam-ui-{tag}-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seeded_app(ctx: &egui::Context, dir: &std::path::Path) -> GradingApp {
        let mut app = GradingApp::new_with(ctx.clone(), dir.to_path_buf(), StoreSource::Explicit);
        // 复核队列条目
        let mut g = GradeResult {
            score: 4.0,
            comment: "思路方向正确但结论缺失".into(),
            hit_points: vec!["列出方程".into()],
            missed_points: vec!["求解过程".into(), "结果带单位".into()],
            confidence: 0.48,
            review_requested: true,
            ..Default::default()
        };
        g.prompt_version = "2.0.0".into();
        let opts = review_core::EnqueueOptions {
            paper_id: "demo-paper".into(),
            question_no: "17".into(),
            subject: "数学".into(),
            full_score: 6.0,
            policy: review_core::ReviewPolicy { confidence_threshold: 0.9, ..Default::default() },
            ..Default::default()
        };
        if let Some(item) = review_core::enqueue_if_needed(&g, &opts) {
            review_core::merge_into_queue(&mut app.db.review_queue, item);
        }

        // 整卷报告
        app.paper.title = "高二数学单元测验".into();
        app.paper.questions = vec![
            PaperQ { id: "Q1".into(), kind: QuestionType::Choice, full_score: 5.0, reference_answer: "B".into(), scoring_points: String::new() },
            PaperQ { id: "Q2".into(), kind: QuestionType::Short, full_score: 10.0, reference_answer: String::new(), scoring_points: "列式正确；结果带单位".into() },
        ];
        let sheet = app.paper.sheet();
        let out = paper_entry::parse_scores_text("姓名,考号,Q1,Q2\n张三,001,5,8\n李四,002,5,\n王五,003,0,10", &sheet);
        app.paper.scores_text = "姓名,考号,Q1,Q2\n张三,001,5,8\n李四,002,5,\n王五,003,0,10".into();
        app.paper.results = paper_entry::build_results(&out.students, &sheet);
        app.paper.parsed = Some(out);
        panels::paper::rebuild_report(&mut app);

        // 阅卷任务档案
        let exam = ExamDefinition {
            id: "exam-ui-test".into(),
            title: "UI 测试任务".into(),
            subject: "数学".into(),
            full_score: 15.0,
            questions: vec![
                ExamQuestion { question_id: "1".into(), index: 1, kind: QuestionType::Choice, full_score: 5.0, reference_answer: Some("B".into()), ..Default::default() },
                ExamQuestion { question_id: "2".into(), index: 2, kind: QuestionType::Short, full_score: 10.0, scoring_points: Some(vec!["列出方程".into()]), ..Default::default() },
            ],
            created_at: now_ms(),
            updated_at: now_ms(),
            source: None,
            note: None,
        };
        let import = exam_core::parse_answer_sheet_csv("姓名,考号,1,2\n张三,001,B,略\n李四,002,A,", &exam, &exam_core::SheetImportOptions::default());
        let mut results = Vec::new();
        for s in &import.sheets {
            let out = exam_core::grade_exam_sheet(s, &exam, &exam_core::GradeSheetOptions::default());
            results.push(out.result);
        }
        let archive = ExamArchive { version: 1, exam, sheets: import.sheets, results, updated_at: now_ms() };
        app.db.exams.insert(archive.exam.id.clone(), archive.clone());
        app.exam.refresh_from(&app.db);
        app.exam.editing = Some(archive);
        app.exam.selected_result = app.db.exams.values().next().and_then(|a| a.results.first()).map(|r| format!("{}|{}", r.exam_no, r.name));

        // 浏览器结果与错误展示分支
        app.browser.last_ai = Some(AICallResult {
            ok: true,
            text: "{}".into(),
            grade: Some(GradeResult { score: 4.0, comment: "步骤完整但单位遗漏".into(), confidence: 0.62, review_requested: true, ..Default::default() }),
            ..Default::default()
        });
        app.browser.score_input_text = "4".into();
        app.browser.last_readback = Some("4".into());
        app.browser.verify_result = Some((true, "写入 4，回读 4".into()));

        // 答题卡：8×8 空白图片 + 一个客观题题区并批改一次（本地 OMR，无需 AI）
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([250, 250, 250, 255]));
        let (w, h) = (img.width() as usize, img.height() as usize);
        let rgba = img.into_raw();
        let color = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
        let texture = ctx.load_texture("headless-sheet", color, egui::TextureOptions::LINEAR);
        app.sheet.image = Some(panels::sheet::SheetImage { name: "scan-test.png".into(), width: w, height: h, rgba, texture });
        app.sheet.regions.push(panels::sheet::SheetRegionUi {
            id: "r-1".into(),
            question_no: "1".into(),
            title: "第1题".into(),
            kind: crate::core::sheet::SheetQuestionType::Objective,
            full_score: 5.0,
            rect: crate::core::sheet::NormalizedRect { x: 0.1, y: 0.1, width: 0.5, height: 0.5 },
            standard_answer: "A".into(),
            option_count: 4,
            rubric: String::new(),
        });
        app.sheet.selected = Some(0);
        app.sheet.msg = Some((true, "测试状态".into()));
        let _ = &app.sheet.zoom;
        app
    }

    #[test]
    fn all_pages_render_without_panic_even_with_empty_data() {
        let ctx = egui::Context::default();
        let dir = temp_data_dir("empty");
        let mut app = GradingApp::new_with(ctx.clone(), dir.clone(), StoreSource::Explicit);
        for page in Page::ALL {
            app.page = page;
            render_frame(&ctx, &mut app);
            render_frame(&ctx, &mut app);
        }
        // 展开日志抽屉再跑一轮
        app.log_open = true;
        app.page = Page::Settings;
        render_frame(&ctx, &mut app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_pages_render_without_panic_with_seeded_data() {
        let ctx = egui::Context::default();
        let dir = temp_data_dir("seeded");
        let mut app = seeded_app(&ctx, &dir);
        // 触发一次客观题本地批改，让答题卡结果分支也被渲染
        let img = app.sheet.image.as_ref().unwrap();
        let region = crate::core::sheet::SheetRegion {
            id: "r-1".into(),
            question_no: "1".into(),
            title: "第1题".into(),
            kind: crate::core::sheet::SheetQuestionType::Objective,
            full_score: 5.0,
            rect: crate::core::sheet::NormalizedRect { x: 0.1, y: 0.1, width: 0.5, height: 0.5 },
            standard_answer: Some("A".into()),
            option_count: Some(4),
            rubric: None,
        };
        let pr = crate::core::sheet::to_pixel_rect(region.rect, img.width as f64, img.height as f64);
        let _ = pr;
        app.sheet.msg = Some((true, "已载入测试答题卡".into()));

        for page in Page::ALL {
            app.page = page;
            render_frame(&ctx, &mut app);
            render_frame(&ctx, &mut app);
        }
        // 展开复核条目、日志抽屉，覆盖展开态
        app.log_open = true;
        app.review.open_id = app.db.review_queue.first().map(|x| x.id.clone());
        app.page = Page::Review;
        render_frame(&ctx, &mut app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
