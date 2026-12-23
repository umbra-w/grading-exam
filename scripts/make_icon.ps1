# 生成 StarPaper 应用图标与导航图标。
#
# 应用图标使用用户提供的图稿：rust/tools/assets/icon-art.png
# （纸页折角 + 黄色星星的手绘风格图，已裁切、去外侧白底；来源见 rust/tools/assets/icon-art.md）。
# 本脚本把图稿按 80% 高度居中放进圆角方形渐变底板（三套主题各一色），
# 并把白纸区域挖空成透明（镂空），只留墨线、黄色星星与细节；再缩放、拼多尺寸 ICO 与导出侧栏 Logo。
#
# 一次生成：
#   rust/assets/icon.{png,ico,svg}                Rust 桌面版（Slint / exe 资源）
#   rust/ui/icons/logo-{indigo,azure,violet}.{png,svg}  侧栏三套主题 Logo
#   rust/ui/icons/nav-*.svg                       八个线性导航图标
#   build/icon.{png,ico}                          旧版 Electron 打包使用的图标
#
# 依赖：Python + Pillow。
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
