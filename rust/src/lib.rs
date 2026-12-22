//! Grading_exam —— 本地优先的 AI 阅卷助手（Rust 桌面版）。
//!
//! 分层与 Electron 版保持一致：`model` 是数据形状，`core` 是纯逻辑（可单测），
//! `services` 是文件 / 网络 / 浏览器等薄绑定，`ui` 只负责展示与交互。

pub mod core;
pub mod model;
pub mod services;
pub mod ui;
