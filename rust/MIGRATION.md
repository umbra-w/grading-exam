# Rust 重构迁移记录（2026-12-22）

> 目标：把 Electron 版 `StarPaper` 迁到 Rust + egui/eframe + egui_extras，主界面不依赖 Electron / WebView，跑起来的体积和依赖尽量小；网阅平台辅助批改改为驱动系统 Chrome / Edge。
> 结论：**核心逻辑、持久化与八个面板已落地并编译通过，单元测试 630 项全绿（含 2 项无头界面渲染测试），release 单 exe 13.82 MB**。界面已按 Electron 版 CSS 复刻（见 `rust/README.md` 的「界面复刻」）。尚未在真实阅卷平台 / 真实 API Key / 真实答题卡上验证；未移植项见 `rust/README.md` 的「未完成与已知限制」。

## 1. 技术选型落地

| 层 | Electron 版 | Rust 版 |
|---|---|---|
| 界面 | React 19 + Zustand + 手写 CSS（系统 WebView/Chromium） | **eframe 0.38 + egui 0.38 + egui_extras 0.38**（`TableBuilder` 用于整卷成绩表 / 答卷表 / 排名表）；无 WebView；第二轮按 `styles.css` 复刻主题、壳体与八面板结构 |
| 字体/主题 | 系统字体栈 + CSS 变量 | 运行时加载 `C:\Windows\Fonts\{msyh.ttc,simhei.ttf,simsun.ttc,…}`；Fluent 浅/深色板移植到 `ui/theme.rs` |
| 主进程逻辑 | TypeScript（Node） | Rust 2021，模块见 `rust/src/{core,services}` |
| 原生窗口 | BrowserWindow（嵌入阅卷页） | 外部系统 Chrome/Edge + 原生同步 CDP（tungstenite WebSocket） |
| 配置存储 | electron-store (`starpaper.json`) | 同名 JSON、同字段名的 `serde_json` 实现（`services/store.rs`），原子写 + 损坏备份 |
| Excel / Markdown | exceljs / 手写 | `rust_xlsxwriter` / 手写 Markdown |
| docx / pdf 解析 | mammoth / pdf-parse | `zip` + `quick-xml`（抽 `w:t`）/ `pdf-extract` |
| AI 调用 | Node fetch | `reqwest` + `tokio`，请求体/提示词/清洗/多轮逻辑移植自 `client.ts`、`compat.ts`、`prompts.ts`、`ensemble.ts` |
| 测试 | vitest（1223 项，含 UI 与隔离检查） | `cargo test`：**630 项 lib 测试**（628 项纯逻辑/服务 + 2 项无头界面渲染测试：空数据/预置数据下渲染八面板与展开态，无 panic） |

工具链：本机默认 `stable-x86_64-pc-windows-gnu`（MSVC 工具链因缺 link.exe 不可用）；依赖走 `rsproxy-sparse` 镜像。

## 2. 模块对照与移植结果

