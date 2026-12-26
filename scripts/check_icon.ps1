# 校验金色折角星猫、Windows 多尺寸图标与 Electron 打包副本。
Add-Type -AssemblyName System.Drawing
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$p = Join-Path $root 'rust\assets\icon.png'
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
Write-Host ("  深色猫脸  {0,7} px  {1,6}%" -f $dark, (Share $dark))
Write-Host ("  金色折角  {0,7} px  {1,6}%" -f $yellow, (Share $yellow))
Write-Host ("  米白线条  {0,7} px  {1,6}%" -f $white, (Share $white))
Write-Host ("  蓝紫底板  {0,7} px  {1,6}%" -f $bg, (Share $bg))
Write-Host ("  其它过渡  {0,7} px  {1,6}%" -f $other, (Share $other))

# 1. 四角透明、中心不透明
$cornerA = @($bmp.GetPixel(0, 0).A, $bmp.GetPixel($w - 1, 0).A, $bmp.GetPixel(0, $h - 1).A, $bmp.GetPixel($w - 1, $h - 1).A)
$centerA = $bmp.GetPixel([int]($w / 2), [int]($h / 2)).A
Write-Host ("  四角 alpha: {0}  中心 alpha: {1}" -f ($cornerA -join ','), $centerA)
if ($cornerA | Where-Object { $_ -gt 8 }) { $fail += '四角不透明' }
if ($centerA -lt 200) { $fail += '中心透明（图稿没画上）' }

# 2. 图稿的形状与颜色。按 100 × 100 的 SVG 坐标取折角、眼睛、嘴和顶部轮廓。
function Test-StarcatPixels([System.Drawing.Bitmap]$image, [bool]$darkBackground) {
    $scale = $image.Width / 100
    $fold = $image.GetPixel([int](69*$scale), [int](29*$scale))
    if ($fold.A -lt 230 -or $fold.R -lt 230 -or $fold.G -lt 175 -or $fold.B -gt 155) { '右耳缺少金色折角' }
    foreach ($pt in @(@(31,42), @(69,42), @(48,64))) {
        $c = $image.GetPixel([int]($pt[0]*$scale), [int]($pt[1]*$scale))
        if ($c.A -lt 230 -or $c.B -lt 200 -or $c.R -lt 220) { '笑眼或对勾嘴缺失' }
    }
    $rim = $image.GetPixel([int](50*$scale), [int](19*$scale))
    if ($rim.A -lt 230 -or ($darkBackground -and $rim.R -lt 220) -or (-not $darkBackground -and $rim.R -gt 55)) {
        '轮廓与背景模式不匹配'
    }
}
if ((Share $dark) -lt 30) { $fail += '深色猫脸占比过低' }
if ((Share $yellow) -lt 1 -or (Share $yellow) -gt 3) { $fail += '金色折角面积异常' }
if ((Share $white) -lt 12 -or (Share $white) -gt 24) { $fail += '米白线条面积异常' }
if ((Share $bg) -gt 1) { $fail += '仍有蓝紫底板' }
if ((Share $transparent) -lt 38) { $fail += '透明区域过少' }
$fail += @(Test-StarcatPixels $bmp $true)
$bmp.Dispose()

# 3. 应用和深浅色任务栏各有十档 PNG。检查每帧尺寸和最大帧图稿。
$sizes = 16,20,24,32,40,48,64,96,128,256
foreach ($name in 'icon', 'taskbar-dark', 'taskbar-light') {
    $path = Join-Path $root "rust\assets\$name.ico"
    $bytes = [IO.File]::ReadAllBytes($path)
    if ($bytes.Length -lt 166 -or [BitConverter]::ToUInt32($bytes, 0) -ne 65536 -or
        [BitConverter]::ToUInt16($bytes, 4) -ne $sizes.Count) { $fail += "$name.ico 目录无效"; continue }
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $off = 6 + 16 * $i
        $len = [BitConverter]::ToUInt32($bytes, $off + 8)
        $pos = [BitConverter]::ToUInt32($bytes, $off + 12)
        $size = $sizes[$i]
        if ($pos + $len -gt $bytes.Length -or $len -lt 24 -or
            [BitConverter]::ToUInt32($bytes, $pos) -ne 0x474E5089 -or
            $bytes[$off] -ne ($size % 256) -or $bytes[$off+1] -ne ($size % 256)) {
            $fail += "$name.ico 第 $i 帧目录或 PNG 无效"
            continue
        }
        $stream = [IO.MemoryStream]::new($bytes, $pos, $len, $false)
        try {
            $frame = [System.Drawing.Bitmap]::FromStream($stream)
            try {
                if ($frame.Width -ne $size -or $frame.Height -ne $size) { $fail += "$name.ico 第 $i 帧尺寸错误" }
                if ($size -eq 256) { $fail += @(Test-StarcatPixels $frame ($name -ne 'taskbar-light')) }
            } finally { $frame.Dispose() }
        } finally { $stream.Dispose() }
    }
}
foreach ($name in 'icon.png', 'icon.ico') {
    $src = [IO.File]::ReadAllBytes((Join-Path $root "rust\assets\$name"))
    $dst = [IO.File]::ReadAllBytes((Join-Path $root "build\$name"))
    if (-not [System.Linq.Enumerable]::SequenceEqual[byte]($src, $dst)) { $fail += "build/$name 与发布图标不一致" }
}
foreach ($theme in 'light', 'dark') {
    $svg = Join-Path $iconDir "starcat-$theme.svg"
    if ((Get-Content -Raw -LiteralPath $svg) -notmatch '#FFD176') { $fail += "starcat-$theme.svg 缺少金色折角" }
}

if ($fail.Count) {
    Write-Host "`n  ✗ 图标检查未通过："
    $fail | ForEach-Object { Write-Host "    · $_" }
    exit 1
}
Write-Host "`n  ✓ 图标通过：金色折角星猫、深浅色任务栏、30 个 ICO 图层及打包副本"
exit 0
