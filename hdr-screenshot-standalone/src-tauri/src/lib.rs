//! NanaShot 独立发行版（薄壳）：窗口创建、插件注册、命令注册。
//! 业务逻辑全部在 `core`（零 Tauri 依赖）与 `window_manager`。

mod commands;
/// 纯逻辑层（零 Tauri 依赖）：对集成测试公开，产品二进制内仅库内使用。
pub mod core;
/// 全局热键自实现通道（r10）：RegisterHotKey + 隐藏消息窗 + 指纹日志。
mod hotkey_win;
/// 原生 HDR 垫层（P2 阶段 B 后端，2026-09-04）：实验开关默认关闭。
mod hdr_layer;
mod hdr_chrome;
/// D44：统一动效令牌（后端镜像，唯一数字来源 = 前端 src/motion/tokens.ts）。
mod motion;
mod hover;
/// 手势自驱（P3）：拖拽期前端只发起点，后端每帧读光标算 hole——
/// 读到的光标与画出的洞在同一帧内成立，消除跨合成器的相位差。
mod gestures;
mod preview_store;
/// 2.2 图形标注 D2D1 渲染器（主线 B 阶段2）：AnnoEl 几何 → ID2D1PathGeometry →
/// 离屏 FP16 scRGB 纹理 → compose 合成层（旧 `NLS_HDR_ANNO` 门控已退役·恒开）。
mod anno_d2d;
/// 2.2(e) compose 统一管线（决策 #12）：显示 + 导出唯一渲染源·指令流切片多 Pass
/// （内容层严格 Z-order + Ping-Pong FP16 交替 + 末步 UI 覆盖 Pass 永久置顶）。
/// 恒开：hdr_layer 经 recompose → compose 合成；成品图 surface 采其结果作 overlay。
mod compose;
/// GPU 公共原语（HLSL 运行时编译 / FP16 纹理创建 / 全屏三角 VS / cbuffer 槽位常量）：
/// hdr_layer 与 compose 共用，依赖方向单向向下（根治二者历史上的互相引用）。
mod gpu_util;
/// 无阻塞日志（输入关键路径不产生 stdout 阻塞点，2026-08-31 性能架构重构）。
mod logger;
/// 触控板 HID 原始触点通道（完成态双指平移；原 scroll/tp.rs，S1 共享点提取）。
mod trackpad;
/// Raw Input 常驻注册与分派（键盘健康观测 + Alt 跟踪 + 触控板派发；S1 提取）。
mod input_raw;
mod window_manager;
/// 启动子系统（2026-11-29 方案 v1）：车道 B 页面状态机 + 统一预算。
mod startup;
/// 后→前高频有序流（P1）：Event 只传生命周期，触控板双指平移 / 成品图放置 rect
/// 走 `tauri::ipc::Channel`（官方定位：事件是低频广播，Channel 有序且更省）。
mod sync_streams;
/// 连拍反馈原生透传小窗（连拍全案 §3）：边缘光晕 + 右上角 Toast 对账，常驻复用。
mod burst_win;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// D48 取证探针（默认关；`NLS_D48LOG=1` 开启）：只打点/计时，不改任何路径。
/// 覆盖「热键→抓帧→快照→hdr-layer 建链/首帧→自动确认/放置→D34 时间线」逐阶段，
/// 用于确认全屏（并集 2880×2880）卡点归属。与 NLS_HDR_PROF/FRAMELOG 等既有探针
/// 同性质：环境变量显式开启，默认零输出/零行为变化。
pub(crate) fn d48_log_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NLS_D48LOG").is_ok())
}

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::PageLoadEvent,
    AppHandle, Emitter, Manager,
};

/// 热键解析/注册/注销已迁至 hotkey_win 自实现通道（r10：tauri 插件事件丢失
/// 无日志可归因，自实现全链路打点 + 前台窗口指纹）。
/// 最近一次 overlay show 的时刻（N3 修复 · 2026-11-27 压测）：热键语义「可见→收口」
/// 在窗口已 show 但 hdr_layer 首帧未出（约 200~400ms）时会闪一下——该窗口内的第二次
/// 按键改为忽略（不当作取消）；超过阈值仍按原语义收口。0 = 尚未 show 过。
static LAST_SHOW_MS: AtomicU64 = AtomicU64::new(0);
/// N3 去抖阈值：show 之后这段时间内的重复键忽略。
const REPEAT_KEY_DEBOUNCE_MS: u64 = 400;

/// A1 修复（2026-11-27）：页面未就绪时**先出画面**（hdr_layer 冻结帧 + 压暗），把 UI
/// 载荷挂起，等前端 `overlay_page_ready` 握手后补发——「按下去立刻有画面」不再依赖
/// WebView2 首航。新会话/收口会清空，避免迟到握手把上一次会话画回去。
static PENDING_UI: Mutex<Option<PendingUi>> = Mutex::new(None);
/// 主线程 id（窗口创建必须在主线程）。
static MAIN_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 单实例互斥体句柄（进程生命周期保活）。
static SINGLE_INSTANCE_HANDLE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);


/// 挂起的 UI 载荷（一次会话的量：快照事件 + dpr）。
struct PendingUi {
    payload: OverlaySnapshotReady,
    dpr: f64,
}

/// 清空挂起载荷（新会话开始 / 会话收口时调用，防陈旧补发）。
pub(crate) fn clear_pending_ui() {
    *PENDING_UI.lock().unwrap() = None;
}

// ── 启动阶段打点（阶段化 S0 · 2026-11-29）──────────────────────────────────
// 启动链路此前只有 4 个零散打点（controller ready / setup 完成 / prewarm /
// 首航就绪），中间步骤靠日志归因，观感"碎"。这里显式登记 4 个阶段：
//   S1-kernel   日志/热键/panic 就绪（建窗之前）
//   S2-webview  两个 WebView2 controller ready（Tauri build 完成）
//   S3-wire     主线程接线完成（rawinput/burst/热键挂载/设置窗句柄）
//   S4-wgc      WGC 常驻会话建池完成（后台）
//   S4-overlay  首航预热完成（后台）
// 只记录相对进程入口的毫秒数，不参与任何控制流。
static STARTUP_T0: OnceLock<Instant> = OnceLock::new();
static STARTUP_PHASES: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// 记录一个启动阶段（任意线程可调；同名只留首次）。
pub(crate) fn startup_phase(name: &'static str) {
    let Some(t0) = STARTUP_T0.get() else {
        return;
    };
    let ms = t0.elapsed().as_millis() as u64;
    let mut rows = STARTUP_PHASES.lock().unwrap();
    if rows.iter().any(|(n, _)| *n == name) {
        return;
    }
    rows.push((name, ms));
    nlog!("[startup] phase {name} +{ms}ms");
}

/// 打印主链时序总表（setup 末尾；S4 两个阶段随后各自打点）。
fn startup_summary() {
    let Some(t0) = STARTUP_T0.get() else {
        return;
    };
    let mut rows = STARTUP_PHASES.lock().unwrap().clone();
    // 后台阶段（S4-wgc）可能比 S3 先打点：按时间排序，总表永远有序。
    rows.sort_by_key(|(_, ms)| *ms);
    let table = rows
        .iter()
        .map(|(n, ms)| format!("{n}={ms}ms"))
        .collect::<Vec<_>>()
        .join(" · ");
    nlog!(
        "[startup] 时序总表 总耗时 {}ms｜{}",
        t0.elapsed().as_millis(),
        table
    );
}

/// 设置窗 JS 就绪心跳陈旧阈值（ms）：心跳仅作失焦兜底的死页判据
/// （✕/Esc 全失效的渲染进程崩溃场景）。r13 起设置窗 config 预创建常驻
/// （与 overlay 同路径），前端 onMounted invoke settings_page_ready 刷新基线
/// + 30s 周期心跳；stale 判定只在失焦时执行（隐藏期窗口不可能失焦），
///   隐藏期 WebView2 timer 节流不构成误杀窗口。
const SETTINGS_READY_STALE_MS: u64 = 90_000;
/// 设置窗宽限期（ms）：心跳刷新后此窗口期内 Focused(false) 不判 stale——
/// present 序列（show/定位/置顶）的焦点抖动密集，防误杀（白窗闪灭双保险）。
const SETTINGS_READY_GRACE_MS: u64 = 10_000;
/// 设置窗关闭重入防护窗口期（ms）：hide 触发 Focused(false) 异步重入
/// close_settings_window，500ms 内重入忽略。
static SETTINGS_CLOSE_TS: AtomicU64 = AtomicU64::new(0);
/// open_settings 重入互斥（连点风暴防护）：执行中的重复调用直接忽略。
/// r13 后 open_settings_inner 为纯同步呈现（窗口已常驻，无创建/销毁），
/// 本互斥仅防连点重复 present 序列竞争（show 幂等无害，纯防御）。
static SETTINGS_OPENING: AtomicBool = AtomicBool::new(false);

/// 显示器载荷（随快照事件下发，批④混合 DPI UI 补偿）：物理矩形（并集坐标）
/// 与逐屏缩放比——WebView2 单窗口单 DPR（RasterizationScale 官方语义），跨混合
/// DPI 屏时高缩放屏区域的 css 尺寸 UI 显小，前端按 `屏 scale / WebView DPR`
/// 逐屏补偿（用户反馈：副屏 200% 缩放上 UI 很小）。
/// hdr（r10 显示链分层）：HDR 屏区域前端用 PQ canvas 直出真 HDR，
/// SDR 屏区域用 SDR JPEG（管线映射）——「全过程 HDR 屏原生 HDR 显示」
#[derive(serde::Serialize, Clone)]
struct OverlayMonitor {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f64,
    hdr: bool,
    /// 工作区矩形（并集坐标，扣除任务栏）：前端贴屏边 UI（顶部功能条/标注
    /// 工具栏/部分映射子栏/选区工具条）锚工作区而非全屏——任务栏带点击穿透
    /// （WM_NCHITTEST 返 HTTRANSPARENT，taskbar_strips_for），UI 落带即点击
    /// 穿透到任务栏 → overlay 失焦退出（实机「点完成闪退」根因：PartialBar
    /// 底部 32px 在带内，点「完成」穿透 → blur → dismiss 会话消失）。
    wx: i32,
    wy: i32,
    ww: i32,
    wh: i32,
    /// UI「屏幕1/屏幕2」屏序 = **Windows 显示器编号**（`MonitorInfo::display_num`，
    /// `06 §5` 第 6 条 2026-12-12 用户裁定：统一使用 Windows 的显示器编号，
    /// 不另行编号），与 `display::plan` 的 `ScreenPlan.num`、
    /// `region_resolve.screens[].num` 同源（同一物理屏同一编号）。
    num: i32,
}

/// overlay 快照就绪事件载荷（§B3 快照背景链，P0-INT-5 修复）：
/// 热键瞬间逐屏并行捕获 → 同步 WIC JPEG → base64 → `<img>` 背景。
/// 编码在 show 之前完成（present 链路同步段）：
/// show 瞬间背景即就绪，无「透明窗口透出真实桌面」的唤起闪烁。
#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct OverlaySnapshotReady {
    /// 虚拟桌面尺寸与并集原点（负坐标屏存在时 < 0），前端定位 <img> 用
    w: i32,
    h: i32,
    vx: i32,
    vy: i32,
    /// 捕获同步段耗时（热键 → overlay show），ms
    cap_ms: u64,
    /// overlay 快照编码同步段耗时（ms）：show 前完成，不再有异步窗口期
    encode_ms: u64,
    /// 落点屏矩形（并集物理坐标，D38：唤醒时鼠标/光标所在屏；历史字段名
    /// focusMon，焦点窗口不参与）：提示胶囊/全屏/动画按此屏锚定；
    /// 全零回退真实屏（前端 resolveAnchorMon）
    focus_mon_x: i32,
    focus_mon_y: i32,
    focus_mon_w: i32,
    focus_mon_h: i32,
    /// 同落点屏（D38：与 focusMon 同源，保留字段兼容前端几何）
    cursor_mon_x: i32,
    cursor_mon_y: i32,
    cursor_mon_w: i32,
    cursor_mon_h: i32,
    /// 本次会话捕获模式（"region"/"fullscreen"/"window"）：前端据此决定
    /// 交互态——region=框选就绪 / fullscreen=直接自动完成 / window=窗口高亮
    mode: String,
    /// 区域选区形状偏好（"rect"/"ellipse"/"free"）：唤起时作为初始形状
    /// （顶部功能条下拉与交互态同步，跨会话延续）
    shape: String,
    /// 统一显示管线**期望**标志（2026-09-06 语义修正）：true = 本会话为 HDR
    /// 环境（开关开 + scRGB 快照就绪），**期望** hdr_layer 承载内容显示。
    /// ⚠ 这是“期望”而非“已建成”——hdr_layer 线程异步启动，真正 ready 由独立
    /// 事件 `hdr-layer-ready` 通知（见 hdr_layer::present 生命周期契约）。
    /// 前端据此设 hdrExpected（决定是否隐藏 SDR 垫底），但 hdrLayerReady 必须
    /// 等 ready 事件（杜绝盲目信任导致的黑屏/透明）。
    /// false = 纯 SDR 环境（无 HDR 屏/开关关），前端正常走 JPEG 垫底（非降级）。
    hdr_expected: bool,
    /// 各显示器物理矩形 + 逐屏缩放比（批④混合 DPI UI 补偿，见 OverlayMonitor）
    monitors: Vec<OverlayMonitor>,
    /// 窗口设备像素比（scale_factor）：已弃用（2026-09-02 错位根治——后端
    /// scale_factor 与 Chromium RasterizationScale 可能不一致，前端用它直算
    /// 视口正是错位根因；前端以 innerWidth/devicePixelRatio 为唯一权威）。
    /// 字段保留仅兼容旧前端，新前端忽略。
    dpr: f64,
}


/// r15 诊断（设置窗「打不开」现场取证）：EnumWindows 枚举本进程全部顶层
/// 窗口（hwnd/类名/标题/可见性/样式）+ 定点句柄 IsWindow/pid/类名检查。
/// 定位矛盾现场：tauri 层 getter 全 Err（窗口不在 runtime 表）而 FindWindowW
/// 能找到 hwnd——到底是窗口已销毁、别的进程同名窗口、还是窗口从未进表，
/// 一次运行全见。纯 Win32 查询任意线程可用，不阻塞（只枚举本进程窗口）。
struct WinDiagEntry {
    hwnd: isize,
    class: String,
    title: String,
    visible: bool,
    style: isize,
}

