//! 开机自启（v9.0 2.1）：Windows 计划任务实现——登录即触发（LogonTrigger，
//! S4U 免密码）+ 最高权限（RunLevel=Highest），执行路径 = 当前 exe 带
//! `--autostart` 参数（本应用无主窗，启动即托盘常驻 = 静默驻留）。
//!
//! 技术路线（查证结论）：windows crate 0.62 无 TaskScheduler COM 绑定
//! （taskschd.dll 接口从未被 windows-rs 收录，手写全套 vtable 风险高），
//! 改走微软官方 schtasks CLI——同一 TaskScheduler 服务的官方接口，语义等价：
//! `/SC ONLOGON` = LogonTrigger（登录触发，不带 /RP 即 S4U 免密码）、
//! `/RL HIGHEST` = Principal RunLevel 最高权限（登录时静默提升）。
//! 查询用 `/XML` 输出（语言无关），规避 schtasks 列名随系统语言本地化问题。

use std::os::windows::process::CommandExt;
use std::process::Command;

/// 子进程无控制台窗口（`schtasks`/`whoami` 是控制台程序，不设会闪黑框）。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 计划任务名（固定、全 ASCII，无 schtasks /TN 转义风险）
pub const AUTOSTART_TASK: &str = "NanaShotAutostart";
/// 任务触发时执行的参数（main.rs 识别为任务触发路径：完整应用启动）
pub const AUTOSTART_ARG: &str = "--autostart";

/// 当前用户 SID（`whoami /user` 末列）；失败回退 `用户域\用户名`（XML 接受）。
fn current_user_sid() -> String {
    let out = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Ok(o) = out {
        let text = stdout_to_string(&o.stdout);
        if let Some(sid) = text.split(',').next_back() {
            let sid = sid.trim().trim_matches('"').trim();
            if sid.starts_with("S-1-") {
                return sid.to_string();
            }
        }
    }
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    format!("{domain}\\{user}")
}

/// XML 文本转义（路径可能含 & < >）。
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// 开机自启任务 XML：登录触发（延迟 30s）+ **允许电池供电启动** + 无执行时限 +
/// 固定工作目录。schtasks 命令行无电池开关，只有 XML 能表达。
fn task_xml(command: &str, arguments: &str, workdir: &str, sid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>NanaShot · 登录自启（静默驻留托盘）</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <StartBoundary>2020-01-01T00:00:00</StartBoundary>
      <Delay>PT30S</Delay>
    </LogonTrigger>
  </Triggers>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        sid = xml_escape(sid),
        command = xml_escape(command),
        arguments = xml_escape(arguments),
        workdir = xml_escape(workdir),
    )
}

/// UTF-16LE + BOM 写 XML（schtasks 对 Unicode XML 最稳）。
fn write_utf16_xml(path: &std::path::Path, xml: &str) -> std::io::Result<()> {
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(path, bytes)
}
/// schtasks /XML 输出为 UTF-16LE（BOM FF FE），其它输出随系统代码页——
/// 统一转 UTF-8 后解析（语言无关判定 `<Enabled>` 标签的依赖）。
fn stdout_to_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// 从 schtasks /Query /XML 输出判 Enabled（`<Settings><Enabled>` 标签）。
/// 标签缺失/异常形态按启用处理：宁可误报启用——开关可再点一次纠正，
/// 误报禁用会让用户误以为已关。
fn xml_enabled(xml: &str) -> bool {
    let Some(pos) = xml.find("<Enabled>") else {
        return true;
    };
    let rest = &xml[pos + "<Enabled>".len()..];
    match rest.find("</Enabled>") {
        Some(end) => rest[..end].trim() != "false",
        None => true,
    }
}

