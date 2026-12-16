//! 页面通道（车道 B）：**纯事件驱动，没有任何计时器**（2026-11-29 重写）。
//!
//! 设计（用户裁定「不要死时间」）：启动里不再有「等 N 秒 -> 重发 / 判死」。
//! 事件只有四个来源，全部由 WebView2/JS 主动送来：
//!   - `NavigationStarting`      → ack 留痕
//!   - `NavigationCompleted`     → Loaded（成功）/ Failed（失败，含错误信息）
//!   - `overlay_page_ready`      → Ready（前端握手）
//!   - `page_crashed`            → Failed（前端崩溃）
//!
//! 消失的三种「死时间」及替代：
//!   1. ack 看门狗（300ms/2s 等）——删除。发起丢失不再需要被“发现”：
//!      每次会话开始都调用 `ensure_for_session`，页面未就绪就重新导航。
//!   2. load 看门狗（10s/30s）——删除。加载失败由 `NavigationCompleted(ok=false)`
//!      事件报告；加载挂死由下一次 `ensure_for_session`（用户动作触发）重开。
//!   3. 心跳陈旧判定（10s）——删除。Esc 兜底只看页面状态（`phase != Ready`），
//!      不再需要“页面还活着吗”的定时探测；渲染进程真崩溃时由 `page_crashed`
//!      事件（前端 onerror）或用户的 Ctrl+Alt+Esc 处理。
//!
//! 车道 A（抓帧/呈现）不依赖本通道任何状态——本文件只决定“UI 什么时候能出现”。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use tauri::{AppHandle, Manager};

/// 页面状态机（纯逻辑，单测覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// 还没发起导航
    Cold,
    /// 已发起导航，等 NavigationCompleted / 握手
    Navigating,
    /// 导航完成，等前端 `overlay_page_ready` 握手
    Loaded,
    /// 握手完成：UI 可用
    Ready,
    /// 导航失败 / 前端崩溃：下一次会话或启动补丁会重新发起
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailReason {
    NavError(String),
    JsCrash(String),
}

#[derive(Debug, Clone)]
pub struct Machine {
    pub phase: Phase,
    pub fail: Option<FailReason>,
    /// 握手先于 NavigationCompleted 到达时**锁存**：事件不能丢。
    /// 实测（2026-12-06 22:32）：页面执行快，握手指令先到，旧的实现直接忽略，
    /// 之后 NavigationCompleted 把状态推到 Loaded 就再没人能把它推到 Ready，
    /// 整场会话 UI 不可用，收口时才复位重导航——这是状态机漏事件，不是时序运气。
    pub handshake_seen: bool,
}

impl Machine {
    pub fn new() -> Self {
        Self {
            phase: Phase::Cold,
            fail: None,
            handshake_seen: false,
        }
    }

    /// 发起（重新）导航：任何状态都允许（Ready 除外由调用方拦）。
    pub fn begin(&mut self) {
        self.phase = Phase::Navigating;
        self.fail = None;
        self.handshake_seen = false;
    }

    /// `NavigationCompleted`。成功允许从 Failed 恢复（迟到的导航真的加载成功）。
    pub fn completed(&mut self, ok: bool, err: Option<String>) {
        if ok {
            if matches!(self.phase, Phase::Navigating | Phase::Cold | Phase::Failed) {
                // 握手已先到（锁存）→ 加载完成即 Ready，不丢事件
                self.phase = if self.handshake_seen {
                    self.handshake_seen = false;
                    Phase::Ready
                } else {
                    Phase::Loaded
                };
                self.fail = None;
            }
            return;
        }
        if matches!(self.phase, Phase::Navigating | Phase::Cold) {
            self.fail = Some(FailReason::NavError(err.unwrap_or_default()));
            self.phase = Phase::Failed;
        }
    }

    /// 前端握手：Loaded 时立即 Ready；更早到达时**锁存**，等 NavigationCompleted
    /// 提升（事件不丢）。返回 true 表示本次已进入 Ready。
    pub fn handshake(&mut self) -> bool {
        match self.phase {
            Phase::Loaded => {
                self.phase = Phase::Ready;
                self.handshake_seen = false;
                true
            }
            Phase::Cold | Phase::Navigating => {
                self.handshake_seen = true;
                false
            }
            _ => false,
        }
    }

