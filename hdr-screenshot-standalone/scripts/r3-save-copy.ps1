# R3 断言：同一会话、同一选区，「保存」与「复制」产出的图必须一致。
#
# 背景（docs/01 §4.3）：保存与复制现在共用同一条处理链（prepare_gated → PreparedSdr
# → 编码），复制把「保存会写出的那张 PNG」原样放进剪贴板 CF_PNG，另附 8bit DIBV5
# 给只认位图的老程序。所以最强断言是：**剪贴板 CF_PNG 字节 == 保存的 PNG 文件字节**。
#
# 用法（先做一次人工操作，再跑脚本）：
#   1) 唤醒截图 → 框选 → 确认 → 同一会话里「保存」，紧接着「复制」（中间别改动内容）；
#   2) pwsh -STA -File scripts\r3-save-copy.ps1 [-Save <保存文件>] [-SaveDir <目录>]
# 退出码：0 = 一致；2 = 不一致；1 = 断言无法执行（缺素材/工具）。
param(
  [string]$SaveDir = '',
  [string]$Save = ''
)

$ErrorActionPreference = 'Stop'

function Fail([string]$msg) { Write-Host "FAIL  $msg"; exit 1 }

# ---- 1) 找保存目录 ----
if ([string]::IsNullOrWhiteSpace($SaveDir)) {
  $cfgPath = Join-Path $env:APPDATA 'com.nanashot.screenshot\settings.json'
  if (Test-Path -LiteralPath $cfgPath) {
    try {
      $cfg = Get-Content -LiteralPath $cfgPath -Raw | ConvertFrom-Json
      if ($cfg.saveDir) { $SaveDir = $cfg.saveDir }
    } catch { }
  }
  if ([string]::IsNullOrWhiteSpace($SaveDir)) {
    $SaveDir = Join-Path ([Environment]::GetFolderPath('MyPictures')) 'Screenshots'
  }
}
if (-not (Test-Path -LiteralPath $SaveDir)) { Fail "保存目录不存在：$SaveDir（用 -SaveDir 指定）" }

# ---- 2) 读剪贴板：优先 CF_PNG 原始字节（与保存同源的那份） ----
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$do = [System.Windows.Forms.Clipboard]::GetDataObject()
if ($null -eq $do) { Fail '剪贴板为空——请先在截图会话里点一次「复制」（需 pwsh -STA）' }
$formats = $do.GetFormats()
Write-Host ("剪贴板格式：" + ($formats -join ", "))

$pngBytes = $null
if ($formats -contains 'PNG') {
  $raw = $do.GetData('PNG')
  if ($raw -is [System.IO.Stream]) {
    $ms = New-Object System.IO.MemoryStream
    $raw.CopyTo($ms)
    $pngBytes = $ms.ToArray()
  } elseif ($raw -is [byte[]]) {
    $pngBytes = $raw
  }
}

$clipPng = $null
if ($pngBytes) {
  $clipPng = Join-Path $env:TEMP ("r3_clip_{0}.png" -f (Get-Date -Format 'yyyyMMdd_HHmmss'))
  [System.IO.File]::WriteAllBytes($clipPng, $pngBytes)
  Write-Host "剪贴板 CF_PNG：$clipPng（$($pngBytes.Length) 字节）"
}

# ---- 3) 定位保存文件 ----
if ($Save) {
  if (-not (Test-Path -LiteralPath $Save)) { Fail "指定的保存图不存在：$Save" }
  $match = Get-Item -LiteralPath $Save
} else {
  $img = $null
  try { $img = [System.Windows.Forms.Clipboard]::GetImage() } catch { }
  if ($null -eq $img) { Fail '剪贴板里没有可用位图（且未指定 -Save）' }
  $cw = $img.Width; $ch = $img.Height; $img.Dispose()
  $match = $null
  foreach ($f in (Get-ChildItem -LiteralPath $SaveDir -File -Filter *.png | Sort-Object LastWriteTime -Descending)) {
    try {
      $b = [System.Drawing.Image]::FromFile($f.FullName)
      $same = ($b.Width -eq $cw -and $b.Height -eq $ch)
      $b.Dispose()
      if ($same) { $match = $f; break }
    } catch { }
  }
  if (-not $match) { Fail "保存目录里没有与剪贴板同尺寸（${cw}x${ch}）的 PNG——请确认同一选区先保存后复制" }
}
Write-Host "保存图：$($match.FullName)（$($match.LastWriteTime.ToString('HH:mm:ss'))）"

# ---- 4) 比对 ----
# A. 剪贴板 CF_PNG 与保存文件字节相同 → 直接 PASS（最强证据：复制的就是保存那张）
if ($clipPng) {
  $a = [System.IO.File]::ReadAllBytes($clipPng)
  $b = [System.IO.File]::ReadAllBytes($match.FullName)
  if ($a.Length -eq $b.Length) {
    $diff = 0
    for ($i = 0; $i -lt $a.Length; $i++) { if ($a[$i] -ne $b[$i]) { $diff++; if ($diff -ge 1) { break } } }
    if ($diff -eq 0) {
      Write-Host "PASS  R3：剪贴板 CF_PNG 与保存 PNG 逐字节相同（$($a.Length) 字节）"
      exit 0
    }
  }
  Write-Host "字节不同（clip=$($a.Length) save=$($b.Length)），改按解码 8bit 比较…"
}

# B. 解码到 8bit 比较（位深不同/字节不同时的兜底）
$py = Join-Path $env:TEMP 'r3_compare.py'
@'
import sys, json
import numpy as np
from PIL import Image

a = np.asarray(Image.open(sys.argv[1]).convert('RGB')).astype(np.int16)
b = np.asarray(Image.open(sys.argv[2]).convert('RGB')).astype(np.int16)
if a.shape != b.shape:
    print('FAIL  尺寸不一致', a.shape, b.shape)
    sys.exit(2)
d = np.abs(a - b).max(axis=2)
n = d.size
gt0 = int((d > 0).sum())
gt1 = int((d > 1).sum())
mx = int(d.max())
print(json.dumps({'diffPixels': gt0, 'gt1': gt1, 'total': n, 'maxDelta': mx}))
if gt1 == 0:
    print('PASS  8bit 层面最大差 %d（<=1）' % mx)
    sys.exit(0)
ys, xs = np.where(d > 1)
print('FAIL  >1 像素 %d 个（%.3f%%），最大差 %d，首个 (%d,%d)'
      % (gt1, gt1 * 100.0 / n, mx, xs[0], ys[0]))
sys.exit(2)
'@ | Set-Content -LiteralPath $py -Encoding UTF8

$left = if ($clipPng) { $clipPng } else {
  $tmp = Join-Path $env:TEMP ("r3_copy_{0}.png" -f (Get-Date -Format 'yyyyMMdd_HHmmss'))
  $img = [System.Windows.Forms.Clipboard]::GetImage()
  $img.Save($tmp, [System.Drawing.Imaging.ImageFormat]::Png)
  $img.Dispose()
  $tmp
}
& python $py $left $match.FullName
$code = $LASTEXITCODE
switch ($code) {
  0 { Write-Host 'PASS  R3：保存与复制一致（差 <=1）'; exit 0 }
  2 { Write-Host 'FAIL  R3：保存与复制存在超过 1 的像素差（见上）'; exit 2 }
  default { Fail "比对脚本执行失败（exit=$code）" }
}
