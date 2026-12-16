//! 窗口管理器状态：热键瞬间定格（目标窗口 + 焦点快照）。
//!
//! 时序纪律（交互配方，技术经验手册 §7/§14）：
//! 热键回调内先 `record_hotkey_moment`（同步），再 show 任何窗口——
//! 否则焦点记录与目标窗口定格都会被自家窗口污染。
//!
//! 输入架构（2026-09-01 会话架构根治，零钩子终局）：
//! **零低级钩子**——键盘钩（WH_KEYBOARD_LL，Esc 兜底）随本批彻底退役，
//! 全局仅剩 RegisterHotKey（Shift+F1，hotkey_win 自实现消息窗）一个系统级
//! 输入注册（成熟软件基线：Snipaste/ShareX 均无鼠标/键盘低级钩子）。会话期
//! 所有输入由 overlay 窗口自身接管：
//! ① overlay 唤起即**激活**（可获焦点的正常窗口，退役 WS_EX_NOACTIVATE）——
//!    页面 keydown 直收 Esc/Shift，右键是页面 mousedown/contextmenu 事件；
//! ② 全局低级鼠标钩（WH_MOUSE_LL）已移除（2026-08-31 去钩子化战役：右键
//!    失灵、鼠标卡死、被迫重启的架构性根源）；键盘钩（Esc 兜底）本批移除——
//!    overlay 会话期间恒可见恒有焦点，页面 keydown 已覆盖 Esc 主路径；失焦
//!    兜底由前端 blur 监听（失焦即退出，Snipaste 取消语义）承担；
//! ③ 退出语义：Esc / 非编辑态右键 / 其他窗口被激活（失焦）/ ✕ / 热键——
//!    全部走 dismiss_session_windows 无条件幂等收口；
//! ④ 文字输入 Esc = 取消输入（textarea @keydown.esc.prevent 自处理），
//!    输入法切换不误退出（页面 keydown 层 textDraft.visible 早退 + blur 豁免）。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use crate::{nlog, nlog_err, nlog_warn};
use tauri::Emitter;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_DPICHANGED, WM_NCHITTEST, WM_SHOWWINDOW,
};

use crate::core::sys::{focus, monitors, winext};
use crate::core::types::{CaptureContext, Rect};
use tauri::Manager;

pub struct WindowState {
    /// 最近一次热键瞬间定格的捕获上下文
    pub capture: Mutex<CaptureContext>,
    /// 热键按下前的焦点窗口句柄（截图结束后恢复用；阶段 B 接入三层兜底）
    pub focus_before: Mutex<Option<isize>>,
    /// 最近一次确认的选区（并集坐标系物理矩形）：保存管线（阶段 C）直接取用
    pub last_region: Mutex<Option<Rect>>,
    /// 最近一次确认的选区形状（"rect"/"ellipse"/"free"/"window"/"fullscreen"）：
    /// 阶段 C 保存管线按形状裁剪
    pub last_region_shape: Mutex<Option<String>>,
    /// 当前会话捕获模式（"region"/"fullscreen"/"window"）：顶部功能条切换，
    /// overlay 据此决定交互态；**每次唤起重置为 region**（对齐 Win11：每次
    /// Win+Shift+S 都从默认矩形模式开始，模式是会话级状态不延续）
    pub capture_mode: Mutex<String>,
    /// 区域选区形状（"rect"/"ellipse"/"free"）：顶部功能条下拉设置，
    /// set_region_shape 广播同步（overlay 工具条无形状入口——用户裁定：形状在
    /// 唤起后、框选前于顶部工具栏选定，不放到框选后的工具条上）；**每次唤起
    /// 重置为 rect**——用户裁定「不要记忆上一次选择的模式，每次都是重新开始」
    pub region_shape: Mutex<String>,
    /// 系统对话框失焦豁免截止（ms 时间戳）：pick_save_dir 文件夹选择器是
    /// 独立前台窗口，设置窗必失焦——豁免期内 Focused(false) 兜底不关窗
    /// （过期自动失效，防漏豁免）。
    pub settings_focus_exempt_until: Mutex<u64>,
    /// 快捷键录制状态（Some(旧键文本) = 录制中，旧键已注销）：录制期间设置窗
    /// 被失焦兜底关闭（用户点窗口外）时旧键仍处注销态——close_settings_window
    /// 据此恢复旧键注册（前端 JS 可能已死，后端兜底保证全局热键不丢）。
    pub hotkey_recording: Mutex<Option<String>>,
    /// 连拍键录制状态（Some(旧键文本) = 录制中，旧连拍键已注销）：与主键同范式
    /// ——录制期间设置窗被关（用户不取消不提交直接关窗，前端 JS 可能已死）时
    /// 连拍键仍处注销态，close_settings_window 据此按配置重注（应急键另有常驻
    /// 无条件重注兜底，本字段补齐连拍键的空防窗）。
    pub burst_recording: Mutex<Option<String>>,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            capture: Mutex::new(CaptureContext::default()),
            focus_before: Mutex::new(None),
            last_region: Mutex::new(None),
            last_region_shape: Mutex::new(None),
            capture_mode: Mutex::new("region".to_string()),
            region_shape: Mutex::new("rect".to_string()),
            settings_focus_exempt_until: Mutex::new(0),
            hotkey_recording: Mutex::new(None),
            burst_recording: Mutex::new(None),
        }
    }
}

