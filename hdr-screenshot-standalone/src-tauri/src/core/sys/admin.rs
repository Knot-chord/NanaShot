//! 进程提权状态查询：设置页「管理员权限」行状态显示用（已提升 → 提示已处于
//! 该状态并禁用提权按钮；未提升 → 保留「以管理员身份重新启动」）。

use windows::Win32::UI::Shell::IsUserAnAdmin;

/// 当前进程是否以管理员权限运行：IsUserAnAdmin 查进程令牌是否含 Administrators
/// 组——UAC 未提升的过滤令牌中该组为 deny-only（返回 false = 未提权），提升后
/// 返回 true。查询失败（异常环境）降级 false：用户仍可手动点提权按钮，无功能损失。
pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}
