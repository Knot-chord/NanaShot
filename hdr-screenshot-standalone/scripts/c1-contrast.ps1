# C0/C1 暗区亮度比测量（docs/04 要求的呈现类验收）
#
# 用途：比较"过渡前/后"两张截图在**同一暗区**的平均亮度，输出比值与判定。
# 背景：C1 = 暗区亮度比；过渡类改动（原生淡入淡出、模糊薄层）不得让暗区亮度
# 跳变（暗闪的量化判据）。阈值默认 1.06（±6%），超过即 fail。
#
# 用法：
#   pwsh -File scripts/c1-contrast.ps1 -Before a.png -After b.png
#   pwsh -File scripts/c1-contrast.ps1 -Before a.png -After b.png -Region 100,100,400,300
#   pwsh -File scripts/c1-contrast.ps1 -Before a.png -After b.png -Threshold 1.10
#
# 说明：Region 省略时取两图重叠区域的**左下角 25% 区域**（截图场景里通常是
# 压暗的背景/空白处，最敏感）。只做统计，不做像素级 diff。

param(
  [Parameter(Mandatory = $true)][string]$Before,
  [Parameter(Mandatory = $true)][string]$After,
  [int[]]$Region,                 # x,y,w,h（省略则自动取左下角 25%）
  [double]$Threshold = 1.06
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

function Load-Bitmap([string]$path) {
  if (-not (Test-Path $path)) { throw "文件不存在: $path" }
  return [System.Drawing.Bitmap]::FromFile((Resolve-Path $path).Path)
}

function Measure-Region([System.Drawing.Bitmap]$bmp, [int]$x, [int]$y, [int]$w, [int]$h) {
  $sum = 0.0
  $n = 0
  # 逐 2 像素采样：亮度统计不需要全像素，速度快且足够稳定
  for ($py = $y; $py -lt ($y + $h); $py += 2) {
    for ($px = $x; $px -lt ($x + $w); $px += 2) {
      $c = $bmp.GetPixel($px, $py)
      # 相对亮度（Rec.709，按 sRGB 直接线性近似即可用于"比值"判据）
      $sum += 0.2126 * $c.R + 0.7152 * $c.G + 0.0722 * $c.B
      $n++
    }
  }
  if ($n -eq 0) { throw "采样区域为空" }
  return $sum / $n
}

$b = Load-Bitmap $Before
$a = Load-Bitmap $After
try {
  if (-not $Region) {
    $w = [Math]::Min($b.Width, $a.Width)
    $h = [Math]::Min($b.Height, $a.Height)
    $Region = @(0, [int]($h * 0.75), [int]($w * 0.5), [int]($h * 0.25))
  }
  $rb = Measure-Region $b $Region[0] $Region[1] $Region[2] $Region[3]
  $ra = Measure-Region $a $Region[0] $Region[1] $Region[2] $Region[3]
  $ratio = if ($rb -le 0.001) { 1.0 } else { $ra / $rb }
  $ok = [Math]::Abs($ratio - 1.0) -le ($Threshold - 1.0)
  "区域: {0},{1} {2}x{3}" -f $Region[0], $Region[1], $Region[2], $Region[3]
  "亮度 before={0:N2} after={1:N2} 比值={2:N3} 阈值=±{3:P0}" -f $rb, $ra, $ratio, ($Threshold - 1.0)
  if ($ok) { "PASS  C1 暗区亮度比在阈值内" } else { "FAIL  C1 暗区亮度比超阈值（疑似暗闪/亮度跳变）" }
  if (-not $ok) { exit 1 }
}
finally {
  $b.Dispose(); $a.Dispose()
}
