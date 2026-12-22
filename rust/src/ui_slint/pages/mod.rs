//! 各页面的 Rust 侧。每个模块提供 `bind` / `enter` / `tick`，由外壳统一调用。
//!
//! - `bind(ui, state)`：注册页面上的回调，只在启动时调用一次。
//! - `enter(ui, app)`：进入页面时调用，把数据填进页面的全局属性（包括输入框）。
//! - `tick(ui, app)`：每个定时周期调用。页面不可见时只处理异步结果，**不要**改写输入框
//!   绑定的属性，否则会打断用户正在输入的内容。

pub mod analysis;
pub mod browser;
pub mod exam;
pub mod paper;
pub mod review;
pub mod settings;
pub mod sheet;
pub mod single;

use super::AppWin;
use crate::ui::GradingApp;

pub struct PageReg {
    pub index: i32,
    pub enter: fn(&AppWin, &mut GradingApp),
    pub tick: fn(&AppWin, &mut GradingApp),
}

pub const ALL: [PageReg; 8] = [
    PageReg { index: 0, enter: sheet::enter, tick: sheet::tick },
    PageReg { index: 1, enter: paper::enter, tick: paper::tick },
    PageReg { index: 2, enter: exam::enter, tick: exam::tick },
    PageReg { index: 3, enter: browser::enter, tick: browser::tick },
    PageReg { index: 4, enter: single::enter, tick: single::tick },
    PageReg { index: 5, enter: review::enter, tick: review::tick },
    PageReg { index: 6, enter: analysis::enter, tick: analysis::tick },
    PageReg { index: 7, enter: settings::enter, tick: settings::tick },
];
