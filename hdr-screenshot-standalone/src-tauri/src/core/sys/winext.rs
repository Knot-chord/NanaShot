//! 窗口扩展查询：光标位置、光标下窗口定格、窗口所属显示器（show 前调用，滚轮转发/窗口截图的前提）。

use std::sync::Mutex;
use std::time::Instant;
use windows::core::BOOL; // 0.62 起基础类型迁移至 windows_core（Foundation 不再导出）
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, IntersectRect, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetCursorPos, GetLayeredWindowAttributes,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SendMessageTimeoutW, WindowFromPoint, GWL_EXSTYLE, GW_OWNER,
    SMTO_ABORTIFHUNG, WM_GETTEXT, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

/// 当前光标屏幕坐标（获取失败时返回原点）。
pub fn cursor_position() -> POINT {
    try_cursor_position().unwrap_or_default()
}

/// 当前光标屏幕坐标（物理像素）；`GetCursorPos` 失败返回 None。
/// D38 落点屏据此判定：失败由调用方明确回退主屏（不得静默当作 (0,0) 命中）。
pub fn try_cursor_position() -> Option<POINT> {
    let mut pt = POINT::default();
    unsafe {
        GetCursorPos(&mut pt).ok()?;
    }
    Some(pt)
}

/// 光标下的窗口（目标窗口定格）；桌面或失败时返回 None。
pub fn window_from_point(pt: POINT) -> Option<HWND> {
    let hwnd = unsafe { WindowFromPoint(pt) };
    if hwnd.is_invalid() {
        None
    } else {
        Some(hwnd)
    }
}

/// 窗口标题短 TTL 缓存（C1 探测风暴根治）：hover 期同一顶层窗被反复探测，繁忙
/// Edge/Chromium 窗每次 SendMessageTimeoutW 近 80ms 超时 → 高亮拖影（实测 5.5s
/// 风暴）。按 hwnd 缓存标题 400ms（hover 高亮容忍标题陈旧，矩形不受影响），跨帧
/// 命中即 ~0ms。有界 Vec（≤64 项线性扫描，超上限清空）+ 写入前清过期项与同键
/// 去重；锁临界区极短、无重入（EnumWindows 回调内调用安全），锁中毒则静默跳过
/// 缓存（下次再试，不崩）。Vec::new/Mutex::new 均 const，可直接置 static（HashMap
/// 的 RandomState::new 非 const，不能——故用 Vec）。
static TITLE_CACHE: Mutex<Vec<(isize, String, Instant)>> = Mutex::new(Vec::new());
const TITLE_TTL_MS: u128 = 400;
const TITLE_CAP: usize = 64;

/// 窗口标题（失败/无标题/目标无响应返回空串）。
///
/// 用 SendMessageTimeoutW(WM_GETTEXT, SMTO_ABORTIFHUNG) 取代 GetWindowTextW：后者对
/// **跨进程**窗口发 WM_GETTEXT 且**无超时**——目标窗口繁忙/不响应时阻塞数秒（实测
/// 3.16s），拖死 hover 探测（in-flight 背压丢弃后续查询 → 高亮永不出现）。此处：
/// SMTO_ABORTIFHUNG 目标 hung 立即返回不等超时，80ms 上限兜住繁忙窗口；WM_GETTEXT
/// (<WM_USER) 属系统消息，跨进程缓冲区由系统自动封送。返回值 0=失败/超时，
/// lpdwresult=实际拷贝字符数。命中短 TTL 缓存（TITLE_CACHE）直接返回，零跨进程调用。
pub fn window_title(hwnd: HWND) -> String {
    let key = hwnd.0 as isize;
    if let Ok(cache) = TITLE_CACHE.lock() {
        if let Some((_, title, _)) = cache
            .iter()
            .find(|(k, _, ts)| *k == key && ts.elapsed().as_millis() < TITLE_TTL_MS)
        {
            return title.clone();
        }
    }
    let title = window_title_raw(hwnd);
    if let Ok(mut cache) = TITLE_CACHE.lock() {
        // 清过期项 + 同键去重（一次遍历）；超上限整体清空（有界）
        cache.retain(|(k, _, ts)| *k != key && ts.elapsed().as_millis() < TITLE_TTL_MS);
        if cache.len() >= TITLE_CAP {
            cache.clear();
        }
        cache.push((key, title.clone(), Instant::now()));
    }
    title
}

