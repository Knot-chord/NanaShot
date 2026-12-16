# 动效规则守卫（docs/04 §5 自动化守卫的可执行版本；D44 扩展统一令牌/后端镜像/裸曲线）
#
# 检查（任何一条不过即 FAIL，退出码 1）：
#   1. 组件里禁止裸毫秒/裸曲线（animation/transition 内不得写数字时长或 ease/linear 关键字；
#      任何源文件不得写死数字的 cubic-bezier(...)，必须引用令牌）
#   2. 禁止在 app 代码里直接用 <Transition>（唯一入口是 src/motion/Motion.vue）
#   3. tokens.ts 与 motion.css 一致（时长/曲线/spring/延迟；语义别名只能 var() 指向基础令牌）
#   4. 模板里 mode="x" 的模式名必须合法
#   5. 后端 Rust 镜像（src-tauri/src/motion.rs）与 tokens.ts 同值
#   6. 后端渲染路径无裸曲线/裸毫秒（hover 系列、DIM 渐入、退出淡出、D34 缺省曲线）
#   7. D34 确认过渡曲线唯一来源（前端 MORPH_BEZIER = tokens，后端缺省 = motion::EASE_ENTER）
#
# 用法： pwsh -File scripts/check-motion.ps1

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$src = Join-Path $root "src"
$rustSrc = Join-Path $root "src-tauri/src"
$fail = 0
$checks = 0

function Report([string]$name, [bool]$ok, [string[]]$details) {
  $script:checks++
  if ($ok) {
    "PASS  $name"
  } else {
    $script:fail++
    "FAIL  $name"
    $details | Select-Object -First 12 | ForEach-Object { "        $_" }
  }
}

function Strip-Comments([string]$text) {
  $t = [regex]::Replace($text, '(?s)/\*.*?\*/', '')
  return [regex]::Replace($t, '(?m)//.*$', '')
}

function Parse-Nums([string]$s) {
  return @($s -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' } | ForEach-Object {
    [double]::Parse($_, [System.Globalization.CultureInfo]::InvariantCulture)
  })
}

function Same-Nums($a, $b) {
  if ($a.Count -ne $b.Count) { return $false }
  for ($i = 0; $i -lt $a.Count; $i++) {
    if ([math]::Abs($a[$i] - $b[$i]) -gt 1e-6) { return $false }
  }
  return $true
}

$cssPath = Join-Path $src "motion/motion.css"
$tsPath = Join-Path $src "motion/tokens.ts"
$cssText = Get-Content $cssPath -Raw
$tsText = Get-Content $tsPath -Raw
$cssCode = Strip-Comments $cssText
$tsCode = Strip-Comments $tsText

