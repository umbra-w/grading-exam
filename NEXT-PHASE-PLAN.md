# 下阶段计划（v0.2 → v1.0）

> 编制：2026-12-06 · 基于本轮实测（`pnpm typecheck` / `pnpm test` / 6 路代码审计 / 5 个仿真场景）
> 关联：[STATUS.md](STATUS.md)（现状）· [BLOCKERS.md](BLOCKERS.md)（阻塞）· [AUDIT-REPORT.md](AUDIT-REPORT.md)（缺陷清单）· [SIM-REPORT.md](SIM-REPORT.md)（仿真实测）· [sim/README.md](sim/README.md)（怎么跑）

---

## 0. 结论与判断

**可以继续做，而且底座比文档里写的更扎实。** 但下一阶段的核心矛盾不是"功能不够"，
而是**"写完了" ≠ "验证过"**：本项目已经有 39 个套件 / 914 项单测、双端严格类型检查、
IPC 契约对账、Edge 无头界面校验，却在三件事上仍然是零证据 ——

1. **真机没跑过**：Electron 在构建机上 `0xC0000005`，`cdp.ts` / `browser.ts` / `auto-runner.ts` 从未被执行过一次；
2. **真实平台没接过**：智学网/好分数只有选择器预设，没有一个字符经过真实 DOM 验证；
3. **真实答卷没批过**：主观题准确率、OMR 在真实扫描件上的表现，全部是空格。

因此下一阶段的排序原则是：**先让"验证"重新可信，再把不可逆动作（提交）焊死，
最后才谈准确率和体验。** 反过来做（先加功能）会让缺陷堆在没人能看见的地方。

### 0.1 本轮实测的基线（可复现）

| 检查 | 结果 | 说明 |
|---|---|---|
| `pnpm typecheck` | ✅ 0 错 | node + web 双 project |
| `pnpm test` | ✅ **914 项 / 39 套件** | 含本轮新增 35 项仿真 |
| `pnpm ipc:check` | ✅ 契约与实现完全对齐（6 个事件真的被 send） | 白名单为空 |
| `pnpm check:doc-counts` | ✅ 914 项 / 39 套件一致 | 已同步 README/STATUS/AGENTS |
| `pnpm freeze:verify` | ❌ **契约哈希漂移** | 冻结 `c793527e…` vs 当前 `c755d623…`（CONTRACT.md 7269B → 7446B） |
| `pnpm sim:test` | ✅ 35 项 | 5 个场景，含 3 项"已知盲区"断言 |
| 真机启动 | ⬜ 未验证 | 修复版 exe 未被双击过 |

> `freeze:verify` 的红是**真问题**，不是环境问题：CONTRACT.md 在冻结后被改过。
> 按 AGENTS §6.8 的纪律，正确处理是裁定后重新冻结并升版本，**不是**把脚本改成跳过。

### 0.2 三个必须先止血的 P0（详见 AUDIT-REPORT.md）

| # | 位置 | 后果 |
|---|---|---|
| P0-1 | `panels/SheetPanel.tsx:358-372` | AI 调用失败时**凭空给 80%/70% 的分数**并计入总分、盖红章 |
| P0-2 | `page/auto-runner.ts:520` + `cdp.ts:242` | `selectAll` 实际只按了 `a`（没有 Ctrl）→ `5`+`6`=`56`，平台"失焦即保存"则已落库 |
| P0-3 | `ai/client.ts:302,343` | 分数解析 `"8/10"`→`810`→夹到满分；`paperState` 子串匹配把「未完成」判成 `task_finished` 并强制 0 分 |

这三条的共同点：**错得没有痕迹**，且都落在"不可逆"或"成绩单看起来正常"的位置。

---

## 1. 阶段划分：四条线，按依赖排序