impl WindowState {
    /// 热键瞬间定格。必须在任何窗口 show 之前同步调用：记录光标位置、
    /// 目标窗口标题/进程名（文件名模板 {应用名} 用）、**落点屏矩形**
    /// （D38：只按光标位置解析，焦点窗口不参与），并暂存唤起前焦点窗口
    /// （会话收口时归还）。
    pub fn record_hotkey_moment(&self) {
        let pt_opt = winext::try_cursor_position();
        let pt = pt_opt.unwrap_or_default();
        let foreground = focus::current_foreground();
        let target_hwnd = winext::window_from_point(pt);
        let target_title = target_hwnd.map(winext::window_title).unwrap_or_default();
        // 目标窗口进程名（文件名模板 {应用名} 变量，保存时取用）
        let target_app = target_hwnd
            .map(winext::window_process_name)
            .unwrap_or_default();
        // D38 落点屏：**只按光标位置解析**（GetCursorPos → 物理坐标命中显示器），
        // 焦点窗口/前台窗口不再参与判定（用户裁定：鼠标优先、焦点不作回退）。
        // 唤醒路径（overlay/唤醒提示/全屏/动画）与 hdr_display_plan 共用这一处结果。
        // 光标解析失败或不在任何屏内 → 主屏（landing_monitor 内）；无显示器 → 全零
        // （前端 resolveAnchorMon 以真实屏兜底）。
        let mons = monitors::enumerate();
        let landing_monitor_rect = monitors::landing_monitor(&mons, pt_opt)
            .map(|m| Rect {
                x: m.rect.x,
                y: m.rect.y,
                width: m.rect.width,
                height: m.rect.height,
            })
            .unwrap_or_default();
        if pt_opt.is_none() {
            nlog_warn!(
                "[landing] GetCursorPos 失败 → 落点屏回退主屏 rect=({},{} {}x{})",
                landing_monitor_rect.x,
                landing_monitor_rect.y,
                landing_monitor_rect.width,
                landing_monitor_rect.height
            );
        }

        *self.capture.lock().unwrap() = CaptureContext {
            cursor_x: pt.x,
            cursor_y: pt.y,
            target_window_title: target_title,
            target_app_name: target_app,
            focus_recorded: foreground.is_some(),
            landing_monitor_rect,
        };
        *self.focus_before.lock().unwrap() = foreground.map(|h| h.0 as isize);
    }
}

/// pub：commands::window_at_point 构造自家窗口跳过列表用。
pub static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// overlay 已「停靠」在虚拟桌面之外（并集尺寸、可见态，非会话）。会话判定必须用
/// `可见 && !parked`：停靠态是可见的，不能当成会话已显示。
static OVERLAY_PARKED: AtomicBool = AtomicBool::new(false);
pub fn set_overlay_parked(v: bool) { OVERLAY_PARKED.store(v, Ordering::SeqCst); }
pub fn overlay_parked() -> bool { OVERLAY_PARKED.load(Ordering::SeqCst) }

/// 设置窗句柄缓存（r14 根治：非主线程调用 w.hwnd() 走 proxy 消息通道，
/// 实测收不到响应——"the underlying handle is not available"。setup 主线程
/// 直查后缓存，与 OVERLAY_HWND 同构——本项目唯一实证可靠的句柄获取路径）。
/// present/close 均读缓存，缓存缺失回退 FindWindowW（纯 Win32 查询，任意
/// 线程可用，不依赖 tauri 消息机制）。
pub static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);

