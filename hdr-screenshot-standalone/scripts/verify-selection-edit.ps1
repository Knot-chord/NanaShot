# 实机交互验收（装配脚本，默认不纳入 verify-all——需要真实桌面/合成器）：
#   顶栏形状菜单选形状（矩形/圆形/任意形状）→ 画选区 → 选区内拖动（二次调整）→
#   （矩形/椭圆）拖右边缘缩放 → Esc 收口。
# 0.1.17 起三种形状统一走独立亮框小窗口（几何裁剪 + 原生尺寸标签），本脚本按 -Shape
# 分别验收；自由形按产品既有语义「内部平移可调整、无边框缩放」（edge_hint 只支持
# 矩形/椭圆），因此自由形不做右缘缩放断言、不要求 S3 命中轮询。
#
# 用合成鼠标/键盘操作真实 NanaShot 窗口，并用**客观证据**判定：
#   1) 画选区后出现独立亮框窗口 nahida_hdr_reveal（选区 bbox + 4px 边环 ∪ 原生尺寸标签）；
#   2) 选区内拖动后该窗口整体平移 (+120,+80)、大小不变；
#   3) 矩形/椭圆：右边缘拖动后该窗口宽度 +120、左/上不变；
#   4) 新日志中出现 `[shape] 区域选区形状偏好设置为 <shape>`（真实菜单点选生效）；
#      矩形/椭圆：仅 1 次 `[gesture] begin SelectHole`、[hint] zone=Inside / Right、
#      命中日志 shape=0/1 与所选形状一致、S3 采样 > 0；无 ERROR；
#   5) Esc 后原生层窗口消失。
#
# 用法（先确保 NanaShot 已启动、无进行中的截图会话）：
#   pwsh -NoProfile -File scripts/verify-selection-edit.ps1 -Shape rect
#   pwsh -NoProfile -File scripts/verify-selection-edit.ps1 -Shape ellipse
#   pwsh -NoProfile -File scripts/verify-selection-edit.ps1 -Shape free
# 注意：会真实移动鼠标并注入输入（约 10–12 秒；热键重试时更久），请勿在操作期间动鼠标。
# 形状菜单锚定在「主屏顶部居中」（脚本先把光标移到主屏再按 Shift+F1 唤起）。
param(
    [ValidateSet('rect', 'ellipse', 'free')][string]$Shape = 'rect'
)
$ErrorActionPreference = 'Stop'

