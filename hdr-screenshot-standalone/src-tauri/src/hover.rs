//! D41：窗口模式 hover 的后端状态源——遮挡表缓存 + WinEvent 失效 + 光标采样。
//!
//! 设计（07 §2.35 定稿）：
//! - 遮挡判据（Firefox/Chromium 窗口遮挡追踪器规则）与可见区域布尔在
//!   `core::sys::occlusion`（纯函数）；本模块只做 Win32 采集/表缓存/失效。
//! - 遮挡表只在首次/脏时重建：独立钩子线程（SetWinEventHook，仅置脏原子量）
//!   覆盖 Z 序/移动/最小化/显隐/cloaked/焦点等变化 + 每 PID 的 LOCATIONCHANGE；
//!   hover 采样只查表 + 按表版本/目标缓存的可见区域，不做 EnumWindows。
//!   钩子不可用 → 每次采样重建（正确性兜底）。
//! - 采样复用 hdr_layer 既有 S3 8ms `GetCursorPos` 轮询（本模块不新开轮询源/
//!   线程）；hdr_layer 在 `capture_mode==window && stage==Awake && 无选区/结果`
//!   时调用 `sample(pt)`。返回的 `HoverSnapshot` 是**全后端唯一 hover 状态**：
//!   可见区域（亮区）、完整窗口矩形（边框）与标题都由它派生。
//! - 自身窗口（overlay/settings/hdr_layer/burst）不参与目标与遮挡。
//! - D43：遮挡表枚举时同时读取目标窗口的 DWM 圆角偏好（attr 33）与贴靠状态
//!   （`IsWindowArranged`，动态解析，旧系统缺失按未贴靠）；快照携带物理圆角半径
//!   （推导在 `core::sys::occlusion::corner_radius_physical`，纯函数）。遮挡/可见
//!   区域矩形算法不变（D41/D42），圆角由 region 遮罩与 hover 边框消费。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use windows::core::{PCSTR, PCWSTR, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DeleteObject, GetWindowRgn, COMPLEXREGION, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GetAncestor, GetLayeredWindowAttributes, GetMessageW,
    GetWindowLongW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed,
    PeekMessageW, PostThreadMessageW, GA_ROOT, GWL_EXSTYLE,
    LAYERED_WINDOW_ATTRIBUTES_FLAGS, MSG, PM_NOREMOVE, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT,
};

use crate::core::sys::occlusion::{self, OccluderProps};
use crate::core::sys::{monitors, winext};
use crate::core::types::Rect;

// ============================== WinEvent 钩子（FFI） ==============================
// SetWinEventHook/UnhookWinEvent 在 windows crate 的 Win32_UI_Accessibility feature 下
// （当前 Cargo features 未启）；直接声明 user32 FFI，避免为两行绑定新增依赖特性。

#[repr(transparent)]
#[derive(Clone, Copy)]
struct WinEventHook(*mut core::ffi::c_void);

impl WinEventHook {
    fn is_invalid(self) -> bool {
        self.0.is_null() || self.0 as isize == -1
    }
}

type WinEventProc = Option<
    unsafe extern "system" fn(WinEventHook, u32, HWND, i32, i32, u32, u32),
>;

extern "system" {
    fn SetWinEventHook(
        eventmin: u32,
        eventmax: u32,
        hmodwineventproc: *mut core::ffi::c_void,
        pfnwineventproc: WinEventProc,
        idprocess: u32,
        idthread: u32,
        dwflags: u32,
    ) -> WinEventHook;
    fn UnhookWinEvent(hwineventhook: WinEventHook) -> i32;
}

// 事件常量（Win32 user32；避免为常量再开 feature，值与 SDK 一致）。
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_MOVESIZESTART: u32 = 0x000A;
const EVENT_SYSTEM_MOVESIZEEND: u32 = 0x000B;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_HIDE: u32 = 0x8003;
const EVENT_OBJECT_REORDER: u32 = 0x8004;
const EVENT_OBJECT_STATECHANGE: u32 = 0x800A;
const EVENT_OBJECT_CLOAKED: u32 = 0x8017;
const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;
const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
const WM_APP_SYNC_PIDS: u32 = 0x8000 + 41;
const OBJID_WINDOW: i32 = 0;

