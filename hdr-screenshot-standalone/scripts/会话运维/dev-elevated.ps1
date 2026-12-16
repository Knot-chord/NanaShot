# ============================================================================
# dev-elevated.ps1 —— 提权侧逻辑（由 run-dev-restart-admin.ps1 以 RunAs 拉起）
# 独立成文件的原因：内联 -Command 长串经转义后 $ 变量会被剥离/破坏，
# 复杂逻辑（进程树清场）必须放脚本文件 -File 执行才可靠（技术经验手册 §16.7）。
#
# 职责：a) 清场——杀"创建时间早于本会话"的本项目相关进程树（上一轮残留，
#          它们持有日志锁；非提权侧既杀不掉也查不到它们）；
#       b) 清空日志 + 写状态锚点（供非提权侧验证）；
#       c) pnpm tauri dev 拉起（产物已由主脚本预构建，秒级起）。
# ============================================================================
$base   = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$logDir = Join-Path $base 'logs'
$log    = Join-Path $logDir 'dev-run.log'
$status = Join-Path $logDir 'run-status.txt'
$killDiag = Join-Path $logDir 'elev-kill.log'

[Console]::InputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)

function Add-Status([string]$msg) {
    $line = '{0} [elevated] {1}' -f (Get-Date -Format 'MM-dd HH:mm:ss'), $msg
    Add-Content -Path $status -Value $line -Encoding utf8
}

Add-Status 'UAC 已确认，开始清场'

# ---- a) 清场：找"创建时间早于本会话启动"的本项目进程（=上一轮残留）----
# 按创建时间而非命令行模式匹配（后者在非提权侧有盲区；这里提权可见，双重保险仍用时间锚定，避免误杀自身）
$own = Get-CimInstance Win32_Process -Filter "ProcessId=$PID"
$cutoff = [Management.ManagementDateTimeConverter]::ToDateTime($own.CreationDate)
$stale = Get-CimInstance Win32_Process | Where-Object {
    $_.CommandLine -and
    $_.CommandLine -match 'hdr-screenshot-standalone' -and
    [Management.ManagementDateTimeConverter]::ToDateTime($_.CreationDate) -lt $cutoff
}
Set-Content -Path $killDiag -Value ('{0} 清场扫描：本会话 PID={1} cutoff={2}' -f (Get-Date -Format 'MM-dd HH:mm:ss'), $PID, $cutoff) -Encoding utf8
foreach ($p in $stale) {
    $head = $p.CommandLine.Substring(0, [Math]::Min(140, $p.CommandLine.Length))
    Add-Content -Path $killDiag -Value ('  命中 PID={0} Name={1} Cmd={2}' -f $p.ProcessId, $p.Name, $head) -Encoding utf8
    taskkill /PID $p.ProcessId /T /F *> $null
}
if (-not $stale) { Add-Content -Path $killDiag -Value '  未命中任何残留进程' -Encoding utf8 }
Start-Sleep -Seconds 1

# ---- b) 清空日志（清场成功则锁已释放）+ 状态锚点 ----
try {
    Set-Content -Path $log -Value '' -Encoding utf8
    Add-Status '清场完成，dev 启动中（产物已预构建，应秒级起）'
} catch {
    Add-Status ('清场后日志仍被锁（{0}）：请再跑一次主脚本' -f $_.Exception.Message)
    exit 1
}

# ---- c) 拉起 dev ----
Set-Location $base
# target 目录随主脚本统一为项目内 src-tauri\target（不再重定向 C 盘；依据见 run-dev-restart-admin.ps1 头注）
pnpm run tauri -- dev *> $log
