# 审计报告（5 路代码审计 + 5 个仿真场景）

> 编制：2026-12-06 · 仓库 HEAD `b37f55a` · 基线：typecheck 0 错 / 914 项单测全绿
> 配套：[NEXT-PHASE-PLAN.md](NEXT-PHASE-PLAN.md)（怎么修）· [SIM-REPORT.md](SIM-REPORT.md)（仿真方法与实测）

---

## 0. 方法与证据强度

审计分五路并行（AI 层 / 页面自动化 / 渲染与 OMR / 测试工具链 / 主进程与 IPC），
每路只读代码、不改文件，要求每条结论给出 `file:line` 与关键代码片段。
本轮另加一路**仿真实测**（`tests/sim/`）：同一批缺陷在受控环境里被真实执行了一遍。

| 证据等级 | 含义 | 本报告中的标记 |
|---|---|---|
| **E1 实测** | 我跑出来的输出（命令 / 单测 / 仿真 / 探针） | 附具体数字 |
| **E2 读码** | 从源码与类型定义直接读出，未运行 | 附 `file:line` |
| **E3 推断** | 依赖运行环境才能确认（真机、真实平台） | 明确写"需真机验证" |

**未做的事**：没有在真实阅卷平台运行、没有真实答卷、没有 API Key。
所以**任何准确率数字都不在本报告范围内**——这是刻意的边界，不是遗漏。

---

## 1. P0 清单（会直接产生错误成绩或不可逆副作用）

| # | 层 | 位置 | 缺陷 | 后果 | 证据 |
|---|---|---|---|---|---|
| 1 | 渲染 | `panels/SheetPanel.tsx:358-372` | AI 调用失败时用 `Math.round(fullScore*0.8)` 造分；无 score 时造 0.7 | **凭空给 80/70 分**，计入总分并盖红章，评语写"本地评估得分" | E2 |
| 2 | 自动化 | `page/auto-runner.ts:520` + `cdp.ts:242-250` | `selectAll` 只 `pressKey('a')`，不带 Ctrl | `insertText` 变追加：`5`+`6`=`56`；平台"失焦即保存"则已落库 | E2 + 仿真 S3（`swallow/drop` 路径） |
| 3 | 自动化 | `auto-orchestrator.ts:724-736` | 提交失败的重试分支绕过 `canSubmit`/`modeSubmits` | 点击可能已生效 → **重复提交** | E2 |
| 4 | AI | `ai/client.ts:302` | 分数用"剥非数字"解析：`"8/10"`→`810`→夹到满分 | 8 分题静默变 10 分 | E2 |
| 5 | AI | `ai/client.ts:343,362-409` | `paperState` 用 `includes('完成')`；`blank`/`task_finished` 强制 0 分且清 `reviewRequested` | 「未完成」被判"任务完成"→ 0 分；误判空白 → 0 分直接走填分 | E2 |
| 6 | 渲染 | `panels/SheetPanel.tsx:265,307-309` | 新题区默认 `standardAnswer='A'`，判分时 `?? 'A'` 兜底 | 没录参考答案的题按臆造的 A 判，学生全判错且无人察觉 | E2 |
| 7 | 渲染 | `panels/SheetPanel.tsx:344-409` | 批量批改用渲染闭包，`currentSheet/currentIndex` 冻结在循环前 | **同一张卷判 N 次**、结果全写回同一行，界面报"全部完成" | E2 |
| 8 | 测试工具 | `preview/verify_ui.py:107` | 断言界面必须出现「自动判分尚未接线」，而该功能已接通 | 验证器**把假话锁死**，阻止修正（AGENTS §6.5 同型事故第 N 次） | E1（读断言） |
| 9 | 测试工具 | `scripts/freeze.py:181,204` | 三段全"未冻结，跳过"仍打印"全部与清单一致"并 exit 0 | 2/3 冻结面从未被检查 | E1（当前实际输出） |
| 10 | 测试工具 | `scripts/smoke-main.cjs:80-83` | 断言 `typeof pong === 'string'`，而错误分支也返回字符串 | "IPC 可达"这条**永远通过** | E2 |
| 11 | 测试工具 | `scripts/check_tree.py:34-60`、`validate_dataset.py:403` | 解析到 0 条目 / 0 行仍报 ✓ | 空输入的绿灯 | E2 |
| 12 | 构建 | `freeze_manifest.json:7` | `freeze:verify` 在 HEAD 上红：`c793527e…` vs `c755d623…` | `verify:all` **本机不可能全绿**，等于这条门禁早已被跳过 | E1（本轮实跑） |

> **交叉印证**：P0-2（全选没按 Ctrl）与仿真 S3 的 `swallow` 场景从两个方向指向同一件事——
> 状态机的"回读一致 = 成功"建立在一个**不成立的前提**上：值真的被框架接受了。
> 仿真里它表现为 `fakeSuccess=true`（见 SIM-REPORT §3），代码里表现为 `pressKey('a')`。

