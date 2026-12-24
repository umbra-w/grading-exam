//! 纯逻辑层：不碰文件系统、不联网、不依赖 UI，全部可被 `cargo test` 直接覆盖。

pub mod analysis;
pub mod answer_import;
pub mod blank;
pub mod ensemble;
pub mod exam;
pub mod grading_rubric;
pub mod math_integrity;
pub mod objective;
pub mod paper;
pub mod paper_entry;
pub mod review;
pub mod sheet;
pub mod geometry;
pub mod submit_guard;
pub mod autoloop;
pub mod auto_orchestrator;
pub mod quality;
pub mod picker;
pub mod locator;
pub mod selector;
pub mod platform_presets;
pub mod privacy_vault;
pub mod dom_probe;
pub mod adapters;