```
Phase A 可信度重建（1.5 人日） ── 让门禁真的会红，让文档不再说谎
        │
Phase B 判分正确性（3 人日） ──── 分数入口收敛 / 失败不造分 / 归一化补齐
        │
Phase C 自动化安全（3 人日） ──── 提交单一守卫 / 坐标锚定 / 回读认元素
        │
Phase D 仿真→真机双轨（依赖外部资源）
        ├─ D1 仿真扩展（1 人日，本机可做）
        ├─ D2 真机 E2E（0.5 人日，需能起 Electron 的机器）
        └─ D3 指标标定（依赖 E2 教师资源，外部）
        │
Phase E 发布收口（1 人日，D2 之后）
```

**并行性**：A 与 B/C 的改动文件互不重叠（A 动校验器与文档，B 动 `ai/` + 面板，
C 动 `page/`），可 2 人并行；D1 与 A/B/C 完全并行（只动 `tests/sim/` 与 `sim/`）。

---

## 2. Phase A · 可信度重建（1.5 人日）

> 目标：**每一条"✓"都必须证明自己会变红。** 否则后面所有绿灯都不可信。

| 任务 | 做什么 | 改哪里 | 验收证据 |
|---|---|---|---|
| A1 修 `verify_ui.py` 的假断言 | 它正在强制要求界面出现「自动判分尚未接线」，而该功能已接通。删断言、删那句 notice，改为断言「客观题本地比对 / 主观题 AI 评分」；`PANEL_FORBID['paper']` 加「尚未接线」 | `preview/verify_ui.py:107`、`panels/PaperPanel.tsx:436`、文件头 30-41 | 注入删除真实文案 → `ui:verify` 变红 |
| A2 修"空输入即通过"的校验器 | `check_tree.py`（0 条目仍 ✓）、`freeze.py`（三段全跳过仍说"一致"）、`validate_dataset.py`（0 行仍通过） | 三个脚本各加 `if 解析/检查项 == 0 → exit 2` | 各自注入空输入 → 必须 exit≠0 |
| A3 修 `smoke-main.cjs` | ① preload 路径 `.js`→`.cjs`；② Electron 45 的 `console-message` 签名改成 `(event, details)`；③ 断言 `pong === 'ok'` 而不是"是字符串" | `scripts/smoke-main.cjs:34,47,77,83` | 在能起 Electron 的机器上跑；或断言"未注册通道必须失败"的反向用例 |
| A4 数据集路径不再指向库外 | `validate:dataset` 指向 `../Grading_exam_research/`（不存在）→ `verify:all` 必红。改为仓库内 `tests/fixtures/dataset-sample.csv`，缺失时 exit 3（不适用） | `package.json:24`、`scripts/validate_dataset.py` | 本机 `pnpm verify:all` 能真的跑完 |
| A5 契约哈希漂移裁定 | 确认 CONTRACT.md 的变更是否有意：有 → `pnpm freeze:contract` + 升 `contract_v2` + 在 §7 记一笔；无 → 回退 | `CONTRACT.md`、`freeze_manifest.json` | `freeze:verify` 绿，且记录里有理由 |
| A6 把 `probe:package` 纳入 `verify:all` | 唯一"验证器验证器"不该靠人记得手跑 | `package.json:40` | `verify:all` 输出里看到 probe 段 |
| A7 文档同步 | STATUS/README 里"未实现/尚未接线"逐条复核（方法论见 AGENTS §6.4 的 grep） | 文档 | grep 出来的每条都能对应到代码现状 |

**Phase A 完成判据**：`pnpm verify:all` 在本机一条命令跑到绿；并且**任意一条检查被注入故障时会红**（每条至少验证一次）。

---

## 3. Phase B · 判分正确性（3 人日）

