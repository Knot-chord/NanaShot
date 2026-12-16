# ============================================================================
# run-dev-restart-admin.ps1 —— dev 安全重启（v2 状态机，正式项目版）
#
# 为什么需要提权：热键钩子对接管理员权限窗口（如反作弊提权的游戏）时，
# UIPI 完整性隔离会拦截普通权限进程的低级钩子输入 → 热键全盲。
# 提权后钩子不受隔离影响（技术经验手册 §16.7）。
#
# v2 状态机五层纪律（逐层消灭 v1 翻车根因）：
#   1. 编辑层：提权启动前先在本脚本内【同步预构建】，构建失败保留旧 app 不杀；
#   2. 构建层：预构建用与 DevCommand 一致的 flags（cargo build --no-default-features，对齐 tauri dev 的 cargo run --no-default-features，预构建产物被提权侧直接复用=真正秒起）；
#      构建前探测日志锁（锁住 = 有提权僵尸，先走提权清场）；
#   3. 启动层：UAC 发射后不管——提权成功即刻写状态锚点，非提权侧可查；
#   4. 进程层：提权会话内按"创建时间早于本会话"杀残留进程树（非提权侧
#      查不到也杀不掉提权进程，清场必须在提权会话内执行）；
#   5. 验证层：状态文件 logs\run-status.txt 为单一事实锚点，勿读陈旧日志凭感觉判断。
#
# 用法：
#   .\run-dev-restart-admin.ps1          # 预构建 → 成功才杀旧 → 提权启动
#   .\run-dev-restart-admin.ps1 -Clean   # 增量缓存污染（怪链接错误风暴）时先 cargo clean
#
# 验证启动成功（三步锚点，勿凭感觉）：
#   a) logs\run-status.txt 出现 "UAC 已确认"
#   b) logs\dev-run.log 的 LastWriteTime 刷新（提权侧正在写）
#   c) 约 30 秒后 Get-Process NanaShot 存在（预构建后启动仅需数秒）
# ============================================================================
param([switch]$Clean)

$base   = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$srcdir = Join-Path $base 'src-tauri'
$logDir = Join-Path $base 'logs'
$log    = Join-Path $logDir 'dev-run.log'
$status = Join-Path $logDir 'run-status.txt'
# target 目录统一用项目内默认 src-tauri\target（2026-09-13 弃用 C:\cargo-target-nahida 重定向）：
#   ① D 盘中文路径已实证可编译（cargo build 全量重编 3m14s 通过）；
#   ② 仓库根（代码\）.gitignore 第 4 行 target/ 全仓忽略，构建产物绝不进 git/GitHub；
#   ③ 单一缓存消除 plain dev 与提权 dev 两套 target 各自增量污染、切换即重编的浪费。
# 注：Start-Process -Verb RunAs 拉起的提权子进程不继承本环境变量，dev-elevated.ps1 亦不再设，双方均走默认 src-tauri\target。

function Set-Status([string]$msg) {
    $line = '{0} {1}' -f (Get-Date -Format 'MM-dd HH:mm:ss'), $msg
    Set-Content -Path $status -Value $line -Encoding utf8
    Write-Output $line
}

New-Item -ItemType Directory -Force -Path $logDir | Out-Null

# ---- 阶段 0/4：日志锁探测（锁住 = 提权僵尸进程还活着）----
try {
    [System.IO.File]::Open($log, 'Open', 'Read', 'None').Close()
} catch {
    Set-Status '阶段0/4 警告：日志被占用——存在提权僵尸进程树。继续执行，提权清场阶段会先杀掉它们；若清场后仍报锁，再跑一次本脚本'
}

# ---- 阶段 1/4：同步预构建（非提权、可见、失败即止）----
if ($Clean) {
    Set-Status '阶段1/4 -Clean：cargo clean（清增量缓存污染）'
    Push-Location $srcdir; & cargo clean; Pop-Location
}
Set-Status '阶段1/4 预构建开始（与 DevCommand 同 flags，约 30 秒~5 分钟）'
Push-Location $srcdir
& cargo build --no-default-features 2>&1 | Tee-Object -Variable buildOut | Out-Null
$code = $LASTEXITCODE
Pop-Location
if ($code -ne 0) {
    Write-Output '---------- 构建输出尾部 ----------'
    ($buildOut | Select-Object -Last 40) -join "`n" | Write-Output
    Set-Status ('预构建失败 exit={0}：旧 app 保持运行，未重启（修好再跑本脚本）' -f $code)
    exit 1
}
Set-Status '阶段1/4 预构建通过'

# ---- 阶段 2/4：切换（仅构建成功后才杀旧进程；非提权侧尽力而为）----
# 注：提权进程树非提权侧杀不掉也查不到，真正的清场在阶段 3 的提权会话第一步完成
Get-Process -Name 'NanaShot' -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 800
Set-Status '阶段2/4 旧 app 已杀（提权残留待清场），请求提权（UAC 请点是）'

# ---- 阶段 3/4：提权启动 = 提权清场 + 拉起（同一提权会话，一次 UAC）----
# 提权侧逻辑全部在 dev-elevated.ps1（独立文件：内联 -Command 长串经转义后 $ 会被
# 剥离，复杂逻辑必须放脚本文件 -File 执行才可靠——v1 就是死在这）。
$elevScript = Join-Path $PSScriptRoot 'dev-elevated.ps1'
Start-Process pwsh -Verb RunAs -ArgumentList @('-NoProfile', '-WindowStyle', 'Hidden', '-File', $elevScript)
Set-Status '阶段3/4 提权请求已发出。验证三步：run-status 出现"清场完成" → dev-run.log LastWriteTime 刷新 → 进程出现'