/// 把窗口从任务栏隐藏：Tauri 的 skipTaskbar 在本机实测仍保留 WS_EX_APPWINDOW，
/// 这里直接改为 WS_EX_TOOLWINDOW，并刷新非客户区样式。
fn hide_from_taskbar(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_EX_APPWINDOW,
        WS_EX_TOOLWINDOW,
    };
    unsafe {
        let h = HWND(hwnd as *mut _);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let next = (ex & !(WS_EX_APPWINDOW.0 as isize)) | WS_EX_TOOLWINDOW.0 as isize;
        if next != ex {
            SetWindowLongPtrW(h, GWL_EXSTYLE, next);
            let _ = SetWindowPos(
                h,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// 登记设置窗句柄（setup 主线程一次性；FindWindowW 兜底取得时亦可写入）。
pub fn set_settings_hwnd(hwnd: isize) {
    SETTINGS_HWND.store(hwnd, Ordering::SeqCst);
    hide_from_taskbar(hwnd);
    exclude_from_capture(hwnd);
}

/// 读设置窗句柄缓存（0 = 未登记，调用方回退 FindWindowW）。
pub fn settings_hwnd() -> isize {
    SETTINGS_HWND.load(Ordering::SeqCst)
}

/// 自家 UI 结构性截不上（A0 统一底层保证）：把自家顶层窗从所有屏幕捕获
/// （WGC / DXGI 桌面复制 / 系统截屏）中排除——DWM 合成层机制，捕获中该窗
/// 透明透传（显示其后内容），屏幕显示与置顶不受影响（对标 Win+Shift+S
/// 「UI 在顶层但截不上」）。Win10 2004+；仅对顶层窗有效，失败静默（非致命）。
/// 各自家顶层窗（overlay 含工具条 / settings / hdr_layer / dim_win / frame_win）
/// 在唯一创建或登记处调用本函数——防自拍的唯一机制，取代散落的时序/隐藏/
/// 摆放 workaround。
pub fn exclude_from_capture(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    // 调试可观测性（NLS_NO_SELF_EXCLUDE=1）：跳过自我排除，让外部捕获（FFmpeg ddagrab /
    // WGC / DXGI 桌面复制）能看到本程序自己的图层。不设该变量时行为与原来完全一致。
    // 用途：判定「原生层到底有没有上屏」——GDI 截屏看不到 WinRT Composition 层，不能作判据。
    if std::env::var("NLS_NO_SELF_EXCLUDE").is_ok() {
        crate::nlog!("[wda] NLS_NO_SELF_EXCLUDE=1：跳过自我排除 hwnd={hwnd}（调试用）");
        return;
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        };
        // 失败可观测（3.7d）：自拍防护失效会污染捕获，非致命但必须可定位
        if let Err(e) = SetWindowDisplayAffinity(HWND(hwnd as *mut _), WDA_EXCLUDEFROMCAPTURE) {
            crate::nlog_warn!("[wda] exclude_from_capture 失败 hwnd={hwnd} err={e:?}（自拍防护缺失，非致命）");
        }
    }
}

/// 会话互斥（2026-09-01 会话架构根治不变量 3）：**只防捕获重入**——
/// 捕获进行中或 overlay 已显示期间的重复触发一律忽略，否则并发捕获会把
/// 已显示的 overlay UI（提示胶囊/蒙版）截进快照（用户反馈「截图出现显示异常」）。
/// 会话期间互斥恒在位（不变量 1：唯一 hide 来自收口，收口必复位互斥）；
/// 15s 陈旧自愈只在 overlay 不可见分支生效（捕获线程 panic 等异常残留，
/// 用户反馈：焦点不在 qoder 时唤醒不起来——互斥残留会永久吞掉所有热键）。
static SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 会话代数（2026-08-31 审查加固）：**每次会话进入/收口都递增**——资源清理
/// 延迟线程的竞态守卫：代数变化 = 会话边界已跨越（新会话已开始 / 本会话已
/// 收口），旧清理不再作用于新状态。
static SESSION_GEN: AtomicU64 = AtomicU64::new(0);

/// 读当前会话代数（资源清理延迟线程守卫用）。
fn session_gen() -> u64 {
    SESSION_GEN.load(Ordering::SeqCst)
}

/// 会话代数递增（进入/收口入口调用，见 SESSION_GEN 注释）。
fn session_bump_gen() {
    SESSION_GEN.fetch_add(1, Ordering::SeqCst);
}
/// 会话进入时间戳（ms）：自愈判定基准（session_try_enter 时更新）。
static SESSION_ENTER_TS: AtomicU64 = AtomicU64::new(0);
/// 残留判定阈值：正常捕获+呈现 ≤2s，15s 后仍占用视为异常残留
const SESSION_STALE_MS: u64 = 15_000;
/// 最近一次强制复位时刻（ms；0 = 从未强制复位）。语义（2026-09-29 缺口 2）：
/// 强制复位**覆盖**置值（连续复位保持信号），session_leave 正常收口清零——
/// 再次残留超时且本值非零 = 「复位后未救活」（连续互斥残留，死锁典型指纹），
/// 升级 ERROR 关键通道；复位后正常收口则清零回基线（下次残留为全新异常）。
static FORCED_RESET_TS: AtomicU64 = AtomicU64::new(0);


fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 当前时间 ms（commands::pick_save_dir 设置失焦豁免截止用）。
pub fn now_ms_pub() -> u64 {
    now_ms()
}
/// 设置窗 JS 就绪心跳时间戳（ms，Unix epoch）：心跳刷新基线 + 失焦兜底死页判据。
static SETTINGS_READY_TS: AtomicU64 = AtomicU64::new(0);
/// 设置窗「数据刷新完成」挂起标志（推模式：present 挂起 → 前端 settings_data_ready 消费）。
static SETTINGS_SHOW_PENDING: AtomicBool = AtomicBool::new(false);

/// 设置窗心跳置位（commands::settings_page_ready）。
pub fn set_settings_ready() {
    SETTINGS_READY_TS.store(now_ms(), Ordering::SeqCst);
}

/// 设置窗最近心跳时刻（open_settings 就绪等待 + 失焦兜底陈旧判定）。
pub fn settings_ready_ts() -> u64 {
    SETTINGS_READY_TS.load(Ordering::SeqCst)
}

/// 设置窗呈现挂起置位（present_settings 挂起后等前端 settings_data_ready）。
pub fn set_settings_show_pending(v: bool) {
    SETTINGS_SHOW_PENDING.store(v, Ordering::SeqCst);
}

/// 消费设置窗呈现挂起：swap(false) 保证两条路径只有一个执行 show 序列。
pub fn consume_settings_show_pending() -> bool {
    SETTINGS_SHOW_PENDING.swap(false, Ordering::SeqCst)
}

/// 主截图会话是否进行中（连拍互斥判定：会话中按连拍键 → 忽略 + 提示）。
pub fn session_busy() -> bool {
    SESSION_ACTIVE.load(Ordering::SeqCst)
}
/// 会话是否进行中（Esc 原生兜底判据：会话中才接管 Esc）。
pub fn session_active() -> bool {
    SESSION_ACTIVE.load(Ordering::SeqCst)
}


/// 尝试进入会话：空闲直接进入；占用中若为异常残留（超时）强制复位重入并打日志
/// （调用方已确认 overlay 不可见——可见会话由热键回调提前拦截，此处不会误伤）。
pub fn session_try_enter() -> bool {
    let now = now_ms();
    if SESSION_ACTIVE.load(Ordering::SeqCst) {
        let stale = now.saturating_sub(SESSION_ENTER_TS.load(Ordering::SeqCst));
        if stale > SESSION_STALE_MS {
            // 缺口 2 严重度分级（2026-09-29 死锁案）：残留超时 = 服务退化 → WARN；
            // 上次强制复位后仍未正常收口又超时 = 复位未救活（连续互斥残留，
            // 死锁典型指纹——实机：两次重唤醒同点卡死）→ ERROR 关键通道。
            let prev_reset = FORCED_RESET_TS.load(Ordering::SeqCst);
            if prev_reset == 0 {
                nlog_warn!(
                    "[session] 会话互斥残留超时（{}ms）——异常路径未复位，强制复位重入",
                    stale
                );
            } else {
                nlog_err!(
                    "[session] 会话互斥残留超时（{}ms）——上次强制复位（{}ms 前）后仍未正常收口，连续互斥残留，疑似死锁",
                    stale,
                    now.saturating_sub(prev_reset)
                );
            }
            FORCED_RESET_TS.store(now, Ordering::SeqCst); // 覆盖：连续复位保持信号
            SESSION_ENTER_TS.store(now, Ordering::SeqCst);
            // 强制复位 = 新会话边界（3.7d 语义补严）：权威拓扑快照一并失效，
            // 与 session_leave 收口同口径——残留会话期间可能发生热插拔/HDR 切换
            crate::core::sys::monitors::invalidate_topology();
            session_bump_gen(); // 新会话边界：资源清理守卫据此跳过旧代数清理
            return true;
        }
        return false;
    }
    SESSION_ACTIVE.store(true, Ordering::SeqCst);
    SESSION_ENTER_TS.store(now, Ordering::SeqCst);
    session_bump_gen(); // 新会话边界（同上）
    true
}

/// 结束会话占用：捕获失败、呈现失败或 overlay 隐藏时调用（幂等）。
pub fn session_leave() {
    SESSION_ACTIVE.store(false, Ordering::SeqCst);
    FORCED_RESET_TS.store(0, Ordering::SeqCst); // 正常收口清零（缺口 2：复位后救活 → 回基线）
    // 会话收口清空权威拓扑快照：此后 enumerate 回到即时查询（热插拔/HDR 切换即时反映）。
    crate::core::sys::monitors::invalidate_topology();
    // 注意：**不清后→前高频流**（P1·Channel）。通道的生命周期 = 页面生命周期，而
    // 现在 overlay 页面只在启动时加载一次、会话间复用（本函数之后窗口只是停靠到虚拟
    // 桌面之外，不 reload）——按会话清空会让第二个会话起整场收不到成品图放置 rect
    // （实机日志实证）且无处再注册。真正的失效判据在 sync_streams 发送失败处。
}

/// 登记 overlay 窗口句柄（setup 一次性：装 subclass 同时登记）。
/// 覆盖窗当前钉死的 RasterizationScale（×1000）；0 = 尚未设置。
static OVERLAY_SCALE_MILLI: AtomicU32 = AtomicU32::new(0);

/// 全缩放组合：取所有在线屏的最大缩放作为覆盖窗的栅格基准（clamp 1.0–3.0）。
/// 例：100+100→1.0；125+100→1.25；150+100→1.5；200+100→2.0；250+100→2.5。
/// 这样任意组合下 WebView 都按最高屏的清晰度栅格化，低缩放屏用 CSS 系数下缩，
/// 且会话内 DPR 不再随焦点/游戏切换。
pub fn pick_overlay_scale(scales: &[f64]) -> f64 {
    let max = scales
        .iter()
        .copied()
        .filter(|s| s.is_finite() && *s > 0.0)
        .fold(0.0_f64, f64::max);
    if max <= 0.0 {
        return 1.0;
    }
    (max.clamp(1.0, 3.0) * 1000.0).round() / 1000.0
}

/// 把覆盖窗 WebView2 钉到指定栅格缩放（关闭自动 DPI 检测）。
/// 返回 false = 窗口/Controller3 不可用（调用方保留旧值）。
pub fn apply_overlay_scale(app: &tauri::AppHandle, scale: f64) -> bool {
    let Some(win) = app.get_webview_window("overlay") else {
        return false;
    };
    let ok = std::sync::Arc::new(AtomicBool::new(false));
    let ok2 = ok.clone();
    let _ = win.with_webview(move |wv| {
        use windows::core::Interface;
        let c = wv.controller();
        if let Ok(c3) =
            c.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller3>()
        {
            unsafe {
                let _ = c3.SetShouldDetectMonitorScaleChanges(false);
                if c3.SetRasterizationScale(scale).is_ok() {
                    ok2.store(true, Ordering::SeqCst);
                }
            }
        }
    });
    let done = ok.load(Ordering::SeqCst);
    if done {
        OVERLAY_SCALE_MILLI.store((scale * 1000.0).round() as u32, Ordering::SeqCst);
        nlog!("[startup] overlay RasterizationScale={scale:.2}（全屏最大缩放基准，关闭自动 DPI 检测）");
    }
    done
}

/// 会话开始前刷新：按当前所有屏的最大缩放重钉（只有变化才调用 WebView）。
pub fn refresh_overlay_scale(app: &tauri::AppHandle) {
    let scales: Vec<f64> = app
        .available_monitors()
        .map(|v| v.into_iter().map(|m| m.scale_factor()).collect())
        .unwrap_or_default();
    let want = pick_overlay_scale(&scales);
    let cur = OVERLAY_SCALE_MILLI.load(Ordering::SeqCst) as f64 / 1000.0;
    if (want - cur).abs() > 0.001 || cur == 0.0 {
        let _ = apply_overlay_scale(app, want);
    }
}

pub fn set_overlay_hwnd(hwnd: isize) {
    OVERLAY_HWND.store(hwnd, Ordering::SeqCst);
    hide_from_taskbar(hwnd);
    exclude_from_capture(hwnd);
}

/// 任务栏带（各屏全屏 − 工作区差集）：overlay 铺**全屏并集**后，这些区域
/// 显示快照内容但点击穿透（WM_NCHITTEST 返回 HTTRANSPARENT——系统对同一点
/// 继续下层窗口命中测试，跨进程有效，overlay 下层即任务栏/桌面）。
/// 2026-08-31 定案（用户反馈：全屏截图时任务栏意外出现——旧工作区铺窗
/// 方案让任务栏区透出**动态真实桌面**，破坏全屏定格沉浸感；此前 k7 挖洞
/// 只解决“任务栏可点”，快照内容仍缺一块）：全屏铺窗盖住任务栏（快照
/// 完整显示）+ 任务栏带穿透（任务栏仍完整可点，托盘不再被吞）。
/// 坐标 = **并集坐标系**（窗口原点即并集原点，任务栏带计算时已减原点）。
/// 每屏候选四条带（上/下/左/右），由工作区与全屏矩形差出；带间重叠无害
/// （命中测试 OR 语义）。唤起时计算存储，会话期间常驻（窗口不收缩）。
pub fn taskbar_strips_for(
    mons: &[crate::core::sys::monitors::MonitorInfo],
    origin_x: i32,
    origin_y: i32,
) -> Vec<crate::core::types::Rect> {
    let mut strips = Vec::new();
    for m in mons {
        let f = m.rect;
        let w = m.work_rect;
        if f == w {
            continue; // 无任务栏带（全屏工作区，自动隐藏任务栏）
        }
        // 上带（工作区下移）
        if w.y > f.y {
            strips.push(Rect {
                x: f.x - origin_x,
                y: f.y - origin_y,
                width: f.width,
                height: w.y - f.y,
            });
        }
        // 下带（工作区上移）
        if w.y + w.height < f.y + f.height {
            strips.push(Rect {
                x: f.x - origin_x,
                y: (w.y + w.height) - origin_y,
                width: f.width,
                height: (f.y + f.height) - (w.y + w.height),
            });
        }
        // 左带（工作区右移）
        if w.x > f.x {
            strips.push(Rect {
                x: f.x - origin_x,
                y: w.y - origin_y,
                width: w.x - f.x,
                height: w.height,
            });
        }
        // 右带（工作区左移）
        if w.x + w.width < f.x + f.width {
            strips.push(Rect {
                x: (w.x + w.width) - origin_x,
                y: w.y - origin_y,
                width: (f.x + f.width) - (w.x + w.width),
                height: w.height,
            });
        }
    }
    strips
}

/// 任务栏带存储（窗口客户区坐标 = 并集坐标）：唤起时
/// taskbar_strips_for 计算后写入，overlay subclass 的 WM_NCHITTEST 读取。
/// 2026-08-31 去锁优化：WM_NCHITTEST 在每次鼠标移动时触发（高频读），
/// Mutex 读在命中测试频率下有竞争风险 → 改 RwLock 并发读（写仅在唤起时一次）。
static TASKBAR_STRIPS: std::sync::LazyLock<RwLock<Vec<Rect>>> =
    std::sync::LazyLock::new(|| RwLock::new(Vec::new()));

pub fn set_taskbar_strips(strips: Vec<Rect>) {
    *TASKBAR_STRIPS.write().unwrap() = strips;
}

/// 窗口原点缓存（并集坐标系，物理像素）：WM_NCHITTEST 每次鼠标移动高频触发，
/// 原点仅在唤起时变更（set_window_geometry 同帧更新）——命中测试直接读原子
/// 缓存，免高频 GetWindowRect 系统调用（2026-09-01 B9 性能治理）。
static OVERLAY_ORIGIN_X: AtomicI32 = AtomicI32::new(0);
static OVERLAY_ORIGIN_Y: AtomicI32 = AtomicI32::new(0);

/// overlay 应有的并集几何（x, y, w, h；物理像素，并集坐标系）
type UnionGeom = (i32, i32, i32, i32);

/// overlay 应有的并集几何：`set_window_geometry` 同帧写入。
/// **WM_DPICHANGED 兜底回弹的唯一依据**——回弹时不重新枚举显示器（DPI 变更瞬间
/// 拓扑可能尚未刷新，且该消息在 UI 线程上，禁止做枚举重活）。所有
/// `set_window_geometry` 调用点均传并集几何（唤起铺窗 / 拓扑变化刷新），
/// 故缓存值与「窗口应有的形状」恒等。
static OVERLAY_UNION_GEOM: std::sync::LazyLock<RwLock<Option<UnionGeom>>> =
    std::sync::LazyLock::new(|| RwLock::new(None));

/// SetWindowPos 一次设置窗口位置+尺寸（同帧生效，无中间帧）：完成态收缩/回退
/// 编辑态用——tauri 的 setPosition+setSize 是两次 IPC，中间帧（新位置旧尺寸 /
/// 旧位置新尺寸）在内容隐藏期（shrinkHiding）透出真实桌面，用户感知「确认时
/// 闪一下」（用户反馈）。SWP_NOZORDER：保持 z 序（置顶由 force_topmost 单独管理）。
pub fn set_window_geometry(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    // 原点缓存同帧更新（WM_NCHITTEST 高频读；几何仅在唤起时变更）
    OVERLAY_ORIGIN_X.store(x, Ordering::SeqCst);
    OVERLAY_ORIGIN_Y.store(y, Ordering::SeqCst);
    // 并集几何缓存：WM_DPICHANGED 回弹依据（见 OVERLAY_UNION_GEOM 注释）
    *OVERLAY_UNION_GEOM.write().unwrap() = Some((x, y, w, h));
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut _),
            None,
            x,
            y,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// 强制窗口到 topmost 组顶（Win32 SetWindowPos 级，不抢焦点）：
/// `set_always_on_top(true)` 对已是 topmost 的窗口可能只设位不重新置顶（tao 行为）——
/// 收缩等几何操作把 overlay 提到组顶后，功能条仅靠 set_always_on_top 拉不回来
/// （用户反馈：✓ 确认后功能条消失——日志 pattern：region 确认后紧跟 dismiss）。
/// SWP_NOACTIVATE：置顶不抢焦点（不干扰当前输入焦点；需要焦点时由唤起链路单独激活）。
pub fn force_topmost(hwnd: isize) {
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut _),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// 会话期 overlay 置顶重断言（S4 交互节点加固·2026-10-23·用户 v2.0 §2.2）：
/// 用户离散/连续鼠标交互（确认选区、阶段切换、选区拖拽、放置平移缩放）时把
/// overlay 重断言到 topmost 组顶，防御外部置顶应用（PIP 播放器/系统通知）会话
/// 期插队盖住 UI——tauri alwaysOnTop 只置 WS_EX_TOPMOST 位，之后新出现的置顶窗
/// 会压到 overlay 之上，须在交互节点显式拉回（记忆 ce85975f「常驻非静态属性，
/// 须在关键交互节点维护层级」；force_topmost 的 SWP_NOACTIVATE 不夺焦点）。
///
/// **绝不挂 hdr_anno_place**：文字标注期 caret 每帧下发 anno_place，若在此重断言
/// 会把透明 overlay 压到 IME 候选窗之上，致 CJK 鼠标选词失效（键盘选词因不夺焦
/// 仍可用，但鼠标回归不可接受）。仅挂非文字鼠标交互命令——拖拽/平移期用户不可
/// 能处于 IME 组合中（点击即取消组合），零回归。
///
/// 门控：仅会话激活（SESSION_ACTIVE）+ overlay 可见（overlay 隐藏时
/// hdr_layer 才是浮动面板，此时重断言无意义）。节流：min_interval_ms 内至多一次
/// ——连续拖拽命令 8~12ms 高频触发，节流防 ~125/sec 冗余 SetWindowPos churn；
/// 离散节点传 0 = 立即断言（不受节流限，但仍刷新时间戳供后续连续命令节流）。
static LAST_TOPMOST_ASSERT_MS: AtomicU64 = AtomicU64::new(0);
pub fn ensure_overlay_topmost(min_interval_ms: u64) {
    if !SESSION_ACTIVE.load(Ordering::SeqCst) {
        return;
    }
    let overlay = OVERLAY_HWND.load(Ordering::SeqCst);
    if overlay == 0 {
        return;
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        if !IsWindowVisible(HWND(overlay as *mut _)).as_bool() {
            return;
        }
    }
    let now = now_ms_pub();
    if min_interval_ms > 0 {
        let last = LAST_TOPMOST_ASSERT_MS.load(Ordering::SeqCst);
        if now.saturating_sub(last) < min_interval_ms {
            return;
        }
        // CAS 抢占：并发交互命令只放行一个，其余本轮跳过（免重复 SetWindowPos）
        if LAST_TOPMOST_ASSERT_MS
            .compare_exchange(last, now, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
    } else {
        LAST_TOPMOST_ASSERT_MS.store(now, Ordering::SeqCst);
    }
    force_topmost(overlay);
}

/// 设置窗 owned window（决策1，2026-10-04）：owner=overlay——系统保证 owned
/// 恒在 owner 之上（相对层级：会话期 overlay topmost 可见时设置窗在其上，
/// 无需自身 topmost/alwaysOnTop → 不凌驾他应用）。overlay 只 hide 不 minimize、
/// 两窗常驻不销毁 → 「owner 最小化联动隐藏 / owner 销毁联动销毁」副作用均
/// 不发生。MSDN：GWLP_HWNDPARENT 用于更改**顶级窗口的所有者**（子窗口父级
/// 必须用 SetParent）——设置窗是顶级窗口，正是此用途；同进程窗口调用不失败
/// （跨进程才失败）。幂等：setup 建立 + present 兜底重复设置无害。
///
/// 2026-10-29 层级修复：GWLP_HWNDPARENT 只改所有权**不改 z 序**——若 overlay
/// 已先处于 topmost 带再设 owned（会话中开设置窗的常态时序），设置窗会留在
/// 普通带，被 topmost 带整体盖住（带间比较优先于 owned 关系）→ 设置窗落在
/// 全屏 overlay 下面、点不到（用户实机回报）。补一次带 hWndInsertAfter 的真实
/// SetWindowPos(HWND_TOPMOST) 重插：设置窗入 topmost 带，系统随后维护 owned
/// 恒在 owner 之上（owner 反复重断言 topmost 也不会把 owned 甩掉）。
/// SWP_NOACTIVATE：置顶不抢焦点。
pub fn set_window_owner(hwnd: isize, owner: isize) {
    if hwnd == 0 || owner == 0 {
        return;
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowLongPtrW, SetWindowPos, GWLP_HWNDPARENT, HWND_TOPMOST, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE,
        };
        let prev = SetWindowLongPtrW(HWND(hwnd as *mut _), GWLP_HWNDPARENT, owner);
        // 真实重插（不写 SWP_NOZORDER）：入 topmost 带 + 使 owner 更改生效。
        let _ = SetWindowPos(
            HWND(hwnd as *mut _),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        crate::nlog!("[settings] owned window 已设置并提 topmost：owner={owner}（prev={prev}）");
    }
}

/// 非会话期设置窗降为普通窗口（摘 owner + 普通带顶）。设置窗 owned-by-overlay
/// 仅为「会话期在 topmost overlay 之上」；overlay 隐藏时设置窗应是普通窗口
/// （用户裁定「不凌驾他应用」），外部窗口（资源管理器等）按正常 z 序后激活
/// 自然在上——消除「找资源管理器窗口+置顶」的竞态补丁。仅在 present（非
/// Focused 回调）调用，无 IPC 自激循环风险（上轮卡死教训）。
/// 2026-10-29：HWND_NOTOPMOST 是「普通带**底**」（压底会让普通唤醒的设置窗
/// 躲在其他窗口后面，只能靠 SetForegroundWindow 碰运气拉回）→ 改 HWND_TOP
/// 落到普通带**顶**：不凌驾 topmost 应用、又不被普通窗口遮住。
pub fn detach_settings_owner(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowLongPtrW, SetWindowPos, GWLP_HWNDPARENT, HWND_TOP, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        };
        let _ = SetWindowLongPtrW(HWND(hwnd as *mut _), GWLP_HWNDPARENT, 0);
        let _ = SetWindowPos(
            HWND(hwnd as *mut _),
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        crate::nlog!("[settings] 非会话期：设置窗降为普通窗口（摘 owner + HWND_TOP 普通带顶）");
    }
}

/// overlay 可见性（纯 Win32 直查，零 tauri 通道依赖，任意线程可用；与
/// settings_visible_win32 同构，避开 async 层 w.is_visible() 走 proxy 失败）。
pub fn overlay_visible_win32() -> bool {
    // 2026-12-01：停靠态（屏幕外、并集尺寸，可见）**不算会话可见**——
    // 所有基于 Win32 可见性的会话判定/层级/输入逻辑统一排除 parked。
    if overlay_parked() {
        return false;
    }
    let h = OVERLAY_HWND.load(Ordering::SeqCst);
    if h == 0 {
        return false;
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        IsWindowVisible(HWND(h as *mut _)).as_bool()
    }
}

/// 设置窗层级随会话态动态应用（present 时调用）：会话期（overlay 可见）
/// owned 置顶（在 topmost overlay 之上）；非会话期（overlay 隐藏）普通窗口
/// （不凌驾外部应用，资源管理器等后激活自然在上）。详见 detach_settings_owner。
pub fn apply_settings_layer(sw: isize) {
    if sw == 0 {
        return;
    }
    if overlay_visible_win32() {
        set_window_owner(sw, OVERLAY_HWND.load(Ordering::SeqCst));
    } else {
        detach_settings_owner(sw);
    }
}

/// 设置窗可见性（纯 Win32 直查：热键/托盘回调任意线程可用，零 tauri 通道依赖）。
pub fn settings_visible_win32() -> bool {
    let h = SETTINGS_HWND.load(Ordering::SeqCst);
    if h == 0 {
        return false;
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        IsWindowVisible(HWND(h as *mut _)).as_bool()
    }
}

/// EnumChildWindows 子窗回调（enable_overlay_input 专用·2026-10-22 递归修复）：
/// 先递归本窗全部后代（WebView2 渲染输入窗在嵌套层·Chrome_WidgetWin_0 →
/// Chrome_RenderWidgetHostHWND），再按 lparam 启用/禁用本窗。
unsafe extern "system" fn child_enable(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::EnumChildWindows(
            Some(hwnd),
            Some(child_enable),
            lparam,
        )
    };
    let _ = unsafe {
        windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(hwnd, lparam.0 != 0)
    };
    windows::core::BOOL(1)
}

/// 启用/禁用 overlay 整窗输入（application-modal，决策3，2026-10-04）：设置窗
/// present 成功后禁用（模态对话框须禁用 owner，Microsoft 警告）；设置窗关闭时
/// 无条件恢复（幂等，防异常路径残留 disabled overlay 吞掉全屏点击）。
/// 2026-10-22 递归修复：EnableWindow 不级联子窗——overlay 实际输入接收者是
/// WebView2 子窗，仅禁顶层时标记界面依旧响应（用户实锤）；须 EnumChildWindows
/// 递归禁全部后代窗，恢复时 on=true 一并递归恢复（幂等）。
/// 设置窗可见标志（2026-10-22 tp-pan 门控）：设置窗占前时，触控板双指
/// 平移（trackpad.rs 全局 Raw Input 监听·无焦点概念）是用户滚动设置页的
/// 动作，不得平移标注界面成品图——置位后 trackpad.rs emit 前检查直接不发。
/// finish_settings_present 置 true / close_settings_window 置 false。
static SETTINGS_VISIBLE: AtomicBool = AtomicBool::new(false);

/// 设置窗可见标志置位/读取（tp-pan 门控用）。
pub fn settings_front(v: bool) {
    SETTINGS_VISIBLE.store(v, Ordering::SeqCst);
}

/// 设置窗当前是否可见占前。
pub fn settings_front_now() -> bool {
    SETTINGS_VISIBLE.load(Ordering::SeqCst)
}

pub fn enable_overlay_input(on: bool) {
    let h = OVERLAY_HWND.load(Ordering::SeqCst);
    if h == 0 {
        return;
    }
    unsafe {
        // windows 0.62 重组：EnableWindow 移入 Input::KeyboardAndMouse，
        // 且签名直接收 bool（benable），无需 BOOL 转换。
        use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
        use windows::Win32::UI::WindowsAndMessaging::EnumChildWindows;
        let _ = EnableWindow(HWND(h as *mut _), on);
        // 顶层 + 全部后代窗（含 WebView2 渲染输入窗）递归启用/禁用
        let _ = EnumChildWindows(Some(HWND(h as *mut _)), Some(child_enable), LPARAM(on as isize));
    }
}


/// 统一会话收口（所有退出路径：页面右键 / 页面 Esc / 失焦 / ✕ / dismiss 命令）：
/// **无条件幂等**（2026-09-01 会话架构根治 B2，不变量 2）：不看 SESSION_ACTIVE——
/// 互斥可能已被 WM_SHOWWINDOW 抢先复位（历史「UI 没了、退也退不出去」死锁的
/// 根因），收口必须无条件执行；重复调用无副作用（前端 keydown 与 WM_SHOWWINDOW
/// 双触发、用户连按 Esc/连点 ✕ 都安全）。
/// 顺序：bump_gen（会话边界）→ hide（触发 subclass WM_SHOWWINDOW 兜底，同样
/// 幂等）→ leave → 资源清理延迟调度。
/// 每会话 reload 已退役（2026-09-02）：reload 依赖 dev server 健康，失败即白屏
/// ——「强制结束后 qoder 无法启动、全功能失效」链路的元凶之一；页面常驻由
/// 前端 session-reset 握手清状态，死页（渲染进程崩溃）由 present 链路
/// wait_page_ready 超时 reload 自愈承担。
pub fn dismiss_session_windows(app: &tauri::AppHandle) {
    session_bump_gen();
    // A1：收口即丢弃挂起的 UI 载荷——否则迟到的页面握手会把上一次会话画回去。
    crate::clear_pending_ui();
    // 倒计时取消：延迟截图倒计时中收口（再按热键/Esc/失焦）→ 到点线程放弃抓屏

    // 退场动画同步：先通知前端开始 chrome 退场（180ms），紧随其后原生层开始自己的
    // 淡出（同样 180ms）——两边由同一收口动作触发，同帧起步、同帧收尾。
    // 前端在此之前一直是"在场"的，不会先崩掉再等画面。
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.emit("overlay-closing", ());
    }
    // P2 阶段 B：原生 HDR 层先于 overlay 销毁（否则 overlay hide 后 HDR 层
    // 暴露在桌面上一帧——跨线程 DestroyWindow 同步销毁，收口关键路径零阻塞）
    crate::hdr_layer::dismiss();
    // 问题③安全网（边缘路径，最小侵入）：设置窗是 overlay 的 owned window，但
    // Win32 下 owner 被 hide 时 owned 窗**不自动隐藏**（仅 minimize/destroy 才联动）。
    // 会话经非设置路径收口（WM_DISPLAYCHANGE 显示器拓扑变化等）时，若设置窗仍开着
    // 会独自悬浮。此处轻量关设置窗——**不走 close_settings_window**（其尾部在前台
    // 非自家时反调 dismiss_session_windows 会重入）。仅当设置窗确可见才动作：常见
    // 「无设置的收口路径」完全 no-op，零额外开销；standalone 托盘设置无会话 → 本
    // 函数不触发 → 不受影响。enable_overlay_input/hide 均幂等。
    if settings_visible_win32() {
        crate::nlog!("[settings] 会话收口联动关闭设置窗（安全网，非 close_settings 路径）");
        enable_overlay_input(true); // 幂等恢复 owner 输入（模态期禁用的闭环）
        if let Some(w) = app.get_webview_window("settings") {
            let _ = w.hide();
        }
        let sh = SETTINGS_HWND.load(Ordering::SeqCst);
        if sh != 0 {
            unsafe {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::UI::WindowsAndMessaging::{
                    IsWindowVisible, ShowWindow, SW_HIDE,
                };
                let hwnd = HWND(sh as *mut _);
                if IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
        }
    }
    // 2026-12-01：收口不再 hide（隐藏态窗口可能永久收不到事件），改为停靠到
    // 虚拟桌面之外（并集尺寸、可见态）。会话判定用「可见 && !parked」。
    crate::park_overlay(app);
    // 不依赖 hide 成功与否：直接同步收口（幂等，WM_SHOWWINDOW 路径重复执行无害）
    session_leave();
    // 资源清理移出收口关键路径：统一调度（延迟线程 + 代数守卫，见函数注释）
    schedule_session_resource_cleanup();
}

/// 会话资源清理统一调度（2026-08-31 审查加固）：WGC 窗口活会话（防 hwnd
/// 复用残留）+ 原始帧（~100MB 级显存镜像）+ 窗口确认暂存（PNG + f16）——
/// 锁 + Close 合计 10~50ms，用户点 ✕/Esc 时不该等它，延迟 200ms 执行避开与
/// 窗口隐藏/销毁竞争（幂等，重复收口无害）。
/// **代数守卫**：执行时若新会话已开始（互斥在位且代数已变）则放弃本轮清理
/// ——旧资源已被新会话接管/覆盖，防误清新会话数据（退出→重入 <200ms 竞态；
/// 下个收口再清，不泄漏）。
/// **所有收口路径统一走本函数**：旧实现只有 ✕（dismiss_session）路径清理，
/// Esc/失焦路径（WM_SHOWWINDOW 兜底）不清理——
/// WGC 窗口会话缓存无限累积（每窗口一个常驻捕获线程+帧池 → 长期使用变卡）。
pub fn schedule_session_resource_cleanup() {
    let gen = session_gen();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        if SESSION_ACTIVE.load(Ordering::SeqCst) && session_gen() != gen {
            crate::nlog!(
                "[session] 清理跳过：新会话已开始（代数 {gen} → {}）",
                session_gen()
            );
            return;
        }
        crate::core::capture::wgc::clear_window_sessions();
        crate::core::snapshot::clear_latest_frames();
        crate::core::snapshot::clear_window_take();
    });
}

