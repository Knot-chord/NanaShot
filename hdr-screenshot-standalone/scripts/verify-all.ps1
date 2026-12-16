# 全量门禁：静态检查 + 单元测试 + GPU smoke + 构建
# 用法：pwsh -NoProfile -File scripts/verify-all.ps1
# 每一步失败即退出（exit 1），并在结尾打印汇总。

$ErrorActionPreference = 'Continue'
$env:CARGO_TERM_COLOR = 'never'
$root = Split-Path -Parent $PSScriptRoot
$failed = @()

function Step($name, $block) {
    Write-Host "--- $name" -ForegroundColor Cyan
    & $block
    if ($LASTEXITCODE -ne 0) { $script:failed += $name; Write-Host "FAIL $name" -ForegroundColor Red }
    else { Write-Host "PASS $name" -ForegroundColor Green }
}

Step 'vue-tsc'            { pnpm exec vue-tsc --noEmit }
Step 'screen-ui'          { node --test scripts/test-screen-ui.mjs }
Step 'check-motion'       { pwsh -NoProfile -File (Join-Path $PSScriptRoot 'check-motion.ps1') }
Step 'check-known-defects' { pwsh -NoProfile -File (Join-Path $PSScriptRoot 'check-known-defects.ps1') }

Push-Location (Join-Path $root 'src-tauri')
try {
    Step 'clippy'   { cargo clippy --all-targets --quiet -- -D warnings }
    Step 'test'     { cargo test --lib --quiet }
    Step 'gpu-smoke' { cargo test --lib --quiet -- --ignored }
    Step 'build'    {
        # 应用在跑会占住 exe → build 报"拒绝访问"；先关掉再构建
        Get-Process NanaShot -ErrorAction SilentlyContinue | ForEach-Object { $_.Kill() }
        Start-Sleep -Seconds 2
        cargo build --quiet
        # D4：cargo 有时判定"已最新"却未产出新 exe → 校验 exe 时间 ≥ 源码最新 mtime
        if ($LASTEXITCODE -eq 0) {
            $exe = Join-Path $root 'src-tauri\target\debug\NanaShot.exe'
            $newest = Get-ChildItem (Join-Path $root 'src-tauri\src') -Recurse -Filter *.rs |
                Sort-Object LastWriteTime -Descending | Select-Object -First 1
            if ((Test-Path $exe) -and $newest -and ((Get-Item $exe).LastWriteTime -lt $newest.LastWriteTime)) {
                Write-Host "FAIL exe 比源码旧：exe=$((Get-Item $exe).LastWriteTime) src=$($newest.LastWriteTime)" -ForegroundColor Red
                $global:LASTEXITCODE = 1
            }
        }
    }
} finally { Pop-Location }

Write-Host ''
if ($failed.Count -eq 0) { Write-Host '全部通过' -ForegroundColor Green; exit 0 }
Write-Host ("失败：" + ($failed -join ', ')) -ForegroundColor Red
exit 1