$src = @'
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Threading;
public class SelEditVerify {
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, UIntPtr e);
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte sc, uint f, UIntPtr e);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int i);
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    public struct RECT { public int L, T, R, B; }
    public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder sb, int n);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] static extern IntPtr MonitorFromPoint(POINT p, uint flags);
    [DllImport("shcore.dll")] static extern int GetDpiForMonitor(IntPtr hmon, int dpiType, out uint dpiX, out uint dpiY);
    [DllImport("user32.dll")] static extern bool SystemParametersInfo(uint action, uint param, out RECT r, uint winIni);
    public static void Dpi() { SetThreadDpiAwarenessContext(new IntPtr(-4)); }
    public static double ScaleAt(int x, int y) {
        try {
            POINT p; p.X = x; p.Y = y;
            IntPtr m = MonitorFromPoint(p, 2);
            uint dx, dy;
            if (GetDpiForMonitor(m, 0, out dx, out dy) == 0 && dx > 0) return dx / 96.0;
        } catch { }
        return 1.0;
    }
    public static int WorkTop() { RECT r; if (SystemParametersInfo(0x0030, 0, out r, 0)) return r.T; return 0; }
    public static void Hotkey() { keybd_event(0x10, 0, 0, UIntPtr.Zero); keybd_event(0x70, 0, 0, UIntPtr.Zero); Thread.Sleep(40); keybd_event(0x70, 0, 2, UIntPtr.Zero); keybd_event(0x10, 0, 2, UIntPtr.Zero); }
    public static void Esc() { keybd_event(0x1B, 0, 0, UIntPtr.Zero); Thread.Sleep(40); keybd_event(0x1B, 0, 2, UIntPtr.Zero); }
    public static void MouseUp() { mouse_event(4, 0, 0, 0, UIntPtr.Zero); }
    public static void Move(int x, int y) { SetCursorPos(x, y); Thread.Sleep(120); }
    public static void Click(int x, int y) { SetCursorPos(x, y); Thread.Sleep(180); mouse_event(2, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(60); mouse_event(4, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(250); }
    public static void Drag(int x1, int y1, int x2, int y2, int steps, int sleepMs) {
        SetCursorPos(x1, y1); Thread.Sleep(200);
        mouse_event(2, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(90);
        for (int i = 1; i <= steps; i++) { SetCursorPos(x1 + (x2 - x1) * i / steps, y1 + (y2 - y1) * i / steps); Thread.Sleep(sleepMs); }
        Thread.Sleep(90); mouse_event(4, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(350);
    }
    // 自由形：按下后沿折线移动（无需回到起点，松键由前端闭合）
    public static void FreeDraw(int[,] pts, int perSeg, int sleepMs) {
        int n = pts.GetLength(0);
        SetCursorPos(pts[0, 0], pts[0, 1]); Thread.Sleep(220);
        mouse_event(2, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(90);
        for (int k = 0; k < n - 1; k++) {
            int ax = pts[k, 0], ay = pts[k, 1], bx = pts[k + 1, 0], by = pts[k + 1, 1];
            for (int i = 1; i <= perSeg; i++) { SetCursorPos(ax + (bx - ax) * i / perSeg, ay + (by - ay) * i / perSeg); Thread.Sleep(sleepMs); }
        }
        Thread.Sleep(90); mouse_event(4, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(450);
    }
    static string Cls(IntPtr h) { var sb = new StringBuilder(256); GetClassName(h, sb, 256); return sb.ToString(); }
    public static bool HasLayer() {
        bool found = false;
        EnumWindows((h, l) => { if (IsWindowVisible(h) && Cls(h) == "nahida_hdr_layer") { found = true; return false; } return true; }, IntPtr.Zero);
        return found;
    }
    public static bool FindReveal(out int L, out int T, out int R, out int B) {
        int l = 0, t = 0, r = 0, b = 0; bool found = false;
        EnumWindows((h, x) => { if (IsWindowVisible(h) && Cls(h) == "nahida_hdr_reveal") { RECT rc; if (GetWindowRect(h, out rc)) { l = rc.L; t = rc.T; r = rc.R; b = rc.B; found = true; return false; } } return true; }, IntPtr.Zero);
        L = l; T = t; R = r; B = b; return found;
    }
}
'@
Add-Type -TypeDefinition $src
[SelEditVerify]::Dpi()

$fail = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) { "PASS  $name" } else { $script:fail++; "FAIL  $name  $detail" }
}

# 日志位置（debug 构建 → 应用目录 logs；安装版 → %LOCALAPPDATA%\NanaShot\logs）
$proc = Get-Process NanaShot -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { throw 'NanaShot 未运行：请先启动应用后再执行本脚本' }
$exeDir = Split-Path -Parent $proc.Path
if ($proc.Path -match '\\target\\debug\\NanaShot\.exe$') {
    $appRoot = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $exeDir))
    $logDir = Join-Path $appRoot 'logs'
} else {
    $logDir = Join-Path $exeDir 'logs'
}
$infoLog = Join-Path $logDir ("info\nahida-{0}.log" -f (Get-Date -Format 'yyyy-MM-dd'))
$beforeLines = if (Test-Path $infoLog) { @(Get-Content -LiteralPath $infoLog -Encoding UTF8).Count } else { 0 }

$W = [SelEditVerify]::GetSystemMetrics(0); $H = [SelEditVerify]::GetSystemMetrics(1)
$selW = 600; $selH = 360
$x1 = [int](($W - $selW) / 2); $y1 = [int]($H / 2 - 60)
$x2 = $x1 + $selW; $y2 = $y1 + $selH
$cx = [int](($x1 + $x2) / 2); $cy = [int](($y1 + $y2) / 2)
$shapeIndex = @{ rect = 0; ellipse = 1; free = 2 }[$Shape]

# 顶栏几何（与 OverlayWindow topBarStyle / TopBar.vue 同步）：锚定屏顶部居中、留白
# 8 逻辑 px；功能条宽 200、高 44 逻辑 px，形状按钮中心 = 屏中心 − 75 逻辑 px；
# 菜单 top=52、内边距 5、项高 30、项间距 2 → 第 i 项中心 = 52+5+15+32i 逻辑 px。
$scale = [SelEditVerify]::ScaleAt([int]($W / 2), 200)
$barTop = [SelEditVerify]::WorkTop() + 8 * $scale
$barCx = $W / 2.0
$shapeBtnX = [int]($barCx - 75 * $scale)
$shapeBtnY = [int]($barTop + 22 * $scale)
$menuX = [int]($barCx - 36 * $scale)
$itemY = [int]($barTop + (72 + 32 * $shapeIndex) * $scale)

try {
    # 先结束可能残留的会话并等收口完成（安装版在收口后的 1–2 秒内会忽略下一次热键，
    # 连续跑多个形状时不能紧接上一条脚本结尾就发 Shift+F1）。
    [SelEditVerify]::Esc(); Start-Sleep -Milliseconds 1200
    [SelEditVerify]::Move($x1 + 20, $y1 + 20)
    $opened = $false
    # 最多两次唤起：第一次可能落在上一会话收口窗口内；被忽略则 1 秒后重试一次。
    for ($attempt = 0; $attempt -lt 2 -and -not $opened; $attempt++) {
        [SelEditVerify]::Hotkey()
        for ($i = 0; $i -lt 30; $i++) { Start-Sleep -Milliseconds 100; if ([SelEditVerify]::HasLayer()) { $opened = $true; break } }
        if (-not $opened) { Start-Sleep -Milliseconds 1000 }
    }
    Check '热键打开原生层' $opened
    if (-not $opened) { throw 'overlay 未出现（热键失败或已有会话）' }
    Start-Sleep -Milliseconds 1800

    # 0) 形状菜单：点开下拉 → 选形状（真实点击；同一形状也会广播一次偏好）
    [SelEditVerify]::Click($shapeBtnX, $shapeBtnY); Start-Sleep -Milliseconds 600
    [SelEditVerify]::Click($menuX, $itemY); Start-Sleep -Milliseconds 600

    # 1) 画选区
    if ($Shape -eq 'free') {
        # 自由形折线（顺时针近矩形，前端会平滑+闭合）：bbox 近似 x1..x2 / y1..y2
        $pts = New-Object 'int[,]' 5, 2
        $poly = @(@($x1, $y1), @($x2, $y1), @($x2, $y2), @($x1, $y2), @($x1, $y1 + 12))
        for ($k = 0; $k -lt 5; $k++) { $pts[$k, 0] = $poly[$k][0]; $pts[$k, 1] = $poly[$k][1] }
        [SelEditVerify]::FreeDraw($pts, 8, 12)
    } else {
        [SelEditVerify]::Drag($x1, $y1, $x2, $y2, 45, 16)
    }
    Start-Sleep -Milliseconds 700
    $L = 0; $T = 0; $R = 0; $B = 0
    $has = [SelEditVerify]::FindReveal([ref]$L, [ref]$T, [ref]$R, [ref]$B)
    Check '画选区后出现独立亮框窗口' $has "$L,$T $($R-$L)x$($B-$T)"
    if (-not $has) { throw '未找到 nahida_hdr_reveal 窗口' }
    $rw = $R - $L; $rh = $B - $T
    if ($Shape -eq 'free') {
        # 自由形 bbox 由平滑后点列实算（可能略小于绘制轨迹），只要求亮框包住轨迹中心区域
        Check '亮框窗口覆盖自由形选区（含 4px 边环与原生尺寸标签条）' `
            ($L -le $x1 -and $T -le $y1 -and $R -ge $x2 -and $B -ge $y2) `
            "reveal=($L,$T $rw x $rh) path≈($x1,$y1..$x2,$y2)"
    } else {
        Check '亮框覆盖选区+4px 边环 + 顶部原生尺寸标签条' `
            ($L -le ($x1 - 4) -and $T -le ($y1 - 4) -and $R -ge ($x2 + 4) -and $B -ge ($y2 + 4) -and (($B - $T) -ge ($selH + 8 + 20))) `
            "reveal=($L,$T $rw x $rh) sel=($x1,$y1..$x2,$y2)"
    }
    $drawL = $L; $drawT = $T; $drawR = $R; $drawB = $B; $drawW = $rw; $drawH = $rh

    # 2) 选区内拖动（+120,+80）：矩形/椭圆用选区几何中心；自由形用亮框中心（在点内）
    if ($Shape -eq 'free') {
        $mx = [int](($L + $R) / 2); $my = [int](($T + $B) / 2)
    } else {
        $mx = $cx; $my = $cy
    }
    [SelEditVerify]::Move($mx, $my)
    Start-Sleep -Milliseconds 200
    [SelEditVerify]::Drag($mx, $my, $mx + 120, $my + 80, 30, 16)
    Start-Sleep -Milliseconds 600
    $has2 = [SelEditVerify]::FindReveal([ref]$L, [ref]$T, [ref]$R, [ref]$B)
    Check '选区内拖动：亮框窗口平移 (+120,+80) 且大小不变' `
        ($has2 -and ($L - $drawL -eq 120) -and ($T - $drawT -eq 80) -and ($R - $L -eq $drawW) -and ($B - $T -eq $drawH)) `
        "before=($drawL,$drawT $drawW x $drawH) after=($L,$T $($R-$L)x$($B-$T))"

    if ($Shape -ne 'free') {
        # 3) 拖右边缘（+120，0）：选区当前右缘 = x2+120，垂直中点 = cy+80
        $ex = $x2 + 120; $ey = $cy + 80
        [SelEditVerify]::Move($ex, $ey)
        Start-Sleep -Milliseconds 200
        [SelEditVerify]::Drag($ex, $ey, $ex + 120, $ey, 30, 16)
        Start-Sleep -Milliseconds 600
        $L2 = 0; $T2 = 0; $R2 = 0; $B2 = 0
        $has3 = [SelEditVerify]::FindReveal([ref]$L2, [ref]$T2, [ref]$R2, [ref]$B2)
        Check '右边缘缩放：亮框窗口宽 +120、左/上不变' `
            ($has3 -and ($L2 -eq $L) -and ($T2 -eq $T) -and ($R2 - $R -eq 120) -and ($B2 - $T2 -eq $drawH)) `
            "before=($L,$T $($R-$L)x$($B-$T)) after=($L2,$T2 $($R2-$L2)x$($B2-$T2))"
    } else {
        'SKIP  自由形无边框缩放（产品语义：内部拖动平移、静态虚线框；edge_hint 仅矩形/椭圆）'
    }

    [SelEditVerify]::Esc(); Start-Sleep -Milliseconds 900
    Check 'Esc 后原生层窗口消失' (-not [SelEditVerify]::HasLayer())
} finally {
    [SelEditVerify]::MouseUp(); [SelEditVerify]::Esc()
    Start-Sleep -Milliseconds 300
}

# 4) 日志判定（仅本次会话新增行）
if (Test-Path -LiteralPath $infoLog) {
    $newLines = @(Get-Content -LiteralPath $infoLog -Encoding UTF8 | Select-Object -Skip $beforeLines)
    $text = $newLines -join "`n"
    $shapePref = [regex]::IsMatch($text, "\[shape\] 区域选区形状偏好设置为 " + [regex]::Escape($Shape) + "\b")
    Check "形状菜单点选生效（[shape] 偏好 = $Shape）" $shapePref "shape=$Shape"
    if ($Shape -ne 'free') {
        $gestureBegins = ([regex]::Matches($text, '\[gesture\] begin SelectHole')).Count
        Check '仅 1 次画选区手势（移动/缩放未误触发重画）' ($gestureBegins -eq 1) "gestureBegin=$gestureBegins"
        $shapeCode = if ($Shape -eq 'ellipse') { 1 } else { 0 }
        $hintInside = [regex]::IsMatch($text, '\[hint\] zone=(Inside|Right)')
        $hintShape = [regex]::IsMatch($text, "\[hint\] zone=(Inside|Right).*shape=$shapeCode\b")
        $m = [regex]::Match($text, 'S3 悬停提示统计：采样 (\d+) 次')
        $s3 = if ($m.Success) { [int]$m.Groups[1].Value } else { 0 }
        Check 'S3 命中轮询运行（hint zone + shape 码一致 + 采样>0）' ($hintInside -and $hintShape -and $s3 -gt 0) "hintInside=$hintInside hintShape=$hintShape s3=$s3"
    } else {
        'SKIP  自由形不参与 S3 命中轮询（edge_hint::supports_hint 仅矩形/椭圆——既有产品裁定）'
    }
    $errs = @($newLines | Where-Object { $_ -match ' ERROR ' })
    Check '本次会话无 ERROR 日志' ($errs.Count -eq 0) ($errs | Select-Object -First 2 | Out-String)
} else {
    Check '定位到 info 日志' $false $infoLog
}

"结果 ($Shape): 失败 $fail 项"
if ($fail -gt 0) { exit 1 }
exit 0