type DiagCtx = (u32, Vec<WinDiagEntry>);

unsafe extern "system" fn diag_enum_proc(hwnd: windows::Win32::Foundation::HWND, lparam: windows::Win32::Foundation::LPARAM) -> windows::core::BOOL {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible, GWL_STYLE,
    };
    let (pid, entries) = &mut *(lparam.0 as *mut DiagCtx);
    let mut win_pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
    if win_pid != *pid {
        return windows::core::BOOL(1);
    }
    let mut cls = [0u16; 128];
    GetClassNameW(hwnd, &mut cls);
    let mut title = [0u16; 256];
    GetWindowTextW(hwnd, &mut title);
    entries.push(WinDiagEntry {
        hwnd: hwnd.0 as isize,
        class: String::from_utf16_lossy(&cls).trim_end_matches('\0').to_string(),
        title: String::from_utf16_lossy(&title).trim_end_matches('\0').to_string(),
        visible: IsWindowVisible(hwnd).as_bool(),
        style: GetWindowLongPtrW(hwnd, GWL_STYLE),
    });
    windows::core::BOOL(1)
}

fn diag_windows(tag: &str, focus: Option<isize>) {
    // 窗口全枚举诊断（r15）默认关闭（2026-09-19 根治设置窗「按 Esc 才弹出」）：
    // EnumWindows → 逐窗 GetWindowTextW 会向**其他线程/进程**的窗口发 WM_GETTEXT，
    // 遇忙/挂起线程（历史案例：标记期 WebView2 解码百 MB f16 卡顿）阻塞秒级——
    // 曾把设置窗 present 关键路径卡到 Esc 才弹（日志实证 present-show前 定点→枚举
    // 间隔 3.6s，ShowWindow 迟迟不执行）。铁律：诊断测点绝不可挂在用户感知关键
    // 路径上（否则测点本身放大卡顿，见记忆 e02c9d5d）。深调时 NLS_WIN_DIAG=1 开启。
    if std::env::var("NLS_WIN_DIAG").is_err() {
        return;
    }
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
    };
    let pid = std::process::id();
    if let Some(h) = focus {
        let hwnd = HWND(h as *mut _);
        let alive = unsafe { IsWindow(Some(hwnd)).as_bool() };
        let vis = unsafe { IsWindowVisible(hwnd).as_bool() };
        let mut cls = [0u16; 128];
        let cls_name = if unsafe { GetClassNameW(hwnd, &mut cls) } > 0 {
            String::from_utf16_lossy(&cls).trim_end_matches('\0').to_string()
        } else {
            "<无>".to_string()
        };
        let mut win_pid = 0u32;
        let owner_pid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut win_pid)) };
        nlog!(
            "[diag] {tag}: 定点 hwnd={h} is_window={alive} visible={vis} 所属线程={owner_pid} 本进程={pid} class=\"{cls_name}\""
        );
    }
    let entries: Vec<WinDiagEntry> = Vec::new();
    let mut ctx = (pid, entries);
    unsafe {
        let _ = EnumWindows(
            Some(diag_enum_proc),
            LPARAM(&mut ctx as *mut DiagCtx as isize),
        );
    }
    for e in &ctx.1 {
        nlog!(
            "[diag] {tag}: 枚举 hwnd={} visible={} class=\"{}\" title=\"{}\" style=0x{:X}",
            e.hwnd,
            e.visible,
            e.class,
            e.title,
            e.style
        );
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 启动计时起点（阶段化 S0 · 2026-11-29）：进程入口即开始——preinit 的几毫秒
    // 也计入；旧实现从 preinit 之后起算，打点口径偏小。
    let t_startup = Instant::now();
    let _ = STARTUP_T0.set(t_startup);
    // 无阻塞日志先行：后续主线程/输入路径日志全部经后台写出线程
    // （stdout 管道满时不再阻塞调用方——2026-08-31 性能架构重构）
    logger::init();
    // log 库日志器（r15）：wry 建窗失败只走 log::error!，注册后进入本项目
    // 日志文件——「设置窗打不开」长期无错误现场可归因的元凶（详见 logger.rs）
    logger::init_log_crate();
    // panic hook（日志 Step 4）：崩溃现场同步落盘 + 排干在途日志——崩溃无证词
    // （只能靠日志戛然而止反推）的取证链补齐。
    std::panic::set_hook(Box::new(logger::panic_flush));
    // 单实例（2026-12-01）：WebView2 的用户数据目录同一时间只允许一个进程使用；
    // 第二个实例的 webview 可能静默失败（页面永不加载、navigate 被吞）。
    // 命名互斥体保证「同一时刻只有一个实例拥有 hotkey / WebView2 profile」。
    {
        use windows::Win32::Foundation::GetLastError;
        use windows::Win32::System::Threading::CreateMutexW;
        let name = windows::core::w!("Global\\NanaShot.SingleInstance");
        match unsafe { CreateMutexW(None, true, name) } {
            Ok(h) => {
                let err = unsafe { GetLastError() };
                if err == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
                    nlog_warn!("[startup] 已有实例在运行（单实例互斥体已存在）→ 本实例退出");
                    eprintln!(
                        "[startup] NanaShot 已在运行（单实例保护）——本实例退出"
                    );
                    return;
                }
                // 进程生命周期内保持句柄（HANDLE 为 Copy、无 Drop，存静态即保活）
                SINGLE_INSTANCE_HANDLE.store(h.0 as isize, Ordering::SeqCst);
            }
            Err(e) => nlog_warn!("[startup] 单实例互斥体创建失败（继续启动）: {e}"),
        }
    }
    // ── dev-only 测试后门（2026-09-29 L1 补验；仅 debug 构建存在）────────
    // 启动时检查一次（零运行时开销）；[TEST] 前缀标识区分真实 panic/告警。
    // NAHIDA_TEST_PANIC：人为 panic → 验证 panic hook 崩溃证词（V4 实机）。
    // NAHIDA_TEST_CRIT_FLOOD：连发 600 条 WARN → 关键通道（512）满 → 丢弃计数
    // （2026-11-30 起不再同步写盘；health 行应报「关键通道满丢弃」）。
    if cfg!(debug_assertions) {
        if std::env::var("NAHIDA_TEST_PANIC").is_ok() {
            nlog_err!("[TEST] PANIC triggered by NAHIDA_TEST_PANIC（panic hook 证词验证）");
            panic!("[TEST] NAHIDA_TEST_PANIC 人为崩溃");
        }
        if std::env::var("NAHIDA_TEST_CRIT_FLOOD").is_ok() {
            for i in 0..600 {
                nlog_warn!("[TEST] CRIT_FLOOD {i}/600（关键通道满→丢弃计数验证）");
            }
        }
    }
    // N1 修复（2026-11-27 压测 S2/S7）：热键在建窗之前注册——Tauri 建两个 WebView2
    // 需约 0.5~0.6s，旧实现 setup 才注册，这期间按下的主键被静默吞掉（无 WM_HOTKEY、
    // 无日志）。preinit 只建消息窗 + RegisterHotKey；早期按下的键置 PENDING_PRESS，
    // setup 的 init 挂上 AppHandle 后补触发一次。配置键此时尚未 .manage()，直接读盘。
    // S1 内核 + P6 启动收敛（2026-11-29）：配置**只读一次盘**——这份同时喂给热键
    // preinit 与 .manage() 的运行时状态（旧实现 default / 日志目录 / 热键各读一次）。
    let settings0 = core::config::ConfigState::load_from_disk();
    {
        let hk = hotkey_win::parse(&settings0.hotkey).unwrap_or_else(hotkey_win::default_hotkey);
        let _ = hotkey_win::preinit(&hotkey_win::display(&hk));
    }
    startup_phase("S1-kernel");
    tauri::Builder::default()
        .manage(window_manager::WindowState::default())
        .manage(core::config::ConfigState::with_settings(settings0))
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            // 主线程 id（窗口创建必须在主线程：build() 在非主线程是异步投递，
            // 返回后 hwnd()/FindWindowW 都拿不到创建中窗口的句柄）。
            MAIN_TID.store(unsafe {
                windows::Win32::System::Threading::GetCurrentThreadId()
            }, Ordering::SeqCst);
            // 混合 DPI：按所有在线屏最大缩放钉死覆盖窗栅格基准（全组合）。
            window_manager::refresh_overlay_scale(app.handle());
            // 车道 B：页面状态机**不在这里复位**（2026-11-29 修正）：窗口在 setup
            // 之前就已创建并开始自加载（tauri.conf url=index.html），事件（355–402ms）
            // 早于 setup（431ms）。此处 init 会把 Loaded 打回 Cold、丢掉握手。
            // 状态默认就是 Cold（with_machine 懒建），无需初始化。
            // Feature D（2026-10-27）：注入自定义日志目录（设置里改过的）——logger
            // 写线程下一批即按新目录重开文件句柄；放在 setup 最前，尽量让后续
            // 启动期日志就落到用户指定目录。空串 = 默认（分环境 logs/）。
            {
                let ld = app.state::<core::config::ConfigState>().read().log_dir;
                let ld = ld.trim();
                crate::logger::set_log_dir_override(if ld.is_empty() {
                    None
                } else {
                    Some(std::path::PathBuf::from(ld))
                });
            }
            // D48：抓帧光标策略按用户设置初始化 WGC 会话（默认 captureCursor=false）。
            // 旧行为会话恒以 cursor=true 建流，热键抓帧时发现策略不一致就丢弃 latest
            // 等「下一帧」——静止副屏（无新帧）因此 150ms 超时降级 DXGI。会话按真实
            // 策略建流后，正常唤醒零光标切换、零丢帧等待（设置变更仍走 capture_fast
            // 的次帧生效路径，语义不变）。
            core::capture::set_cursor_policy(
                app.state::<core::config::ConfigState>().read().capture_cursor,
            );
            // B6 零迁移打点（启动链路重构 §1.3b/§4）：config 窗口在用户 setup 前已
            // 同步建完（tauri app.rs:2524 先于 2530；wry build 阻塞到 controller ready），
            // 故此刻 t_startup 即两窗 controller ready 上界。w.url() 是「初始导航是否
            // 发起」的最便宜判据（B2b）：慢会话若返回 about:blank → W2a 确定性单次 navigate。
            {
                let url_of = |label: &str| {
                    app.get_webview_window(label)
                        .map(|w| {
                            w.url()
                                .map(|u| u.to_string())
                                .unwrap_or_else(|e| format!("<err:{e}>"))
                        })
                        .unwrap_or_else(|| "<no-window>".to_string())
                };
                nlog!(
                    "[startup][b6] controller ready 上界 {}ms｜overlay.url={}｜settings.url={}",
                    t_startup.elapsed().as_millis(),
                    url_of("overlay"),
                    url_of("settings")
                );
            }
            // 启动稳定性最后一道保险（2026-11-30）：启动链路只依赖 overlay
            // 一个 webview。若它的 controller 创建失败（config 窗口缺失），
            // 在此按 config 重建一次——setup 运行在主线程，build 是同步的。
            // 仍失败则如实报错并继续（截图/热键不依赖页面，UI 不可用）。
            if !ensure_overlay_window(app.handle()) {
                crate::nlog_err!(
                    "[startup] overlay 窗口缺失且重建失败——启动功能（热键/抓帧）继续，标注 UI 不可用"
                );
            }
            // 启动即停靠：并集尺寸、虚拟桌面右缘外 64px 可见态——页面在可见状态下加载（隐藏窗口
            // 可能永久收不到事件），同时不占屏、不抢焦点。会话时移回并铺并集。
            if let Some(w) = app.get_webview_window("overlay") {
                park_overlay(app.handle());
                // 停靠是“可见态”，显式发起一次导航——不依赖 Tauri 初始自加载
                // （实测偶发初始导航从不启动，页面保持 Cold，首会话无工具栏）。
                // 仅 Cold 时发；自加载已在进行则跳过。
                if startup::page::phase() == startup::page::Phase::Cold {
                    crate::nlog!("[startup] 停靠后显式发起首航（可见态，唯一 URL）");
                    startup::page::kick(app.handle(), &w);
                }
            }
            crate::startup_phase("S2-webview");
            // 心跳矩阵主线程 ping 句柄注入（缺口 5）：health 线程经此投递
            // run_on_main_thread ping 探测主线程存活（查证：tauri 2.11.5 非主
            // 线程调用走 EventLoopProxy::send_event → PostMessageW 异步，不阻塞
            // health 自身）。早于 hotkey 通道 init（health 首拍 10s 后，时序安全）。
            logger::attach_main_app(app.handle().clone());
            // 热键自实现通道（r10）：RegisterHotKey + 隐藏消息窗 + 消息线程——
            // 替换 tauri 插件（事件丢失无日志可归因）；注册失败（键被其他
            // 应用占用）不中止启动：托盘仍是完整入口；降级必须可观测（铁律）：
            // 无控制台 release 用户不可见——弹系统提示告知「热键被占用、可用
            // 托盘唤起」（用户反馈：焦点不在 qoder 时热键唤醒不起来——注册
            // 失败是首要排查点，不能静默）。
            let current = hotkey_win::parse(&app.state::<core::config::ConfigState>().read().hotkey)
                .unwrap_or_else(hotkey_win::default_hotkey);
            let current_text = hotkey_win::display(&current);
            match hotkey_win::init(app.handle().clone(), &current_text) {
                Ok(()) => {
                    nlog!("[hotkey] 自实现热键通道初始化完成（{}）", current_text);
                    // Raw Input 常驻注册（S1 提取后归 input_raw）：消息窗就绪后启动
                    // 注册一次，RIDEV_INPUTSINK 指向常驻消息窗（WM_INPUT 经 hotkey_win
                    // wndproc 分派到 input_raw）——机制不随会话生死。
                    input_raw::init_raw_input();
                    // 连拍全案：起 burst-worker（幂等）+ 注册反馈 sink + 按配置注册
                    // 连拍热键（防撞由 apply 内部判定：与主键相同则拒绝 + WARN）。
                    core::burst::ensure_worker_started();
                    core::burst::set_feedback_sink(on_burst_feedback);
                    {
                        let cfg = app.state::<core::config::ConfigState>().read();
                        let (main_hk, burst_hk) = (cfg.hotkey.clone(), cfg.burst_hotkey.clone());
                        if let Err(e) = hotkey_win::apply_burst_hotkey(&main_hk, &burst_hk) {
                            nlog_warn!("[burst-win] 连拍热键注册失败（可能被占用）: {e}");
                        }
                    }
                }
                Err(e) => {
                    nlog!("[hotkey] 热键通道初始化/注册失败（可能被其他应用占用）: {e}");
                    let msg = format!(
                        "全局热键 {current_text} 注册失败（可能被其他应用占用）。\n仍可从系统托盘图标唤起截图，或在设置中改键。"
                    );
                    let wide: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
                        let _ = MessageBoxW(
                            None,
                            windows::core::PCWSTR(wide.as_ptr()),
                            windows::core::w!("NanaShot"),
                            MB_ICONWARNING,
                        );
                    }
                }
            }

            // 统一强制退出（应急解套）：进程启动即注册、永不自动注销。放在 init 的
            // match 之后（两条分支都走）——消息窗先于主键注册建成，故主键被占用导致
            // init 失败时应急键仍可注册；注册失败只 WARN，绝不影响其余功能（设置页
            // 经 emergency_hotkey_status 展示占用提示）。
            {
                let cfg = app.state::<core::config::ConfigState>().read();
                let (main_hk, burst_hk, emerg_hk) = (
                    cfg.hotkey.clone(),
                    cfg.burst_hotkey.clone(),
                    cfg.emergency_hotkey.clone(),
                );
                // dev 测试钩子：禁用应急键注册，用于验证「Raw Input 双通道」独立可用。
                #[cfg(debug_assertions)]
                let skip_emerg = std::env::var("NAHIDA_TEST_NO_EMERG").is_ok();
                #[cfg(not(debug_assertions))]
                let skip_emerg = false;
                if skip_emerg {
                    nlog_warn!("[TEST] NAHIDA_TEST_NO_EMERG：跳过应急键注册（验证 Raw Input 双通道）");
                } else if let Err(e) =
                    hotkey_win::apply_emergency_hotkey(&main_hk, &burst_hk, &emerg_hk)
                {
                    nlog_warn!("[emergency] 强制退出热键启动注册失败（可能被占用）: {e}");
                }
            }

            // 快照 emit 常驻线程：编码在工作线程完成，经此通道转发到 overlay 窗口。
            // （已退役：同步编码 show 前就绪，见 present_overlay_from_frames）

            // overlay 窗口 subclass：任务栏带穿透命中测试 + WM_SHOWWINDOW 收口兜底。
            if let Some(w) = app.get_webview_window("overlay") {
                match w.hwnd() {
                    Ok(h) => {
                        window_manager::install_overlay_subclass(h.0 as isize);
                        // 2026-12-01：启动几何由 park_overlay 负责（并集尺寸 + 屏幕外
                        // 位置），此处不再铺 (0,0) —— 否则会在停靠后被覆盖成屏上可见，
                        // 出现“启动即满屏”的闪窗。页面首次排版尺寸仍是并集。
                    }
                    Err(e) => nlog!("[overlay] 取窗口句柄失败，退出收口不可用: {e}"),
                }            }

            // 设置窗的毛玻璃不走系统材质：blurbehind 在 22H2+ 视觉降级为不透明灰，
            // Acrylic 失焦变实色（Terminal 的解法依赖 WinUI 合成层，Win32 不可达）。
            // 最终方案：纯前端浅色玻璃（.deco 装饰渐变 + backdrop-filter，对齐标注
            // 工具栏），不抓桌面、无 feed，与焦点解耦、拖动零相位差（详见正式开发记录）。
            //
            // r13 设置窗架构根治（2026-09-03）：窗口由 tauri.conf.json 预创建
            // （visible:false，与 overlay 同路径——本项目唯一实证可靠的窗口创建
            // 路径）+ 常驻 show/hide 复用 + 永不销毁。历史四次失败复盘（r9~r12）：
            // 动态创建 build() 是异步投递（build 返回 ≠ 窗口已创建）→ hwnd()
            // 同步查询竞态误判坏窗 → 销毁链断裂 label 泄漏 → 后续永远打不开。
            // config 窗口启动即由 tauri 主线程创建完毕，打开 = 纯同步 present，
            // 无竞态窗口。失焦兜底回调在本处注册（窗口已存在，注册即刻生效）——
            // 失焦不即关（反直觉修正）：仅 JS 死页（心跳陈旧超阈值）时兜底关闭，
            // 正常失焦保持打开，由 ✕/Esc 主动关闭。
            // 窗口生命周期（2026-11-30 重构）：**overlay 是唯一启动窗**；settings
            // 改为首次打开时惰性创建（tauri.conf create:false），创建、句柄、owner、
            // 失焦兜底全部由 ensure_settings_window 一处负责——不再有「启动预创建
            // 失败 → 功能永久不可用」的状态，也不再需要启动期补建。
            nlog!("[settings] 惰性创建模式（首开时构建，创建后常驻复用）");
            // 托盘：常驻入口（设置/退出）+ 左键唤起功能选择窗口。
            // 2026-11-29 启动阶段化 S1（P2）：不再压在主线程启动链上——事件循环
            // 起来后 ~120ms 在空闲里创建（失败只 WARN，热键与设置窗不受影响）。
            {
                let a = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(120));
                    let a2 = a.clone();
                    let _ = a.clone().run_on_main_thread(move || {
                        match build_tray(&a2) {
                            Ok(()) => {
                                let ms = STARTUP_T0
                                    .get()
                                    .map(|t| t.elapsed().as_millis())
                                    .unwrap_or(0);
                                nlog!("[tray] 延迟创建完成（+{ms}ms，启动主链之外）");
                            }
                            Err(e) => nlog_warn!("[tray] 延迟创建失败: {e}"),
                        }
                        // r15 诊断（本进程窗口全枚举，纯日志）：随托盘一起延后
                        diag_windows(
                            "setup-设置窗",
                            {
                                let cached = window_manager::settings_hwnd();
                                if cached != 0 { Some(cached) } else { None }
                            },
                        );
                    });
                });
            }

            // 程序启动预热 WGC 常驻会话（2026-08-31 性能架构重构，Snipaste
            // 零延迟模式）：热键唤起前各屏 WGC 会话已在池中，首屏唤起直接读帧
            // ——消除首次建池+建会话+等首帧的 30~150ms 固定开销（热键唤起同步
            // 段大头之一）。批4（2026-10-07 测量门）：去 2s 延迟，setup 完成即
            // 启动（低优先级不抢启动 CPU；耗时打点对比——启动变慢则回退）；
            // 会话期 prewarm 经 PREWARM_MUTEX 与本线程串行。失败静默
            // （唤起路径懒建，双保险）。
            //
            // P1-b（2026-12-14 用户裁定 B「降频预热」）：建池后**不再让捕获流
            // 常驻**——待机时 WGC 屏捕逐帧驱动 DWM，实测 dwm 24.5~29.3%（同机
            // 无本进程基线 0.2~1.0%）。改为本线程接着承载降频预热控制器：
            // 空闲停流 + 每 N ms 一次「起流→取一帧→停流」间歇刷新（默认 N=3s，
            // 可配）。捕获项/设备仍跨会话常驻，唤起只付"重建池+会话+首帧"
            // ≈15~25ms，不付建捕获项/设备的 30~150ms。
            // 2026-12-28：开机自启路径不做启动 WGC 建池/预热——登录阶段把 GPU/DWM
            // 让给其他启动应用；首次热键再按需建池（实测 ~10–30ms 量级）。
            if !is_autostart_launch() {
            std::thread::spawn(move || {
                let t_prewarm = Instant::now();
                set_thread_low_priority();
                core::capture::prewarm_monitor_sessions();
                nlog!(
                    "[prewarm] WGC 常驻会话建池完成 {} ms（启动基准 {} ms）",
                    t_prewarm.elapsed().as_millis(),
                    t_startup.elapsed().as_millis()
                );
                crate::startup_phase("S4-wgc");
                // D48：后台预热进程级着色器字节码缓存（hdr_layer + compose）——首
                // 次热键也免去 ≈200ms 的 D3DCompile；独立低优先级线程，不 delay
                // 降频预热控制器的首拍；失败静默（唤醒路径仍会编译）。
                let _ = std::thread::Builder::new()
                    .name("d48-shader-warm".to_string())
                    .spawn(|| {
                        set_thread_low_priority();
                        hdr_layer::warm_shader_cache();
                        compose::warm_shader_cache();
                    });
                // 阶段 4 修正（2026-11-29）：曾加过「启动丢弃式捕获焐热首帧」，实测无收益
                // ——它消耗掉会话里唯一的帧，反而让首抓走 1s 等待/降级。首抓慢的真因在
                // wgc::capture_fast 的 1s 首帧等待（已改为 150ms + 最近帧兜底），此处不再焐热。
                // P1-b：建池完成后由本线程常驻运行降频预热控制器（阻塞，低优先级）。
                core::capture::run_prewarm_controller();
            });
            }

            // 既有登录自启任务迁移：PT10S → PT30S（release 且已提升时静默执行；
            // 只在任务动作确实指向当前 exe 时更新，避免 debug/便携版改错任务）。
            if !cfg!(debug_assertions) {
                std::thread::spawn(|| {
                    set_thread_low_priority();
                    crate::core::sys::autostart::refresh_definition_if_needed();
                });
            }

            // overlay 页面预热（2026-11-29 按 Tauri 官方 splashscreen 模式重构）：
            // 窗口在 tauri.conf 里配 `url: index.html`——**由 Tauri 自己加载**，与
            // 设置窗同一条路径。隐藏窗口也会初始化 WebView2 并执行 JS（官方
            // hidden-main-window + 就绪后再 show 的做法），所以启动期就把页面
            // 加载/握手完成；热键唤起时 overlay 只是 show 一下，UI 立即出现。
            // 不再手工 navigate about:blank→index（实测 release 下 overlay 页面
            // 永不执行 JS），也不再有「等 N 秒」的预热线程。

            crate::startup_phase("S3-wire");
            nlog!("[startup] setup 完成 {} ms", t_startup.elapsed().as_millis());
            crate::startup_summary();
            Ok(())
        })
        // 死页自愈第一层（v4 §4.1）：注册 on_page_load 监听导航生命周期——
        // Started 复位 / Finished 置位 NAV_FINISHED，供 wait_page_ready 超时区分
        // 「JS 崩溃」（nav Finished 但未就绪）vs「网络/资源问题」（nav 未 Finished）。
        // 仅 overlay 窗（按 label 过滤，同 page_crashed 口径）——避免 settings 窗加载污染判定。
        .on_page_load(|webview, payload| {
            if webview.label() != "overlay" {
                return;
            }
            let url = payload.url().as_str().to_string();
            // about:blank 是窗口创建期的占位导航（车道 B 自己主动发起真实导航），忽略。
            if url == "about:blank" {
                return;
            }
            match payload.event() {
                PageLoadEvent::Started => {
                    crate::nlog!("[page] nav started: {url}");
                    startup::page::on_nav_starting();
                }
                PageLoadEvent::Finished => {
                    crate::nlog!("[page] nav finished: {url}");
                    startup::page::on_nav_completed(true, None);
                }
            }
        })        .invoke_handler(tauri::generate_handler![
            commands::open_settings,
            commands::close_settings,
            commands::exit_all,
            commands::settings_visible,
            commands::get_settings,
            commands::get_hdr_status,
                commands::overlay_layout_ready,
                commands::update_settings,
            commands::set_hotkey,
            commands::begin_hotkey_recording,
            commands::set_burst_hotkey,
            commands::begin_burst_recording,
            commands::set_emergency_hotkey,
            commands::begin_emergency_recording,
            commands::restore_emergency_hotkey,
            commands::emergency_hotkey_status,
            commands::begin_hotkey_observe,
            commands::end_hotkey_observe,
            commands::hotkey_observation,
            commands::pick_save_dir,
            commands::pick_exe_file,
            commands::inv_add_exe,
    commands::is_admin,
            commands::preview_filename,
    commands::restart_as_admin,
            commands::get_autostart,
            commands::set_autostart,
            commands::preview_pick_sample,
            commands::preview_add_sample,
            commands::preview_remove_sample,
                commands::preview_set_params,
                commands::preview_get_state,
        commands::preview_get_thumbnails_raw,
        commands::preview_get_textures_raw,
            commands::dismiss_session,
            commands::begin_region_capture,
            commands::set_capture_mode,
            commands::window_hover_resume,
            commands::set_region_shape,
            commands::window_capture_confirm,
            commands::window_capture_take_png,
            commands::crop_region_png,
            commands::set_hdr_dim,
            commands::hdr_result_place, commands::hdr_display_plan,
            commands::hdr_result_remap,
            commands::hdr_result_partial,
            commands::hdr_window_place,
            commands::hdr_anno_place,
            commands::hdr_result_move,
            commands::hdr_place_animation,
            commands::hdr_edit_reset,
            commands::hdr_set_sdr_preview,
            commands::hdr_stage_annotate,
            commands::region_resolve,
            commands::region_masked_png,
            commands::sample_color,
    commands::hdr_pick_cap,
            commands::save_capture,
            commands::copy_capture,

            commands::overlay_page_ready,
            commands::overlay_register_streams,
            commands::gesture_begin,
            commands::gesture_end,
            commands::page_crashed,
            commands::settings_page_ready,
            commands::settings_data_ready,
            commands::logs_dir_path,
            commands::open_logs_dir,
            commands::open_save_dir,
            commands::restore_explorer_layer,
            commands::pick_log_dir,
            commands::frontend_log,
            commands::merge_logs,
            commands::clear_logs,
            commands::os_alt_down
        ])
        .build(tauri::generate_context!())
        .expect("NanaShot 启动失败")
        .run(|_app_handle, event| {
            match event {
                tauri::RunEvent::ExitRequested { .. } => {
                    // 业务清理：预览状态落盘（「退出程序预览设置保留」）
                    crate::preview_store::persist_to_config(_app_handle);
                    
                    crate::nlog!("[exit] ExitRequested 清理完成，准备退出");
                }
                tauri::RunEvent::Exit => {
                    // 进程级硬收口（2026-10-22 用户要求「退出必须完全杀干净」）：
                    // 常驻线程（钩子/消息泵/预热）任一卡住都不拖累退出——
                    // process::exit 直接终止全部线程，杜绝残留进程拖慢下次启动
                    std::process::exit(0);
                }
                _ => {}
            }
        });
}

