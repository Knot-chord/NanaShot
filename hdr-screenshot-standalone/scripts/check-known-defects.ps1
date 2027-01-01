# 已知缺陷回归守卫（2026-12-06）
#
# 背景：一次"回退到基线"把已经修好的缺陷（选区工具条压顶栏）一并丢掉了，
# 而测试全绿——说明"测试通过"不等于"修复还在"。本脚本把已修缺陷变成断言，
# 回退或重构后立即能发现丢失。
#
# 用法： pwsh -File scripts/check-known-defects.ps1

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$src = Join-Path $root "src"
$tauri = Join-Path $root "src-tauri\src"
$fail = 0
$checks = 0

function Assert-True([string]$name, [bool]$ok, [string]$detail = "") {
  $script:checks++
  if ($ok) { "PASS  $name" }
  else {
    $script:fail++
    "FAIL  $name"
    if ($detail) { "        $detail" }
  }
}

function Has-Pattern([string]$path, [string]$pattern) {
  if (-not (Test-Path $path)) { return $false }
  return (Select-String -Path $path -Pattern $pattern -Quiet)
}

# 1) 事件注册唯一入口：除 registry 外不得出现直接 listen
$direct = @()
Get-ChildItem $src -Recurse -Include *.ts, *.vue |
  Where-Object { $_.Name -ne "windowEvents.ts" } |
  ForEach-Object {
    $h = Select-String -Path $_.FullName -Pattern '\.listen[(<]'
    foreach ($x in $h) { $direct += ("{0}:{1}" -f $_.Name, $x.LineNumber) }
  }
Assert-True "事件注册唯一入口（无直接 listen）" ($direct.Count -eq 0) ($direct -join ", ")

# 2) 就绪判据单调：不得再出现消费方锁存一律置假
$badLatch = @()
Get-ChildItem $src -Recurse -Include *.ts, *.vue | ForEach-Object {
  $h = Select-String -Path $_.FullName -Pattern 'geomLatched\.value\s*=\s*false'
  foreach ($x in $h) { $badLatch += ("{0}:{1}" -f $_.Name, $x.LineNumber) }
}
Assert-True "就绪锁存不再一律置假" ($badLatch.Count -eq 0) ($badLatch -join ", ")

# 3) 统一判据存在
$geom = Join-Path $src "windows\env\useViewportGeom.ts"
Assert-True "就绪判据分离（layoutReady 当前 / layoutLatched 单调）" `
  ((Has-Pattern $geom 'layoutReady') -and (Has-Pattern $geom 'layoutLatched') -and -not (Has-Pattern $geom 'function resetLayoutLatch'))

# 4) 缩放任契约守卫
Assert-True "uiScaleAt 有契约守卫" (Has-Pattern $geom '契约违反')

# 5) 顶栏锚定屏兜底不再落到并集中心
$overlay = Join-Path $src "windows\OverlayWindow.vue"
Assert-True "顶栏锚定屏缺失不再静默隐藏/居中" `
  ((Has-Pattern $overlay '契约违反') -and -not (Has-Pattern $overlay 'left: "50%"'))

# 6) 选区工具条避开顶栏带
Assert-True "选区工具条避开顶部功能条带" `
  ((Has-Pattern $overlay 'topBandBottom') -and (Has-Pattern $overlay 'TOPBAR_TOP_GAP \+ 44 \+ 8'))

# 7) 收口幂等
$flow = Join-Path $src "windows\session\useSessionFlow.ts"
Assert-True "dismiss 幂等（sessionEnded）" `
  ((Has-Pattern $flow 'sessionEnded') -and (Has-Pattern $overlay 'resetSessionEnded'))



# 8) 确认过渡统一（placing 存在且工具栏同起点）：迁移由 `capture.done` 事件驱动
Assert-True "确认即 placing + 工具栏并列入场" `
  ((Has-Pattern $flow 'transition\(\{ type: "capture\.done" \}\)') -and
   (Has-Pattern $overlay "phase === 'placing'"))

# 9) 页面状态机锁存早到握手
$page = Join-Path $tauri "startup\page.rs"
Assert-True "握手锁存（handshake_seen）" (Has-Pattern $page 'handshake_seen')


# 10) 坐标换算收口：uiScaleAt 不得再手写 css→物理（必须走 coords）
$vp = Join-Path $src "windows\env\useViewportGeom.ts"
Assert-True "uiScaleAt 不再手写 *scaleX+winOrigin" `
  (-not (Has-Pattern $vp 'cssX \* scaleX\.value \+ winOrigin'))

# 11) 落点判屏不得再手写 "CSS + 原点"（历史踩坑：漏乘缩放 → 判错屏）
$ov = Join-Path $src "windows\OverlayWindow.vue"
Assert-True "落点判屏走 coords（无 g.left 裸加）" `
  (-not (Has-Pattern $ov 'snapOrigin\.vx \+ g\.left'))

# 12) 拓扑快照唯一来源：前端只订阅 dpi-snapshot 一次（composable 内）
$mon = Join-Path $tauri "core\sys\monitors.rs"
Assert-True "快照订阅在 composable 内（非模块级副作用）" `
  ((Has-Pattern $vp 'subscribeWindowEvent<DpiSnapshot>') -and
   (Has-Pattern $mon 'topology_snapshot_json'))

# 13) 确认唯一入口：窗口重抓并回确认链后，不得再有第二个确认入口（两条异步链
#     同时在途 = 暂存帧/完成态互相覆盖的入口）
$dupEntry = @()
Get-ChildItem $src -Recurse -Include *.ts, *.vue | ForEach-Object {
  $h = Select-String -Path $_.FullName -Pattern 'function confirmWindow|confirmWindow\(|confirmWindow:'
  foreach ($x in $h) { $dupEntry += ("{0}:{1}" -f $_.Name, $x.LineNumber) }
}
Assert-True "确认唯一入口（无 confirmWindow 第二入口）" ($dupEntry.Count -eq 0) ($dupEntry -join ", ")

# 14) 确认入口先问状态表（许可判定先于任何 await / 几何改写）
$permCount = (Select-String -Path $flow -Pattern 'if \(!confirmPermitted\(\)\) return;').Count
$tableAsked = (Has-Pattern $flow 'const next = nextStage\(stage\.value, \{ type: "confirm" \}\);')
Assert-True "确认入口先问状态表" (($permCount -ge 1) -and $tableAsked) "confirmPermitted=$permCount 表查询=$tableAsked"

# 15) 唤醒层取消必须被表允许（✕ 在底层等价 Esc；表缺项会让 ✕ 静默失效）
$machine = Join-Path $src "windows\session\sessionMachine.ts"
$readyBlock = [regex]::Match((Get-Content $machine -Raw), 'ready:\s*\{(?<body>[^}]*)\}').Groups['body'].Value
Assert-True "唤醒层取消不再被表忽略" ($readyBlock -match 'cancel:') "ready 块缺 cancel"

# 16) 会话状态唯一写入口（第 3 步）：不得再直接写 confirmed/phase/confirming；
#     复位/收口必须吊销在途认领号（revokeClaims / enterStage 自增）
$directWrites = (Select-String -Path $flow -Pattern 'confirmed\.value = |phase\.value = |confirming\.value = ').Count
$claimRelease = (Select-String -Path $flow -Pattern 'revokeClaims\(\)|enterStage\("ready"\)').Count
Assert-True "状态唯一写入口（无直接写 confirmed/phase）" ($directWrites -eq 0) "直接写次数=$directWrites"
Assert-True "取消/收口释放确认认领" ($claimRelease -ge 3) "吊销/复位次数=$claimRelease"

# 17) 在途确认链带退场检查点（每个 await 后凭"认领号"自检，被会话接管就退场）
$chainAlive = (Select-String -Path $flow -Pattern 'chainAlive\(claim\)').Count
Assert-True "在途确认链凭认领号退场（消 ABA）" `
  (($chainAlive -ge 3) -and (Has-Pattern $flow 'function chainAlive\(claim: number\)')) `
  "chainAlive(claim) 调用=$chainAlive"

# 18) 后→前高频流的生命周期 = 页面生命周期，不得按会话清空（旧假设"页面会 reload"
#     过期 → 第二个会话起整场收不到成品图放置 rect，done 态几何/平移失效）
$wm = Join-Path $tauri "window_manager.rs"
$ss = Join-Path $tauri "sync_streams.rs"
$noSessionClear = -not (Has-Pattern $wm 'sync_streams::clear\(\)')
$pubClearGone = -not (Has-Pattern $ss 'pub fn clear\(\)')
Assert-True "高频流不按会话清空（通道=页面生命周期）" `
  ($noSessionClear -and $pubClearGone) `
  "window_manager 仍有 clear 调用=$(-not $noSessionClear) / sync_streams 仍导出 clear=$(-not $pubClearGone)"

# 19) Enter = 确认（2026-12-09 用户要求）且**不是第二条确认路径**：键盘只做派发，
#     落点仍是会话域的 confirmKey → confirmSelection（表驱动闸门）。若有人把确认
#     逻辑直接写进键盘处理，这里会失配。
$hk = Join-Path $src "windows\session\useHotkeys.ts"
$hasEnter = (Has-Pattern $hk 'e\.key === "Enter"') -and (Has-Pattern $hk 'ctx\.onConfirmKey\(\)')
$hasDispatch = (Has-Pattern $flow 'async function confirmKey') -and
  (Has-Pattern $flow 'if \(captureMode\.value === "window"\)') -and
  (Has-Pattern $flow 'await confirmSelection\("window"\)')