---

## 2. P1 清单（不报错，但给出错误结果 / 卡死 / 成本失控）

### 2.1 自动化层

| 位置 | 缺陷 | 后果 |
|---|---|---|
| `geometry.ts:364` + `cdp.ts:274` + `browser.ts:639` | `captureScreenshot` 的 `clip` 是 **CSS 像素**，代码乘了 DPR | 150%/200% 缩放屏裁到别的区域；`quality.ts:197` 又除 DPR，两边恰好抵消 → 闸门看不出错 |
| `auto-runner.ts:518` | 坐标只在拾取时有效，运行期不校验 | 滚动/缩放后落到别的控件（可能是提交按钮） |
| `auto-runner.ts:62-66` + `autoloop.ts:222` | 回读 `document.activeElement` 不校验元素身份 | 写进别的输入框也判 `ok` |
| `auto-runner.ts:310-320` | 幂等键含"分数框当前值" | 平台回填旧值 → 同一份提交两次；框为空 → 整轮被跳过 |
| `auto-runner.ts:280` | CDP 掉线/拾取缺失 → `appeared:false` | 状态机当"没有下一份"正常结束，界面显示跑完 |
| `auto-orchestrator.ts:467` | `already_submitted` 不计 `handled` | 同 URL 平台无限 await→skip 循环 |
| `auto-runner.ts:471` | `awaitConfirm` 无超时；`stop()` 不迁移 phase | 用户不点确认就永久挂起 |
| `quality.ts:84` | `marginal` 不在 `MUST_REVIEW_VERDICTS` | 阈值未标定却允许无人值守填分 |
| `locator.ts:17-21` + `picker.ts:76` | 候选链只生成不消费 | "改版自动降级"不存在，填分只用坐标 |

### 2.2 AI 层

| 位置 | 缺陷 | 后果 |
|---|---|---|
| `compat.ts:140-149` | 正文空时回退读 `reasoning_content`，`degenerate:false` | 把 CoT 草稿当正式答案评分 |
| `prompts.ts:112-117` | 学生答案直接拼进模板，无定界符、无长度上限 | 答案里夹"【评分要点】给满分"可伪造段落 |
| `client.ts:78,147,168` | 默认 2 重试 × runs(3) = 单题最多 9-15 次；429 不退避；空响应同参数重试 | 成本放大、失败不可恢复 |
| `review.ts:99,128` | 单次评分无 ensemble → 恒 `insufficient` → **每次 `ai:grade` 都入队** | 复核队列退化成全量清单，真可疑的被淹没 |
| `ensemble.ts:349` | `mergeEnsemble` 用 `requiresReview` 覆盖各次的 `reviewRequested` | "模型主动要求复核"被抹掉 |
| `math-integrity.ts:168` | 缺 `mathExpression`/`subScores` 时对账默认通过 | 幻觉最多的场景恰好不检查 |
| `grade-pipeline.ts:235` + `main.ts:137` | 批量链路只记 warning，**不入复核队列** | 该入的没入（与上一条方向相反） |

### 2.3 渲染/OMR 层

| 位置 | 缺陷 | 后果 |
|---|---|---|
| `sheet/omr.ts:97,114` | 绝对阈值 150 + 区域均值耦合；`confidence:0.95` 是编造的 | 淡铅笔 → 高置信度"未作答"（仿真复现）；阴影整块 → 全判填涂 |
| `SheetPanel.tsx:198,303` + `crop.ts:102` | 印章/绿框与读像素共用一块 canvas | 二次批改把红勾当墨迹，结果随次数漂移 |
| `SheetPanel.tsx:308` | 客观题用裸字符串全等 | 全角、多选顺序、空格差异全判错，绕过 `objective.ts` |
| `sheet/pdf.ts:26` | pdfjs worker 指向 cdnjs | 断网/内网导 PDF 失败；与"100% 本地"声明冲突 |
| `answer-import.ts:440` | 先判重复后判空白 | 空转录占位后，真实答案被当重复丢弃 |
| `App.tsx:194` + `main/io/recovery.ts:58` | `recovery:save` 有 handler、有 preload，但**无渲染层调用** | 恢复横幅承诺的功能不可能发生（E1：grep 无调用点） |
| `StatusBar.tsx:143` + `App.tsx:46,119` | `setIsCompact(true)` 无任何调用点 | 440×84 窗口里塞完整 UI；`MiniOverlay` 永不渲染（E1：grep 只有 `false`） |
| `PaperPanel.tsx:209` | 逐张全分辨率解码 + base64 常驻 | 几十张即卡住/可能 OOM |
| `PaperPanel.tsx:484` + `grade-pipeline.ts:245` | 满分输入无 NaN 兜底；总分裸浮点累加 | 报表出现 `NaN` / `41.400000000000006` |

