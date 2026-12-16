//! 启动预算（唯一真源）——2026-11-29 启动方案 v1。
//!
//! 纪律（2026-11-29 用户裁定「不要死时间」）：本文件**只剩两个**与数据面相关的
//! 时间常量。页面通道（`page.rs`）已经没有任何计时器——它完全由 WebView2 事件与
//! 用户动作驱动（详见 page.rs 顶部注释）。
//!
//! 取值依据（本机实测，dev profile，双屏 2880×1800 HDR + 3840×2160）：
//! - 抓帧 p99 ≈ 268ms；3s = 11× 余量（只在抓帧 hang 时触发放弃会话）。
//! - 强制退出隐藏窗口后给 DWM 50ms 让可见性生效。

use std::time::Duration;

/// 抓帧看门狗：超过即放弃本次会话（幂等收口，不影响页面车道）。
pub const CAPTURE_ABANDON: Duration = Duration::from_secs(3);

/// 强制退出：隐藏窗口后等 DWM 生效再 ExitProcess（只影响可见性时序，不判死活）。
pub const FORCE_QUIT_HIDE_WAIT: Duration = Duration::from_millis(50);