/// 钩子线程是否成功安装（OnceLock：首次采样线程安全初始化一次）。
static HOOKS_OK: OnceLock<bool> = OnceLock::new();
/// 钩子线程 OS 线程 id（PostThreadMessage 同步每 PID 的 LOCATIONCHANGE 钩子用）。
static HOOK_THREAD_ID: AtomicU64 = AtomicU64::new(0);
/// 遮挡表需要重建（事件回调只置此原子量）。
static DIRTY: AtomicBool = AtomicBool::new(true);
/// 当前表内可见窗口的 PID 集合（钩子线程据此增删 LOCATIONCHANGE 钩子）。
static LOC_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// hover 使能（capture_mode == window；由 set_capture_mode 命令/会话重置维护）。
static ENABLED: AtomicBool = AtomicBool::new(false);
/// 确认悬挂：点击确认已开始/进入完成态，忽略 hover 直到 Reset/重新使能。
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// 样本序号（hdr_layer 用于日志/防重入；本模块内部不依赖）。
static SAMPLE_SEQ: AtomicU64 = AtomicU64::new(0);
/// 诊断（NLS_D41LOG）：最近一次置脏事件（事件码 + hwnd），用于归因表重建来源。
static LAST_EVENT_CODE: AtomicU32 = AtomicU32::new(0);
static LAST_EVENT_HWND: AtomicIsize = AtomicIsize::new(0);

/// hover 快照（屏幕物理坐标）：后端唯一 hover 状态。
#[derive(Clone, Debug, PartialEq)]
pub struct HoverSnapshot {
    /// 目标窗口句柄（WGC 预热用）
    pub hwnd: isize,
    /// 完整窗口标题（空标题窗口不作为目标，因此非空）
    pub title: String,
    /// 完整窗口矩形（DWM extended frame bounds，屏幕物理；边框/标题定位用）
    pub frame: Rect,
    /// 可见区域（屏幕物理，互不重叠矩形并集；空 = 无可见部分 → 不亮）
    pub visible: Vec<Rect>,
    /// 目标窗口中心所在显示器物理矩形（标题 DPI 逻辑空间/阈值判定用）
    pub monitor: Rect,
    /// 该显示器 scale k（chrome 逻辑尺寸 → 物理像素）
    pub scale: f64,
    /// D43：目标窗口物理圆角半径（由 DWM 角偏好 + 最大化/贴靠/全屏 + 屏 scale 推导；
    /// 0 = 直角）。hover 边框与 region 遮罩的唯一圆角来源。
    pub corner_radius: i32,
}

#[derive(Clone)]
struct MonitorLite {
    rect: Rect,
    work: Rect,
    scale: f64,
}

#[derive(Clone)]
struct Entry {
    hwnd: isize,
    /// 完整窗口矩形（DWM extended frame bounds，屏幕物理）
    rect: Rect,
    /// 目标查找用：系统壳 class（桌面/任务栏）
    skip_class: bool,
    /// 是否构成遮挡（可见且完全不透明）
    occluder: bool,
    /// 遮挡减法用矩形（最大化钳到工作区；非遮挡者无意义）
    occluder_rect: Rect,
    /// D43：DWM 圆角偏好（attr 33；查询失败 = DONOTROUND）
    corner_pref: i32,
    /// D43：最大化（IsZoomed）
    zoomed: bool,
    /// D43：贴靠（IsWindowArranged；旧系统无此 API → false）
    arranged: bool,
}

struct Table {
    entries: Vec<Entry>,
    monitors: Vec<MonitorLite>,
    version: u64,
    /// 可见区域缓存：同一表版本、同目标 hwnd+rect 复用（鼠标在窗内移动不重算布尔）
    last: Option<(isize, Rect, Vec<Rect>)>,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);
static TABLE_VER: AtomicU64 = AtomicU64::new(0);