/// 热键按压会话逻辑（主线程执行，hotkey_win 消息线程经 run_on_main_thread
/// 投递；与旧 tauri 插件 with_handler 行为一致）：
/// 热键语义（2026-09-01 会话架构根治 B1/B4）：
/// overlay 可见 → **无条件切换退出**（Snipaste 语义：再按一次取消）——
/// 无 15s 陈旧判定，长标注会话不再被误杀；渲染进程崩溃（白屏）也由
/// 收口 reload 自愈（见 dismiss_session_windows）。
/// 不可见 → 互斥防捕获重入；捕获线程 panic 等异常残留由
/// session_try_enter 内置的 15s 陈旧自愈复位（仅此分支生效——
/// 不变量 3：陈旧判定只在 overlay 不可见时介入）。
pub(crate) fn on_hotkey_pressed(app: &AppHandle) {
    nlog!("[hotkey] 会话逻辑（主线程）");
        if !window_manager::session_busy() {
            // 显示器/缩放可能在上次会话后变化：唤起前按最大缩放重钉，会话内保持稳定。
            window_manager::refresh_overlay_scale(app);
        }
    // 连拍互斥 §4：连拍会话进行中（Active/CoolingDown）→ 忽略主截图热键，不双开
    // overlay（连拍反馈走原生小窗，与截图会话 UI 互斥）。
    if core::burst::current_state() != core::burst::BurstState::Dormant {
        nlog!("[hotkey] 连拍会话进行中 → 忽略主截图热键（不双开 overlay）");
        return;
    }
    // 决策3（2026-10-04）：设置窗可见 → 忽略截屏热键 + 行内提示
    // （application-modal 语义：模态期间 owner 不得被唤起，非自动关设置再唤起）
    if window_manager::settings_visible_win32() {
        nlog!("[hotkey] 设置窗可见 → 忽略截屏热键（application-modal）");
        if let Some(s) = app.get_webview_window("settings") {
            let _ = s.emit("app-notice", serde_json::json!({"severity":"warning","code":"hotkey.screenshot.suppressed","message":"设置打开期间截屏热键已禁用"}));
        }
        return;
    }
    let overlay_shown = overlay_session_shown(app);
    if overlay_shown {
        // N3（2026-11-27 压测 S3/S8）：窗口已 show 但 hdr_layer 首帧未出（约 200~400ms）
        // 时，快速连按会把「还没画出来的会话」收掉——用户看到闪一下什么都没有。
        // 该窗口内忽略重复键（会话继续呈现），超过阈值才按原语义收口。
        let last_show = LAST_SHOW_MS.load(Ordering::SeqCst);
        if last_show != 0 {
            let since_show = window_manager::now_ms_pub().saturating_sub(last_show);
            if since_show < REPEAT_KEY_DEBOUNCE_MS {
                nlog!(
                    "[hotkey] 首帧未出（show 后 {since_show}ms < {REPEAT_KEY_DEBOUNCE_MS}ms）→ 忽略本次重复键（防闪退）"
                );
                return;
            }
        }
        nlog!("[hotkey] overlay 可见 → 重复热键切换退出（无条件收口）");
        window_manager::dismiss_session_windows(app);
        return;
    }
    if !window_manager::session_try_enter() {
        // 2026-11-29 车道重构：车道 A 不再存在「页面等待」窗口——抓帧/呈现不依赖页面，
        // 因此这里只剩「捕获进行中」一种忽略语义（页面状态不参与热键判定）。
        nlog!("[hotkey] 捕获进行中，忽略重复触发");
        return;
    }
    // 截屏前置（用户要求，对齐 Win+Shift+S / Snipaste）：
    // 按下瞬间后台完成捕获，界面出现时一切就绪，功能条全程不消失不闪烁。
    // 延迟>0 时先倒计时遮罩（见 trigger_capture_session）。
    trigger_capture_session(app);
}