| 任务 | 问题 | 修法 | 验收 |
|---|---|---|---|
| B1 分数入口单一化 | 各面板自己算分：`SheetPanel` 造 70/80%，`gradeSubmissionPure` 不夹取（仿真实测：模型给 99 → 总分 238/80） | 新增 `shared/score.ts` 的 `sanitizeScore(raw, fullScore)`：`[0,fullScore]` 夹取 + 0.5 粒度 + 非有限值 → `null`（不是 0）。所有入口（`ai/client.ts`、`grade-pipeline.ts`、`SheetPanel`）都过它 | 单测：`99→15`、`NaN→null`、`-1→0`、`6.5→6.5`；仿真 S2 的"越界不被截断"改为断言被截断 |
| B2 失败不得造分 | `SheetPanel` 两处 fallback 把"没评分"变成"80 分" | 删除 fallback；走 `grade-pipeline` 口径：0 分 + `confidence=0` + `reviewRequested` + 评语「未评分」，印章标"待评" | 组件级测试（jsdom + 假桥）：AI 抛错 → 该题印章为"待评"、总分不含伪造分 |
| B3 解析加固 | `"8/10"→810`；`subScores` 非法项静默记 0 | `asNumber` 只接受纯数值（`/^-?\d+(\.\d+)?$/`）；识别 `n/m` 时按分子且校验 `m === fullScore`；任一项非法整组丢弃 + warning | 表驱动单测 20 例（含 `8/10`、`８/１０`、`6分`、``、`null`） |
| B4 `paperState` 白名单 | 子串匹配把「未完成」判成已完成（P0，会强制 0 分） | 先判否定词（未/没/非/不），再白名单精确匹配，未知值一律 `normal`；`blank` 不得清 `reviewRequested`、必须压 `confidence` | 单测：`"未完成"`、`"部分完成"`、`"task_finished"`、`"已完成"` 四个输入的正确分类 |
| B5 归一化补齐 | 填空题「3.5 cm」被判错（仿真实测：4-5 名学生无谓失分）；`optionText` 无 UI 入口，抄内容被判 `wrong` 而非 `suspect` | ① `NormalizeOptions` 增 `stripUnit`（默认关，按学科/题开）；② `compareObjective` 支持 `acceptable` 等价答案（已实现，补 UI 入口）；③ `SheetPanel:308` 的裸字符串比较换成 `compareObjective` | 单测 + 仿真：单位/全角/多选顺序（`CA` vs `AC`）三种写法都判对 |
| B6 批改不再污染输入 | 印章与绿框画在同一块 `getImageData` 的 canvas 上，二次批改把红勾当墨迹（结果随次数漂移） | 分两层 canvas：底图（只画原图）+ 覆盖层（框/印章）；crop 从底图取 | 仿真：同一张图连续判 3 次，结果必须完全相同 |
| B7 OMR 第三态 | 淡铅笔被判"未作答"且 `confidence 0.95`；双涂在单选模式返回两位字母 | 引入背景基线（题区中位数灰度）+ 三态（填/未填/不确定）；不确定 → `confidence < 0.6` + 强制复核 | 仿真 S1 的"淡铅笔/双涂"两条从"已知盲区"改为"判不确定" |

**Phase B 完成判据**：仿真 S2 的"越界/造分/单位"三条断言全部反转（从"记录缺陷"变成"验证已修"）；
`pnpm test` 全绿；`SheetPanel` 在 AI 失败路径下不产生任何非零分数。

---

## 4. Phase C · 自动化安全（3 人日）

> 这一阶段的唯一 KPI：**重复提交 = 0，错分落库 = 0。**

