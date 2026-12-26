# Electron 打包复用 Windows 桌面版的发布图标，避免旧图稿覆盖星猫和侧栏 SVG。
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$build = Join-Path $root 'build'
New-Item -ItemType Directory -Path $build -Force | Out-Null
foreach ($name in 'icon.ico', 'icon.png') {
    Copy-Item -LiteralPath (Join-Path $root "rust\assets\$name") -Destination (Join-Path $build $name) -Force
}