Assert-True "Enter 确认走唯一入口（键盘只派发）" ($hasEnter -and $hasDispatch) `
  "hotkeys Enter=$hasEnter / confirmKey 派发=$hasDispatch"

# 20) 模式切换走状态表 + 唯一武装动作（2026-12-09 用户裁定：点对应截图工具 =
#     重置到该模式唤醒态；只在"唤醒态且模式未变（刚唤醒）"时免重置）
$sel = Join-Path $src "windows\capture\useSelection.ts"
$modeByTable = (Has-Pattern $sel 'nextStage\(st, \{ type: "mode\.set", mode: m \}\)') -and
  (Has-Pattern $sel 'function armMode') -and
  (Has-Pattern $sel 'if \(st !== "ready"\) await resetToEdit\(\);') -and
  (-not (Has-Pattern $sel 'st === "ready" && m === captureMode\.value')) -and
  (Has-Pattern $flow 'function resetToEditInner')
Assert-True "模式切换走表 + 唯一武装动作（无'同模式免重置'捷径）" $modeByTable

# 23) S1 呈现路径合一：成品图/边框只走唯一合成路径，形状不再决定呈现载体；
#     前端不再保留任何选区/成品图装饰框（防回归到 surface 烘焙或 DOM 框）。
$hdr = Join-Path $tauri "hdr_layer.rs"
Assert-True "S1 无按形状分派的呈现载体（无 surface_owns_result/fg_active/烘焙）" `
  ((-not (Has-Pattern $hdr 'surface_owns_result')) -and
   (-not (Has-Pattern $hdr 'fg_active')) -and
   (-not (Has-Pattern $hdr 'bake_content_surface')))
Assert-True "S1 边框唯一画源在后端（ShapeSd 距离场 + 前端无装饰框 DOM/CSS）" `
  ((Has-Pattern $hdr 'Texture2D<float> ShapeSd : register\(t2\)') -and
   (Has-Pattern $overlay 'class="sel-frame"') -eq $false -and
   (Has-Pattern $overlay 'free-result-frame') -eq $false -and
   (Has-Pattern $overlay 'class="free-frame"') -eq $false)

# 21) 指针三条显式分支：窗口"点一下"才确认（拖拽不算点击）、全屏单击即截
$ptr = (Has-Pattern $sel 'let winClickAt') -and
  (Has-Pattern $sel 'const CLICK_SLOP') -and
  (Has-Pattern $sel 'winClickAt = \{ x: e\.clientX, y: e\.clientY \}') -and
  (Has-Pattern $sel 'if \(captureMode\.value === "fullscreen"\)')
Assert-True "指针三显式分支 + 窗口点击阈值" $ptr

# 22) 顶部工具点击不被入口吃掉（同模式也要发意图）
$topbar = Join-Path $src "windows\components\TopBar.vue"
Assert-True "同模式点击也发意图（无静默丢弃）" `
  (-not (Has-Pattern $topbar 'if \(s !== props\.shape\)'))

# 24-b) 单一会话代际：确认链、HDR 放置动画、后端显示命令共用同一个号
#      （旧 hdrEpoch + placeAnimGen 两套号已收编；displayGen 语义不同、保留独立）
$epochFile = Join-Path $src "windows\session\sessionEpoch.ts"
Assert-True "单一会话代际（无 hdrEpoch/placeAnimGen 二号）" `
  ((Test-Path $epochFile) -and
   -not (Has-Pattern $flow 'bumpHdrEpoch|placeAnimGenBox') -and
   -not (Has-Pattern $overlay 'placeAnimGenBox') -and
   (Has-Pattern $flow 'claim !== sessionEpoch\(\)'))

# 24) 窗口捕获不得退化成"唤起快照裁剪"（那条路径会带上挡在窗口前面的其他窗口）：
#     窗口会话必须保留上一帧（stale）供静止/被遮挡窗口复用，且池 3 缓冲。
$wgc = Join-Path $tauri "core\capture\wgc.rs"
$staleFix = (Has-Pattern $wgc 'stale: Mutex<Option<SendFrame>>') -and
  (Has-Pattern $wgc 'WINDOW_FRESH_WAIT_MS') -and
  (Has-Pattern $wgc '窗口静止/被遮挡：无新帧，复用上一帧') -and
  (Has-Pattern $wgc '3 帧缓冲')
Assert-True "窗口静止/被遮挡时复用上一帧（不退化成屏捕裁剪）" $staleFix

# 25) 显示层重映射不再用固定等待（竞态改号）：remap 早到 → 暂存覆盖，由 place 按
#     同一会话代际挂接；异代际丢弃。禁止再出现 15ms 轮询等待。
$cmd = Join-Path $tauri "commands\mod.rs"
Assert-True "重映射竞态按号挂接（无固定等待）" `
  ((Has-Pattern $cmd 'PENDING_REMAP') -and
   (Has-Pattern $cmd '放置期间到达的覆盖补挂') -and
   (-not (Has-Pattern $cmd '放置缓存竞态等待')) -and
   (Has-Pattern $hdr '暂存的重映射随 Result 挂接'))

# 26) 档位指示器唯一实现（S8）：标注样式档位 + 设置页标签共用 v-seg-pill；
#     指示器只动 transform（禁止 left/width 过渡 = 布局抖动），位置由实测得出。
$segPill = Join-Path $src "motion\segPill.ts"
$panels = Join-Path $src "windows\annotate\StylePanel.vue"
$settings = Join-Path $src "windows\SettingsWindow.vue"
$segCount = (Select-String -Path $panels -Pattern 'v-seg-pill').Count
Assert-True "档位指示器唯一实现（真实宽度·圆角不缩放）" `
  ((Test-Path $segPill) -and
   (Has-Pattern $segPill 'export const vSegPill') -and
   # 禁止 scaleX 拉伸：横向缩放会把圆角拉成斜边（实机"手绘四边形"根因）
   (-not (Has-Pattern $segPill 'style\.transform = `translate\([^)]*\) scaleX')) -and
   (-not (Has-Pattern $segPill 'scaleX\(\$\{')) -and
   (Has-Pattern $segPill 'pill\.style\.width') -and
   (Has-Pattern $segPill 'MutationObserver') -and
   (Has-Pattern $segPill 'ResizeObserver') -and
   (Has-Pattern (Join-Path $src "motion\motion.css") 'width var\(--m-dur-base\)') -and
   # 外观只能来自样式表：指令不得内联写 background / border-radius / cssText
   (-not (Has-Pattern $segPill 'background|border-radius|cssText')) -and
   ($segCount -ge 8) -and
   # 顶部功能条三个模式按钮也走同一指示器（用户 2026-12-09：顶部工具栏要统一左右移动）
   (Has-Pattern (Join-Path $src "windows\components\TopBar.vue") 'v-seg-pill') -and
   # 设置页所有**互斥**档位组（.seg）都走同一指示器；多选（.fmt-opts）保持 .on、不挂
   ((Select-String -Path $settings -Pattern 'class="seg" v-seg-pill').Count -ge 5) -and
   (Has-Pattern $settings 'class="fmt-opts"') -and
   (-not (Has-Pattern $settings 'class="fmt-opts" v-seg-pill')) -and
   (Has-Pattern $settings 'fmt-chip') -and
   (Has-Pattern $settings 'fmt-tick') -and
   (Has-Pattern $settings 'aria-pressed') -and
   # 「截图延迟」已删除：不得回潮（配置/倒计时遮罩/触发分支一并移除）
   (-not (Has-Pattern (Join-Path $src "windows\SettingsWindow.vue") 'captureDelayMs|DELAY_STEPS')) -and
   (-not (Has-Pattern (Join-Path $tauri "core\config.rs") 'capture_delay_ms')) -and
   # 设置页标签页**保留自己那套**（它是用户认可的"节奏参照物"；2026-12-09 曾试图
   # 换成同一指令，结果把参照物改坏 → 已回退。新控件才用 v-seg-pill）
   (Has-Pattern $settings 'pillStyle'))

# 27) D18/D19：选区命中唯一来源 = 后端 edge_hint zone（u8 枚举，仅变化时发）；
#     前端只做 枚举→CSS cursor/拖拽侧 映射，不再按外接框复算命中；后端不得再
#     SetCursor/AttachThreadInput 与 WebView 竞争（单一光标写者）。
$edgeHint = Join-Path $tauri "core\edge_hint.rs"
$zoneFix =
  (Has-Pattern $sel 'function zoneToSide') -and
  (Has-Pattern $sel 'subscribeWindowEvent<number>\("selection-zone"') -and
  (Has-Pattern $sel 'function hitSel') -and
  (-not (Has-Pattern $sel 'Math\.abs\(px - sel\.x\) <= EDGE')) -and
  (Has-Pattern $edgeHint 'pub fn zone_event\(') -and
  (Has-Pattern $edgeHint 'pub fn zone_clear_event\(') -and
  (Has-Pattern $hdr 'selection-zone') -and
  (Has-Pattern $hdr 'zone_clear_event\(s\.zone_published\)') -and
  (-not (Has-Pattern $hdr 'SetCursor\(Some|AttachThreadInput\('))
Assert-True "D18/D19 命中 zone 单源 + 光标单写者（无前端外接框命中/无 SetCursor 竞争）" $zoneFix

