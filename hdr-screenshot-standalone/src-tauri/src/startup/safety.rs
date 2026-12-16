//! 安全退出模型（2026-11-29）——**两层：正常退出 + 用户强退**。
//!
//! | 层 | 触发 | 动作 | 依赖 |
//! |---|---|---|---|
//! | L1 正常退出 | `Esc` | 普通收口（关本次截图会话，软件继续常驻） | 页面存活时归页面；页面死时本模块补一次**同语义**收口 |
//! | L2 用户强退 | `Ctrl+Alt+Esc` | 隐藏窗口 + `ExitProcess`（整个软件退出） | **双通道**：WM_HOTKEY + Raw Input（热键被抢注/消息丢失仍可用） |
//!
//! 明确不做的事（2026-11-29 用户裁定）：
//! - **不做自动终止看门狗**。曾实现「主线程卡死 + overlay 可见 → 先隐藏、2s 后仍可见
//!   则 TerminateProcess 自救」，但那是应用用启发式替用户丢弃未保存工作——保护机制
//!   不应比功能本身更主动。卡死场景交给用户：`Ctrl+Alt+Esc`（L2）或任务管理器。
//! - 不做进程外守护进程/服务（另一个量级，超出工具边界）。
//!
//! 设计不变量：
//! 1. L2 不经过 tauri 主线程——主线程可能正是坏的那一个。
//! 2. L1 只关会话；只有用户按 L2 才会让整个软件退出。
//! 3. 所有时间预算来自 `budget.rs`，本文件不出现裸数字。
/// L2：整个软件强制退出（两条触发通道共用）。不取锁、不经主线程、不跑析构——
/// 从任何线程调用都安全。
pub(crate) fn force_quit(channel: &str) -> ! {
    crate::nlog!(
        "[emergency] ★ 强制退出执行（通道={channel}）→ 隐藏窗口并终止整个进程（托盘/后台一起退出）"
    );
    crate::hotkey_win::emergency_unstick();
    // 给 DWM 一点时间让隐藏生效，再 ExitProcess。
    std::thread::sleep(super::budget::FORCE_QUIT_HIDE_WAIT);
    unsafe { windows::Win32::System::Threading::ExitProcess(0) }
}

/// L1：会话期 Esc 的原生兜底。Esc 的语义只有一种——普通收口。
/// 页面活着 → 返回 false（让页面处理取消选区/编辑）；页面不可用 → 本模块补一次
/// 同语义收口（**不强制隐藏**；「整软件退出」只属于 L2）。
pub(crate) fn on_escape_raw() -> bool {
    use crate::window_manager;
    if !window_manager::session_active() {
        return false;
    }
    let phase = super::page::phase();
    if phase == super::page::Phase::Ready {
        return false;
    }
    crate::nlog_warn!(
        "[esc] 页面不可用（phase={phase:?}）→ 原生兜底执行普通收口（软件继续常驻；整软件退出用 Ctrl+Alt+Esc）"
    );
    if let Some(app) = crate::hotkey_win::app_handle() {
        let a = app.clone();
        let _ = a.clone().run_on_main_thread(move || {
            crate::window_manager::dismiss_session_windows(&a);
        });
    }
    true
}
