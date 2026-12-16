//! 连拍反馈原生透传窗（提示系统 v3.0：边缘光晕同步快门 + 右上角 Toast 异步分条队列）。
//!
//! 载体：`WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` +
//! `UpdateLayeredWindow(ULW_ALPHA)` 逐像素 alpha（HDR 桌面 rec2100-pq 合成下可靠，
//! 不用 LWA_COLORKEY——见 frame_win 头注）。常驻待命（Dormant 时 `SW_HIDE` 不销毁，
//! 避免每次建窗成本）。自家窗唯一创建处 `exclude_from_capture` 登记（防自拍纪律）。
//!
//! 点击穿透（v3.0 §一-2「鼠标全穿透」+ 强制退出诉求的折中）：不用 `WS_EX_TRANSPARENT`，
//! 而由 `WM_NCHITTEST` 承载——默认整窗 `HTTRANSPARENT` 让点击直达下层游戏，仅命中右上角
//! Toast 队列矩形时 `HTCLIENT` 捕获 → 用户点它强制退出连拍（无损：静默反馈但已入队仍落盘）。
//!
//! 双通道反馈（v3.0 §二，纯像素绘制 + GDI 中文文字，零 WebView2）：
//! - **边缘光晕（同步快门）**：只在**入队那一刻**闪一次。焦点屏四边色带；淡青绿
//!   `#7A9E82`=入队成功、暗红 `#9C5A5A`=入队失败（池满/未就绪）；150ms 淡出（到期清除
//!   近似）；单飞行者覆盖不混色（红盖绿）。**异步结果绝不再闪边缘**（橙/红只进 Toast）。
//! - **右上角 Toast 矩阵（异步对账 + 同步丢弃）**：按 `BURST_BATCH_US`=300ms 绝对时间桶把按压
//!   打包，每桶**一条独立新条**（同条完成时就地改写为终态，绝不新增条）；从底部滑入、旧条上顶，
//!   最多同时 4 条，第 5 条挤掉最旧；左侧低饱和圆点（绿=已存/橙=保底/红=失败或丢弃，单条≤10）、
//!   右侧米白中文（`已捕获 N 张 (处理中...)` → `2 张已存，1 张保底 TIFF，3 张丢弃（队列已满），1 张
//!   失败（磁盘满）` 等）。**两类负面语义分层**：「丢弃」=入队前被拒（池满/未就绪/盘满，`note_discarded`
//!   同步计入，补 v3.0 语义留白——原只闪红边不进 Toast 令丢帧隐形）、「失败」=入队后出错（`reconcile`
//!   异步归账）；动态停留纯成功 2.5s、含橙/红/丢弃 4.0s 后向上退场。
//!
//! 文字渲染（2026-10-27 修复「看不清/颜色不对」）：GDI 在 32bpp DIB 上直接 `TextOutW`
//! 会把字形像素 alpha 写 0，收尾预乘后文字整行被抹成透明（只剩圆点/暗板）。故改为
//! **覆盖率掩膜合成**：白字黑底渲染到独立 DIB → 取 R 通道作覆盖率 → 按覆盖率把米白
//! 文字合成进目标像素、并把 alpha 抬向不透明，保证 ULW 预乘后清晰、色准。
//!
//! 尺寸自适应（2026-10-27 修复「太小」）：所有度量按**焦点屏物理高度**比例推导
//! （`text_h ≈ 屏高 1.7%`），不再写死 22 物理 px，随分辨率/缩放自然放大。
//!
//! Toast 退场（2026-10-27 修复「已存提示随界面一起消失」）：退场由本常驻窗自带的
//! `WM_TIMER`（120ms）驱动，**独立于 worker 心跳**；会话 `Dormant` 只收光晕、保留下
//! 已入 Toast 队列，保证动态停留走满后再 `SW_HIDE`，不会在会话收口瞬间被抹掉。
//!
//! 线程纪律（死锁根治，2026-10-27）：本常驻窗归 **hotkey 消息线程** 所有，所有窗口 API
//! 只在归属线程串行执行。归属线程（flash 绿/红、点击命中、WM_TIMER 退场）在 wndproc/press
//! 内直接 `repaint()`；worker 线程（reconcile/tick/休眠）只改 GLOW/ROWS 状态锁后经
//! `request_repaint` 投递 `WM_BURST_PAINT`（PostMessage 非阻塞），由归属线程统一 repaint——
//! 杜绝跨线程 SetWindowPos/ShowWindow/UpdateLayeredWindow 与 `DRAW` 锁互锁死锁。全程不经
//! tauri 主线程消息通道（记忆 e02c9d5d）。

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, Once};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GetTextExtentPoint32W,
    SelectObject, SetBkMode, SetTextColor, TextOutW, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY,
    BI_RGB, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DIB_RGB_COLORS, DEFAULT_CHARSET, HGDIOBJ,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, GetSystemMetrics, KillTimer, SetTimer, HTCLIENT,
    HTTRANSPARENT, RegisterClassW, SetWindowPos, ShowWindow, UpdateLayeredWindow, WNDCLASSW,
    HWND_TOPMOST, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, ULW_ALPHA, WM_LBUTTONDOWN, WM_NCHITTEST, WM_TIMER,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::core::burst::{OutcomeKind, BURST_BATCH_US};