/// 窗口标题底层读取（SendMessageTimeoutW，无缓存）——window_title 未命中时调用。
fn window_title_raw(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let mut copied: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            80,
            Some(&mut copied),
        )
    };
    if sent.0 == 0 || copied == 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied.min(buf.len())])
}

/// 窗口所属进程的可执行文件名（不含扩展名，chrome.exe → chrome；失败返回
/// 空串）——文件名模板 {应用名} 变量（文档第六部分「存储标签页」）。
pub fn window_process_name(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0u32;
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 {
            return String::new();
        }
        let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(_) => return String::new(),
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        // 0.62：lpexename 为 PWSTR，失败返回 Err（不再用 BOOL 判空）
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        if ok.is_err() {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&full)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// 点所在显示器的物理矩形（并集坐标系）：`MonitorFromPoint` 官方命中判定
/// （窗口模式选屏等复用）。失败返回 None。
pub fn monitor_from_point(pt: POINT) -> Option<RECT> {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(hmon, &mut mi)
            .as_bool()
            .then_some(mi.rcMonitor)
    }
}

/// 光标下顶层窗口信息（窗口截图 hover 高亮 + WGC 窗口捕获用）。
#[derive(serde::Serialize, Clone, Debug)]
pub struct WindowRectInfo {
    /// 窗口矩形（并集坐标系物理像素）
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub title: String,
    /// 窗口句柄：WGC CreateForWindow 窗口捕获（遮挡区仍完整，用户需求）
    pub hwnd: isize,
    /// 是否「真实识别到的内容区」：窗口模式顶层窗定格恒 true（前端契约字段）。
    pub genuine: bool,
}

/// 窗口可见帧矩形（并集坐标系物理像素）：DWM 扩展帧边界
/// （DWMWA_EXTENDED_FRAME_BOUNDS）——GetWindowRect 含 8px 不可见 resize 边框
/// （Win11 普通窗口），hover 高亮与成品图会露出一圈「缝隙」
/// （用户反馈：窗口截图只有上边有效果/图2 红标注）；DWM 失败回退
/// GetWindowRect（窗口销毁等罕见场景，可观测降级）。
pub fn visible_frame_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut rc = RECT::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if dwm_ok {
        return Some((rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top));
    }
    unsafe {
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            return Some((rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top));
        }
    }
    None
}

/// 光标下第一个「可见 + 矩形含点 + 面积达标 + 非系统壳」的顶层窗口。
///
/// 为什么不用 WindowFromPoint：会话期间 overlay 铺满并集且 topmost，
/// WindowFromPoint 永远返回自家 overlay，且无法“跳过”继续往下找。
/// EnumWindows 按 z 序枚举（最上层优先），第一个命中就是光标下的目标窗口；
/// 自家窗口（overlay/settings）经 skip 列表跳过，继续往下层找。
/// 桌面/任务栏/壁纸层（Progman/WorkerW/Shell_TrayWnd 系）与空标题窗口
/// 不是“可见窗口”，直接排除——对齐 Win11 窗口截图的语义。
pub fn top_window_at_point(pt: POINT, skip: &[isize]) -> Option<WindowRectInfo> {
    let mut found: Option<WindowRectInfo> = None;
    let q = TopWindowQuery {
        pt,
        skip,
        result: &mut found,
    };
    unsafe {
        // EnumWindows 同步返回：栈上 q 在调用期间始终有效（回调只在本调用内被调）
        let _ = EnumWindows(Some(top_window_enum), LPARAM(&q as *const _ as isize));
    }
    found
}

/// 窗口类名（诊断用：区域应用识别日志记录候选窗口类，定位残留壳窗口）
pub fn window_class(hwnd: HWND) -> String {
    let mut cls = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut cls) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&cls[..n as usize])
}

