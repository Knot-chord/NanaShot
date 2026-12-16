//! core 层：纯逻辑层，**零 Tauri 依赖**（纪律：不出现 `tauri::` 类型）。
//! 工具箱集成时抽共享核心库 = 机械搬运本目录。

pub mod burst;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod display;
pub mod edge_hint;
pub mod encode;
pub mod hdr;
pub mod mask;
pub mod save;
pub mod snapshot;
pub mod sys;
pub mod types;