use crate::core::types::Rect;

// —— 光晕（同步快门）——
/// 光晕停留时长（µs，用户裁定 150ms 淡出——实现为到期清除的短闪近似）。
const GLOW_HOLD_US: u64 = 150_000;

// —— Toast 队列（异步对账，v3.0 §三/§四）——
/// 动态停留：纯成功 2.5s。
const DWELL_OK_US: u64 = 2_500_000;
/// 动态停留：含橙/红 4.0s。
const DWELL_BAD_US: u64 = 4_000_000;
/// 屏幕最多同时显示条数（第 5 条滑入挤掉最旧）。
const MAX_VISIBLE: usize = 4;
/// 单条最多容纳点数（超出截断显示，文字仍报全量计数）。
const DOT_MAX: u32 = 10;

// —— 退场定时器（归属线程 WM_TIMER，独立于 worker 心跳）——
const TIMER_ID: usize = 0xB005;
const TIMER_MS: u32 = 120;

static REG: Once = Once::new();
const CLASS_NAME: windows::core::PCWSTR = windows::core::w!("NahidaBurstWin");
/// 常驻窗句柄（0=未创建）。
static BURST_HWND: AtomicIsize = AtomicIsize::new(0);

/// 本窗句柄（0=未创建）——统一强制退出（hotkey_win::emergency_unstick）跨线程
/// ShowWindowAsync 解套用；只读快照，不做任何状态判定。
pub fn hwnd() -> isize {
    BURST_HWND.load(Ordering::SeqCst)
}
/// 中文字体句柄缓存（0=未建，归属线程首绘时建，全体行共用）。
static BURST_FONT: AtomicIsize = AtomicIsize::new(0);
/// 字体缓存对应的高度（分辨率变化时按新高度重建）。
static BURST_FONT_H: AtomicIsize = AtomicIsize::new(0);
/// ULW 绘制序列化锁（仅归属线程 repaint 持，序列化状态读）。
static DRAW: Mutex<()> = Mutex::new(());
/// 重绘请求合并位：worker/按压高频事件只置位 + 首次投递 WM_BURST_PAINT；待归属线程
/// 处理时在 repaint 入口清除。避免连拍高频事件把消息队列塞满、把热键线程拖满。
static PAINT_PENDING: AtomicBool = AtomicBool::new(false);
/// Toast 可点命中矩形列表（焦点屏绝对坐标 x,y,w,h）——仅归属线程读写；点任一命中区强制退出。
static HIT: Mutex<Vec<(i32, i32, i32, i32)>> = Mutex::new(Vec::new());

/// 反馈态（绿=成功/入队、红=失败、橙=兜底）——贯穿光晕与状态点。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Glow {
    Green,
    Red,
    Orange,
}

impl Glow {
    /// 低饱和直色 RGB（v3.0 指定色值）。
    fn rgb(self) -> (u8, u8, u8) {
        match self {
            Glow::Green => (122, 158, 130), // 淡青绿 #7A9E82
            Glow::Red => (156, 90, 90),     // 暗红 #9C5A5A
            Glow::Orange => (217, 160, 91), // 暖橙 #D9A05B
        }
    }
}

/// 打包直通（未预乘）BGRA u32：内存字节序 B,G,R,A（32bpp BI_RGB DIB 口径）。收尾统一预乘。
#[inline]
fn pack(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | (b as u32)
}

/// 尺寸度量：全部由「焦点屏物理高度」比例推导，随分辨率/缩放自适应（修「太小」）。
struct Metrics {
    text_h: i32,
    row_h: i32,
    pad_x: i32,
    margin: i32,
    dot_d: i32,
    dot_step: i32,
    vstack: i32,
    gap: i32,
    glow_px: i32,
}

impl Metrics {
    /// 以屏高为基准：文字约 1.7% 屏高（1800→31px、1440→24px、1080→18px），其余同比。
    fn for_screen(screen_h: i32) -> Self {
        let text_h = ((screen_h.max(1) as f32) * 0.017).round().clamp(16.0, 64.0) as i32;
        let m = |f: f32| (((text_h as f32) * f).round() as i32).max(1);
        Self {
            text_h,
            row_h: m(1.7),
            pad_x: m(0.55),
            margin: m(0.8),
            dot_d: m(0.42),
            dot_step: m(0.68),
            vstack: m(0.3),
            gap: m(0.5),
            glow_px: m(0.2).max(4),
        }
    }
}

/// 光晕态（焦点屏矩形 + 色 + 到期）。
#[derive(Clone)]
struct GlowState {
    color: Glow,
    screen: Rect,
    until_us: u64,
}

/// 一条 Toast = 一个 300ms 波次的对账行。
#[derive(Clone)]
struct Row {
    batch_id: u64,
    screen: Rect,
    captured: u32,
    saved: u32,
    fallback: u32,
    rejected: u32,
    /// 同波次首个**入队后**失败短原因（Part A）：toast「N 张失败（原因）」；无失败/未知 None。
    reject_reason: Option<&'static str>,
    /// 同波次**入队前被拒丢弃**的帧数（池满 / 未就绪 / 盘满——按压即终态，不经 worker）。
    /// 补 v3.0 语义留白：原设计这类只闪红边缘、不进 Toast，令丢帧在持久提示里隐形。
    discarded: u32,
    /// 首个丢弃短原因（面向用户、简洁可操作，如「队列已满，请放慢连拍」）；无丢弃 None。
    discard_reason: Option<&'static str>,
    /// 波次窗口是否已关闭（关闭才可见）。
    sealed: bool,
    /// 退场时刻（µs）；0 = 尚未进入终态、常驻直到完成。
    expire_us: u64,
}