/// 与选区矩形相交的可见顶层窗口列表（新方案 6.x · 阶段3 应用识别数据源）：
/// 点命中（top_window_at_point）扩展为矩形相交——EnumWindows 全量枚举可见
/// 顶层窗口，与选区做 IntersectRect 相交判定，区域内每个应用窗口一个条目
/// （不停止枚举：区域内可同时有多个应用）。返回按 z 序（枚举序，最上层
/// 在前）；进程名由调用方 window_process_name 逐条取得并去重。
///
/// 过滤链对齐 top_window_at_point 窗口截图语义：skip 自家窗口 →
/// IsWindowVisible → SKIP_CLASS 系统壳 → 窗口面积 ≥16px → 相交区宽高均
/// ≥8px（温和噪声门槛：邻窗仅露 1-2px 边缘/边框虚影不认作区域内应用）→
/// 标题非空。每窗 DWM 帧查询有界（标题走 TITLE_CACHE 短 TTL），全量枚举
/// 可见窗百级仍为毫秒级，调用方跑 spawn_blocking 不阻塞 UI。
pub fn windows_intersecting(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    skip: &[isize],
) -> Vec<WindowRectInfo> {
    let rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    let mut out = Vec::new();
    let q = RegionQuery {
        rect,
        skip,
        result: &mut out,
    };
    unsafe {
        // EnumWindows 同步返回：栈上 q 在调用期间始终有效（回调只在本调用内被调）
        let _ = EnumWindows(Some(region_enum), LPARAM(&q as *const _ as isize));
    }
    remove_occluded(rect, skip, &mut out);
    out
}

/// 被遮挡候选剔除（2026-10-12 用户实机反馈「检测截取区域可见的失效」——矩形
/// 相交把被上层窗口盖住的窗口也列了出来）：全量枚举 z 序窗列表，对每个候选取
/// 其与选区的相交区 9 宫格采样点（中心/四角/四边中点），全部被更高 z 序的
/// 不透明窗口覆盖 → 剔除。采样点判定宁可保留（保真于「部分可见即算」）；
/// 不透明判据 = 非 WS_EX_TRANSPARENT 且非 DWM cloaked 且（非 layered 或
/// layered alpha ∉ (0,255)）。
fn remove_occluded(rect: RECT, skip: &[isize], out: &mut Vec<WindowRectInfo>) {
    if out.len() < 2 {
        return;
    }
    let mut list: Vec<(isize, RECT, bool)> = Vec::new();
    let q = OccludeQuery { skip, list: &mut list };
    unsafe {
        let _ = EnumWindows(Some(occlude_enum), LPARAM(&q as *const _ as isize));
    }
    out.retain(|info| {
        // 候选在 z 序列表中的位置 → 上方 = list[..idx]
        let Some(idx) = list.iter().position(|(h, _, _)| *h == info.hwnd) else {
            return true; // 未入遮挡列表（半透明候选等）：不做遮挡剔除，保留
        };
        let cand = RECT {
            left: info.x,
            top: info.y,
            right: info.x + info.w,
            bottom: info.y + info.h,
        };
        let mut inter = RECT::default();
        if !unsafe { IntersectRect(&mut inter, &cand, &rect) }.as_bool() {
            return true;
        }
        let w = inter.right - inter.left;
        let h = inter.bottom - inter.top;
        // 3×3 九宫格采样：中心 + 四角 + 四边中点——任一样本点可见即保留候选
        for fy in [0.0f32, 0.5, 1.0] {
            for fx in [0.0f32, 0.5, 1.0] {
                let px = inter.left + (w as f32 * fx) as i32;
                let py = inter.top + (h as f32 * fy) as i32;
                let mut covered = false;
                for (_, or, opaque) in list.iter().take(idx) {
                    if *opaque
                        && px >= or.left
                        && px < or.right
                        && py >= or.top
                        && py < or.bottom
                    {
                        covered = true;
                        break;
                    }
                }
                if !covered {
                    return true; // 任一样本点可见 → 保留候选
                }
            }
        }
        // 9 点全部被遮 → 剔除
        false
    });
}

/// 遮挡列表枚举回调上下文（z 序，含不透明性标记）。
struct OccludeQuery<'a> {
    skip: &'a [isize],
    list: &'a mut Vec<(isize, RECT, bool)>,
}

