# StarPaper（Rust 版）交接说明

> 写给下一位接手的开发者或 AI。读完这一页应该能直接开工：知道东西在哪、怎么跑、哪些是真的做完了、哪些还没有。
> 仓库：`D:\_workspace_\repos\starpaper`，Rust 代码在 `rust/`。最近一次提交见 `git log`。

## 1. 这是什么

老师在自己有账号的网阅平台上，让软件帮忙：给答卷评分、把分数填进平台的输入框、（经确认后）提交。
另有本地功能：答题卡填涂识别、整卷成绩汇总、考试档案、学情建议。

- 原版是 Electron + React + TypeScript（`src/`、`tests/`、`package.json`），**保留作行为参照，不要删**。
- 新版是 Rust：业务逻辑在 `rust/src/core` 与 `rust/src/services`，界面用 Slint（`rust/ui/*.slint` + `rust/src/ui_slint/`）。
- 旧版 egui 界面仍在（`rust/src/ui/`），运行 `starpaper.exe --egui` 可打开，作为回退。

## 2. 怎么构建、运行、验证

```powershell
cd D:\_workspace_\repos\starpaper\rust
cargo build --release                                   # 产物 target\release\starpaper.exe（约 25 MB）
cargo run                                               # 直接运行新界面
cargo test --lib                                        # 单元测试（当前 733 项）
cargo test --test workflows                             # 全流程集成测试，不联网（当前 7 项）
cargo test --test cdp_live                              # 真实浏览器冒烟测试，本机 Edge 上跑（当前 2 项）
```

- 工具链是默认的 `stable-x86_64-pc-windows-gnu`，**不要切到 msvc**（本机没有 `link.exe`）。
- 依赖走 rsproxy 镜像，联网时用代理 `http://127.0.0.1:7897`。
- `target/` 会涨到 10 GB 以上。D 盘紧张时可以删 `target\debug`，不影响 release 产物。
- 截图：`pwsh -NoProfile -File D:\_workspace_\work_dir\starpaper-ui-review\capture-variant.ps1 -Style indigo -Theme light -Out <目录>`。
  桌面锁屏时也能截。偶尔会截到全黑的一帧，那是截图时机问题，重截即可。
- 深链到某个面板：设置环境变量 `STARPAPER_START_PAGE=<sheet|paper|exam|browser|single|review|analysis|settings>`。
- 数据目录：默认 `%APPDATA%\starpaper\starpaper.json`；用 `STARPAPER_DATA_DIR` 指定到别处（测试时用）。

## 3. 代码地图