# 28) D20：自由形状显示/保存共用 freeSampledPoints（同一控制点+同一采样）；
#     样条句柄钳到 p0..p3 包围盒（防闭合/拐角越界尖刺）；收尾不再追加重复起点。
$freeFix =
  (Has-Pattern $sel 'function freeSampledPoints') -and
  (Has-Pattern $sel 'function freeSegment') -and
  (Has-Pattern $sel 'return freeSampledPoints\(freeClosed\.value\)') -and
  (Has-Pattern $sel 'return freeSampledPoints\(true\)') -and
  (-not (Has-Pattern $sel 'pts\.push\(\{ x: s\.x, y: s\.y \}\)')) -and
  (Has-Pattern $sel 'cl\(p1\[0\] \+') -and
  (Has-Pattern $sel 'cl\(p1\[1\] \+')
Assert-True "D20 自由形显示/保存同源 + 句柄钳制（无越界尖刺/重复起点）" $freeFix

# 29) D22：自由形距离带外哨兵 ±32（旧 ±2 哨兵 + 2px 边框环 → 外接框内整片
#     点亮，按 bbox 角度虚线 → 从中心向外放射的绿色直线）。
$mask = Join-Path $tauri "core\mask.rs"
$d22 =
  (Has-Pattern $mask 'from_f32\(32\.0\)') -and
  (Has-Pattern $mask 'from_f32\(-32\.0\)')
Assert-True "D22 自由形带外距离哨兵 ±32（放射线根除）" $d22

# 30) D23：手势自驱期 Shift 必须同帧生效——后端自读物理键态，并在 hole_rect
#     前做正方形/正圆约束（不再等前端松手 flush 终值）。
$gest = Join-Path $tauri "gestures.rs"
$d23 =
  (Has-Pattern $gest 'pub fn shift_down\(') -and
  (Has-Pattern $gest 'pub fn hole_rect_shifted\(') -and
  (Has-Pattern $gest 'fn constrain_square\(') -and
  (Has-Pattern $hdr 'hole_rect_shifted\(') -and
  (Has-Pattern $hdr 'crate::gestures::shift_down\(\)') -and
  # 手势不可用的回退路径 + 二次调整（resize）也须在 Shift 变化时立即推送几何
  (Has-Pattern $sel 'if \(!holeGestureActive\(\)\) scheduleHdrDim\(\)')
Assert-True "D23 手势自驱 Shift 即时生效（后端自读键态 + 等比约束）" $d23

# 31) D24：椭圆斜边(bbox 角内侧)拖动不得瞬间缩框——resize 以按下点位移为基准
#     （保留抓取偏移），不得把被拖边/角钉到指针绝对坐标。
$d24 =
  (Has-Pattern $sel 'const dx = px - o\.px') -and
  (Has-Pattern $sel 'const dy = py - o\.py') -and
  (Has-Pattern $sel 'const side = Math\.max\(Math\.abs\(x2 - x1\), Math\.abs\(y2 - y1\)\)') -and
  (Has-Pattern $sel 'const dirX = kx === 0') -and
  (-not (Has-Pattern $sel 'if \(k\.includes\("w"\)\) x1 = px'))
Assert-True "D24 椭圆斜边 resize 以位移为基准（不瞬间缩框/不反向）" $d24

# 32) D25：选区框与成品图框同色同宽同 alpha（edge_hint 常量，shader 颜色注入）；
#     基础 3px / 悬停 4px / alpha 1；6px 实/6px 空静态虚线；MASK_PAD 4；
#     自由形距离带罩住边框。
$d25 =
  (Has-Pattern $edgeHint 'BORDER_WIDTH_PX: f32 = 3\.0') -and
  (Has-Pattern $edgeHint 'HOVER_WIDTH_PX: f32 = 4\.0') -and
  (Has-Pattern $edgeHint 'BORDER_COLOR_LINEAR: \[f32; 3\] =') -and
  (Has-Pattern $edgeHint 'BORDER_ALPHA: f32 = 1\.0') -and
  (-not (Has-Pattern $edgeHint 'SELECTION_BORDER_WIDTH_PX')) -and
  (Has-Pattern $hdr 'edge_hint::BORDER_WIDTH_PX') -and
  (Has-Pattern $hdr 'edge_hint::BORDER_ALPHA') -and
  (Has-Pattern $hdr '__BORDER_RGB__') -and
  (Has-Pattern $hdr 'compile_shader\(&ps_src\(\)') -and
  (-not (Has-Pattern $hdr 'float3\(0\.392, 0\.571, 0\.254\)')) -and
  (-not (Has-Pattern $hdr '\[1\.0, shape as f32, 2\.0, 0\.6\]')) -and
  (Has-Pattern $hdr 'MASK_PAD: i32 = 4') -and
  (Has-Pattern $edgeHint 'DASH_ON_PX: f32 = 6\.0') -and
  (Has-Pattern $edgeHint 'DASH_PERIOD_PX: f32 = 12\.0') -and
  (Has-Pattern $mask 'x0 - 4\.0') -and
  (Has-Pattern $mask 'for dy in -3i64\.\.=3i64')
Assert-True "D25 选区/成品框同色常量注入 3px/α1/悬停4 + 6-6 静态虚线" $d25

# 33) D26：虚线相位走轮廓真实弧长——椭圆弧长表 + 自由多边形累积边长，光栅化
#     产出 f32 弧长纹理，PSMain t7 采样；不再用 bbox 角度×周长（斜边拉伸根源）。
$d26 =
  (Has-Pattern $mask 'pub fn rasterize_pair_arc\(') -and
  (Has-Pattern $mask 'struct EllipseArc') -and
  (Has-Pattern $mask 'fn free_sd_and_arc_f64\(') -and
  (Has-Pattern $mask 'fn contour_arc_fit_scale\(') -and
  (Has-Pattern $hdr 'mask_arc_tex') -and
  (Has-Pattern $hdr 'upload_r32_mask\(') -and
  (Has-Pattern $hdr 'ShapeArc : register\(t7\)') -and
  (Has-Pattern $hdr 'ShapeArc\.Load\(') -and
  (Has-Pattern $hdr 'S3DashCoordRect\(') -and
  (-not (Has-Pattern $hdr 'S3DashCoord\('))
Assert-True "D26 虚线等弧长（椭圆表/自由多边形周长 + t7 弧长纹理）" $d26

# 34) D27：边框色=工具栏主绿 #9ec07c（Rust 常量注入）+ 按所在屏 SDR 白锚定
#     （与 WebView SDR UI/取色胶囊同一规则）——不再只是改 hex 而不补 HDR 亮度域。
$d27 =
  (Has-Pattern $edgeHint 'BORDER_COLOR_LINEAR: \[f32; 3\] = \[0\.3419, 0\.5271, 0\.2016\]') -and
  (Has-Pattern $hdr 'fn border_ui_anchor\(') -and
  (Has-Pattern $hdr 'border_ui_anchor\(s, h\)') -and
  (Has-Pattern $hdr 'hint_cfg: \[edge_hint::HIT_BAND_PX, border_anchor, 0\.0, 0\.0\]') -and
  (Has-Pattern $hdr 'float3 bc = __BORDER_RGB__ \* max\(HintCfg\.y, 1\.0\)')
Assert-True "D27 边框#9ec07c + 所在屏 SDR 白锚定（与工具栏同亮度基准）" $d27

# 35) H3/H8：屏幕编号唯一来源 = Windows 显示器编号（display_num）；不得再按
#     物理布局阅读序另编一套（旧 layout_ordinals 已删）。
$monRs = Join-Path $tauri "core\sys\monitors.rs"
$layoutHits = @()
Get-ChildItem $tauri -Recurse -Filter *.rs | ForEach-Object {
  $h = Select-String -Path $_.FullName -Pattern 'layout_ordinals'
  foreach ($x in $h) { $layoutHits += ("{0}:{1}" -f $_.Name, $x.LineNumber) }
}
Assert-True "H3/H8 屏编号统一 Windows display_num（无 layout_ordinals 旧源）" `
  (($layoutHits.Count -eq 0) -and
   (Has-Pattern $monRs 'pub fn display_num\(') -and
   (Has-Pattern (Join-Path $tauri "core\save.rs") 'm\.display_num\(\)\.max\(1\)') -and
   (Has-Pattern (Join-Path $tauri "lib.rs") 'num: m\.display_num\(\)\.max\(1\)')) `
  ($layoutHits -join ", ")

# 36) H7：plan 无状态——useDisplayPlan 意图全部必填（无默认参数/无可选字段、
#     无已撤销的 screenView）；Rust Intent 不再派生 Default（构造必须写齐字段）。
$planTs = Join-Path $src "windows\display\useDisplayPlan.ts"
$planSrc = Get-Content $planTs -Raw
$intentBlock = [regex]::Match($planSrc, 'export interface PlanIntent \{(?<body>[\s\S]*?)\n\}').Groups['body'].Value
$intentOptional = $intentBlock -match '\w\?:'
$refreshDefault = Has-Pattern $planTs 'intent: PlanIntent = \{\}'
$displayRs = Get-Content (Join-Path $tauri "core\display.rs") -Raw
$intentDeriveDefault = [regex]::IsMatch($displayRs, '#\[derive\([^\)]*Default[^\)]*\)\]\s*pub struct Intent')
Assert-True "H7 useDisplayPlan 意图必填（PlanIntent 无可选字段 / refresh 无默认参数）" `
  ((($planSrc -match 'export interface PlanIntent') -and -not $intentOptional) -and
   -not $refreshDefault -and -not (Has-Pattern $planTs 'screenView') -and
   -not $intentDeriveDefault) `
  "可选字段=$intentOptional refresh默认=$refreshDefault"

