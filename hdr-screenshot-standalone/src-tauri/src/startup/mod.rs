//! 启动子系统（2026-11-29 方案 v1）：车道 B 页面状态机 + 统一预算。
//!
//! 车道 A（热键/抓帧/呈现）仍在 lib.rs 的会话链路里，它**不读本模块的任何状态**；
//! 车道 C（托盘/设置）在 setup 里延迟创建。三者的唯一交互是「UI 载荷槽」：
//! 页面进入 Ready 时调用 `crate::flush_pending_ui` 补发。

pub mod budget;
pub mod page;
pub mod readiness;
pub mod safety;