/// 查询开机自启状态：任务不存在（或查询失败）→ None；存在 → Some(是否启用)。
/// 存在性 = schtasks /Query 退出码（0 = 存在）。
fn task_xml_text() -> Option<String> {
    let out = Command::new("schtasks")
        .args(["/Query", "/TN", AUTOSTART_TASK, "/XML"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(stdout_to_string(&out.stdout))
}

pub fn get() -> Option<bool> {
    Some(xml_enabled(&task_xml_text()?))
}

/// 2026-12-28：既有任务的登录延迟从 PT10S 迁移到 PT30S（只更新本 exe 自己
/// 对应的 release 任务；需提升权限）。登录后把启动窗口让给其他自启程序，
/// 降低 GPU/WebView2 同时初始化造成的卡顿或启动失败。
pub fn refresh_definition_if_needed() {
    if cfg!(debug_assertions) || !crate::core::sys::admin::is_elevated() {
        return;
    }
    let Some(xml) = task_xml_text() else { return };
    if !xml_enabled(&xml) || xml.contains("<Delay>PT30S</Delay>") {
        return;
    }
    let Ok((command, _, _)) = autostart_action() else { return };
    if !xml.to_lowercase().contains(&xml_escape(&command).to_lowercase()) {
        return;
    }
    match set(true) {
        Ok(()) => crate::nlog!("[autostart] 既有计划任务已迁移：登录延迟 PT30S"),
        Err(e) => crate::nlog_warn!("[autostart] 计划任务延迟迁移失败: {e}"),
    }
}

/// 自启动作按“设置自启时所在的构建”决定：
/// - debug：走开发启动链 `pnpm dev`（先起 Vite，再启动 debug exe）；
/// - release：直接启动内嵌前端的 release exe。
///
/// 不把 debug 设置偷偷改写成 release，保持构建身份一致。
fn autostart_action() -> Result<(String, String, String), String> {
    let exe = std::env::current_exe().map_err(|e| format!("取当前 exe 路径失败: {e}"))?;
    if cfg!(debug_assertions) {
        let project = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .filter(|p| p.join("package.json").is_file())
            .ok_or_else(|| "debug 自启找不到项目根，无法启动 pnpm dev".to_string())?;
        return Ok((
            "cmd.exe".to_string(),
            "/d /c pnpm dev".to_string(),
            project.to_string_lossy().into_owned(),
        ));
    }
    let workdir = exe
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok((
        exe.to_string_lossy().into_owned(),
        AUTOSTART_ARG.to_string(),
        workdir,
    ))
}

/// 创建/删除开机自启计划任务（需管理员权限——/RL HIGHEST 任务创建收权限门，
/// 普通权限由调用方走 elevate_run 提权后以子命令执行）。
/// 失败 Err(schtasks 诊断文本：退出码 + 输出，归因用)。
pub fn set(enabled: bool) -> Result<(), String> {
    let out = if enabled {
        let (command, arguments, workdir) = autostart_action()?;
        // 2026-12-01：改用完整任务 XML 创建——schtasks 命令行默认带
        // `DisallowStartIfOnBatteries/StopIfGoingOnBatteries=true`，笔记本电池
        // 供电时任务会被排队不启动（实测：任务 Queued，进程从未拉起）。XML
        // 同时固定工作目录、加登录延迟、去掉执行时限。
        let sid = current_user_sid();
        let xml = task_xml(&command, &arguments, &workdir, &sid);
        let path = std::env::temp_dir().join("nanashot-autostart-task.xml");
        write_utf16_xml(&path, &xml).map_err(|e| format!("写任务 XML 失败: {e}"))?;
        let r = Command::new("schtasks")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "/Create",
                "/TN",
                AUTOSTART_TASK,
                "/XML",
                &path.to_string_lossy(),
                "/F",
            ])
            .output();
        let _ = std::fs::remove_file(&path);
        r
    } else {
        // /F 静默删除；任务本不存在时退出码非 0，下方按幂等成功收口
        Command::new("schtasks")
            .args(["/Delete", "/TN", AUTOSTART_TASK, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    }
    .map_err(|e| format!("执行 schtasks 失败: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    // 删除时任务本不存在 = 已关闭（幂等成功）；其余按失败归因
    if !enabled && get().is_none() {
        return Ok(());
    }
    let detail = stdout_to_string(&out.stdout);
    let err = stdout_to_string(&out.stderr);
    Err(format!(
        "schtasks 退出码 {}：{} {}",
        out.status.code().unwrap_or(-1),
        detail.trim(),
        err.trim()
    ))
}

/// UAC 提权重启自身执行 `--autostart <sub>` 子命令（普通权限点击开关时调用）：
/// ShellExecuteW verb="runas" 弹系统 UAC 确认框，用户授权后以管理员身份起
/// 子进程（执行完 schtasks 即退出，GUI 不启动）；本进程继续运行等前端轮询。
/// 返回 Ok = 提权请求已受理；Err = 用户取消（SE_ERR_ACCESSDENIED）或启动失败。
pub fn elevate_run(sub: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe().map_err(|e| format!("取当前 exe 路径失败: {e}"))?;
    let exe_wide: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let params = format!("--autostart {sub}");
    let params_wide: Vec<u16> = params.encode_utf16().chain(Some(0)).collect();
    let ret = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_wide.as_ptr()),
            PCWSTR(params_wide.as_ptr()),
            None,
            SW_HIDE,
        )
    };
    // ShellExecuteW 返回 HINSTANCE 句柄：>32 = 成功（子进程已受理）；<=32 =
    // 错误码（5 = SE_ERR_ACCESSDENIED = 用户取消 UAC）。
    if ret.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!(
            "UAC 提权启动失败（ShellExecuteW 返回 {}，用户取消时为 5）",
            ret.0 as isize
        ))
    }
}
