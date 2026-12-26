# StarPaper

本地运行的 AI 阅卷助手，帮老师批改作业和试卷、把分数填进网阅平台，并整理成绩。

- **浏览器阅卷**：用系统 Edge / Chrome 打开网阅平台，拾取题目区域、分数输入框和提交按钮，AI 评分后填分
- **智能阅卷**：单题试评、多次评分对比，结果可进入复核队列
- **整卷与阅卷任务**：导入答卷图片或粘贴成绩，自动判分、排名，汇总导出 Excel / Markdown
- **答题卡批改**：本地填涂识别，主观题 AI 评分
- **界面主题**支持浅色、深色或跟随系统，窗口标题栏同步切换（`rust/src/ui_slint/mod.rs:86`）

## 快速开始

1. 在 [Releases](https://github.com/umbra-w/StarPaper/releases/latest) 下载 Windows 版（Windows 10/11，64 位）。
   - `StarPaper-v0.3.1-windows-x64.exe`：单文件，双击运行
   - `StarPaper-v0.3.1-windows-x64.zip`：解压后运行，附带说明与许可
2. 运行程序：

```powershell
.\StarPaper-v0.3.1-windows-x64.exe
```

3. 打开「设置」，在「AI 服务」里选择供应商，填写 API 地址、API Key 和模型名称，点「测试连接」，再点「保存」（`rust/ui/pages/settings.slint:108`）。
4. 配置好 AI 后，到左侧对应面板开始使用。第一次用「浏览器阅卷」，先在页面上方填网址、打开页面并登录，再依次拾取题目区域、分数输入框、提交按钮，选择「试运行」开始。

运行时数据保存在 `%APPDATA%\starpaper\starpaper.json`。

## 配置

- **AI 服务**：支持 OpenAI 兼容接口，可预设 OpenAI、DeepSeek、通义千问、智谱、Kimi 等；API Key 只保存在本机。
- **外观**：在「设置 → 外观」选择靛墨、黛蓝或绛紫。选择「跟随系统」后，应用读取 Windows 的应用模式（`rust/ui/pages/settings.slint:63`、`rust/src/ui_slint/mod.rs:99`）。
- **浏览器阅卷**：页面元素靠拾取，不内置平台选择器。选不中的元素可以在页面截图上点选坐标。
- **数据与用量**：「设置 → 数据与用量」可改导出目录、打开数据目录或重置用量统计。

## 使用提示

- 只用于你本人拥有账号、并已获得授权的阅卷平台，并遵守平台规则。
- 七天网络已完成只读回看测试，真实填分和提交仍待验证（`docs/development-plan.md:77`）。首次使用请选「试运行」模式，确认 AI 分数和填分结果正确后，再考虑「稳健」或「自动」模式；「自动」模式会真的点击平台提交按钮。
- 提交前程序会核对卷面没有变化、输入框里的分数与评分一致；如果点击提交后无法确认已换到下一份答卷，程序会停下。请到平台确认该答卷是否已提交，再在页面顶部点「人工确认后放行」；已提交过的答卷不会再次提交。
- 程序未做商业数字签名，Windows 可能提示「未知发布者」，选择「更多信息 → 仍要运行」即可。

## 从源码构建

源码在 `rust/` 目录，需要 Rust 工具链：

```powershell
cd rust
cargo build --release
```

产物在 `rust\target\release\starpaper.exe`。测试与目录说明见 [rust/README.md](rust/README.md)。

## 许可

MIT，见 [LICENSE](LICENSE)。