/// 事件回调（钩子线程消息泵内被调用）：只置脏，不做 Win32 重活。
unsafe extern "system" fn event_cb(
    _hook: WinEventHook,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // 只处理窗口对象事件（OBJID_WINDOW=0）；子对象（光标/文本/滚动条等）的
    // 显隐/状态/位置事件与顶层窗口遮挡无关，按 Firefox/Chromium 同口径过滤。
    if id_object != OBJID_WINDOW {
        return;
    }
    // 只认顶层窗口（GetAncestor(GA_ROOT)==hwnd）：子窗口的显隐/销毁/状态/位置
    // 事件不改变顶层窗口的遮挡关系（Firefox/Chromium 只跟踪顶层窗口；Chromium 对
    // DESTROY 也只对已知顶层遮挡窗重算）。无 hwnd 的系统事件直接忽略。
    if hwnd.0.is_null() {
        return;
    }
    if GetAncestor(hwnd, GA_ROOT) != hwnd {
        return;
    }
    // DESTROY/HIDE 只对遮挡表里已跟踪的可见窗口重算（Chromium 同口径：忽略无关
    // 顶层窗/后台辅助窗销毁，避免静止悬停时被无关窗口生命周期反复置脏）。
    if event == EVENT_OBJECT_DESTROY || event == EVENT_OBJECT_HIDE {
        let tracked = match TABLE.try_lock() {
            Ok(g) => match &*g {
                Some(t) => t.entries.iter().any(|e| e.hwnd == hwnd.0 as isize),
                None => true,
            },
            Err(std::sync::TryLockError::WouldBlock) => true,
            Err(std::sync::TryLockError::Poisoned(_)) => true,
        };
        if !tracked {
            return;
        }
    }
    LAST_EVENT_CODE.store(event, Ordering::Relaxed);
    LAST_EVENT_HWND.store(
        match hwnd.0 as isize {
            x if x < 0 => 0,
            x => x,
        },
        Ordering::Relaxed,
    );
    DIRTY.store(true, Ordering::SeqCst);
}

fn register_range(min: u32, max: u32, pid: u32) -> WinEventHook {
    unsafe {
        SetWinEventHook(
            min,
            max,
            core::ptr::null_mut(),
            Some(event_cb),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    }
}

/// 钩子线程：独立消息泵；事件回调只置脏；按 LOC_PIDS 增删每 PID LOCATIONCHANGE 钩子。
fn hook_thread_main(tx: mpsc::Sender<bool>) {
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let tid = unsafe { GetCurrentThreadId() };
    HOOK_THREAD_ID.store(tid as u64, Ordering::SeqCst);
    let ranges: [(u32, u32); 7] = [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER),
        (EVENT_OBJECT_STATECHANGE, EVENT_OBJECT_STATECHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ];
    let mut hooks: Vec<WinEventHook> = Vec::new();
    for (min, max) in ranges {
        let h = register_range(min, max, 0);
        if h.is_invalid() {
            unsafe {
                for h in hooks {
                    let _ = UnhookWinEvent(h);
                }
            }
            let _ = tx.send(false);
            return;
        }
        hooks.push(h);
    }
    let _ = tx.send(true);
    let mut loc: HashMap<u32, WinEventHook> = HashMap::new();
    loop {
        let mut msg = MSG::default();
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        if msg.message == WM_APP_SYNC_PIDS {
            let wanted: Vec<u32> = LOC_PIDS
                .lock()
                .map(|v| v.clone())
                .unwrap_or_default();
            loc.retain(|pid, h| {
                let keep = wanted.contains(pid);
                if !keep {
                    unsafe {
                        let _ = UnhookWinEvent(*h);
                    }
                }
                keep
            });
            for pid in wanted {
                if let std::collections::hash_map::Entry::Vacant(e) = loc.entry(pid) {
                    let h = register_range(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, pid);
                    if !h.is_invalid() {
                        e.insert(h);
                    }
                }
            }
        } else {
            unsafe {
                DispatchMessageW(&msg);
            }
        }
    }
    unsafe {
        for h in hooks {
            let _ = UnhookWinEvent(h);
        }
        for (_, h) in loc {
            let _ = UnhookWinEvent(h);
        }
    }
}

/// 惰性安装钩子线程；返回是否可用（失败 → 采样时每次重建表兜底）。
fn ensure_hooks() -> bool {
    *HOOKS_OK.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new()
            .name("d41-occlusion-hooks".to_string())
            .spawn(move || hook_thread_main(tx))
            .is_ok();
        if !spawned {
            crate::nlog_warn!("[hover] 遮挡事件钩子线程创建失败 → 每次采样重建遮挡表");
            return false;
        }
        let ok = rx
            .recv_timeout(std::time::Duration::from_millis(1500))
            .unwrap_or(false);
        if !ok {
            crate::nlog_warn!("[hover] SetWinEventHook 注册失败 → 每次采样重建遮挡表");
        }
        ok
    })
}