/// 连拍热键按压处理（连拍全案 §4）：**跑在 hotkey-msg 消息线程**（非主线程，
/// 绝不经 tauri 主线程消息通道——记忆 e02c9d5d）。微秒级：互斥判定 + 采集焦点屏/
/// exes/应用名 + 入队 + 光晕反馈；重活（抓帧/编码/落盘）全在 burst-worker 线程。
pub(crate) fn on_burst_hotkey(app: &AppHandle) {
    // 决策3 对齐：设置窗可见 → 忽略连拍 + 行内提示（与主截图键同口径）。
    if window_manager::settings_visible_win32() {
        nlog!("[burst-win] 设置窗可见 → 忽略连拍热键（application-modal）");
        if let Some(s) = app.get_webview_window("settings") {
            let _ = s.emit("app-notice", serde_json::json!({"severity":"warning","code":"hotkey.burst.suppressed","message":"设置打开期间连拍热键已禁用"}));
        }
        return;
    }
    // 互斥 §4：主截图会话进行中 → 忽略连拍（不抓取、不闪）。
    if window_manager::session_busy() {
        nlog!("[burst-win] 主截图会话进行中 → 忽略连拍热键");
        return;
    }
    let (mon, cfg, exes, appname, title) = commands::gather_burst_context(app);
    if mon.width == 0 || mon.height == 0 {
        nlog_warn!("[burst-win] 焦点屏矩形无效 → 忽略连拍");
        return;
    }
    match core::burst::on_burst_press(mon, cfg, exes, appname, title) {
        (core::burst::PressResult::Enqueued, batch_id) => burst_win::note_press(batch_id, mon),
        // 入队前被拒：红边缘闪（即时快门）+ 计入持久 Toast「丢弃 N（原因）」（补 v3.0 语义留白，
        // 令池满/未就绪/盘满丢帧不再隐形；batch_id 于按压瞬定桶，与 note_press 同式）。
        (core::burst::PressResult::PoolFull, batch_id) => {
            burst_win::flash_rejected(mon);
            burst_win::note_discarded(batch_id, mon, "队列已满，请放慢连拍");
        }
        (core::burst::PressResult::DiskFull, batch_id) => {
            // 盘满熔断：红闪 + 丢弃计数 + 一次性弹窗（消费 save 层待发位，恰好一次/每轮熔断）。
            burst_win::flash_rejected(mon);
            burst_win::note_discarded(batch_id, mon, "磁盘空间不足");
            alert_disk_full_once();
        }
        (core::burst::PressResult::NotReady, batch_id) => {
            nlog_warn!("[burst-win] worker 未就绪 → 连拍丢弃（红闪 + 丢弃计数）");
            burst_win::flash_rejected(mon);
            burst_win::note_discarded(batch_id, mon, "后台未就绪，请稍候重试");
        }
    }
}

/// 连拍 worker 反馈事件 → burst_win 驱动（提示系统 v3.0）：帧完成仅就地改写所属波次
/// 那条 Toast（异步结果不碰边缘光晕）；心跳到期淡出；休眠收口隐藏。
/// 经 core sink 回调跑在 burst-worker 线程（不经 tauri 通道）。
fn on_burst_feedback(ev: &core::burst::BurstEvent) {
    use core::burst::BurstEvent;
    match ev {
        BurstEvent::Frame { batch_id, outcome, screen, reason, .. } => {
            // 异步对账：只改写 Toast 队列对应波次那条，绝不触发边缘光晕（v3.0 §二-1 防二次闪）。
            burst_win::reconcile(*batch_id, *outcome, *screen, *reason);
            // 盘满熔断期间：借任一帧反馈触发一次性用户可见弹窗（take 内部保证仅一次）。
            if core::save::disk_full_tripped() {
                alert_disk_full_once();
            }
        }
        BurstEvent::Tick => {
            burst_win::tick();
        }
        BurstEvent::Dormant => {
            // 会话休眠只收边缘光晕、保留下 Toast 队列：退场由常驻窗自带 WM_TIMER 走满
            // 动态停留后再 SW_HIDE，避免「已存」提示随会话收口被一并抹掉（隐藏仍只在
            // 归属线程执行，连拍死锁根治：不跨线程调 ShowWindow）。
            burst_win::session_dormant();
        }
    }
}

/// 显示器拓扑变化处理（WM_DISPLAYCHANGE 主线程投递，r10 热键消息窗收广播）：
/// overlay 可见（会话中）→ 收口会话（快照/选区几何已陈旧，杜绝错乱帧）；
/// 不可见（常驻）→ 刷新常驻几何到新并集（与启动铺并集同路径，幂等）。
pub(crate) fn refresh_overlay_union(app: &AppHandle) {
    // D28：显示器拓扑变化（插拔/换位/分辨率/DPI/HDR 模式切换）立即重采样——
    // 权威快照（每屏 HDR/SDR 模式 + SDR 白点 + 几何）与捕获缓存代际同一处推进，
    // 不等 1.5s 轮询也不等下次唤醒；后续停靠几何/命令直接消费新拓扑。
    core::sys::monitors::refresh_topology_now_reason("display");
    // 观测证据：[dpi] reason=display union=... 屏=N hdr=[..] sdrWhite=[..]
    let _ = core::sys::monitors::topology_snapshot_json("display");
    // 显示变化发生在会话外（停靠/无会话）时不得留下会话级权威快照——
    // 否则后续 enumerate 会一直返回这份快照，直到下次唤醒才更新（旧拓扑残留）。
    // 活跃会话本来就会在下方 dismiss → session_leave 清快照，此处幂等。
    core::sys::monitors::invalidate_topology();
    let Some(w) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(u) = union_from_monitors() else {
        nlog!("[display] 并集枚举失败，跳过几何刷新");
        return;
    };
    if w.is_visible().unwrap_or(false) && !window_manager::overlay_parked() {
        nlog!("[display] overlay 可见：显示器拓扑变化 → 收口会话（快照已陈旧）");
        window_manager::dismiss_session_windows(app);
        return;
    }
    if window_manager::overlay_parked() {
        // 停靠态：拓扑变化后重算停靠点（仍保持屏幕之外），不铺并集
        park_overlay(app);
        return;
    }
    if let Ok(h) = w.hwnd() {
        window_manager::set_window_geometry(h.0 as isize, u.x, u.y, u.width, u.height);
        nlog!(
            "[display] overlay 常驻几何已刷新 {}x{}@({},{})",
            u.width,
            u.height,
            u.x,
            u.y
        );
    }
}

/// 外接显卡/显示适配器热插拔（WM_DEVICECHANGE，DISPLAY_ADAPTER 接口）：
/// 1) 不等显示器拓扑代际变化（HMONITOR/矩形可能不变），立即清空全部 WGC 设备/
///    捕获项/会话缓存；2) 刷新拓扑：会话中则收口（旧快照/旧原生层已失效），停靠态
///    重算并集；3) 800ms 后再做一次稳定态刷新，覆盖驱动/显示配置异步落定的窗口。
pub(crate) fn on_display_adapter_changed(app: &AppHandle) {
    core::capture::invalidate_capture_caches("device-change");
    refresh_overlay_union(app);
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("egpu-hotplug-settle".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(800));
            let a = app.clone();
            let _ = a.run_on_main_thread(move || {
                core::capture::invalidate_capture_caches("device-change-settle");
                refresh_overlay_union(&app);
            });
        });
}

/// 会话触发统一入口（热键/托盘共用；前置条件：调用方已 `session_try_enter` 成功）。
/// 2026-12-09 删除「截图延迟」：实测无用（热键本身就是"等我按下去的那一刻"），
/// 连带倒计时遮罩/权威计时/COUNTDOWN_PENDING 一并移除，不留死代码。
fn trigger_capture_session(app: &AppHandle) {
    begin_capture_session(app);
}
/// 开始截图会话（热键/托盘触发，截屏前置）：后台捕获 → 完成后一次性就绪呈现。
///
/// 优秀截图软件范式（调研确认，用户要求）：Win+Shift+S / Snipaste 都是「按下快捷键
/// 瞬间完成截屏，再显示界面」——界面出现时一切已就绪，功能条全程可见，没有
/// 「隐藏→截屏→再冒出」的时序裂缝。本实现：捕获前不显示任何窗口（WGC 屏捕会把
/// 自家叠层合成进去，且 Chromium 系应用被遮即停绘，P0-INT-5），捕获在后台线程
/// （同步段 200-800ms），完成后 overlay 一次性呈现（功能条为 overlay 内嵌层，
/// 单窗口架构 2026-08-31——双窗口 z 序竞争的“功能条消失”架构性根源已消除）。
/// 捕获失败则放弃唤起。
fn begin_capture_session(app: &AppHandle) {
    // 零钩子（2026-09-01 会话架构根治）：无任何键盘钩安装——会话期输入由
    // overlay 窗口自身接管（可激活窗口直收 Esc/Shift/右键/失焦）。
    let Some(w) = app.get_webview_window("overlay") else {
        window_manager::session_leave();
        return;
    };
    // 防御路径（热键/托盘回调已按可见性拦截，正常不可达）：可见则统一收口——
    // 不变量 2：收口无条件幂等，不单独 leave（否则互斥与可见态脱钩）
    if w.is_visible().unwrap_or(false) && !window_manager::overlay_parked() {
        nlog!("[overlay] 已显示，防御路径统一收口");
        window_manager::dismiss_session_windows(app);
        return;
    }
    // 捕获前可见性自检：快照“截到功能条”的唯一路径是上一会话残留——
    // 此处如实记录 overlay 此刻的可见状态（正常应为隐藏）
    nlog!(
        "[overlay] 捕获前可见性检查 overlay={}",
        w.is_visible().unwrap_or(false)
    );
    // 时序纪律：先定格（目标窗口+落点屏矩形），再捕获、再 show 任何窗口
    let state = app.state::<window_manager::WindowState>();
    let t_freeze = Instant::now();
    state.record_hotkey_moment();
    nlog!(
        "[overlay] 定格完成 {} ms（目标窗口 + 落点屏矩形）",
        t_freeze.elapsed().as_millis()
    );
    let capture = state.capture.lock().unwrap();
    let landing_mon = capture.landing_monitor_rect;
    drop(capture);
    let app = app.clone();
    std::thread::spawn(move || {
        let t0 = Instant::now();
        present_overlay_session(&app, &w, landing_mon, t0);
    });
}

