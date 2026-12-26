# StarPaper 开发计划与进度

## 2026-12-26 · Windows 桌面版

默认启动 Slint。用 `cargo run --offline --release --manifest-path rust/Cargo.toml` 从仓库根目录运行，旧 egui 界面仍可用 `--egui` 打开（`rust/src/main.rs:10`）。下方 12 月 22 日的记录保留当时的状态。

| 工作 | 本轮结果 | 实现位置 |
|---|---|---|
| 答题卡 | 图片与 PDF、题区模板、逐份批改、人工改分、批注 PNG | `rust/src/services/sheets.rs:11`、`rust/src/services/sheets.rs:97`、`rust/src/ui_slint/pages/sheet.rs:447` |
| 整卷 | 空白卷拦截、题号对齐、同名分卷、重跑更新原记录 | `rust/src/ui/panels/paper.rs:126`、`:190`、`:343` |
| 阅卷任务 | 自定义任务、待评主观题补评、判分后自动保存 | `rust/src/ui_slint/pages/exam.rs:417`、`:1050`、`:1062` |
| 浏览器 | 悬浮填分、截图质量检查、坐标回读、提交前记账 | `rust/src/ui_slint/mod.rs:242`、`rust/src/ui/panels/browser.rs:658`、`:1183`、`rust/src/services/browser.rs:820` |
| 界面 | 工作区分组、六枚导航图标、答题卡导入引导 | `rust/ui/app.slint:170`、`rust/ui/pages/sheet.slint:394` |

