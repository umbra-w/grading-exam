# 生成 StarPaper 应用图标与导航图标。
#
# 图形定义在 rust/tools/make_icon.py：按 Freeicon flat/two-color 图标合集的做法，
# 用主题渐变圆形底板 + Freeicon「机器人 填充」白色剪影。素材来源与许可见
# rust/tools/assets/robot-fill.md。
#
# 一次生成：
#   rust/assets/icon.{png,ico,svg}                Rust 桌面版（Slint / exe 资源）
#   rust/ui/icons/logo-{indigo,azure,violet}.png  侧栏三种主题的 Logo（同时留有 SVG 内嵌版）
#   rust/ui/icons/nav-*.svg                       八个线性导航图标
#   build/icon.{png,ico}                          旧版 Electron 打包使用的图标
#
# 依赖：本机 Microsoft Edge 或 Google Chrome（无头渲染渐变 SVG）、Pillow。
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$env:PYTHONDONTWRITEBYTECODE = '1'
$env:PYTHONUTF8 = '1'
Push-Location $root
try {
    python (Join-Path $root 'rust\tools\make_icon.py')
    if ($LASTEXITCODE -ne 0) { throw "make_icon.py 退出码 $LASTEXITCODE" }
} finally {
    Pop-Location
}
