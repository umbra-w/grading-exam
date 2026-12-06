# Grading_exam v0.2.0

发布日期：2026-12-06
Git tag：`v0.2.0`（提交 `da871ae` 之后的 release 构建）

## 产物

| 文件 | 体积 | 说明 |
|---|---|---|
| `release/Grading_exam-0.2.0-便携版.exe` | 170.7 MB | 单文件便携版，双击即用，数据落 exe 旁 |
| `release/Grading_exam-0.2.0-免安装.zip` | 281.6 MB | 解压即用，主程序 238 MB |
| `release/win-unpacked/` | — | 解压目录版（开发/调试用） |

- 产品名 `Grading_exam`，版权 `Copyright © 2026 Grading_exam contributors`
- 图标已嵌入（字节级比对通过）
- **未签名**：Windows SmartScreen 会提示"未知发布者"。开源项目常见，但下载前请确认来源。
- 无 NSIS 安装程序（按项目要求只发便携版）

## 本轮主要变更

### 启动（此前长期阻塞）

本机 Electron 一直起不来。本次定位到三条真实原因并修复：

1. 环境变量 `ELECTRON_RUN_AS_NODE=1` 让 `electron.exe` 退化成纯 Node；
2. `"type": "module"` 下主进程产物是 ESM，`electron` 模块不给具名导出；
3. `electron-store` 12 是 ESM-only 且被 externalize，CJS 下 `.default` 不是构造器。

现在开发版与**打包版**都已真机启动（窗口创建 → 页面加载 → ready-to-show）。

### 评分正确性

- `parseStrictScore`：`"8/10"` 不再被拼成 `810` 再夹到满分
- `parsePaperState`：`"未完成"` 不再判成 `task_finished`
- 空白卷低置信保留人工复核；未配标准答案拒绝判分
- 删除 AI 失败时按满分 70%/80% 造分的兜底

### 新模块（Q1–Q8）

| 模块 | 作用 |
|---|---|
| `grading-rubric` | 题目级评分标准（填空/依据/计算/论述），换题只改数据 |
| `grading-calibration` | 校准档位 + 贝叶斯置信界（20 份不再靠点估计放行） |
| `grading-audit` | 每条评分可追溯（rubric 版本、转写、依据、人工改分、回读） |
| `teacher-calibrator` | 老师光环分档校准（样本不足自动回退） |
| `rubric-mining` | 等价表述挖掘 + 反义硬锁（防御/自稳 不再混） |
| `transcribe-fusion` | VLM + OCR 双通道，疑似"替学生改对"时回退 OCR 原文 |
| `rubric-generator` | 槽位守恒 + 五类歧义探针 |
| `submit-guard` | 提交五道闸门；结果不明 `UNKNOWN_HALT` 永不重试 |
| `privacy-vault` | HMAC 盲索引、转写 PII 擦除、导出硬断言 |
| `dom-probe` / `adapter-bridge` | 平台页面探测与读取桥（七天已真机验证） |

### 平台适配（七天网络）

- `/Review` 批改页：适配包 + 夹具 + 15 项测试
- `/record` 回评页：**只读**变体（两页 DOM 不同，2026-12-06 真机发现）
- 真机验证：登录 → 阅卷任务 → 立即进入 → 回评，`pageRead('qitian-review')` 返回
  `detected:true`、读到 `txtDFen`/`txtGFen` 两个分数框、零问题

### 契约与工程

- `CONTRACT.md` 补升 `v1.1` 并重新登记冻结哈希（此前清单与文件不一致导致 `freeze:verify` 长期红）
- 修复 `scripts/make_icon.ps1` 在 PowerShell 7 下的 `DrawLines` 类型错误
- 修复 `scripts/check_package.py` 仍检查 `out/main/index.js`（实际产物已是 `.cjs`）

## 文档

- `README.md`（303 行）已重写为详细教程：快速开始、七个使用场景、设置速查、
  7 条常见问题、数据与隐私、开发者命令。
- `RELEASE-NOTES-v0.2.0.md` 随包附带在 `release/` 目录。

## 验证结果

| 检查 | 结果 |
|---|---|
| `tsc`（node + web） | 0 |
| `vitest` | **1177 项 / 54 套件全过** |
| `ipc:check` | 契约与实现完全对齐 |
| `check:doc-counts` | 1177 项 / 54 套件，与真实一致 |
| `tree:check` | 通过 |
| `freeze:verify` | 全部与清单一致 |
| `check:package` | 生产包校验通过 |
| `verify:artifacts` | 通过（无安装程序、图标嵌入、产品名/版权正确） |
| 打包版启动 | 真机 ALIVE，日志到 ready-to-show，页面从 `app.asar` 加载 |
| `metrics:selftest` / `eval:selftest` | 通过 |

## 已知问题与未验证项

| 项 | 状态 |
|---|---|
| 自动填分/提交（`/Review`） | ⚠ 未验证：需要一场有待阅卷的考试，当前账号任务已完成 |
| 探测回传的 `label` | 空值（人读标签未采集，补 5 行即可） |
| `validate:dataset` | 缺外部数据集 `../Grading_exam_research/标注模板_测试集.csv` |
| 签名 | 未签名，SmartScreen 会提示 |
| 连续阅卷端到端 | 代码完整，未在真机跑完整轮次 |

## 升级提示

- 便携版数据在 exe 旁的 `data/`；系统安装版在 `%APPDATA%\grading-exam`
- 从 0.1.0 升级：配置与复核队列兼容，无需迁移