```
rust/
├─ src/
│  ├─ model.rs              全部数据类型，字段名与旧版 JSON 一致（camelCase），可直接读旧配置
│  ├─ core/                 纯逻辑，不联网、不碰文件，全部可单测
│  │  ├─ objective.rs       客观题比对              exam.rs          考试档案、判分、排名
│  │  ├─ review.rs          复核队列                ensemble.rs      多次评分一致性
│  │  ├─ paper.rs           整卷汇总                paper_entry.rs   成绩文本解析
│  │  ├─ analysis.rs        学情建议                sheet.rs         答题卡填涂识别
│  │  ├─ geometry.rs        坐标累加、回读判定、错误分类、幂等提交状态机
│  │  ├─ submit_guard.rs    五道提交闸门（已接入浏览器阅卷流程）
│  │  ├─ autoloop.rs        单份卷子的填分重试                            ← 新移植，测试不全
│  │  ├─ quality.rs         图片质量闸门（有实现，无测试）
│  │  ├─ selector.rs        CSS 兜底选择器（有实现；测试写了但暂不编译，见 §6）
│  │  ├─ auto_orchestrator.rs 连续阅卷执行层状态机（纯逻辑已移植，17 项测试；尚未替换 browser.rs 流程）
│  │  ├─ picker.rs / locator.rs / platform_presets.rs / dom_probe.rs / adapters/
│  │  │                    纯逻辑已移植（含漂移检测、预设匹配、只读探测与七天适配）；尚未接入 browser.rs
│  │  ├─ answer_import.rs / privacy_vault.rs
│  │  │                    批量答卷导入与导出脱敏纯核心（已移植；未接线 UI / DPAPI）
│  │  └─ 浏览器阅卷的驱动状态机在 `ui/panels/browser.rs`（`poll`、`schedule`、`execute_deferred`）
│  ├─ services/             薄绑定
│  │  ├─ store.rs           配置读写     ai.rs       AI 调用（OpenAI 兼容）
│  │  ├─ export.rs          Excel/Markdown 导出       parse.rs    txt/md/docx/pdf 解析
│  │  ├─ cdp.rs             驱动系统 Chrome/Edge（启动、连接、执行脚本、点击、截图）
│  │  └─ browser.rs         后台线程：把界面命令翻译成 CDP 操作，再回报事件
│  ├─ ui_slint/             新界面（Slint）
│  │  ├─ mod.rs             启动窗口、外壳回调、150ms 定时器
│  │  └─ pages/*.rs         每页三个函数：bind（注册回调）/ enter（进入页面时填数据）/ tick（每拍同步）
│  └─ ui/                   旧界面（egui）。注意：pages/*.rs 里复用了它的几个函数，暂时不能删
├─ ui/
│  ├─ theme.slint           三种风格 × 深浅的配色，改颜色只改这里
│  ├─ widgets.slint         自绘组件：Btn、Card、Input、Select、Check、Section（可折叠区）等
│  ├─ app.slint             外壳：侧栏、顶栏、提示条、日志抽屉、状态栏
│  ├─ pages/*.slint         八个页面，每页一个 XxxPage 全局 + XxxView 组件
│  └─ icons/                导航图标与应用图标
├─ tools/make_icon.py       生成图标（需要 PyMuPDF）
├─ tests/                   cdp_live.rs、workflows.rs、browser_e2e.rs、browser_flow.rs、fixtures/（本地假阅卷页面）
└─ README.md / MIGRATION.md 说明与迁移记录
```

页面的写法约定：`.slint` 里的 `export global XxxPage` 存放该页的属性与回调；Rust 侧用 `generated::XxxPage::get(&window)` 读写。
定时器每拍调用每页的 `tick`。**页面不可见时不要在 `tick` 里改写输入框绑定的属性**，否则会打断用户输入。

## 4. 现在能用到什么程度

| 功能 | 状态 | 说明 |
|---|---|---|
| 设置（AI 接口、外观、自动化默认值、数据目录） | 可用 | 有测试 |
| 智能阅卷（单题试评）、复核队列 | 可用 | 逻辑有测试；真实 AI 接口未用真 Key 验证 |
| 整卷阅卷（粘贴成绩、批量图片识别、汇总、导出） | 可用 | 粘贴与导出有测试；图片识别未在真实答卷上验证 |
| 阅卷任务（档案、导入答卷、判分、人工给分、排名、导出） | 可用 | 流程有集成测试 |
| 学情分析 | 可用 | 有测试 |
| 答题卡批改（框选题区、填涂识别、主观题 AI） | 可用 | 填涂识别有测试；框选交互未做自动化验证 |
| 浏览器阅卷（驱动系统浏览器填分、提交） | **部分完成，见 §5** | 五道提交闸门与节流已接入，在本地假阅卷平台 + 无头 Edge 上全流程通过；连续阅卷主状态机与页面改版检测未移植；**未在真实平台验证** |

## 5. 浏览器阅卷：已完成与未完成

这是用户明确不满意过的地方。**仍未在真实阅卷平台上验证**；页面改版检测也还没接入。界面顶部那段说明是当前真实状态，不要提前删。

