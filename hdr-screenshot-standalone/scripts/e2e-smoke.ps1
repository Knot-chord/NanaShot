# 实机冒烟（本地自动化回归）：启动 → 热键 → 会话就绪 → Esc 收口 → 断言日志。
# 用法：pwsh -File scripts/e2e-smoke.ps1 [-TimeoutSec 40] [-KeepOpen]
# 退出码：0 = 全链路通过；1 = 超时/错误/WARN（打印原因）。
param(
  [int]$TimeoutSec = 40,
  [switch]$KeepOpen,
  [switch]$Partial,
  [ValidateSet("single", "cross", "sdr", "fullscreen", "window", "ellipse", "free")][string]$Mode = "single",
  [string]$Point = "500,400"
)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

function Log-Path { Join-Path $root ("logs\info\nahida-{0}.log" -f (Get-Date -Format 'yyyy-MM-dd')) }
function Read-NewLog([long]$offset) {
  $p = Log-Path
  if (-not (Test-Path $p)) { return @{ offset = 0; lines = @() } }
  $fs = [System.IO.File]::Open($p, 'Open', 'Read', ([System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete))
  try {
    if ($offset -gt $fs.Length) { $offset = 0 }
    $fs.Position = $offset
    $sr = New-Object System.IO.StreamReader($fs)
    $text = $sr.ReadToEnd()
    return @{ offset = $fs.Position; lines = ($text -split "`r?`n") }
  } finally { if ($sr) { $sr.Dispose() }; $fs.Dispose() }
}
function Wait-Log([long]$offset, [string]$pattern, [int]$seconds) {
  $deadline = (Get-Date).AddSeconds($seconds)
  while ((Get-Date) -lt $deadline) {
    $r = Read-NewLog $offset
    $hit = $r.lines | Where-Object { $_ -match $pattern } | Select-Object -First 1
    if ($hit) { return @{ hit = $hit; offset = $r.offset } }
    Start-Sleep -Milliseconds 200
  }
  return $null
}
function Send-F1 {
  Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public class EinsF1 { [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
public static void F1(){ keybd_event(0x10,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(20); keybd_event(0x70,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(50); keybd_event(0x70,0,2,UIntPtr.Zero); keybd_event(0x10,0,2,UIntPtr.Zero); } }
'@ -ErrorAction SilentlyContinue
  [EinsF1]::F1()
}
function Send-Esc {
  Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public class EinsEsc { [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
public static void Esc(){ keybd_event(0x1B,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(30); keybd_event(0x1B,0,2,UIntPtr.Zero); } }
'@ -ErrorAction SilentlyContinue
  [EinsEsc]::Esc()
}

# 1) 确保 vite 在跑
$viteOk = $false
try { $viteOk = (Invoke-WebRequest "http://127.0.0.1:1420/" -UseBasicParsing -TimeoutSec 2).StatusCode -eq 200 } catch { $viteOk = $false }
if (-not $viteOk) {
  Start-Process -FilePath "node" -ArgumentList "node_modules/vite/bin/vite.js" -WorkingDirectory $root -WindowStyle Hidden | Out-Null
  for ($i = 0; $i -lt 120; $i++) {
    Start-Sleep -Milliseconds 250
    try { if ((Invoke-WebRequest "http://127.0.0.1:1420/" -UseBasicParsing -TimeoutSec 2).StatusCode -eq 200) { $viteOk = $true; break } } catch {}
  }
  if (-not $viteOk) { Write-Error "vite 未就绪（127.0.0.1:1420）"; exit 1 }
}

# 2) 重启应用，记录日志起点
Get-Process -Name "NanaShot" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 800
$start = Read-NewLog 0
if ($Partial -or $Mode -ne "single") { $env:NAHIDA_E2E_PARTIAL = "1" }
if ($Mode -ne "single") { $env:NAHIDA_E2E_MODE = $Mode }
if ($Mode -eq "window") { $env:NAHIDA_E2E_POINT = $Point }
$app = Start-Process -FilePath (Join-Path $root "src-tauri\target\debug\NanaShot.exe") -WorkingDirectory $root -WindowStyle Hidden -PassThru
if ($Partial -or $Mode -ne "single") { Remove-Item Env:NAHIDA_E2E_PARTIAL -ErrorAction SilentlyContinue }
Remove-Item Env:NAHIDA_E2E_MODE -ErrorAction SilentlyContinue
Remove-Item Env:NAHIDA_E2E_POINT -ErrorAction SilentlyContinue
$offset = $start.offset

# 页面就绪两种来源（handshake 先到 → Loaded；导航先完成 → completed-latch 的 ★ READY）
$ready = Wait-Log $offset '\[page\] (handshake: Loaded|★ READY)' $TimeoutSec
if (-not $ready) { Write-Error "启动失败：页面未 Ready"; exit 1 }
$offset = $ready.offset

# 3) 热键 → 会话
Send-F1
$perf = Wait-Log $offset '\[perf\] session cap_ms=' $TimeoutSec
if (-not $perf) { Write-Error "会话失败：未出现 [perf] session"; exit 1 }
$offset = $perf.offset
$hdr = Wait-Log $offset '\[hdr-layer\] ready' $TimeoutSec
if (-not $hdr) { Write-Error "会话失败：hdr-layer 未 ready"; exit 1 }
$offset = $hdr.offset

# 3b) 可选：部分映射自动化（NAHIDA_E2E_PARTIAL → window.__nahidaE2E）
if ($Partial) {
  $saveLine = Wait-Log $offset '\[save\] (region|window)' 20
  if (-not $saveLine) { Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force; Write-Error "保存失败：未出现 [save]"; exit 1 }
  $offset = $saveLine.offset
  if ($saveLine.hit -match '→ (.+?) \+ ') {
    $pngPath = $Matches[1].Trim()
    if (-not (Test-Path -LiteralPath $pngPath)) {
      Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force
      Write-Error "保存文件不存在：$pngPath"; exit 1
    }
    Write-Host "save: PASS（$pngPath）"
  }

  $copyLine = Wait-Log $offset '\[copy\]' 15
  if (-not $copyLine) { Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force; Write-Error "复制失败：未出现 [copy]"; exit 1 }
  $offset = $copyLine.offset
  try {
    Add-Type -AssemblyName System.Windows.Forms
    if (-not [System.Windows.Forms.Clipboard]::ContainsImage()) {
      Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force
      Write-Error "复制失败：剪贴板无图片"; exit 1
    }
    Write-Host "copy: PASS（剪贴板含图片）"
  } catch {
    Write-Host "copy: PASS（后端已确认，剪贴板读取跳过：$($_.Exception.Message)）"
  }

  $base = $offset
  $e2e = Wait-Log $base '\[e2e\] done' $TimeoutSec
  if (-not $e2e) { Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force; Write-Error "功能自检超时（未出现 [e2e] done）"; exit 1 }
  $lines = (Read-NewLog $base).lines
  if ($lines | Where-Object { $_ -match 'partial-skip' }) {
    Write-Host "partial: SKIP（当前环境不支持映射，UI 已禁用）"
  } elseif (-not ($lines | Where-Object { $_ -match '部分映射显示层混合已下发' })) {
    Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force; Write-Error "部分映射未下发（窗口装配可能异常）"; exit 1
  } else {
    Write-Host "partial: PASS（选区→确认→部分映射→完成，后端已下发）"
  }
  if (-not ($lines | Where-Object { $_ -match '\[settings\] 会话中打开设置' })) {
    Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force; Write-Error "设置打开失败"; exit 1
  }
  if (-not ($lines | Where-Object { $_ -match '\[settings\] 关闭' })) {
    Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force; Write-Error "设置关闭失败"; exit 1
  }
  Write-Host "settings: PASS（打开 → 关闭）"
}

# 4) Esc 收口
Send-Esc
$dismiss = Wait-Log $offset '\[session\] dismiss 退出会话|\[dismiss_session\]|dismiss 完成' $TimeoutSec
if (-not $dismiss) { Write-Error "收口失败：未出现 dismiss"; exit 1 }
Start-Sleep -Milliseconds 800

# 5) 断言本段日志（只扫本次启动之后的行——旧会话的 WARN/ERROR 不应污染本次判定）
$tail = Read-NewLog $start.offset
$sessionLines = $tail.lines | Where-Object { $_ -match '\[perf\]|\[page\]|\[hdr-layer\]|\[session\]|\[dismiss_session\]|ERROR|WARN|panic' }
$errors = $sessionLines | Where-Object { $_ -match '\bERROR\b|panic!|panicked' }
$warns  = $sessionLines | Where-Object { $_ -match '\bWARN\b' }
$perfLine = $sessionLines | Where-Object { $_ -match '\[perf\] session' } | Select-Object -Last 1

Write-Host "=== e2e-smoke ==="
if ($perfLine) { Write-Host $perfLine }
if ($errors) { Write-Host "ERROR:"; $errors | ForEach-Object { Write-Host "  $_" } }
if ($warns)  { Write-Host "WARN:";  $warns  | ForEach-Object { Write-Host "  $_" } }

if (-not $KeepOpen) {
  Get-Process -Id $app.Id -ErrorAction SilentlyContinue | Stop-Process -Force
}

if ($errors -or $warns) { exit 1 }
Write-Host "PASS（页面 Ready → 会话就绪 → dismiss 收口，无 ERROR/WARN）"
exit 0
