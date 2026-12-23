# 用像素统计校验 StarPaper 图标（png + ico + 三种主题 Logo）。
#
# 当前图标是 Freeicon flat/two-color 合集的做法：圆形渐变底板 + 白色机器人剪影。
# 检查项：
#   1. 256×256，四角透明、中心不透明（圆形底板）
#   2. 蓝紫渐变底板占主体，白色机器人剪影占比在合理区间（不是空图，也不是一整块白）
#   3. 左上与右下采样颜色不同（渐变生效）
#   4. icon.ico 是多尺寸 PNG-in-ICO，build/icon.png 与 rust/assets/icon.png 一致
#   5. 三种主题 Logo 的 PNG 与 SVG 都存在；SVG 内嵌了机器人素材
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
$transparent = 0; $bg = 0; $glyph = 0; $other = 0
for ($y = 0; $y -lt $h; $y++) {
    for ($x = 0; $x -lt $w; $x++) {
        $c = $bmp.GetPixel($x, $y)
        if ($c.A -lt 16) { $transparent++; continue }
        $r = [int]$c.R; $g = [int]$c.G; $b = [int]$c.B
        if ($r -gt 205 -and $g -gt 205 -and $b -gt 205 -and $c.A -gt 200) { $glyph++ }
        elseif ($b - $g -gt 25 -and $b -gt 110) { $bg++ }
        else { $other++ }
    }
}
function Share([int]$n) { return [math]::Round(100.0 * $n / $total, 2) }
Write-Host ("  透明      {0,7} px  {1,6}%" -f $transparent, (Share $transparent))
Write-Host ("  蓝紫底板  {0,7} px  {1,6}%" -f $bg, (Share $bg))
Write-Host ("  白色剪影  {0,7} px  {1,6}%" -f $glyph, (Share $glyph))
Write-Host ("  其它过渡  {0,7} px  {1,6}%" -f $other, (Share $other))

# 1. 圆形底板：四角透明，中心不透明
$cornerA = @($bmp.GetPixel(0, 0).A, $bmp.GetPixel($w - 1, 0).A, $bmp.GetPixel(0, $h - 1).A, $bmp.GetPixel($w - 1, $h - 1).A)
$centerA = $bmp.GetPixel([int]($w / 2), [int]($h / 2)).A
Write-Host ("  四角 alpha: {0}  中心 alpha: {1}" -f ($cornerA -join ','), $centerA)
if ($cornerA | Where-Object { $_ -gt 8 }) { $fail += '四角不透明（应是圆形底板）' }
if ($centerA -lt 200) { $fail += '中心透明（图形没画上）' }

# 2. 配色与占比
$bgShare = Share $bg; $glyphShare = Share $glyph
if ($bgShare -lt 40) { $fail += "蓝紫底板占比过低（$bgShare%）" }
if ($glyphShare -lt 6) { $fail += "白色剪影几乎没有（$glyphShare%）" }
if ($glyphShare -gt 26) { $fail += "白色过多（$glyphShare%）—— 机器人剪影可能画成了一大块白" }

# 3. 渐变存在：左上应比右下亮
$tl = $bmp.GetPixel(60, 60); $br = $bmp.GetPixel(196, 196)
Write-Host ("  渐变采样 左上 RGB({0},{1},{2})  右下 RGB({3},{4},{5})" -f $tl.R, $tl.G, $tl.B, $br.R, $br.G, $br.B)
if (($tl.R + $tl.G + $tl.B) -le ($br.R + $br.G + $br.B)) { $fail += '左上与右下亮度相同，渐变可能没有生效' }
$bmp.Dispose()

# 4. ICO 多尺寸与 build 副本一致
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

# 5. 三种主题 Logo
foreach ($name in 'indigo', 'azure', 'violet') {
    $png = Join-Path $iconDir "logo-$name.png"
    $svg = Join-Path $iconDir "logo-$name.svg"
    if (-not (Test-Path $png)) { $fail += "缺少 logo-$name.png" }
    if (-not (Test-Path $svg)) { $fail += "缺少 logo-$name.svg" }
    elseif ((Get-Content -Raw -Encoding UTF8 $svg) -notmatch 'data:image/png;base64') { $fail += "logo-$name.svg 没有内嵌机器人素材" }
}

if ($fail.Count) {
    Write-Host "`n  ✗ 图标检查未通过："
    $fail | ForEach-Object { Write-Host "    · $_" }
    exit 1
}
Write-Host "`n  ✓ 图标通过：圆形透明、渐变底板、机器人剪影占比正常、ICO 多尺寸、三套主题 Logo 齐全"
exit 0