    /// 前端崩溃（onerror / unhandledrejection 上报）。
    pub fn crash(&mut self, detail: String) {
        self.fail = Some(FailReason::JsCrash(detail));
        self.phase = Phase::Failed;
    }
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

static MACHINE: Mutex<Option<Machine>> = Mutex::new(None);
/// 导航代次：只用于日志对账（不再有看门狗按代次取消）。
static GEN: AtomicU64 = AtomicU64::new(0);

fn with_machine<R>(f: impl FnOnce(&mut Machine) -> R) -> Option<R> {
    let mut g = MACHINE.lock().ok()?;
    let m = g.get_or_insert_with(Machine::new);
    Some(f(m))
}


pub fn phase() -> Phase {
    with_machine(|m| m.phase).unwrap_or(Phase::Cold)
}

/// 进入 Ready 的**唯一标记行**：不论经 handshake 还是 completed 锁存提升，
/// 都打同一行 `[page] ★ READY（来源）`——开发只需要认这一行，
/// 不必再区分 `handshake: Loaded → Ready` 与 `completed: Navigating → Ready`。
fn signal_ready(tag: &str) {
    crate::nlog_key!("[page] ★ READY（来源={tag}）");
    super::readiness::set_page(true);
}

fn log_transition(tag: &str, from: Phase, to: Phase, extra: &str) {
    if from == to {
        crate::nlog_key!("[page] {tag}: {from:?}（无变化）{extra}");
    } else {
        crate::nlog_key!("[page] {tag}: {from:?} → {to:?}{extra}");
    }
}

/// 带唯一参数的目标 URL（2026-11-29）：WebView2 对「当前错误页的同一 URL」会把
/// `navigate`/`reload` 当 no-op（实测 1–100ms 完成、仍停在错误页）。追加一个
/// 重试序号让每次补导航都是“新 URL”，强制重新发请求——确定、无计时器。
fn unique_url(app: &AppHandle) -> Option<tauri::Url> {
    let mut u = initial_url(app)?;
    // 只有 dev server 能吃 query 参数；tauri:// 自定义协议会把 `?x` 当路径
    // （实测 release 下 404、前端不启动）——release 用原 URL。
    if cfg!(debug_assertions) {
        let n = GEN.load(Ordering::SeqCst);
        u.query_pairs_mut().append_pair("nahida_retry", &n.to_string());
    }
    Some(u)
}

pub fn initial_url(app: &AppHandle) -> Option<tauri::Url> {
    let cfg = app.config();
    // 只有 dev 构建才走 devServer；release 的 dist 由 tauri 嵌进可执行文件，
    // 走自定义协议（Windows: http://tauri.localhost）。2026-11-29 修正：
    // 旧代码无条件读 dev_url，release 也会去连 127.0.0.1:1420。
    // 权威判据 = `custom-protocol` feature（tauri 2.11+ 的 dev 判定，见 Cargo.toml
    // 2026-10-21 实测记录）：未启用 = dev（走 devUrl），启用 = 生产（内嵌 dist）。
    if !cfg!(feature = "custom-protocol") {
        if let Some(u) = &cfg.build.dev_url {
            return Some(u.clone());
        }
    }
    tauri::Url::parse("http://tauri.localhost").ok()
}


/// 会话开始 / UI 需要出现时调用：页面未 Ready 就重新导航（**事件驱动，无死时间**）。
/// 用户动作本身就是“该再试一次”的信号——不需要看门狗替我们等。
pub fn ensure_for_session(app: &AppHandle, w: &tauri::WebviewWindow) -> bool {
    let p = phase();
    match p {
        Phase::Ready => false,
        // 页面“加载完成”但 UI 没握手（错误页/脚本没起来）：同 URL 再 navigate 会被
        // WebView2 当 no-op（实测 1ms 完成、仍停在错误页）——必须 reload 重试。
        Phase::Loaded | Phase::Failed => {
            // 错误页/脚本没起来：reload 与同 URL navigate 都会被当 no-op，
            // 用唯一参数强制重新请求。
            let Some(url) = unique_url(app) else {
                return false;
            };
            let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
            with_machine(|m| m.begin());
            crate::nlog_warn!(
                "[page] 页面未就绪（{p:?}）→ 用新 URL 强制重载 retry={gen}（事件驱动，无计时器）"
            );
            w.navigate(url).is_ok()
        }
        // 还没发起 / 发起后丢了（无 NavigationStarting）：再 navigate 一次。
        // 2026-12-01：必须用**唯一 URL**——实测「初始导航 pending（about:blank）」时，
        // 对同一 URL 的 navigate 会被 WebView2 当重复请求吞掉（07:47 事故：补导航
        // 无任何事件）。dev 下加 query 强制新请求；release 无 query 时退回普通导航。
        Phase::Cold | Phase::Navigating => {
            crate::nlog!("[page] 页面未就绪（{p:?}）→ 唯一 URL 补导航（事件驱动，无计时器）");
            kick(app, w)
        }
    }
}

/// 唯一 URL 补导航（2026-12-01）：Cold/Navigating 且无任何导航事件时使用。
/// 同一 URL 的 navigate 可能被 WebView2 吞掉（初始导航 pending），唯一 URL
/// 强制发起新请求。release 下 unique_url 无 query（自定义协议不吃），退回等价导航。
pub fn kick(app: &AppHandle, w: &tauri::WebviewWindow) -> bool {
    let Some(url) = unique_url(app) else {
        return false;
    };
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    with_machine(|m| m.begin());
    crate::nlog!("[page] 唯一 URL 补导航（gen={gen}）");
    w.navigate(url).is_ok()
}

/// 会话收口时调用（2026-11-29）：页面整场会话都没握手（错误页/被打断）→ 复位为
/// Cold，下一次会话从头导航。**纯事件驱动**：会话结束是确定性的事件，不需要计时器
/// 猜测“页面是不是坏了”。
pub fn reset_if_not_ready() {
    let p = phase();
    if p == Phase::Ready {
        return;
    }
    with_machine(|m| *m = Machine::new());
    super::readiness::set_page(false);
    crate::nlog_warn!("[page] 会话收口时页面未就绪（{p:?}）→ 复位，下次会话重新导航");
}

/// 托盘「重新加载界面」：用户显式动作触发的页面重载（2026-11-30 设计）。
/// 不再自动猜测重试——页面异常时由用户主动重建，比隐藏的重试链更可控。
/// 复位为 Cold（手动重载/测试用）：让 reload 的 NavigationStarting 被正常
/// 接受——否则 Ready 状态下导航事件被忽略，重载后的握手会被判“早到”而丢失。
pub fn reset() {
    with_machine(|m| *m = Machine::new());
}

pub fn reload_overlay(app: &AppHandle) {
    let Some(w) = app.get_webview_window("overlay") else {
        return;
    };
    crate::nlog_warn!("[page] 用户手动重新加载界面（托盘）");
    // 先复位：Ready → Cold，reload 的导航事件才能推进状态并最终重新握手。
    reset();
    if let Err(e) = w.reload() {
        crate::nlog_warn!("[page] reload 失败: {e} → 退回导航");
        if let Some(url) = unique_url(app) {
            let _ = w.navigate(url);
        }
    }
}

pub fn on_nav_starting() {
    // 窗口自加载（tauri.conf url=index.html）不经过补导航入口；这里把
    // 状态同步为 Navigating，避免 show 时误判 Cold 再发一次导航。
    let from = with_machine(|m| {
        let from = m.phase;
        if matches!(m.phase, Phase::Cold | Phase::Failed) {
            m.begin();
        }
        from
    })
    .unwrap_or(Phase::Cold);
    log_transition("NavigationStarting（ack）", from, phase(), "");
}

pub fn on_nav_completed(ok: bool, err: Option<String>) {
    let (from, to) = with_machine(|m| {
        let from = m.phase;
        m.completed(ok, err.clone());
        (from, m.phase)
    })
    .unwrap_or((Phase::Cold, Phase::Cold));
    log_transition(
        "completed",
        from,
        to,
        &format!(" ok={ok} err={:?}（gen={}）", err, GEN.load(Ordering::SeqCst)),
    );
    if to == Phase::Ready && from != Phase::Ready {
        signal_ready("completed-latch");
    }
}


pub fn on_js_crash(signature: Option<String>) {
    let detail = signature.unwrap_or_default();
    let (from, to) = with_machine(|m| {
        let from = m.phase;
        m.crash(detail.clone());
        (from, m.phase)
    })
    .unwrap_or((Phase::Cold, Phase::Cold));
    log_transition(
        "js crash",
        from,
        to,
        &format!(" sig={}", detail.chars().take(120).collect::<String>()),
    );
}

pub fn on_handshake(w: &tauri::WebviewWindow) {
    let (from, to) = with_machine(|m| {
        let from = m.phase;
        m.handshake();
        (from, m.phase)
    })
    .unwrap_or((Phase::Cold, Phase::Cold));
    if to == Phase::Ready {
        log_transition("handshake", from, to, "");
        signal_ready("handshake");
        flush_if_ready(w);
    } else {
        // 握手先于 NavigationCompleted 是**正常顺序**（页面 JS 在导航完成事件
        // 投递之前就执行了），状态机已锁存并会在 Loaded 时提升为 Ready——
        // 这是确定性处理路径，不是异常，故按 info 记录。
        crate::nlog!(
            "[page] handshake 先到（当前 {from:?}）→ 已登记，NavigationCompleted 时提升为 Ready"
        );
    }
}

/// Ready 时把挂起的 UI 载荷补发出去（幂等）。
pub fn flush_if_ready(w: &tauri::WebviewWindow) {
    if phase() != Phase::Ready {
        return;
    }
    crate::flush_pending_ui(w);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path_cold_to_ready() {
        let mut m = Machine::new();
        assert_eq!(m.phase, Phase::Cold);
        m.begin();
        assert_eq!(m.phase, Phase::Navigating);
        m.completed(true, None);
        assert_eq!(m.phase, Phase::Loaded);
        assert!(m.handshake());
        assert_eq!(m.phase, Phase::Ready);
    }

    #[test]
    fn handshake_early_is_latched_not_lost() {
        let mut m = Machine::new();
        m.begin();
        // 握手先于 NavigationCompleted 到达：不丢，锁存
        assert!(!m.handshake());
        assert_eq!(m.phase, Phase::Navigating);
        assert!(m.handshake_seen);
        // 导航完成 → 锁存的握手立刻把状态提升到 Ready
        m.completed(true, None);
        assert_eq!(m.phase, Phase::Ready);
        assert!(!m.handshake_seen);
    }

    #[test]
    fn new_navigation_clears_latched_handshake() {
        let mut m = Machine::new();
        m.begin();
        assert!(!m.handshake());
        m.begin(); // 重开导航：上一次的握手不再有效
        assert!(!m.handshake_seen);
        m.completed(true, None);
        assert_eq!(m.phase, Phase::Loaded);
    }

    #[test]
    fn nav_error_goes_failed() {
        let mut m = Machine::new();
        m.begin();
        m.completed(false, Some("ERR_CONNECTION_REFUSED".into()));
        assert_eq!(m.phase, Phase::Failed);
        assert_eq!(m.fail, Some(FailReason::NavError("ERR_CONNECTION_REFUSED".into())));
    }

    #[test]
    fn late_success_recovers_from_failed() {
        let mut m = Machine::new();
        m.begin();
        m.completed(false, Some("ERR".into()));
        assert_eq!(m.phase, Phase::Failed);
        m.completed(true, None);
        assert_eq!(m.phase, Phase::Loaded);
        assert!(m.handshake());
        assert_eq!(m.phase, Phase::Ready);
    }

    #[test]
    fn crash_goes_failed_and_session_retry_begins() {
        let mut m = Machine::new();
        m.begin();
        m.completed(true, None);
        m.handshake();
        m.crash("TypeError: x".into());
        assert_eq!(m.phase, Phase::Failed);
        m.begin(); // ensure_for_session：任何未 Ready 状态都重新发起
        assert_eq!(m.phase, Phase::Navigating);
        m.completed(true, None);
        assert!(m.handshake());
        assert_eq!(m.phase, Phase::Ready);
    }

    #[test]
    fn ready_stays_ready_until_crash() {
        let mut m = Machine::new();
        m.begin();
        m.completed(true, None);
        m.handshake();
        m.completed(true, None); // 迟到的重复完成不改变 Ready
        assert_eq!(m.phase, Phase::Ready);
    }
}