# ---------- 1) 裸毫秒/裸曲线 ----------
$bareMs = @()
$bareCurve = @()
$bareKeyword = @()
Get-ChildItem $src -Recurse -Include *.vue, *.css, *.ts |
  Where-Object { $_.Name -ne "motion.css" } |
  ForEach-Object {
    $rel = $_.FullName.Replace($root + "\", "")
    $code = Strip-Comments (Get-Content $_.FullName -Raw)
    foreach ($m in [regex]::Matches($code, '(?s)(?:^|[;{\s])(transition|animation)(-delay)?\s*:[^;}]*')) {
      $decl = $m.Value
      if ($decl -match '\d+(?:\.\d+)?(?:ms|s)\b') { $bareMs += ("{0}: {1}" -f $rel, ($decl -replace '\s+', ' ').Trim()) }
      if ($decl -match '(?<![\w-])(ease|ease-in|ease-out|ease-in-out|linear|step-start|step-end)(?![\w-])') {
        $bareKeyword += ("{0}: {1}" -f $rel, ($decl -replace '\s+', ' ').Trim())
      }
    }
    if ($_.Name -ne "tokens.ts") {
      foreach ($m in [regex]::Matches($code, 'cubic-bezier\s*\(\s*-?\d')) {
        $bareCurve += ("{0}: {1}" -f $rel, $m.Value)
      }
    }
  }
# 全局样式别名不得回写裸数字（唯一来源 tokens.ts / motion.css）
$globalCssPath = Join-Path $src "styles/global.css"
$globalCode = Strip-Comments (Get-Content $globalCssPath -Raw)
foreach ($m in [regex]::Matches($globalCode, 'cubic-bezier\s*\(|--[\w-]+\s*:\s*[^;]*\d+(?:\.\d+)?ms')) {
  $bareMs += ("styles/global.css: {0}" -f $m.Value)
}
Report "无裸毫秒动画" ($bareMs.Count -eq 0) $bareMs
Report "无裸曲线（cubic-bezier/关键字）" (($bareCurve.Count + $bareKeyword.Count) -eq 0) @($bareCurve + $bareKeyword)

# ---------- 2) 禁止直接用 <Transition> ----------
$direct = @()
Get-ChildItem $src -Recurse -Include *.vue |
  Where-Object { $_.FullName -notmatch '\\motion\\Motion\.vue$' } |
  ForEach-Object {
    $hits = Select-String -Path $_.FullName -Pattern '<Transition\b'
    foreach ($h in $hits) { $direct += ("{0}:{1}: {2}" -f $_.Name, $h.LineNumber, $h.Line.Trim()) }
  }
Report "只用 <Motion>（无直接 <Transition>）" ($direct.Count -eq 0) $direct

# ---------- 3) tokens.ts 与 motion.css 一致 ----------
$mismatch = @()
$durPairs = @(
  @("fast", "--m-dur-fast"),
  @("base", "--m-dur-base"),
  @("slow", "--m-dur-slow"),
  @("morph", "--m-dur-morph"),
  @("wake", "--m-dur-wake"),
  @("exit", "--m-dur-exit"),
  @("quick", "--m-dur-quick"),
  @("state", "--m-dur-state")
)
foreach ($p in $durPairs) {
  $tsName = $p[0]; $cssVar = $p[1]
  $tsMatch = [regex]::Match($tsCode, "^\s*" + [regex]::Escape($tsName) + ":\s*(\d+),", "Multiline")
  $cssMatch = [regex]::Match($cssCode, [regex]::Escape($cssVar) + ":\s*(\d+)ms")
  if (-not $tsMatch.Success -or -not $cssMatch.Success) {
    $mismatch += ("{0}: 缺少定义（ts={1} css={2}）" -f $tsName, $tsMatch.Success, $cssMatch.Success)
  } elseif ($tsMatch.Groups[1].Value -ne $cssMatch.Groups[1].Value) {
    $mismatch += ("{0}: ts={1}ms css={2}ms" -f $tsName, $tsMatch.Groups[1].Value, $cssMatch.Groups[1].Value)
  }
}
# spring 响应 / 延迟
$springTs = [regex]::Match($tsCode, 'SPRING\s*=\s*\{\s*enterMs:\s*(\d+),\s*exitMs:\s*(\d+)\s*\}')
if (-not $springTs.Success) { $mismatch += "tokens.ts: 缺 SPRING" }
$delayTs = [regex]::Match($tsCode, 'DELAY\s*=\s*\{\s*contentIn:\s*(\d+)\s*\}')
if (-not $delayTs.Success) { $mismatch += "tokens.ts: 缺 DELAY" }
$springCssIn = [regex]::Match($cssCode, '--m-dur-spring-in:\s*(\d+)ms')
$springCssOut = [regex]::Match($cssCode, '--m-dur-spring-out:\s*(\d+)ms')
$delayCss = [regex]::Match($cssCode, '--m-delay-content-in:\s*(\d+)ms')
if ($springTs.Success) {
  if (-not $springCssIn.Success -or $springTs.Groups[1].Value -ne $springCssIn.Groups[1].Value) { $mismatch += ("SPRING.enterMs: ts={0} css={1}" -f $springTs.Groups[1].Value, $springCssIn.Groups[1].Value) }
  if (-not $springCssOut.Success -or $springTs.Groups[2].Value -ne $springCssOut.Groups[1].Value) { $mismatch += ("SPRING.exitMs: ts={0} css={1}" -f $springTs.Groups[2].Value, $springCssOut.Groups[1].Value) }
}
if ($delayTs.Success) {
  if (-not $delayCss.Success -or $delayTs.Groups[1].Value -ne $delayCss.Groups[1].Value) { $mismatch += ("DELAY.contentIn: ts={0} css={1}" -f $delayTs.Groups[1].Value, $delayCss.Groups[1].Value) }
}
# 曲线四点：TS EASING_POINTS vs CSS cubic-bezier
$easingKeys = @("standard", "enter", "exit")
foreach ($k in $easingKeys) {
  $tsPt = [regex]::Match($tsCode, "^\s*" + $k + ":\s*\[([^\]]+)\]", "Multiline")
  $cssPt = [regex]::Match($cssCode, '--m-ease-' + $k + ':\s*cubic-bezier\(([^)]+)\)')
  if (-not $tsPt.Success -or -not $cssPt.Success) {
    $mismatch += ("ease.{0}: 缺少定义（ts={1} css={2}）" -f $k, $tsPt.Success, $cssPt.Success)
  } else {
    $a = Parse-Nums $tsPt.Groups[1].Value
    $b = Parse-Nums $cssPt.Groups[1].Value
    if (-not (Same-Nums $a $b)) { $mismatch += ("ease.{0}: ts=[{1}] css=[{2}]" -f $k, ($a -join ','), ($b -join ',')) }
  }
}
# 别名只能 var() 指向基础令牌；motion.css 只允许 3 条数字曲线 + 11 条数字时长
$curveCount = ([regex]::Matches($cssCode, 'cubic-bezier\(')).Count
if ($curveCount -ne 3) { $mismatch += ("motion.css 数字曲线定义数={0}（应恰为 3）" -f $curveCount) }
$msCount = ([regex]::Matches($cssCode, ':\s*\d+ms')).Count
if ($msCount -ne 11) { $mismatch += ("motion.css 数字时长定义数={0}（应恰为 11）" -f $msCount) }
$allVarDefs = [regex]::Matches($cssCode, '(--m-[\w-]+)\s*:\s*([^;]+);') | ForEach-Object {
  @{ Name = $_.Groups[1].Value; Value = $_.Groups[2].Value.Trim() }
}
$baseVars = @{}
foreach ($v in $allVarDefs) {
  if ($v.Value -match 'var\((--m-[\w-]+)\)') {
    $baseVars[$v.Name] = $Matches[1]
  }
}
$defined = @($allVarDefs | ForEach-Object { $_.Name })
foreach ($v in $allVarDefs) {
  $refs = @([regex]::Matches($v.Value, 'var\((--[\w-]+)\)') | ForEach-Object { $_.Groups[1].Value })
  foreach ($r in $refs) {
    if ($defined -notcontains $r) { $mismatch += ("{0} 引用未定义变量 {1}" -f $v.Name, $r) }
  }
  if ($v.Value -match 'cubic-bezier\(' -and $v.Name -notmatch '^--m-ease-(standard|enter|exit)$') {
    $mismatch += ("{0} 不得另写数字曲线" -f $v.Name)
  }
  if ($v.Value -match '\d+ms' -and $v.Name -notmatch '^--m-(dur-(fast|base|slow|morph|wake|exit|quick|state|spring-in|spring-out)|delay-content-in)$') {
    $mismatch += ("{0} 不得另写数字时长" -f $v.Name)
  }
}
Report "令牌一致（tokens.ts = motion.css）" ($mismatch.Count -eq 0) $mismatch

# ---------- 4) 模板里用到的模式都存在 ----------
$used = @()
Get-ChildItem $src -Recurse -Include *.vue | ForEach-Object {
  $text = Get-Content $_.FullName -Raw
  foreach ($mm in [regex]::Matches($text, '<Motion[^>]*\bmode="([\w]+)"')) {
    $used += $mm.Groups[1].Value
  }
}
$missing = @()
foreach ($m in ($used | Select-Object -Unique)) {
  if ($m -notmatch '^(axisY|axisX|axisXBack|fade|scale)$') {
    $missing += ("未知模式: {0}" -f $m)
  }
}
Report "模式名合法" ($missing.Count -eq 0) $missing

# ---------- 5) 后端 Rust 镜像 == tokens.ts ----------
$rustMotionPath = Join-Path $rustSrc "motion.rs"
$rustCode = Strip-Comments (Get-Content $rustMotionPath -Raw)
$rustMismatch = @()
$rustDurPairs = @(
  @("fast", "DURATION_FAST_MS"),
  @("base", "DURATION_BASE_MS"),
  @("slow", "DURATION_SLOW_MS"),
  @("morph", "DURATION_MORPH_MS"),
  @("wake", "DURATION_WAKE_MS"),
  @("exit", "DURATION_EXIT_MS"),
  @("quick", "DURATION_QUICK_MS"),
  @("state", "DURATION_STATE_MS")
)
foreach ($p in $rustDurPairs) {
  $tsM = [regex]::Match($tsCode, "^\s*" + $p[0] + ":\s*(\d+),", "Multiline")
  $rsM = [regex]::Match($rustCode, "pub const " + $p[1] + "\s*:\s*u32\s*=\s*(\d+);")
  if (-not $tsM.Success -or -not $rsM.Success) { $rustMismatch += ("{0}/{1}: 缺少定义" -f $p[0], $p[1]) }
  elseif ($tsM.Groups[1].Value -ne $rsM.Groups[1].Value) { $rustMismatch += ("{0}: ts={1} rs={2}" -f $p[0], $tsM.Groups[1].Value, $rsM.Groups[1].Value) }
}
$rustDurExtra = @(
  @("SPRING_ENTER_MS", $springTs.Groups[1].Value),
  @("SPRING_EXIT_MS", $springTs.Groups[2].Value),
  @("DELAY_CONTENT_IN_MS", $delayTs.Groups[1].Value)
)
foreach ($e in $rustDurExtra) {
  $rsM = [regex]::Match($rustCode, "pub const " + $e[0] + "\s*:\s*u32\s*=\s*(\d+);")
  if (-not $rsM.Success -or $rsM.Groups[1].Value -ne $e[1]) { $rustMismatch += ("{0}: ts={1} rs={2}" -f $e[0], $e[1], $rsM.Groups[1].Value) }
}
foreach ($k in $easingKeys) {
  $tsPt = [regex]::Match($tsCode, "^\s*" + $k + ":\s*\[([^\]]+)\]", "Multiline")
  $rsPt = [regex]::Match($rustCode, "pub const EASE_" + $k.ToUpper() + "\s*:\s*\[f32;\s*4\]\s*=\s*\[([^\]]+)\];")
  if (-not $tsPt.Success -or -not $rsPt.Success) { $rustMismatch += ("EASE_{0}: 缺少定义" -f $k.ToUpper()) }
  else {
    $a = Parse-Nums $tsPt.Groups[1].Value
    $b = Parse-Nums $rsPt.Groups[1].Value
    if (-not (Same-Nums $a $b)) { $rustMismatch += ("EASE_{0}: ts=[{1}] rs=[{2}]" -f $k.ToUpper(), ($a -join ','), ($b -join ',')) }
  }
}
Report "后端令牌镜像一致（motion.rs = tokens.ts）" ($rustMismatch.Count -eq 0) $rustMismatch

# ---------- 6) 后端无裸曲线/裸毫秒 ----------
$layerPath = Join-Path $rustSrc "hdr_layer.rs"
$cmdsPath = Join-Path $rustSrc "commands/mod.rs"
$layerText = Get-Content $layerPath -Raw
$cmdsText = Get-Content $cmdsPath -Raw
$bareNative = @()
$nativeRules = @(
  @("hdr_layer.rs", 'hover_ease_out', "hover 自写缓动"),
  @("hdr_layer.rs", 'HOVER_(SWITCH|ENTER|LEAVE)_MS\s*:\s*u32\s*=\s*\d', "hover 裸时长"),
  @("hdr_layer.rs", 'DIM_FADE_MS\s*:\s*u32\s*=\s*\d', "DIM 渐入裸时长"),
  @("hdr_layer.rs", 'const OUT_S\s*:\s*f64', "退出淡出裸时长"),
  @("hdr_layer.rs", 'EASE_(STANDARD|ENTER|EXIT)\s*:\s*\[f32;\s*4\]', "曲线常量应只在 motion.rs"),
  @("commands/mod.rs", 'let mut curve\s*=\s*\[', "D34 缺省裸曲线")
)
foreach ($rule in $nativeRules) {
  $text = if ($rule[0] -eq "hdr_layer.rs") { $layerText } else { $cmdsText }
  $hits = [regex]::Matches($text, $rule[1])
  if ($hits.Count -gt 0) { $bareNative += ("{0}: {1} x{2}" -f $rule[0], $rule[2], $hits.Count) }
}
if ($layerText -notmatch 'HOVER_SWITCH_MS\s*:\s*u32\s*=\s*crate::motion::DURATION_SLOW_MS') { $bareNative += "hdr_layer.rs: HOVER_SWITCH_MS 未引用 motion 令牌" }
if ($layerText -notmatch 'HOVER_ENTER_MS\s*:\s*u32\s*=\s*crate::motion::DURATION_SLOW_MS') { $bareNative += "hdr_layer.rs: HOVER_ENTER_MS 未引用 motion 令牌" }
if ($layerText -notmatch 'HOVER_LEAVE_MS\s*:\s*u32\s*=\s*crate::motion::DURATION_EXIT_MS') { $bareNative += "hdr_layer.rs: HOVER_LEAVE_MS 未引用 motion 令牌" }
if ($layerText -notmatch 'DIM_FADE_MS\s*:\s*u32\s*=\s*crate::motion::DURATION_FAST_MS') { $bareNative += "hdr_layer.rs: DIM_FADE_MS 未引用 motion 令牌" }
if ($layerText -notmatch 'crate::motion::EASE_ENTER') { $bareNative += "hdr_layer.rs: hover 未使用统一入场曲线" }
if ($layerText -notmatch 'crate::motion::EASE_EXIT') { $bareNative += "hdr_layer.rs: hover 未使用统一退场曲线" }
if ($cmdsText -notmatch 'let mut curve\s*=\s*crate::motion::EASE_ENTER;') { $bareNative += "commands/mod.rs: D34 缺省曲线未引用统一入场令牌" }
Report "后端无裸曲线/裸毫秒" ($bareNative.Count -eq 0) $bareNative

# ---------- 7) D34 确认过渡曲线唯一来源 ----------
$morphIssues = @()
$flowText = Get-Content (Join-Path $src "windows/session/useSessionFlow.ts") -Raw
if ($flowText -match 'const MORPH_BEZIER\s*=\s*\[') { $morphIssues += "useSessionFlow.ts 仍自写 MORPH_BEZIER 数字" }
if ($flowText -notmatch 'import\s*\{[^}]*MORPH_BEZIER[^}]*\}\s*from\s*"\.\./\.\./motion"') { $morphIssues += "useSessionFlow.ts 未从 motion 令牌导入 MORPH_BEZIER" }
if ($tsCode -notmatch 'export const MORPH_BEZIER\s*=\s*EASING_POINTS\.enter') { $morphIssues += "tokens.ts: MORPH_BEZIER 应直接指向 EASING_POINTS.enter" }
if ($cmdsText -notmatch 'let mut curve\s*=\s*crate::motion::EASE_ENTER;') { $morphIssues += "commands/mod.rs: D34 缺省曲线不是统一入场令牌" }
if ($tsCode -match 'easeOutCubic') { $morphIssues += "tokens.ts: 不应再保留自写 easeOutCubic" }
Report "D34/前端兜底曲线同源（MORPH_BEZIER = EASING_POINTS.enter）" ($morphIssues.Count -eq 0) $morphIssues

""
"结果: $checks 条断言，$fail 条失败"
if ($fail -gt 0) { exit 1 }