| TS 源 | Rust 目标 | 测试（lib） | 状态 |
|---|---|---|---|
| `src/shared/types.ts` | `src/model.rs` | — | 数据类型全部对齐（camelCase serde） |
| `src/shared/objective.ts` | `core/objective.rs` | 41 | 完成；NFKC 为子集实现（全角 ASCII/标点一致） |
| `src/shared/exam.ts` | `core/exam.rs` | 55 | 完成；validate 结构类校验由强类型承担；排序用自然数字序近似 `localeCompare` |
| `src/main/ai/review.ts` | `core/review.rs` | 74 | 完成 |
| `src/main/ai/ensemble.ts` | `core/ensemble.rs` | 54 | 完成；提供 `judge_ensemble_with_options` 保留逐次 confidence |
| `src/main/ai/math-integrity.ts` | `core/math_integrity.rs` | 15 | 完成（ai.rs 内部另有一份等价副本，行为经差分一致） |
| `src/main/io/paper.ts` | `core/paper.rs` | 40 | 完成 |
| `src/renderer/paper-entry.ts` | `core/paper_entry.rs` | 33 | 完成；`PaperQuestion` 复用 `QuestionMeta`（不含参考答案/要点，由 UI 层另存） |
| `src/renderer/analysis.ts` | `core/analysis.rs` | 50 | 完成 |
| `src/shared/grading-rubric.ts` + edge cases | `core/grading_rubric.rs` | 27 | 完成（哈希与 TS 逐位一致）；**尚未接入 UI** |
| `src/shared/blank-paper.ts` | `core/blank.rs` + `core/sheet.rs` | 10 | 完成；`blank.rs` 与 `sheet.rs` 各有一份等价空白判定（待收敛为一个来源） |
| `src/main/ai/client.ts` `compat.ts` `prompts.ts` | `services/ai.rs` | 71 | 完成；提示词哈希 `142cef9855269b00` 与 TS 一致；mock HTTP 端到端通过 |
| `src/main/io/export.ts` | `services/export.rs` | 28 | 完成（明细/总览/分层三个 sheet，Markdown 报告） |
| `src/main/io/parse.ts` | `services/parse.rs` | 44 | 完成；GB18030 回退在 Windows 上走 kernel32；docx 为轻量 XML 抽取 |
| `src/main/io/paper.ts` 导出通道等 | `services/store.rs` | 8 | 完成 |
| `src/main/page/cdp.ts` + 浏览器启动 | `services/cdp.rs` | 24 | 完成（编译 + 本地端口/纯函数测试；未真机） |
| （Electron `browser.ts` + `preload/viewer.ts` + `picker` 交互） | `services/browser.rs` + `ui/panels/browser.rs` | 3 | 简化重写为外部浏览器 + 后台线程命令/事件模型；拾取脚本内联；未真机 |
| `src/renderer/sheet/{omr,keypad,crop,annotate}.ts` + `gray-stats.ts` | `core/sheet.rs` | 52 | 完成（含 S1 仿真）；**UI 只用了 OMR/灰度/计分/裁剪，未用 keypad 与批注绘制** |
| `src/react` 八个面板 | `src/ui/panels/*.rs` + `ui/{theme,widgets}.rs` | 2 | 第二轮按原版卡片/控件/文案/色板/字体复刻（见 README「界面复刻」）；无像素级视觉回归，色板由代码逐值对照 CSS |
| `src/main/ai/review.ts` 的队列持久化 | `services/store.rs` + `ui/panels/review.rs` | — | 完成 |

未移植的 TS 模块（详见 `rust/README.md`）：`grading-calibration`、`teacher-calibrator`、`rubric-generator`、`rubric-mining`、`transcribe-fusion`、`grading-audit`、`locator`、`selector`、`dom-probe`、`picker`、`auto-orchestrator`、`autoloop`、`auto-runner`、`quality.ts`、`submit-guard`、`platform-presets`、`adapters/*`、`privacy-vault`、`recovery`、`answer-import`、`grade-pipeline`。

## 3. 验收证据（真跑过的命令）

```text
cd D:\_workspace_\repos\starpaper\rust
cargo test --lib
  -> test result: ok. 630 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.85s

cargo build --release
  -> Finished `release` profile [optimized] target(s) in 34.17s
  -> target\release\starpaper.exe = 13.82 MB

# 启动验证（STARPAPER_DATA_DIR 指向 rust\.devdata；UI 复刻后复跑 release）
Start-Process target\release\starpaper.exe
  -> PID=29044 exited=False title="StarPaper · AI 智能阅卷助手"
  -> 数据目录生成 starpaper.json；无崩溃
```

`target\release\starpaper.exe` 是未经打包器封装的裸 exe；若要发给用户还需补图标/版本信息/可选签名。