/// 装 overlay 窗口 subclass（setup 一次性）：任务栏带穿透命中测试 +
/// 任何隐藏路径（前端事件 / dismiss 命令）的 WM_SHOWWINDOW(FALSE) 统一在此收口。
/// 2026-09-01 零钩子：不再设置 WS_EX_NOACTIVATE——overlay 是可激活窗口：
/// 唤起时激活拿键盘焦点（页面直收 Esc/Shift，右键是页面事件），无任何低级钩子。
/// 历史背景：NOACTIVATE 是双窗口时代防「点击激活置顶盖住功能条」的机制，
/// 单窗口化后无此顾虑；而其副作用（无焦点 → 一切键盘输入靠钩子 → 钩子脆弱性）
/// 是右键/快捷键失效问题的架构性根源。
pub fn install_overlay_subclass(hwnd: isize) {
    set_overlay_hwnd(hwnd);
    unsafe {
        let _ = SetWindowSubclass(HWND(hwnd as *mut _), Some(overlay_subclass_proc), 1, 0);
    }
}

unsafe extern "system" fn overlay_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _ref: usize,
) -> LRESULT {
    match msg {
        // 任务栏带点击穿透：命中测试时命中任务栏带返回 HTTRANSPARENT（等效
        // WS_EX_TRANSPARENT 机制：系统对同一点继续**下层窗口**命中测试，跨进程
        // 有效——overlay 下层即任务栏/桌面，穿透后托盘/任务栏正常交互）。
        // 全屏铺窗 + 带穿透 = 快照完整定格 + 任务栏完整可点（用户反馈：全屏
        // 截图时任务栏意外出现——旧工作区铺窗让任务栏区透出动态真实桌面）。
        // lParam = 屏幕坐标（有符号，负坐标屏用 i16 解回）；窗口原点读原子缓存
        // （OVERLAY_ORIGIN_X/Y，set_window_geometry 同帧更新——几何仅在唤起时
        // 变更，免每次鼠标移动都 GetWindowRect 系统调用，2026-09-01 B9）。
        WM_NCHITTEST => {
            let raw = lparam.0 as i32;
            let sx = (raw & 0xFFFF) as i16 as i32;
            let sy = ((raw >> 16) & 0xFFFF) as i16 as i32;
            let px = sx - OVERLAY_ORIGIN_X.load(Ordering::SeqCst);
            let py = sy - OVERLAY_ORIGIN_Y.load(Ordering::SeqCst);
            let hit = TASKBAR_STRIPS
                .read()
                .unwrap()
                .iter()
                .any(|s| px >= s.x && py >= s.y && px < s.x + s.width && py < s.y + s.height);
            if hit {
                return LRESULT(HTTRANSPARENT as isize);
            }
            // 非任务栏带：正常客户区（框选/标注交互命中测试）
            return LRESULT(HTCLIENT as isize);
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            // 收口兜底（任何 hide 路径统一在此收口；幂等——主收口
            // dismiss_session_windows 先走一遍，重复执行无害）
            session_bump_gen();
            // 窗口确认暂存清理（异常路径兜底）
            crate::core::snapshot::clear_window_take();
            // 会话占用复位：下次热键可正常进入（互斥见 SESSION_ACTIVE 注释）
            session_leave();
            // 资源清理（同 dismiss 主收口：统一延迟调度）
            schedule_session_resource_cleanup();
            // 兜底路径不重入 reload：主收口（dismiss_session_windows）已统一
            // 调度（防抖窗口内重复收口不会重复 reload）
            // 2026-08-31 隐藏期几何收缩退役（界面错位根治）：旧实现在此收缩到
            // 320×240 角落释放大表面缓冲——但收缩/铺回循环会触发 DPR 切换 +
            // resize 与快照事件竞态 → 换算基准陈旧 → 快照背景只盖半屏、其余露黑，
            // 即用户反馈的「主屏界面错位」。窗口常驻并集几何：隐藏期仅保留大表面缓冲，
            // 换取 DPI 稳定与零竞态（正确性 > 隐藏期内存）。
        }
        // DPI 变更（2026-10-27 全缩放组合底层兼容）：Per-Monitor V2 下本窗口只有
        // 一个 DPR（= 窗口主所在屏 DPI），而 overlay 铺的是**所有屏的并集**。
        // tao/wry 收到 WM_DPICHANGED 会按系统 suggested rect 调 SetWindowPos——把
        // 精确并集几何改成「新 DPI 下的建议尺寸」，窗口随即缩小/位移（用户反馈：
        // 笔记本屏唤醒后 Windows 缩放异常）。此处只留痕，实际回弹在下方
        // DefSubclassProc 之后——必须先让 Chromium 读完消息（更新栅格化比例，
        // 前端 DPR 监听随之自愈），再覆盖几何，否则 DPR 会停留在旧值。
        WM_DPICHANGED => {
            let new_dpi = (lparam.0 as u32) & 0xFFFF;
            nlog!(
                "[dpi] overlay 收到 WM_DPICHANGED new_dpi={}（随后回弹并集几何）",
                new_dpi
            );
        }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
    if msg == WM_DPICHANGED {
        // 回弹在 DefSubclassProc 之后：同一消息处理栈内 SetWindowPos 最终生效，
        // 前端不会观察到 suggested rect 中间帧（无闪烁）；并集几何从缓存读，
        // 不回主线程枚举显示器。
        if let Some((x, y, w, h)) = *OVERLAY_UNION_GEOM.read().unwrap() {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            OVERLAY_ORIGIN_X.store(x, Ordering::SeqCst);
            OVERLAY_ORIGIN_Y.store(y, Ordering::SeqCst);
            nlog!("[dpi] overlay 几何已回弹并集 {w}x{h}@({x},{y})（抵消 suggested rect）");
        } else {
            nlog_warn!("[dpi] overlay 并集几何缓存为空（DPI 变更早于首次铺窗）→ 不回弹");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::pick_overlay_scale;

    #[test]
    fn pick_scale_covers_all_combinations() {
        assert_eq!(pick_overlay_scale(&[]), 1.0);
        assert_eq!(pick_overlay_scale(&[1.0, 1.0]), 1.0);
        assert_eq!(pick_overlay_scale(&[1.25, 1.0]), 1.25);
        assert_eq!(pick_overlay_scale(&[1.5, 1.0]), 1.5);
        assert_eq!(pick_overlay_scale(&[1.75, 1.25]), 1.75);
        assert_eq!(pick_overlay_scale(&[2.0, 1.0]), 2.0);
        assert_eq!(pick_overlay_scale(&[2.25, 1.5]), 2.25);
        assert_eq!(pick_overlay_scale(&[2.5, 1.0]), 2.5);
        assert_eq!(pick_overlay_scale(&[3.0, 2.0]), 3.0);
        assert_eq!(pick_overlay_scale(&[4.0]), 3.0, "clamp 上界");
    }
}
