# 发布构建（本地）：校验版本 → 前端构建 → release 二进制 → sidecar → NSIS 安装包 → 组装发布产物。
# 用法（在仓库根 代码/ 下）：
#   pwsh -File hdr-screenshot-standalone/scripts/release-build.ps1              # 完整构建（约数分钟）
#   pwsh -File hdr-screenshot-standalone/scripts/release-build.ps1 -SkipBuild   # 不构建：复用已有 release 二进制/安装包，只组装并校验
#   pwsh -File hdr-screenshot-standalone/scripts/release-build.ps1 -OutRoot <目录> # 自定义输出根（默认 <工作区>/发布产物）
#
# 输出（<OutRoot>，默认是工作区统一发布目录 <仓库根的上级>/发布产物）：
#   <OutRoot>/NanaShot-Setup-<版本>-x64.exe
#      单 exe NSIS 安装包（currentUser → %LOCALAPPDATA%\NanaShot，
#      安装两个 exe + 卸载程序；由 `pnpm exec tauri build --bundles nsis --features custom-protocol` 产出后重命名）。
#      直接放发布产物顶层（不单立安装包子目录），作为 GitHub release asset 上传。
#   <OutRoot>/编译产物/（平铺，无版本子目录；每次覆盖）
#      NanaShot.exe + hkswallow.exe（必须同目录；exe 名不带版本）
#      + LICENSE + LICENSE-HarmonyOS-Sans.txt
#      + README.md/CHANGELOG.md/limitations.md
#      + SHA256SUMS.txt（4 个发布文件）+ manifest.txt（本目录全部文件）
#      + NanaShot-<版本>-windows-x64-portable.zip
#        （只含两个 exe + LICENSE + 字体许可 + SHA256SUMS，不含文档/清单）
#
# 构建顺序：pnpm build → cargo build --release --features custom-protocol
#   → 复制 target/release/hkswallow.exe 为 src-tauri/binaries/hkswallow-x86_64-pc-windows-msvc.exe
#   → pnpm exec tauri build --bundles nsis --features custom-protocol
#     （tauri.conf.json：bundle.active=true / externalBin）。
#   custom-protocol 必须启用，否则 release 会导航到 devUrl；hkswallow.exe 是产品组件，必须随包同目录。
#   ⚠ Tauri CLI 2.13.0 的 `tauri build` 不会自动启用本仓库 Cargo.toml 的自定义
#   `custom-protocol` feature（实测：漏传时它用 default 重编并覆盖 release/NanaShot.exe，
#   安装包内的 exe 回退到 devUrl http://127.0.0.1:1420）。因此 tauri build 也必须显式带
#   `--features custom-protocol`；打包后脚本会用最新 bin-NanaShot 指纹断言该 feature 确实启用。
#   前置的手工 cargo build 保留：它先产出 hkswallow.exe 供 sidecar 复制；随后 tauri build 以
#   同一 feature 再跑 cargo（前端/sidecar 变动可能触发再次编译链接，耗时数分钟），
#   保证 NSIS 安装包内的 exe 也是生产构建。
# 旧输出 <OutRoot>/发布包 与 dist-release/ 已不再使用（本脚本不读取也不生成）。
# 退出码：0 = 成功；1 = 任一步失败。
param(
  [switch]$SkipBuild,
  [string]$OutRoot = ''
)

$ErrorActionPreference = 'Stop'
$app = Split-Path -Parent $PSScriptRoot
$repo = Split-Path -Parent $app
if ([string]::IsNullOrWhiteSpace($OutRoot)) {
  $workspace = Split-Path -Parent $repo
  $OutRoot = Join-Path $workspace '发布产物'
}

function Step([string]$name) { Write-Host "`n==> $name" }
function Fail([string]$msg) { Write-Host "FAIL  $msg"; exit 1 }
function Sha256([string]$path) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower() }
# 最新一次 release 的 bin-NanaShot 指纹文件（用于确认 custom-protocol 真的启用）。
function Get-NanaShotFingerprint([string]$RelDir) {
  $fingerprintRoot = Join-Path $RelDir '.fingerprint'
  Get-ChildItem -LiteralPath $fingerprintRoot -Directory -ErrorAction SilentlyContinue |
    ForEach-Object {
      $j = Join-Path $_.FullName 'bin-NanaShot.json'
      if (Test-Path -LiteralPath $j) { Get-Item -LiteralPath $j }
    } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
}

$confPath = Join-Path $app 'src-tauri\tauri.conf.json'
if (-not (Test-Path -LiteralPath $confPath)) { Fail "缺少 $confPath" }
$conf = Get-Content -LiteralPath $confPath -Raw | ConvertFrom-Json
$productName = $conf.productName