| 任务 | 问题 | 修法 | 验收 |
|---|---|---|---|
| C1 全选真的全选 | `pressKey('a')` 没有修饰键 → 追加而非替换 | `pressKey('a', { modifiers: 2 })`；填分后断言 `selectionStart===0 && selectionEnd===value.length` | 假 Cdp 契约测试：断言 `Input.dispatchKeyEvent` 收到 `modifiers: 2` |
| C2 提交单一守卫 | 重试分支绕过 `canSubmit` / `modeSubmits`（可能已点击成功 → 重复提交） | 抽 `SubmitGuard`：`arm(id) → unknown → confirm()`；`unknown` 状态**永不重试**，只报"请人工核对"；所有提交路径只经 `guard.trySubmit()` | 状态机单测：`unknown` 后任何重试路径都返回 `endRun('error')` |
| C3 幂等键换成稳定标识 | 幂等键含"分数框当前值"→ 平台回填旧值时同一份可提交两次；框为空时整轮被跳过 | 键只用卷面稳定标识（考号元素文本 / 题目图哈希），配不到就降级"每份需人工确认" | 单测：同一卷换分数 → 键不变；不同卷空框 → 键不同 |
| C4 点击前锚定 | 坐标只在拾取时有效，运行期滚动/缩放后落到别的控件（含提交按钮） | 每次点击前重取 `getBoundingClientRect` + viewport，与拾取时局部坐标比对；偏差 > 阈值 → 中止该份 | 仿真：`coordinateOffset` 场景从"gaveUp 但有 3 次误点"改为"一次都不点" |
| C5 回读认元素 | 回读 `document.activeElement`，不校验是不是拾取的那个框 → 写进别处也算"一致" | 回读前断言元素身份（唯一命中 + rect 匹配），不匹配判 `unreadable` | 假 Cdp：焦点落在别的输入框 → 必须判 `unreadable`，不得 `ok` |
| C6 截图 clip 单位 | `Page.captureScreenshot` 的 clip 是 CSS 像素，代码乘了 DPR → 150%/200% 缩放屏裁错区域（质量闸门恰好抵消，看不出来） | clip 传 CSS 像素；DPR 只在质量判定里归一化 | 真机 150% 缩放下截已知区域一次；或单测 `toDevicePixelClip` 在 DPR=1.5 时的期望值 |
| C7 失败回路不循环 | 质量不合格 → 回"等下一份" → 平台没变 → 重新截同一份（无上限） | 失败绑定"同一 paperId 连续失败 N 次即中止本轮"；`maxPapers=0` 不能作为唯一兜底 | 状态机单测：同一 id 失败 3 次 → `endRun('error')` |
| C8 `awaitConfirm` 超时 | Promise 无超时，用户不点就永久挂起，`running` 永真 | 加确认超时（默认"不确认 = 取消"）；`stop()` 走 `stopAutoState` | 单测：超时后 phase 前进到 `aborted` |

**Phase C 完成判据**：仿真 S3 的"假成功/误触提交"两条断言反转；
`SubmitGuard` 的"unknown 不重试"有专门用例；真机跑一次 6 份卷（`top` 模式）提交计数 == 6。

---

## 5. Phase D · 双轨验证

### D1 仿真扩展（本机，1 人日）

已交付 S0-S5（见 SIM-REPORT.md），下一批：

| 场景 | 内容 | 能证明 |
|---|---|---|
| S6 多平台适配 | 把 `platform-presets.ts` 的三套预设各写成一份假平台 DOM（分数框 type 不同：`number` / `text` / `contenteditable`） | 预设选择器链在三种结构下的命中率 |
| S7 长跑稳定性 | 60 份 × 12 题连续跑，注入随机丢输入/翻页，断言"提交数 == 输入数 − 明确失败数" | 无重复提交、无静默跳过 |
| S8 崩溃恢复 | 跑到一半杀掉 runner，重启后断言恢复点与实际进度一致 | 恢复协议真的能恢复（当前是假的，见 A7） |
| S9 并发 | 同时开两个填分任务 | 全局单例不打架 |

### D2 真机 E2E（0.5 人日，需能起 Electron 的机器）

1. `pnpm dist` 出便携版 → 双击（复核 B3.0 的修复）；
2. 起 `python -m http.server 8100 -d sim/mock-platform`；
3. 用应用打开 `http://127.0.0.1:8100/`（无故障）→ 拾取 → 试运行 1 份 → 对账 `window.__MOCK__.saved()`；
4. 依次开 `?fault=swallow` / `readonly` / `goto`，确认界面**报错而不是沉默**；
5. 用 `sim/artifacts/scan-*.png` 走答题卡工作台，对 `ground-truth.csv` 逐行核。

**判据**：5 个故障下界面都有明确处置；提交计数与预期一致；扫描件结果与真值表一致（除已知盲区）。

### D3 指标标定（外部依赖，不在本团队工期）

- 客观题：真实扫描件 300 题，报"逐题准确率 + 混淆矩阵"，目标 ≥ 99%；
- 主观题：教师双评 + 仲裁 300 题，报 MAE / Kappa / ICC，**永远不与客观题合并成一个数字**（SPEC §3.6）；
- 阈值标定：`0.75` 置信度、`MUST_REVIEW_VERDICTS`、OMR 的 `0.18/150` 全部用数据标，不拍脑袋。