/// 唤起会话（2026-09-02 双阶段移除，统一 FP16 前置单快照序）：页面就绪
/// 握手（页面常驻，正常路径零等待；仅重载中/JS 死页时实际等待，超时 reload
/// 自愈重试一次）→ FP16 捕获前置（show 前快照就绪，零闪烁）→ 几何外壳 →
/// show 三件套 → 会话期 prewarm（低优先级 + 互斥）。
/// 背景：批 C 双阶段（fast GDI SDR → ready WGC FP16 替换）是「唤起反过来+
/// 错位双快照跳变」的直接根源（用户反馈「再错位之前还反过来了一下」），
/// 统一回单快照序（与历史无反过报告的旧序一致）。
/// 抓帧看门狗（2026-11-29 车道 A）：抓帧放独立线程 + 超时放弃会话。
/// 数字来自 budget::CAPTURE_ABANDON（只判异常；实测 p99 268ms）。
fn capture_with_watchdog(
    include_cursor: bool,
) -> Result<Vec<(core::types::Rect, core::types::CapturedFrame)>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(core::snapshot::capture_all_frames(include_cursor));
    });
    match rx.recv_timeout(startup::budget::CAPTURE_ABANDON) {
        Ok(r) => r,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "抓帧超时（>{:?}）——看门狗放弃本次会话",
            startup::budget::CAPTURE_ABANDON
        )),
        Err(_) => Err("抓帧线程异常退出".to_string()),
    }
}
fn present_overlay_session(
    app: &AppHandle,
    w: &tauri::WebviewWindow,
    landing_mon: core::types::Rect,
    t0: Instant,
) {
    // ── ① N5（2026-11-27 压测）：抓帧先行，像素时刻 = 按键时刻 ────────────────
    // 旧序：先等页面（≤30s）再抓帧——页面慢一次，用户拿到的就是几秒后的桌面
    // （压测 S1：press 后页面未就绪，抓帧根本没发生）。现改为按下即抓，页面状态
    // 只影响 UI 载荷投递（A1），不影响画面内容。
    core::sys::monitors::refresh_topology_now();
    // 拓扑快照推给前端（唤醒后、出画面之前）：前端只读这一份，不再自算缩放。
    if let Some(snap) = core::sys::monitors::topology_snapshot_json("wake") {
        // 定向发给 overlay：快照的主人是那块页面，不做全局广播（其它窗口白收）
        if let Some(w) = app.get_webview_window("overlay") {
            let _ = tauri::Emitter::emit(&w, "dpi-snapshot", snap);
        }
    }
    let include_cursor = {
        // 读设置（含光标），读完即放锁——不把读锁带进抓帧/呈现
        app.state::<core::config::ConfigState>().read().capture_cursor
    };
    let frames = match capture_with_watchdog(include_cursor) {
        Ok(f) => f,
        Err(e) => {
            nlog!("[overlay] 捕获失败，放弃本次唤起: {e}");
            // 会话占用复位：捕获失败不留互斥（否则后续热键全被吞）
            window_manager::session_leave();
            notify_capture_failed();
            return;
        }
    };
    let cap_ms = t0.elapsed().as_millis() as u64;
    nlog!("[overlay] 抓帧完成 {cap_ms} ms（前置于页面等待）");

    // ── ② 车道 B 维护：上一轮 Failed 则重置并重试导航（页面状态不阻塞呈现）──

    // ── ③ A1：先出画面，UI 握手后补发 ────────────────────────────────────────
    // 不再在 show 之前等页面：抓帧已完成，直接进入呈现（hdr_layer 冻结帧 + 压暗）；
    // 页面就绪后 overlay_page_ready 会 flush 挂起载荷（PENDING_UI）。
    clear_pending_ui();
    present_authoritative_first(app, w, frames, landing_mon, t0, cap_ms);
}

#[allow(clippy::too_many_arguments)] // 呈现入参：帧/色调/几何/计时口径集中一处，优于再造结构体
fn present_authoritative_first(
    app: &AppHandle,
    w: &tauri::WebviewWindow,
    frames: Vec<(core::types::Rect, core::types::CapturedFrame)>,
    landing_mon: core::types::Rect,
    t0: Instant,
    cap_ms: u64,
) {
    // N5：帧与 cap_ms 由 present_overlay_session 在按键时刻抓好并传入——
    // 本函数不再抓帧，只负责合成/呈现（页面等待不再污染内容）。
    let _ = t0; // 保留参数以维持打点口径（cap_ms 已覆盖捕获耗时）
    let rects: Vec<_> = frames.iter().map(|(r, _)| *r).collect();
    let Some(u) = core::snapshot::union_of(&rects) else {
        nlog!("[overlay] 并集矩形计算失败，放弃本次唤起");
        window_manager::session_leave();
        return;
    };
    let mons = present_shell(app, w, u);
    let t = Instant::now();
    let snap_result = core::snapshot::build_snapshot(&frames);
    // 会话原始帧暂存（成品图/保存共用源；会话收口释放）
    core::snapshot::store_latest_frames(frames);
    let encode_ms = t.elapsed().as_millis() as u64;
    match &snap_result {
        // 首帧即全分辨率（2026-09-02 唤起即清晰裁定）：半分辨率首帧 + 后台
        // HD 替换的渐进清晰过渡观感奇怪，已退役——show 前同步编码全分辨率
        // JPEG，无后台线程、无 HD 事件。
        // 引用匹配（阶段 B 引入）：snap_result 在 HDR 垫层启动处仍要读，
        // 按值匹配会部分移动导致后续借用失败。
        Ok(snap) => {
            // hdr_expected：统一显示管线**期望**标志（scRGB 快照就绪；scRGB
            // 全环境生成——纯 SDR 桌面同样启动统一显示层，2026-09-21 裁定：
            // 压暗/虚化效果与格式无关；开关已移除恒定开启，
            // 2026-10-07）。⚠ 期望≠已建成：hdr_layer 线程随后异步启动，
            // 真实 ready 由 hdr-layer-ready 事件通知。
            // 单管线：能走到这里即 scRGB 快照已就绪（不存在 JPEG 回退态）
            let hdr_expected = true;
            let payload = build_snapshot_ready(
                w, snap, cap_ms, encode_ms, landing_mon, &mons, hdr_expected,
            );
            // 车道 A 不读车道 B：载荷永远挂起，由页面模块在 Ready 时消费（或立即
            // 消费，若它已经 Ready）。呈现/抓帧逻辑与页面状态彻底解耦。
            *PENDING_UI.lock().unwrap() = Some(PendingUi {
                payload,
                dpr: w.scale_factor().unwrap_or(1.0),
            });
            startup::page::flush_if_ready(w);
            #[cfg(debug_assertions)]
            spawn_e2e_partial(app, w);
        }
        Err(e) => nlog!("[overlay] 快照编码失败，降级纯透明层: {e}"),
    }
    // 显示时机（docs/04 §9）：先让原生层画出冻结画面 + 压暗，再显示 overlay。
    // 原生层承载的就是目标态，先出现不露桌面；overlay 在 HDR 屏透明、SDR 垫底
    // 未压暗，先出现就是那道亮的闪。页面未 Ready 时保留旧行为（隐藏窗口收不到
    // 事件，见 show_overlay 注释）。
    let defer_show = snap_result.is_ok() && startup::page::phase() == startup::page::Phase::Ready;
    // 统一显示管线（2026-09-06 根本重构；2026-09-21 全环境统一；2026-10-07
    // 用户裁定开关移除恒定开启）：hdr_layer 覆盖**所有屏并集**全尺寸 1:1
    // （HDR 屏 FP16 直出真 HDR；SDR 屏/纯 SDR 桌面原样直搬由 DWM 线性→sRGB），
    // 唤醒初始态 = 全屏压暗 ×0.45（§5.1）。必须在 show_overlay 之后启动：
    // HDR 层窗口线程内部上传纹理渲染首帧后自行 ShowWindow，此刻 overlay
    // 已可见盖在其上，HDR 层显示无暴露帧。
    // 启动链去 clone（P6 ②）：scrgb 是 110MB 级全并集缓冲，旧 `snap.scrgb.clone()`
    // 在唤醒同步段整份复制一次（CPU 峰值 +110MB）。此处已无后续读者（payload 在
    // 上面按值构建完毕、store_latest_frames 已 move 原始帧），直接把 scrgb 移出
    // snap 交给 hdr_layer 线程——零拷贝交接。
    if let Ok(snap) = snap_result {
        let (data, pw, ph) = snap.scrgb;
        let cb: Option<Box<dyn FnOnce() + Send + 'static>> = if defer_show {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let app2 = app.clone();
            // 等待线程：收到「首帧已显示」立刻上屏；300ms 超时走降级（实测 139ms）
            std::thread::spawn(move || {
                let _ = rx.recv_timeout(std::time::Duration::from_millis(300));
                let app3 = app2.clone();
                let _ = app2.run_on_main_thread(move || {
                    if let Some(w) = app3.get_webview_window("overlay") {
                        reveal_overlay(&app3, &w);
                    }
                });
            });
            Some(Box::new(move || {
                let _ = tx.send(());
            }))
        } else {
            None
        };
        hdr_layer::present(
            hdr_layer::ScRgbBuf { bytes: data, w: pw, h: ph },
            snap.virtual_rect,
            app.clone(),
            cb,
            w.hwnd().ok().map(|h| h.0 as isize),
            if landing_mon.width > 0 && landing_mon.height > 0 {
                Some(landing_mon)
            } else {
                None
            },
        );
        nlog_key!("[hdr-layer] present 已发起（全屏并集全尺寸 scrgb={}x{}）", pw, ph);
    } else {
        nlog!("[hdr-layer] 跳过（scRGB 快照生成失败）");
    }
    if !defer_show && !reveal_overlay(app, w) {
        // show 失败：窗口未显示，会话互斥必须释放（否则后续热键全被吞）
        window_manager::session_leave();
    }
}

/// 唤起外壳（双阶段共用）：几何铺满并集 + 任务栏穿透带 + 会话重置 emit +
/// 模式/形状重置广播。返回显示器清单（emit_snapshot_ready 复用一次枚举）。
fn present_shell(
    app: &AppHandle,
    w: &tauri::WebviewWindow,
    u: core::types::Rect,
) -> Vec<core::sys::monitors::MonitorInfo> {
    // 几何：铺**全屏并集**（物理像素，含负坐标原点）——快照定格必须覆盖全桌面
    // （含任务栏区），否则任务栏区透出的是动态真实桌面（用户反馈：全屏下 Windows
    // 任务栏意外出现）。任务栏/托盘交互不受影响：WM_NCHITTEST 对各屏
    // 全屏−工作区差集带返回 HTTRANSPARENT（跨进程穿透，点击直达下层任务栏）。
    // 同步 SetWindowPos（set_window_geometry）：show 前几何同帧生效，消除
    // 「show 先于几何生效 → 右上角诡异窗口残留」竞态（用户反馈：概率出现
    // Win XP 风格窗口图标于右上角、动画最终位置不对——异步 set_position/set_size
    // 下 show 瞬间窗口在默认位置闪现，随后才移走）。
    let mons = core::sys::monitors::enumerate();
    // 准备期窗口**留在屏外**（仍可见：保持 WebView2 事件与合成活跃——隐藏窗口
    // 收不到事件的实测结论见 show_overlay 注释）。真正移回屏内由 reveal_overlay
    // 在原生层首帧之后做，两者同一次刷新出现（docs/04 §9）。
    let parked_x = u.x.saturating_add(u.width).saturating_add(64);
    if let Ok(h) = w.hwnd() {
        window_manager::set_window_geometry(h.0 as isize, parked_x, u.y, u.width, u.height);
        // 任务栏穿透带：各屏全屏−工作区差集（窗口原点 = 并集原点），
        // 会话期间常驻，下次会话重设（幂等）
        window_manager::set_taskbar_strips(window_manager::taskbar_strips_for(&mons, u.x, u.y));
    }
    nlog_key!(
        "[overlay] 几何 全屏并集 {}x{}@({},{})（任务栏带 WM_NCHITTEST 穿透）",
        u.width, u.height, u.x, u.y
    );
    // 就绪聚合同步复位（观测用；保持与真实状态一致）
    crate::startup::readiness::reset();
    // 新唤起：显示一次性标志复位（每轮只有一次 reveal）
    REVEALED.store(false, Ordering::SeqCst);
    // 会话重置：窗口常驻，上次的选区/旧快照必须清掉（用户反馈：残留上次框选）
    let _ = w.emit("overlay-session-reset", ());
    // 会话默认状态：每次唤起全新开始（用户裁定「不要记忆上一次选择的
    // 模式，每次都是重新开始」）——模式=region（对齐 Win11：每次热键都从
    // 默认矩形模式开始）、形状=rect（形状在唤起后、框选前于顶部功能条
    // 选定，不跨会话延续）。广播给前端：功能条选中态/形状下拉同步
    let state = app.state::<window_manager::WindowState>();
    *state.capture_mode.lock().unwrap() = "region".to_string();
    *state.region_shape.lock().unwrap() = "rect".to_string();
    // D41：新会话默认 region → hover 监听关闭（窗口模式由 set_capture_mode 开启）
    crate::hover::set_enabled(false);
    let _ = app.emit(
        "capture-mode-changed",
        commands::ModeChanged {
            mode: "region".to_string(),
        },
    );
    let _ = app.emit(
        "region-shape-changed",
        commands::ShapeChanged {
            shape: "rect".to_string(),
        },
    );
    mons
}

