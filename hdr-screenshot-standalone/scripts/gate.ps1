# 阶段验收门禁：pre（仓库根/分支/工作区干净）→ static（clippy + vue-tsc + vite build）→ test（cargo test --lib）。
# 用法：pwsh -File scripts/gate.ps1 [-Phase pre|static|test|all]
# 退出码：0 = 所选阶段全部通过；1 = 任一断言或步骤失败（失败步骤会打印末尾 30 行输出）。
param(
  [ValidateSet('pre', 'static', 'test', 'all')][string]$Phase = 'all'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent          # 项目根：hdr-screenshot-standalone
$srcTauri = Join-Path $root 'src-tauri'

function Get-RepoRoot {
  $top = git -C $root rev-parse --show-toplevel 2>$null
  if ($LASTEXITCODE -eq 0 -and $top) { return $top.Trim() }
  return (Split-Path $root -Parent)
}

# pre：三条独立断言全部满足才放行，逐条打印不满足的原因
function Invoke-Pre {
  $ok = $true
  Write-Host '==> pre'
  $cwd = (Get-Location).ProviderPath
  $repo = Get-RepoRoot

  if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
    Write-Host 'FAIL  pre（PATH 中找不到 git）'
    return $false
  }

  # 1) 当前目录必须是仓库根：以 hdr-screenshot-standalone\src-tauri\Cargo.toml 作为锚点
  $anchor = Join-Path $cwd 'hdr-screenshot-standalone\src-tauri\Cargo.toml'
  if (Test-Path -LiteralPath $anchor -PathType Leaf) {
    Write-Host "PASS  当前目录是仓库根（$cwd）"
  } else {
    $ok = $false
    Write-Host ("FAIL  当前目录不是仓库根：{0}" -f $cwd)
    Write-Host ("      缺少锚点文件：hdr-screenshot-standalone\src-tauri\Cargo.toml")
    Write-Host ("      请先 cd {0}" -f $repo)
  }

  # 2) 工作区必须干净（stage 分支上开工前后都不该有半成品）
  $porcelain = @(git -C $cwd status --porcelain 2>$null)
  $gitStatusOk = ($LASTEXITCODE -eq 0)
  $dirty = @($porcelain | Where-Object { $_ -and $_.Trim() -ne '' })
  if (-not $gitStatusOk) {
    # 非 git 仓库目录下 git status 会失败但输出为空，必须显式判错，否则会假 PASS
    $ok = $false
    Write-Host 'FAIL  git status --porcelain 执行失败（当前目录不在 git 仓库内？）'
  } elseif ($dirty.Count -eq 0) {
    Write-Host 'PASS  git status --porcelain 为空（工作区干净）'
  } else {
    $ok = $false
    Write-Host ("FAIL  工作区不干净：{0} 个改动" -f $dirty.Count)
    $dirty | Select-Object -First 20 | ForEach-Object { Write-Host ("      {0}" -f $_) }
    if ($dirty.Count -gt 20) { Write-Host ("      …… 其余 {0} 条省略" -f ($dirty.Count - 20)) }
  }

  # 3) 当前分支必须以 stage/ 开头
  $branch = ''
  $b = git -C $cwd rev-parse --abbrev-ref HEAD 2>$null
  if ($LASTEXITCODE -eq 0 -and $b) { $branch = $b.Trim() }
  if (-not $branch) {
    $ok = $false
    Write-Host 'FAIL  取不到当前分支（git rev-parse --abbrev-ref HEAD 失败）'
  } elseif ($branch.StartsWith('stage/')) {
    Write-Host ("PASS  当前分支 {0} 以 stage/ 开头" -f $branch)
  } else {
    $ok = $false
    Write-Host ("FAIL  当前分支 '{0}' 不以 stage/ 开头；请先 git switch -c stage/pN-xxx" -f $branch)
  }
  return $ok
}

# 跑一个门禁步骤：打印 ==> 步骤名，结束打印 PASS/FAIL，失败时补末尾 30 行输出
function Invoke-Step {
  param(
    [string]$Name,
    [string]$WorkDir,
    [string]$Exe,
    [string[]]$ArgList
  )
  Write-Host ("==> {0}" -f $Name)
  if (-not (Test-Path -LiteralPath $WorkDir -PathType Container)) {
    Write-Host ("FAIL  {0}（工作目录不存在：{1}）" -f $Name, $WorkDir)
    return @{ Name = $Name; Ok = $false; Exit = -1 }
  }
  if (-not (Get-Command $Exe -ErrorAction SilentlyContinue)) {
    Write-Host ("FAIL  {0}（PATH 中找不到命令：{1}）" -f $Name, $Exe)
    return @{ Name = $Name; Ok = $false; Exit = -1 }
  }

  $outText = ''
  $code = -1
  Push-Location -LiteralPath $WorkDir
  try {
    $outText = (& $Exe @ArgList 2>&1 | Out-String -Width 4096)
    $code = $LASTEXITCODE
  } catch {
    $outText = "启动失败：$($_.Exception.Message)"
    $code = -2
  } finally { Pop-Location }

  $lines = @($outText -split "`r?`n" | Where-Object { $_.Trim() -ne '' })
  $ok = ($code -eq 0)
  Write-Host ("{0}  {1}（exit={2}，输出 {3} 行）" -f $(if ($ok) { 'PASS' } else { 'FAIL' }), $Name, $code, $lines.Count)
  if (-not $ok) {
    Write-Host '---- 末尾 30 行 ----'
    $lines | Select-Object -Last 30 | ForEach-Object { Write-Host $_ }
    Write-Host '---- 输出结束 ----'
  }
  return @{ Name = $Name; Ok = $ok; Exit = $code }
}

$results = @()

if ($Phase -eq 'pre') {
  if (-not (Invoke-Pre)) {
    Write-Host 'pre: FAIL'
    exit 1
  }
  Write-Host 'pre: PASS'
  exit 0
}

if ($Phase -eq 'static' -or $Phase -eq 'all') {
  $results += Invoke-Step -Name 'cargo clippy --all-targets -- -D warnings' -WorkDir $srcTauri -Exe 'cargo' -ArgList @('clippy', '--all-targets', '--', '-D', 'warnings')
  $results += Invoke-Step -Name 'pnpm exec vue-tsc --noEmit' -WorkDir $root -Exe 'pnpm' -ArgList @('exec', 'vue-tsc', '--noEmit')
  $results += Invoke-Step -Name 'pnpm exec vite build' -WorkDir $root -Exe 'pnpm' -ArgList @('exec', 'vite', 'build')
}

if ($Phase -eq 'test' -or $Phase -eq 'all') {
  $results += Invoke-Step -Name 'cargo test --lib' -WorkDir $srcTauri -Exe 'cargo' -ArgList @('test', '--lib')
}

Write-Host ''
Write-Host ("==== 门禁汇总（phase={0}）====" -f $Phase)
foreach ($r in $results) {
  Write-Host ("{0}  {1}" -f $(if ($r.Ok) { 'PASS' } else { 'FAIL' }), $r.Name)
}
$failCount = @($results | Where-Object { -not $_.Ok }).Count
$total = $results.Count
$exitCode = if ($failCount -gt 0) { 1 } else { 0 }
Write-Host ("通过 {0}/{1}，总退出码 {2}" -f ($total - $failCount), $total, $exitCode)
exit $exitCode