impl Row {
    /// 已归账的**入队帧**数（丢弃不计：丢弃不在 captured 内，且按压即终态）。
    fn done(&self) -> u32 {
        self.saved + self.fallback + self.rejected
    }
    /// 波次是否终态：有入队帧 → 全部异步归账；纯丢弃波次（captured=0）→ 即终态。
    fn is_final(&self) -> bool {
        if self.captured > 0 {
            self.done() >= self.captured
        } else {
            self.discarded > 0
        }
    }
    /// 是否含负面结果（保底 / 失败 / 丢弃）→ 决定长停留 4.0s。
    fn has_bad(&self) -> bool {
        self.fallback + self.rejected + self.discarded > 0
    }
}

static GLOW: Mutex<Option<GlowState>> = Mutex::new(None);
static ROWS: Mutex<Vec<Row>> = Mutex::new(Vec::new());

/// wndproc：内容全走 UpdateLayeredWindow；承担选择性命中（整窗 HTTRANSPARENT 穿透，
/// 仅命中右上角 Toast 队列矩形时 HTCLIENT → 点击强制退出连拍）+ 退场定时器。
unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_NCHITTEST {
        // lparam = 屏幕绝对坐标（有符号 16 位 x 低 / y 高）。
        let x = (l.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((l.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        if hit_any(x, y) {
            return LRESULT(HTCLIENT as isize);
        }
        return LRESULT(HTTRANSPARENT as isize);
    }
    if m == WM_TIMER && w.0 == TIMER_ID {
        on_timer();
        return LRESULT(0);
    }
    if m == WM_LBUTTONDOWN {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() && hit_any(pt.x, pt.y) {
            // 强制退出：静默后续反馈（已入队仍落盘不丢拍）+ 立即清空并隐藏本窗
            // （归属线程 repaint 见空 → SW_HIDE 并撤销定时器）。
            crate::core::burst::force_dormant_now();
            *GLOW.lock().unwrap() = None;
            *ROWS.lock().unwrap() = Vec::new();
            *HIT.lock().unwrap() = Vec::new();
            repaint();
        }
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

/// 点 (x,y)（屏幕绝对坐标）是否落在任一 Toast 命中矩形内。
fn hit_any(x: i32, y: i32) -> bool {
    HIT.lock().unwrap().iter().any(|&(ax, ay, aw, ah)| x >= ax && x < ax + aw && y >= ay && y < ay + ah)
}

fn register() {
    REG.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

fn now_us() -> u64 {
    crate::core::capture::monotonic_micros()
}

/// 入队绿闪 + 记一笔到当前波次（hotkey 消息线程调用，微秒级——仅置状态 + 归属线程 repaint）。
pub fn note_press(batch_id: u64, screen: Rect) {
    set_glow(Glow::Green, screen);
    {
        let mut rows = ROWS.lock().unwrap();
        let _ = seal_ready(&mut rows, now_us());
        if let Some(r) = rows.iter_mut().find(|r| r.batch_id == batch_id) {
            r.captured += 1;
        } else {
            rows.push(Row {
                batch_id,
                screen,
                captured: 1,
                saved: 0,
                fallback: 0,
                rejected: 0,
                reject_reason: None,
                discarded: 0,
                discard_reason: None,
                sealed: false,
                expire_us: 0,
            });
        }
        enforce_capacity(&mut rows);
    }
    // 不在此同步整桌面重绘（那会把热键消息线程塞满、拖慢后续按压）：只请求，
    // 由归属线程在下一次消息泵合并重绘（PAINT_PENDING 去重，晚一个泵周期不可感）。
    request_repaint();
}

/// 池满 / 未就绪 / 盘满红闪（单飞行者覆盖旧色；同步快门）——保留即时边缘反馈。
pub fn flash_rejected(screen: Rect) {
    set_glow(Glow::Red, screen);
    request_repaint();
}

/// **入队前被拒**的按压 → 计入该波次的持久 Toast「丢弃 N（原因）」，根治 v3.0 语义留白：
/// 池满/未就绪/盘满帧此前只闪 150ms 红边、不进 Toast，令丢帧在持久提示里隐形。
/// 只管行记账，**不置边缘光晕**（红闪由调用方并行调 `flash_rejected` 负责，职责正交）。
/// hotkey 消息线程调用（按压分支）：改 ROWS 后经归属线程 repaint。
pub fn note_discarded(batch_id: u64, screen: Rect, reason: &'static str) {
    {
        let mut rows = ROWS.lock().unwrap();
        let _ = seal_ready(&mut rows, now_us());
        if let Some(r) = rows.iter_mut().find(|r| r.batch_id == batch_id) {
            r.discarded += 1;
            // 同波次首个丢弃原因胜出（典型同因，如整段池满）。
            if r.discard_reason.is_none() {
                r.discard_reason = Some(reason);
            }
            // 丢弃即终态（不经 worker 异步），当场尝试起退场计时。
            maybe_expirify(r, now_us());
        } else {
            rows.push(Row {
                batch_id,
                screen,
                captured: 0,
                saved: 0,
                fallback: 0,
                rejected: 0,
                reject_reason: None,
                discarded: 1,
                discard_reason: Some(reason),
                sealed: false,
                expire_us: 0,
            });
        }
        enforce_capacity(&mut rows);
    }
    request_repaint();
}

fn set_glow(color: Glow, screen: Rect) {
    let mut g = GLOW.lock().unwrap();
    *g = Some(GlowState { color, screen, until_us: now_us() + GLOW_HOLD_US });
    // set_glow 不自行 repaint（避免与调用侧重复重绘）；由归属线程调用方统一 repaint。
}

/// 单帧处理完成 → 就地改写所属波次那条（worker 线程经 sink 调用）。
pub fn reconcile(batch_id: u64, kind: OutcomeKind, screen: Rect, reason: Option<&'static str>) {
    {
        let mut rows = ROWS.lock().unwrap();
        let now = now_us();
        let _ = seal_ready(&mut rows, now);
        if let Some(r) = rows.iter_mut().find(|r| r.batch_id == batch_id) {
            match kind {
                OutcomeKind::Saved => r.saved += 1,
                OutcomeKind::Fallback => r.fallback += 1,
                OutcomeKind::Rejected => {
                    r.rejected += 1;
                    // Part A：同波次首个失败原因胜出（波次内典型同因，如整轮盘满）。
                    if r.reject_reason.is_none() {
                        r.reject_reason = reason;
                    }
                }
            }
            maybe_expirify(r, now);
        }
        // 波次行若已被容量驱逐/退场清除（find 落空）→ 该结果无对应可见条，静默忽略。
        enforce_capacity(&mut rows);
        let _ = screen; // 行创建时已锚定 screen，改写不再改坐标。
    }
    request_repaint();
}

/// 到期推进（worker 空闲 tick 调用）：关闭已到点的波次 + 清除已过退场期的条 + 请求重绘。
pub fn tick() -> bool {
    if advance(now_us()) {
        request_repaint();
        true
    } else {
        false
    }
}

/// 会话休眠收口：**只收边缘光晕，保留 Toast 队列**（v3.0 动态停留优先）。
///
/// 旧实现对 Dormant 直接清空 ROWS：若最后一帧编码完成时距最后一次按压已 ≥5s（积压/慢机），
/// 会话判定休眠的瞬间会把刚变「已存」的 Toast 一并抹掉，表现为「已保存提示没有、跟着界面
/// 一起消失」。现改为：光晕清零，Toast 交由自带的 `WM_TIMER` 走满停留后自然退场。
pub fn session_dormant() {
    *GLOW.lock().unwrap() = None;
    let now = now_us();
    {
        let mut rows = ROWS.lock().unwrap();
        let _ = seal_ready(&mut rows, now);
        for r in rows.iter_mut() {
            // 防御：会话已空仍有未结账帧（通道异常）→ 计为失败，避免永不退场、定时器空转。
            if !r.is_final() {
                r.rejected += r.captured.saturating_sub(r.done());
            }
            maybe_expirify(r, now);
        }
        enforce_capacity(&mut rows);
    }
    request_repaint();
}

/// 状态推进（清到期光晕 + 关闭已到点波次 + 清已退场条 + 容量裁剪），返回是否有变化。
fn advance(now: u64) -> bool {
    let mut changed = false;
    {
        let mut g = GLOW.lock().unwrap();
        if g.as_ref().is_some_and(|g| g.until_us <= now) {
            *g = None;
            changed = true;
        }
    }
    {
        let mut rows = ROWS.lock().unwrap();
        let before = rows.len();
        if seal_ready(&mut rows, now) {
            changed = true;
        }
        rows.retain(|r| r.expire_us == 0 || r.expire_us > now);
        enforce_capacity(&mut rows);
        if rows.len() != before {
            changed = true;
        }
    }
    changed
}

/// 归属线程退场定时器：worker 在 Dormant 后不再 tick，由本定时器续命走满停留再收口。
fn on_timer() {
    if advance(now_us()) {
        repaint();
    }
}

/// 把窗口已关闭（`now ≥ (batch_id+1)*BATCH`）的波次转正为可见条；转正即终态则起退场计时。
/// 返回是否有条被转正（转正改变可见性，需触发重绘）。
fn seal_ready(rows: &mut [Row], now: u64) -> bool {
    let mut flipped = false;
    for r in rows.iter_mut() {
        if !r.sealed && now >= (r.batch_id + 1) * BURST_BATCH_US {
            r.sealed = true;
            maybe_expirify(r, now);
            flipped = true;
        }
    }
    flipped
}

/// 已可见且全部帧已归账 → 起动态停留（纯成功 2.5s / 含橙红 4.0s）。
fn maybe_expirify(r: &mut Row, now: u64) {
    if r.sealed && r.expire_us == 0 && r.is_final() {
        let dwell = if r.has_bad() { DWELL_BAD_US } else { DWELL_OK_US };
        r.expire_us = now + dwell;
    }
}

/// 可见（sealed）条数超上限 → 瞬间移除最旧（batch_id 最小）的 sealed 条，直到 ≤MAX_VISIBLE。
fn enforce_capacity(rows: &mut Vec<Row>) {
    loop {
        let sealed: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| r.sealed).map(|(i, _)| i).collect();
        if sealed.len() <= MAX_VISIBLE {
            break;
        }
        // sealed 已随插入序（波次递增），取首个 = 最旧。
        let oldest = sealed[0];
        rows.remove(oldest);
    }
}

/// 请求归属线程（hotkey 消息线程）重绘——worker 线程调用，PostMessage 非阻塞。
/// burst_win 窗归消息线程所有，窗口 API 必须只在归属线程串行执行；worker 只改
/// GLOW/ROWS 状态锁后经此投递，杜绝跨线程 SetWindowPos/ShowWindow 与 DRAW 互锁死锁。
fn request_repaint() {
    // 合并：已有一次未处理的重绘请求 → 直接返回，避免连拍高频事件（按压/每帧完成）
    // 把 WM_BURST_PAINT 堆满消息队列。归属线程处理时在 repaint 入口清位，处理期间的
    // 新请求会再投一次（至多多画一帧，绝不丢最终态）。
    if PAINT_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::hotkey_win::request_burst_repaint();
}

/// 依当前 GLOW/ROWS 状态全量重绘分层窗。
/// **仅归属线程（hotkey 消息线程）调用**：所有窗口 API（CreateWindow/SetWindowPos/
/// ShowWindow/UpdateLayeredWindow）在此串行，杜绝 worker 跨线程操作窗口导致死锁。
pub(crate) fn repaint() {
    let _guard = DRAW.lock().unwrap();
    // 清除合并位：本帧开始后到达的请求会再投递一次，保证最终态不丢。
    PAINT_PENDING.store(false, Ordering::Release);
    let now = now_us();
    let glow = GLOW.lock().unwrap().as_ref().filter(|g| g.until_us > now).cloned();
    // 可见条：sealed 且未到退场期，按波次升序（旧在上、新在下）。
    let visible: Vec<Row> = {
        let mut v: Vec<Row> = ROWS
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.sealed && (r.expire_us == 0 || r.expire_us > now))
            .cloned()
            .collect();
        v.sort_by_key(|r| r.batch_id);
        v
    };
    unsafe {
        // 无活动元素 → 隐藏常驻窗并撤销退场定时器（收口/到期清除统一走此处，归属线程执行）。
        if glow.is_none() && visible.is_empty() {
            *HIT.lock().unwrap() = Vec::new();
            let hw = BURST_HWND.load(Ordering::SeqCst);
            if hw != 0 {
                let h = HWND(hw as *mut _);
                let _ = KillTimer(Some(h), TIMER_ID);
                let _ = ShowWindow(h, SW_HIDE);
            }
            return;
        }
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            crate::nlog_warn!("[burst-win] 虚拟桌面尺寸无效（{vw}x{vh}），跳过绘制");
            return;
        }
        let hw = match ensure_window(vx, vy, vw, vh) {
            Some(h) => h,
            None => return,
        };
        // 度量以「行所属焦点屏的最高屏高」为基准（无行时取光晕屏高，再退回虚拟桌面高）。
        let screen_h = visible
            .iter()
            .map(|r| r.screen.height)
            .max()
            .or_else(|| glow.as_ref().map(|g| g.screen.height))
            .unwrap_or(vh);
        let metrics = Metrics::for_screen(screen_h);
        paint(hw, vw, vh, vx, vy, glow.as_ref(), &visible, &metrics);
        let h = HWND(hw as *mut _);
        let _ = ShowWindow(h, SW_SHOWNA);
        // 保活退场定时器：每次上屏都重置一次，保证停留走满后 on_timer 收口。
        let _ = SetTimer(Some(h), TIMER_ID, TIMER_MS, None);
    }
}

/// 懒建常驻窗（虚拟桌面全屏铺），返回 hwnd isize。
unsafe fn ensure_window(vx: i32, vy: i32, vw: i32, vh: i32) -> Option<isize> {
    register();
    let mut hw = BURST_HWND.load(Ordering::SeqCst);
    if hw == 0 {
        let created = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS_NAME,
            windows::core::w!(""),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            None,
            None,
        );
        let created = match created {
            Ok(v) => v,
            Err(_) => {
                crate::nlog_err!("[burst-win] 反馈窗创建失败");
                return None;
            }
        };
        hw = created.0 as isize;
        BURST_HWND.store(hw, Ordering::SeqCst);
        // 唯一创建处登记防自拍（对齐现有纪律）
        crate::window_manager::exclude_from_capture(hw);
        crate::nlog!("[burst-win] 反馈原生窗创建（ULW_ALPHA 逐像素透明·常驻复用）");
    }
    let h = HWND(hw as *mut _);
    let _ = SetWindowPos(h, Some(HWND_TOPMOST), vx, vy, vw, vh, SWP_NOACTIVATE);
    Some(hw)
}

/// 构建 vw×vh DIB（直通色绘制：透明底 → 光晕带 → 各 Toast 行底板/圆点 → 掩膜文字）
/// → 收尾一次全桌面预乘 → ULW 上屏（AC_SRC_ALPHA 要求预乘，故统一在末尾乘 alpha）。
#[allow(clippy::too_many_arguments)] // 上屏绘制透传（hw/vw/vh/vx/vy + 光晕 + 行 + 度量）
unsafe fn paint(
    hw: isize,
    vw: i32,
    vh: i32,
    vx: i32,
    vy: i32,
    glow: Option<&GlowState>,
    rows: &[Row],
    metrics: &Metrics,
) {
    let dc_mem = CreateCompatibleDC(None);
    let bmi = windows::Win32::Graphics::Gdi::BITMAPINFO {
        bmiHeader: windows::Win32::Graphics::Gdi::BITMAPINFOHEADER {
            biSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32,
            biWidth: vw,
            biHeight: -vh, // 负 = top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [windows::Win32::Graphics::Gdi::RGBQUAD::default()],
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = match CreateDIBSection(Some(dc_mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(v) => v,
        Err(_) => {
            let _ = DeleteDC(dc_mem);
            crate::nlog_warn!("[burst-win] CreateDIBSection 失败");
            return;
        }
    };
    let old = SelectObject(dc_mem, HGDIOBJ(dib.0));
    let total = (vw as usize) * (vh as usize);
    if !bits.is_null() {
        let px = bits as *mut u32;
        // 全透明底（alpha=0，RGB=0）。
        std::slice::from_raw_parts_mut(px, total).fill(0);
        // 先备中文文字字体（选入 dc 供测量复用）；无行时跳过 GDI 段。
        let font = ensure_font(metrics.text_h);
        if !rows.is_empty() && font != 0 {
            SelectObject(dc_mem, HGDIOBJ(font as *mut core::ffi::c_void));
        }
        let mut hits: Vec<(i32, i32, i32, i32)> = Vec::new();
        // 逐行绘制（旧在上、新在下）——底板 + 圆点用直通色像素，文字用掩膜合成（alpha 正确）。
        for (idx, r) in rows.iter().enumerate() {
            draw_row(px, vw, vh, vx, vy, dc_mem, r, idx as i32, font, metrics, &mut hits);
        }
        // 光晕带（同步快门，独立于 Toast）。
        if let Some(g) = glow {
            let (gr, gg, gb) = g.color.rgb();
            let col = pack(gr, gg, gb, 230);
            let lx = g.screen.x - vx;
            let ly = g.screen.y - vy;
            draw_glow_band(px, vw, vh, lx, ly, g.screen.width, g.screen.height, col, metrics.glow_px);
        }
        *HIT.lock().unwrap() = hits;
        // 收尾：全桌面直通色 → 预乘（AC_SRC_ALPHA）。逐像素按各自 alpha 乘 RGB。
        for i in 0..total {
            let v = *px.add(i);
            let a = (v >> 24) & 0xFF;
            if a == 0 {
                *px.add(i) = 0;
                continue;
            }
            let r = (v >> 16) & 0xFF;
            let g = (v >> 8) & 0xFF;
            let b = v & 0xFF;
            *px.add(i) = (a << 24) | ((r * a / 255) << 16) | ((g * a / 255) << 8) | (b * a / 255);
        }
    }
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let src = POINT::default();
    let size = SIZE { cx: vw, cy: vh };
    let _ = UpdateLayeredWindow(
        HWND(hw as *mut _),
        None,
        None,
        Some(&size),
        Some(dc_mem),
        Some(&src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    SelectObject(dc_mem, old);
    let _ = DeleteObject(HGDIOBJ(dib.0));
    let _ = DeleteDC(dc_mem);
}

/// 懒建中文字体（`Microsoft YaHei UI` + `ANTIALIASED_QUALITY`——透传合成下避 ClearType 毛边）。
/// 高度随度量变化（分辨率/缩放切换）而重建。
unsafe fn ensure_font(height: i32) -> isize {
    let mut f = BURST_FONT.load(Ordering::SeqCst);
    if f != 0 && BURST_FONT_H.load(Ordering::SeqCst) == height as isize {
        return f;
    }
    if f != 0 {
        let _ = DeleteObject(HGDIOBJ(f as *mut core::ffi::c_void));
    }
    let hf = CreateFontW(
        height,
        0,
        0,
        0,
        400, // cweight i32 = FW_NORMAL
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        ANTIALIASED_QUALITY,
        0,
        windows::core::w!("Microsoft YaHei UI"),
    );
    f = hf.0 as isize;
    BURST_FONT.store(f, Ordering::SeqCst);
    BURST_FONT_H.store(height as isize, Ordering::SeqCst);
    f
}

/// COLORREF（0x00BBGGRR）。
fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

/// 单条 Toast 绘制：测文字宽定板宽 → 深色底板 → 圆点行 → 掩膜文字。坐标绝对转 DIB local；
/// 命中矩形（绝对）push 进 `hits`（供点击强制退出）。
#[allow(clippy::too_many_arguments)] // 行绘制透传（px/vw/vh/vx/vy + dc + 行 + 槽序 + 字体 + 度量 + 命中收集）
unsafe fn draw_row(
    px: *mut u32,
    vw: i32,
    vh: i32,
    vx: i32,
    vy: i32,
    dc_mem: windows::Win32::Graphics::Gdi::HDC,
    r: &Row,
    idx: i32,
    font: isize,
    m: &Metrics,
    hits: &mut Vec<(i32, i32, i32, i32)>,
) {
    let text = row_text(r);
    let utf: Vec<u16> = text.encode_utf16().collect();
    // 测文字尺寸（需字体已选入 dc_mem）。
    let mut tsz = SIZE { cx: 0, cy: 0 };
    if font != 0 && !utf.is_empty() {
        let _ = GetTextExtentPoint32W(dc_mem, &utf, &mut tsz);
    }
    // 圆点数（处理中=全绿占位；终态=绿/橙/红），截断到 DOT_MAX。
    let dots: Vec<Glow> = if r.is_final() {
        let mut d = Vec::new();
        for _ in 0..r.saved {
            if d.len() as u32 >= DOT_MAX {
                break;
            }
            d.push(Glow::Green);
        }
        for _ in 0..r.fallback {
            if d.len() as u32 >= DOT_MAX {
                break;
            }
            d.push(Glow::Orange);
        }
        for _ in 0..r.rejected {
            if d.len() as u32 >= DOT_MAX {
                break;
            }
            d.push(Glow::Red);
        }
        for _ in 0..r.discarded {
            if d.len() as u32 >= DOT_MAX {
                break;
            }
            d.push(Glow::Red);
        }
        d
    } else {
        vec![Glow::Green; (r.captured.min(DOT_MAX)) as usize]
    };
    let dot_span = if dots.is_empty() { 0 } else { dots.len() as i32 * m.dot_step - (m.dot_step - m.dot_d) };
    let txtw = if tsz.cx > 0 { tsz.cx } else { 0 };
    let gap = if dots.is_empty() || txtw == 0 { 0 } else { m.gap };
    let panel_w = (m.pad_x * 2 + dot_span + gap + txtw).max(m.text_h * 4);
    // 焦点屏【右上角】，行槽从上（旧）到下（新）堆叠；右对齐 → 绝对左上。
    let ax = r.screen.x + r.screen.width - m.margin - panel_w;
    let ay = r.screen.y + m.margin + idx * (m.row_h + m.vstack);
    let lx = ax - vx;
    let ly = ay - vy;
    hits.push((ax, ay, panel_w, m.row_h));
    // 深色底板（rgba(25,25,28,0.85)），直通色 alpha 217。
    let bg = pack(25, 25, 28, 217);
    fill_rect(px, vw, vh, lx, ly, panel_w, m.row_h, bg);
    // 圆点行（垂直居中）。
    let mut dx = lx + m.pad_x;
    let dcy = ly + m.row_h / 2;
    for d in &dots {
        let (gr, gg, gb) = d.rgb();
        fill_disc(px, vw, vh, dx + m.dot_d / 2, dcy, m.dot_d / 2, pack(gr, gg, gb, 255));
        dx += m.dot_step;
    }
    // 文字（掩膜覆盖率合成，垂直居中；起点按 dot_span 对齐，避免右溢）。
    if font != 0 && txtw > 0 {
        let tx = lx + m.pad_x + dot_span + gap;
        let ty = dcy - tsz.cy / 2;
        blit_text_masked(px, vw, vh, tx, ty, &utf, tsz.cx, tsz.cy.max(1), font, 236, 234, 229);
    }
}

/// 把 GDI 文字按「覆盖率掩膜」合成到直通色 DIB。
///
/// 背景：GDI 在 32bpp BI_RGB DIB 上直接 `TextOutW` 会把字形像素 alpha 写 0；本窗收尾要做
/// 全桌面预乘（RGB×A/255），于是字形整行被抹成透明/发暗（「字体颜色不对、文字看不见」）。
/// 做法：白字黑底渲染到独立掩膜 DIB → 取 R 通道作覆盖率 → 按覆盖率把指定色文字合成进
/// 目标像素，并把 alpha 抬向不透明，预乘后文字保持满亮度、边缘平滑。
#[allow(clippy::too_many_arguments)] // 掩膜合成透传（目标 px/宽高/坐标 + 文本/尺寸/字体 + 颜色）
unsafe fn blit_text_masked(
    px: *mut u32,
    vw: i32,
    vh: i32,
    tx: i32,
    ty: i32,
    utf: &[u16],
    tw: i32,
    th: i32,
    font: isize,
    tr: u8,
    tg: u8,
    tb: u8,
) {
    if tw <= 0 || th <= 0 || font == 0 {
        return;
    }
    let dc = CreateCompatibleDC(None);
    if dc.0.is_null() {
        return;
    }
    let bmi = windows::Win32::Graphics::Gdi::BITMAPINFO {
        bmiHeader: windows::Win32::Graphics::Gdi::BITMAPINFOHEADER {
            biSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32,
            biWidth: tw,
            biHeight: -th,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [windows::Win32::Graphics::Gdi::RGBQUAD::default()],
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(v) => v,
        Err(_) => {
            let _ = DeleteDC(dc);
            return;
        }
    };
    let old = SelectObject(dc, HGDIOBJ(dib.0));
    if !bits.is_null() {
        let mpx = bits as *mut u32;
        let total = (tw as usize) * (th as usize);
        // 黑底（覆盖率=0），透明笔（不刷背景色）。
        std::slice::from_raw_parts_mut(mpx, total).fill(0);
        SelectObject(dc, HGDIOBJ(font as *mut core::ffi::c_void));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, rgb(255, 255, 255));
        let _ = TextOutW(dc, 0, 0, utf);
        // 面板底板 alpha（此处文字必落在底板内；越界时 dst 可能为 0，na 自然回落）。
        let sa = 217u32;
        for my in 0..th {
            for mx in 0..tw {
                let cov = (*mpx.add((my as usize) * (tw as usize) + mx as usize) >> 16) & 0xFF;
                if cov == 0 {
                    continue;
                }
                let gx = tx + mx;
                let gy = ty + my;
                if gx < 0 || gy < 0 || gx >= vw || gy >= vh {
                    continue;
                }
                let idx = (gy as isize * vw as isize + gx as isize) as usize;
                let dst = *px.add(idx);
                let dr = (dst >> 16) & 0xFF;
                let dg = (dst >> 8) & 0xFF;
                let db = dst & 0xFF;
                // 覆盖率混合（直通色）并把 alpha 抬向不透明：预乘后文字保满亮度。
                let nr = (tr as u32 * cov + dr * (255 - cov)) / 255;
                let ng = (tg as u32 * cov + dg * (255 - cov)) / 255;
                let nb = (tb as u32 * cov + db * (255 - cov)) / 255;
                let na = sa + cov * (255 - sa) / 255;
                *px.add(idx) = pack(nr as u8, ng as u8, nb as u8, na as u8);
            }
        }
    }
    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(dib.0));
    let _ = DeleteDC(dc);
}

/// 单条文案（v3.0 §三-2 口径）。
fn row_text(r: &Row) -> String {
    if !r.is_final() {
        let mut s = format!("已捕获 {} 张 (处理中...)", r.captured);
        // 处理中波次也即时披露丢弃（丢弃为同步终态，不等异步归账）。
        if r.discarded > 0 {
            s.push_str(&format!("，{} 张丢弃（{}）", r.discarded, r.discard_reason.unwrap_or("未知")));
        }
        return s;
    }
    let mut parts: Vec<String> = Vec::new();
    if r.saved > 0 {
        parts.push(format!("{} 张已存", r.saved));
    }
    if r.fallback > 0 {
        parts.push(format!("{} 张保底 TIFF", r.fallback));
    }
    // 丢弃（入队前被拒）列在失败（入队后出错）之前，语义分层更清晰。
    if r.discarded > 0 {
        parts.push(format!("{} 张丢弃（{}）", r.discarded, r.discard_reason.unwrap_or("未知")));
    }
    if r.rejected > 0 {
        parts.push(format!("{} 张失败（{}）", r.rejected, r.reject_reason.unwrap_or("未知")));
    }
    if parts.is_empty() {
        format!("{} 张失败", r.captured)
    } else {
        parts.join("，")
    }
}

/// 安全写像素（越界静默丢弃——多屏并集局部坐标可能出窗）。
#[inline]
unsafe fn put(px: *mut u32, vw: i32, vh: i32, x: i32, y: i32, val: u32) {
    if x >= 0 && y >= 0 && x < vw && y < vh {
        *px.add((y as isize * vw as isize + x as isize) as usize) = val;
    }
}

/// 焦点屏矩形四边各 `thickness` 宽带（local 坐标）。
#[allow(clippy::too_many_arguments)] // 像素带绘制透传（px/vw/vh + 矩形 + 色 + 带宽）
unsafe fn draw_glow_band(
    px: *mut u32,
    vw: i32,
    vh: i32,
    lx: i32,
    ly: i32,
    lw: i32,
    lh: i32,
    col: u32,
    thickness: i32,
) {
    let (x0, y0) = (lx, ly);
    let (x1, y1) = (lx + lw, ly + lh);
    for y in y0..y1 {
        for t in 0..thickness {
            put(px, vw, vh, x0 + t, y, col); // 左边
            put(px, vw, vh, x1 - 1 - t, y, col); // 右边
        }
    }
    for x in x0..x1 {
        for t in 0..thickness {
            put(px, vw, vh, x, y0 + t, col); // 上边
            put(px, vw, vh, x, y1 - 1 - t, col); // 下边
        }
    }
}

/// 实心矩形填充（local 坐标，越界由 `put` 静默丢弃）。
#[allow(clippy::too_many_arguments)] // 像素填充透传（px/vw/vh + 矩形 + 色）
unsafe fn fill_rect(px: *mut u32, vw: i32, vh: i32, x0: i32, y0: i32, w: i32, h: i32, val: u32) {
    for y in y0..(y0 + h) {
        for x in x0..(x0 + w) {
            put(px, vw, vh, x, y, val);
        }
    }
}

/// 实心圆点（局部坐标，以 (cx,cy) 为心、rad 为半径；越界由 `put` 静默丢弃）。
#[allow(clippy::too_many_arguments)] // 像素填充透传（px/vw/vh + 圆心半径 + 色）
unsafe fn fill_disc(px: *mut u32, vw: i32, vh: i32, cx: i32, cy: i32, rad: i32, val: u32) {
    let r2 = rad * rad;
    for dy in -rad..=rad {
        for dx in -rad..=rad {
            if dx * dx + dy * dy <= r2 {
                put(px, vw, vh, cx + dx, cy + dy, val);
            }
        }
    }
}