unsafe extern "system" fn occlude_enum(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let q = &mut *(lparam.0 as *mut OccludeQuery);
    let raw = hwnd.0 as isize;
    if q.skip.contains(&raw) {
        return BOOL(1);
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut cls = [0u16; 128];
    let n = GetClassNameW(hwnd, &mut cls);
    if n > 0 {
        let s = String::from_utf16_lossy(&cls[..n as usize]);
        if SKIP_CLASS.contains(&s.as_str()) {
            return BOOL(1);
        }
    }
    if let Some((x, y, w, h)) = visible_frame_rect(hwnd) {
        if w >= 16 && h >= 16 {
            q.list.push((
                raw,
                RECT {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                },
                window_opaque(hwnd),
            ));
        }
    }
    BOOL(1)
}

/// 窗口是否构成遮挡（不透明）：WS_EX_TRANSPARENT（穿透窗）/DWM cloaked（动画
/// 隐藏中）/layered 半透明（0<alpha<255）→ 不构成遮挡；其余视为不透明。
fn window_opaque(hwnd: HWND) -> bool {
    let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    if ex & WS_EX_TRANSPARENT.0 as i32 != 0 {
        return false;
    }
    let mut cloaked: u32 = 0;
    let cloaked_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    };
    if cloaked_ok && cloaked != 0 {
        return false;
    }
    if ex & WS_EX_LAYERED.0 as i32 != 0 {
        let mut alpha: u8 = 0;
        if unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), None) }.is_ok() {
            // alpha=0：未启用 per-pixel/alpha 混合（恒不透明）；0<alpha<255：半透明
            if alpha > 0 && alpha < 255 {
                return false;
            }
        }
    }
    true
}

/**
 * 任务栏按钮判据（2026-10-12 用户实测反馈「在前台可见的总会多」——列表混入
 * 无任务栏按钮的辅助窗口，如 explorer 任务栏 XAML island、IME 候选窗等。
 * 按微软官方英文文档 The Taskbar → Managing Taskbar Buttons
 * （learn.microsoft.com/en-us/windows/win32/shell/taskbar）：
 * 「The Shell creates a button on the taskbar whenever an application creates a
 * window that isn't owned. To ensure that the window button is placed on the
 * taskbar, create an unowned window with the WS_EX_APPWINDOW extended style.
 * To prevent the window button from being placed on the taskbar, create the
 * unowned window with the WS_EX_TOOLWINDOW extended style. As an alternative,
 * you can create a hidden window and make this hidden window the owner of your
 * visible window.」
 * 即：任务栏按钮窗 = 用户感知的「应用窗口」集合——无 owner（GW_OWNER）或
 * 带 WS_EX_APPWINDOW，且非 WS_EX_TOOLWINDOW / WS_EX_NOACTIVATE（后者见
 * Microsoft Learn 官方 Q&A 同判据代码）。区域应用识别只认此集合，辅助/
 * 壳/候选窗由 owner/样式位统一排除，不依赖逐个类名枚举。
 */
fn is_taskbar_app_window(hwnd: HWND) -> bool {
    let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as i32 != 0 {
        return false;
    }
    let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
    if owner.is_ok() && !owner.unwrap().is_invalid() {
        // owned 窗口：仅显式请求任务栏按钮（WS_EX_APPWINDOW）时算应用窗口
        return ex & WS_EX_APPWINDOW.0 as i32 != 0;
    }
    true
}

/// 矩形相交枚举回调上下文（栈上借用，EnumWindows 同步调用期间有效）。
struct RegionQuery<'a> {
    rect: RECT,
    skip: &'a [isize],
    result: &'a mut Vec<WindowRectInfo>,
}

