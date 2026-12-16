//! 焦点记录（阶段 B 起接入三层兜底恢复）。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// 当前前台（焦点）窗口；桌面或失败时返回 None。
/// 热键回调须在 show 任何窗口之前调用并保存结果。
pub fn current_foreground() -> Option<HWND> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        None
    } else {
        Some(hwnd)
    }
}