**未完成的验证**：桌面会话在验证时处于锁屏（CUA `SESSION_LOCKED`），无法截图逐面板目检或做点击交互测试，也没有做截图对比；界面验证只到「2 项无头 egui 渲染测试（空/预置数据 × 八面板 + 展开态，无 panic）+ release 启动窗口存活」。验证用进程已用 `Stop-Process` 结束并删除 `.devdata`。浏览器 CDP 与真实 AI API 均未在真机/真实服务上跑过，状态只能记为「代码路径完备、待真机验证」。

## 4. 关键设计取舍

1. **UI 选 egui 保持"轻"**：放弃复用现有 React 代码（约 340 KB 渲染层），换来的是一份不依赖任何 WebView/Chromium 运行时的窗口与更小的发布体积（13.82 MB vs Electron 便携版 179 MB / 解压版 295 MB）。第一版界面自由布局被指出不还原后，第二轮改为逐 CSS 令牌/逐面板结构复刻（色板、Segoe UI + 雅黑 + Segoe UI Symbol/Emoji 回退、侧栏 mark 与左指示条、状态栏、日志抽屉、模式卡、拾取格、result 块、空状态）；egui 自绘控件与 DOM 仍有字体渲染/内边距级差异，未做像素比对。
2. **浏览器阅卷改用系统 Chrome/Edge**：Tauri/Electron 内嵌窗口的 CDP 附加与发行包解耦；CDP 是纯 Rust 依赖（tungstenite），启动参数和 profile 目录可审计。代价是原 `webContents.debugger` 下的 OOPIF 自动定位与 preload 注入要重写——目前只实现顶层文档拾取与脚本注入，其余是明确缺口。
3. **安全闸门显式降级而非假装保留**：原版五道提交闸门没有逐条移植；UI 在「浏览器阅卷」顶部明确写出简化范围与未验证状态，且 steady 默认需人工确认、top 需二次确认。**在补齐闸门与真机验证前，不应把它用于真实成绩提交。**
4. **数据形状兼容旧版**：`model.rs` 全量 camelCase serde，可以读取旧 `starpaper.json` 的设置与队列；`PersistedDb` 用 `#[serde(default)]` 容忍字段缺失。
5. **多轮评分合并保留置信度语义**：AI 多轮调用用 `judge_ensemble_with_options(results, …)` 而非仅分数入口，以免丢失「每次运行低自评置信度 → 必须复核」规则。

### 2026-12-22 第四轮：界面迁移到 Slint，八个面板全部完成

egui 版在控件质感和图标上达不到要求，改为 Slint 1.19（软件渲染，不依赖显卡驱动），业务逻辑层不变。

- **结构**：`ui/theme.slint`（三种风格 × 深浅）、`ui/widgets.slint`（自绘按钮、卡片、输入框、下拉框、勾选框）、
  `ui/app.slint`（外壳）、`ui/pages/*.slint`（八个页面，每页一个 `XxxPage` 全局 + `XxxView` 组件）；
  Rust 侧 `src/ui_slint/mod.rs` 负责启动与定时器，`src/ui_slint/pages/*.rs` 每页提供 `bind` / `enter` / `tick`。
- **复用**：各页面直接调用原有业务函数；egui 面板文件里少量私有函数改为 `pub(crate)` 供 Slint 页面复用
  （`panels::{browser, exam, paper, sheet, single}` 各几行），未重写算法。
- **图标**：使用用户提供的图稿（纸页折角 + 黄色星星的手绘风格图），裁切并去掉纸页外侧白底，
  不重画图内内容；来源与处理方式见 `tools/assets/icon-art.md`。外轮廓是 1024×1024 圆角方形渐变底板
  （四周 10/256 透明边、圆角约 23%），图稿缩放到 80% 高居中，避免细长纸页撑满图标。
  底板做成镂空：白纸区域挖空为透明，只保留墨线、黄色星星与细节，纸页内部透出桌面/侧栏背景，
  浅色与深色背景下观感不同。
  `tools/make_icon.py` 生成 `assets/icon.{ico,png,svg}`、`ui/icons/logo-{indigo,azure,violet}.{png,svg}`
  与八个线性导航图标；三套主题只换底板渐变；侧栏 Logo 直接加载 PNG，`build.rs` 用 windres 把图标嵌入 exe。
