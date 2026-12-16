# 手势自驱验收（P3）——把"选区亮区是否跟手"变成可判定的证据。
#
# 设计原则（吃过教训）：
#  1) **默认不注入合成鼠标输入**：合成拖动会占用用户桌面，且一旦脚本异常退出会把
#     会话留在选区态等用户操作（2026-12-05 实际发生过）。默认模式 = 用户手动拖，
#     脚本只负责起服务、等打点、抓帧、收口。
#  2) **无论如何都收口**：整个流程包在 try/finally 里，结束必发 Esc、必释放鼠标、
#     默认杀掉 app（-KeepApp 才留）。
#  3) 判定依据来自**后端打点**（客观），不靠肉眼看静帧：
#       [gesture] begin …      前端手势起点已到
#       [gesture] 首次驱动 …    后端第一帧真的按光标算出洞
#       [gesture] end（驱动 N 帧，洞变化 M 次）   收口统计
#
# 用法：
#   pwsh -File scripts/verify-gesture.ps1            # 人工拖拽模式（推荐）
#   pwsh -File scripts/verify-gesture.ps1 -KeepApp   # 结束后保留 app
#   pwsh -File scripts/verify-gesture.ps1 -AllowSyntheticInput   # 无人值守（会动鼠标）
param(
  [string]$Stage = 'p3',
  [switch]$KeepApp,
  [int]$ReadyTimeoutSec = 60,
  [int]$ManualDragWaitSec = 90,
  [switch]$AllowSyntheticInput
)
$ErrorActionPreference = 'Stop'

$root = Split-Path $PSScriptRoot -Parent
$repo = Split-Path $root -Parent
$stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
$outDir = Join-Path (Join-Path (Split-Path $repo -Parent) '临时\observe') ("{0}_gesture_{1}" -f $Stage, $stamp)
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$fail = New-Object System.Collections.ArrayList
function Step($m) { Write-Host "==> $m" -ForegroundColor Cyan }
function Ok($m) { Write-Host "  PASS  $m" -ForegroundColor Green }
function Bad($m) { Write-Host "  FAIL  $m" -ForegroundColor Red; [void]$fail.Add($m) }
function Info($m) { Write-Host "  $m" -ForegroundColor DarkGray }

Add-Type -AssemblyName System.Drawing
Add-Type -MemberDefinition @'
[DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, UIntPtr extra);
'@ -Name In -Namespace VG -ErrorAction SilentlyContinue

$MOUSEEVENTF_LEFTDOWN = 0x0002
$MOUSEEVENTF_LEFTUP = 0x0004

