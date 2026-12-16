# 逐像素比对两张 PNG：输出单行 JSON + 人类可读摘要，供截图回归区分「有差异」与「出错」。
# 用法：pwsh -File scripts/imgdiff.ps1 -A a.png -B b.png
# 退出码：0 = 像素完全一致；2 = 存在差异；1 = 出错（文件缺失 / 解码失败 / 尺寸不一致）。
param(
  [Parameter(Mandatory = $true)][string]$A,
  [Parameter(Mandatory = $true)][string]$B
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

# 统一取 32bppArgb 像素快照：先按原尺寸绘制到 32bpp 画布，
# 这样不同位深/色彩格式的 PNG 也能直接逐字节比对（2880x1800 约 20MB，可接受）。
function Get-PixelSnapshot([string]$path) {
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "图片不存在：$path" }
  $full = (Resolve-Path -LiteralPath $path).ProviderPath
  $src = [System.Drawing.Image]::FromFile($full)
  try {
    $w = $src.Width
    $h = $src.Height
    $bmp = New-Object System.Drawing.Bitmap($w, $h, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
      $g = [System.Drawing.Graphics]::FromImage($bmp)
      try {
        $g.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceCopy
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::NearestNeighbor
        $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::Half
        $g.DrawImage($src, (New-Object System.Drawing.Rectangle(0, 0, $w, $h)))
      } finally { $g.Dispose() }
      $rect = New-Object System.Drawing.Rectangle(0, 0, $w, $h)
      $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
      try {
        $bytes = New-Object byte[] ($w * $h * 4)
        [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
      } finally { $bmp.UnlockBits($data) }
      return @{ Width = $w; Height = $h; Bytes = $bytes }
    } finally { $bmp.Dispose() }
  } finally { $src.Dispose() }
}

# 逐点比对交给编译后的小助手：PowerShell 的逐字节循环在 5M 像素上太慢
if (-not ('HdrImgDiff' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
public static class HdrImgDiff {
    // 返回差异像素数；out 参数带回最大通道差与首个差异像素坐标（无差异时为 -1）
    public static long Compare(byte[] a, byte[] b, int width, out int maxDelta, out int firstX, out int firstY) {
        long diffPixels = 0;
        maxDelta = 0;
        firstX = -1;
        firstY = -1;
        int pixels = a.Length / 4;
        for (int p = 0; p < pixels; p++) {
            int i = p << 2;
            int d0 = a[i] - b[i];
            int d1 = a[i + 1] - b[i + 1];
            int d2 = a[i + 2] - b[i + 2];
            int d3 = a[i + 3] - b[i + 3];
            if (d0 < 0) d0 = -d0;
            if (d1 < 0) d1 = -d1;
            if (d2 < 0) d2 = -d2;
            if (d3 < 0) d3 = -d3;
            if ((d0 | d1 | d2 | d3) == 0) continue;
            diffPixels++;
            int mx = d0 > d1 ? d0 : d1;
            if (d2 > mx) mx = d2;
            if (d3 > mx) mx = d3;
            if (mx > maxDelta) maxDelta = mx;
            if (firstX < 0) { firstX = p % width; firstY = p / width; }
        }
        return diffPixels;
    }
}
'@
}

try {
  $pa = Get-PixelSnapshot $A
  $pb = Get-PixelSnapshot $B
} catch {
  Write-Error "读取图片失败：$($_.Exception.Message)"
  exit 1
}

if ($pa.Width -ne $pb.Width -or $pa.Height -ne $pb.Height) {
  Write-Error ("尺寸不一致：A={0}x{1}，B={2}x{3}" -f $pa.Width, $pa.Height, $pb.Width, $pb.Height)
  exit 1
}

$total = $pa.Width * $pa.Height
[int]$maxDelta = 0
[int]$firstX = -1
[int]$firstY = -1
$diff = [HdrImgDiff]::Compare($pa.Bytes, $pb.Bytes, $pa.Width, [ref]$maxDelta, [ref]$firstX, [ref]$firstY)

# 机器可读：单行 JSON（字段顺序固定）
$result = [ordered]@{
  diffPixels = [long]$diff
  total      = [long]$total
  maxDelta   = [int]$maxDelta
  firstX     = [int]$firstX
  firstY     = [int]$firstY
}
Write-Output ($result | ConvertTo-Json -Compress)

# 人类可读摘要（Write-Host 走信息流，不污染标准输出的 JSON）
if ($diff -eq 0) {
  Write-Host ("相同：{0}x{1}，共 {2} 像素全一致" -f $pa.Width, $pa.Height, $total)
} else {
  $pct = 100.0 * $diff / [double]$total
  Write-Host ("不同：{0} / {1} 像素（{2:N4}%），maxDelta={3}，首个差异像素 ({4},{5})" -f $diff, $total, $pct, $maxDelta, $firstX, $firstY)
}

if ($diff -eq 0) { exit 0 }
exit 2