- **顺带修正的问题**：
  - `services/cdp.rs` 读取调试端口时等连接关闭导致必然超时（真实 Edge 上发现），改为按 `Content-Length` 读取。
  - `core/paper_entry.rs` 缺分的题现在带 `pending` 标记，导出件显示「待评」而不是「0」。
- **保留的回退**：`starpaper.exe --egui` 打开上一版界面。移除 egui 需要把被复用的面板函数搬到独立模块，留待下一步。
- **验证**：`cargo test --lib` 637 通过；`--test workflows` 7 通过；`--test cdp_live` 在真实 Edge 上 2 通过；
  40 张界面截图的外观与边界检查全部通过（见 `rust/README.md` 的验证记录）。

## 5. 建议的下一步（按优先级）

### 2026-12-22 第三轮：界面审核（以截图为据）

桌面仍锁屏、模型不能读图，改用 `PrintWindow(PW_RENDERFULLCONTENT)` 抓取八个面板的客户区截图
（脚本与截图在 `work_dir\starpaper-ui-review\`，新增深链 `STARPAPER_START_PAGE=<panel>`），
再用像素统计与字符画审阅。据此修掉的问题：

| 问题 | 证据 | 修复 |
|---|---|---|
| 滚动条是 8px 不透明文本色实心条 | 面板右缘 x≈1267–1274 整列为 `#1b1b1b` | 改浮动细滚动条（4px、透明度 0.28），实测变为 `#b7b7b7` |
| 输入框/下拉描边过淡 | 控件边框实测 `#e6e6e6`，原版 `--border-strong` ≈ `#d6d6d6` | `noninteractive.bg_stroke` 改用 `border_strong` |
| 数值框"框中框" | `DragValue` 自带 Button 外框，外面又包了一层 Frame | 去掉外层 Frame |
| 拉丁文标题不加粗 | 粗体字族首选 `SegUIVar.ttf`（可变字体，默认实例是 Regular） | 粗体字族改取 `seguisb.ttf` |
| 侧栏双分隔线 | egui `Panel` 默认自带分隔线，又手画了一条 | 删除手画线 |
| 任务列表每行克隆整个列表 | `for s in app.exam.summaries.clone()` | 克隆一次后遍历 |

审核的总体结论（未修、需要决策）：egui 自绘控件与浏览器渲染在质感上有固定差距，
同一作者的 Koa Relay（`work_dir\relay-rs`，`DESIGN.md` §7.1）也经历过"egui 面板视觉不达标 → 改用 Slint"；
要达到 Koa 的观感，应换 UI 框架并按其设计规范重做，而不是继续在 egui 里逼近 CSS。

1. 用一台有真实阅卷平台账号的机器，在 **trial 模式**下逐项验证：启动/复用系统浏览器、登录态 profile、拾取选择器、截图裁剪坐标、`Input.insertText`、回读、`click` 提交、换卷等待；记录结果并据此修正 `services/browser.rs` 与 `services/cdp.rs`。
2. 补回浏览器阅卷安全闸门与 iframe 支持；评估接入 `platform-presets` 的选择器候选链与漂移检测。
3. 答题卡：PDF 逐页渲染（pdfium/mupdf 或保留 pdf.js 不可选——无 WebView 时需原生渲染库）、批注 JPEG 导出、题区移动/缩放/模板持久化、小键盘给分。
4. 阅卷任务：主观题批量 AI 评分入口、自动保存草稿；批量图片链路对齐旧版 `answer-import` 的对齐/去重/草稿校验。
5. 补 UI 自动化测试（无头 egui 测试框架）与 clippy；图标与 Windows 打包（可选 cargo-packager / Inno Setup）。
6. 收敛 `blank.rs` 与 `sheet.rs`、`ai.rs` 与 `math_integrity.rs` 的重复实现，减少两套口径漂移的风险。