/// 每 PID LOCATIONCHANGE 钩子同步（重建表后调用；钩子线程可能尚未起/失败 → 跳过）。
fn publish_pids(table: &Table) {
    if !ensure_hooks() {
        return;
    }
    let own_pid = unsafe { GetCurrentProcessId() };
    let mut pids: Vec<u32> = Vec::new();
    for e in &table.entries {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(HWND(e.hwnd as *mut core::ffi::c_void), Some(&mut pid));
        }
        if pid != 0 && pid != own_pid && !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    if let Ok(mut guard) = LOC_PIDS.lock() {
        *guard = pids;
    }
    let tid = HOOK_THREAD_ID.load(Ordering::SeqCst) as u32;
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_APP_SYNC_PIDS, WPARAM(0), LPARAM(0));
        }
    }
}

fn own_handles() -> [isize; 4] {
    [
        crate::window_manager::OVERLAY_HWND.load(Ordering::SeqCst),
        crate::window_manager::settings_hwnd(),
        crate::hdr_layer::hwnd(),
        crate::burst_win::hwnd(),
    ]
}

fn rect_of(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

fn point_in(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

/// 目标窗口中心所在显示器（兜底：与窗口相交面积最大者；再兜底 None）。
fn monitor_for_frame(mons: &[MonitorLite], frame: Rect) -> Option<&MonitorLite> {
    let cx = frame.x + frame.width / 2;
    let cy = frame.y + frame.height / 2;
    if let Some(m) = mons.iter().find(|m| point_in(m.rect, cx, cy)) {
        return Some(m);
    }
    let mut best: Option<(&MonitorLite, i64)> = None;
    for m in mons {
        if let Some(i) = occlusion::intersect(m.rect, frame) {
            let a = i.width as i64 * i.height as i64;
            if best.map(|(_, b)| a > b).unwrap_or(true) {
                best = Some((m, a));
            }
        }
    }
    best.map(|(m, _)| m)
}

struct RawEntry {
    hwnd: isize,
    rect: Rect,
    skip_class: bool,
    occluder: bool,
    zoomed: bool,
    arranged: bool,
    corner_pref: i32,
}

struct EnumCtx {
    raw: Vec<RawEntry>,
}

/// D43：`IsWindowArranged`（user32，Win10 1903+，无导入库/头文件 → 运行时动态解析；
/// 旧系统缺符号时返回 false，不阻止进程加载）。返回 true = 窗口被贴靠/排布。
fn is_window_arranged(hwnd: HWND) -> bool {
    type IsWindowArrangedFn = unsafe extern "system" fn(HWND) -> BOOL;
    static FN: OnceLock<Option<IsWindowArrangedFn>> = OnceLock::new();
    let f = FN.get_or_init(|| unsafe {
        let name: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        let module = GetModuleHandleW(PCWSTR(name.as_ptr())).ok()?;
        let proc = GetProcAddress(module, PCSTR(c"IsWindowArranged".as_ptr() as *const u8))?;
        // SAFETY：按 SDK 声明签名 BOOL IsWindowArranged(HWND)。
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            IsWindowArrangedFn,
        >(proc))
    });
    match f {
        Some(func) => unsafe { func(hwnd).as_bool() },
        None => false,
    }
}

unsafe extern "system" fn enum_occlusion(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    // 不可见/最小化：既不是目标也不构成遮挡（Firefox 规则）
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let Some((x, y, w, h)) = winext::visible_frame_rect(hwnd) else {
        return BOOL(1);
    };
    if w <= 0 || h <= 0 {
        return BOOL(1);
    }
    let mut cloaked: u32 = 0;
    let cloaked_ok = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut _ as *mut core::ffi::c_void,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok();
    if cloaked_ok && cloaked != 0 {
        // cloaked（其它虚拟桌面/隐藏）既不可见也不遮挡
        return BOOL(1);
    }
    let class = winext::window_class(hwnd);
    let taskbar = class == "Shell_TrayWnd";
    let skip_class = winext::SKIP_CLASS.contains(&class.as_str());
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);

    let mut props = OccluderProps {
        visible: true,
        iconic: false,
        ex_transparent: ex & WS_EX_TRANSPARENT.0 as i32 != 0,
        ex_toolwindow: ex & WS_EX_TOOLWINDOW.0 as i32 != 0,
        ex_layered: ex & WS_EX_LAYERED.0 as i32 != 0,
        class_is_taskbar: taskbar,
        layered_attr_ok: false,
        layered_flags: 0,
        layered_alpha: 0,
        region_complex: false,
        cloaked: false,
        rect_empty: false,
    };
    if props.ex_layered {
        let mut alpha: u8 = 0;
        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok() {
            props.layered_attr_ok = true;
            props.layered_alpha = alpha;
            props.layered_flags = flags.0;
        }
    }
    let hrgn = CreateRectRgn(0, 0, 0, 0);
    let region = GetWindowRgn(hwnd, hrgn);
    props.region_complex = region == COMPLEXREGION;
    let _ = DeleteObject(HGDIOBJ(hrgn.0));

    let occluder = occlusion::is_fully_opaque(&props);
    let zoomed = IsZoomed(hwnd).as_bool();
    let arranged = is_window_arranged(hwnd);
    // D43：DWM 圆角偏好（attr 33）。旧系统/查询失败 → DONOTROUND（不圆角，安全）。
    let mut corner_pref: i32 = occlusion::CORNER_PREF_DONOTROUND;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &mut corner_pref as *mut _ as *mut core::ffi::c_void,
        std::mem::size_of::<i32>() as u32,
    )
    .is_err()
    {
        corner_pref = occlusion::CORNER_PREF_DONOTROUND;
    }
    ctx.raw.push(RawEntry {
        hwnd: hwnd.0 as isize,
        rect: rect_of(x, y, w, h),
        skip_class,
        occluder,
        zoomed,
        arranged,
        corner_pref,
    });
    BOOL(1)
}

