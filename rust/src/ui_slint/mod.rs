//! Slint 界面的公共部分：启动窗口、外壳回调、定时器，以及各页面共用的工具函数。
//!
//! 每个页面在 `pages/` 下各有一个 `.slint`（导出 `XxxPage` 全局 + `XxxView` 组件）
//! 和一个同名 `.rs`（提供 `bind` / `enter` / `tick` 三个函数）。页面状态一律放在
//! `.slint` 的全局里，Rust 通过 `XxxPage::get(&window)` 读写，不在窗口组件上转发。

pub mod pages;

use crate::model::*;
use crate::ui::GradingApp;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub(crate) mod generated {
    include!(env!("SLINT_UI_RS"));
}

pub use generated::AppWin;

/// 各页面模块共享的应用状态。
pub type SharedState = Rc<RefCell<GradingApp>>;

pub fn fmt_time(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ts).single().map(|d| d.format("%H:%M:%S").to_string()).unwrap_or_default()
}

pub fn fmt_datetime(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ts).single().map(|d| d.format("%m-%d %H:%M").to_string()).unwrap_or_default()
}

/// 分数显示：整数不带小数位，其余最多两位。
pub fn fmt_num(v: f64) -> String {
    if v.fract().abs() < 1e-9 {
        format!("{:.0}", v)
    } else {
        format!("{:.2}", v).trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 写一条日志（同时进入日志抽屉）。
pub fn log(app: &mut GradingApp, level: LogLevel, msg: impl Into<String>) {
    app.log(level, msg);
}

/// 在窗口顶部显示一条提示，一段时间后自动消失。
pub fn notice(ui: &AppWin, msg: impl Into<String>, error: bool) {
    let msg: String = msg.into();
    ui.set_notice(msg.into());
    ui.set_notice_error(error);
    NOTICE_UNTIL.with(|cell| *cell.borrow_mut() = Some(Instant::now() + Duration::from_secs(if error { 7 } else { 4 })));
}

thread_local! {
    static NOTICE_UNTIL: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

/// 把设置里的深浅与风格写进窗口（窗口再把它们同步到 Theme）。
pub fn sync_theme(ui: &AppWin, app: &GradingApp) {
    ui.set_theme_dark(app.db.settings.general.theme == Theme::Dark);
    ui.set_theme_style(match app.db.settings.general.style_key() {
        "azure" => 1,
        "violet" => 2,
        _ => 0,
    });
}

fn log_text(app: &GradingApp) -> String {
    const LIMIT: usize = 400;
    let skip = app.logs.len().saturating_sub(LIMIT);
    app.logs.iter().skip(skip).map(|e| {
        use crate::model::LogLevel::*;
        let tag = match e.level {
            Info => "INFO",
            Ok => "OK",
            Warn => "WARN",
            Error => "ERR ",
        };
        format!("{} [{}] {}", fmt_time(e.ts), tag, e.message)
    }).collect::<Vec<_>>().join("\n")
}

#[cfg(windows)]
fn taskbar_icon_resource() -> u16 {
    // 对齐 Koa 的 SystemUsesLightTheme 读取策略：
    // 0 = 深色任务栏 -> 资源 3 (taskbar-dark.ico，奶白猫)
    // 非 0 = 浅色任务栏 -> 资源 4 (taskbar-light.ico，深色猫)
    // 读取失败 -> 资源 1 (通用描边版 icon.ico)
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut u8,
            pcb_data: *mut u32,
        ) -> i32;
    }
    let sub_key: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "SystemUsesLightTheme\0".encode_utf16().collect();
    let mut light: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub_key.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut light as *mut u32).cast(),
            &mut size,
        )
    };
    if status != 0 {
        1
    } else if light == 0 {
        3
    } else {
        4
    }
}

#[cfg(windows)]
fn apply_taskbar_icon(ui: &AppWin, resource: u16) -> bool {
    use slint::winit_030::{winit, WinitWindowAccessor};
    use winit::platform::windows::{IconExtWindows, WindowExtWindows};
    let icon = winit::window::Icon::from_resource(resource, Some((48, 48).into()))
        .or_else(|_| winit::window::Icon::from_resource(1, Some((48, 48).into())));
    let Ok(icon) = icon else { return false };
    ui.window()
        .with_winit_window(|win| win.set_taskbar_icon(Some(icon)))
        .is_some()
}