/// show + 置顶 + 激活（双阶段共用）：防遮挡提到 topmost 组顶（画中画/置顶
/// 播放器会盖住 overlay，窗口截图的 hover 高亮/蒙版被顶上窗口遮挡——用户
/// 反馈）。show 后置顶（SetWindowPos 只调 z 序，SWP_NOACTIVATE 不抢焦点），
/// 随后单独激活（零钩子架构：页面直收键盘需要焦点）。
/// set_focus 经 IPC 代理到主线程执行（本函数在捕获工作线程，跨线程直调
/// SetForegroundWindow 受前台锁限制易失败；失败不阻断，前端 onMounted 双保险）。
/// 会话是否“显示中”：可见 **且未停靠**。停靠态（并集尺寸、屏幕外）也是可见的，
/// 不能当成会话——否则热键/托盘会把它当成“已显示”去收口。
fn overlay_session_shown(app: &AppHandle) -> bool {
    if window_manager::overlay_parked() {
        return false;
    }
    app.get_webview_window("overlay")
        .map(|w| w.is_visible().unwrap_or(false))
        .unwrap_or(false)
}

/// 把 overlay 停到虚拟桌面之外（不在任何显示器上）：并集尺寸、可见态——页面在
/// “可见”状态下加载（规避隐藏窗口事件不可靠），但不遮挡、不抢焦点、不占屏。
pub(crate) fn park_overlay(app: &AppHandle) {
    let Some(w) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(u) = union_from_monitors() else {
        return;
    };
    // 虚拟桌面右缘之外 64px：多屏下也不会落到任何一块屏上。
    // 保持**并集尺寸**只移位置（历史定案：几何收缩会引发 DPR 切换/尺寸竞态，
    // 快照背景错位；正确性优先，隐藏/停靠期保留同尺寸表面）。
    let x = u.x.saturating_add(u.width).saturating_add(64);
    if let Ok(h) = w.hwnd() {
        window_manager::set_window_geometry(h.0 as isize, x, u.y, u.width, u.height);
    }
    let _ = w.show();
    window_manager::set_overlay_parked(true);
    nlog!("[overlay] 停靠到虚拟桌面之外 ({x},{}) {}x{}（可见态加载，不占屏）", u.y, u.width, u.height);
}

/// 把 overlay 真正显示出来（唯一入口）：显示 → 记录 show 时刻 → 通知前端已可见
/// → 预热。放在原生层首帧之后调用，保证用户看到的第一帧就是终态（docs/04 §9）。
/// 返回 false = 显示失败（调用方负责释放会话互斥）。
/// 本次唤起是否已经显示过：超时与「首帧已显示」回调可能都触发，用 CAS 保证只显示一次。
static REVEALED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn reveal_overlay(app: &AppHandle, w: &tauri::WebviewWindow) -> bool {
    if REVEALED.swap(true, Ordering::SeqCst) {
        return true; // 本次唤起已显示（超时路径与回调可能先后到达）
    }
    // 从屏外移回并集原位：这一步才是"出现"，与原生层首帧同一时刻。
    if let (Some(u), Ok(h)) = (union_from_monitors(), w.hwnd()) {
        window_manager::set_window_geometry(h.0 as isize, u.x, u.y, u.width, u.height);
    }
    if !show_overlay(w) {
        return false;
    }
    // N3：记录 show 时刻——show 后 400ms 内的重复键忽略（防「闪一下」）
    LAST_SHOW_MS.store(window_manager::now_ms_pub(), Ordering::SeqCst);
    // show 后几何同步事件（2026-09-02 错位根治）：本事件在窗口已可见后到达，
    // 前端此时 rAF 正常，以权威 dpr 直算视口（与 innerWidth 时序彻底解耦）。
    let _ = w.emit(
        "overlay-shown",
        serde_json::json!({ "dpr": w.scale_factor().unwrap_or(1.0) }),
    );
    spawn_prewarm();
    crate::nlog_key!("[overlay] 已显示（原生层首帧之后）");
    let _ = app;
    true
}

fn show_overlay(w: &tauri::WebviewWindow) -> bool {
    window_manager::set_overlay_parked(false);
    // 2026-12-01 修正（#15652）：隐藏窗口可能**永久收不到事件**（listen/invoke 正常但
    // 导航事件不派发），所以在 show 之前预载/补导航不可靠。改为**先显示、再导航**：
    // 窗口可见后 WebView2 事件通道才正常；期间 HDR 层已显示定格画面，用户看到的是
    // 「画面立刻在、工具栏稍后到」，不会出现空白/闪烁。
    if w.show().is_err() {
        return false;
    }
    if let Ok(h) = w.hwnd() {
        window_manager::force_topmost(h.0 as isize);
        let _ = w.set_focus();
    }
    if startup::page::phase() != startup::page::Phase::Ready {
        crate::nlog_warn!("[page] 显示后页面未就绪（{:?}）→ 可见态补导航", startup::page::phase());
        startup::page::ensure_for_session(w.app_handle(), w);
    }
    true
}

/// 权威快照就绪 emit（双阶段共用）：FP16 拼接 + JPEG + 虚化层——前端以此
/// 替换快速背景（淡入）。hdr_expected：统一显示管线**期望**标志（HDR 环境，
/// 期望 hdr_layer 承载显示；真实 ready 由 hdr-layer-ready 事件独立通知，见
/// OverlaySnapshotReady::hdr_expected）。
/// 调试自检（仅 debug）：`NAHIDA_E2E_PARTIAL=1` 时在会话就绪后驱动一次
/// 「框选 → 确认 → 全映射菜单 → 部分映射 → 画区域 → 完成」全流程，
/// 用于自动化验证 partial 装配（脚本见 scripts/e2e-smoke.ps1）。
#[cfg(debug_assertions)]
fn spawn_e2e_partial(app: &AppHandle, w: &tauri::WebviewWindow) {
    if std::env::var("NAHIDA_E2E_PARTIAL").is_err() {
        return;
    }
    let mode = std::env::var("NAHIDA_E2E_MODE").unwrap_or_else(|_| "single".to_string());
    if mode == "fullscreen" {
        let js = E2E_FULLSCREEN_TEMPLATE.to_string();
        let app2 = app.clone();
        let w2 = w.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            let _ = app2.run_on_main_thread(move || {
                let _ = w2.eval(js);
            });
        });
        return;
    }
    if mode == "window" {
        let point = std::env::var("NAHIDA_E2E_POINT").unwrap_or_else(|_| "500,400".to_string());
        let js = E2E_WINDOW_TEMPLATE.replace("__POINT__", &point);
        let app2 = app.clone();
        let w2 = w.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            let _ = app2.run_on_main_thread(move || {
                let _ = w2.eval(js);
            });
        });
        return;
    }
    let sel = match mode.as_str() {
        // 跨 HDR/SDR 边界（CSS 坐标；本机 DPR 1.5，边界 x=1920）
        "cross" => "1800, 300, 800, 400",
        // 完全落在 SDR 副屏（x >= 1920 CSS）
        "sdr" => "2100, 200, 400, 300",
        _ => "200, 150, 400, 300",
    };
    // D13 回归（仅 debug）：椭圆/自由走 DEV hook 的同一选区入口，确认后必须
    // 由合成载体动画把成品图移到目标位。
    let select = match mode.as_str() {
        "ellipse" => format!("api.selectEllipse({sel})"),
        "free" => "api.selectFree([[200, 150], [600, 150], [600, 450], [200, 450]])".to_string(),
        _ => format!("api.select({sel})"),
    };
    let js = E2E_TEMPLATE
        .replace("api.select(__SEL__)", &select)
        .replace("__MODE__", &mode);
    let app2 = app.clone();
    let w2 = w.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2500));
        let _ = app2.run_on_main_thread(move || {
            let _ = w2.eval(js);
        });
    });
}

#[cfg(debug_assertions)]
const E2E_TEMPLATE: &str = r#"
(async () => {
  const log = (m) => { try { window.__TAURI_INTERNALS__.invoke('frontend_log', { level: 'info', line: '[e2e] ' + m }); } catch (e) {} };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  await sleep(1500);
  const api = window.__nahidaE2E;
  log('mode=__MODE__ api=' + !!api);
  if (!api) return;
  api.select(__SEL__);
  await sleep(800);
  log('selected');
  await api.confirm();
  await sleep(1800);
  log('confirmed');
  await api.save();
  await sleep(1500);
  log('saved');
  await api.copy();
  await sleep(1000);
  log('copied');
  if (api.canPartial && !api.canPartial()) {
    log('partial-skip');
  } else {
    await api.partial();
    await sleep(1500);
    log('partial');
  }
  // 会话中打开/关闭设置（scripts/e2e-smoke.ps1 -Partial 的既有断言：
  // `[settings] 会话中打开设置` / `[settings] 关闭`）——此前模板缺这两步，
  // 任意 -Partial 跑都会在 settings 断言处失败。
  await api.settings();
  await sleep(800);
  log('settings-opened');
  await api.closeSettings();
  await sleep(600);
  log('settings-closed');
  log('done');
})();
"#;
#[cfg(debug_assertions)]
const E2E_WINDOW_TEMPLATE: &str = r#"
(async () => {
  const log = (m) => { try { window.__TAURI_INTERNALS__.invoke('frontend_log', { level: 'info', line: '[e2e] ' + m }); } catch (e) {} };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  await sleep(1500);
  const api = window.__nahidaE2E;
  log('mode=window point=__POINT__ api=' + !!api);
  if (!api) return;
  await api.windowCapture(__POINT__);
  await sleep(1800);
  log('window-captured');
  await api.save();
  await sleep(1500);
  log('saved');
  await api.copy();
  await sleep(1000);
  log('copied');
  if (api.canPartial && !api.canPartial()) log('partial-skip');
  await api.settings();
  await sleep(800);
  log('settings-opened');
  await api.closeSettings();
  await sleep(600);
  log('settings-closed');
  log('done');
})();
"#;
#[cfg(debug_assertions)]
const E2E_FULLSCREEN_TEMPLATE: &str = r#"
(async () => {
  const log = (m) => { try { window.__TAURI_INTERNALS__.invoke('frontend_log', { level: 'info', line: '[e2e] ' + m }); } catch (e) {} };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  await sleep(1500);
  const api = window.__nahidaE2E;
  log('mode=fullscreen api=' + !!api);
  if (!api) return;
  await api.fullscreen();
  await sleep(1800);
  log('fullscreen');
  await api.save();
  await sleep(1500);
  log('saved');
  await api.copy();
  await sleep(1000);
  log('copied');
  await api.settings();
  await sleep(800);
  log('settings-opened');
  await api.closeSettings();
  await sleep(600);
  log('settings-closed');
  log('done');
})();
"#;
#[allow(clippy::too_many_arguments)]
fn build_snapshot_ready(
    w: &tauri::WebviewWindow,
    snap: &core::snapshot::Snapshot,
    cap_ms: u64,
    encode_ms: u64,
    landing_mon: core::types::Rect,
    mons: &[core::sys::monitors::MonitorInfo],
    hdr_expected: bool,
) -> OverlaySnapshotReady {
    let u = snap.virtual_rect;
    // 机读性能摘要（e2e 冒烟/回归脚本解析：单行 key=value）
    nlog!(
        "[perf] session cap_ms={} encode_ms={} total_ms={} w={} h={}",
        cap_ms,
        encode_ms,
        cap_ms + encode_ms,
        u.width,
        u.height
    );
    nlog!(
        "[snapshot] {}x{} scRGB {} KiB，编码 {} ms（+捕获 {} ms，模式 region，形状 rect）",
        u.width,
        u.height,
        snap.scrgb.0.len() / 1024,
        encode_ms,
        cap_ms
    );
    // UI「屏幕N」编号唯一来源 = Windows 显示器编号（06 §5.6）：不再按物理布局
    // 阅读序另编一套；与 plan / region_resolve.screens 同源（同一物理屏同一 num，
    // finalizePartialCoverage / 逐屏映射按 num 关联）。
    OverlaySnapshotReady {
            w: u.width,
            h: u.height,
            // vx/vy = **并集原点**（窗口几何 = 全屏并集，前端 winOrigin 取此值）：
            // img 定位差 = winOrigin - snapOrigin = 0 左对齐窗口，快照内容
            // 按桌面坐标与窗口内容天然对齐（任务栏区同样被快照定格覆盖）
            vx: u.x,
            vy: u.y,
            cap_ms,
            encode_ms,
            // D38：落点屏 = 唤醒时鼠标(光标)所在屏（焦点窗口不参与）。事件字段名
            // focusMon/cursorMon 为前端几何既有契约名，二者同源 = 落点屏。
            focus_mon_x: landing_mon.x,
            focus_mon_y: landing_mon.y,
            focus_mon_w: landing_mon.width,
            focus_mon_h: landing_mon.height,
            cursor_mon_x: landing_mon.x,
            cursor_mon_y: landing_mon.y,
            cursor_mon_w: landing_mon.width,
            cursor_mon_h: landing_mon.height,
            mode: "region".to_string(),
            shape: "rect".to_string(),
            hdr_expected,
            monitors: mons
                .iter()
                .map(|m| OverlayMonitor {
                    x: m.rect.x,
                    y: m.rect.y,
                    w: m.rect.width,
                    h: m.rect.height,
                    scale: m.scale,
                    hdr: m.hdr.is_hdr,
                    wx: m.work_rect.x,
                    wy: m.work_rect.y,
                    ww: m.work_rect.width,
                    wh: m.work_rect.height,
                    num: m.display_num().max(1),
                })
                .collect(),
        dpr: w.scale_factor().unwrap_or(1.0),
    }
}

/// 页面握手到达后补发挂起的 UI 载荷（A1）：快照事件 + overlay-shown（dpr）。
/// 只有「先出画面、后补 UI」路径上 PENDING_UI 才有值；正常路径前已发过（take 不到）。
pub(crate) fn flush_pending_ui(w: &tauri::WebviewWindow) {
    let Some(p) = PENDING_UI.lock().unwrap().take() else {
        return;
    };
    nlog!("[overlay] 页面握手到达 → 补发挂起 UI 载荷（A1：画面早已显示）");
    let _ = w.emit("overlay-snapshot-ready", &p.payload);
    let _ = w.emit("overlay-shown", serde_json::json!({ "dpr": p.dpr }));
}

/// 显示器并集矩形（快速捕获失败时的几何兜底）。
fn union_from_monitors() -> Option<core::types::Rect> {
    let rects: Vec<_> = core::sys::monitors::enumerate().iter().map(|m| m.rect).collect();
    core::snapshot::union_of(&rects)
}

