# 重复调用守卫：对「必须唯一 / 必须固定次数」的关键调用做源码计数断言，
# 防止「每帧 Present 两次」这类静默重复调用 bug 回归。
# 用法：pwsh -File scripts/check-dup-calls.ps1
# 退出码：0 = 全部 PASS；1 = 存在计数不符 / 源文件缺失。
param()
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent   # 项目根：hdr-screenshot-standalone

# 仓库根：优先问 git（项目根位于 代码\ 这个仓库内），失败则退回项目根的上一级
$repoRoot = Split-Path $root -Parent
$top = git -C $root rev-parse --show-toplevel 2>$null
if ($LASTEXITCODE -eq 0 -and $top) { $repoRoot = $top.Trim() }

# ---- 断言表：File 为仓库相对路径；Pattern 为正则；Allow 为允许的命中次数（可多个） ----
# 追加新条目时照抄一行即可；Allow 用数组表达「固定几次」或「可选出现」。
$checks = @(
  @{
    File    = 'hdr-screenshot-standalone\src-tauri\src\hdr_layer.rs'
    Pattern = 'sw\.Present\(1, DXGI_PRESENT\(0\)\)'
    Allow   = @(2)
    Note    = '每帧只 Present 一次：自检帧 + 合成帧各一处'
  },
  @{
    File    = 'hdr-screenshot-standalone\src-tauri\src\window_manager.rs'
    Pattern = 'SetWindowDisplayAffinity\('
    Allow   = @(1)
    Note    = '屏幕捕获排除只应在窗口装配处设置一次'
  },
  @{
    File    = 'hdr-screenshot-standalone\src-tauri\src\hdr_layer.rs'
    Pattern = 'FRAME_LATENCY_WAITABLE_OBJECT'
    Allow   = @(0, 1)
    Note    = '帧延迟可等待对象是可选优化：允许不出现，出现也只允许一处'
  }
)

function Resolve-SourcePath([string]$rel) {
  foreach ($base in @($repoRoot, $root)) {
    $candidate = Join-Path $base $rel
    if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
  }
  return $null
}

Write-Host "项目根: $root"
Write-Host "仓库根: $repoRoot"
Write-Host "断言条数: $($checks.Count)"
Write-Host ''

$failed = 0
foreach ($c in $checks) {
  $expectText = ($c.Allow -join '|')
  $path = Resolve-SourcePath $c.File
  if (-not $path) {
    $failed++
    Write-Host ("FAIL  {0}  {1}  实际=? 期望={2}" -f $c.File, $c.Pattern, $expectText)
    Write-Host ("      原因: 源文件不存在（仓库根 {0} 与项目根下均未找到）" -f $repoRoot)
    continue
  }
  $text = Get-Content -LiteralPath $path -Raw
  $actual = [regex]::Matches($text, $c.Pattern).Count
  if ($c.Allow -contains $actual) {
    Write-Host ("PASS  {0}  {1}  实际={2} 期望={3}" -f $c.File, $c.Pattern, $actual, $expectText)
  } else {
    $failed++
    Write-Host ("FAIL  {0}  {1}  实际={2} 期望={3}" -f $c.File, $c.Pattern, $actual, $expectText)
    Write-Host ("      原因: {0}" -f $c.Note)
  }
}

Write-Host ''
Write-Host ("结果: {0} 条断言，{1} 条失败" -f $checks.Count, $failed)
if ($failed -gt 0) { exit 1 }
exit 0
