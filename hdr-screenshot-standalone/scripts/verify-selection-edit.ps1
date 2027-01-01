# 实机交互验收（装配脚本，默认不纳入 verify-all——需要真实桌面/合成器）：
#   画矩形选区 → 在选区内拖动（二次调整）→ 拖右边缘缩放 → Esc 收口。
# 用合成鼠标/键盘操作真实 NanaShot 窗口，并用**客观证据**判定：
#   1) 亮框窗口 nahida_hdr_reveal 的屏幕矩形 = 选区 + 4px 边环（可能再加顶部原生尺寸标签条）；
#   2) 选区内拖动后该窗口整体平移 (+120,+80)、大小不变；
#   3) 右边缘拖动后该窗口宽度 +120、左/上不变；
#   4) 日志里只有 1 次 `[gesture] begin SelectHole`（移动/缩放走前端 Dim，不应触发新的画选区），
#      且 S3 命中轮询恢复（[hint] zone=Inside / Right，S3 采样 > 0）、无 ERROR；
#   5) Esc 后原生层窗口消失。
#
# 用法（先确保 NanaShot 已启动、无进行中的截图会话）：
#   pwsh -NoProfile -File scripts/verify-selection-edit.ps1
# 注意：会真实移动鼠标并注入输入（约 8 秒），请勿在操作期间动鼠标。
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
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder sb, int n);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    public static void Dpi() { SetThreadDpiAwarenessContext(new IntPtr(-4)); }
    public static void Hotkey() { keybd_event(0x10, 0, 0, UIntPtr.Zero); keybd_event(0x70, 0, 0, UIntPtr.Zero); Thread.Sleep(40); keybd_event(0x70, 0, 2, UIntPtr.Zero); keybd_event(0x10, 0, 2, UIntPtr.Zero); }
    public static void Esc() { keybd_event(0x1B, 0, 0, UIntPtr.Zero); Thread.Sleep(40); keybd_event(0x1B, 0, 2, UIntPtr.Zero); }
    public static void MouseUp() { mouse_event(4, 0, 0, 0, UIntPtr.Zero); }
    public static void Move(int x, int y) { SetCursorPos(x, y); Thread.Sleep(120); }
    public static void Drag(int x1, int y1, int x2, int y2, int steps, int sleepMs) {
        SetCursorPos(x1, y1); Thread.Sleep(160);
        mouse_event(2, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(90);
        for (int i = 1; i <= steps; i++) { SetCursorPos(x1 + (x2 - x1) * i / steps, y1 + (y2 - y1) * i / steps); Thread.Sleep(sleepMs); }
        Thread.Sleep(90); mouse_event(4, 0, 0, 0, UIntPtr.Zero); Thread.Sleep(350);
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

try {
    [SelEditVerify]::Esc(); Start-Sleep -Milliseconds 400
    [SelEditVerify]::Move($x1 + 20, $y1 + 20)
    [SelEditVerify]::Hotkey()
    $opened = $false
    for ($i = 0; $i -lt 50; $i++) { Start-Sleep -Milliseconds 100; if ([SelEditVerify]::HasLayer()) { $opened = $true; break } }
    Check '热键打开原生层' $opened
    if (-not $opened) { throw 'overlay 未出现（热键失败或已有会话）' }
    Start-Sleep -Milliseconds 1800

    # 1) 画选区
    [SelEditVerify]::Drag($x1, $y1, $x2, $y2, 45, 16)
    Start-Sleep -Milliseconds 600
    $L = 0; $T = 0; $R = 0; $B = 0
    $has = [SelEditVerify]::FindReveal([ref]$L, [ref]$T, [ref]$R, [ref]$B)
    Check '画选区后出现独立亮框窗口' $has "$L,$T $($R-$L)x$($B-$T)"
    $rw = $R - $L; $rh = $B - $T
    Check '亮框覆盖选区+4px 边环（可能含原生尺寸标签条）' `
        ($L -le ($x1 - 4) -and $T -le ($y1 - 4) -and $R -ge ($x2 + 4) -and $B -ge ($y2 + 4)) `
        "reveal=($L,$T $rw x $rh) sel=($x1,$y1..$x2,$y2)"
    $drawL = $L; $drawT = $T; $drawR = $R; $drawB = $B

    # 2) 选区内拖动（+120,+80）
    [SelEditVerify]::Move($cx, $cy)
    Start-Sleep -Milliseconds 150
    [SelEditVerify]::Drag($cx, $cy, $cx + 120, $cy + 80, 30, 16)
    Start-Sleep -Milliseconds 600
    $has2 = [SelEditVerify]::FindReveal([ref]$L, [ref]$T, [ref]$R, [ref]$B)
    Check '选区内拖动：亮框窗口平移 (+120,+80) 且大小不变' `
        ($has2 -and ($L - $drawL -eq 120) -and ($T - $drawT -eq 80) -and ($R - $L -eq $rw) -and ($B - $T -eq $rh)) `
        "before=($drawL,$drawT $($drawR-$drawL)x$($drawB-$drawT)) after=($L,$T $($R-$L)x$($B-$T))"

    # 3) 拖右边缘（+120，0）：选区当前右缘 = x2+120，垂直中点 = cy+80
    $ex = $x2 + 120; $ey = $cy + 80
    [SelEditVerify]::Move($ex, $ey)
    Start-Sleep -Milliseconds 150
    [SelEditVerify]::Drag($ex, $ey, $ex + 120, $ey, 30, 16)
    Start-Sleep -Milliseconds 600
    $L2 = 0; $T2 = 0; $R2 = 0; $B2 = 0
    $has3 = [SelEditVerify]::FindReveal([ref]$L2, [ref]$T2, [ref]$R2, [ref]$B2)
    Check '右边缘缩放：亮框窗口宽 +120、左/上不变' `
        ($has3 -and ($L2 -eq $L) -and ($T2 -eq $T) -and ($R2 - $R -eq 120) -and ($B2 - $T2 -eq $rh)) `
        "before=($L,$T $($R-$L)x$($B-$T)) after=($L2,$T2 $($R2-$L2)x$($B2-$T2))"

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
    $gestureBegins = ([regex]::Matches($text, '\[gesture\] begin SelectHole')).Count
    Check '仅 1 次画选区手势（移动/缩放未误触发重画）' ($gestureBegins -eq 1) "gestureBegin=$gestureBegins"
    $hintInside = [regex]::IsMatch($text, '\[hint\] zone=(Inside|Right)')
    $m = [regex]::Match($text, 'S3 悬停提示统计：采样 (\d+) 次')
    $s3 = if ($m.Success) { [int]$m.Groups[1].Value } else { 0 }
    Check 'S3 命中轮询运行（hint zone + 采样>0）' ($hintInside -and $s3 -gt 0) "hintInside=$hintInside s3=$s3"
    $errs = @($newLines | Where-Object { $_ -match ' ERROR ' })
    Check '本次会话无 ERROR 日志' ($errs.Count -eq 0) ($errs | Select-Object -First 2 | Out-String)
} else {
    Check '定位到 info 日志' $false $infoLog
}

"结果: 失败 $fail 项"
if ($fail -gt 0) { exit 1 }
exit 0