## 2026-12-22 第五轮：五道提交闸门接入浏览器阅卷流程

- `src/ui/panels/browser.rs`：新增驱动状态机（`schedule` / `execute_deferred` / `start_cycle` / `start_manual_fill` / `request_submit` / `handle_next_sample` / `enter_unknown_halt` / `release_guard_halt`），把 `core/submit_guard.rs` 真正接进流程：
  - 闸门 1：`content_token` 对题目截图解码后的像素算 SHA-256 作为卷面指纹，`Cycle` 截图后 `arm_paper`；AI 评分后、填分前重截比对（`VerifyBeforeFill`），提交前再比一次（`VerifyBeforeSubmit`）。
  - 闸门 2：新增 `BrowserCommand::ProbePoint` / `BrowserEvent::Probe`（`services/browser.rs::probe_point_js`），用 `elementFromPoint` 验证目标中心点是输入框且不是提交按钮。
  - 闸门 3：新增 `BrowserCommand::BlurReadback` / `BrowserEvent::Readback`（`blur_readback_js`），失焦后按选择器（坐标模式按坐标）再次回读，用 `geometry::verify_filled_value` 判定。
  - 闸门 4：新增 `BrowserCommand::ButtonState` / `BrowserEvent::ButtonState`（`button_state_js`），`authorize_submit_click` 通过后先把 `guard.take_persist()` 的令牌写入 `PersistedDb::submit_wal` 并 `app.persist()`，然后才允许 `ClickSubmit`。
  - 闸门 5：点击提交后按 `next_timeout_ms` 截止，每约半秒截一次题目区域（`ShotPurpose::NextSample`），两次采样一致且是新卷才 `settle_after_submit → ConfirmedNext`；超时或页面仍是旧卷 → `UNKNOWN_HALT`。
- 停机状态持久化：`PersistedDb` 新增 `submit_wal`、`guard_halted`（serde default 兼容旧配置）；`GradingApp::new_with` 用 `TransactionalSubmitGuard::restore` 恢复；新增 `release_guard_halt`；Slint 浏览器页顶部加红色停机警示条与「人工确认后放行」按钮。
- 手动填分与手动提交也走同一套闸门：`start_manual_fill`（先截图 `ManualArm` 上锁再预检）、`request_submit`（未完成填分与失焦回读则拒绝提交）；`ui_slint/pages/browser.rs` 的 `on_fill_clicked`、`on_submit_clicked`、`on_confirm_steady_ok` 改调这些函数。
- 节流：`schedule` 按 `throttle_ms` 延后每一步，`execute_deferred` 更新时间戳；`next_timeout_ms` 现在有真实用途（点击提交后等待确认换卷的截止时间）。界面文案同步更新。
- 测试：新增 `tests/browser_e2e.rs`（真实无头 Edge + `tests/fixtures/fake-platform.html`：预检脚本三种命中、`Input.insertText` 后失焦回读、按钮状态、闸门授权、真实提交 → 平台「已提交：8」、操作顺序 fill→submit）与 `tests/browser_flow.rs`（真实 `GradingApp` + 本地模拟 AI + 无头 Edge 的完整流程到 `UNKNOWN_HALT`、写盘、放行、账本拒绝重复卷面）。`services/cdp.rs::launch_browser` 在 `STARPAPER_BROWSER_HEADLESS=1` 时追加无头参数。
- 仍未做：`auto_orchestrator.rs`、`picker.rs`、`locator.rs`、`platform_presets.rs`、`dom_probe.rs`、`adapters/` 仍是空占位；页面结构改版检测、`selector.rs` 迷你 DOM 测试夹具、`quality.rs` 测试、`autoloop.rs` 其余用例、真实平台验证、egui 回退移除都未做。界面顶部说明保留"页面改版检测尚未接入；也未在真实阅卷平台上验证过"。