/// 启动 Slint 主窗口。
pub fn run(mut app: GradingApp) -> Result<(), slint::PlatformError> {
    let ui = AppWin::new()?;
    #[cfg(windows)]
    let mut current_taskbar_res: u16 = 0;
    #[cfg(windows)]
    {
        let res = taskbar_icon_resource();
        if apply_taskbar_icon(&ui, res) {
            current_taskbar_res = res;
        }
    }
    ui.set_page(Page::default_index());
    if let Ok(key) = std::env::var("STARPAPER_START_PAGE") {
        if let Some(i) = Page::index_of(key.trim()) {
            ui.set_page(i);
        }
    }
    sync_theme(&ui, &app);
    ui.set_version_text(env!("CARGO_PKG_VERSION").into());
    ui.set_log_text(log_text(&app).into());
    app.log(LogLevel::Info, "StarPaper 已启动（Slint 界面）");

    let state: SharedState = Rc::new(RefCell::new(app));

    pages::settings::bind(&ui, &state);
    pages::review::bind(&ui, &state);
    pages::sheet::bind(&ui, &state);
    pages::paper::bind(&ui, &state);
    pages::exam::bind(&ui, &state);
    pages::browser::bind(&ui, &state);
    pages::single::bind(&ui, &state);
    pages::analysis::bind(&ui, &state);

    // 进入初始页面：各页面把数据填进自己的全局属性。
    {
        let mut app = state.borrow_mut();
        for p in pages::ALL {
            (p.enter)(&ui, &mut app);
        }
    }

    ui.on_navigate({
        let weak = ui.as_weak();
        let state = state.clone();
        move |i| {
            if let Some(ui) = weak.upgrade() {
                ui.set_page(i);
                let mut app = state.borrow_mut();
                if let Some(p) = pages::ALL.iter().find(|p| p.index == i) {
                    (p.enter)(&ui, &mut app);
                }
            }
        }
    });

    ui.on_toggle_compact({
        let weak = ui.as_weak();
        let saved = std::cell::Cell::new(None);
        move || {
            use slint::winit_030::{winit::window::WindowLevel, WinitWindowAccessor};
            let Some(ui) = weak.upgrade() else { return };
            let win = ui.window();
            let compact = !ui.get_compact();
            if compact {
                saved.set(Some((win.size(), win.position(), win.is_maximized())));
                win.set_maximized(false);
            }
            ui.set_compact(compact);
            win.with_winit_window(|w| {
                if compact {
                    w.set_min_inner_size(None::<slint::winit_030::winit::dpi::PhysicalSize<u32>>);
                }
                w.set_window_level(if compact { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
            });
            if compact {
                win.set_size(slint::LogicalSize::new(524., 102.));
            } else if let Some((size, pos, maximized)) = saved.take() {
                win.set_position(pos);
                win.set_size(size);
                win.set_maximized(maximized);
            }
        }
    });

    ui.on_toggle_log({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let open = !ui.get_log_open();
                ui.set_log_open(open);
                if open {
                    ui.set_log_text(log_text(&state.borrow()).into());
                }
            }
        }
    });

    ui.on_clear_log({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            state.borrow_mut().logs.clear();
            if let Some(ui) = weak.upgrade() {
                ui.set_log_text("".into());
            }
        }
    });

    ui.on_theme_changed({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let style = ui.get_theme_style().clamp(0, 2) as usize;
            let mut app = state.borrow_mut();
            app.db.settings.general.theme = if ui.get_theme_dark() { Theme::Dark } else { Theme::Light };
            app.db.settings.general.theme_style = STYLE_KEYS[style].to_string();
            app.persist();
        }
    });

    // 定时器：取回各页面的异步结果、刷新日志与状态栏、让提示条自动消失。
    let timer = slint::Timer::default();
    {
        let weak = ui.as_weak();
        let state = state.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut app = state.borrow_mut();
            for p in pages::ALL {
                // 每个页面每拍都调用一次：页面不可见时只处理异步结果，不改写输入框。
                (p.tick)(&ui, &mut app);
            }
            let u = &app.db.usage_totals;
            let usage = if u.cost_cny > 0.0 { format!("用量 {} tok（约 ¥{:.4}）", u.total, u.cost_cny) } else { format!("用量 {} tok", u.total) };
            ui.set_pending(app.db.review_queue.iter().filter(|q|q.status==ReviewStatus::Pending).count() as i32);
            let picks = app.browser.snapshot.picks.len();
            let logs = log_text(&app);
            drop(app);
            ui.set_usage_text(usage.into());
            ui.set_pick_text(format!("{picks}/3").into());
            if ui.get_log_open() && logs.as_str() != ui.get_log_text().as_str() {
                ui.set_log_text(logs.into());
            }
            let expired = NOTICE_UNTIL.with(|cell| cell.borrow().is_some_and(|t| Instant::now() >= t));
            if expired {
                NOTICE_UNTIL.with(|cell| *cell.borrow_mut() = None);
                ui.set_notice("".into());
            }
        });
    }

    // Windows 任务栏图标跟随 SystemUsesLightTheme 自动切换（独立于应用内深浅主题）。
    #[cfg(windows)]
    let _shell_timer = {
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
            let next = taskbar_icon_resource();
            if next == current_taskbar_res {
                return;
            }
            let Some(ui) = weak.upgrade() else { return };
            if apply_taskbar_icon(&ui, next) {
                current_taskbar_res = next;
            }
        });
        timer
    };

    ui.run()
}

const STYLE_KEYS: [&str; 3] = ["indigo", "azure", "violet"];

/// 页面索引：与 `.slint` 里的标签顺序一致。
struct Page;

impl Page {
    const KEYS: [&'static str; 8] = ["sheet", "paper", "exam", "browser", "single", "review", "analysis", "settings"];
    fn default_index() -> i32 {
        0
    }
    fn index_of(key: &str) -> Option<i32> {
        Self::KEYS.iter().position(|k| *k == key).map(|i| i as i32)
    }
}