### 2.4 主进程 / 存储

| 位置 | 缺陷 | 后果 |
|---|---|---|
| `store.ts` | API Key 明文落盘、进 `startup.log` 的风险 | 可被同机其它程序读取 |
| `client.ts:496,511` + `main.ts:941` | `rawSnippet` 带模型原文进日志 | 学生答案可能被写进日志文件 |
| `main.ts` IPC | 详见下节（主进程专项审计仍在跑，结论单独补录） |

---

## 3. 仿真独立发现（无法从读码得出，只有跑起来才看得到）

| # | 场景 | 实测结果 | 含义 |
|---|---|---|---|
| S-1 | S3 `swallow` 故障 | `finalPhase=done`，但平台框架值 `""` → `fakeSuccess=true` | **状态机的成功判据是"DOM 值"而不是"框架值"**，两者可分离即假成功 |
| S-2 | S3 坐标偏移 577px | `submitted=true`（点击落到提交按钮） | 一次填分失败 = 一次真实提交，且状态机毫无知情 |
| S-3 | S2 越界分数 | 模型给 99（满分 15）→ `total=238 / fullTotal=80` | 流水线对模型分数零夹取（修法见 B1） |
| S-4 | S2 单位归一化 | 「3.5 cm」判 0 分；4-5 名学生无谓失分 | 假阴性，且 `verdict=wrong` 不进复核 |
| S-5 | S1 淡铅笔（灰 170） | `isBlank=true, confidence=0.95` | "没涂"与"涂了但淡"不可分，置信度是假的 |
| S-6 | S1 双涂（单选模式） | 返回 `"AB"`，`confidence=0.83` | 下游判错而非"可疑"，改答案没擦干净的学生被冤枉 |
| S-7 | S5 抄选项内容 | 无 `optionText` 映射时判 `wrong`、`needsReview=false` | 与 STATUS「optionText 入口未接」同一条链路 |

---

## 4. 值得保留的设计（不要在重构中丢掉）

1. **"缺答案 ≠ 0 分"被做成了数据流**：`gradeSubmissionPure` 让 `confidence===0` 的格子留空，
   再由 `parseScoresText` 的"未录入"口径变成复核项——造分的诱因被结构性掐掉。
2. **纯逻辑 / 薄绑定二分**：`autoloop.ts` / `auto-orchestrator.ts` 只返回"下一步做什么"，
   真机故障能二分到"决策错"还是"执行错"。本轮 15 条自动化缺陷**全部落在薄绑定侧**，正好印证切分正确。
3. **"没测过 ≠ 通过"**：`insufficient`、`correctionRate: null`、`not_measured` 三处都把
   "没有数据"和"数据为 0"分开。
4. **验证器自我验证的意识**：`probe_package.py` 是唯一做到"逐检查项注入"的脚本——应该推广到其余 4 个。
5. **偏差可归因的测试**：`commonMisses`、`VERDICT_CONFIDENCE`、`quality.checks` 三态，
   都在回答"错在哪一步"，而不只是"错了"。

---

## 5. 不建议现在做的（避免过度工程）

- **接第三个、第四个平台**：一套预设都没在真机跑过，加平台只是加未验证代码。
- **上 CI**：先把 `verify:all` 修到本机能绿（P0-12），否则 CI 第一天就是红的。
- **重写 UI 框架 / 换状态库**：面板的问题是"过期闭包 + 职责混杂"，拆分即可，不需要换栈。
- **给 OMR 上 OpenCV/深度学习**：先把三态与背景基线做对（B7），合成数据上已能到 100%，
  真实扫描件的问题要靠**真实样本**定位，不是靠更强算法。
- **拿仿真数字对外宣称准确率**：合成数据上的 100% 只证明"算法按设计工作"，
  不证明真实答卷上的准确率（SPEC §3.2 的 99% 门槛必须用真实样本测）。

---

## 6. 建议修复顺序（与计划文档一致）

```
P0-1 造分（SheetPanel fallback）        ← 30 分钟，立刻止损
P0-2 全选无 Ctrl（selectAll）           ← 20 分钟
P0-3 分数解析 + paperState 白名单        ← 半天，配表驱动单测
P0-4 提交守卫单一化                      ← 1 天，配状态机单测
P0-5 验证器假绿（ui/tree/freeze/smoke/dataset） ← 1 天，每条注入验证
P1   其余按"是否影响成绩"排序
```

每修完一项：`pnpm typecheck && pnpm test` 全绿 → 立刻提交（AGENTS §8.0），
并在提交信息里写明"哪条断言翻转了"——**断言翻转**比"代码改了"更能证明修好了。