/// 当前线程降优先级（2026-09-01 批 C）：prewarm/快速背景编码等后台任务
/// 不得与交互主线程竞争 CPU（性能预算：空闲 CPU≈0%、运行期不干扰）。
fn set_thread_low_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// 会话期预热线程（批 C 统一入口）：低优先级 + PREWARM_MUTEX 与启动 prewarm
/// 串行——本会话交互期（框选/标注/保存）后台建好各屏 WGC 常驻会话，下次
/// 热键唤起直接读帧（省首次建池+建会话+等首帧的 30~150ms 固定开销）。
/// 失败静默（唤起路径懒建，双保险；显示器变化等失效场景覆盖）。
fn spawn_prewarm() {
    std::thread::spawn(|| {
        set_thread_low_priority();
        core::capture::prewarm_monitor_sessions();
    });
}

/// 捕获失败的友好提示（release 无控制台，日志用户不可见）。
/// Nahida 语感：温和说明 + 不严肃（§2 设计原则）。
fn notify_capture_failed() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
    unsafe {
        MessageBoxW(
            None,
            w!("屏幕捕获失败了…先休息一下吧。再按一次热键试试，持续不行就从托盘退出重启。"),
            w!("NanaShot"),
            MB_ICONWARNING,
        );
    }
}

/// 盘满的用户可见告警（release 无控制台，日志用户不可见）。Nahida 语感。
fn notify_disk_full() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
    unsafe {
        MessageBoxW(
            None,
            w!("磁盘快满了，截图存不下啦…清理一些空间后再按一次连拍热键就好。"),
            w!("NanaShot"),
            MB_ICONWARNING,
        );
    }
}

/// 盘满一次性用户可见告警：消费 save 层待发位（恰好一次/每轮熔断），独立线程
/// 弹窗（绝不阻塞 worker/热键线程）。
fn alert_disk_full_once() {
    if core::save::take_disk_full_ui_alert() {
        std::thread::spawn(notify_disk_full);
    }
}

/// 打开设置窗（r13 根治重写，2026-09-03）：窗口由 tauri.conf.json 预创建常驻
/// （visible:false，与 overlay 同路径——本项目唯一实证可靠的窗口创建路径），
/// 打开 = present 纯同步呈现（定位 + show + focus），关闭 = hide。
/// 永不销毁——历史四次失败（r9~r12）复盘：动态创建 build() 异步投递 → hwnd()
/// 同步查询竞态误判坏窗 → 销毁链断裂 label 泄漏 → 后续永远打不开（日志实锤：
/// 「hwnd 等待超时 → 真坏窗销毁重建 → 旧设置窗销毁未完成 label 未释放」）。
/// 死页（渲染进程崩溃白屏）由失焦兜底的心跳陈旧判定隐藏，重启应用自愈。
pub(crate) fn settings_opening() -> bool {
    SETTINGS_OPENING.load(Ordering::SeqCst)
}

/// 设置窗缺失时按 tauri.conf 补建一次（2026-11-30）：启动期 WebView2 创建失败
/// （0x8007139F / failed to receive message）会让 config 预创建窗口缺失，设置
/// 功能永久不可用。补建后**有界等待 hwnd**（最多 1s）——这是恢复路径，不参与
/// 正常呈现序列（正常路径仍走 config 预创建 + 同步 present，无竞态）。
/// 设置窗创建入口（2026-11-30）：**必须在主线程**执行 build——
/// 非主线程调用 build() 是异步投递，返回后 hwnd()/FindWindowW 都拿不到创建中
/// 窗口的句柄（实测 hwnd=0 → present 失败 → 「设置点了没反应」）。
/// 启动期 overlay 存在性保险：缺失时按 tauri.conf 重建一次（主线程同步）。
fn ensure_overlay_window(app: &AppHandle) -> bool {
    if app.get_webview_window("overlay").is_some() {
        return true;
    }
    let Some(cfg) = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "overlay")
        .cloned()
    else {
        crate::nlog_err!("[startup] 无 overlay 窗口配置，无法重建");
        return false;
    };
    match tauri::WebviewWindowBuilder::from_config(app, &cfg) {
        Ok(b) => match b.build() {
            Ok(_) => {
                crate::nlog_warn!("[startup] overlay 启动缺失 → 已按 config 重建");
                true
            }
            Err(e) => {
                crate::nlog_err!("[startup] overlay 重建失败: {e}");
                false
            }
        },
        Err(e) => {
            crate::nlog_err!("[startup] overlay builder 构造失败: {e}");
            false
        }
    }
}

fn ensure_settings_window(app: &AppHandle) -> bool {
    if app.get_webview_window("settings").is_some() {
        return true;
    }
    let main = MAIN_TID.load(Ordering::SeqCst);
    let cur = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    if main != 0 && cur == main {
        return create_settings_window(app);
    }
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    let a = app.clone();
    let scheduled = app.run_on_main_thread(move || {
        let ok = create_settings_window(&a);
        let _ = tx.send(ok);
    });
    if scheduled.is_err() {
        nlog_err!("[settings] 无法投递到主线程创建设置窗");
        return false;
    }
    rx.recv_timeout(std::time::Duration::from_secs(3))
        .unwrap_or(false)
}
fn create_settings_window(app: &AppHandle) -> bool {
    if app.get_webview_window("settings").is_some() {
        return true;
    }
    let Some(cfg) = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "settings")
        .cloned()
    else {
        nlog_err!("[settings] 无 settings 窗口配置");
        return false;
    };
    let w = match tauri::WebviewWindowBuilder::from_config(app, &cfg) {
        Ok(b) => match b.build() {
            Ok(w) => w,
            Err(e) => {
                nlog_err!("[settings] 惰性创建设置窗失败: {e}");
                return false;
            }
        },
        Err(e) => {
            nlog_err!("[settings] 构建设置窗 builder 失败: {e}");
            return false;
        }
    };
    // 单一主人（2026-12-01）：建窗返回即取句柄（2.13 保证就绪），不再轮询
    // 150×10ms、不再 FindWindowW 旁路。失败只记录，present 会用 w.hwnd() 回填。
    let hwnd = match w.hwnd() {
        Ok(h) => h.0 as isize,
        Err(e) => {
            crate::nlog_warn!("[settings] 建窗后 hwnd 不可用: {e}（present 时回填）");
            0
        }
    };
    if hwnd != 0 {
        window_manager::set_settings_hwnd(hwnd);
    }    window_manager::set_settings_ready();
    // owned window（owner=overlay；present 路径仍会兜底重设）
    let overlay_h = window_manager::OVERLAY_HWND.load(Ordering::SeqCst);
    if hwnd != 0 && overlay_h != 0 {
        window_manager::set_window_owner(hwnd, overlay_h);
    }
    // 失焦兜底（唯一注册点；settings 常驻复用，窗口事件只挂一次）
    let sw = w.clone();
    w.on_window_event(move |event| {
        if let tauri::WindowEvent::Focused(false) = event {
            let app = sw.app_handle();
            let state = app.state::<window_manager::WindowState>();
            let exempt = *state.settings_focus_exempt_until.lock().unwrap();
            if window_manager::now_ms_pub() < exempt {
                return;
            }
            let now = window_manager::now_ms_pub();
            let ready = window_manager::settings_ready_ts();
            if now.saturating_sub(ready) < SETTINGS_READY_GRACE_MS {
                return;
            }
            if now.saturating_sub(ready) > SETTINGS_READY_STALE_MS {
                nlog!("[settings] 失焦且 JS 死页（心跳陈旧），兜底关闭");
                close_settings_window(app);
            }
        }
    });
    nlog!("[settings] 惰性创建完成 hwnd={hwnd}（常驻复用，永不销毁）");
    true
}


/// 是否由计划任务 `--autostart` 静默拉起（登录自启路径，不做 WGC 预热/设置窗预创建）。
pub(crate) fn is_autostart_launch() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| std::env::args().skip(1).any(|a| a == "--autostart"))
}

/// overlay 页面握手完成后再预创建设置窗：避免设置 WebView 建窗/加载与
/// overlay 首航抢占主线程和 WebView2 资源，拉长 overlay 握手时间。只执行一次。
pub(crate) fn maybe_precreate_settings(app: &AppHandle) {
    // 开机自启：不预建设置窗（第二个 WebView2 + React 初始化）以免拖慢/干扰
    // 其他登录启动项；用户在第一次打开设置时按需创建即可（惰性创建路径不变）。
    if is_autostart_launch() {
        return;
    }
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            if a.get_webview_window("settings").is_none() {
                nlog!("[settings] overlay 就绪后预创建设置窗");
                ensure_settings_window(&a);
            }
        });
    });
}

pub fn open_settings(app: &AppHandle) -> Result<(), String> {
    // 重入防护：连点下并发 open_settings 幂等无害（show 重复执行无副作用），
    // 保留互斥防重复 present 序列竞争（定位/feed 线程重复启动）。
    if SETTINGS_OPENING.swap(true, Ordering::SeqCst) {
        nlog!("[settings] open_settings 重入（上次打开未完成），忽略本次");
        return Ok(());
    }
    let result = open_settings_inner(app);
    SETTINGS_OPENING.store(false, Ordering::SeqCst);
    result
}

fn open_settings_inner(app: &AppHandle) -> Result<(), String> {
    // 启动空闲期已预创建；极端情况下（点击早于预创建）仍在首次点击时补建。
    if app.get_webview_window("settings").is_none() {
        ensure_settings_window(app);
    }
    match app.get_webview_window("settings") {
        Some(w) => {
            nlog!("[settings] 复用常驻设置窗（hide/show 路径），直接呈现");
            let r = present_settings(app, &w);
            if r.is_ok() {
                // 预览状态跨会话保留：首次启动按配置恢复上次样本，
                // 完成后 emit preview-restored
                crate::preview_store::restore_from_config(app);
            }
            r
        }
        None => Err("设置窗初始化异常（config 预创建窗口缺失），请重启应用".into()),
    }
}

/// 设置窗呈现统一序列（探活通过后共用）：重置关闭重入防护 → 光标屏定位 →
/// 背景 feed → show → focus。每一步失败均打日志（旧实现 let _ = 吞掉全部结果，
/// 「点了没用」无处归因）。
///
/// r8 诊断桩 + Win32 兜底一体（日志证据锁定「show 后可见 → focus 前后 1ms 内
/// 被隐藏」，隐藏源静态排查已穷尽——桩直接对 hwnd 打点找出隐藏源并强制显示）：
/// ① 线程归属 ② 三测点双源可见性（Win32 IsWindowVisible 直查 + tauri 原始
/// Result，不再 unwrap_or 吞 Err）③ WM_SHOWWINDOW/WM_WINDOWPOSCHANGING 子类探针
/// （setup 安装）④ 轮询线程逐点观测 + API 不可见时 ShowWindow(SW_SHOW) 强制兜底。
/// 兜底不依赖 tauri 消息机制与 tao 缓存 diff（diff 空转是 show 静默失效的已知
/// 形态），对 hwnd 直置 SW_SHOW，幂等无副作用，定位后保留防回归。
fn present_settings(app: &AppHandle, w: &tauri::WebviewWindow) -> Result<(), String> {
    // 重置关闭重入防护：打开后窗口必然重新获得焦点，随后的失焦是真实用户
    // 动作（点窗外）——不能被上次 hide 的 500ms 防护窗口吞掉（快速
    // 「关闭→重开→失焦」场景失焦兜底必须生效）。
    SETTINGS_CLOSE_TS.store(0, Ordering::SeqCst);
    // 呈现时刷新心跳基线（r13 常驻窗隐藏期节流防误杀）：隐藏期 WebView2
    // timer 节流，前端 30s 心跳可能停滞数分钟——不刷新基线的话，重新打开后
    // 首次失焦会被 stale 判定误杀（「点背景页面设置窗就关了」复发）。
    // 基线=呈现时刻：可见态心跳正常 30s 刷新，仅死页（渲染进程崩溃）才可能
    // 陈旧超阈值。
    window_manager::set_settings_ready();
    place_settings_on_cursor_monitor(app, w);

    // 单一主人（2026-12-01）：句柄只从 Tauri 取——2.13 建窗返回即 HWND 就绪；
    // 不再用 FindWindowW 旁路（两条获取路径会各自为政，掩盖真实失败）。
    let hwnd_isize = {
        let cached = window_manager::settings_hwnd();
        if cached != 0 {
            cached
        } else {
            match w.hwnd() {
                Ok(h) => {
                    let h = h.0 as isize;
                    window_manager::set_settings_hwnd(h);
                    crate::nlog!("[settings] Tauri 句柄回填 hwnd={h}");
                    h
                }
                Err(e) => {
                    crate::nlog_err!("[settings] Tauri 句柄不可用: {e}");
                    return Err(format!("设置窗句柄不可用: {e}"));
                }
            }
        }
    };    // 决策1 完善（2026-10-27 第5轮·根本解）：设置窗层级随会话动态——会话期
    // （overlay 可见）owned 置顶（在 topmost overlay 之上，截图 UI 不被盖）；
    // 非会话期（overlay 隐藏）降为普通窗口（用户裁定「不凌驾他应用」），外部
    // 窗口（资源管理器等）按正常 z 序后激活自然在上。替代静态 owned（非会话期
    // 也 topmost、外部窗口被压、需竞态置顶补丁的根源）。
    window_manager::apply_settings_layer(hwnd_isize);
    nlog!("[settings] present 线程 {:?} hwnd={}", std::thread::current().id(), hwnd_isize);
    // r15 诊断：show 前本进程窗口全枚举（对照 tauri 层全 Err 的现场）
    diag_windows("present-show前", Some(hwnd_isize));
    // 2026-10-12 用户需求「打开设置窗先刷新数据再弹出」：hide 常驻期间截图保存
    // 的新候选/名单变化，须在呈现前刷新到位（旧实现 show 后发 settings-shown，
    // 前端无监听——打开看到旧名单，需关掉重开才更新）。
    // 推模式（2026-10-21 兜底纪律整改）：emit prewarm 后**不等待**——历史实现
    // 2s 轮询 SETTINGS_DATA_READY 阻塞当前线程：托盘菜单回调在主线程直接调
    // open_settings（release 日志 ThreadId(1) 实锤），轮询 sleep 占住主线程事件
    // 循环，前端 settings_page_ready 的 IPC 投递无法分发 → 超时必中 + 每次白等
    // 2s + 「先刷新再弹出」从未实现（设置加载完成全在 show 之后）。改为：前端
    // 数据刷新完成 invoke settings_data_ready → 命令消费 pending 执行 show 序列
    // （主线程零阻塞）；2s 兜底降为独立定时线程小概率保底（仅前端真死页触发，
    // 死页走心跳陈旧自愈）。
    let _ = app.emit_to("settings", "settings-prewarm", ());
    window_manager::set_settings_show_pending(true);
    let app2 = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2000));
        if window_manager::consume_settings_show_pending() {
            nlog!("[settings] prewarm 2s 兜底触发（前端未响应·疑似死页），直接呈现");
            finish_settings_present(&app2);
        }
    });
    Ok(())
}

