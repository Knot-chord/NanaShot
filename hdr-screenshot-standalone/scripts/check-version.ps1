# 发布前一致性校验：Cargo.toml / tauri.conf.json / package.json 三处版本号必须一致。
# 用法：pwsh -File scripts/check-version.ps1 [-Expect 0.1.0]
# 退出码：0 = 三处一致（且与 -Expect 相同，若提供）；1 = 不一致 / 读不到。
param([string]$Expect = '')

$ErrorActionPreference = 'Stop'
$app = Split-Path -Parent $PSScriptRoot
$cargoPath = Join-Path $app 'src-tauri\Cargo.toml'
$tauriPath = Join-Path $app 'src-tauri\tauri.conf.json'
$pkgPath = Join-Path $app 'package.json'

foreach ($p in @($cargoPath, $tauriPath, $pkgPath)) {
  if (-not (Test-Path -LiteralPath $p)) { Write-Host "FAIL  缺少文件：$p"; exit 1 }
}

# Cargo.toml：取 [package] 段里的第一个 version（依赖的 version 在 [dependencies] 内，不会先出现）
$cargoVer = $null
foreach ($line in Get-Content -LiteralPath $cargoPath) {
  if ($line -match '^\s*version\s*=\s*"([^"]+)"\s*$') { $cargoVer = $Matches[1]; break }
}
$tauriVer = (Get-Content -LiteralPath $tauriPath -Raw | ConvertFrom-Json).version
$pkgVer = (Get-Content -LiteralPath $pkgPath -Raw | ConvertFrom-Json).version

Write-Host "Cargo.toml      : $cargoVer"
Write-Host "tauri.conf.json : $tauriVer"
Write-Host "package.json    : $pkgVer"

if (-not $cargoVer) { Write-Host 'FAIL  Cargo.toml 里没找到 version'; exit 1 }

$bad = @()
if ($cargoVer -ne $tauriVer) { $bad += "Cargo.toml($cargoVer) != tauri.conf.json($tauriVer)" }
if ($cargoVer -ne $pkgVer) { $bad += "Cargo.toml($cargoVer) != package.json($pkgVer)" }
if ($bad.Count -gt 0) {
  $bad | ForEach-Object { Write-Host "FAIL  $_" }
  exit 1
}
if ($Expect -and $cargoVer -ne $Expect) {
  Write-Host "FAIL  版本是 $cargoVer，与期望 $Expect 不一致"
  exit 1
}
Write-Host "PASS  三处版本一致：$cargoVer"
exit 0
