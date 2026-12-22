# Grading_exam 开发与构建

日常使用说明见 [项目 README](../README.md)。

## 环境

- Windows 10/11，64 位
- Rust stable 工具链（本机默认 `stable-x86_64-pc-windows-gnu`）
- 浏览器阅卷需要本机安装 Microsoft Edge 或 Google Chrome

## 构建

```powershell
cd rust
cargo build --release
```

产物：`rust\target\release\grading-exam.exe`。默认打开 Slint 界面，加 `--egui` 可打开旧界面。

## 测试

```powershell
cd rust
cargo test --lib
cargo test --test workflows
cargo test --test cdp_live
cargo test --test browser_e2e
cargo test --test browser_flow
```

`cdp_live`、`browser_e2e`、`browser_flow` 需要本机有 Edge 或 Chrome；找不到浏览器时会跳过。

## 目录

- `src/core`：纯逻辑（评分、复核、整卷、学情、答题卡识别等），不联网
- `src/services`：AI 调用、配置存储、导入导出、浏览器控制
- `src/ui`：egui 旧界面及共用的面板逻辑
- `src/ui_slint` 与 `ui/`：Slint 界面与主题
- `tests/`：集成测试与本地测试页面

生产配置保存在 `%APPDATA%\grading-exam\grading-exam.json`。