背景：旧版 `src/main/page/auto-orchestrator.ts` 是连续阅卷的调度状态机，`submit-guard.ts` 是五道提交闸门。
新版在 `rust/src/ui/panels/browser.rs` 里维护一套驱动状态机，**已经把 `core/submit_guard.rs` 的五道闸门接进实际流程**：

| 闸门 | 落在哪 | 行为 |
|---|---|---|
| 1 卷面内容锁 | `content_token` + `guard.arm_paper` | 每份卷用题目截图的像素指纹上锁（不是 URL）；AI 评分后、填分前重截一张比对，不一致 (`PAPER_SWAPPED_BEFORE_FILL`) 就停下；提交前再比一次 (`PAPER_SWAPPED_BEFORE_SUBMIT`)，不一致阻止提交 |
| 2 填分前预检 | `services/browser.rs::probe_point_js` + `can_click_score_input` | 用 `elementFromPoint` 确认中心点是输入框而不是提交按钮；命中提交按钮 (`MISCLICK_WOULD_HIT_SUBMIT`) 或不是输入框都会被拦下 |
| 3 失焦后回读 | `blur_readback_js` + `verify_filled_value` | 填分后先校验 `Input.insertText` 的即时回读，再让输入框失焦（触发框架结算）并按选择器（坐标模式按坐标）重新读一次，只有一致才算过 |
| 4 预写账本 | `authorize_submit_click` → `db.submit_wal` → `app.persist()` → 点击 | 回读一致、按钮可用、卷面未变后，先把卷面指纹写进 `starpaper.json` 的 `submitWAL`（`submitWal`）再点击；同一指纹永不再授权。启动时从文件恢复账本与停机标志 |
| 5 换卷确认 | `handle_next_sample` + `settle_after_submit` + `check_next_paper_stable` | 点击提交后每隔约半秒截一次题目区域，连续两次采样一致且指纹是新卷才确认成功并继续下一份；超时（`next_timeout_ms`）或页面还是旧卷 → 进入 `UNKNOWN_HALT`，**不重试** |

- 停机后状态写入 `starpaper.json` 的 `guardHalted`，重启后仍是停机状态；只能由人确认平台状态后点页面顶部红色警示条里的「人工确认后放行」。放行后账本仍保留，同一份卷面再尝试会被 `ALREADY_DISPATCHED_IN_WAL` 拒绝。
- 操作间隔已真正生效：`ui/panels/browser.rs` 的 `schedule` / `execute_deferred` 让 `throttle_ms` 的每一步（核对截图、预检、填分、提交核对、按钮查询、点击、换卷采样）至少间隔这么久（`execute_deferred` 里更新时间戳）。注意：这里是固定间隔，没有使用 `geometry::throttled_delay` 的随机抖动。
- 手动「填入分数输入框」也走同一套闸门（先截图给当前卷上锁 → 预检 → 填分 → 失焦回读）；未完成填分与回读校验时「提交…」不可用，直接调用也会被 `request_submit` 拒绝。
- 真实浏览器测试：
  - `tests/browser_e2e.rs`：在无头 Edge 上打开 `tests/fixtures/fake-platform.html`，验证预检脚本对输入框/提交按钮/图片的识别、`Input.insertText` 后失焦回读一致、按钮状态脚本、闸门授权与真实点击提交后平台状态为「已提交：8」。
  - `tests/browser_flow.rs`：用本地模拟 AI 服务 + 真实 `GradingApp` 状态机 + 无头 Edge 跑完整流程（自动模式）：上锁 → 评分 → 核对 → 预检 → 填分 → 失焦回读 → 提交前核对 → 查按钮 → 写账本 → 点击提交 → 页面没换卷 → 停机写盘 → 人工放行 → 同一卷再次尝试被账本拒绝。当前 1 项通过。
  - 两个测试只在 `STARPAPER_BROWSER_HEADLESS=1` 时让 `services/cdp.rs::launch_browser` 追加无头参数；`browser_flow.rs` 自己设置了这个环境变量。