unsafe extern "system" fn region_enum(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let q = &mut *(lparam.0 as *mut RegionQuery);
    let raw = hwnd.0 as isize;
    if q.skip.contains(&raw) {
        return BOOL(1); // 自家窗口：跳过
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    // 最小化窗口排除（2026-10-12 用户口径「区域内可见，最小化的不用」）：
    // IsWindowVisible 对最小化窗口仍返回 TRUE，且任务栏判据同样放行（最小化应用
    // 仍有任务栏按钮），唯一防线 DWM 可见帧对最小化窗口的行为未文档化（最小化
    // 动画中可能返回真实矩形）——必须用官方最小化判据 IsIconic（WS_MINIMIZE）显式排除
    if IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut cls = [0u16; 128];
    let n = GetClassNameW(hwnd, &mut cls);
    if n > 0 {
        let s = String::from_utf16_lossy(&cls[..n as usize]);
        if SKIP_CLASS.contains(&s.as_str()) || REGION_SKIP_CLASS.contains(&s.as_str()) {
            return BOOL(1);
        }
    }
    // 任务栏按钮判据（官方机制）：只认用户感知的应用窗口（见 is_taskbar_app_window）
    if !is_taskbar_app_window(hwnd) {
        return BOOL(1);
    }
    // 相交判定用 DWM 可见帧矩形（与点命中/窗口截图同口径）
    if let Some((x, y, w, h)) = visible_frame_rect(hwnd) {
        if w < 16 || h < 16 {
            return BOOL(1);
        }
        let win_rect = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        let mut inter = RECT::default();
        // 0.62：IntersectRect 返回 BOOL（非零=相交）；相交区过小不认（噪声门槛）
        if IntersectRect(&mut inter, &win_rect, &q.rect).as_bool()
            && inter.right - inter.left >= 8
            && inter.bottom - inter.top >= 8
        {
            let title = window_title(hwnd);
            if !title.trim().is_empty() {
                q.result.push(WindowRectInfo {
                    x,
                    y,
                    w,
                    h,
                    title,
                    hwnd: hwnd.0 as isize,
                    genuine: true,
                });
            }
        }
    }
    BOOL(1) // 收集全部相交窗口，不停止枚举
}

/// 枚举回调上下文（栈上借用，EnumWindows 同步调用期间有效）。
struct TopWindowQuery<'a> {
    pt: POINT,
    skip: &'a [isize],
    result: &'a mut Option<WindowRectInfo>,
}

/// 系统壳窗口 class（非常规窗口，窗口截图不认）：桌面（Progman/WorkerW）、任务栏。
pub(crate) const SKIP_CLASS: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

/// 区域应用识别额外壳 class（2026-10-12 用户实机反馈列表混入无关项——单独列表，
/// 不影响窗口截图/悬停高亮的 SKIP_CLASS 语义）：explorer 任务栏 XAML island、
/// TextInputHost/IME 候选窗宿主（Cicero 系）、UWP 应用壳宿主
/// （ApplicationFrameWindow，其真实应用进程另走后续阶段识别）。
const REGION_SKIP_CLASS: &[&str] = &[
    "XamlExplorerHostIslandWindow",
    "CicLoaderWndClass",
    "CiceroUIWndFrame",
    "ApplicationFrameWindow",
];

unsafe extern "system" fn top_window_enum(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let q = &mut *(lparam.0 as *mut TopWindowQuery);
    let raw = hwnd.0 as isize;
    if q.skip.contains(&raw) {
        return BOOL(1); // 自家窗口：跳过继续往下层找
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    // 不在此跳过 hung 窗口：IsHungAppWindow 被 MSDN 标注「not intended for general
    // use」，5s-PeekMessage 启发式对繁忙正常窗口误判 → 跳过真顶层窗致识别错。
    // 防「读标题阻塞」的正解在 window_title 内：SendMessageTimeoutW(SMTO_ABORTIFHUNG)
    // 有界读取，目标无响应即空串返回，探测恒快（不再 3s 卡死拖垮 hover 背压）。
    let mut cls = [0u16; 128];
    let n = GetClassNameW(hwnd, &mut cls);
    if n > 0 {
        let s = String::from_utf16_lossy(&cls[..n as usize]);
        if SKIP_CLASS.contains(&s.as_str()) {
            return BOOL(1);
        }
    }
    // 命中判定用 DWM 可见帧矩形（GetWindowRect 含不可见边框，高亮/成品图露缝隙）
    if let Some((x, y, w, h)) = visible_frame_rect(hwnd) {
        let hit =
            w >= 16 && h >= 16 && q.pt.x >= x && q.pt.x < x + w && q.pt.y >= y && q.pt.y < y + h;
        if hit {
            let title = window_title(hwnd);
            if !title.trim().is_empty() {
                *q.result = Some(WindowRectInfo {
                    x,
                    y,
                    w,
                    h,
                    title,
                    hwnd: hwnd.0 as isize,
                    genuine: true,
                });
                return BOOL(0); // z 序最上的目标窗口，停止枚举
            }
        }
    }
    BOOL(1)
}
