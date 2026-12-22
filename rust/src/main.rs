// 发布版默认不弹控制台窗口；调试版保留控制台便于看日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use grading_exam::services::store;
use grading_exam::ui::GradingApp;

/// 默认启动新界面（Slint）。`--egui` 打开上一版完整界面：新界面迁移期间，
/// 还没搬过去的面板仍可在旧界面里使用。
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let legacy = args.iter().any(|a| a == "--egui");
    let result: Result<(), Box<dyn std::error::Error>> = if legacy { run_egui().map_err(Into::into) } else { run_slint().map_err(Into::into) };
    if let Err(e) = result {
        eprintln!("启动失败：{e}");
        std::process::exit(1);
    }
}

fn build_app() -> GradingApp {
    let (data_dir, source) = store::resolve_data_dir();
    GradingApp::new_with(eframe::egui::Context::default(), data_dir, source)
}

fn run_slint() -> Result<(), slint::PlatformError> {
    grading_exam::ui_slint::run(build_app())
}

fn run_egui() -> Result<(), eframe::Error> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([1040.0, 700.0])
            .with_title("Grading_exam · AI 智能阅卷助手（旧界面）"),
        ..Default::default()
    };
    let (data_dir, source) = store::resolve_data_dir();
    eframe::run_native(
        "Grading_exam",
        options,
        Box::new(move |cc| Ok(Box::new(GradingApp::new_with(cc.egui_ctx.clone(), data_dir, source)))),
    )
}
