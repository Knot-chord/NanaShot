# 阶段验收脚本（P0 仪器协议 C0 / C1 / C3 的自动化外壳）
#
# 用法：
#   pwsh -File scripts/verify-stage.ps1 -Stage p0
#   pwsh -File scripts/verify-stage.ps1 -Stage p0 -SkipC0        # 只做 C1 快照
#   pwsh -File scripts/verify-stage.ps1 -Stage p1 -DiffA a.png -DiffB b.png
#
# 它做什么：
#   1) 以 NLS_NO_SELF_EXCLUDE=1 启动 dev（可叠加 NLS_HDR_DIAG=1）
#   2) 等页面就绪 → 模拟热键唤出会话 → 等 HDR 层 ready
#   3) 调 scripts/observe.ps1 抓合成帧（FFmpeg ddagrab，外部观察者）
#   4) Esc 收口、杀掉 dev 进程树
#   5) C0 阳性/阴性判定 + 归档 report.md
#
# 退出码：0 = 全部通过；1 = 失败（原因逐一打印）
param(
  [Parameter(Mandatory = $true)][string]$Stage,
  [switch]$SkipC0,
  [int]$ReadyTimeoutSec = 60,
  [int]$SessionTimeoutSec = 45,
  [string]$DiffA,
  [string]$DiffB
)
$ErrorActionPreference = 'Stop'

$root = Split-Path $PSScriptRoot -Parent
$repo = Split-Path $root -Parent
$stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
$outDir = Join-Path (Join-Path (Split-Path $repo -Parent) '临时\observe') ("{0}_{1}" -f $Stage, $stamp)
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$fail = New-Object System.Collections.ArrayList
function Step($msg) { Write-Host "==> $msg" -ForegroundColor Cyan }
function Ok($msg) { Write-Host "  PASS  $msg" -ForegroundColor Green }
function Bad($msg) { Write-Host "  FAIL  $msg" -ForegroundColor Red; [void]$fail.Add($msg) }

function Log-Path { Join-Path $root ("logs\info\nahida-{0}.log" -f (Get-Date -Format 'yyyy-MM-dd')) }

