// Release 构建隐藏控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // v9.0 P3 开机自启子命令（--autostart）：无子命令 = 计划任务触发路径
    // （完整应用启动——本应用无主窗，启动即托盘常驻 = 静默驻留）；
    // enable/disable = UAC 提权子进程执行计划任务创建/删除，完成即退出
    // （GUI 不启动；发起方 set_autostart 命令在普通权限下经 ShellExecuteW
    // runas 重启自身至此路径，管理员直接执行时不经过本进程）。
    if std::env::args().nth(1).as_deref() == Some("--autostart") {
        let sub = std::env::args().nth(2);
        if sub.as_deref() == Some("enable") || sub.as_deref() == Some("disable") {
            let enabled = sub.as_deref() == Some("enable");
            let code = match nanashot_lib::core::sys::autostart::set(enabled) {
                Ok(()) => {
                    // logger 模块库内私有，bin 侧直接 stderr 留痕（子进程即退，
                    // 日志文件写入不保证刷盘）
                    eprintln!("[autostart] 提权子命令完成：{}", if enabled { "enable" } else { "disable" });
                    0
                }
                Err(e) => {
                    eprintln!("[autostart] 提权子命令失败: {e}");
                    1
                }
            };
            std::process::exit(code);
        }
        // 无子命令：任务触发路径 → 落到完整应用启动
    }
    nanashot_lib::run()
}