# 37) H2：plan 随会话/阶段复位而作废（不得复用上一场 plan 作为"已就绪"），
#     renderByPlan 先重算再渲染（不再要求旧 plan 先存在）。
Assert-True "H2 plan 复位 + 渲染前重算（无旧会话 plan 残留）" `
  ((Has-Pattern $planTs 'function reset\(\)') -and
   (Has-Pattern $overlay 'resetDisplayPlan\(\)') -and
   (Has-Pattern $overlay 'async function renderByPlan\(\)') -and
   -not (Has-Pattern $overlay 'if \(!displayPlan\.value \|\| !confirmed\.value\) return;'))

# 38) H1：viewMode 由 plan.view 派生（唯一来源），用户选择仅写 viewIntent
#     （未选=null）作为后端 plan 意图；前端不得再按 monitors/内容来源推导或写
#     视图（旧「内容来源屏 × 落点屏」模型已按 06 §1/§2 裁定废止）。
#     窗口模式同样走 region_resolve 建立 plan（无跳过决议的分叉）。
$stage4Ts = Join-Path $src "windows\annotate\useStage4.ts"
$flowSrc = Get-Content $flow -Raw
$windowSkipResolve = [regex]::IsMatch(
  $flowSrc,
  'if \(shapeForBackend !== "window"\) \{[\s\S]{0,200}?invoke<[\s\S]{0,120}?"region_resolve"'
)
Assert-True "H1 视图唯一来源 = plan.view（viewMode 派生 / viewIntent 意图 / 无本地默认推导 / 窗口模式也建 plan）" `
  ((Has-Pattern $overlay 'const viewMode = computed<"hdr" \| "sdr">\(\(\) => displayPlan\.value\?\.view \?\? "sdr"\)') -and
   (Has-Pattern $overlay 'view: viewIntent\.value') -and
   -not (Has-Pattern $overlay 'viewMode\.value\s*=(?!=)') -and
   -not (Has-Pattern $overlay 'viewTouched') -and
   -not (Has-Pattern $overlay 'setResultScreenHdr') -and
   (Has-Pattern $stage4Ts 'viewIntent = ref<PreviewViewMode \| null>\(null\)') -and
   -not (Has-Pattern $flow 'viewMode\.value\s*=(?!=)') -and
   -not (Has-Pattern $flow 'setResultScreenHdr') -and
   -not $windowSkipResolve) `
  "本地视图写=$([bool](Has-Pattern $flow 'viewMode\.value\s*=(?!=)')) window跳过region_resolve=$windowSkipResolve"

# 39) D39/D40：逐屏独立 UI 管理唯一来源 = ScreenUi 帧（屏逻辑空间 +
#     屏自己 scale + windowScale 仅坐标桥）；不得再有 devicePixelRatio/2
#     全局 CSS 基准；组件不得各自 uiScaleAt 点查乘系数。
$screenUi = Join-Path $src "windows\env\screenUi.ts"
$screenUiSrc = Get-Content $screenUi -Raw -ErrorAction SilentlyContinue
$screenUiOk =
  (Test-Path $screenUi) -and
  ($screenUiSrc -match 'export function makeScreenUi') -and
  ($screenUiSrc -match 'place\(box: Rect\)') -and
  ($screenUiSrc -match 'toLogical\(box: Rect\)') -and
  ($screenUiSrc -match 'clampToWork') -and
  -not ($screenUiSrc -match 'devicePixelRatio\s*/\s*2|windowDPR')
Assert-True "D39/D40 逐屏帧 screenUi 唯一模型（无 devicePixelRatio/2 全局基准）" $screenUiOk `
  "makeScreenUi=$([bool]($screenUiSrc -match 'export function makeScreenUi'))"

$badScale = @()
Get-ChildItem $src -Recurse -Include *.ts, *.vue | ForEach-Object {
  if ($_.FullName -match '\\env\\useViewportGeom\.ts$' -or $_.FullName -match '\\env\\screenUi\.ts$') { return }
  $h = Select-String -Path $_.FullName -Pattern 'uiScaleAt\s*\('
  foreach ($x in $h) { $badScale += ("{0}:{1}" -f $_.Name, $x.LineNumber) }
}
Assert-True "逐屏缩放不再由组件 uiScaleAt 点查（唯一 ScreenUi 帧）" ($badScale.Count -eq 0) ($badScale -join ", ")
Assert-True "逐屏帧唯一提供者（screenUiOf/screenUiAt/anchorScreenUi）" `
  ((Has-Pattern $geom 'function screenUiOf\(') -and
   (Has-Pattern $geom 'function screenUiAt\(') -and
   (Has-Pattern $geom 'function anchorScreenUi\('))

$noticeHost = Join-Path $src "components\NoticeHost.vue"
$invPanel = Join-Path $src "windows\components\InvPanel.vue"
Assert-True "D39 NoticeHost 消费逐屏 placement（无 viewport fixed 自算）" `
  ((Has-Pattern $noticeHost 'placement') -and
   (Has-Pattern $noticeHost 'scale\(\$\{props\.placement\.scale\}\) translate\(-50%, -100%\)') -and
   -not (Has-Pattern $noticeHost 'position:\s*fixed') -and
   -not (Has-Pattern $noticeHost 'bottomOffset|hostStyle|52vw'))
Assert-True "D40 InvPanel 锚定落点屏帧（无 fixed right/bottom 视口自算）" `
  ((Has-Pattern $invPanel 'placement') -and
   (Has-Pattern $invPanel 'scale\(\$\{p\.scale\}\) translate\(-100%, -100%\)') -and
   -not (Has-Pattern $invPanel 'position:\s*fixed') -and
   -not (Has-Pattern $invPanel 'right:\s*16px|bottom:\s*72px') -and
   -not (Has-Pattern $invPanel '80vw|50vh|52vw'))

# 40) B1：窗口保存/复制与选区同一条链——窗口帧源 = WINDOW_FRAME_TAKE raw f16，
#     PNG 映射/最终域按 plan（D32）；不得回退到暂存 mapped 8-bit PNG 捷径或旧窗口
#     PNG/JXR/TIFF 独立构建路径。
$saveRs = Join-Path $tauri "core\save.rs"
Assert-True "B1 窗口保存/复制走统一链（WINDOW_FRAME_TAKE raw f16 / 无暂存 PNG 捷径）" `
  ((Has-Pattern $saveRs 'fn raw_frame_for_save\(') -and
   (Has-Pattern $saveRs 'window_frame_take\(\)') -and
   -not (Has-Pattern $saveRs 'window_take_png') -and
   -not (Has-Pattern $saveRs 'fn build_window_') -and
   -not (Has-Pattern $saveRs 'bgra8_to_linear_f16') -and
   -not (Has-Pattern $cmd 'build_window_gated'))

# 41) B2：窗口模式部分映射禁用——单一判定源 partialMappingAllowed（工具栏 disabled、
#     事件守卫、跨屏可用性同读），强点/移除 disabled 仍被拒。
$toolbar = Join-Path $src "windows\annotate\Toolbar.vue"
Assert-True "B2 窗口部分映射禁用（单一判定源 + disabled + 强点守卫）" `
  ((Has-Pattern $stage4Ts 'export function partialMappingAllowed\(') -and
   (Has-Pattern $overlay 'partialMappingAllowed\(captureMode\.value\)') -and
   (Has-Pattern $flow 'partialMappingAllowed\(captureMode\.value\)') -and
   (Has-Pattern $overlay ':partial-allowed="partialAllowed"') -and
   (Has-Pattern $toolbar ':disabled="!partialAllowed"') -and
   (Has-Pattern $toolbar ':disabled="!crossPartialEnabled"') -and
   (Has-Pattern $flow 'if \(c === "partial" && !partialModeAllowed\.value\)') -and
   (Has-Pattern $flow 'if \(choice === "partial" && !partialModeAllowed\.value\)') -and
   (Has-Pattern $toolbar 'if \(c === "partial" && !props\.partialAllowed\)') -and
   (Has-Pattern $toolbar 'if \(choice === "partial" && !props\.crossPartialEnabled\)') -and
   -not (Has-Pattern $overlay 'partialAllowed\s*=\s*computed\(\(\) => captureMode\.value !== "window"\)'))

# 42) D41 全后端 hover：前端删除 winHover/win-frame/win-title/window_at_point/
#     window_at_cursor/queryWindowAt（不参与任何 hover 几何/框/标题/可见区域）；
#     后端唯一 hover 状态来自 hover.rs，遮挡/可见区域纯函数在 occlusion.rs，
#     标题原生纹理在 hdr_chrome.rs，有效 hole 唯一解析 + PSMain chrome 在 hdr_layer.rs。
$badHover = @()
Get-ChildItem $src -Recurse -Include *.ts, *.vue, *.css | ForEach-Object {
  $h = Select-String -Path $_.FullName -Pattern 'winHover|win-frame|win-title|window_at_point|window_at_cursor|queryWindowAt'
  foreach ($x in $h) { $badHover += ("{0}:{1}" -f $_.Name, $x.LineNumber) }
}
Assert-True "D41 前端无窗口 hover 几何/框/标题/查询（全后端统一）" ($badHover.Count -eq 0) ($badHover -join ", ")
$hoverRs = Join-Path $tauri "hover.rs"
$occRs = Join-Path $tauri "core\sys\occlusion.rs"
$chromeRs = Join-Path $tauri "hdr_chrome.rs"
Assert-True "D41 后端唯一 hover 来源（业界遮挡判据/可见区域/hover 状态/原生 chrome）" `
  ((Has-Pattern $occRs 'pub fn is_fully_opaque') -and
   (Has-Pattern $occRs 'pub fn visible_region') -and
   (Has-Pattern $hoverRs 'pub struct HoverSnapshot') -and
   (Has-Pattern $hoverRs 'fn snapshot_for') -and
   (Has-Pattern $hoverRs 'SetWinEventHook') -and
   (Has-Pattern $chromeRs 'pub unsafe fn render') -and
   (Has-Pattern $hdr 'fn effective_hole_spec') -and
   (Has-Pattern $hdr 'fn fill_hover_cb') -and
   (Has-Pattern $hdr 'SHAPE_REGION') -and
   -not (Has-Pattern $cmd 'pub async fn window_at_point') -and
   -not (Has-Pattern $cmd 'pub async fn window_at_cursor'))