function Read-NewLog([long]$offset) {
  $p = Log-Path
  if (-not (Test-Path $p)) { return '' }
  $fs = [System.IO.File]::Open($p, 'Open', 'Read', ([System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete))
  try {
    if ($offset -gt $fs.Length) { $offset = 0 }
    $fs.Position = $offset
    $sr = New-Object System.IO.StreamReader($fs)
    return $sr.ReadToEnd()
  } finally { $fs.Dispose() }
}

function Log-Length {
  $p = Log-Path
  if (Test-Path $p) { return (Get-Item $p).Length }
  return 0
}

Add-Type -MemberDefinition @'
[DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
'@ -Name Keys -Namespace VerifyStage -ErrorAction SilentlyContinue

function Press-ShiftF1 {
  [VerifyStage.Keys]::keybd_event(0x10, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 30
  [VerifyStage.Keys]::keybd_event(0x70, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60
  [VerifyStage.Keys]::keybd_event(0x70, 0, 2, [UIntPtr]::Zero)
  [VerifyStage.Keys]::keybd_event(0x10, 0, 2, [UIntPtr]::Zero)
}

function Press-Esc {
  [VerifyStage.Keys]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 40
  [VerifyStage.Keys]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero)
}

function Stop-App {
  # 三轮循环会反复起停 dev：除应用本体与 vite 外，也要收掉 tauri/cargo 子进程，
  # 否则上一轮残留会占住 1420 端口，让下一轮 beforeDevCommand 直接失败。
  Get-Process NanaShot -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  Get-CimInstance Win32_Process -Filter "Name='node.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.CommandLine -like '*dev-vite.mjs*' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -in @('cargo.exe', 'tauri.exe', 'pnpm.exe') -and $_.CommandLine -like '*dev*' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  # 释放 1420（vite 默认端口），避免下一轮启动即失败
  Get-NetTCPConnection -LocalPort 1420 -ErrorAction SilentlyContinue |
    ForEach-Object { Stop-Process -Id $_.OwningProcess -Force -ErrorAction SilentlyContinue }
}

# 红覆盖率：抽 9x9 网格，统计「R>200 且 G<80 且 B<80」的比例
function Measure-RedRatio([string]$png) {
  Add-Type -AssemblyName System.Drawing
  $bmp = [System.Drawing.Bitmap]::FromFile($png)
  try {
    $hit = 0; $total = 0
    for ($i = 1; $i -le 9; $i++) {
      for ($j = 1; $j -le 9; $j++) {
        $x = [int]($bmp.Width * $i / 10); $y = [int]($bmp.Height * $j / 10)
        $c = $bmp.GetPixel($x, $y)
        $total++
        if ($c.R -gt 200 -and $c.G -lt 80 -and $c.B -lt 80) { $hit++ }
      }
    }
    return [double]$hit / $total
  } finally { $bmp.Dispose() }
}

# 平均亮度（Rec.709 加权）：用于数值判「压暗是否在」，不靠肉眼
function Measure-MeanLum([string]$png) {
  Add-Type -AssemblyName System.Drawing
  $bmp = [System.Drawing.Bitmap]::FromFile($png)
  try {
    $sum = 0.0; $n = 0
    for ($y = [int]($bmp.Height * 0.15); $y -lt [int]($bmp.Height * 0.85); $y += 17) {
      for ($x = [int]($bmp.Width * 0.15); $x -lt [int]($bmp.Width * 0.85); $x += 17) {
        $c = $bmp.GetPixel($x, $y)
        $sum += 0.2126 * $c.R + 0.7152 * $c.G + 0.0722 * $c.B
        $n++
      }
    }
    return [math]::Round($sum / [Math]::Max(1, $n), 1)
  } finally { $bmp.Dispose() }
}

# 一次「起 dev → 唤出会话 → 抓帧 → 收口」的完整轮次
function Invoke-Capture([string]$name, [string]$diag) {
  Step "轮次 $name（NLS_HDR_DIAG=$(if ($diag) { '1' } else { '0' })）"
  Stop-App
  Start-Sleep -Milliseconds 600

  if ($diag) { $env:NLS_HDR_DIAG = '1' } else { Remove-Item Env:NLS_HDR_DIAG -ErrorAction SilentlyContinue }
  $env:NLS_NO_SELF_EXCLUDE = '1'

  $before = Log-Length
  $out = Join-Path $outDir ("dev_{0}.log" -f $name)
  $err = "$out.err"
  $dev = Start-Process pnpm.cmd -ArgumentList 'dev' -WorkingDirectory $repo -NoNewWindow -PassThru `
    -RedirectStandardOutput $out -RedirectStandardError $err

  # 1) 等页面首航：master 的稳定就绪标志是 `[page] handshake: Loaded → Ready`
  #    （`首航时间线` 只在特定路径打印，不能作为判据）
  $ready = $false
  for ($i = 0; $i -lt ($ReadyTimeoutSec * 2); $i++) {
    Start-Sleep -Milliseconds 500
    $tail = Read-NewLog $before
    if ($tail -match 'handshake: Loaded → Ready') { $ready = $true; break }
  }
  if (-not $ready) { Bad "$name：页面未就绪（$ReadyTimeoutSec s）"; Stop-App; return $null }
  Ok "$name：页面就绪"

  # 2) 唤出会话
  # 2) 唤出会话
  #    dev 模式首航可能被看门狗补导航拖到 ~20s（Vite + WebView2 冷启），热键按早了
  #    会落空。所以按"重试 + 分段等待"来：共 SessionTimeoutSec，每段最多 8s，未就绪
  #    就再按一次热键（全局热键幂等，重复按只会被会话互斥吞掉，不会开两会话）。
  $before2 = Log-Length
  $sessionOk = $false
  $deadline = (Get-Date).AddSeconds($SessionTimeoutSec)
  while (-not $sessionOk -and (Get-Date) -lt $deadline) {
    Press-ShiftF1
    $segEnd = (Get-Date).AddSeconds(8)
    while ((Get-Date) -lt $segEnd) {
      Start-Sleep -Milliseconds 500
      $tail2 = Read-NewLog $before2
      if ($tail2 -match '\[hdr-layer\] ready') { $sessionOk = $true; break }
      if ($tail2 -match 'unavailable') { Bad "$name：HDR 层不可用"; Stop-App; return $null }
    }
    if (-not $sessionOk) { Write-Host "  ...会话未就绪，重按热键（剩余 $([int]((($deadline)-(Get-Date)).TotalSeconds))s）" -ForegroundColor DarkYellow }
  }
  if (-not $sessionOk) { Bad "$name：会话未就绪"; Stop-App; return $null }
  Ok "$name：HDR 层 ready"

  # 3) 抓帧（外部观察者）
  Start-Sleep -Milliseconds 800
  $png = Join-Path $outDir ("{0}.png" -f $name)
  & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'observe.ps1') -Out $png | Out-Null
  if (Test-Path $png) { Ok "$name：抓帧 $(Split-Path $png -Leaf)" } else { Bad "$name：抓帧失败" }

  # 4) 收口
  Press-Esc
  Start-Sleep -Milliseconds 800
  Stop-App
  Remove-Item Env:NLS_NO_SELF_EXCLUDE -ErrorAction SilentlyContinue
  return $png
}

# ---------------- 主流程 ----------------
$report = @()
$report += "# 阶段验收：$Stage"
$report += ""
$report += "- 时间：$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"
$report += "- 分支：$(git -C $repo rev-parse --abbrev-ref HEAD)"
$report += "- 提交：$(git -C $repo rev-parse --short HEAD)"
$report += "- 输出目录：$outDir"
$report += ""

if (-not $SkipC0) {
  $on = Invoke-Capture -name 'diag_on' -diag '1'
  if ($on) {
    $ratio = Measure-RedRatio $on
    $report += "## C0 阳性（NLS_HDR_DIAG=1）"
    $report += "- 红覆盖率：$([math]::Round($ratio * 100, 1))%"
    $report += "- 平均亮度：$(Measure-MeanLum $on)"
    if ($ratio -ge 0.9) { Ok "C0 阳性：整屏纯红（$([math]::Round($ratio*100,1))%）"; $report += "- 判定：PASS" }
    else { Bad "C0 阳性：红覆盖率仅 $([math]::Round($ratio*100,1))%（应 ≥90%）"; $report += "- 判定：FAIL" }
    $report += ""
  }

  $off = Invoke-Capture -name 'diag_off' -diag ''
  if ($off) {
    $ratio2 = Measure-RedRatio $off
    $report += "## C0 阴性（去 DIAG）"
    $report += "- 红覆盖率：$([math]::Round($ratio2 * 100, 1))%"
    $report += "- 平均亮度：$(Measure-MeanLum $off)（无会话基线约 16，压暗后应明显更低）"
    if ($ratio2 -lt 0.2) { Ok "C0 阴性：红色消失（$([math]::Round($ratio2*100,1))%）"; $report += "- 判定：PASS" }
    else { Bad "C0 阴性：仍有 $([math]::Round($ratio2*100,1))% 红色"; $report += "- 判定：FAIL" }
    $report += ""
  }
}

if ($DiffA -and $DiffB) {
  Step "C3 像素对比"
  & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'imgdiff.ps1') -A $DiffA -B $DiffB
  $code = $LASTEXITCODE
  $report += "## C3 像素对比"
  $report += "- A：$DiffA"
  $report += "- B：$DiffB"
  $report += "- imgdiff 退出码：$code（0=完全一致，2=有差异，1=出错）"
  if ($code -eq 0) { Ok "C3：两张图完全一致" } else { Bad "C3：退出码 $code" }
  $report += ""
}

$report += "## 结论"
$report += if ($fail.Count -eq 0) { "- **PASS**（全部检查通过）" } else { "- **FAIL**（$($fail.Count) 项）`n" + (($fail | ForEach-Object { "  - $_" }) -join "`n") }
$reportPath = Join-Path $outDir 'report.md'
Set-Content -Path $reportPath -Value ($report -join "`n") -Encoding UTF8

Write-Host ""
Write-Host "报告：$reportPath"
if ($fail.Count -gt 0) {
  Write-Host "失败项：" -ForegroundColor Red
  $fail | ForEach-Object { Write-Host "  - $_" -ForegroundColor Red }
  exit 1
}
Write-Host "全部通过。" -ForegroundColor Green
exit 0