/// 设置窗呈现 show 序列（prewarm 推模式段2）：Win32 直连优先（零通道依赖，
/// 亚毫秒可见）→ 前台 → settings-shown 通知 → tauri 缓存同步 → 轮询线程兜底 →
/// 禁用 overlay 输入。由两个入口调用，互斥收敛于 SETTINGS_SHOW_PENDING 消费
/// （swap 保证只执行一次）：① commands::settings_data_ready（前端刷新完成主路）；
/// ② present_settings 的 2s 定时兜底线程（前端死页小概率保底）。
/// hwnd 从缓存取（段1 已写入：缓存命中或 FindWindowW 兜底回填）。
pub(crate) fn finish_settings_present(app: &AppHandle) {
    let Some(w) = app.get_webview_window("settings") else {
        crate::nlog_warn!("[settings] show 序列：窗口不存在，本次呈现放弃");
        return;
    };
    // 单一主人（2026-12-01）：显示/前台只走 Tauri——移除 ShowWindow(SW_SHOW)、
    // SetForegroundWindow、可见性轮询兜底。此前两套生命周期互相猜状态，正是
    // 设置窗偶发不可见/无响应的来源；2.13 已修复建窗句柄就绪与窗口生命周期。
    if let Err(e) = w.show() {
        crate::nlog_err!("[settings] tauri show 失败: {e}");
        return;
    }
    if let Err(e) = w.set_focus() {
        crate::nlog!("[settings] set_focus 失败: {e}");
    }
    let _ = w.emit("settings-shown", ());
    // 决策3：设置窗已呈现 → 禁用 overlay 输入（close 路径无条件恢复，幂等闭环）
    window_manager::enable_overlay_input(false);
    window_manager::settings_front(true);
}
/// 设置窗关闭统一收口（✕/Esc 命令 + 后端失焦兜底共用）：
/// 停 feed → hide（2026-09-03 用户裁定「改设置直接弹出来就行」——关闭改
/// 隐藏复用，打开时 present 直接 show；销毁链断裂 label 泄漏导致下次打不开
/// 的问题从根上消失；坏窗/死页由 open_settings 探测销毁自愈）→ 会话焦点回传判定。
/// hide 触发 Focused(false) 异步重入由 SETTINGS_CLOSE_TS 500ms 窗口期防护。
/// 焦点回传：会话中（overlay 可见）关闭设置时——前台窗口是自家
/// （overlay 或设置窗）→ set_focus(overlay) 回会话；否则
/// dismiss_session_windows（用户已点去别的窗口，符合失焦即退语义）。
pub(crate) fn close_settings_window(app: &AppHandle) {
    let now = window_manager::now_ms_pub();
    let last = SETTINGS_CLOSE_TS.load(Ordering::SeqCst);
    if now.saturating_sub(last) < 500 {
        return; // hide 触发 Focused(false) 的异步重入（500ms 窗口期）
    }
    SETTINGS_CLOSE_TS.store(now, Ordering::SeqCst);
    // 取消挂起的呈现：present 的 2s 兜底定时器若在关闭后才到点，会把已关闭的
    // 设置窗重新 show 出来（用户操作：打开后 2s 内关闭 → 窗口又弹回）。
    window_manager::consume_settings_show_pending();
    nlog!("[settings] 关闭（hide + 焦点回传判定）");
    // 录制期按键观测钩无条件卸载（2026-10-30 装 / 2026-11-02 E3 起兼吞键）：钩只在录制期
    // 存在是纪律前提，关窗即退出任何录制现场——吞键钩多留一秒会吃掉正常输入，前端 JS
    // 已死时这里是唯一收口点（鼠标关窗必走此路，详 hotkey_win.rs 头部边界注）。
    hotkey_win::end_hotkey_observe();
    // 预览状态落盘（「退出界面预览设置保留」——下次打开现场续用）
    crate::preview_store::persist_to_config(app);
    
    // 决策3：无条件恢复 overlay 输入（present 成功路径的 disable 在此闭环，
    // 幂等——防异常路径残留 disabled overlay 吞掉全屏点击）
    window_manager::enable_overlay_input(true);
    // tp-pan 门控复位（2026-10-22）：设置窗关闭后恢复触控板双指平移标注
    // 界面成品图（退出设置后焦点回传 overlay，平移功能恢复——不再需要手动拉回）
    window_manager::settings_front(false);
    let state = app.state::<window_manager::WindowState>();
    // 录制中兜底（2026-09-02 设置重写）：录制期间旧键已注销，若设置窗被
    // 失焦兜底关闭（用户点窗口外），恢复旧键注册——前端 JS 可能已死，
    // 后端兜底保证全局热键不丢。
    if let Some(old) = state.hotkey_recording.lock().unwrap().take() {
        if let Some(hk) = hotkey_win::parse(&old) {
            // 恢复走 WM_HOTKEY_REG 消息线程桥（RegisterHotKey 线程亲和，同 set_hotkey）
            if let Err(e) = hotkey_win::send_hotkey_register(hk) {
                crate::nlog_warn!("[hotkey] ⚠ 恢复录制前热键 {old} 失败: {e}");
            } else {
                nlog!("[hotkey] 设置窗关闭，已恢复录制前热键 {old}");
            }
        }
    }
    // 连拍键录制中兜底（2026-10-29，与主键同范式）：begin_burst_recording 已注销旧
    // 连拍键，若用户不取消不提交直接关窗（前端 JS 可能已死）则无人重注——本键停在
    // 注销态直到下次成功换绑（实机表现为「连拍热键莫名失灵」）。按配置重注走
    // apply_burst_hotkey（防撞/解析回退/幂等注销均在其内部，失败只 WARN）。
    if let Some(old) = state.burst_recording.lock().unwrap().take() {
        let cfg = app.state::<core::config::ConfigState>().read();
        let (main_hk, burst_hk) = (cfg.hotkey.clone(), cfg.burst_hotkey.clone());
        drop(cfg);
        // 录制未提交即关窗 = 用户放弃换绑：配置仍是旧键，按配置重注即恢复旧键；
        // 配置读到的文本与暂存的 {old} 不一致时（极端：换绑已落盘但录制态未清）
        // 一并留痕，以配置为权威（配置是持久态）。
        if old != burst_hk {
            crate::nlog_warn!("[burst-win] ⚠ 关窗重注：暂存旧键 {old} 与配置 {burst_hk} 不一致，按配置为准");
        }
        if let Err(e) = hotkey_win::apply_burst_hotkey(&main_hk, &burst_hk) {
            crate::nlog_warn!("[burst-win] ⚠ 设置窗关闭重注册连拍键失败: {e}");
        } else {
            nlog!("[burst-win] 设置窗关闭，连拍键已恢复可用（{burst_hk}）");
        }
    }
    // 强制退出（应急解套）键常驻兜底（2026-10-28）：录制期被 begin_emergency_recording
    // 注销，若用户不取消不提交直接关窗（前端 JS 可能已死）则无人重注——本键语义是
    // 「进程存活期永不缺防」，后端无条件重注；顺带使启动时被占用而失败的键在占用
    // 释放后有机会重注（防撞/解析回退在 apply 内部，失败只 WARN）。
    if !hotkey_win::emergency_registered() {
        let cfg = app.state::<core::config::ConfigState>().read();
        let (main_hk, burst_hk, emerg_hk) = (
            cfg.hotkey.clone(),
            cfg.burst_hotkey.clone(),
            cfg.emergency_hotkey.clone(),
        );
        if let Err(e) = hotkey_win::apply_emergency_hotkey(&main_hk, &burst_hk, &emerg_hk) {
            crate::nlog_warn!("[emergency] 设置窗关闭重注册强制退出键失败: {e}");
        } else {
            nlog!("[emergency] 设置窗关闭，强制退出键已常驻可用（{emerg_hk}）");
        }
    }
    let overlay_hwnd = window_manager::OVERLAY_HWND.load(std::sync::atomic::Ordering::SeqCst);
    let overlay_visible = overlay_session_shown(app);
    let settings_hwnd = window_manager::settings_hwnd();
    // 常驻复用语义（2026-11-30 复核后保留）：关闭 = hide，打开 = show。
    // 曾尝试「关闭销毁、下次重建」以消除第二个长驻 webview，但实测 Tauri 的
    // destroy 是异步的：快速「关→开」时 label 尚未注销，get_webview_window
    // 仍返回旧窗，hwnd 缓存与 FindWindow 同时失效 → 设置打不开（历史同一
    // 类竞态）。因此保留 hide/show；创建本身的可靠性已由「惰性创建 + 主线程
    // build」保证。
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.hide();
    }
    // 单一主人（2026-12-01）：关闭只走 Tauri hide（已确保 show 成功时缓存同步），
    // 不再 SW_HIDE 旁路。
    if overlay_visible {
        // 前台窗口判定：自家（overlay / 刚销毁的设置窗）→ 焦点回会话
        let fg = crate::core::sys::focus::current_foreground().map(|h| h.0 as isize);
        let own_fg = match fg {
            Some(h) => h == overlay_hwnd || Some(h) == Some(settings_hwnd),
            None => false,
        };
        if own_fg {
            nlog!("[settings] 前台是自家窗口，焦点回 overlay 继续会话");
            if let Some(o) = app.get_webview_window("overlay") {
                let _ = o.set_focus();
            }
        } else {
            nlog!("[settings] 前台已切至其他窗口，按失焦即退语义收口会话");
            window_manager::dismiss_session_windows(app);
        }
    }
}

/// 设置窗定位：光标所在显示器内居中（同 overlay 的多屏策略；失败静默保持原位）。物理像素。
fn place_settings_on_cursor_monitor(app: &AppHandle, w: &tauri::WebviewWindow) {
    let Some((pos, size, _scale)) = cursor_monitor(app) else {
        return;
    };
    let (Ok(win_w), Ok(win_h)) = (
        w.outer_size().map(|s| s.width),
        w.outer_size().map(|s| s.height),
    ) else {
        return;
    };
    let x = pos.x as f64 + (size.width as f64 - win_w as f64) / 2.0;
    let y = pos.y as f64 + (size.height as f64 - win_h as f64) / 2.0;
    let _ = w.set_position(tauri::PhysicalPosition::new(
        x.round() as i32,
        y.round() as i32,
    ));
}

/// 光标所在显示器（回退主屏）：原点、尺寸、缩放比。物理像素。
fn cursor_monitor(
    app: &AppHandle,
) -> Option<(tauri::PhysicalPosition<i32>, tauri::PhysicalSize<u32>, f64)> {
    let cursor = app.cursor_position().ok();
    let monitor = cursor
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten())?;
    Some((*monitor.position(), *monitor.size(), monitor.scale_factor()))
}

/// 托盘：常驻入口（设置/退出）+ 左键唤起功能选择窗口。
/// 2026-11-29 启动阶段化 S1（P2）：从 setup 抽出、事件循环起来后延迟创建——
/// 托盘不是「热键可用」的必经路径，不必压在主线程启动链上（失败只 WARN）。
fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    // 托盘：常驻入口（设置/退出）+ 左键唤起功能选择窗口
    let settings_item = MenuItem::with_id(app, "settings", "设置…", true, None::<&str>)?;
    let reload_item =
        MenuItem::with_id(app, "reload_ui", "重新加载界面", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&settings_item, &reload_item, &quit_item],
    )?;

    TrayIconBuilder::new()
        .icon(app.default_window_icon().cloned().expect("缺少应用图标"))
        .tooltip("NanaShot")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            // 设置窗常驻复用（r13）：config 预创建窗口 hide/show，
            // 打开 = present 纯同步。失败如实报错（托盘路径无前端可报，
            // MessageBox 提示——可观测降级，失败不可静默）
            "settings" => {
                // wry #583：绝不在事件处理器里建窗/显示（会死锁）。托盘事件
                // 只投递到独立线程，由线程走 async 路径创建/呈现设置窗。
                let a = app.clone();
                std::thread::spawn(move || {
                    if let Err(e) = open_settings(&a) {
                    nlog!("[settings] 打开失败: {e}");
                    let wide: Vec<u16> =
                        e.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{
                            MessageBoxW, MB_ICONWARNING,
                        };
                        let _ = MessageBoxW(
                            None,
                            windows::core::PCWSTR(wide.as_ptr()),
                            windows::core::w!("NanaShot 设置"),
                            MB_ICONWARNING,
                        );
                    }
                    }
                });
            }
            // 页面异常时的显式恢复入口（用户主动，不做隐藏自动重试）
            "reload_ui" => crate::startup::page::reload_overlay(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle();
                // 决策3：设置窗可见 → 忽略托盘截屏触发（与热键同语义）
                if window_manager::settings_visible_win32() {
                    nlog!("[tray] 设置窗可见 → 忽略托盘截屏触发（application-modal）");
                    return;
                }
                // 托盘左键与热键同语义（2026-09-01 会话架构根治 B1）：
                // overlay 可见 → 切换退出（任务栏带穿透点击直达托盘，
                // 会话中点托盘 = 退出，与热键一致）；不可见 → 互斥防捕获
                // 重入（陈旧自愈内置，防并发捕获把自家 UI 截进快照）。
                let overlay_shown = overlay_session_shown(app);
                if overlay_shown {
                    window_manager::dismiss_session_windows(app);
                    return;
                }
                if !window_manager::session_try_enter() {
                    nlog!("[tray] 捕获进行中，忽略托盘重复触发");
                    return;
                }
                trigger_capture_session(app);
            }
        })
        .build(app)?;
    Ok(())
}