# 43) D47：hover 亮暗过渡走同一 S2 遮罩体系（双遮罩槽 + CSDim 权重混合，不逐拍
#     重建）；与 hover 时间线/统一令牌曲线同源；动画期按 DWM 合成节拍定拍
#     （DwmFlush，修复 600fps 连发 Present 队列堆积/前半堵/性能高）。
Assert-True "D47 hover 亮暗过渡 + 合成节拍（双 mask 权重/统一曲线/DwmFlush/无逐拍重建）" `
  ((Has-Pattern $hdr 'mask2_tex') -and
   (Has-Pattern $hdr 'Mask2Tex : register\(t2\)') -and
   (Has-Pattern $hdr 'cov1 \* Param\.w \+ cov2 \* \(1\.0 - Param\.w\)') -and
   (Has-Pattern $hdr 'fn hover_dim_weight\(') -and
   (Has-Pattern $hdr 'fn hover_dim_curve\(') -and
   (Has-Pattern $hdr 'HoverAnimKind::Switch => cubic_bezier_ease\(crate::motion::EASE_STANDARD') -and
   (Has-Pattern $hdr 'HoverAnimKind::Enter => cubic_bezier_ease\(crate::motion::EASE_ENTER') -and
   (Has-Pattern $hdr 'HoverAnimKind::Leave => cubic_bezier_ease\(crate::motion::EASE_EXIT') -and
   (Has-Pattern $hdr 'hover_dim_w0') -and
   (Has-Pattern $hdr 'DwmFlush\(\)') -and
   -not (Has-Pattern $hdr 'hover_ease_out'))

# 44) D48：共享路径性能统一（非全屏补丁）——
#     ① 唤醒 hdr_layer 重建：进程级着色器字节码缓存 + 启动后台预热（不再每次唤醒 D3DCompile）；
$gpu = Join-Path $tauri "gpu_util.rs"
Assert-True "D48 着色器字节码进程级缓存 + 启动预热（hdr_layer/compose 共用）" `
  ((Has-Pattern $gpu 'fn compile_shader_cached\(') -and
   (Has-Pattern $gpu 'type ShaderByteCache = Mutex<HashMap') -and
   (Has-Pattern $hdr 'compile_shader_cached\("nana_hdr_vs"') -and
   (Has-Pattern $hdr 'fn warm_shader_cache\(') -and
   (Has-Pattern (Join-Path $tauri "compose.rs") 'compile_shader_cached\("nana_compose_ps"') -and
   (Has-Pattern (Join-Path $tauri "lib.rs") 'd48-shader-warm') -and
   -not (Has-Pattern $hdr 'compile_shader\(VS_SRC, s!\("VSMain"\), s!\("vs_5_0"\)\)\?') )
#     ② 采集预热统一策略：WGC 审计会话按用户光标策略建流 + 探针/抓帧让出协调
#        （消除静止屏「丢弃 latest→150ms 超时→降级 DXGI」与探针抢帧竞态）。
Assert-True "D48 WGC 统一光标策略 + 探针让出（无 150ms 超时/抢帧竞态路径）" `
  ((Has-Pattern $wgc 'static DESIRED_CURSOR: AtomicBool') -and
   (Has-Pattern $wgc 'pub fn set_cursor_policy\(') -and
   (Has-Pattern $wgc 'cursor: AtomicBool::new\(cursor\)') -and
   -not (Has-Pattern $wgc 'cursor: AtomicBool::new\(true\)') -and
   (Has-Pattern $wgc 'fn take_frame_probe\(') -and
   (Has-Pattern $wgc 'probe_abort') -and
   (Has-Pattern $wgc 'session\.probe_abort\.store\(true') -and
   (Has-Pattern $wgc 'let keep_stream = renewed && !got;') -and
   (Has-Pattern (Join-Path $tauri "core\capture\mod.rs") 'pub fn set_cursor_policy\('))
#     ③ 确认/呈现共享路径：remap 同键去重、D16 压暗渐入按 DWM 节拍、首帧直传上传。
Assert-True "D48 remap 去重 + D16 渐入定拍 + 首帧直传（动态 Result 仍 staging 异步）" `
  ((Has-Pattern $cmd 'struct SdrRemapKey') -and
   (Has-Pattern $cmd 'LAST_SDR_REMAP') -and
   (Has-Pattern $cmd '相同映射覆盖已在位') -and
   (Has-Pattern $hdr 'anim_on_hover \|\| fade_active') -and
   (Has-Pattern $hdr 'fn upload_img_direct\(') -and
   (Has-Pattern $hdr 'upload_img_direct\(&state\.ctx, &src') -and
   (Has-Pattern $hdr 'upload_img\(g, &tex, &img\.bytes'))

# 45) D49：提示条与标记工具栏同材质——NoticeHost 复用全局 .nahida-surface
#     （同表面/反光边/阴影栈与 --nahida-ink），不再用不透明纯色底；
#     严重级只在表面材质上叠语义 wash（不替换成旧淡色纯底，不硬编码颜色）。
$globalCss = Join-Path $src "styles\global.css"
Assert-True "D49 提示条与标记工具栏同源 .nahida-surface（严重级叠 wash，不用纯色底）" `
  ((Has-Pattern $noticeHost 'class="notice-host nahida-surface"') -and
   (Has-Pattern $noticeHost 'color:\s*var\(--nahida-ink\)') -and
   (Has-Pattern $noticeHost 'linear-gradient\(var\(--notice-wash\), var\(--notice-wash\)\)') -and
   (Has-Pattern $globalCss '--nahida-warning-wash:') -and
   (Has-Pattern $globalCss '--nahida-success-wash:') -and
   -not (Has-Pattern $noticeHost 'rgba\(') -and
   -not (Has-Pattern $noticeHost 'var\(--nahida-surface-solid\)'))

# 46) D50：确认前奏的「同义映射」不再重复识别+上传——去重键登记**实际生效**的
#     逐屏映射决定（判定/覆盖收敛结果），早期无覆盖的放置与随后同义覆盖的 remap
#     逐值相等即跳过（共享路径；不改任何映射/显示语义）。
Assert-True "D50 有效映射决定去重（同义覆盖跳过重复识别+上传）" `
  ((Has-Pattern (Join-Path $tauri "core\snapshot.rs") 'pub\(crate\) fn map_blocks_to_linear_ex\(') -and
   (Has-Pattern (Join-Path $tauri "core\snapshot.rs") 'mapped: Some\(matches!\(map\.kind, FrameKind::Hdr\)\)') -and
   (Has-Pattern $cmd 'fn build_mapped_display_ex\(') -and
   (Has-Pattern $cmd 'let Some\(\(img, eff\)\) = build_mapped_display_ex') -and
   (Has-Pattern $cmd '放置期间到达的覆盖与当前映射相同') -and
   (Has-Pattern $cmd 'overrides: Some\(eff\)') -and
   (Has-Pattern $cmd 'sc\.spawn\(\|\| data\.clone\(\)\)') -and
   (Has-Pattern $cmd 'effective_remap_key_matches_same_mapping_request'))

