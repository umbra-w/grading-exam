# sim —— 无真机、无真实账号、无 API Key 的仿真测试台

真机受限（Electron 本机起不来，见 BLOCKERS B3）+ 没有授权平台账号 + 没有真实答卷，
这三维约束下"能不能验证"这件事，答案不是"不能"，而是**把每一维都换成可控替身**：

| 真实世界缺什么 | 仿真里换成什么 | 能验证什么 | 不能验证什么 |
|---|---|---|---|
| 真网阅平台 | `sim/lib/platform.ts`（行为模型）+ `sim/mock-platform/index.html`（真网页） | 状态机决策、假成功、误触提交、重试边界 | 真实平台的 DOM 结构、风控、验证码 |
| 真答题卡扫描件 | `sim/lib/bubbles.ts`（合成灰度矩阵）+ `artifacts/*.png` | OMR 阈值边界、阴影/噪声/淡铅/双涂 | 真实纸张、笔迹、手机拍摄畸变 |
| 真 AI 模型 | `sim/lib/papers.ts` 的 `mockAiResults`（确定性） | 流水线分流、失败传播、越界、复核闭环 | 模型真实的判分准确率（**永远不能由它得出**） |
| 真教师复核 | 直接调用 `review.ts` 的纯函数 | 队列幂等、夹紧、修正率口径 | 教师实际的判断与工时 |

**结论边界**：这套仿真能证明"代码在受控条件下按设计行事"，
**不能**证明"AI 判分准确率达标"。任何对外数字都必须来自真实答卷 + 教师标注（SPEC §3.2/§3.3）。

---

## 目录

```
sim/
├─ lib/
│  ├─ platform.ts   ★ 假平台：DOM 值 vs 框架值分离，故障可注入（假成功/丢输入/元素消失/坐标偏移/误触提交）
│  ├─ bubbles.ts    ★ 合成填涂行（真值由生成器记账）
│  ├─ papers.ts     ★ 合成试卷/考生/模型输出 + 独立记账的 oracle
│  └─ png.ts          最小灰度 PNG 编码器（60 行，零依赖）
├─ mock-platform/
│  └─ index.html     真网页版网阅平台（受控输入 + 失焦回滚 + 翻页重建 + 故障开关）
└─ artifacts/        扫描件 PNG + 真值表（测试生成，不入库）
```

## 跑场景

```powershell
pnpm sim:test     # 5 个场景（S0 产物 / S1 OMR / S2 整卷 / S3 填分 / S4-S5 复核与对抗）
pnpm sim:scans    # 只重生成 artifacts/ 下的扫描件与 ground-truth.csv
```

## 跑真网页版假平台

```powershell
# 1) 起服务（与仓库的 fixtures 同一套做法）
python -m http.server 8100 --bind 127.0.0.1 --directory sim/mock-platform

# 2) 浏览器打开，先手动确认界面与"失焦即保存"行为
#    http://127.0.0.1:8100/

# 3) 打开故障模式（逗号分隔）
#    ?fault=swallow        填进去的分数会在失焦时被框架回滚 → 假成功
#    ?fault=readonly       分数框只读
#    ?fault=goto           翻页无响应
#    ?fault=submit-hang    提交无响应
```

平台侧探针（供 CDP/断言用）：

```js
window.__MOCK__.submittedCount()   // 真的提交了几份（防重复提交的分母）
window.__MOCK__.saved()            // 框架认为已保存的值（与工具回读对账）
window.__MOCK__.state              // { index, values, submissions }
```

## 用扫描件走真机回归

1. `pnpm sim:scans`，得到 `sim/artifacts/scan-*.png` 与 `ground-truth.csv`；
2. 在应用里导入这些 PNG，按题区框选跑 OMR，导出成绩；
3. 与 `ground-truth.csv` 逐行对账。

预期结果（当前实现的边界，已在 S1 里钉住）：

| 样本 | 预期 | 说明 |
|---|---|---|
| `scan-clean.png` | 10/10 正确 | 干净件是基线 |
| `scan-shadow.png` | 10/10 | 方向性阴影不破坏判定 |
| `scan-noisy.png` | 10/10 | 噪声 ±12、灰纸 235 仍可读 |
| `scan-light-pencil.png` | **10/10 判"未作答"（错误）** | 灰 170 > 阈值 150，已知盲区 |
| `scan-double-mark.png` | 单行返回两位字母 | 单选模式下不判"可疑"，已知盲区 |

> 后两行是**已知缺陷**，不是"仿真通过"。它们已写成断言（`tests/sim/sim-omr.test.ts`），
> 修好之后断言会变红提醒你更新文档 —— 这比把缺陷记在脑子里可靠。
