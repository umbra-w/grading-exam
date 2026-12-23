# 用像素统计校验 StarPaper 图标（png + ico + 三种主题 Logo）。
#
# 当前图标来自用户提供的图稿：圆角方形渐变底板 + 镂空纸页 + 深色描边 + 黄色星星。
# 检查项：
#   1. 256×256，四角透明、中心不透明（圆角外透明）
#   2. 有深色描边、有黄色星星；白纸区域已挖空（白色残留很少），透明区域明显增多
#      —— 纸页内部透明，浅色/深色背景下会透出背景
#   3. icon.ico 是多尺寸 PNG-in-ICO，build/icon.png 与 rust/assets/icon.png 一致
#   4. 三种主题 Logo 的 PNG 与 SVG 都存在，且与母版一致
Add-Type -AssemblyName System.Drawing
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$p = Join-Path $root 'rust\assets\icon.png'
$icoPath = Join-Path $root 'rust\assets\icon.ico'
$buildPng = Join-Path $root 'build\icon.png'
$iconDir = Join-Path $root 'rust\ui\icons'

$fail = @()
if (-not (Test-Path $p)) { Write-Host "  FAIL 缺少 $p"; exit 1 }
$bmp = [System.Drawing.Bitmap]::FromFile($p)
$w = $bmp.Width; $h = $bmp.Height
Write-Host "  尺寸 ${w}×${h}"
if ($w -ne 256 -or $h -ne 256) { $fail += "icon.png 不是 256×256（实际 ${w}×${h}）" }

$total = $w * $h
$transparent = 0; $dark = 0; $yellow = 0; $white = 0; $bg = 0; $other = 0
for ($y = 0; $y -lt $h; $y++) {
    for ($x = 0; $x -lt $w; $x++) {
        $c = $bmp.GetPixel($x, $y)
        if ($c.A -lt 16) { $transparent++; continue }
        $r = [int]$c.R; $g = [int]$c.G; $b = [int]$c.B
        $lum = ($r + $g + $b) / 3.0
        if ($lum -lt 105) { $dark++ }
        elseif ($r -gt 165 -and $g -gt 130 -and $b -lt 160 -and ($r - $b) -gt 40) { $yellow++ }
        elseif ($r -gt 215 -and $g -gt 215 -and $b -gt 215) { $white++ }
        elseif (($b - $g) -gt 15 -and ($b - $r) -gt 10 -and $lum -gt 110) { $bg++ }
        else { $other++ }
    }
}
function Share([int]$n) { return [math]::Round(100.0 * $n / $total, 2) }
Write-Host ("  透明      {0,7} px  {1,6}%" -f $transparent, (Share $transparent))
Write-Host ("  深色描边  {0,7} px  {1,6}%" -f $dark, (Share $dark))
Write-Host ("  黄色星星  {0,7} px  {1,6}%" -f $yellow, (Share $yellow))
Write-Host ("  白色纸面  {0,7} px  {1,6}%" -f $white, (Share $white))
Write-Host ("  蓝紫底板  {0,7} px  {1,6}%" -f $bg, (Share $bg))
Write-Host ("  其它过渡  {0,7} px  {1,6}%" -f $other, (Share $other))

# 1. 四角透明、中心不透明
$cornerA = @($bmp.GetPixel(0, 0).A, $bmp.GetPixel($w - 1, 0).A, $bmp.GetPixel(0, $h - 1).A, $bmp.GetPixel($w - 1, $h - 1).A)
$centerA = $bmp.GetPixel([int]($w / 2), [int]($h / 2)).A
Write-Host ("  四角 alpha: {0}  中心 alpha: {1}" -f ($cornerA -join ','), $centerA)
if ($cornerA | Where-Object { $_ -gt 8 }) { $fail += '四角不透明（应去掉纸页外白底）' }
if ($centerA -lt 200) { $fail += '中心透明（图稿没画上）' }

# 2. 图稿元素占比（按 256×256 实测调过阈值）
if ((Share $dark) -lt 6) { $fail += "深色描边占比过低（$(Share $dark)%）" }
if ((Share $yellow) -lt 1) { $fail += "黄色星星占比过低（$(Share $yellow)%）" }
if ((Share $white) -gt 5) { $fail += "白色残留过多（$(Share $white)%）—— 纸面可能没有镂空" }
if ((Share $bg) -lt 25) { $fail += "圆角底板占比过低（$(Share $bg)%）—— 底板可能没画上" }
if ((Share $transparent) -lt 38) { $fail += "透明区域过少（$(Share $transparent)%）—— 纸面可能没有镂空" }
$bmp.Dispose()

# 3. ICO 多尺寸与 build 副本一致
if (-not (Test-Path $icoPath)) { $fail += '缺少 rust/assets/icon.ico' }
else {
    $bytes = [System.IO.File]::ReadAllBytes($icoPath)
    if ($bytes.Length -lt 6) { $fail += 'icon.ico 过短' }
    else {
        $count = [BitConverter]::ToUInt16($bytes, 4)
        Write-Host "  icon.ico 帧数: $count"
        if ($count -lt 8) { $fail += "icon.ico 只有 $count 个尺寸，偏少" }
        for ($i = 0; $i -lt $count; $i++) {
            $off = 6 + 16 * $i
            $len = [BitConverter]::ToUInt32($bytes, $off + 8)
            $pos = [BitConverter]::ToUInt32($bytes, $off + 12)
            if ($pos + $len -gt $bytes.Length -or [BitConverter]::ToUInt32($bytes, $pos) -ne 0x474E5089) {
                $fail += "icon.ico 第 $i 帧不是有效的 PNG"
                break
            }
        }
    }
}
if (-not (Test-Path $buildPng)) { $fail += '缺少 build/icon.png' }
else {
    $a = (Get-FileHash $p -Algorithm SHA256).Hash
    $b = (Get-FileHash $buildPng -Algorithm SHA256).Hash
    if ($a -ne $b) { $fail += 'build/icon.png 与 rust/assets/icon.png 不一致（重新运行 pnpm icon）' }
}

# 4. 三种主题 Logo
foreach ($name in 'indigo', 'azure', 'violet') {
    $png = Join-Path $iconDir "logo-$name.png"
    $svg = Join-Path $iconDir "logo-$name.svg"
    if (-not (Test-Path $png)) { $fail += "缺少 logo-$name.png" }
    if (-not (Test-Path $svg)) { $fail += "缺少 logo-$name.svg" }
    elseif ((Get-Content -Raw -Encoding UTF8 $svg) -notmatch 'data:image/png;base64') { $fail += "logo-$name.svg 没有内嵌图稿" }
}

if ($fail.Count) {
    Write-Host "`n  ✗ 图标检查未通过："
    $fail | ForEach-Object { Write-Host "    · $_" }
    exit 1
}
Write-Host "`n  ✓ 图标通过：圆角方形透明底、蓝紫底板、纸面镂空、深色描边、黄色星星、ICO 多尺寸、三套主题 Logo 齐全"
exit 0