# 47) D51：全屏过渡动画中段卡（边框缩放过渡触发 ShapeVisual 尺寸动画 → DWM 一次
#     60–90ms 停顿；窗口 1:1 平移无尺寸变化故顺）。矩形缩放过渡改走廉价边框层：
#     4 边固定厚度 sprite（仅 Offset + 沿长度一维 Scale，线宽恒 3px）+ 4 角固定半径
#     实心弧角 ShapeVisual（静态几何，仅 Offset 平移），不发起任何 ShapeVisual
#     几何 Size/CornerRadius 或 shape Scale 尺寸动画；终态隐藏廉价层、由现有边框
#     按终态几何精确显示（终态像素一致）。1:1 平移路径保持原样（place_uses_cheap_border）。
Assert-True "D51 矩形缩放过渡走廉价边框层（边 sprite 1D Scale + 固定半径弧角，无 ShapeVisual 尺寸动画）" `
  ((Has-Pattern $hdr 'struct CheapBorder') -and
   (Has-Pattern $hdr 'fn place_uses_cheap_border\(') -and
   (Has-Pattern $hdr 'fn cheap_border_parts_at\(') -and
   (Has-Pattern $hdr 'fn quarter_ring_points\(') -and
   (Has-Pattern $hdr 'fn cheap_border_animate\(') -and
   (Has-Pattern $hdr 'fn cheap_border_hide\(') -and
   (Has-Pattern $hdr 'fn cheap_frame_plan\(') -and
   (Has-Pattern $hdr 'cb\.edges\[i\]\.StartAnimation\(&HSTRING::from\("Scale"\)') -and
   (Has-Pattern $hdr 'cheap_border_hide\(cb\);') -and
   (Has-Pattern $hdr 'SetIsStrokeNonScaling\(true\)') -and
   (Has-Pattern $hdr 'Rect 廉价边框（4 边 sprite 1D Scale\+Offset') -and
   (Has-Pattern $hdr 'cheap_border_only_for_scaling_transitions') -and
   (Has-Pattern $hdr 'cheap_border_parts_tile_ring_and_keep_3px_thickness'))

# 48) D52：窗口确认亮区保持到结果接管——window_capture_confirm 不再在点击瞬间
#     clear_hover（hover 状态/hole 保持，监听由 suspend 停止更新），由结果就位后
#     同一批命令/同一帧的 Stage(Annotate) 交接清 hover + 清亮暗过渡态；失败/取消
#     走 hover::resume 原样恢复。
$cmdRaw = Get-Content -Raw -Encoding UTF8 $cmd
$hdrRaw = Get-Content -Raw -Encoding UTF8 $hdr
$confirmFn = ([regex]::Match($cmdRaw, '(?s)fn window_capture_confirm_impl\(.*?\n\}\r?\n\r?\n/// 取回窗口成品图')).Value
$annotateFn = ([regex]::Match($hdrRaw, '(?s)if entering_annotate \{.*?let _ = refresh_effective_hole\(s\);')).Value
Assert-True "D52 窗口确认亮区保持到结果接管（点击不 clear_hover；Annotate 交接清 hover 过渡态）" `
  (($confirmFn -match 'crate::hover::suspend\(\);') -and
   -not ($confirmFn -match 'crate::hdr_layer::clear_hover\(\);') -and
   (Has-Pattern $hdr 'fn hover_watch_hold\(') -and
   (Has-Pattern $hdr 'if hover_watch_hold\(s\)') -and
   ($annotateFn -match 'had_hover_dim') -and
   ($annotateFn -match 's\.hover = None;') -and
   (Has-Pattern $hdr 'had_hover_dim_reset'))

# 49) D53：椭圆/自由形缩放过渡也走廉价边框（变换-only）——椭圆 128 段固定 3px
#     厚精灵段（弦逼近，静态旋转角，仅 Offset+长度 1D Scale）；自由形 = 偏移多边形
#     每边一段 + 顶点固定 1.5 半径圆角连接点（静态圆几何，仅 Offset）；1:1 平移仍
#     保持现 ShapeVisual 路径；终态隐藏廉价层由现边框按终态几何精确恢复。
Assert-True "D53 椭圆/自由形缩放过渡走廉价边框层（段精灵 1D Scale+Offset/连接点，无几何动画）" `
  ((Has-Pattern $hdr 'const CHEAP_ELLIPSE_SEGS: usize = 128') -and
   (Has-Pattern $hdr 'fn cheap_ring_points\(') -and
   (Has-Pattern $hdr 'fn cheap_ring_plan\(') -and
   (Has-Pattern $hdr 'fn cheap_frame_plan\(') -and
   (Has-Pattern $hdr 'fn cheap_border_ensure_segs\(') -and
   (Has-Pattern $hdr 'fn cheap_border_ensure_dots\(') -and
   (Has-Pattern $hdr 'fn cheap_border_set_ring_pose\(') -and
   (Has-Pattern $hdr 'fn cheap_border_animate_ring\(') -and
   (Has-Pattern $hdr '1 if cheap_on =>') -and
   (Has-Pattern $hdr '2 if cheap_on =>') -and
   (Has-Pattern $hdr 'cheap_border_ellipse_segments_follow_ring_and_scale') -and
   (Has-Pattern $hdr 'cheap_border_free_segments_follow_offset_polygon_and_joins'))

# 50) 完成态浮层按钮必须可点击：根节点 pointerdown 不得在 UI 浮层上开始平移并捕获
#     pointer（否则 pointerup 落到 root，click 不触发 → 保存/复制/设置/HDR 等全部失效）。
#     同时快速截屏（连拍）无用户 M 档，必须按全不映射 + 最终域判定，HDR 内容才能出勾选的
#     HDR 容器（旧实现 HDR→全映射→永远只 PNG）。
$sel = Join-Path $src "windows\capture\useSelection.ts"
$burst = Join-Path $tauri "core\burst.rs"
$selRaw = Get-Content -Raw -Encoding UTF8 $sel
$burstRaw = Get-Content -Raw -Encoding UTF8 $burst
Assert-True "完成态 UI 浮层 pointerdown 不触发根平移；快速截屏按全不映射出 HDR 格式" `
  (($selRaw -match [regex]::Escape('if (tgt?.closest(MIDDLE_PAN_BLOCK_SELECTOR)) return;')) -and
   (Has-Pattern $sel '\.anno-toolbar') -and
   (Has-Pattern $burst 'let mapping_tier = crate::core::display::MapMode::None') -and
   -not ($burstRaw -match 'mapping_tier = if kind == crate::core::hdr::tonemap::FrameKind::Hdr'))

# 51) F 绑定**生效映射档**：全映射只对应 HDR 内容以 SDR 看（或落 SDR 屏）；HDR 预览和
#     SDR 内容不映射。否则 HDR 预览下保存会被误裁剪成仅 PNG（2026-12-17 用户反馈）。
$dispCore = Join-Path $tauri "core\display.rs"
$saveCore = Join-Path $tauri "core\save.rs"
$dispRaw = Get-Content -Raw -Encoding UTF8 $dispCore
$saveRaw = Get-Content -Raw -Encoding UTF8 $saveCore
$flowRaw = Get-Content -Raw -Encoding UTF8 $flow
Assert-True "保存格式 F 只取生效映射档（HDR 预览/SDR 内容不映射；全映射仅 HDR→SDR）" `
  ($dispRaw.Contains('let effective_here = content_hdr && (v_here == View::Sdr || !s.hdr);') -and
   $dispRaw.Contains('let png_mapped = content_hdr && out.iter().any(|s| s.mapping != MapMode::None);') -and
   $dispRaw.Contains('if s.mapping_effective {') -and
   $saveRaw.Contains('if s.mapping_effective {') -and
   $saveRaw.Contains('fn effective_screen_overrides(&self)') -and
   $saveRaw.Contains('let overrides = plan.effective_screen_overrides();') -and
   $saveRaw.Contains('fn domain_base_no_map(') -and
   $saveRaw.Contains('mapping: Some((false, false))') -and
   $saveRaw.Contains('#[serde(default = "default_mapping_effective")]') -and
   $flowRaw.Contains('mappingEffective: s.mappingEffective') -and
   -not ($dispRaw -match 'mapping_tier_of\(out\.iter\(\)\.map\(\|s\| s\.mapping\)\)'))

# 52) 设置「保存 → 分类规则」标签/输入必须真正落盘：SettingsPatch 有 subfolder_template，
#     ConfigState::update 必须消费它（2026-12-17 用户反馈标签点击没反应）。
$cfgRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "core\config.rs")
$settingsVue = Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\SettingsWindow.vue")
Assert-True "分类规则 subfolderTemplate 被 update_settings 应用并落盘" `
  ($cfgRaw.Contains('if let Some(subfolder_template) = patch.subfolder_template {') -and
   $cfgRaw.Contains('s.subfolder_template = subfolder_template;') -and
   $settingsVue.Contains('patchSettings({ subfolderTemplate: v })') -and
   $settingsVue.Contains('<TemplateEditor'))