# ---- 1) 版本三处一致 ----
Step '版本一致性'
& pwsh -File (Join-Path $PSScriptRoot 'check-version.ps1')
if ($LASTEXITCODE -ne 0) { Fail '版本不一致（先改 Cargo.toml / tauri.conf.json / package.json）' }
$version = ((Get-Content -LiteralPath (Join-Path $app 'package.json') -Raw | ConvertFrom-Json).version)

# ---- 2) 发布配置前置校验（防止把无安装包的旧配置发出去） ----
Step '发布配置'
if ($conf.bundle.active -ne $true) { Fail 'tauri.conf.json 的 bundle.active 不是 true（无法产出 NSIS 安装包）' }
$targets = @($conf.bundle.targets)
if ($targets -notcontains 'nsis') { Fail 'tauri.conf.json 的 bundle.targets 未包含 nsis' }
if (@($conf.bundle.externalBin) -notcontains 'binaries/hkswallow') { Fail 'tauri.conf.json 的 bundle.externalBin 未包含 binaries/hkswallow' }
Write-Host "PASS  bundle.active=true, targets=$($targets -join ','), externalBin=binaries/hkswallow"

$relDir = Join-Path $app 'src-tauri\target\release'
$exe = Join-Path $relDir 'NanaShot.exe'
$exeSwallow = Join-Path $relDir 'hkswallow.exe'
$sidecarDir = Join-Path $app 'src-tauri\binaries'
$sidecar = Join-Path $sidecarDir 'hkswallow-x86_64-pc-windows-msvc.exe'
$fontLicense = Join-Path $app 'src\asset\fontes\HarmonyOS Sans\LICENSE-update.txt'
$setupName = '{0}_{1}_x64-setup.exe' -f $productName, $version
$setupSrc = Join-Path $relDir ("bundle\nsis\" + $setupName)

if ($SkipBuild) {
  Step '跳过构建（-SkipBuild）：复用已有产物，仅组装发布产物'
  Write-Host "版本 $version，输出根 $OutRoot"
  Write-Host ("前端产物: {0}" -f ($(if (Test-Path -LiteralPath (Join-Path $app 'dist\index.html')) { '存在' } else { '缺失（需 pnpm build）' })))
  foreach ($f in @($exe, $exeSwallow)) {
    if (-not (Test-Path -LiteralPath $f)) { Fail "release 二进制不存在：$f（先完整构建一次）" }
  }
  if (-not (Test-Path -LiteralPath $setupSrc)) { Fail "安装包不存在：$setupSrc（先完整构建一次）" }
  $binFp = Get-NanaShotFingerprint $relDir
  if ($binFp) {
    $binFpFeatures = (Get-Content -LiteralPath $binFp.FullName -Raw | ConvertFrom-Json).features
    if ($binFpFeatures -notmatch 'custom-protocol') {
      Fail ("复用的 NanaShot release 构建未启用 custom-protocol（features={0}），安装包会导航到 devUrl；请先完整构建" -f $binFpFeatures)
    }
    Write-Host "PASS  复用产物的 NanaShot 指纹含 custom-protocol（features=$binFpFeatures）"
  } else {
    Write-Host 'WARN  找不到 bin-NanaShot 指纹，-SkipBuild 无法确认复用的产物是生产构建'
  }
  Write-Host "PASS  复用 release 二进制与安装包"
} else {
  # ---- 3) 前置工具 ----
  Step '前置工具'
  foreach ($tool in @('cargo', 'pnpm', 'node')) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { Fail "找不到 $tool（不在 PATH）" }
    Write-Host "PASS  $tool"
  }

  # ---- 4) 前端产物（vue-tsc + vite build） ----
  Step '前端构建 pnpm build'
  Push-Location -LiteralPath $app
  try {
    & pnpm run build
    if ($LASTEXITCODE -ne 0) { Fail 'pnpm build 失败' }
  } finally { Pop-Location }

  # ---- 5) release 二进制（custom-protocol 必须启用，否则导航到 devUrl；cargo 会一并构建两个 bin） ----
  # 保留这一步：先产出 hkswallow.exe 供下一步复制为 sidecar。tauri build 随后会以同一
  # --features custom-protocol 再跑 cargo，不会把 feature 丢掉。
  # 干净 checkout 上 binaries/ 不存在（生成物、已 gitignore），而 tauri-build 的 build.rs
  # 会校验 externalBin 源文件存在；先放空占位让 cargo 能构建，随后用真实 hkswallow.exe 覆盖。
  if (-not (Test-Path -LiteralPath $sidecarDir)) { New-Item -ItemType Directory -Force -Path $sidecarDir | Out-Null }
  if (-not (Test-Path -LiteralPath $sidecar)) { New-Item -ItemType File -Path $sidecar | Out-Null }
  Step 'cargo build --release --features custom-protocol'
  $env:CARGO_INCREMENTAL = '0'
  Push-Location -LiteralPath (Join-Path $app 'src-tauri')
  try {
    & cargo build --release --features custom-protocol
    if ($LASTEXITCODE -ne 0) { Fail 'cargo build --release 失败' }
  } finally { Pop-Location }

  foreach ($f in @($exe, $exeSwallow)) {
    if (-not (Test-Path -LiteralPath $f)) { Fail "release 二进制不存在：$f" }
  }

  # ---- 6) 准备 sidecar（externalBin 要求目标三元组后缀；每次从最新 release 二进制复制） ----
  Step '准备 sidecar：binaries/hkswallow-x86_64-pc-windows-msvc.exe'
  if (-not (Test-Path -LiteralPath $sidecarDir)) { New-Item -ItemType Directory -Force -Path $sidecarDir | Out-Null }
  Copy-Item -LiteralPath $exeSwallow -Destination $sidecar -Force
  if ((Sha256 $sidecar) -ne (Sha256 $exeSwallow)) { Fail 'sidecar 与 release/hkswallow.exe 哈希不一致' }
  Write-Host "PASS  sidecar = release/hkswallow.exe（$((Get-Item -LiteralPath $sidecar).Length) bytes）"

  # ---- 7) NSIS 安装包（单 exe；tauri 会再跑一遍 beforeBuildCommand 与 cargo，属预期） ----
  # 必须显式带 --features custom-protocol：Tauri CLI 2.13.0 的 tauri build 不会自动
  # 启用我们 Cargo.toml 的自定义 feature；漏传会用 default 重编、覆盖 release/NanaShot.exe，
  # 使安装包内的 exe 导航到 devUrl（http://127.0.0.1:1420）而非内嵌的 http://tauri.localhost/。
  Step 'pnpm exec tauri build --bundles nsis --features custom-protocol'
  Push-Location -LiteralPath $app
  try {
    & pnpm exec tauri build --bundles nsis --features custom-protocol
    if ($LASTEXITCODE -ne 0) { Fail 'tauri build --bundles nsis --features custom-protocol 失败' }
  } finally { Pop-Location }

  # 打包后断言最终 NanaShot release 构建含 custom-protocol（取最新 bin-NanaShot 指纹）：
  # 若 tauri build 的 cargo 丢了 feature，这里会出现 default-only 指纹并直接失败。
  $binFp = Get-NanaShotFingerprint $relDir
  if (-not $binFp) { Fail '找不到 bin-NanaShot 指纹，无法确认 custom-protocol feature' }
  $binFpFeatures = (Get-Content -LiteralPath $binFp.FullName -Raw | ConvertFrom-Json).features
  if ($binFpFeatures -notmatch 'custom-protocol') {
    Fail ("最终 NanaShot release 构建未启用 custom-protocol（features={0}）；tauri build 必须带 --features custom-protocol" -f $binFpFeatures)
  }
  Write-Host "PASS  NanaShot release 指纹含 custom-protocol（features=$binFpFeatures）"

  if (-not (Test-Path -LiteralPath $setupSrc)) {
    $candidates = @(Get-ChildItem -LiteralPath (Join-Path $relDir 'bundle\nsis') -Filter '*-setup.exe' -ErrorAction SilentlyContinue)
    if ($candidates.Count -eq 0) { Fail "未找到 NSIS 安装包（期望 $setupSrc）" }
    $setupSrc = ($candidates | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
    Write-Host "NOTE  未找到期望文件名，改用最新安装包：$setupSrc"
  }
}

# ---- 8) 输入文件校验 ----
Step '发布文件校验'
$releaseFiles = @(
  @{ Src = $exe; Name = 'NanaShot.exe' },
  @{ Src = $exeSwallow; Name = 'hkswallow.exe' },
  @{ Src = (Join-Path $repo 'LICENSE'); Name = 'LICENSE' },
  @{ Src = $fontLicense; Name = 'LICENSE-HarmonyOS-Sans.txt' }
)
foreach ($f in $releaseFiles) {
  if (-not (Test-Path -LiteralPath $f.Src)) { Fail "缺少发布文件：$($f.Name)（$($f.Src)）" }
}
$docs = @('README.md', 'CHANGELOG.md', 'limitations.md')
foreach ($doc in $docs) {
  $src = Join-Path $repo $doc
  if (-not (Test-Path -LiteralPath $src)) { Fail "缺少发布文档：$doc" }
}
if (-not (Test-Path -LiteralPath $setupSrc)) { Fail "缺少安装包：$setupSrc" }
Write-Host "PASS  两个 exe / LICENSE / 字体许可 / 三份文档 / 安装包均存在"

# ---- 9) 组装 编译产物/（平铺；覆盖旧内容） ----
Step "组装编译产物（版本 $version，平铺）"
$portableDir = Join-Path $OutRoot '编译产物'
if (-not (Test-Path -LiteralPath $OutRoot)) { New-Item -ItemType Directory -Force -Path $OutRoot | Out-Null }
if (Test-Path -LiteralPath $portableDir) { Remove-Item -LiteralPath $portableDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $portableDir | Out-Null

foreach ($f in $releaseFiles) {
  Copy-Item -LiteralPath $f.Src -Destination (Join-Path $portableDir $f.Name)
}
foreach ($doc in $docs) {
  Copy-Item -LiteralPath (Join-Path $repo $doc) -Destination $portableDir
}

# ---- 10) SHA256SUMS.txt（4 个发布文件；小写哈希 + 两空格 + 文件名，与旧口径一致） ----
$sumLines = foreach ($f in $releaseFiles) {
  '{0}  {1}' -f (Sha256 (Join-Path $portableDir $f.Name)), $f.Name
}
Set-Content -LiteralPath (Join-Path $portableDir 'SHA256SUMS.txt') -Value ($sumLines -join "`r`n") -Encoding ascii

# ---- 11) 便携 zip（只含发布文件，文档/清单不进 zip） ----
$zipName = 'NanaShot-{0}-windows-x64-portable.zip' -f $version
$zip = Join-Path $portableDir $zipName
$zipStage = Join-Path $OutRoot ('.portable-stage-' + $version)
if (Test-Path -LiteralPath $zipStage) { Remove-Item -LiteralPath $zipStage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $zipStage | Out-Null
try {
  foreach ($name in @('NanaShot.exe', 'hkswallow.exe', 'LICENSE', 'LICENSE-HarmonyOS-Sans.txt', 'SHA256SUMS.txt')) {
    Copy-Item -LiteralPath (Join-Path $portableDir $name) -Destination (Join-Path $zipStage $name)
  }
  Compress-Archive -Path (Join-Path $zipStage '*') -DestinationPath $zip -Force
} finally {
  Remove-Item -LiteralPath $zipStage -Recurse -Force -ErrorAction SilentlyContinue
}

# ---- 12) manifest.txt（编译产物目录全部文件：哈希 + 相对路径 + 字节数；逻辑在 zip 之后生成） ----
$manifest = Join-Path $portableDir 'manifest.txt'
$lines = @("NanaShot $version", "built: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')", '')
Get-ChildItem -LiteralPath $portableDir -Recurse -File | Where-Object { $_.Name -ne 'manifest.txt' } | Sort-Object Name | ForEach-Object {
  $rel = $_.FullName.Substring($portableDir.Length).TrimStart('\')
  $lines += ('{0}  {1}  {2} bytes' -f ((Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLower()), $rel, $_.Length)
}
Set-Content -LiteralPath $manifest -Value ($lines -join "`r`n") -Encoding UTF8

# ---- 13) 安装包（发布产物顶层；重命名为 ASCII 文件名，内部 ProductName=NanaShot / FileVersion=0.1.0） ----
Step '放入安装包（发布产物顶层）'
$setupDest = Join-Path $OutRoot ('NanaShot-Setup-{0}-x64.exe' -f $version)
$setupLeaf = Split-Path -Leaf $setupDest
Get-ChildItem -LiteralPath $OutRoot -Filter 'NanaShot-Setup-*.exe' -File -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -ne $setupLeaf } |
  ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }
Copy-Item -LiteralPath $setupSrc -Destination $setupDest -Force

Write-Host "`nPASS  发布产物已生成"
Write-Host "      安装包:   $setupDest（$((Get-Item -LiteralPath $setupDest).Length) bytes；SHA256 $(Sha256 $setupDest)）"
Write-Host "      编译产物: $portableDir"
Write-Host "      文件数:   $((Get-ChildItem -LiteralPath $portableDir -Recurse -File).Count)（含 manifest.txt）"
Write-Host "      便携 zip: $zip"
Write-Host "      zip SHA256: $(Sha256 $zip)"
exit 0