fn build_table() -> Table {
    let mons: Vec<MonitorLite> = monitors::enumerate()
        .into_iter()
        .map(|m| MonitorLite {
            rect: m.rect,
            work: m.work_rect,
            scale: if m.scale.is_finite() && m.scale > 0.0 { m.scale } else { 1.0 },
        })
        .collect();
    let mut ctx = EnumCtx { raw: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(enum_occlusion), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }
    let entries = ctx
        .raw
        .into_iter()
        .map(|r| {
            let occluder_rect = if r.occluder {
                match monitor_for_frame(&mons, r.rect) {
                    Some(m) => occlusion::maximized_occluder_rect(r.rect, m.work, r.zoomed),
                    None => occlusion::maximized_occluder_rect(
                        r.rect,
                        r.rect,
                        r.zoomed,
                    ),
                }
            } else {
                r.rect
            };
            Entry {
                hwnd: r.hwnd,
                rect: r.rect,
                skip_class: r.skip_class,
                occluder: r.occluder,
                occluder_rect,
                corner_pref: r.corner_pref,
                zoomed: r.zoomed,
                arranged: r.arranged,
            }
        })
        .collect();
    Table {
        entries,
        monitors: mons,
        version: TABLE_VER.fetch_add(1, Ordering::SeqCst) + 1,
        last: None,
    }
}

