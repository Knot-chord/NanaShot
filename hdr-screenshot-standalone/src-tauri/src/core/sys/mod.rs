//! 系统交互层：显示器枚举 / 焦点记录与恢复 / 窗口扩展 / 进程提权
//! 查询 / 开机自启计划任务。

pub mod admin;
pub mod autostart;
pub mod focus;
pub mod lock;
pub mod monitors;
pub mod occlusion;
pub mod threads;
pub mod winext;