# 53) 快速截屏（连拍）保存格式独立设置：默认 PNG-only（省空间）；普通截图 hdrFormats 不受影响；
#     连拍 worker 只读 burst_formats（预建目录/格式门控/编码），设置页有独立多选。
Assert-True "快速截屏使用独立 burstFormats（默认只 PNG，普通截图格式不受影响）" `
  ($cfgRaw.Contains('pub burst_formats: HdrFormats,') -and
   $cfgRaw.Contains('if let Some(burst_formats) = patch.burst_formats {') -and
   $cfgRaw.Contains('s.burst_formats = if burst_formats.any() {') -and
   $burstRaw.Contains('precreate_burst_dirs(&root, cfg.burst_formats, true)') -and
   $burstRaw.Contains('SaveFormats::from(job.cfg.burst_formats)') -and
   -not $burstRaw.Contains('job.cfg.hdr_formats') -and
   $settingsVue.Contains('toggleBurstFormat(') -and
   $settingsVue.Contains('settings.burstFormats[f.key]'))

# 54) 命名统一模板编辑器：胶囊 + 预览 + 字面花括号转义；分类共用内置变量；无正则子系统。
Assert-True "命名统一模板编辑器（胶囊/预览/字面花括号；无正则子系统）" `
  (-not $cfgRaw.Contains('name_regex') -and
   -not $settingsVue.Contains('nameRegex') -and
   -not $saveRaw.Contains('name_regex') -and
   $settingsVue.Contains('<template #preview>') -and
   $settingsVue.Contains('filenamePreview') -and
   $settingsVue.Contains(':tokens="NAME_TOKENS"') -and
   $saveRaw.Contains('pub fn preview_filename(template: &str) -> String') -and
   (Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\components\TemplateEditor.vue")).Contains('pill.dataset.token = key;') -and
   (Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\components\TemplateEditor.vue")).Contains('.replace(/\{/g, "{{")') -and
   (Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\components\TemplateEditor.vue")).Contains('usedKeys.includes(t.key)') -and
   (Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\components\TemplateEditor.vue")).Contains('refreshUsedTokens();') -and
   (Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\components\TemplateEditor.vue")).Contains(':class="{ used: usedKeys.includes(t.key) }"') -and
   $settingsVue.Contains('installHoverTip()') -and
   (Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\OverlayWindow.vue")).Contains('installHoverTip(') -and
   (Get-Content -Raw -Encoding UTF8 (Join-Path $src "styles\global.css")).Contains('.nahida-hover-tip') -and
   $settingsVue.Contains('::-webkit-scrollbar-thumb') -and
   $saveRaw.Contains('屏幕截图_{:04}-{:02}-{:02}_{:02}{:02}{:02}') -and
   $cfgRaw.Contains('filename_template: "屏幕截图_{日期}_{时间}".to_string()'))

# 55) 设置页提权重启：ShellExecuteW runas → --elevate-relaunch 子进程等旧实例退出
#     （释放单实例互斥体）→ 正常启动；系统页有按钮，已是管理员时禁用。
$cmdRaw = Get-Content -Raw -Encoding UTF8 $cmd
$mainRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "main.rs")
Assert-True "设置页提权重启（UAC runas + 等旧实例退出 + 已管理员禁用）" `
  ($cmdRaw.Contains('pub fn restart_as_admin(app: tauri::AppHandle) -> Result<(), String>') -and
   $cmdRaw.Contains('w!("runas")') -and
   $mainRaw.Contains('--elevate-relaunch') -and
   $mainRaw.Contains('WaitForSingleObject(h, 15000)') -and
   $settingsVue.Contains('invoke("restart_as_admin")') -and
   $settingsVue.Contains('restartAsAdmin') -and
   $settingsVue.Contains('提权重启'))

# 56) 外接显卡 WGC 设备丢失恢复：缓存设备健康检查 + 首建失败清坏设备 +
#     预热失败立即失效缓存 + 首次抓帧失败重建重试一次（不直接掉 DXGI）。
$wgcRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "core\capture\wgc.rs")
$hotkeyRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "hotkey_win.rs")
$libRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "lib.rs")
Assert-True "外接显卡 WGC 设备丢失恢复（健康检查/失效缓存/首次抓帧重建重试）" `
  ($wgcRaw.Contains('.GetDeviceRemovedReason().is_ok()') -and
   $wgcRaw.Contains('capture_fast_impl(monitor, policy, false)') -and
   $wgcRaw.Contains('evict_monitor_session_arc(&s)') -and
   $wgcRaw.Contains('显示器会话首建起流失败 → 丢弃捕获项/设备缓存') -and
   $wgcRaw.Contains('空闲会话起流失败 → 清理会话/设备缓存') -and
   $wgcRaw.Contains('窗口捕获快速路径失败 → 清会话重建重试一次') -and
   $wgcRaw.Contains('预热起流失败 → 已失效显示器会话/设备/捕获项') -and
   -not $wgcRaw.Contains('NLS_WGC_TEST_FAIL_FIRST_CAPTURE') -and
   $wgcRaw.Contains('pub fn invalidate_all_capture_caches(') -and
   $hotkeyRaw.Contains('RegisterDeviceNotificationW(') -and
   $hotkeyRaw.Contains('WM_DEVICECHANGE') -and
   $hotkeyRaw.Contains('GUID_DEVINTERFACE_DISPLAY_ADAPTER') -and
   $libRaw.Contains('pub(crate) fn on_display_adapter_changed(') -and
   $libRaw.Contains('invalidate_capture_caches("device-change")') -and
   $wgcRaw.Contains('find_output_adapter(monitor)') -and
   $wgcRaw.Contains('adapter_luid_of_device(&fresh)') -and
   $wgcRaw.Contains('D3D11_CREATE_DEVICE_BGRA_SUPPORT') -and
   $wgcRaw.Contains('log_selected_adapter(monitor, &fresh)'))

# 57) 空闲不周期性 WGC 抓帧（防鼠标闪烁/常驻 GPU 负担）；--autostart 轻量启动
#     （不做 WGC 预热、不预建设置窗）；既有自启任务登录延迟迁移 10s → 30s。
$autostartRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "core\sys\autostart.rs")
Assert-True "空闲不周期 WGC 抓帧 + 自启轻量启动（防鼠标闪烁/启动争用）" `
  ($wgcRaw.Contains('DEFAULT_PREWARM_REFRESH_MS: u64 = 0;') -and
   $wgcRaw.Contains('N=0 = 关闭间歇刷新，仅空闲停流') -and
   $libRaw.Contains('pub(crate) fn is_autostart_launch()') -and
   $libRaw.Contains('if !is_autostart_launch() {') -and
   $libRaw.Contains('if is_autostart_launch() {') -and
   $libRaw.Contains('refresh_definition_if_needed') -and
   $autostartRaw.Contains('<Delay>PT30S</Delay>') -and
   $autostartRaw.Contains('refresh_definition_if_needed'))

# 58) 选择确认后模式（2026-12-29）：默认进入标记界面；直接退出 = 按当前默认保存
#     设置（默认内容映射 plan）无标注保存后 dismiss；保存失败回退标记界面不丢图。
$configRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "core\config.rs")
$flowRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\session\useSessionFlow.ts")
$settingsVueRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\SettingsWindow.vue")
Assert-True "选择确认后：进入标记界面 / 直接退出（默认保存后退出，失败回退）" `
  ($configRaw.Contains('pub confirm_direct_exit: bool') -and
   $configRaw.Contains('confirm_direct_exit: false,') -and
   $settingsVueRaw.Contains('confirmDirectExit: false') -and
   $settingsVueRaw.Contains('<h2>选择确认后</h2>') -and
   $settingsVueRaw.Contains('进入标记界面') -and
   $settingsVueRaw.Contains('直接退出') -and
   $flowRaw.Contains('directSaveAndExit') -and
   $flowRaw.Contains('confirmDirectExit === true') -and
   $flowRaw.Contains('planArgOf(plan)') -and
   $flowRaw.Contains('annoEls: [],') -and
   $flowRaw.Contains('await dismiss();') -and
   $flowRaw.Contains('showToast("默认保存失败，已进入标记界面"'))

# 59) 剪贴板 CF_PNG 固定 8bit（2026-12-30：16bit RGBA PNG 放剪贴板会让部分粘贴端
#     解码成黑图）；保存文件仍按 pngDepth 写 16bit，互不影响。
$commandsRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "commands\mod.rs")
Assert-True "剪贴板 CF_PNG 恒为 8bit（防粘贴端 16bit PNG 黑图）" `
  ($commandsRaw.Contains('剪贴板 CF_PNG **恒为 8bit**') -and
   $commandsRaw.Contains('let png = crate::core::save::encode_prepared_png(&prep, 8)?;') -and
   -not $commandsRaw.Contains('encode_prepared_png(&prep, cfg.png_depth)'))

# 60) LocalSend/gdi 粘贴端兼容（2026-12-30）：pasteboard 插件只读 CF_DIB(8)。
#     不能依赖 Windows 从 DIBV5 自动合成的负高度 BI_BITFIELDS CF_DIB；必须显式放
#     40 字节 BITMAPINFOHEADER + 24bit BI_RGB + bottom-up 正高度，同时 DIBV5 也改正高度。
$clipboardRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "core\clipboard.rs")
Assert-True "显式标准 CF_DIB（24bit BI_RGB bottom-up）+ DIBV5 正高度（LocalSend 黑图修复）" `
  ($clipboardRaw.Contains('use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5};') -and
   $clipboardRaw.Contains('biBitCount: 24,') -and
   $clipboardRaw.Contains('biCompression: BI_RGB.0,') -and
   $clipboardRaw.Contains('biHeight: h as i32,') -and
   $clipboardRaw.Contains('bV5Height: h as i32,') -and
   $clipboardRaw.Contains('SetClipboardData(CF_DIB.0 as u32') -and
   $clipboardRaw.Contains('let stride3 = (w as usize * 3 + 3) & !3usize;') -and
   $clipboardRaw.Contains('CF_DIB 兼容回退'))

# 61) 原生 HDR 层跟随落点屏所属适配器（2026-12-31）：混合 GPU / eGPU 多屏时
#     不再一律用系统默认硬件设备（AMD 4K 主屏会把 6720×2160 原生层整块建在 A 卡上）；
#     优先落点屏输出适配器、失败回退默认硬件，并记录实际适配器。
$hdrRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "hdr_layer.rs")
Assert-True "HDR 原生层绑定落点屏所属适配器（修混合 GPU/eGPU 高占用）" `
  ($hdrRaw.Contains('find_output_adapter_for_rect(rect: Rect)') -and
   $hdrRaw.Contains('preferred_monitor: Option<Rect>') -and
   $hdrRaw.Contains('preferred_monitor.and_then(|r| find_output_adapter_for_rect(r))') -and
   $hdrRaw.Contains('落点屏所属适配器') -and
   $hdrRaw.Contains('落点屏适配器创建设备失败，回退默认硬件适配器') -and
   $hdrRaw.Contains('log_hdr_adapter(&v.0') -and
   $libRaw.Contains('Some(landing_mon)'))

# 62) 选区 Awake 的零整窗重合成呈现（2026-12-31 根治拖拽卡顿；0.1.14 修补 0.1.13 的
#     整窗 InsetClip 与前端 DOM 尺寸标签仍致 DWM 整窗跨适配器重合成）：
#     HDR 主窗口压暗底静态 Present 一次；选区亮框是独立小 top-level 窗口（自有 WinRT
#     DesktopWindowTarget，Stretch=None 的 surface brush 采样冻结帧，1:1），只移动/缩放
#     该小窗口（零 D3D 重绘、零 Present、DWM 脏区 = 小窗口新旧位置）。
#     0.1.16 起实时尺寸标签由亮框小窗口内的原生 D2D 胶囊承担；0.1.17 起矩形/椭圆/自由形
#     全部走同一亮框窗口（DOM 标签只在原生亮框不可用时兜底，拖拽期不更新全并集 WebView2）。
#     仅 Awake + 无窗口 hover/动画/成品图 + WinRT 分层可用；不要求后端 gesture。
Assert-True "Awake 选区独立亮框窗口 + 拖拽期不重绘全并集 WebView（零整窗重合成）" `
  ($hdrRaw.Contains('struct RevealWindow') -and
   $hdrRaw.Contains('unsafe fn create_reveal_window(') -and
   $hdrRaw.Contains('CreateDesktopWindowTarget(hwnd, false)') -and
   $hdrRaw.Contains('CompositionStretch::None') -and
   $hdrRaw.Contains('struct RevealBorder') -and
   $hdrRaw.Contains('CompositionLinearGradientBrush') -and
   $hdrRaw.Contains('CompositionGradientExtendMode::Wrap') -and
   $hdrRaw.Contains('fn selection_clip_eligible(s: &LayerState) -> bool') -and
   $hdrRaw.Contains('let Some(sel) = s.sel_hole.as_ref() else {') -and
   -not $hdrRaw.Contains('&& s.hole_mode == 0') -and
   -not $hdrRaw.Contains('&& s.gesture.is_some()') -and
   $hdrRaw.Contains('unsafe fn apply_reveal_visuals(s: &mut LayerState) -> Result<()>') -and
   $hdrRaw.Contains('unsafe fn enter_reveal_selection(s: &mut LayerState) -> Result<()>') -and
   $hdrRaw.Contains('unsafe fn exit_reveal_selection(s: &mut LayerState) -> Result<()>') -and
   $hdrRaw.Contains('w.reveal_window.is_some()') -and
   $hdrRaw.Contains('rw.frame_brush.SetOffset(Vector2::new(-x, -y))') -and
   -not $hdrRaw.Contains('CreateInsetClipWithInsets') -and
   -not $hdrRaw.Contains('b.sprite.SetClip') -and
   $hdrRaw.Contains('draw_bg_layer(s, &blur_sc, false, true, true)') -and
   $hdrRaw.Contains('选区（矩形/椭圆/自由形）走独立亮框窗口') -and
   $hdrRaw.Contains('退出 Clip 模式后必须立刻重绘一次精确的 CSDim+PSMain 路径') -and
   $hdrRaw.Contains('render_label_bgra') -and
   $hdrRaw.Contains('CopyResource(&bb, &rw.label_tex)') -and
   (Get-Content -Raw -Encoding UTF8 $overlay).Contains('v-if="!hdrRevealAvailable && sel.active && !confirmed"'))

# 63) 选区交互（S3 命中轮询）只读选区事实源 sel_hole，与渲染层彻底解耦（2026-01-02）：
#     0.1.13 起 Clip 快路径跳过 ensure_mask → mask_rect=None → 旧 hint 门（复用
#     selection_border_active）为 false → 前端 hitSel 读 hintZone 恒 0 → 选区内按下被当重画
#     （无法移动/缩放）。结构修复：selection_hint_active / poll_selection_hint 只读 sel_hole；
#     不读 mask_rect（渲染遮罩产物）、不读 s.hole（有效洞/hover 派生）、不依赖渲染快慢路径。
$hintFn = [regex]::Match($hdrRaw, '(?s)fn selection_hint_active\(s: &LayerState\) -> bool \{.*?\n\}').Value
$pollFn = [regex]::Match($hdrRaw, '(?s)fn poll_selection_hint\(s: &mut LayerState, union: Rect\) -> \(bool, Option<u8>\) \{.*?\n\}').Value
Assert-True "选区交互 S3 命中轮询只读 sel_hole（与渲染/mask 状态解耦）" `
  ($hintFn.Length -gt 0 -and $pollFn.Length -gt 0 -and
   $hdrRaw.Contains('.map(selection_hint_active)') -and
   $hdrRaw.Contains('if selection_hint_active(s) {') -and
   $hintFn.Contains('let Some(sel) = s.sel_hole.as_ref()') -and
   $hintFn.Contains('edge_hint::supports_hint(sel.mode)') -and
   $hintFn -notmatch 'mask_rect' -and
   $hintFn -notmatch 's\.hole\b' -and
   $pollFn.Contains('let Some(sel) = s.sel_hole.as_ref()') -and
   $pollFn.Contains('MaskSpec::new(sel.mode, sel.hole, sel.poly.clone())') -and
   $pollFn -notmatch 'mask_rect' -and
   $pollFn -notmatch 's\.hole\b')

# 64) 原生尺寸标签（2026-01-02，0.1.16）：选区拖拽中的实时 W×H 不再由全并集
#     WebView2 每帧重绘（那会让 DWM 整窗重合成），而是画在亮框小窗口内的小 BGRA8
#     composition surface（D2D/DirectWrite 胶囊，文本变化才重画）+ CopyResource→Present。
#     0.1.17 起三种形状共用此原生标签；DOM 标签仅在原生亮框不可用时兜底。
$hdrChromeRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $tauri "hdr_chrome.rs")
Assert-True "选区拖拽中实时尺寸标签走原生小窗口（不经全并集 WebView）" `
  ($hdrChromeRaw.Contains('pub unsafe fn render_label_bgra') -and
   $hdrRaw.Contains('const LABEL_TEX_W: u32 = 400;') -and
   $hdrRaw.Contains('if rw.label_text != text || rw.label_h <= 0.0 {') -and
   $hdrRaw.Contains('d3d_ctx.CopyResource(&bb, &rw.label_tex)') -and
   $hdrRaw.Contains('rw.label_sprite.SetIsVisible(false)?;') -and
   (Get-Content -Raw -Encoding UTF8 $overlay).Contains('v-if="!hdrRevealAvailable && sel.active && !confirmed"'))

# 65) 椭圆/自由形统一进独立亮框快路径（2026-01-02，0.1.17）：
#     0.1.14–0.1.16 的独立亮框只覆盖矩形（selection_clip_eligible 要求 hole_mode==0），
#     椭圆/自由形仍走 CSDim+PSMain（慢但正确）且用 DOM 尺寸标签。本版在亮框小窗口内
#     用 CompositionGeometricClip 裁剪冻结帧（椭圆/自由多边形），ShapeVisual 沿几何
#     边界描虚线轮廓（外扩 th/2），共享同一窗口/标签；原生亮框可用时前端不再渲染 DOM
#     尺寸标签（ready payload.reveal 驱动），回退路径才用 DOM 标签。
$probeRaw = Get-Content -Raw -Encoding UTF8 (Join-Path $src "windows\env\useHdrProbe.ts")
$applyFn = [regex]::Match($hdrRaw, '(?s)unsafe fn apply_reveal_visuals\(s: &mut LayerState\) -> Result<\(\)> \{.*?\n\}').Value
Assert-True "椭圆/自由形统一进独立亮框小窗口（几何裁剪 + 虚线轮廓 + 原生标签，无 DOM 兜底）" `
  ($hdrRaw.Contains('sel.mode <= crate::core::mask::SHAPE_FREE') -and
   $hdrRaw.Contains('sel.mode != crate::core::mask::SHAPE_FREE || sel.poly.len() >= 3') -and
   $hdrRaw.Contains('compositor.CreateGeometricClip()') -and
   $hdrRaw.Contains('shape_stroke.StrokeDashArray()') -and
   $hdrRaw.Contains('rw.frame.SetClip(&rw.shape_clip)') -and
   $hdrRaw.Contains('rw.shape_stroke.SetGeometry(&rw.shape_ellipse)') -and
   $hdrRaw.Contains('rw.shape_stroke.SetGeometry(&rw.shape_path)') -and
   $hdrRaw.Contains('make_composition_path(&rw.shape_factory, &local_poly)') -and
   $hdrRaw.Contains('offset_closed_polygon(&local_poly, sth * 0.5)') -and
   $hdrRaw.Contains('rw.shape_visual.SetSize(Vector2::new(win_w as f32, win_h as f32))') -and
   $hdrRaw.Contains('rw.shape_visual.SetIsVisible(false)?;') -and
   $applyFn.Length -gt 0 -and
   $applyFn.Contains('SHAPE_FREE') -and
   $applyFn.Contains('SHAPE_ELLIPSE') -and
   $applyFn.Contains('sel_mode == 0') -and
   $hdrRaw.Contains('let reveal_on = STATE.with(|c| {') -and
   $hdrRaw.Contains('"reveal": reveal_on') -and
   $probeRaw.Contains('payload?.reveal === true') -and
   $probeRaw.Contains('hdrRevealAvailable') -and
   (Get-Content -Raw -Encoding UTF8 $overlay).Contains('!hdrRevealAvailable && sel.active && !confirmed') -and
   -not (Get-Content -Raw -Encoding UTF8 $overlay).Contains('sel.shape !== ''rect'' && !confirmed'))

""
"结果: $checks 条断言，$fail 条失败"
if ($fail -gt 0) { exit 1 }
