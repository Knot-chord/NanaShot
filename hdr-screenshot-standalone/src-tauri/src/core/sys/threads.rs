//! 线程调度工具（L5，2026-10-02）：spawn_blocking 池线程降优先级 RAII。
//!
//! T9 池线程被多类任务复用（保存/懒加载 PNG 等重活，与选区
//! 确认等交互任务共享同一批线程）：降级必须成对恢复，否则池线程被重活永久
//! 降级后，后续交互任务也被拖慢。与此相对，专用短命线程（prewarm/预览/映射
//! scope）只降不恢复即正确——它们用完即退出，无污染面。

/// 把当前线程降至 BELOW_NORMAL，guard drop 时恢复 NORMAL（RAII 成对）。
///
/// 用法：T9 重活闭包（`spawn_blocking`）开头 `let _prio = low_priority_guard();`
/// ——闭包内重活以低优先级运行（不与被截图前台应用/交互主线程抢 CPU），
/// 闭包结束（含 `?` 提前返回/panic unwind）自动恢复，池线程零污染。
/// 空闲 CPU 下低优先级线程照样全速（Windows 优先级调度语义），无性能代价。
pub fn low_priority_guard() -> impl Drop {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        THREAD_PRIORITY_NORMAL,
    };
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
            }
        }
    }
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    Guard
}