[Gradescope 的待评导航和快捷键](https://guides.gradescope.com/hc/en-us/articles/37290703633677-Submission-navigation-and-keyboard-shortcuts)适合连续批改，桌面版采用「下一份待评」和回车保存人工分数（`rust/ui/pages/sheet.slint:247`、`:494`）。[ZipGrade 的逐题分析](https://support.zipgrade.com/hc/en-us/articles/201168729-How-do-I-get-started-with-ZipGrade)便于查找难题。选中题区可查看本题平均分与计入份数，待评项不计入平均分（`rust/src/ui_slint/pages/sheet.rs:354`）。

**本地验收 DONE**　2026-12-26，Windows。独立复查确认已报问题全部解决，零 P0/P1。

- 在 `rust/` 执行 `cargo build --offline --release`，退出码 0，产物 `rust/target/release/starpaper.exe` 为 27,366,400 字节。用独立的 `STARPAPER_DATA_DIR` 启动，主窗口响应正常，关闭后退出码 0。
- 在 `rust/` 执行 `cargo test --offline --no-fail-fast`，781 项库测试、13 项集成测试通过，0 失败、0 忽略。双页 PDF、八个页面渲染、悬浮窗口布局、在当前任务中保留未保存的标题、人工分保留及模拟 AI 补评见 `rust/src/services/sheets.rs:208` 和 `rust/src/ui_slint/pages/sheet.rs:971`。
- 本地 HTTP 服务和无头 Edge 覆盖重复提交拦截、确认期间分数改变、写盘失败、同主机不同端口的跨源 iframe（`rust/tests/browser_flow.rs:105`、`:275`、`:346`）。
- 在仓库根执行 `npm.cmd run typecheck`，退出码 0。执行 `npm.cmd test`，55 个测试文件、1,223 项通过。仅修复仓库改名后本机失效的 1,554 个依赖目录链接，未升级 Electron 依赖。

### 2026-12-26 · v0.3.1 Windows 标题栏

窗口创建时按当前应用模式指定原生标题栏配色。用户切换主题和跟随系统时复用同一判断。任务栏图标仍按任务栏背景切换（`rust/src/ui_slint/mod.rs:75`、`:86`、`:93`、`:122`、`:183`、`:332`）。

在 `rust/` 执行 `cargo test --locked --offline --no-fail-fast`，784 项库测试和 13 项集成测试通过，0 失败、0 忽略。系统深浅变化和手动覆盖的模拟测试见 `rust/src/ui_slint/mod.rs:370`。独立评审零 P0/P1。

Windows 实测使用独立数据目录。系统保持深色，在设置页依次选择深色、浅色、跟随系统、浅色，再重启。通过 DWM 读取标题栏深色标记，首次启动和上述五个状态依次返回 0、1、0、1、0、0。两次关闭退出码均为 0。

### 2026-12-26 · 窗口拉伸与元素拾取

三张卡片等宽，高 82 px。拾取按钮固定在右上角，坐标与选择器各占一行。超长选择器仅在显示时省略，拾取数据保持完整（`rust/ui/pages/browser.slint:286`、`:321`、`:337`）。

- 截图框选弹窗按可用宽高缩小，保留取消按钮（`rust/ui/pages/browser.slint:773`）。阅卷任务在内容区小于 940 px 时收窄表格列，保留右侧操作（`rust/ui/pages/exam.slint:240`、`:259`、`:322`）。
- 单题试评给满分框保留至少 72 px，长文件名省略显示，无法评分提示独占一行（`rust/ui/pages/single.slint:168`、`:293`、`:318`、`:465`）。复核标题过长时保留操作按钮，评分点换行后仍可整行点击（`rust/ui/pages/review.slint:41`、`:88`、`:136`）。
- 在 `rust/` 运行 `cargo test --offline --no-fail-fast`，784 项库测试和 13 项集成测试通过，0 失败、0 忽略。8 页轮换 1040 × 700、1920 × 700、1040 × 1080、1280 × 860 像素，并带数据往返测试 1148 px 临界宽度。模拟点击拾取、移除截图、展开复核、评分点第二行、取消框选和新建任务（`rust/src/ui_slint/pages/browser.rs:1009`、`rust/src/ui_slint/pages/sheet.rs:999`、`:1046`、`:1070`、`:1075`、`:1083`、`:1097`、`:1159`）。
- `cargo build --offline --release --bin starpaper` 构建成功。Windows 96 DPI 下以独立数据目录启动浏览器阅卷页，对同一窗口连续调整大小 26 次，逐次读回客户区尺寸，窗口均有响应，退出码 0。独立评审零 P0/P1。

### 2026-12-26 · 窗口、任务栏和文件图标

Windows 标题栏和 EXE 采用 A 版金色折角星猫的通用描边图。悬浮窗和侧栏跟随应用深浅色，任务栏单独读取 Windows 任务栏模式（`rust/ui/app.slint:62`、`:104`、`:145`、`rust/src/ui_slint/mod.rs:122`、`:174`）。Electron 打包前同步 Rust 发布图标，避免旧生成器覆盖星猫（`scripts/make_icon.ps1:7`）。

- 仓库根执行 `npm.cmd run icon`，金色折角、眼睛、对勾、深浅轮廓、30 帧 ICO 以及打包副本校验通过（`scripts/check_icon.ps1:47`、`:69`、`:99`）。
- 在 `rust/` 执行 `cargo test --offline --no-fail-fast`，783 项库测试、13 项集成测试通过，0 失败、0 忽略。`cargo build --offline --release --bin starpaper` 退出码 0。独立复查零 P0/P1。
- Windows 实测新 EXE 的资源组 1、3、4 各 10 帧与源 ICO 内容一致（`rust/build.rs:23`、`:32`、`:33`）。在深色任务栏下用 `WM_GETICON` 读回窗口和任务栏图标，分别为 256 × 256、48 × 48 像素，均含金色折角。程序正常退出。浅色任务栏只验证资源，未切换系统设置。

### 2026-12-26 · 星猫图标与跟随系统

Windows 主界面左上角改用 A 版金色折角星猫。侧栏按深浅切换两份 SVG，风格仍可选靛墨、黛蓝、绛紫（`rust/ui/app.slint:145`、`rust/src/ui_slint/mod.rs:62`）。任务栏图标仍跟随 Windows 任务栏模式（`rust/src/ui_slint/mod.rs:122`）。

在「设置 → 外观 → 深浅」选择「跟随系统」即可启用。程序每 2 秒检查 Windows 应用模式，读取失败时使用上次手动选择的深浅。旧配置继续使用原来的手选模式（`rust/ui/pages/settings.slint:75`、`rust/src/model.rs:807`、`rust/src/ui_slint/pages/settings.rs:91`、`rust/src/ui_slint/mod.rs:77`、`:99`、`:332`）。

在 `rust/` 执行 `cargo test --offline --no-fail-fast`，783 项库测试、13 项集成测试通过，0 失败、0 忽略。新增测试覆盖旧配置、模拟系统深浅变化、手动覆盖、切换风格及保存后读回（`rust/src/ui_slint/mod.rs:370`）。独立复查零 P0/P1。

2026-12-26 实测 `cargo build --offline --release --bin starpaper` 成功。用独立数据目录将手选值设为浅色、跟随系统设为开启、风格设为绛紫。在 Windows 应用模式为深色的机器上，设置页显示深色、绛紫、跟随系统和金色折角星猫。窗口正常响应，退出码 0。未改动 Windows 设置。对发布文件执行 `Get-AuthenticodeSignature` 返回 `NotSigned`。

### 2026-12-26 · 阅卷任务默认展示

Windows 桌面版移除地区试卷按钮和内置试题。无任务时只提示新建，学科留空（`rust/ui/pages/exam.slint:309`、`:406`、`rust/src/ui/panels/exam.rs:85`）。旧版生成的指定样卷仅在创建与更新时间相同、无答卷且无成绩时从任务列表隐藏，磁盘档案保留。直接修改档案但未更新时间的空样卷仍会隐藏（`rust/src/ui/panels/exam.rs:28`、`:42`）。

在 `rust/` 执行 `cargo test --offline --no-fail-fast`，782 项库测试和 13 项集成测试通过，0 失败、0 忽略。已验证空白页、用户任务保留、新建不自动写盘和重复打开保留草稿（`rust/src/ui/panels/exam.rs:899`、`rust/src/ui_slint/pages/sheet.rs:1012`）。独立复查零 P0/P1。

`cargo build --offline --release --bin starpaper` 构建成功。新版程序不含原样卷的完整标题和来源文本，隔离启动后主窗口正常响应，关闭退出码 0。

### 2026-12-26 · 七天网络只读验证

在隔离的 Edge 会话中登录七天网络，用 StarPaper 的 CDP 客户端、页面探测脚本和解析器检查已评阅记录。旧版回评页识别到 2 张答题图和 2 个分数框，截图为 1416 × 868 像素（`rust/src/core/dom_probe.rs:36`、`rust/src/services/cdp.rs:938`）。

七天 5.0 以 Canvas 显示答卷。原先缺少图片地址时探测失败，改用可见画布和试题 ID 后，回看页识别到 1 个画布、1 个分数框和提交按钮。返回任务完成页后，探测结果为无可评答卷。输入框命中检查与按钮状态查询只读取页面（`rust/src/core/dom_probe.rs:78`、`:189`、`rust/src/services/browser.rs:710`、`:750`）。

两个界面的浏览器阅卷页均保留「仅限本人账号 · 首次请用试运行模式」，移除笼统的未验证提示（`rust/ui/pages/browser.slint:391`、`rust/src/ui/panels/browser.rs:1439`）。

- 在 `rust/` 执行 `cargo test --offline --no-fail-fast`，782 项库测试、13 项集成测试通过，0 失败、0 忽略。收紧试题 ID 前缀检查后，执行 `cargo test --offline --lib core::dom_probe::tests`，4 项通过，包含任务完成状态反例（`rust/src/core/dom_probe.rs:287`）。独立复查零 P0/P1。
- `cargo build --offline --release --bin starpaper` 退出码 0。更新后的 `rust/target/release/starpaper.exe` 为 27,363,840 字节，独立数据目录下启动正常，关闭后退出码 0。
- **真实平台读写验收 BLOCKED**　所选学校的三项任务均已完成。试运行会实际填分并回读（`rust/src/ui/panels/browser.rs:1100`），本次没有执行填分或提交，也没有向 AI 服务发送答卷。实际模型评分质量和跨站独立进程 iframe 仍待验证。


> 2026-12-22 · Rust + egui 重构任务。旧 Electron 版（`src/`、`package.json`、`tests/`）保留作行为参照，本轮未改动。

## 本轮任务：Rust + egui/eframe 重构

目标：主界面不依赖 Electron / WebView，用 egui + egui_extras 重写；网阅平台辅助批改改为驱动系统 Chrome/Edge（原生 CDP）；交付可编译、可运行的轻量 Windows 桌面应用。

| 阶段 | 内容 | 状态 | 证据 |
|---|---|---|---|
| P0 地基 | crate 骨架、`model.rs`、数据目录决策与 JSON 持久化 | DONE | `services/store.rs` 8 项测试；`cargo build` |
| P1 纯逻辑 | objective / exam / review / ensemble / math_integrity / paper / paper_entry / analysis / grading_rubric / blank / sheet | DONE | 各模块 `#[cfg(test)]`，共 400+ 项 |
| P2 服务层 | AI（OpenAI 兼容 + 提示词 + 清洗 + 多轮）、导出 xlsx/md、解析 txt/md/docx/pdf、CDP 客户端与浏览器启动 | DONE（未真机） | AI mock HTTP 71 项、export 28、parse 44、cdp 24 项 |
| P3 UI 初版 | eframe 壳、主题/字体、侧栏/状态栏/日志抽屉；八个面板 | 被指出不还原（2026-12-22 用户反馈：UI 太丑、不是复刻、图标界面差很多） | — |
| P3.5 UI 复刻 | 按 `src/renderer/styles.css` 逐令牌重写主题；Segoe UI/雅黑/Segoe UI Symbol+Emoji 字体回退（修复侧栏图标与 emoji 缺字）；侧栏 196px mark/左指示条/未读标签；状态栏、200px 日志抽屉；八面板全部按原版卡片/控件/文案/结构重排；新增 2 项无头 egui 渲染测试 | DONE（编译 + 无头渲染测试 + release 启动；无截图目检） | `cargo test --lib` 630 passed（含 `ui::headless_ui_tests` 空/预置数据 × 八面板）；`cargo build --release` 13.82 MB；release 启动存活 |
| P4 打包 | 裸 release exe | DONE | 13.67 MB |
| P5 真机验收 | 真实阅卷平台/CDP、真实 AI Key、真实答题卡、逐面板交互 | TODO | 桌面会话锁屏 + 无平台账号/Key，本轮未做 |

验证命令与输出：

```text
cd D:\_workspace_\repos\starpaper\rust
cargo test --lib   -> 630 passed; 0 failed; 0 ignored
cargo build --release -> Finished; starpaper.exe = 13.82 MB
```

## 2026-12-22 第 24 轮：v0.3.0 发布整理

- 新建 `main-v0.3` 分支作为 Rust 桌面版的主线，旧的 `main` 保留不动。
- 按模块与功能重新组织提交：核心与 egui 界面、Slint 界面与主题图标、提交流程核对、真实浏览器测试、面向使用者的文档、开发文档。
- 根目录 `README.md` 与 `RELEASE-NOTES-v0.3.0.md` 面向使用者重写（按 tech-readme-writer 体例，行数、章节、禁词检查通过）；`rust/README.md` 只保留构建与测试。
- 发布 `v0.3.0`：分支 `main-v0.3`，标签 `v0.3.0`，GitHub Release 附带 Windows 单文件 exe 与 zip。
- 验证：`cargo test --lib` 668；`--test workflows` 7；`--test cdp_live` 2；`--test browser_e2e` 1；`--test browser_flow` 1；`cargo build --release` 通过（约 25.2 MB）。

## 当前状态（2026-12-22 第 23 轮：五道提交闸门接入）

全部验证通过（2026-12-22 实跑）：
`cargo test --lib` 668 项；`--test workflows` 7 项；`--test cdp_live` 2 项（真实 Edge）；
`--test browser_e2e` 1 项（无头 Edge + 假阅卷平台，闸门页面脚本与真实填分/提交）；
`--test browser_flow` 1 项（无头 Edge + 本地模拟 AI + 真实 `GradingApp`，完整闸门流程到停机与放行）。
`cargo build --release` 成功（约 25.2 MB）。交接说明见 [`rust/HANDOFF.md`](../rust/HANDOFF.md)。

| 任务 | 状态 | 说明 |
|---|---|---|
| 八个面板迁移到 Slint；三种风格 × 深浅；新图标 | DONE | 40 张截图核对外观 |
| 应用图标改用用户提供的图稿（透明纸页 + 黄色星星）；侧栏 Logo 改用 PNG | DONE | 仅裁切去白底，不重画内容；来源与处理见 `rust/tools/assets/icon-art.md`；`check_icon` 像素校验通过 |
| 图标外轮廓改为圆角方形，图稿缩到 80% 高居中（修掉上下过长） | DONE | 圆角渐变底板 + 三套主题底色；`check_icon` 校验圆角、底色、图稿占比通过 |
| 图标改为镂空设计：白纸区域挖空透出背景，只留墨线、黄色星星与细节 | DONE | 浅色背景显线稿、深色背景透出深底；`check_icon` 校验透明占比与图稿元素通过 |
| 侧栏改为圆角面板，设置固定左下角；设置页与浏览器页的次要选项收进折叠区 | DONE | 截图核对；其余页面的折叠整理未做 |
| 拾取配置保存与恢复；在截图上点选坐标（用于跨域 iframe） | DONE | 已接通坐标模式的填分与提交 |
| 移植坐标逻辑、提交闸门、单份填分重试 | DONE | 有测试，但闸门尚未接入流程 |
| 把五道提交闸门接入浏览器阅卷的实际流程 | DONE | `ui/panels/browser.rs`：卷面内容指纹上锁与前后复核、`elementFromPoint` 预检、失焦后回读、先写 `submitWal` 落盘再点击、两次采样确认换卷；`UNKNOWN_HALT` 写盘且重启后保持，页面顶部红色警示条可人工放行；`browser_flow` 实测通过 |
| 操作间隔（节流）真正生效 | DONE | `schedule` / `execute_deferred` 让每一步至少间隔 `throttle_ms`（固定间隔，无随机抖动） |
| 端到端测试 `tests/browser_e2e.rs` 与完整流程测试 `tests/browser_flow.rs` | DONE | 均在无头 Edge 上实跑通过；`services/cdp.rs::launch_browser` 支持 `STARPAPER_BROWSER_HEADLESS=1` |
| 移植连续阅卷主状态机 `auto_orchestrator.rs` | DONE（未接线） | 纯逻辑已移植并过 17 项单测（`d1ed320`）；尚未替换 `ui/panels/browser.rs` 现有驱动流程 |
| 页面改版检测（picker、locator、平台预设、页面探测、适配包） | DONE（未接线） | 纯逻辑已全部移植：`locator.rs`（`527a172`）、`platform_presets.rs`（`c2e3f42`）、`picker.rs`（`b154b16`）、`adapters/mod.rs` 与 `dom_probe.rs`（`96f77a4`）；尚未接入 `ui/panels/browser.rs` 运行前检查 |
| 补测试：selector 的迷你 DOM 夹具、quality、autoloop | TODO | |
| 跨域 iframe、试运行 / 稳健 / 手动填分路径的独立浏览器测试 | TODO | 与自动模式共用同一套闸门代码；iframe 夹具已存在 |
| 在真实阅卷平台上用试运行模式验证 | TODO | 需要用户提供账号 |
| 移除旧版 egui 界面回退，缩小程序 | TODO | 先把被复用的函数搬出 `src/ui/panels/` |

## 2026-12-24 ~ 2026-12-25：核心纯逻辑占位清零

- 图标与前期移植（`567c1f4` ~ `e86a5bd`）：高精星猫图标、`answer_import.rs`、`locator.rs`、`platform_presets.rs`、`privacy_vault.rs`（共 703 项单测）。
- 本轮接续移植（`d1ed320`、`b154b16`、`96f77a4`）：`auto_orchestrator.rs`（17 项）、`picker.rs`（7 项）、`adapters/mod.rs`（3 项）、`dom_probe.rs`（3 项），`rust/src/core/` 下空占位全部清零。
- 验证：`cargo test --lib` → `733 passed; 0 failed; 0 ignored`（0.93s）。
- 下一步：① 将 `auto_orchestrator` 与 `picker::detect_drift` / `dom_probe` 接入 `ui/panels/browser.rs`；② 补 `selector.rs` 迷你 DOM 夹具（恢复 42 项测试）、`quality.rs` 测试、`autoloop.rs` 缺口；③ 写跨域 iframe 夹具全流程测试；④ 真实平台账号试运行验证。

## 2026-12-22 第四轮：Slint 界面

| 任务 | 状态 | 证据 |
|---|---|---|
| 主题系统：三种风格 × 深浅，选择可保存 | DONE | 40 张截图核对外观颜色；`workflows` 设置往返测试 |
| 新应用图标与八个线性导航图标，嵌入 exe | DONE | `rust/tools/make_icon.py`；`rust/assets/icon.ico` |
| 八个面板迁移到 Slint | DONE | 各页编译通过、截图边界检查通过；`--egui` 保留为回退 |
| CDP 真机缺陷修复（读取调试端口超时） | DONE | `cargo test --test cdp_live` 在真实 Edge 上 2 通过 |
| 全流程集成测试 | DONE | `cargo test --test workflows` 7 通过 |
| 界面交互的自动化点击验证（对话框、拖拽框选、确认弹层） | TODO | 目前只有静态截图与个别页面的模拟点击 |
| 移除 egui 回退界面、缩小 exe | TODO | 需先搬出被复用的面板函数 |

## 未决项（不得宣称 DONE 的部分）

- 浏览器阅卷的真实平台回归，以及原版五道提交安全闸门、跨域 iframe 拾取、平台适配包与改版检测（本轮明确降级，UI 已标注）。
- 答题卡 PDF 渲染、红笔批注图片导出、题区移动/缩放与模板持久化、小键盘给分。
- 阅卷任务的主观题批量 AI 评分入口与自动保存。
- 真实数据标定：AI 评分准确率、批量图片识别准确率、OMR 在真实扫描件上的阈值。
- 打包（图标嵌入、版本信息、签名、安装器）、UI 自动化测试、clippy 清理。
- UI 复刻仍缺：像素级截图回归（需可用的桌面会话与视觉对比）；悬浮条模式；原版课件级控件细节（egui 自绘无法逐像素一致）。

详细对照、已知差异与后续优先级见 `rust/MIGRATION.md` 与 `rust/README.md`。

星猫图标采用 B 版笑眼、透明底、深色轮廓和蓝色折角（rust/assets/icon.svg:1–6）。Slint 使用 256 px PNG（rust/ui/app.slint:54），Windows 使用 10 档 ICO（rust/build.rs:23）。Pillow 解码核对 16–256 px 全部通过，windres 编译通过。未重编应用。

## Windows 任务栏图标交接（B 版笑眼星猫）

**已接入运行时切换，待浅/深色任务栏肉眼验收。** 图稿已确认，两个 ICO 均通过 Pillow 10 档尺寸、透明角和主体颜色检查。`rust/build.rs` 已嵌入资源 `1`（通用描边 `icon.ico`）、`3`（`taskbar-dark.ico`）、`4`（`taskbar-light.ico`），`rust/src/ui_slint/mod.rs` 按 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme` 在启动与每 2 秒轮询时调用 `winit::window::WindowExtWindows::set_taskbar_icon`（读取失败沿用资源 `1`；应用内主题切换不影响任务栏图标）。保留 `rust/ui/app.slint:54` 窗口图标与 `:117` 侧栏 Logo 不变。

![上排浅色任务栏，下排深色任务栏](taskbar-preview.png)

| Windows 任务栏 | 资源 | 外观 |
|---|---|---|
| 浅色 | [taskbar-light.ico](../rust/assets/taskbar-light.ico) | 深色猫，奶白笑眼 |
| 深色 | [taskbar-dark.ico](../rust/assets/taskbar-dark.ico) | 奶白猫，深色笑眼 |

文件名按任务栏背景命名。两版均为透明底、无描边、蓝色折角。保留 EXE 的通用描边版（rust/build.rs:23），窗口图标和侧栏 Logo 维持原样（rust/ui/app.slint:54、117）。

接入默认 Slint 界面（rust/src/main.rs:9–12，rust/src/ui_slint/mod.rs:87–88、201）。在 Windows 下按 SystemUsesLightTheme 选择图标，启动与系统主题变化时更新任务栏。读取失败时沿用通用图标。项目已有 winit 支持（rust/Cargo.toml:17）。可参考 Koa v0.5.1 的 crates/panel/src/main.rs:618、705–717、894–912。

验收时分别在浅色和深色任务栏启动，再保持应用运行并来回切换 Windows 系统主题。核对任务栏与上图一致。单独改变应用主题时，任务栏图标应保持不变。