/// 取当前表（脏则重建），执行闭包。表重建在调用线程（hdr_layer 渲染线程）按需执行；
/// WinEvent 只置脏，不在钩子线程做重活。
fn with_table<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    let hooks_ok = ensure_hooks();
    let mut guard = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let need_rebuild =
        guard.is_none() || !hooks_ok || DIRTY.swap(false, Ordering::SeqCst);
    if need_rebuild {
        // 先清脏再枚举：枚举期间到达的事件会重新置脏，下次采样再重建（不漏更新）。
        let t = build_table();
        register_debug(t.entries.len());
        publish_pids(&t);
        *guard = Some(t);
    }
    f(guard.as_mut().expect("table built above"))
}

fn register_debug(n: usize) {
    if std::env::var("NLS_D41LOG").is_ok() {
        let code = LAST_EVENT_CODE.swap(0, Ordering::Relaxed);
        let eh = LAST_EVENT_HWND.swap(0, Ordering::Relaxed);
        let etitle = if eh != 0 {
            winext::window_title(HWND(eh as *mut core::ffi::c_void))
        } else {
            String::new()
        };
        crate::nlog!(
            "[hover] 遮挡表重建 hwnd数={} 触发事件=0x{code:x} hwnd={eh} class={:?} title={etitle:?} t={:?}",
            n,
            if eh != 0 { winext::window_class(HWND(eh as *mut core::ffi::c_void)) } else { String::new() },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
    }
}

fn snapshot_for(table: &mut Table, pt: POINT) -> Option<HoverSnapshot> {
    let own = own_handles();
    let mut hit: Option<(usize, String)> = None;
    for (i, e) in table.entries.iter().enumerate() {
        if e.hwnd == 0
            || own.contains(&e.hwnd)
            || e.skip_class
            || e.rect.width < 16
            || e.rect.height < 16
            || !point_in(e.rect, pt.x, pt.y)
        {
            continue;
        }
        let title = winext::window_title(HWND(e.hwnd as *mut core::ffi::c_void));
        if !title.trim().is_empty() {
            hit = Some((i, title));
            break;
        }
    }
    let (idx, title) = hit?;
    let target = table.entries[idx].clone();
    let mon = match monitor_for_frame(&table.monitors, target.rect) {
        Some(m) => m.clone(),
        None => return None,
    };
    // D43：圆角半径（唯一来源）= DWM 偏好 + 最大化/贴靠/全屏 + 目标屏 scale。
    // 全屏判定：完整窗口矩形覆盖所在显示器物理矩形（最大化另由 IsZoomed 判定）。
    let fullscreen = target.rect.x <= mon.rect.x
        && target.rect.y <= mon.rect.y
        && target.rect.x.saturating_add(target.rect.width)
            >= mon.rect.x.saturating_add(mon.rect.width)
        && target.rect.y.saturating_add(target.rect.height)
            >= mon.rect.y.saturating_add(mon.rect.height);
    let corner_radius = occlusion::corner_radius_physical(
        target.corner_pref,
        target.zoomed,
        target.arranged,
        fullscreen,
        mon.scale,
    );
    let visible = match &table.last {
        Some((h, r, v)) if *h == target.hwnd && *r == target.rect => v.clone(),
        _ => {
            let occluders: Vec<Rect> = table.entries[..idx]
                .iter()
                .filter(|e| e.occluder && !own.contains(&e.hwnd))
                .map(|e| e.occluder_rect)
                .collect();
            let mons: Vec<Rect> = table.monitors.iter().map(|m| m.rect).collect();
            let v = occlusion::visible_region(target.rect, &mons, &occluders);
            table.last = Some((target.hwnd, target.rect, v.clone()));
            v
        }
    };
    // 仅在「目标或表版本变化」时记录样本（NLS_D41LOG=1），静止悬停不刷屏。
    static LAST_LOG: Mutex<Option<(u64, isize)>> = Mutex::new(None);
    if std::env::var("NLS_D41LOG").is_ok() {
        let key = (table.version, target.hwnd);
        let changed = LAST_LOG
            .lock()
            .map(|mut g| {
                let changed = *g != Some(key);
                if changed {
                    *g = Some(key);
                }
                changed
            })
            .unwrap_or(false);
        if changed {
            let seq = SAMPLE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            crate::nlog!(
                "[hover] 样本#{seq} 表v{} 目标 hwnd={} frame=({},{} {}x{}) 可见块={} scale={} 圆角={}px(pref={},zoomed={},arranged={},fullscreen={}) 标题={:?}",
                table.version,
                target.hwnd,
                target.rect.x,
                target.rect.y,
                target.rect.width,
                target.rect.height,
                visible.len(),
                mon.scale,
                corner_radius,
                target.corner_pref,
                target.zoomed,
                target.arranged,
                fullscreen,
                title
            );
        }
    }
    Some(HoverSnapshot {
        hwnd: target.hwnd,
        title,
        frame: target.rect,
        visible,
        monitor: mon.rect,
        scale: mon.scale,
        corner_radius,
    })
}

/// 由 hdr_layer 的 S3 轮询节拍调用（传入同一次 GetCursorPos 结果）：查表 + 缓存。
/// `None` = 光标下无目标窗口（空桌面/最小化等）→ 清 hover 亮区/chrome。
pub fn sample(pt: POINT) -> Option<HoverSnapshot> {
    with_table(|table| snapshot_for(table, pt))
}

/// 捕获模式切换/会话重置时调用：window 模式使能（清脏以刷新显示器/窗口表），
/// 其它模式关闭。
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
    SUSPENDED.store(false, Ordering::SeqCst);
    if on {
        DIRTY.store(true, Ordering::SeqCst);
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// 确认点击开始（或进入完成态）：悬挂 hover，直到 Reset/模式切换重新武装。
pub fn suspend() {
    SUSPENDED.store(true, Ordering::SeqCst);
}

/// 回到 Awake 编辑态（Reset/取消）/模式切换：恢复 hover。
pub fn resume() {
    SUSPENDED.store(false, Ordering::SeqCst);
}

pub fn suspended() -> bool {
    SUSPENDED.load(Ordering::SeqCst)
}

// 标题布局（旧前端 CSS 实测对齐：左边 = 框左 + 10 逻辑（框线 2 + 内距 8）；框顶距
// 屏顶 >30 逻辑时放框上（顶 = 框顶 − 25 逻辑 = 2−27），否则框内（顶 = 框顶 + 10 逻辑
// = 2+8）；外宽 = 标题纹理自然宽（纹理渲染色时已按目标窗口宽截断，见 hdr_chrome）；
// 高度 19.5 逻辑）由 `title_above` + `title_layout_at` 组成（D43：支持动画插值框的
// f32 位置与固定上/下档位）。位置/尺寸均为屏幕物理像素。

/// D43：标题放置判定（旧 CSS：框顶距屏顶 >30 逻辑 → 放框上，否则框内）。
pub fn title_above(frame: Rect, monitor: Rect, scale: f64) -> bool {
    let k = if scale.is_finite() && scale > 0.0 { scale as f32 } else { 1.0 };
    (frame.y - monitor.y) as f32 / k > 30.0
}

/// D43：hover 动画期标题布局（位置随插值框的 f32 上下左右走；"上/下"档位由标题自身
/// 目标在放置时固定，避免跨阈值抖动；宽度 = 标题纹理自然宽——纹理已按其目标窗口宽
/// 截断，动画中不再用插值框宽二次钳制，防文本被压扁）。
pub fn title_layout_at(
    frame_x: f32,
    frame_y: f32,
    scale: f64,
    above: bool,
    natural_outer_w: f32,
    natural_outer_h: f32,
) -> (i32, i32, i32, i32) {
    let k = if scale.is_finite() && scale > 0.0 { scale as f32 } else { 1.0 };
    let border = 2.0 * k;
    let left = frame_x + border + 8.0 * k;
    let top = if above {
        frame_y + border - 27.0 * k
    } else {
        frame_y + border + 8.0 * k
    };
    let w = natural_outer_w.max(1.0);
    let h = natural_outer_h.max(1.0);
    (left.round() as i32, top.round() as i32, w.round() as i32, h.round() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, width: w, height: h }
    }

    /// D41/D43：旧布局口径（上/下档位 + f32 框位置）——测试辅助。
    fn layout(
        frame: Rect,
        mon: Rect,
        k: f64,
        natural_w: f32,
        natural_h: f32,
    ) -> (i32, i32, i32, i32) {
        title_layout_at(
            frame.x as f32,
            frame.y as f32,
            k,
            title_above(frame, mon, k),
            natural_w,
            natural_h,
        )
    }

    /// 与旧前端 DOM 探针逐数字对齐（主屏 CSS=逻辑）：
    /// winFrame [480,750,344,259] → winTitle [490,725,172.3,19.5]。
    #[test]
    fn title_layout_matches_dom_probe_main_screen() {
        // CSS [480,750,344,259]（主屏 CSS=物理/2）→ 物理 [960,1500,688,518]
        let frame = r(960, 1500, 688, 518);
        let mon = r(0, 0, 2880, 1800);
        let (x, y, w, h) = layout(frame, mon, 2.0, 172.3 * 2.0, 19.5 * 2.0);
        assert_eq!((x, y, w, h), (980, 1450, 345, 39));
    }

    /// TV（scale=1，monitor origin (487,-1080)）：winFrame CSS [402.5,65,347,259.5]
    /// → 物理 (805,-950,694,519)；标题 CSS [407.5,52.5,86.15,9.75] → 物理
    /// (815,-975,172.3,19.5)。
    #[test]
    fn title_layout_matches_dom_probe_tv_screen() {
        let frame = r(805, -950, 694, 519);
        let mon = r(487, -1080, 1920, 1080);
        let (x, y, w, h) = layout(frame, mon, 1.0, 172.3, 19.5);
        assert_eq!((x, y, w, h), (815, -975, 172, 20));
    }

    #[test]
    fn title_layout_below_when_frame_near_top() {
        let frame = r(100, 10, 300, 200);
        let mon = r(0, 0, 1920, 1080);
        // 逻辑 y=10 ≤30 → 框内：top = 10 + 2 + 8 = 20；left = 100+10=110
        let (x, y, _, _) = layout(frame, mon, 1.0, 50.0, 19.5);
        assert_eq!((x, y), (110, 20));
    }

    #[test]
    fn title_layout_at_keeps_natural_texture_width() {
        // D43：纹理宽已由渲染按目标窗口宽截断；布局不再二次钳制（动画中不压扁文本）。
        let (_, _, w, _) = title_layout_at(0.0, 100.0, 2.0, true, 200.0, 39.0);
        assert_eq!(w, 200);
        // 标题位置随插值框 f32 坐标移动（同一档位、同一尺寸）。
        let (x0, y0, _, _) = title_layout_at(10.0, 100.0, 1.0, false, 50.0, 20.0);
        let (x1, y1, _, _) = title_layout_at(60.5, 140.5, 1.0, false, 50.0, 20.0);
        assert_eq!((x0, y0), (20, 110));
        assert_eq!((x1, y1), (71, 151));
    }

    #[test]
    fn title_layout_scales_with_scale() {
        let frame = r(100, 200, 600, 400);
        let mon = r(0, 0, 2880, 1800);
        let (x1, y1, w1, _) = layout(frame, mon, 1.0, 100.0, 19.5);
        let (x2, y2, w2, _) = layout(frame, mon, 2.0, 200.0, 39.0);
        assert_eq!((x1, y1, w1), (110, 175, 100));
        assert_eq!((x2, y2, w2), (120, 150, 200));
    }
}
