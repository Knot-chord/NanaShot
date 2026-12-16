# 观测抓帧：用 ffmpeg ddagrab 抓当前桌面画面（单帧 / 连拍 / HDR 16bit），
# 并把上下文（时间戳、ffmpeg 路径、完整命令行、当日日志尾部）落到同目录 meta.txt，便于事后对账。
# 用法：pwsh -File scripts/observe.ps1 [-Out <路径|目录>] [-Frames 1] [-Hdr] [-Framerate 20] [-WaitMs 0]
# 退出码：0 = 抓帧成功；1 = 找不到 ffmpeg / 参数非法 / ffmpeg 执行失败。
param(
  [string]$Out = '',
  [int]$Frames = 1,
  [switch]$Hdr,
  [int]$Framerate = 20,
  [int]$WaitMs = 0
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent   # 项目根：hdr-screenshot-standalone

# ---- 1) 解析 ffmpeg：优先 PATH，其次固定安装路径，都没有就明确报错 ----
$ffmpeg = $null
$found = Get-Command ffmpeg -ErrorAction SilentlyContinue
if ($found) { $ffmpeg = $found.Source }
$fallback = 'C:\Program Files\ffmpeg-8.1.1-full_build\bin\ffmpeg.exe'
if (-not $ffmpeg -and (Test-Path -LiteralPath $fallback)) { $ffmpeg = $fallback }
if (-not $ffmpeg) {
  Write-Error "找不到 ffmpeg：PATH 中没有，且 $fallback 不存在。请安装 ffmpeg 或把它加入 PATH。"
  exit 1
}

# ---- 2) 参数校验 ----
if ($Frames -lt 1) { Write-Error "-Frames 必须 ≥ 1（当前 $Frames）"; exit 1 }
if ($Framerate -lt 1 -or $Framerate -gt 240) { Write-Error "-Framerate 取值范围 1..240（当前 $Framerate）"; exit 1 }
if ($WaitMs -lt 0) { Write-Error "-WaitMs 必须 ≥ 0（当前 $WaitMs）"; exit 1 }

# ---- 3) 解析输出位置：目录模式（frame_%02d.png）或单文件模式（-Out 指到 .png） ----
$stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
$dirMode = $true
$outDir = $null
$outFile = $null
if ([string]::IsNullOrWhiteSpace($Out)) {
  # 默认落到仓库外：项目根向上两级 → 临时\observe\<时间戳>
  $outDir = [System.IO.Path]::GetFullPath((Join-Path $root "..\..\临时\observe\$stamp"))
} else {
  try { $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out) }
  catch { Write-Error "-Out 路径非法：$Out（$($_.Exception.Message)）"; exit 1 }
  $isExistingDir = Test-Path -LiteralPath $full -PathType Container
  $looksLikeFile = (-not $isExistingDir) -and ($full -match '\.[A-Za-z0-9]+$')
  if ($looksLikeFile) {
    # 单文件模式：连拍无处安放，直接拒绝
    if ($Frames -gt 1) { Write-Error "-Frames > 1 时 -Out 必须是目录（当前看起来是文件：$full）"; exit 1 }
    $dirMode = $false
    $outFile = $full
    $outDir = Split-Path -Parent $full
    if ([string]::IsNullOrWhiteSpace($outDir)) { $outDir = (Get-Location).ProviderPath }
  } else {
    $outDir = $full
  }
}
if (-not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }

# ---- 4) 组装 ffmpeg 参数（下面的抓帧命令为实测可用的固定用法） ----
$srcDevice = if ($Hdr) { 'ddagrab=0:output_fmt=16bit' } else { 'ddagrab=0' }
$vfFilter = if ($Hdr) { 'hwdownload,format=rgbaf16' } else { 'hwdownload,format=bgra' }
if ($Frames -gt 1) {
  # 连拍：帧率是 ddagrab 的设备选项；放在输入侧 -framerate 会报 "Option framerate not found"
  $srcDevice = "${srcDevice}:framerate=$Framerate"
}
$target = if ($dirMode) { Join-Path $outDir 'frame_%02d.png' } else { $outFile }
$ffArgs = @(
  '-hide_banner', '-loglevel', 'error',
  '-f', 'lavfi', '-i', $srcDevice,
  '-frames:v', "$Frames",
  '-vf', $vfFilter,
  '-y', $target
)
$cmdline = ('"{0}" {1}' -f $ffmpeg, ($ffArgs -join ' '))