---

## 6. 优化空间（按 ROI 排序）

### A 级（做完立刻减少错误，1-2 小时/项）

| 项 | 收益 | 成本 |
|---|---|---|
| 分数入口单一化（B1） | 一处修，挡住"造分/越界/NaN"三类 | 2h + 20 行测试 |
| 删掉 SheetPanel 的两处 fallback（B2） | 直接消灭"假分数" | 30min |
| 全选加修饰键（C1） | 消灭"5→56"这类拼接错分 | 20min |
| 提交守卫单一化（C2） | 消灭重复提交 | 3h |
| 文档里的假话（A1/A7） | 用户不再去排查不存在的问题 | 1h |

### B 级（结构性收益，0.5-1 天/项）

- **薄绑定契约测试**：给 `auto-runner` 注入假 `Cdp`，断言"只用 `insertText`""提交只在顶层坐标"——不需要 Electron，能覆盖目前 0% 的执行层（最高价值的一项）。
- **面板拆分**：`PaperPanel` 34KB / `SheetPanel` 27KB / `SinglePanel` 27KB，状态与渲染耦合，出现过"过期闭包把同一张卷判 N 次"（P0）。按"纯逻辑 hook + 展示组件"拆。
- **导入性能**：选图后逐张全分辨率解码并常驻 base64（几十张即卡死）。降采样到 640px 再算灰度，分批 setState 出进度。
- **多平台适配层**：`locator.ts` 的候选链目前**只被生成、没人消费**（填分只用坐标）。要么接上，要么删掉承诺。

### C 级（体验与工程卫生）

- 主题/样式令牌收敛（`styles.css` 26KB，类名存在性已有校验）
- 错误文案统一（`classifyError` 已有分类，界面上还有多处直接透出原始 message）
- 日志脱敏：`rawSnippet` 会带模型原文（可能回显学生答案）进日志与 `startup.log`

---

## 7. 里程碑与排期（单人全职估算）

| 里程碑 | 内容 | 人日 | 依赖 |
|---|---|---|---|
| M1 可信基线 | Phase A 全绿 + 每条检查注入验证过 | 1.5 | 无 |
| M2 判分正确 | Phase B + 仿真 S2 断言反转 | 3 | M1 |
| M3 自动化安全 | Phase C + 仿真 S3 断言反转 | 3 | M2（可与 M2 并行） |
| M4 真机可跑 | D1 + D2，5 个故障场景有明确处置 | 1.5 | M3 + 一台能起 Electron 的机器 |
| M5 指标可报 | D3（外部资源） | 外部 | 教师 + 真实答卷 |
| M6 发布 | E：签名/更新通道/README 能力声明收敛 | 1 | M4 |

**关键路径**：M1 → M2 → M4 → M6（约 9 人日）；M5 与其它线并行，但它是**唯一能解锁
"准确率"这类对外数字**的一环，必须尽早启动协调。

---

## 8. 开工第一件事（照做即可）

```powershell
# 0) 先确认基线（应该是 914/39 全绿；freeze:verify 红是已知问题）
pnpm typecheck; pnpm test; pnpm sim:test

# 1) 先修最贵的那个 P0（30 分钟见效）
#    删掉 panels/SheetPanel.tsx:358-372 的两处 fallback，改走 grade-pipeline 口径
#    然后跑：npx vitest run tests/sim/sim-paper-pipeline.test.ts

# 2) 再做 A1（让 ui:verify 不再钉住假话）
#    删 preview/verify_ui.py:107 的「自动判分尚未接线」断言 + 面板里那句 notice

# 3) 每改完一项：typecheck + test → 全绿 → 立刻提交（AGENTS §8.0）
```

**不要在这一阶段做的事**：接更多平台、加新面板、调 UI 主题、写"支持 XX 平台"的文案。
在 M3 之前，任何自动提交路径都不该被打开（`top` 模式会真的点平台的提交按钮）。