还没做的，按顺序：
1. **接入连续阅卷主状态机** `core/auto_orchestrator.rs`（纯逻辑已移植，17 项测试通过）。当前驱动状态机仍是 `ui/panels/browser.rs` 里的流程，后续需用 `auto_orchestrator` 替换/约束现有流程，并补全随机抖动 RNG 注入。
2. **接入页面改版检测**：`picker.rs`、`locator.rs`、`platform_presets.rs`、`dom_probe.rs`、`adapters/` 纯逻辑均已移植（`core/` 下已无空占位）。下一步是把 `picker::detect_drift` 与 `dom_probe` 接入 `ui/panels/browser.rs` 的运行前检查，并按需移植 `declarative.ts` / `adapter-bridge.ts`。
3. 在真实阅卷平台上用**试运行模式**验证（需要用户提供账号）。本地假平台只覆盖了顶层文档、单输入框、单按钮；跨域 iframe（截图点选坐标已实现但流程未在 iframe 夹具上跑过完整测试）、多按钮、平台特有行为都没有验证。
4. 补测试：`selector.rs` 的迷你 DOM 夹具、`quality.rs` 测试、`autoloop.rs` 与旧版 37 项的差距。
5. 移除旧版 egui 界面回退（先把被复用的面板函数搬出 `src/ui/panels/`）。
6. 改版检测接好并真机验证后，再更新或删除界面顶部的说明。

## 6. 已知问题与注意点

- **`selector.rs` 的 42 个测试没有参与编译**：它们依赖一个没写出来的迷你 DOM 夹具（`adapters::testdom::MiniDom` 和 `tests/fixtures` 下的页面）。生产代码可用。补夹具时把文件里 `#[cfg(any())]` 改回 `#[cfg(test)]`。
- **`quality.rs` 有实现没有测试**；`autoloop.rs` 只有 7 个测试（旧版有 37 个）。
- **旧版 egui 界面暂时删不掉**：`src/ui_slint/pages/*.rs` 复用了 `src/ui/panels/{browser,exam,paper,sheet,single}.rs` 里的函数。要删 egui，先把这些函数搬到独立模块。
- **子任务容易中断**：之前并行派出的多个子任务因额度问题中断，留下了空占位文件。接手时以本文件的清单为准，不要假设占位文件里有内容。
- `tests/fixtures/` 下还有跨域 iframe 版假阅卷页面（`fake-platform-iframe.html` / `inner-frame.html`），对应的 iframe 全流程测试还没写。
- `tests/browser_flow.rs` 目前只覆盖自动模式（`Top`）的完整流程；试运行/稳健模式、手动填分路径通过代码复用同一闸门，但没有各自独立的浏览器测试。
- 界面交互（文件对话框、拖拽框选、确认弹层）只做过少量模拟点击，没有系统验证。截图检查覆盖的是各面板首屏的静态状态。
- 工作区自检 `tools\check_layout.ps1` 有 4 项失败，都是别的目录的历史问题，与本项目无关。

## 7. 界面方面的约定

- 风格：简洁，圆角，三种风格（靛墨、黛蓝、绛紫）各有深浅色。用户明确要求**不要照搬别的项目的配色**。
- 不常用的选项收进可折叠区（`widgets.slint` 的 `Section`），首屏只留最常用的。目前设置页和浏览器阅卷页用了，其他页面还没有。
- 设置入口固定在侧栏左下角。
- 输入框、下拉框、勾选框是自绘的，不要换成 Slint 标准控件（它们自带 Windows 蓝，与主题不一致）。
- 没实现的功能不要放可点击的按钮；未验证的能力要在界面上写明。

## 8. 相关文档

- `rust/README.md`：运行方式、面板说明、验证记录。
- `rust/MIGRATION.md`：旧版与新版的模块对照、每轮改动的原因。
- `docs/development-plan.md`：开发计划与剩余任务。
- 仓库根目录 `AGENTS.md`：旧版的工作规则（诚实原则、先测后写等），同样适用于新版。