# ---- 5) 抓帧（等待只用 Start-Sleep） ----
if ($WaitMs -gt 0) { Start-Sleep -Milliseconds $WaitMs }
Write-Host "抓帧：$cmdline"
$ffOutput = ''
Push-Location -LiteralPath $root
try {
  $ffOutput = (& $ffmpeg @ffArgs 2>&1 | Out-String)
  $code = $LASTEXITCODE
} finally { Pop-Location }
if ($code -ne 0) {
  Write-Error ("ffmpeg 抓帧失败（exit={0}）`n{1}" -f $code, $ffOutput.Trim())
  exit 1
}

# ---- 6) 清点产物 ----
$files = @()
if ($dirMode) {
  $files = @(Get-ChildItem -LiteralPath $outDir -Filter 'frame_*.png' -File | Sort-Object Name)
} else {
  $one = Get-Item -LiteralPath $outFile -ErrorAction SilentlyContinue
  if ($one) { $files = @($one) }
}
if ($files.Count -eq 0) {
  Write-Error "ffmpeg 返回成功但没找到输出文件（目录：$outDir）"
  exit 1
}

# ---- 7) 落 meta.txt（含当日日志末尾 20 行） ----
$logPath = Join-Path $root ('logs\info\nahida-{0}.log' -f (Get-Date -Format 'yyyy-MM-dd'))
$logTail = '(no log)'
if (Test-Path -LiteralPath $logPath) {
  try {
    $lines = @(Get-Content -LiteralPath $logPath -Tail 20 -ErrorAction Stop)
    $logTail = if ($lines.Count -gt 0) { $lines -join "`r`n" } else { '(empty log)' }
  } catch {
    $logTail = "(读取失败：$($_.Exception.Message))"
  }
}
$meta = New-Object 'System.Collections.Generic.List[string]'
$meta.Add('# observe 抓帧元数据（自动生成）')
$meta.Add(("时间戳: {0}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss zzz')))
$meta.Add(("ffmpeg: {0}" -f $ffmpeg))
$meta.Add(("命令行: {0}" -f $cmdline))
$meta.Add(("Frames: {0}" -f $Frames))
$meta.Add(("Hdr: {0}（{1}）" -f $Hdr.IsPresent, $(if ($Hdr) { '16bit rgbaf16' } else { '8bit bgra' })))
$meta.Add(("Framerate: {0}（仅 -Frames > 1 生效）" -f $Framerate))
$meta.Add(("WaitMs: {0}" -f $WaitMs))
$meta.Add(("输出目录: {0}" -f $outDir))
$meta.Add(("文件数: {0}" -f $files.Count))
$meta.Add('')
$meta.Add('# 文件清单')
foreach ($f in $files) { $meta.Add(("  {0}  {1} bytes" -f $f.Name, $f.Length)) }
$meta.Add('')
$meta.Add(("# 日志 {0} 最后 20 行" -f $logPath))
$meta.Add($logTail)
$metaPath = Join-Path $outDir 'meta.txt'
[System.IO.File]::WriteAllText($metaPath, ($meta -join "`r`n") + "`r`n", (New-Object System.Text.UTF8Encoding($false)))

Write-Host "输出目录: $outDir"
Write-Host ("文件数: {0}" -f $files.Count)
foreach ($f in $files) { Write-Host ("  {0}  {1:N0} bytes" -f $f.Name, $f.Length) }
Write-Host "meta: $metaPath"
exit 0