function Log-Path { Join-Path $root ("logs\info\nahida-{0}.log" -f (Get-Date -Format 'yyyy-MM-dd')) }
function Log-Length { $p = Log-Path; if (Test-Path $p) { (Get-Item $p).Length } else { 0 } }
function Read-NewLog([long]$off) {
  $p = Log-Path
  if (-not (Test-Path $p)) { return '' }
  $fs = [System.IO.File]::Open($p, 'Open', 'Read', ([System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete))
  try { if ($off -gt $fs.Length) { $off = 0 }; $fs.Position = $off; (New-Object System.IO.StreamReader($fs)).ReadToEnd() }
  finally { $fs.Dispose() }
}
function Stop-App {
  Get-Process NanaShot -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  Get-CimInstance Win32_Process -Filter "Name='node.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.CommandLine -like '*dev-vite.mjs*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  Get-NetTCPConnection -LocalPort 1420 -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id $_.OwningProcess -Force -ErrorAction SilentlyContinue }
}
function Press-Hotkey {
  [VG.In]::keybd_event(0x10, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 30
  [VG.In]::keybd_event(0x70, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60
  [VG.In]::keybd_event(0x70, 0, 2, [UIntPtr]::Zero); [VG.In]::keybd_event(0x10, 0, 2, [UIntPtr]::Zero)
}
function Press-Esc {
  [VG.In]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 50
  [VG.In]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero)
}

$gestureLog = ''
$capture = $null

Stop-App
Start-Sleep -Milliseconds 600

try {
  Step '启动 dev（NLS_NO_SELF_EXCLUDE=1：让外部观察者能看到原生层）'
  $env:NLS_NO_SELF_EXCLUDE = '1'
  Remove-Item Env:NLS_HDR_DIAG -ErrorAction SilentlyContinue
  $devOut = Join-Path $outDir 'dev.log'
  $dev = Start-Process pnpm.cmd -ArgumentList 'dev' -WorkingDirectory $repo -NoNewWindow -PassThru `
    -RedirectStandardOutput $devOut -RedirectStandardError "$devOut.err"

  $before = Log-Length
  $ready = $false
  for ($i = 0; $i -lt ($ReadyTimeoutSec * 2); $i++) {
    Start-Sleep -Milliseconds 500
    if ((Read-NewLog $before) -match 'handshake: Loaded → Ready') { $ready = $true; break }
  }
  if (-not $ready) { Bad "页面未就绪（$ReadyTimeoutSec s）"; throw 'abort' }
  Ok '页面就绪'

  Step '唤出会话'
  $b2 = Log-Length
  $sessionOk = $false
  $deadline = (Get-Date).AddSeconds(45)
  while (-not $sessionOk -and (Get-Date) -lt $deadline) {
    Press-Hotkey
    $segEnd = (Get-Date).AddSeconds(8)
    while ((Get-Date) -lt $segEnd) {
      Start-Sleep -Milliseconds 500
      if ((Read-NewLog $b2) -match '\[hdr-layer\] ready') { $sessionOk = $true; break }
    }
  }
  if (-not $sessionOk) { Bad '会话未就绪'; throw 'abort' }
  Ok 'HDR 层 ready'

  $b3 = Log-Length

  if ($AllowSyntheticInput) {
    Step '合成拖拽（-AllowSyntheticInput）：按下 → 移动 → 抓帧 → 抬起'
    [VG.In]::SetCursorPos(500, 400) | Out-Null
    Start-Sleep -Milliseconds 150
    [VG.In]::mouse_event($MOUSEEVENTF_LEFTDOWN, 0, 0, 0, [UIntPtr]::Zero)
    for ($s = 1; $s -le 8; $s++) {
      [VG.In]::SetCursorPos(500 + 75 * $s, 400 + 50 * $s) | Out-Null
      Start-Sleep -Milliseconds 45
    }
    Start-Sleep -Milliseconds 200
    $capture = Join-Path $outDir 'drag.png'
    & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'observe.ps1') -Out $capture | Out-Null
    [VG.In]::mouse_event($MOUSEEVENTF_LEFTUP, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 300
  } else {
    Step "人工拖拽模式：请在屏幕上框选一下（最多等 $ManualDragWaitSec 秒）"
    Info '你会看到：压暗出现 → 拖出亮区 → 亮区应紧贴光标（绿框与亮区边缘应几乎同帧）'
    $dragDeadline = (Get-Date).AddSeconds($ManualDragWaitSec)
    $sawBegin = $false
    while ((Get-Date) -lt $dragDeadline) {
      Start-Sleep -Milliseconds 400
      $t = Read-NewLog $b3
      if ($t -match '\[gesture\] begin') { $sawBegin = $true }
      if ($t -match '\[gesture\] end') { break }
    }
    $capture = Join-Path $outDir 'drag_after.png'
    & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'observe.ps1') -Out $capture | Out-Null
  }

  # ---- 判定：以后端打点为准 ----
  Step '判定（以后端手势打点为客观依据）'
  $gestureLog = Read-NewLog $b3
  Set-Content -Path (Join-Path $outDir 'gesture_log_excerpt.txt') -Value $gestureLog -Encoding UTF8

  if ($gestureLog -match '\[gesture\] begin') { Ok 'gesture_begin 已到达后端' }
  else { Bad '后端没有收到 gesture_begin（前端未发或命令未注册）' }

  if ($gestureLog -match '\[gesture\] 首次驱动') {
    $m = [regex]::Match($gestureLog, '\[gesture\] 首次驱动 hole=\(([-\d]+),([-\d]+),([-\d]+)x([-\d]+)\)')
    if ($m.Success) {
      $w = [int]$m.Groups[3].Value; $h = [int]$m.Groups[4].Value
      if ($w -ge 1 -and $h -ge 1 -and $w -le 4000 -and $h -le 3000) { Ok "后端首帧驱动洞 = ${w}x${h}（合理范围）" }
      else { Bad "首帧驱动洞尺寸异常：${w}x${h}" }
    } else { Ok '后端首帧已驱动（未解析出尺寸，仅凭打点）' }
  } else { Bad '后端没有"首次驱动"打点：手势起来了但没按光标算洞' }

  if ($gestureLog -match '\[gesture\] end（驱动 (\d+) 帧，洞变化 (\d+) 次）') {
    $frames = [int]$Matches[1]; $changes = [int]$Matches[2]
    if ($frames -ge 1 -and $changes -ge 1) { Ok "收口统计：驱动 $frames 帧，洞变化 $changes 次" }
    else { Bad "收口统计异常：驱动 $frames 帧 / 变化 $changes 次" }
  } else { Info '未见 end 统计（可能还没松手/未收口），不单独判负' }
}
catch {
  if ("$($_.Exception.Message)" -ne 'abort') { Bad "脚本异常：$($_.Exception.Message)" }
}
finally {
  # 无论如何都收口：抬鼠标、Esc、杀进程（除非 -KeepApp）
  try { [VG.In]::mouse_event($MOUSEEVENTF_LEFTUP, 0, 0, 0, [UIntPtr]::Zero) } catch {}
  Press-Esc; Start-Sleep -Milliseconds 300; Press-Esc
  Remove-Item Env:NLS_NO_SELF_EXCLUDE -ErrorAction SilentlyContinue
  if (-not $KeepApp) { Stop-App }
  $verdict = if ($fail.Count -eq 0) { '- **PASS**' } else { "- **FAIL**（$($fail.Count) 项）`n" + (($fail | ForEach-Object { "  - $_" }) -join "`n") }
  $reportLines = @(
    "# 手势自驱验收：$Stage",
    '',
    "- 时间：$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')",
    "- 分支：$(git -C $repo rev-parse --abbrev-ref HEAD)  提交：$(git -C $repo rev-parse --short HEAD)",
    "- 模式：$(if ($AllowSyntheticInput) { '合成拖拽' } else { '人工拖拽' })",
    "- 输出：$outDir",
    "- 抓帧：$capture",
    '',
    $verdict
  )
  Set-Content -Path (Join-Path $outDir 'report.md') -Value ($reportLines -join "`n") -Encoding UTF8
  Write-Host "报告：$(Join-Path $outDir 'report.md')"
}

if ($fail.Count -gt 0) { exit 1 }
Write-Host '全部通过。' -ForegroundColor Green
exit 0
