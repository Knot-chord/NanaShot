//! Tauri 命令层：参数转换 + 错误映射，不含业务逻辑（全部经 core 公开函数）。
//!
//! 注意：`#[tauri::command]` 必须直接挂在 `commands::` 模块可见路径上
//! （`generate_handler!` 宏按路径生成内部符号，跨子模块 re-export 会找不到）。
//!
//! ★ 主线程纯净性不变量（2026-09-13 性能重构）：同步 `pub fn` 命令在**主线程**
//! （= WebView2 宿主 UI 线程）执行——任何阻塞/重活（跨进程窗口查询 EnumWindows/
//! DwmGetWindowAttribute、WGC 捕获等帧、PNG 编码、文件 I/O、显示器枚举）禁止同步
//! 跑主线程，否则消息泵停摆 → 画面冻结 / UI 动画错位 / 被系统「未响应」强杀。
//! 重命令一律 `async fn + tauri::async_runtime::spawn_blocking(*_impl)`：async 层
//! 先读 State 快照（guard 非 Send），纯数据 move 进闭包，业务抽到 `*_impl` 自由函数
//! （可测、边界清晰，复用 open_settings/save_capture 既有 C7 范式）。仅 channel
//! push / 状态读写的轻量命令可保留 sync。

use tauri::ipc::Response;
use tauri::{Emitter, Manager};
use windows::Win32::Foundation::HWND;

use crate::nlog;
use crate::core::sys::winext;
use crate::core::types::CaptureContext;
use crate::window_manager::WindowState;

/// 捕获模式广播载荷（set_capture_mode / 唤起时同步功能条选中态）。
#[derive(serde::Serialize, Clone)]
pub(crate) struct ModeChanged {
    pub mode: String,
}

/// 选区形状广播载荷（set_region_shape / 唤起时同步双端下拉）。
#[derive(serde::Serialize, Clone)]
pub(crate) struct ShapeChanged {
    pub shape: String,
}

/// 窗口模式确认的成品图结果（后端重抓裁剪）：窗口在 hover→点击之间移动时
/// 触发（未移动返回 None，前端走唤起快照毫秒级裁剪）；PNG 成品图（圆角透明）
/// 经 window_capture_take_png 二进制取回（两阶段：本命令返回几何 + 缓存 PNG，
/// 前端再 invoke 取二进制——与全屏 crop_region_png 同口径，免 base64/JSON/同步
/// 解码，2026-08-31 窗口确认「卡」的传输链路根治），x/y/w/h 为裁剪所用窗口帧
/// （并集物理像素）——前端按此更新选区。
#[derive(serde::Serialize, Clone)]
pub(crate) struct WindowCaptureGeom {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 打开设置窗口（按需创建，§5.2）：功能选择窗口的 ⚙️ 入口，不关闭功能选择窗口。
/// 返回 Result：窗口创建失败（含 WebView2 初始化异常）如实上报前端，不再静默。
/// 2026-09-02 r6：命令保留 async（不阻塞 IPC）；2026-09-03 改 spawn_blocking——
/// crate::open_settings 内部含 sleep 轮询（destroy 等 label 释放 / 等页面就绪），
/// 同步调用会占住 tokio worker 线程，连点风暴下 worker 全被占导致其他命令饿死。
#[tauri::command]
pub async fn open_settings(app: tauri::AppHandle) -> Result<(), String> {
    // 失败必须留痕（r9）：前端 invoke 的 Err 静默回 JS，日志是唯一归因线索
    tauri::async_runtime::spawn_blocking(move || match crate::open_settings(&app) {
        Ok(()) => Ok(()),
        Err(e) => {
            nlog!("[settings] open_settings 失败（前端路径）: {e}");
            Err(e)
        }
    })
    .await
    .map_err(|e| format!("设置窗打开任务异常: {e}"))?
}

/// 前端日志进文件（2026-09-02 r6 可观测性基建；2026-09 日志 v7 组 D Step 5
/// 分级桥接）：WebView2 console 在 release 无控制台场景不可见，前端关键链路
/// 经本命令落 nahida-*.log——复现后先看日志归因，不做玄学修复（经验铁律）。
/// v7 升级：签名改 (level, line)，error/warn 立即、info/debug 批量（前端
/// flog.ts 封装），按级别路由 nlog_err!/nlog_warn!/nlog!/nlog_debug!
/// （debug 默认滤除，NAHIDA_LOG=debug 放行）。轻量 sync 命令（主线程纯净性
/// 不变量：仅原子入队，无阻塞）。
#[tauri::command]
pub fn frontend_log(
    level: String,
    line: String,
    source: Option<String>,
    code: Option<String>,
) {
    let mut prefix = String::from("[front");
    if let Some(source) = source.filter(|s| !s.is_empty()) {
        prefix.push(':');
        prefix.push_str(&source);
    }
    prefix.push(']');
    if let Some(code) = code.filter(|s| !s.is_empty()) {
        prefix.push('[');
        prefix.push_str(&code);
        prefix.push(']');
    }
    let text = format!("{prefix} {line}");
    match level.as_str() {
        "error" => crate::nlog_err!("{text}"),
        "warn" => crate::nlog_warn!("{text}"),
        "debug" => crate::nlog_debug!("{text}"),
        _ => crate::nlog!("{text}"),
    }
}

/// 合并视图（日志分级保留 spec 改动5）：按行前缀时间戳归并指定日期的多个
/// 级别文件 → 恢复统一时间线文本（补足按级分文件的排查体验）。levels 空 =
/// 全部级别。date=`today`（2026-10-21 L3 UI）= 今天日期；超长截尾 64KB
/// （设置窗 textarea 展示用，完整内容请打开日志文件夹）。只读工具，
/// spawn_blocking（多文件读 I/O，主线程纯净性不变量）。
#[tauri::command]
pub async fn merge_logs(date: String, levels: Vec<u8>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let date = if date == "today" {
            crate::logger::today_str()
        } else {
            date
        };
        let merged = crate::logger::merge_logs(&date, &levels);
        const MAX_CHARS: usize = 64 * 1024;
        if merged.len() > MAX_CHARS {
            let cut = merged[merged.len() - MAX_CHARS..].to_string();
            format!("……（超长截尾，完整日志请打开文件夹）\n{cut}")
        } else {
            merged
        }
    })
    .await
    .map_err(|e| format!("日志合并任务线程异常: {e}"))
}

/// 清除日志（日志分级保留 spec 改动6）：scope=`all`（含 ERROR，前端二次确认）/
/// `debug`（仅 DEBUG）/ 其他（默认清 WARN+INFO+DEBUG，排除 ERROR 故障证据）。
/// 今天活动文件保留（write_loop 持有句柄）。返回删除文件数。spawn_blocking
/// （目录扫描 + 删除 I/O，主线程纯净性不变量）。
#[tauri::command]
pub async fn clear_logs(scope: String) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || crate::logger::clear_logs(&scope))
        .await
        .map_err(|e| format!("日志清除任务线程异常: {e}"))
}

/// 全局 Alt 按下查询（前端 done 态 Alt+滚轮图层循环手势兑底，2026-10-09；
/// S1 自 scroll/commands.rs 迁入，实现归 hotkey_win）：页面 keydown 依赖 overlay
/// 焦点——Alt 被系统吞（菜单激活）/WebView2 未转发 keydown 时页面直收不可靠；
/// 后端 Raw Input 直投跟踪 + GetAsyncKeyState 实时查询，全局可靠无状态。
/// 轻量 sync 命令（原子读 + 一次 GetAsyncKeyState，主线程纯净性不变量）。
#[tauri::command]
pub fn os_alt_down() -> bool {
    crate::hotkey_win::os_alt_down()
}

/// 关闭设置窗口（✕/Esc）：**hide 常驻复用**（下次打开 present 直接 show；
/// 不销毁，避免 destroy→快速重开的 label 竞态）。焦点回传见下方。
/// 关闭后焦点回传（2026-09-02 设置重写）：会话中打开设置 → 关闭时前台窗口是
/// 自家（overlay/settings）→ set_focus(overlay) 回会话；否则 dismiss_session_windows
/// （用户已切到别的窗口，符合失焦即退语义）。后端走一圈便于日志定位。
#[tauri::command]
pub async fn close_settings(app: tauri::AppHandle) -> Result<(), String> {
    crate::close_settings_window(&app);
    Ok(())
}

/// Esc 语义分层（决策4，2026-10-04）：设置窗 Esc → 全退（关设置 + 会话收口；
/// 用户裁定「Esc = 放弃当前状态全退」）；右上角 ✕ 仍走 close_settings
/// （仅关设置，会话中焦点回传 overlay 继续会话）。
#[tauri::command]
pub async fn exit_all(app: tauri::AppHandle) -> Result<(), String> {
    crate::close_settings_window(&app);
    crate::window_manager::dismiss_session_windows(&app);
    // 页面整场未握手 → 复位，下次会话重新导航（事件驱动，无计时器）。
    crate::startup::page::reset_if_not_ready();
    Ok(())
}

/// 设置窗可见性查询（overlay 失焦豁免查询式化，2026-09-02 设置重写）：
/// overlay onBlur → invoke 本命令 → 设置窗可见则不退出会话（设置窗抢焦点是
/// 合法失焦）。查询式替代时间戳豁免：WebView2 冷启动 >3s，旧 armBlurExempt
/// (3000) 覆盖不了——用户反馈「进入设置后会话自动退出」的根因。
/// 2026-09-03：打开中（open_settings 执行期，含首次创建冷启动）视为可见——
/// 设置窗尚未 show 时 overlay 失焦查询不得误判不可见 → 误退会话（用户反馈
/// 「开个设置，销毁截图界面」根因）。
#[tauri::command]
pub fn settings_visible(app: tauri::AppHandle) -> bool {
    if crate::settings_opening() {
        return true;
    }
    app.get_webview_window("settings")
        .map(|w| w.is_visible().unwrap_or(false))
        .unwrap_or(false)
}

/// 读当前设置（设置窗打开时加载 / overlay 保存后自动复制查询）。
#[tauri::command]
pub fn get_settings(app: tauri::AppHandle) -> crate::core::config::Settings {
    app.state::<crate::core::config::ConfigState>().read()
}

/// 当前环境是否有 HDR 屏（设置窗「输出页」HDR 相关项在纯 SDR 环境灰色禁用——
/// 文档第六部分口径：无 HDR 屏时色调映射/HDR 输出无意义，禁用防误导）。
#[tauri::command]
pub async fn get_hdr_status() -> bool {
    // 主线程纯净性：monitors::enumerate() 显示器枚举（重活），移入 spawn_blocking。
    tauri::async_runtime::spawn_blocking(|| {
        crate::core::sys::monitors::enumerate()
            .iter()
            .any(|m| m.hdr.is_hdr)
    })
    .await
    .unwrap_or(false)
}

/// 部分更新设置（改即生效无确定按钮）：合并 → 即时落盘 → 返回完整设置。
#[tauri::command]
pub async fn update_settings(
    app: tauri::AppHandle,
    patch: crate::core::config::SettingsPatch,
) -> Result<crate::core::config::Settings, String> {
    // 连拍/强制退出热键是否在本次 patch 中变更（需在 update 前捕获，patch 将被 move）。
    let burst_edited = patch.burst_hotkey.is_some();
    let emerg_edited = patch.emergency_hotkey.is_some();
    let cursor_edited = patch.capture_cursor.is_some();
    let settings = app.state::<crate::core::config::ConfigState>().update(patch)?;
    if cursor_edited {
        // D48：新会话按最新光标策略建流（旧会话仍由 capture_fast 的次帧生效切换兜底）。
        crate::core::capture::set_cursor_policy(settings.capture_cursor);
    }
    // 连拍热键换绑：重注册（防撞/解析失败在 apply 内部处理）。
    if burst_edited {
        if let Err(e) = crate::hotkey_win::apply_burst_hotkey(&settings.hotkey, &settings.burst_hotkey) {
            crate::nlog_warn!("[burst-win] 连拍热键换绑失败: {e}");
        }
    }
    // 强制退出热键换绑：重注册（裸 Esc 硬门/防撞/解析失败回退默认均在 apply 内部）。
    if emerg_edited {
        if let Err(e) = crate::hotkey_win::apply_emergency_hotkey(
            &settings.hotkey,
            &settings.burst_hotkey,
            &settings.emergency_hotkey,
        ) {
            crate::nlog_warn!("[emergency] 强制退出热键换绑失败: {e}");
        }
    }
    // Feature D（2026-10-27）：日志目录变更即时生效——覆盖 logger 的 logs_dir()，
    // 写线程下一批即 flush 旧句柄、在新目录重开（旧目录文件保留、不迁移）。
    {
        let ld = settings.log_dir.trim();
        crate::logger::set_log_dir_override(if ld.is_empty() {
            None
        } else {
            Some(std::path::PathBuf::from(ld))
        });
    }
    // Bug C（2026-10-26）：设置「改即生效」——落盘后广播 settings-changed，标记界面
    // （overlay）监听后按当前会话覆盖实时重映射刷新（映射方式/色调曲线改动立即可见，
    // 无需重开会话）。广播全窗：仅 overlay 注册监听，设置窗自身忽略无副作用。
    let _ = app.emit("settings-changed", ());
    Ok(settings)
}

/// overlay 提示条快捷加入白/黑名单（新方案 7.4 · 阶段3）：后端原子读-改-写
/// （前端 get+patch 两段式并发下会覆盖丢失），白黑互斥 + 已存在冲突拦截
/// （与设置页 addExe 同口径）。白名单条目 sub=None（细分留设置页配置，
/// 生效语义=白名单强制 HDR + 第二层自动判定）。exe 归一由 config update
/// 统一处理（exe_basename）。
#[tauri::command]
pub fn inv_add_exe(app: tauri::AppHandle, kind: String, exe: String) -> Result<(), String> {
    let key = exe.trim().to_lowercase();
    if key.is_empty() {
        return Err("应用名为空".into());
    }
    let cfg_state = app.state::<crate::core::config::ConfigState>();
    let cur = cfg_state.read();
    let (list_patch, action) = match kind.as_str() {
        "white" => {
            if cur.inv_whitelist.iter().any(|e| e.exe.to_lowercase() == key) {
                return Err(format!("{exe} 已在白名单"));
            }
            if cur.inv_blacklist.iter().any(|e| e.exe.to_lowercase() == key) {
                return Err(format!("{exe} 已在黑名单，不能同时加白名单"));
            }
            (
                crate::core::config::SettingsPatch {
                    inv_whitelist: Some(
                        cur.inv_whitelist
                            .iter()
                            .cloned()
                            .chain([crate::core::config::InvName {
                                exe: exe.clone(),
                                alias: None,
                            }])
                            .collect(),
                    ),
                    ..Default::default()
                },
                "白",
            )
        }
        "black" => {
            if cur.inv_blacklist.iter().any(|e| e.exe.to_lowercase() == key) {
                return Err(format!("{exe} 已在黑名单"));
            }
            if cur.inv_whitelist.iter().any(|e| e.exe.to_lowercase() == key) {
                return Err(format!("{exe} 已在白名单，不能同时加黑名单"));
            }
            (
                crate::core::config::SettingsPatch {
                    inv_blacklist: Some(
                        cur.inv_blacklist
                            .iter()
                            .cloned()
                            .chain([crate::core::config::InvName {
                                exe: exe.clone(),
                                alias: None,
                            }])
                            .collect(),
                    ),
                    ..Default::default()
                },
                "黑",
            )
        }
        _ => return Err(format!("名单类型非法：{kind}")),
    };
    drop(cur);
    cfg_state.update(list_patch)?;
    crate::nlog!("[inv] 提示条快捷加入{action}名单：{exe}");
    Ok(())
}

/// 修改全局热键（设置页快捷键录制完成时调用）：注销旧键 → 注册新键；
/// 失败回滚旧键 + 返回错误（前端提示冲突）。新键即时写入配置。
/// 录制开始已由 begin_hotkey_recording 注销旧键（防录制期间自触发）。
/// r10：注册/注销走 hotkey_win 自实现通道（RegisterHotKey + 隐藏消息窗）。
/// r-bridge（2026-10 批3）：注册/注销经 WM_HOTKEY_REG/UNREG 桥接到 hotkey-msg
/// 消息线程——RegisterHotKey 要求 hwnd 属调用线程，本命令跑主线程、消息窗属
/// 消息线程，跨线程注册实证失败 0x80070580（RegisterHotKey 线程亲和）。
#[tauri::command]
pub async fn set_hotkey(app: tauri::AppHandle, hotkey: String) -> Result<(), String> {
    // 退出录制态（成功 = 新键已注册 / 失败 = 旧键已回滚，均无需兜底恢复）
    *app.state::<WindowState>().hotkey_recording.lock().unwrap() = None;
    let cfg = app.state::<crate::core::config::ConfigState>();
    let old = cfg.read().hotkey;
    let hk = crate::hotkey_win::parse(&hotkey).ok_or_else(|| {
        format!("无法识别热键「{hotkey}」（需 Ctrl/Alt/Shift/Win 修饰 + 一个主键）")
    })?;
    let old_hk = crate::hotkey_win::parse(&old);
    // 裸键安全门（一刀切·2026-11-06）：热键须至少含一个修饰键，否则回滚旧键并拒
    // （防裸键系统级劫持正常输入）。旧键已被 begin_hotkey_recording 注销，须重注恢复。
    if !crate::hotkey_win::has_modifier(&hk) {
        if let Some(o) = old_hk {
            let _ = crate::hotkey_win::send_hotkey_register(o);
        }
        crate::nlog_warn!("[hotkey] ⚠ 主键 {hotkey} 拒绝：无修饰键（裸键会劫持系统输入）");
        return Err("热键需至少包含一个修饰键（Ctrl/Alt/Shift/Win），请换一组".to_string());
    }
    // 换键 = 注销旧键；同键（取消录制恢复）跳过注销（录制期已注销）
    if let Some(o) = old_hk {
        if o != hk {
            crate::hotkey_win::send_hotkey_unregister();
        }
    }
    match crate::hotkey_win::send_hotkey_register(hk) {
        Ok(()) => {
            cfg.update(crate::core::config::SettingsPatch {
                hotkey: Some(hotkey.clone()),
                ..Default::default()
            })?;
            crate::nlog!("[hotkey] 热键已改为 {hotkey}");
            // 主键变更后重判连拍键防撞（新主键可能与连拍键撞 → apply 内部拒绝 + WARN）。
            let burst = cfg.read().burst_hotkey;
            if let Err(e) = crate::hotkey_win::apply_burst_hotkey(&hotkey, &burst) {
                crate::nlog_warn!("[burst-win] 主键变更后重注册连拍键失败: {e}");
            }
            // 同口径重判强制退出键防撞（常驻键，永不注销，仅换绑期内短暂不可用）。
            let emerg = cfg.read().emergency_hotkey;
            if let Err(e) = crate::hotkey_win::apply_emergency_hotkey(&hotkey, &burst, &emerg) {
                crate::nlog_warn!("[emergency] 主键变更后重注册强制退出键失败: {e}");
            }
            Ok(())
        }
        Err(e) => {
            // 占用/失败升 WARN（2026-10-29）：旧实现只 nlog! 进 info，热键改绑
            // 失败在 warn 本无任何痕迹——用户实机回报“没提示”时无法日志取证。
            crate::nlog_warn!("[hotkey] ⚠ 主键 {hotkey} 注册失败（旧键 {old} 已回滚）: {e}");
            // 回滚旧键（新键注册失败 = 键被占用）
            if let Some(o) = old_hk {
                let _ = crate::hotkey_win::send_hotkey_register(o);
            }
            Err(format!("热键「{hotkey}」注册失败（可能被其他应用占用）: {e}"))
        }
    }
}

/// 进入快捷键录制：注销当前热键（防录制期间按下旧键自触发唤起会话——
/// 设置窗打开时热键仍在注册，用户按旧键会把会话唤起来），返回当前热键文本
/// （录制取消时 set_hotkey 恢复）。注销走 WM_HOTKEY_UNREG 消息线程桥
/// （RegisterHotKey 线程亲和，与 set_hotkey 同根因）。
#[tauri::command]
pub fn begin_hotkey_recording(app: tauri::AppHandle) -> String {
    let cfg = app.state::<crate::core::config::ConfigState>();
    let old = cfg.read().hotkey;
    if crate::hotkey_win::parse(&old).is_some() {
        crate::hotkey_win::send_hotkey_unregister();
    }
    // 记录录制态（旧键文本）：设置窗被失焦兜底关闭时后端恢复旧键（见
    // lib.rs close_settings_window——前端 JS 可能已死，后端兜底）
    *app.state::<WindowState>().hotkey_recording.lock().unwrap() = Some(old.clone());
    crate::nlog!("[hotkey] 进入录制（旧键 {old} 已注销）");
    old
}

/// 进入连拍热键录制（连拍全案 §4）：注销当前连拍键（防录制期按下连拍键
/// 触发连拍），返回当前连拍键文本（取消录制时 set_burst_hotkey 恢复）。
#[tauri::command]
pub fn begin_burst_recording(app: tauri::AppHandle) -> String {
    let cfg = app.state::<crate::core::config::ConfigState>();
    let old = cfg.read().burst_hotkey;
    if crate::hotkey_win::parse(&old).is_some() {
        let _ = crate::hotkey_win::send_burst_unregister();
    }
    // 录制态登记（与主键 hotkey_recording 同范式）：设置窗被直接关闭时后端据此
    // 重注连拍键（见 lib.rs close_settings_window）——旧实现无此兜底，录制中关窗
    // 会把连拍键停在注销态直到下次成功换绑。
    *app.state::<WindowState>().burst_recording.lock().unwrap() = Some(old.clone());
    crate::nlog!("[burst-win] 进入连拍键录制（旧键 {old} 已注销）");
    old
}

/// 修改连拍热键（设置页录制完成）：防撞校验（与主键相同拒绝）→ 注销旧连拍键
/// → 注册新键（失败回滚旧键）→ 持久化。与 set_hotkey 同范式，仅面向连拍键。
#[tauri::command]
pub async fn set_burst_hotkey(app: tauri::AppHandle, hotkey: String) -> Result<(), String> {
    // 退出录制态（成功/失败均已在本命令内处理新键或回滚旧键）
    *app.state::<WindowState>().burst_recording.lock().unwrap() = None;
    let cfg = app.state::<crate::core::config::ConfigState>();
    let (main, old_burst) = {
        let s = cfg.read();
        (s.hotkey.clone(), s.burst_hotkey.clone())
    };
    let bhk = crate::hotkey_win::parse(&hotkey).ok_or_else(|| {
        format!("无法识别连拍热键「{hotkey}」（需 Ctrl/Alt/Shift/Win 修饰 + 一个主键）")
    })?;
    // 裸键安全门（一刀切）：须至少含一个修饰键，否则回滚旧连拍键并拒。
    if !crate::hotkey_win::has_modifier(&bhk) {
        if let Some(ob) = crate::hotkey_win::parse(&old_burst) {
            let _ = crate::hotkey_win::send_burst_register(ob);
        }
        crate::nlog_warn!("[burst-win] ⚠ 连拍键 {hotkey} 拒绝：无修饰键（裸键会劫持系统输入）");
        return Err("连拍热键需至少包含一个修饰键（Ctrl/Alt/Shift/Win），请换一组".to_string());
    }
    // 防撞：与主截图键完全相同则拒绝（一次按压不应同时触发两条会话）。
    if let Some(mhk) = crate::hotkey_win::parse(&main) {
        if mhk == bhk {
            crate::nlog_warn!("[burst-win] ⚠ 连拍键拒绝：与主截图热键相同（{hotkey}）");
            return Err(format!("连拍热键不能与主截图热键相同（{hotkey}）"));
        }
    }
    let _ = crate::hotkey_win::send_burst_unregister();
    if let Err(e) = crate::hotkey_win::send_burst_register(bhk) {
        // 回滚旧连拍键
        if let Some(ob) = crate::hotkey_win::parse(&old_burst) {
            let _ = crate::hotkey_win::send_burst_register(ob);
        }
        crate::nlog_warn!("[burst-win] ⚠ 连拍键 {hotkey} 注册失败（旧键 {old_burst} 已回滚）: {e}");
        return Err(format!("连拍热键「{hotkey}」注册失败（可能被其他应用占用）: {e}"));
    }
    cfg.update(crate::core::config::SettingsPatch {
        burst_hotkey: Some(hotkey.clone()),
        ..Default::default()
    })?;
    crate::nlog!("[burst-win] 连拍热键已改为 {hotkey}");
    Ok(())
}

/// 进入强制退出热键录制：注销当前应急键（防录制期按下应急键把自家窗藏了、
/// 前端收不到任何反馈），返回当前键文本（取消录制时 set_emergency_hotkey 恢复）。
#[tauri::command]
pub fn begin_emergency_recording(app: tauri::AppHandle) -> String {
    let cfg = app.state::<crate::core::config::ConfigState>();
    let old = cfg.read().emergency_hotkey;
    if crate::hotkey_win::parse(&old).is_some() {
        let _ = crate::hotkey_win::send_emerg_unregister();
    }
    crate::nlog!("[emergency] 进入强制退出键录制（旧键 {old} 已注销）");
    old
}

/// 录制期开启「按键观测」：Raw Input 第二源 + `hkswallow` 子进程（进程内
/// LL 钩已移除——回调恒 0 的死机制）。E3 吞键只对「录制期 +
/// 前台窗属本进程 + 可录主键按下」三条件同时成立的定点 Suppress——阻止被占用/自有
/// 热键在现场弹出（任务管理器/Windows 截图等），其余按键一律透传，他软件输入不受
/// 影响（详 hotkey_win.rs 头部纪律注）。返回 false 仅留作接口兼容（当前实现恒 true）。
#[tauri::command]
pub fn begin_hotkey_observe() -> bool {
    let ok = crate::hotkey_win::begin_hotkey_observe();
    crate::nlog!("[hotkey] 录制期按键观测：{}", if ok { "已开启（专用钩线程 + Raw Input 双源）" } else { "开启失败（点名退回无按键看门狗）" });
    ok
}

/// 录制期关闭按键观测钩（取消/提交/关窗均调，幂等；吞键随卸钩立刻结束）。
#[tauri::command]
pub fn end_hotkey_observe() {
    crate::hotkey_win::end_hotkey_observe();
}

/// 录制期取回观测钩最后一次捕获的组合（前端轮询）：(时间戳 ms, 组合文本)，
/// (0, "") = 本次录制内无捕获。仅当录制时前台窗属本进程才计入（他处按键不报）。
/// E3 吞键后此文本是前端改键的唯一输入源：text=="Esc" 取消，其余提交（set_* 的
/// RegisterHotKey 成败即权威占用判据）。
#[tauri::command]
pub fn hotkey_observation() -> (u64, String) {
    crate::hotkey_win::hotkey_observation()
}

/// 修改强制退出热键（设置页录制完成）：修饰键硬门 + 与主键/连拍键防撞 →
/// 注销旧键 → 注册新键（失败回滚旧键）→ 持久化。与 set_burst_hotkey 同范式。
#[tauri::command]
pub async fn set_emergency_hotkey(app: tauri::AppHandle, hotkey: String) -> Result<(), String> {
    let cfg = app.state::<crate::core::config::ConfigState>();
    let (main, burst, old_emerg) = {
        let s = cfg.read();
        (
            s.hotkey.clone(),
            s.burst_hotkey.clone(),
            s.emergency_hotkey.clone(),
        )
    };
    let ehk = crate::hotkey_win::parse(&hotkey).ok_or_else(|| {
        format!("无法识别强制退出热键「{hotkey}」（需 Ctrl/Alt/Shift/Win 修饰 + 一个主键）")
    })?;
    // 录制期旧键已注销（begin_emergency_recording）：本命令任何早退（校验拒绝 /
    // 注册失败）都必须回滚旧键——区别于连拍键，应急键的语义是「常驻、永不留空防」。
    let rollback = || {
        if let Some(oe) = crate::hotkey_win::parse(&old_emerg) {
            let _ = crate::hotkey_win::send_emerg_register(oe);
        }
    };
    // 裸键安全门（一刀切·2026-11-06）：须至少含一个修饰键（Ctrl/Alt/Shift/Win），
    // 裸 Esc / 裸键常驻会劫持全系统输入语义，命令层直接报错并回滚旧键。
    if !crate::hotkey_win::has_modifier(&ehk) {
        rollback();
        crate::nlog_warn!("[emergency] ⚠ 强制退出键拒绝：无修饰键（裸键会劫持系统输入）");
        return Err("强制退出热键需至少包含一个修饰键（Ctrl/Alt/Shift/Win），请换一组".to_string());
    }
    // 防撞：与主截图键/连拍键完全相同则拒绝（一次按压不应同时触发两条语义）。
    for (name, other) in [("主截图热键", &main), ("连拍热键", &burst)] {
        if crate::hotkey_win::parse(other) == Some(ehk) {
            rollback();
            crate::nlog_warn!("[emergency] ⚠ 强制退出键拒绝：与{name}相同（{hotkey}）");
            return Err(format!("强制退出热键不能与{name}相同（{hotkey}）"));
        }
    }
    let _ = crate::hotkey_win::send_emerg_unregister();
    if let Err(e) = crate::hotkey_win::send_emerg_register(ehk) {
        // 回滚旧应急键（失败 = 新键被占用 / 消息线程无响应，不留空防）
        rollback();
        crate::nlog_warn!("[emergency] ⚠ 强制退出键 {hotkey} 注册失败（旧键 {old_emerg} 已回滚）: {e}");
        return Err(format!("强制退出热键「{hotkey}」注册失败（可能被其他应用占用）: {e}"));
    }
    cfg.update(crate::core::config::SettingsPatch {
        emergency_hotkey: Some(hotkey.clone()),
        ..Default::default()
    })?;
    crate::nlog!("[emergency] 强制退出热键已改为 {hotkey}");
    Ok(())
}

/// 取消应急键录制：只恢复旧键，不重复走换绑/落盘（旧键仍在配置里）。
/// 录制期旧键已注销；若关闭设置窗的兜底已抢先重注册，则直接视为成功。
#[tauri::command]
pub fn restore_emergency_hotkey(_app: tauri::AppHandle, hotkey: String) -> Result<(), String> {
    let hk = crate::hotkey_win::parse(&hotkey).ok_or_else(|| {
        format!("无法识别强制退出热键「{hotkey}」（需 Ctrl/Alt/Shift/Win 修饰 + 一个主键）")
    })?;
    if !crate::hotkey_win::has_modifier(&hk) {
        return Err("强制退出热键需至少包含一个修饰键（Ctrl/Alt/Shift/Win）".to_string());
    }
    if crate::hotkey_win::emergency_registered() {
        return Ok(());
    }
    match crate::hotkey_win::send_emerg_register(hk) {
        Ok(()) => Ok(()),
        // 另一条恢复路径（设置窗关闭兜底）可能已抢先注册：已注册即成功。
        Err(_) if crate::hotkey_win::emergency_registered() => Ok(()),
        Err(e) => Err(e),
    }
}

/// 强制退出热键注册结果（防坑③）：`false` = 本次启动/换绑注册失败（多半被
/// 系统或其他应用占用），设置页据此展示淡红提示「可能无法触发」。
#[tauri::command]
pub fn emergency_hotkey_status() -> bool {
    crate::hotkey_win::emergency_registered()
}

/// 当前进程是否已以管理员权限运行（设置页「开机自启」行权限显示）：
/// 已提升 → 开关直接生效；未提升 → 点击经 UAC 提权。
/// 轻量 sync 命令（单次令牌查询，无阻塞，主线程纯净性不变）。
#[tauri::command]
pub fn is_admin() -> bool {
    crate::core::sys::admin::is_elevated()
}

/// 设置页文件命名实时预览（示例窗口上下文）：与真实保存同一渲染核心；纯计算、无落盘。
#[tauri::command]
pub fn preview_filename(
    template: String,
) -> String {
    crate::core::save::preview_filename(&template)
}

/// 设置页「提权重启」：以当前 exe 通过 UAC (ShellExecuteW runas) 启动一个带
/// `--elevate-relaunch <当前pid>` 的新进程；新进程等待旧进程退出（释放单实例
/// 互斥体）后再进入正常启动链。授权成功后本命令返回前会安排旧进程优雅退出；
/// 用户取消 UAC → Err，旧进程继续运行（设置/截图会话不丢）。
#[tauri::command]
pub fn restart_as_admin(app: tauri::AppHandle) -> Result<(), String> {
    if crate::core::sys::admin::is_elevated() {
        return Err("当前已是管理员权限，无需提权重启".to_string());
    }
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe().map_err(|e| format!("取当前 exe 路径失败: {e}"))?;
    let exe_wide: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let pid = std::process::id();
    let params = format!("--elevate-relaunch {pid}");
    let params_wide: Vec<u16> = params.encode_utf16().chain(Some(0)).collect();
    let ret = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_wide.as_ptr()),
            PCWSTR(params_wide.as_ptr()),
            None,
            SW_SHOWNORMAL,
        )
    };
    if (ret.0 as isize) <= 32 {
        return Err(format!(
            "UAC 提权已取消或启动失败（ShellExecuteW 返回 {}）",
            ret.0 as isize
        ));
    }
    crate::nlog!("[admin] 提权重启已受理（旧 pid={pid}）→ 新实例等待旧进程退出后启动");
    let app2 = app.clone();
    std::thread::spawn(move || {
        // 给前端一点时间显示“正在提权重启…”反馈；随后优雅退出旧实例释放单实例互斥体。
        std::thread::sleep(std::time::Duration::from_millis(400));
        app2.exit(0);
    });
    Ok(())
}

/// 开机自启状态查询（v9.0 2.1，设置页「开机自启」开关）：计划任务存在且
/// 启用（None = 不存在）。schtasks 子进程 + COM 连接约百 ms 级——
/// spawn_blocking 防阻塞（UAC 提权后前端轮询状态落地也走本命令）。
#[tauri::command]
pub async fn get_autostart() -> Option<bool> {
    tauri::async_runtime::spawn_blocking(crate::core::sys::autostart::get)
        .await
        .unwrap_or(None)
}

/// 设置开机自启（v9.0 2.1）：管理员直接执行 schtasks 创建/删除计划任务；
/// 普通权限经 UAC 提权子进程（ShellExecuteW runas 重启自身
/// --autostart enable/disable，完成即退出）——UAC 授权需用户交互，主进程
/// 不阻塞等待。返回 "applied" = 已直接生效；"elevated" = 已发起提权
/// （前端轮询 get_autostart 等状态落地）；Err = 失败原因（含用户取消 UAC）。
#[tauri::command]
pub async fn set_autostart(enabled: bool) -> Result<&'static str, String> {
    if crate::core::sys::admin::is_elevated() {
        tauri::async_runtime::spawn_blocking(move || crate::core::sys::autostart::set(enabled))
            .await
            .map_err(|e| format!("计划任务线程异常: {e}"))??;
        crate::nlog!(
            "[autostart] 管理员路径直接执行 → {}",
            if enabled { "开" } else { "关" }
        );
        Ok("applied")
    } else {
        let sub = if enabled { "enable" } else { "disable" };
        crate::core::sys::autostart::elevate_run(sub)?;
        crate::nlog!("[autostart] 普通权限 → UAC 提权子进程已发起（{sub}）");
        Ok("elevated")
    }
}

/// 选择样本图（设置页样本预览「⊕ 添加」，v9.0 P4）：系统文件选择器
/// （tauri-plugin-dialog），过滤器 JXR/TIFF（HDR 原图）。失焦豁免/set_parent
/// 与 pick_save_dir 同构。多选（2026-10-22 用户「添加图片支持多选」）。
/// 返回所选文件完整路径列表（取消返回 None）。
#[tauri::command]
pub async fn preview_pick_sample(app: tauri::AppHandle) -> Result<Option<Vec<String>>, String> {
    {
        let state = app.state::<crate::window_manager::WindowState>();
        *state.settings_focus_exempt_until.lock().unwrap() =
            crate::window_manager::now_ms_pub() + 30_000;
    }
    let settings_win = app.get_webview_window("settings");
    tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let mut builder = app.dialog().file();
        if let Some(w) = settings_win.as_ref() {
            builder = builder.set_parent(w);
        }
        Ok(builder
            .add_filter("HDR 样本图像", &["jxr", "wdp", "hdp", "tif", "tiff"])
            .blocking_pick_files()
            .map(|paths| {
                paths
                    .into_iter()
                    .filter_map(|p| p.as_path().map(|x| x.to_string_lossy().to_string()))
                    .collect()
            }))
    })
    .await
    .map_err(|e| format!("样本选择线程异常: {e}"))?
}

/// 添加样本到 SDR 预览：解码（WIC JXR / tiff crate，CPU 重活 →
/// spawn_blocking）→ 入库。返回样本 id（Err = 解码失败原因可观测）。
#[tauri::command]
pub async fn preview_add_sample(path: String) -> Result<i64, String> {
    tauri::async_runtime::spawn_blocking(move || crate::preview_store::add_sample(&path))
        .await
        .map_err(|e| format!("样本解码线程异常: {e}"))?
}

/// 移除预览样本（v9.0 P4）：清帧标定缓存；子窗销毁由前端重推全量几何后
/// 窗口线程对账完成（2026-10-22 平权版无「当前」概念）。
#[tauri::command]
pub fn preview_remove_sample(id: i64) {
    crate::preview_store::remove_sample(id);
}

/// 推送色调映射参数到预览：设置页档位 + 五滑杆，与保存链同源。
#[tauri::command]
pub fn preview_set_params(
    mode: crate::core::config::ToneMapping,
    ev: f32,
    contrast: f32,
    saturation: f32,
    shadows: f32,
    highlights: f32,
) {
    crate::preview_store::set_params(crate::core::hdr::tonemap::ToneAdj {
        mode,
        ev,
        contrast,
        saturation,
        shadows,
        highlights,
    });
}

/// 预览状态回填（2026-10-22）：设置窗打开时前端拉取样本列表（含缩略图）、
/// 预览方式——「预览设置保留」的前端侧读口。
#[tauri::command]
pub fn preview_get_state() -> serde_json::Value {
    crate::preview_store::get_state()
}

/// SDR 缩略图原始 RGBA 二进制（PVT1 信封），前端 canvas 直接显示。
/// 合成放 spawn_blocking，避免拖动滑块时阻塞主线程。
#[tauri::command]
pub async fn preview_get_thumbnails_raw() -> tauri::ipc::Response {
    let bytes = tauri::async_runtime::spawn_blocking(crate::preview_store::get_thumbnails_raw)
        .await
        .unwrap_or_default();
    tauri::ipc::Response::new(bytes)
}

/// WebGL2 纹理包：HDR RGBA16F + 阴影/高光 R8 蒙版，样本变化时请求一次。
#[tauri::command]
pub async fn preview_get_textures_raw() -> tauri::ipc::Response {
    let bytes = tauri::async_runtime::spawn_blocking(crate::preview_store::get_textures_raw)
        .await
        .unwrap_or_default();
    tauri::ipc::Response::new(bytes)
}

/// 选择保存目录（设置页「更改…」）：系统文件夹选择器（tauri-plugin-dialog）。
/// 对话框是独立前台窗口，设置窗必失焦——前置失焦豁免 30s（Focused(false)
/// 兜底不误关）；前端拿到路径后 setFocus() 恢复焦点。返回所选目录
/// （取消返回 None）。阻塞调用放在 spawn_blocking（对话框不卡 UI）。
#[tauri::command]
pub async fn pick_save_dir(app: tauri::AppHandle) -> Result<Option<String>, String> {
    {
        let state = app.state::<crate::window_manager::WindowState>();
        *state.settings_focus_exempt_until.lock().unwrap() =
            crate::window_manager::now_ms_pub() + 30_000;
    }
    // 决策2（2026-10-04）：对话框 set_parent(设置窗)——对话框归设置窗所有
    // （owned 语义：关闭设置窗系统级联动关闭对话框 + 对话框不再被遮挡）。
    let settings_win = app.get_webview_window("settings");
    tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let mut builder = app.dialog().file();
        if let Some(w) = settings_win.as_ref() {
            builder = builder.set_parent(w);
        }
        Ok(builder
            .blocking_pick_folder()
            .and_then(|p| p.as_path().map(|x| x.to_string_lossy().to_string())))
    })
    .await
    .map_err(|e| format!("文件夹选择线程异常: {e}"))?
}

/// 选择日志目录（Feature D·2026-10-27·设置页日志卡「更改…」）：与 pick_save_dir
/// 同构（失焦豁免 30s + set_parent），仅语义为日志目录。返回所选目录
/// （取消返回 None）。阻塞调用放 spawn_blocking（对话框不卡 UI）。
#[tauri::command]
pub async fn pick_log_dir(app: tauri::AppHandle) -> Result<Option<String>, String> {
    {
        let state = app.state::<crate::window_manager::WindowState>();
        *state.settings_focus_exempt_until.lock().unwrap() =
            crate::window_manager::now_ms_pub() + 30_000;
    }
    let settings_win = app.get_webview_window("settings");
    tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let mut builder = app.dialog().file();
        if let Some(w) = settings_win.as_ref() {
            builder = builder.set_parent(w);
        }
        Ok(builder
            .blocking_pick_folder()
            .and_then(|p| p.as_path().map(|x| x.to_string_lossy().to_string())))
    })
    .await
    .map_err(|e| format!("文件夹选择线程异常: {e}"))?
}

/// 资源管理器打开目录的统一底层（设置页两个「在文件夹中打开」·2026-10-27 第9轮
/// 终态·已验收）：30s 失焦豁免 + 带间硬层级（会话期临时压 overlay+设置窗/
/// 非会话期只压设置窗 → 识别本次 explorer 窗提 TOPMOST → 回焦自动拉回）。
/// ASFW/COM/hwnd 激活上下文保留为尽力而为辅助，不承担确定性（协作机制实机
/// 不可靠，确定性只认带间绝对层级；失败规律全复盘见技术手册 §30）。
fn open_dir_in_explorer(app: &tauri::AppHandle, dir: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, SetWindowPos, ASFW_ANY, HWND_TOP, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNORMAL,
    };
    // 与 pick_save_dir 同配：打开资源管理器会让设置窗失焦，前置 30s 豁免防
    // 「失焦即关」把设置窗关掉。
    {
        let state = app.state::<crate::window_manager::WindowState>();
        *state.settings_focus_exempt_until.lock().unwrap() =
            crate::window_manager::now_ms_pub() + 30_000;
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    // 资源管理器层级的概率根因（第3/4/5轮用户实锤仍概率）唯一剩余点 = 「前台
    // 激活被前台锁拦」：ShellExecuteW 委托给已运行的 explorer 进程，explorer 对
    // 自家窗口 SetForegroundWindow 不满足前台锁任一条件（非前台进程/非前台进程
    // 启动/不拥有前台窗），能否到前看运气。底层正解（MSDN 标准机制）：
    // ① 我们（前台进程——用户刚点了按钮）打开前显式 AllowSetForegroundWindow
    //    (ASFW_ANY) 让渡前台权 → explorer 激活必不被拦；
    // ② ShellExecuteW 的 hwnd 传设置窗（前台窗）作操作 owner/激活上下文；
    // ③ 非会话期设置窗已是普通窗口，explorer 激活成功后按 z 序自然在上
    //    （「后弹出在上」）。
    let sw = crate::window_manager::settings_hwnd();
    let owner = if sw != 0 { Some(HWND(sw as *mut _)) } else { None };
    // 用户裁定（2026-10-27 第8轮·临时两层）：设置窗显式压到「置顶下一层」
    // （普通带顶，NOTOPMOST 幂等断言）——与下面提 explorer TOPMOST 配合，
    // topmost 带/普通带的带间绝对层级保证资源管理器恒在设置窗之上：不依赖
    // explorer 自我激活、不受前台锁影响（第5/6轮实机仍概率的根治——之前还在
    // 指望 explorer「自己到前面来」）。
    // 第9轮取证（日志实锤两次点击皆会话期·功能条入口）：原先「会话期不动
    // 层级」门控 = 会话期永久失效分支（铺满屏 topmost overlay 压死一切）。
    // 统一语义：overlay 可见时压 overlay 本身（设置窗 owned 随主窗同降，
    // 只动 owner 不动 child 安全）；临时性由回焦保证——force_topmost 重断言
    // 与 S4 交互节点幂等叠加，无副作用。非会话期 overlay 不可见无需压。
    if crate::window_manager::overlay_visible_win32() {
        let oh = crate::window_manager::OVERLAY_HWND.load(std::sync::atomic::Ordering::SeqCst);
        if oh != 0 {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    SetWindowPos, HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                };
                let _ = SetWindowPos(
                    HWND(oh as *mut _),
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                // 设置窗一并压（owned 相对序不受影响：设置窗仍在其 owner 之上，
                // 但两窗整体进普通带）——防设置窗自身 topmost 标记残留在带间
                // 比较中插队。
                if sw != 0 {
                    let _ = SetWindowPos(
                        HWND(sw as *mut _),
                        Some(HWND_NOTOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            OVERLAY_LOWERED.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    } else if sw != 0 {
        // 非会话期：设置窗是普通窗口，提 HWND_TOP（普通带顶）即可——explorer
        // 随后提 topmost 显示在其上。不用 HWND_NOTOPMOST 压底（压底会把设置窗
        // 甩到其他窗口后面，回焦恢复时无 z 序动作 → 下次普通唤醒被盖住）。
        unsafe {
            let _ = SetWindowPos(
                HWND(sw as *mut _),
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    // 既有资源管理器窗快照（打开后差集 = 本次新建窗）。
    let pre = explorer_hwnds();
    // MSDN《ShellExecuteW》注：执行可能委托给 COM shell 扩展（部分要求 STA），
    // 调用前应初始化 COM——命令跑在 tauri 线程池线程，无 COM 初始化（潜在概率
    // 失败点·2026-10-27 调研补齐）。已初始化/模式冲突返回均忽略、不
    // CoUninitialize（与 encode.rs/uia.rs 工作线程口径同）。
    unsafe {
        use windows::Win32::System::Com::{
            CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let ret = unsafe {
        ShellExecuteW(
            owner,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            None,
            SW_SHOWNORMAL,
        )
    };
    if ret.0 as isize > 32 {
        // ② 起线程轮询识别本次 explorer 窗并提 TOPMOST（记录供临时恢复）：识别
        // 双信号——快照差集（新建窗）或 标题前缀匹配目录名（复用窗），2s 上限/
        // 50ms 步长；提顶后记 EXPLORER_RAISED，设置窗回焦时 restore_explorer_layer
        // 降回普通层（「临时」语义；已关窗 IsWindow 自然过滤无残留）。
        // Win11 实锤（2026-10-27 第9轮取证）：标题是「下载 - 文件资源管理器」
        // 带后缀格式，原先 == 精确匹配必落空 → 复用窗永远「2s 未识别」（日志
        // 实证两次皆未识别）。改用「目录名 + 分隔符」前缀匹配，兼容纯名/
        // 「 - 文件资源管理器」/「 \ Downloads」等后缀形态，且不误伤兄弟目录
        // （Screenshots 不会匹配 Screenshots_backup——要求紧跟分隔符）。
        let folder_name = dir
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        let dir_leaf = folder_name.clone(); // 未识别诊断日志用（folder_name 已 move 进闭包）
        std::thread::spawn(move || {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                SetForegroundWindow, SetWindowPos, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE,
            };
            let title_hit = |h: isize| -> bool {
                if folder_name.is_empty() {
                    return false;
                }
                let t = crate::core::sys::winext::window_title(HWND(h as *mut _));
                // strip_prefix 后看尾部：ASCII 字节偏移切割会断 UTF-8  char 边界
                // panic（中文目录名实盘），改用 strip_prefix 安全取剩余段。
                match t.strip_prefix(folder_name.as_str()) {
                    Some(rest) => rest.is_empty()
                        || rest.starts_with(" - ")
                        || rest.starts_with(" \\ "),
                    None => false,
                }
            };
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2000);
            loop {
                let now = explorer_hwnds();
                let targets: Vec<isize> = now
                    .iter()
                    .copied()
                    .filter(|h| !pre.contains(h) || title_hit(*h))
                    .collect();
                if !targets.is_empty() {
                    for h in &targets {
                        unsafe {
                            let _ = SetWindowPos(
                                HWND(*h as *mut _),
                                Some(HWND_TOPMOST),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE,
                            );
                            let _ = SetForegroundWindow(HWND(*h as *mut _));
                        }
                    }
                    let mut raised = EXPLORER_RAISED.lock().unwrap();
                    raised.extend(targets);
                    raised.sort();
                    raised.dedup();
                    crate::nlog!("[settings] 在文件夹中打开：资源管理器已提 topmost，设置窗在置顶下一层（临时·回焦降回）");
                    return;
                }
                if std::time::Instant::now() >= deadline {
                    // 未识别也留现场清单（窗+标题），下次不用盲猜（第9轮取证
                    // 纪律：别再指望「差集+精确标题」双信号不补后缀形态）。
                    let snapshot: Vec<String> = now
                        .iter()
                        .map(|h| format!("{h}:'{}'", crate::core::sys::winext::window_title(HWND(*h as *mut _))))
                        .collect();
                    crate::nlog_warn!("[settings] 在文件夹中打开：2s 未识别到资源管理器窗（dir=\"{dir_leaf}\" 现存窗={snapshot:?}），本次未提顶");
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        Ok(())
    } else {
        Err(format!("打开目录失败（ShellExecuteW 返回 {}）", ret.0 as isize))
    }
}

/// 被提顶的资源管理器窗列表（临时 TOPMOST 恢复表）——设置窗回焦时
/// restore_explorer_layer 逐个降回 NOTOPMOST；已关窗由 IsWindow 自然过滤无残留。
static EXPLORER_RAISED: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

/// 会话期打开文件夹时 overlay 被临时压低标记（回焦恢复 topmost）。
static OVERLAY_LOWERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 枚举所有资源管理器主窗（CabinetWClass）hwnd（快照差集用；类名读取是进程内
/// 元数据，无跨进程阻塞）。
fn explorer_hwnds() -> Vec<isize> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW};
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> windows::core::BOOL {
        let mut cls = [0u16; 32];
        let n = unsafe { GetClassNameW(hwnd, &mut cls) };
        if n > 0 && String::from_utf16_lossy(&cls[..n as usize]) == "CabinetWClass" {
            let out = lp.0 as *mut Vec<isize>;
            unsafe { (*out).push(hwnd.0 as isize) };
        }
        windows::core::BOOL(1)
    }
    let mut out: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// 临时提顶的资源管理器窗降回普通层（设置窗 Focused(true) 触发·第8轮「临时
/// 置顶」恢复语义）：只动 explorer 窗、不动自家窗框架/owner，无焦点自激风险
/// （对照第2轮卡死教训）。
#[tauri::command]
pub fn restore_explorer_layer() -> Result<(), String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        IsWindow, SetWindowPos, HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };
    let mut raised = EXPLORER_RAISED.lock().unwrap();
    for h in raised.iter() {
        let hwnd = HWND(*h as *mut _);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
    raised.clear();
    // 会话期临时压低的 overlay 拉回 topmost 组顶（force_topmost 幂等，与 S4
    // 交互节点重断言同机制，无副作用）。
    if OVERLAY_LOWERED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        let oh = crate::window_manager::OVERLAY_HWND.load(std::sync::atomic::Ordering::SeqCst);
        if oh != 0 && crate::window_manager::overlay_visible_win32() {
            crate::window_manager::force_topmost(oh);
            crate::nlog!("[settings] 回焦：会话期临时压低的 overlay 已拉回 topmost");
        }
    }
    Ok(())
}

/// 打开日志文件夹（Feature D·2026-10-27）：资源管理器定位到当前日志目录
/// （自定义或默认，经 logs_dir() 统一取）；目录不存在则先创建。
#[tauri::command]
pub fn open_logs_dir(app: tauri::AppHandle) -> Result<String, String> {
    let dir = crate::logger::logs_dir_path_pub().ok_or_else(|| "日志目录不可用".to_string())?;
    let _ = std::fs::create_dir_all(&dir);
    open_dir_in_explorer(&app, &dir)?;
    Ok(dir.to_string_lossy().into_owned())
}

/// 打开图片保存文件夹（2026-10-27 按钮同步·与 open_logs_dir 同构）：资源
/// 管理器定位到当前保存目录（自定义或默认 Pictures\Screenshots，经
/// ensure_save_dir 统一取，不存在自动创建）。
#[tauri::command]
pub fn open_save_dir(app: tauri::AppHandle) -> Result<String, String> {
    let custom = {
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        cfg.save_dir.clone()
    };
    let dir = crate::core::save::ensure_save_dir(&custom)?;
    open_dir_in_explorer(&app, &dir)?;
    Ok(dir.to_string_lossy().into_owned())
}

/// 选择应用 exe（设置页应用名单「添加」，2026-10-12 用户裁定：不手输名字
/// 防打错）：系统文件选择器（tauri-plugin-dialog），过滤器 *.exe。返回所选
/// 文件的文件名（不含路径/扩展名——与运行时进程识别 window_process_name
/// 同口径，作为名单匹配键）。失焦豁免/set_parent 与 pick_save_dir 同构。
/// 取消返回 None。
#[tauri::command]
pub async fn pick_exe_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    {
        let state = app.state::<crate::window_manager::WindowState>();
        *state.settings_focus_exempt_until.lock().unwrap() =
            crate::window_manager::now_ms_pub() + 30_000;
    }
    let settings_win = app.get_webview_window("settings");
    tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let mut builder = app.dialog().file();
        if let Some(w) = settings_win.as_ref() {
            builder = builder.set_parent(w);
        }
        Ok(builder
            .add_filter("应用程序", &["exe"])
            .blocking_pick_file()
            .and_then(|p| {
                p.as_path()
                    .and_then(|x| x.file_stem())
                    .map(|s| s.to_string_lossy().to_string())
            }))
    })
    .await
    .map_err(|e| format!("文件选择线程异常: {e}"))?
}

/// 退出截图会话（功能条 ✕ / Esc）：功能条与 overlay 一起隐藏（功能条已并入
/// overlay 单窗口——统一收口 dismiss_session_windows，停 feed + 隐藏 + 卸钩 + 复位互斥）。
/// 用户视角：✕ 是「退出」而非「清除选区」——点完必须能离开，
/// 不能只清选区而把用户关在定格画面里。会话未开始（无 overlay）时也安全。
/// 幂等：Esc 钩子与前端 keydown 双触发、连按 Esc/连点 ✕ 都安全。
#[tauri::command]
pub fn dismiss_session(app: tauri::AppHandle) -> Result<(), String> {
    // D3（旧帧残留根治）：会话收尾必须作废「原始帧缓存 + 早到覆盖暂存」——
    // 否则下一场的早到 remap 会拿上一场的帧构建 result_sdr（上一场画面），
    // 切换 SDR 预览时闪出「上一次热键唤醒时的画面」。
    invalidate_placed_content();
    nlog!("[dismiss_session] 被调用（统一收口）");
    crate::window_manager::dismiss_session_windows(&app);
    // 页面整场未握手 → 复位，下次会话重新导航（事件驱动，无计时器）。
    crate::startup::page::reset_if_not_ready();
    Ok(())
}

/// 页面就绪握手（2026-09-01 批 C）：前端 onMounted 末尾 invoke——reload 后
/// 页面重新加载完成时置 PAGE_READY，present 链路据此等待（防事件落到
/// 加载中的页面导致白屏/丢失）。会话收口 reload 时后端复位。
#[tauri::command]
pub fn overlay_page_ready(window: tauri::WebviewWindow) {
    // 2026-11-29 车道 B：握手 = Loaded→Ready，并由页面模块补发挂起的 UI 载荷。
    if window.label() == "overlay" {
        crate::startup::page::on_handshake(&window);
        crate::startup_phase("S4-overlay");
        // overlay 首航握手完成后才预创建设置窗，避免两个 WebView 同时启动
        // 抢主线程/WebView2 资源导致握手变慢。
        crate::maybe_precreate_settings(window.app_handle());
    }
}

/// 注册后→前高频流（页面就绪后调用一次）：双指平移、成品图实际放置 rect。
/// 为什么不用事件：事件是 JSON + 逐 webview eval JS，官方定位是低频率广播，
/// 不适合 60~140Hz 连续量；Channel 有序且更省。
#[tauri::command]
pub async fn overlay_register_streams(
    pan: tauri::ipc::Channel<crate::sync_streams::PanDelta>,
    rect: tauri::ipc::Channel<crate::sync_streams::ResultRect>,
) {
    crate::sync_streams::register(pan, rect);
}

/// 手势开始（P3）：拖拽期前端只发这一条，之后**后端每帧自读光标**算洞并渲染。
/// 为什么不由前端逐 move 推 Dim：DOM 事件与原生层是两套合成器，前端算完再跨进程
/// 送必然落后（用户实测「绿框跟手、亮区不跟」）。后端把"读光标→算洞→渲染"放进
/// 同一帧，相位差只剩一个 present 周期。
///
/// 参数（屏幕物理坐标）：`kind` = "select-hole"/"window-hover"/"pick-swatch"，
/// `originX/originY` = 按下点，`shape` = 0 rect / 1 ellipse（free 不走本机制）。
#[tauri::command]
pub fn gesture_begin(kind: String, origin_x: i32, origin_y: i32, shape: u8) -> Result<(), String> {
    let Some(kind) = crate::gestures::Kind::parse(&kind) else {
        return Err(format!("未知手势种类: {kind}"));
    };
    crate::hdr_layer::set_gesture(Some(crate::gestures::Spec {
        kind,
        origin: (origin_x, origin_y),
        shape,
    }));
    Ok(())
}

/// 手势结束（P3）：后端停止自驱；前端随后 flush 一次终值 Dim 收口
/// （手势期最后一次光标位置可能就是终值，但边界几何以选区状态为准）。
#[tauri::command]
pub fn gesture_end() {
    crate::hdr_layer::set_gesture(None);
}

/// 前端未捕获异常联动（2026-10-13 启动性能优化）：main.ts global-error →
/// invoke 本命令——后端页面就绪等待立即快速失败并 navigate 自愈，消除
/// 「JS 死页 + 每次唤起等满 30s+15s 超时」的 ~45s 无响应窗口。只对 overlay
/// 窗口生效（settings 窗口崩溃走自己的心跳陈旧判据，不误伤 overlay 链路）。
/// signature（死页自愈第二层 ② · 决策索引 #11）：前端归一化崩溃签名——后端据此
/// 做「连续 2 次同签名 → 必死」判定，跳过徒劳 navigate 重试。
#[tauri::command]
pub fn page_crashed(window: tauri::WebviewWindow, signature: Option<String>) {
    if window.label() == "overlay" {
        crate::startup::page::on_js_crash(signature);
    } else {
        // 设置页崩溃（一次性窗口）：直接销毁，下次打开重建——不做带病复用。
        crate::nlog_warn!(
            "[settings] 设置页崩溃上报（label={}）→ 销毁，下次打开重建",
            window.label()
        );
        if let Err(e) = window.destroy() {
            crate::nlog_warn!("[settings] 崩溃后销毁设置窗失败: {e}");
        }
        crate::window_manager::set_settings_hwnd(0);
    }
}

/// 设置窗 JS 就绪握手 + 心跳（2026-09-02 设置窗预创建常驻）：
/// onMounted invoke + 30s 周期心跳。r6 起打开判定改 eval 探活，本心跳仅作
/// 失焦兜底死页判据（心跳陈旧超阈值 = 渲染进程崩溃，失焦时兜底关闭）。
/// 「数据刷新完成」信号已拆出（2026-10-21）：见 settings_data_ready 命令——
/// 心跳 30s 一次，兼任会重复触发 show 序列。
#[tauri::command]
pub fn settings_page_ready() {
    crate::window_manager::set_settings_ready();
}

/// 设置窗数据刷新完成信号（2026-10-21 推模式，从 settings_page_ready 拆出）：
/// 前端 settings-prewarm 事件后重新拉取 get_settings 完毕 invoke 本命令 →
/// 消费 SETTINGS_SHOW_PENDING 并执行 show 序列（主线程零阻塞——历史 2s 轮询
/// 在主线程冻结 IPC 分发致超时必中，见 present_settings 注释）。消费失败
/// （pending 已被 2s 兜底线程消费 = 前端响应超时）→ 窗口已由兜底呈现，
/// 本命令幂等无事可做。
#[tauri::command]
pub fn settings_data_ready(app: tauri::AppHandle) {
    if crate::window_manager::consume_settings_show_pending() {
        nlog!("[settings] prewarm 数据刷新完成，呈现（推模式）");
        crate::finish_settings_present(&app);
    }
}

/// 日志目录路径（存储 tab 日志卡展示）：dev = 项目根 logs/；release =
/// exe 同目录 logs/（安装版 %LOCALAPPDATA%\NanaShot\logs）。
#[tauri::command]
pub fn logs_dir_path() -> Result<String, String> {
    crate::logger::logs_dir_path_pub()
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| "日志目录不可用".to_string())
}

/// 选区所在屏信息（begin_region_capture 返回）：物理矩形 + HDR 状态。
/// hdr：预览图显示路径分派——r6 起统一走 SDR 映射 PNG（HDR 屏叠加亮度增强烘焙，
/// 显示与马赛克采样同源；PQ 画布直显预览已退役），本字段决定增强倍率。
#[derive(serde::Serialize, Clone, Default)]
pub(crate) struct RegionMonitor {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub hdr: bool,
}

/// 选区确认（选区工具条 ✓）：记录并集坐标系物理矩形，并返回**选区中心所在屏**
/// 的物理矩形——完成态收缩目标与成品图中心基准（用户反馈：唤起时前台窗口在
/// 副屏（焦点屏）但用户在主屏框选，收缩到焦点屏会把选区甩出窗口外——窗口里
/// 全是“另一个屏幕的内容”，成品图从窗口外飞入，视觉错乱）。选区跨屏时取中心点。
#[tauri::command]
pub async fn begin_region_capture(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: String,
) -> Result<RegionMonitor, String> {
    // 主线程纯净性：monitors::enumerate() 显示器枚举（重活）+ 屏判定移入
    // spawn_blocking；app 移进闭包，State guard 为闭包内局部（不跨 await）。
    tauri::async_runtime::spawn_blocking(move || {
        begin_region_capture_impl(&app, x, y, w, h, shape)
    })
    .await
    .map_err(|e| format!("选区确认任务线程异常: {e}"))?
}

/// 选区确认实现（app 用于写 State/查屏/显示器枚举）：spawn_blocking worker 执行。
fn begin_region_capture_impl(
    app: &tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: String,
) -> Result<RegionMonitor, String> {
    nlog!("[region] 选区确认 ({x},{y}) {w}x{h} 物理 px（形状 {shape}）");
    let state = app.state::<crate::window_manager::WindowState>();
    *state.last_region.lock().unwrap() = Some(crate::core::types::Rect {
        x,
        y,
        width: w,
        height: h,
    });
    *state.last_region_shape.lock().unwrap() = Some(shape);
    // 选区中心所在屏：monitor_from_point 全程物理坐标；判定失败返回空矩形
    // （前端 w/h<=0 即回退焦点屏/并集，不阻断确认）
    let cx = x as f64 + w as f64 / 2.0;
    let cy = y as f64 + h as f64 / 2.0;
    let mut mon = app
        .monitor_from_point(cx, cy)
        .ok()
        .flatten()
        .map(|m| RegionMonitor {
            x: m.position().x,
            y: m.position().y,
            w: m.size().width as i32,
            h: m.size().height as i32,
            hdr: false,
        })
        .unwrap_or_default();
    if mon.w > 0 && mon.h > 0 {
        // HDR 状态：tauri Monitor 无 HDR 信息，与显示器枚举表按物理矩形匹配
        // （core::sys::monitors 在捕获时枚举过 HDR 状态与白点）
        if let Some(info) = crate::core::sys::monitors::enumerate().into_iter().find(|m| {
            m.rect.x == mon.x
                && m.rect.y == mon.y
                && m.rect.width == mon.w
                && m.rect.height == mon.h
        }) {
            mon.hdr = info.hdr.is_hdr;
        }
        nlog!(
            "[region] 选区所在屏 ({},{}) {}x{} HDR={}（完成态收缩目标）",
            mon.x, mon.y, mon.w, mon.h, mon.hdr
        );
    } else {
        // 坐标打点：中心点偏出虚拟桌面 = 前端换算漏加窗口原点（副屏在左时并集原点为负）
        crate::nlog_warn!("[region] ⚠ 选区屏判定失败（中心 ({cx:.0},{cy:.0}) 无屏，前端回退焦点屏/并集）");
    }
    Ok(mon)
}

/// 切换捕获模式（顶部功能条模式按钮）：存 WindowState + 广播给 overlay（
/// overlay 据此切换交互态：region=框选 / window=窗口高亮 / fullscreen=立即完成）。
/// 完成态下 overlay 侧忽略切换（对齐 Win11：切模式=重新截图），本命令仍如实
/// 记录模式——下次唤起时生效。
#[tauri::command]
pub fn set_capture_mode(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    nlog!("[mode] 捕获模式切换为 {mode}");
    // S4：模式切换 = 阶段切换交互节点，立即重断言 overlay 置顶（防外部应用插队）
    crate::window_manager::ensure_overlay_topmost(0);
    let state = app.state::<WindowState>();
    *state.capture_mode.lock().unwrap() = mode.clone();
    // D41：hover 监听仅窗口模式开启；离开窗口模式立即清 hover 亮区/chrome。
    crate::hover::set_enabled(mode == "window");
    if mode != "window" {
        crate::hdr_layer::clear_hover();
    }
    app.emit("capture-mode-changed", ModeChanged { mode })
        .map_err(|e| e.to_string())
}

/// D41：窗口确认失败/取消时恢复后端 hover 监听（确认点击曾悬挂 hover）。
#[tauri::command]
pub fn window_hover_resume() {
    crate::hover::resume();
}

/// 设置区域选区形状偏好（顶部功能条形状下拉入口）：
/// 存 WindowState + 广播给双端同步（两处下拉状态始终一致）。
/// 形状是持久偏好：唤起时（快照事件 shape 字段）作为初始形状。
#[tauri::command]
pub fn set_region_shape(app: tauri::AppHandle, shape: String) -> Result<(), String> {
    nlog!("[shape] 区域选区形状偏好设置为 {shape}");
    let state = app.state::<WindowState>();
    *state.region_shape.lock().unwrap() = shape.clone();
    app.emit("region-shape-changed", ShapeChanged { shape })
        .map_err(|e| e.to_string())
}

/// 窗口模式确认：点击瞬间重查窗口帧 + 重抓成品图（对齐优秀工具 ShareX/
/// Snipaste/Win11「点击瞬间按窗口边界抓屏」语义）。
/// **总是重抓**：唤起快照是热键瞬间的定格，窗口在 hover→点击之间可能移动
/// 或内容已变化（视频/动画/滚动），旧快照裁剪会错位或冻结——用户反馈
/// 「窗口截图还有缝隙」后改为无条件重抓，旧快照裁剪仅作重抓失败兜底。
/// 流程：① WGC 窗口捕获主路径——CreateForWindow 捕获窗口自身 DWM 纹理：
/// 不受其他窗口遮挡（叠起来的部分也完整，用户需求）、不含自家窗口（无需
/// 隐藏 overlay / 50ms DWM 等待）、帧 = 窗口尺寸（回读/转换/编码比整屏小
/// 一个量级）——「截的还是 qoder」「遮挡」「很卡」三个用户反馈的根治；
/// ② 失败（UWP 特殊窗口等）回退**原始帧裁剪**（LATEST_FRAMES，热键瞬间
/// 定格）——2026-09-01 会话架构根治 B3：不再隐藏 overlay 做屏捕裁剪
/// （屏捕合成全屏，自家 UI 可见即入画；hide 破坏「会话期间 overlay 恒可见」
/// 不变量，是历史窗口回退路径 overlay 永久消失、会话死透的根因）。
/// 主线程纯净性（2026-09-13 性能重构）：async + spawn_blocking——跨进程窗口
/// 查询 + WGC 等帧（≤1s）全部移入 worker 线程；旧实现同步跑主线程，确认期
/// 阻塞消息泵破坏 UI 动画（OverlayWindow.vue:1385「成品图概率性错位」真凶）。
/// 2026-08-31 第二轮优化：hover 预热会话后确认即读帧（不再每次建会话）；
/// PNG 两阶段二进制取回（本命令返回几何 + 缓存，前端再 window_capture_take_png）。
#[tauri::command]
pub async fn window_capture_confirm(
    app: tauri::AppHandle,
) -> Option<WindowCaptureGeom> {
    // app 移进闭包（AppHandle Send，open_settings 先例）；端到端打点（Layer 0）
    let t0 = std::time::Instant::now();
    let r = tauri::async_runtime::spawn_blocking(move || window_capture_confirm_impl(&app))
        .await
        .ok()
        .flatten();
    let dt = t0.elapsed();
    if dt.as_millis() > 200 {
        nlog!("[perf] window_capture_confirm 端到端 {dt:?}（>200ms：WGC 等帧/回退偏慢，已在 worker 不阻塞主线程）");
    }
    r
}

/// 窗口确认实现（app 只用于查窗口/屏/配置快照）：spawn_blocking worker 执行。
fn window_capture_confirm_impl(
    app: &tauri::AppHandle,
) -> Option<WindowCaptureGeom> {
    // D41：点击/Enter 只作为输入事件——目标窗口由后端按点击瞬间光标位置解析
    // （前端不再持有 winHover 几何）。无窗口 → None（前端忽略本次确认）。
    let pt = winext::try_cursor_position()?;
    // 先查窗口（top_window_at_point 本就跳过自家窗口，隐藏与否不影响查询结果）
    let info = winext::top_window_at_point(pt, &own_window_handles(app))?;
    // D41：确认 = hover 结束——先悬挂 hover（不再立即清亮区/边框/标题），再走既有
    // WGC 捕获链（点击瞬间目标/窗口帧重抓语义不变）。
    // D52：亮区保持到结果内容接管——此前在此处立即 clear_hover() 会把 hover hole
    // 清成全暗，而 Result 纹理要等 WGC 重抓+上传后才就位（实测 ~37–43ms 全暗空档，
    // 用户反馈"确认后暗一下"）。现在 hover 状态保持（监听已悬挂、不再更新），由
    // 结果就位后的 Stage(Annotate)（entering_annotate）在同一批命令/同一帧里清 hover
    // + 全屏压暗 + 显示结果；捕获失败/取消走 hover::resume 原样恢复（无状态丢失）。
    crate::hover::suspend();
    nlog!(
        "[window] 点击确认：重抓窗口帧 ({},{}) 光标({},{}) {}x{}",
        info.x, info.y, pt.x, pt.y, info.w, info.h
    );
    // 窗口所在屏缩放：Win11 圆角 = 8 逻辑 px × scale，内缩 1px 后同心圆
    // 半径同步减 1（曲线贴合窗口实际圆角——用户反馈「还有缝隙」的来源）
    let cx = info.x as f64 + info.w as f64 / 2.0;
    let cy = info.y as f64 + info.h as f64 / 2.0;
    let scale = app
        .monitor_from_point(cx, cy)
        .ok()
        .flatten()
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);
    let win = crate::core::types::Rect {
        x: info.x,
        y: info.y,
        width: info.w,
        height: info.h,
    };
    // 色调映射参数包（3.4b 含对比度/饱和度）：窗口成品图映射与快照/保存同档
    // ——读完即释放配置读锁再进 WGC 等帧（≤1s），避免长时间持锁
    let adj = {
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        cfg.tone_adj()
    };
    // 主路径 = WGC 窗口捕获（窗口自身纹理，无遮挡、不含自家窗口，无需隐藏）；
    // 回退 = 原始帧裁剪（不隐藏 overlay，不变量 1 保持，见函数注释）
    let result = crate::core::snapshot::capture_window_png(info.hwnd, win, scale, &adj).or_else(
        |e| {
            nlog!("[window] WGC 窗口捕获失败，回退原始帧裁剪: {e}");
            crate::core::snapshot::capture_window_from_latest(win, scale, &adj)
        },
    );
    match result {
        Ok((_, rect)) => Some(WindowCaptureGeom {
            x: rect.x,
            y: rect.y,
            w: rect.width,
            h: rect.height,
        }),
        Err(e) => {
            nlog!("[window] 重抓窗口成品图失败（回退唤起快照裁剪）: {e}");
            // D41：捕获失败 = 确认未完成 → 恢复 hover 监听（避免悬挂态一直不亮）
            crate::hover::resume();
            None
        }
    }
}

/// 取回窗口成品图二进制 PNG（window_capture_confirm 两阶段第二步）：
/// `tauri::ipc::Response` raw body → 前端 ArrayBuffer → Blob URL。
/// 从 core 暂存克隆（不取走：保存/复制共用同一份，所见即所得——会话收口统一
/// 清空）；暂存为空（confirm 未成功）返回 Err，前端回退快照 canvas 裁剪。
#[tauri::command]
pub fn window_capture_take_png() -> Result<Response, String> {
    let png = crate::core::snapshot::window_take_png().ok_or_else(|| {
        nlog!("[window] 窗口成品图暂存为空（confirm 未成功或会话已收口）");
        "窗口成品图暂存为空".to_string()
    })?;
    Ok(Response::new(png))
}

/// 区域/全屏成品图（确认时调用）：从本次会话**原始帧**（LATEST_FRAMES，FP16
/// 线性 scRGB）按并集物理矩形无损裁剪 PNG——替代从 JPEG 快照裁剪（有损 +
/// 模糊；用户要求：放大缩小时刻保证清晰）。参数为并集坐标系物理像素；
/// free_pts 为自由形状轨迹（任意形状透明判定用，非 free 形状传空）。
/// override_screens（定稿 10.x 4.1；D6 契约统一）：用户处理方式会话覆盖进像素链
/// ——**只收逐屏列表**（单屏即长度 1），每项 `mapped`: true 强制映射（INV）/
/// false 强制直通（PureSdr）/ null 该屏不覆盖；空列表 = 由 plan 的 target 决定（唯一来源）。
/// 返回 **二进制 PNG**（tauri::ipc::Response raw body，前端 ArrayBuffer → Blob
/// URL）：替代 base64 dataURL（+33% 体积 + JSON 序列化 + 前端同步解码——全屏
/// 大图是确认路径传输大头，资源调度原则：传输路径最小化）。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 裁剪家族签名一致（与 crop_region_raw 对齐）
pub async fn crop_region_png(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: String,
    free_pts: Vec<(i32, i32)>,
    override_screens: Option<Vec<crate::core::snapshot::ScreenOverride>>,
) -> Result<Response, String> {
    // 主线程纯净性：配置在 async 层读快照（ToneAdj Copy，读完即释放读锁、不跨
    // await）；重活（裁剪 + 区域映射 + PNG 编码 ~100ms+，见 snapshot.rs 既有
    // t0-t3 阶段打点）移入 spawn_blocking——消除确认期主线程阻塞（UI 动画
    // 错位真凶：前端 WAAPI「先反馈后精修」被同步主线程编码击穿）。
    let adj = {
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        cfg.tone_adj()
    };
    tauri::async_runtime::spawn_blocking(move || {
        crate::core::snapshot::crop_region_png(x, y, w, h, &shape, &free_pts, &adj, override_screens.as_deref())
        .map(Response::new)
    })
    .await
    .map_err(|e| format!("裁剪任务线程异常: {e}"))?
}

/// 选区拖拽期 hole 更新（统一显示管线，2026-09-06）：前端选区变化 rAF 节流
/// invoke——hole 内 hdr_layer 显示 ×1.0、hole 外压暗 ×0.45（§5.1）。
/// None = 全屏压暗（唤醒初始态/取消 hole）。纯 SDR 环境（hdr_layer 未启动）
/// 静默 no-op。参数为屏幕物理坐标（负坐标副屏合法）。
/// shape：亮度还原区形状（0=rect/1=ellipse/2=free 多边形，缺省 0）；points：
/// free 多边形点列（屏幕物理坐标，shape=2 时非空）——一步到位使亮区精确等于
/// 选区形状（椭圆→椭圆、自由形→自由形），不再矩形包围盒回退。
#[tauri::command]
pub fn set_hdr_dim(
    hole: Option<crate::core::types::Rect>,
    shape: Option<u8>,
    points: Option<Vec<[f32; 2]>>,
    gen: u64,
) {
    // S4：选区拖拽 = 连续交互节点（12ms 节流），200ms 节流重断言 overlay 置顶
    crate::window_manager::ensure_overlay_topmost(200);
    crate::hdr_layer::set_dim(hole, shape.unwrap_or(0), points.unwrap_or_default(), gen);
}

/// 标注期 HDR 成品图放置（统一显示管线，2026-09-06）：confirm 后焦点屏 HDR
/// 且 hdr_layer_active 时前端 invoke（前端隐藏 result-wrap <img>，透出本层）——
/// 后端裁剪选区 FP16（crop_region_raw，形状透明同 PNG 成品图口径）上传
/// hdr_layer 前景并按放置 rect 放置（第一阶段直接放置无缩放动画）；**不切标注
/// 态**（保持 Awake 均匀压暗，成品图纹理缩小到位后前端末拍再 hdr_stage_annotate
/// 一次性转模糊，避免背景瞬跳——2026-09-19 完成态过渡）。焦点屏 SDR 时前端走
/// <img> 路径不调本命令。参数为屏幕物理坐标：x/y/w/h = 裁剪（选区）矩形，
/// place_* = 放置矩形（第一阶段 = 选区原位，缩放动画由后续 hdr_result_move
/// 驱动）；tgt_* = **最终显示矩形**（完成态收缩/缩放后的目标位）——跨域提亮
/// 判域基准：内容最终显示在 HDR 屏（scRGB 绝对域）时 SDR 屏块须提亮，与
/// 动画起点（可能仍在 SDR 副屏）无关（2026-09-07 修复：原按 place_* 判域，
/// 选区画在 SDR 屏时误判无 HDR 目标 → 提亮恒不触发）；shape/free_pts 与
/// crop_region_png 同口径；radius = 圆角半径 px（矩形选区传，椭圆/任意形状 0
/// ——形状透明已烘焙在纹理 alpha）。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 裁剪家族签名一致（与 crop_region_png 对齐）
pub async fn hdr_result_place(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: String,
    free_pts: Vec<(i32, i32)>,
    place_x: i32,
    place_y: i32,
    place_w: i32,
    place_h: i32,
    tgt_x: i32,
    tgt_y: i32,
    tgt_w: i32,
    tgt_h: i32,
    radius: f32,
    gen: u64,
) -> Result<(), String> {
    // S4：确认选区 = 离散交互节点，立即重断言 overlay 置顶
    crate::window_manager::ensure_overlay_topmost(0);
    // 主线程纯净性：crop_region_raw（FP16 裁剪）+ boost_sdr_blocks（跨域提亮）
    // 是确认→标注期的 CPU 重活，移入 spawn_blocking；hdr_layer place_result
    // 是 channel push（Sender Send，off-main 安全已实证）。
    // 配置快照在 async 层读（State 非 Send 同步，不进 spawn_blocking 闭包）
    let adj = {
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        cfg.tone_adj()
    };
    tauri::async_runtime::spawn_blocking(move || {
        hdr_result_place_impl(
            &adj, x, y, w, h, &shape, &free_pts, place_x, place_y, place_w, place_h, tgt_x,
            tgt_y, tgt_w, tgt_h, radius, gen,
        )
    })
    .await
    .map_err(|e| format!("HDR 放置任务线程异常: {e}"))?
}

/// 改映射方式重映射（2026-10-19·主工具栏 [全映射▾] 处理后）：处理方式/强制类型
/// 切换后前端 invoke——用 place 时缓存的原始帧（pre-boost）+ 用户覆盖重跑与导出
/// 同源 tonemap，更新 hdr_layer result_sdr（t3）。迁移后前端 <img> 恒隐藏，旧
/// 「crop_region_png → img blob」重映射链路死路——显示真源 = result_sdr，必须在
/// 后端显示管线层重映射（层级教训·f96f919f 同类）。**返回 bool**：true=已下发
/// 重映射；false=无缓存/无显示层（纯 SDR 环境），前端保持原预览零回归。
/// **D6 契约统一（2026-12-13）**：唯一入参 = `override_screens` 逐屏列表
/// （单屏即长度 1），逐屏按 `mapped` 应用；整帧布尔参数已删（前后端均无此字段），
/// 后端不再有单屏特判分支。
#[tauri::command]
pub async fn hdr_result_remap(
    app: tauri::AppHandle,
    override_screens: Option<Vec<crate::core::snapshot::ScreenOverride>>,
    gen: Option<u64>,
) -> Result<bool, String> {
    // 配置快照在 async 层读（State 非 Send 同步，不进 spawn_blocking 闭包）
    let adj = {
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        cfg.tone_adj()
    };
    tauri::async_runtime::spawn_blocking(move || -> Result<bool, String> {
        let d48_t0 = std::time::Instant::now();
        // 竞态根治（2026-12-09·改号取代固定等待）：放置命令与其后的 remap 是两条
        // 独立异步命令，remap 常早到 ~20ms（旧实现轮询等 200ms——固定等待，用户不
        // 接受的补丁形态）。现在 remap 携带**会话代际**：原始帧缓存还没落地 →
        // 暂存"本次覆盖"，由 `place_frame_display` 在建映射纹理时按同一代际应用；
        // 代际不同（上一条链的迟到 remap）直接丢弃。确定性来自顺序+号，不靠等。
        let cache = PLACED_RAW.lock().unwrap();
        // D3 内容身份校验：只有本会话放置的帧可用于本次 remap；上一场/上一次捕获
        // 残留（即使物理清空被绕过）一律按"还没放置"处理 → 走暂存路径，
        // 绝不会拿旧帧 tonemap 出 result_sdr（那会在切 SDR 预览时闪旧画面）。
        let stale_session = cache
            .as_ref()
            .map(|c| !cache_belongs_to_current_session(c.id))
            .unwrap_or(false);
        if stale_session {
            nlog!(
                "[remap] 原始帧缓存属上一场/上一次捕获（session={} ≠ 当前 {}）→ 视为未放置",
                cache.as_ref().map(|c| c.id.session).unwrap_or(0),
                current_session()
            );
        }
        let Some(c) = cache.as_ref().filter(|_| !stale_session) else {
            drop(cache);
            let seq = gen.unwrap_or(0);
            *PENDING_REMAP.lock().unwrap() = Some((seq, override_screens));
            nlog!(
                "[remap] 早于放置到达（gen={seq}）→ 暂存覆盖，随放置同代际挂接"
            );
            return Ok(true);
        };
        // D48：同内容同覆盖的重复 remap 直接跳过（结果纹理逐字节相同）。锁串行化
        // 并发重复请求，避免两条线程同时判定未命中后各算一遍。
        let key = SdrRemapKey {
            content: c.id,
            adj,
            overrides: override_screens.clone(),
            partial: false,
        };
        let mut last = LAST_SDR_REMAP.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() == Some(&key) {
            nlog!(
                "[remap] 相同映射覆盖已在位（session={} capture={}）→ 跳过重复重映射",
                c.id.session,
                c.id.capture
            );
            return Ok(true);
        }
        let Some((img, eff)) = build_mapped_display_ex(&c.data, c.w, c.h, c.src_x, c.src_y, &adj, override_screens.as_deref()) else {
            nlog!("[remap] 纯 HDR 拓扑 + SDR 内容：无 SDR 映射纹理可更新，跳过");
            return Ok(false);
        };
        let d48_t_map = d48_t0.elapsed();
        // 标注锚定不随映射模式变（不变量：标注只 ×anchor·不套底图映射参数·anchor 是
        // 显示域属性·由 place_frame_display 装配时无条件经 set_anno_sdr_white 下发并存
        // 于 hdr_layer）——remap 仅换 result_sdr，ResultSdr 臂 recompose 用存储的
        // anno_sdr_white + 新 result_sdr 在位状态重算 anchor（域判定
        // sdr_preview && result_sdr.is_some 自动更新）·无需在此重下发。
        crate::hdr_layer::remap_sdr(img);
        // D50：键登记本次**实际生效**的映射决定（判定/覆盖收敛结果）——与放置期
        // 登记的生效键同口径，同义覆盖（判定结论=覆盖值）直接命中跳过。
        *last = Some(SdrRemapKey {
            overrides: Some(eff),
            ..key
        });
        drop(last);
        if crate::d48_log_on() {
            nlog!(
                "[d48][remap] hdr_result_remap {}x{} 映射 {:.2}ms + 下发 {:.2}ms = {:.2}ms",
                c.w,
                c.h,
                d48_t_map.as_secs_f64() * 1000.0,
                d48_t0.elapsed().saturating_sub(d48_t_map).as_secs_f64() * 1000.0,
                d48_t0.elapsed().as_secs_f64() * 1000.0,
            );
        }
        nlog!(
            "[remap] 改映射方式重映射已下发（逐屏 {} 项：{}）",
            override_screens.as_deref().map(|s| s.len()).unwrap_or(0),
            override_screens
                .as_deref()
                .map(screen_overrides_desc)
                .unwrap_or_else(|| "无覆盖（判定口径）".to_string()),
        );
        Ok(true)
    })
    .await
    .map_err(|e| format!("重映射任务线程异常: {e}"))?
}

/// 逐屏覆盖的可观测描述（日志用，不参与判定）：`屏(mon_x,mon_y)=true/false/null[+partial]`。
fn screen_overrides_desc(screens: &[crate::core::snapshot::ScreenOverride]) -> String {
    screens
        .iter()
        .map(|s| {
            format!(
                "屏({},{}):{}{}",
                s.mon_x,
                s.mon_y,
                match s.mapped {
                    Some(true) => "true(映射)",
                    Some(false) => "false(直通)",
                    None => "null(不覆盖)",
                },
                if s.partial { "+partial" } else { "" },
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 部分映射完成态显示层混合渲染（2026-10-19·组合矩阵补全）：与保存/预览链同源
/// （crop_region_raw + rasterize_mask + gated_kind_core(partial=true) +
/// tonemap_partial_masked）→ 线性 SDR 0~1 f16 → remap_sdr 投 result_sdr（t3）——
/// 前端切 SDR 预览后即时可见。根因：region_masked_png 返回 PNG → 前端 Blob URL
/// 投 <img>，NLS_HDR_ANNO 门控开后 <img> 恒隐藏 → 部分映射完成/改类型画面不变
/// （实机反馈）；显示真源是 hdr_layer 显示层，必须在显示管线层混合（层级教训）。
/// **D6 契约统一（2026-12-13）**：唯一入参 = `override_screens` 逐屏列表，
/// partial 屏由列表项 `{mapped:true, partial:true}` 承载（单屏即长度 1）；整帧
/// 布尔参数已删。
/// override_screens（跨屏逐屏部分映射合并 2026-11-07）：逐屏三态 + partial 标志，
/// 与保存/取色同走 tonemap_partial_masked 逐屏 carve 门控（None = 旧整图语义）。
#[allow(clippy::too_many_arguments)] // 裁剪家族签名一致 + 跨屏逐屏覆盖
#[tauri::command]
pub async fn hdr_result_partial(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shapes: Vec<crate::core::save::MaskShape>,
    override_screens: Option<Vec<crate::core::snapshot::ScreenOverride>>,
) -> Result<bool, String> {
    // 配置快照在 async 层读（State 非 Send 同步，不进 spawn_blocking 闭包）
    let cfg = app.state::<crate::core::config::ConfigState>().read();
    let adj = cfg.tone_adj();
    tauri::async_runtime::spawn_blocking(move || -> Result<bool, String> {
        let t0 = std::time::Instant::now();
        let raw = crate::core::snapshot::crop_region_raw(x, y, w, h, "rect", &[])?;
        let mask = crate::core::save::rasterize_mask(w as u32, h as u32, &shapes);
        // 决议与 region_masked_png 同源（partial=true 跳过设置层名单）
        let (kind, _path) = crate::core::save::gated_kind_core(
            &raw.data, x, y, w, h, &[], Some(&cfg), true,
        );
        // 跨屏逐屏部分映射合并（2026-11-07）：透传 override_screens——全映射屏整片映射、
        // 全不映射屏整片直通、仅 partial 屏参与掩膜 carve（None = 旧整图语义，单屏零回归）。
        let linear = crate::core::save::tonemap_partial_masked(
            &raw, x, y, w, h, &mask, &adj, Some(kind), override_screens.as_deref(),
        );
        // 标注锚定不随部分映射变（不变量：标注只 ×anchor·不套 mask/INV/×k 等底图映射
        // 参数——旧 mode 3「mask 内 INV 外 ×k」正是已撤销的分段直通）：anchor 是显示域
        // 属性·由 place_frame_display 装配时无条件经 set_anno_sdr_white 下发并存于
        // hdr_layer；此处仅换 result_sdr，ResultSdr 臂 recompose 用存储的
        // anno_sdr_white 重算 anchor·无需在此重下发（混合拓扑下 recompose 会按 SDR 屏
        // 区域在两域值间逐像素选值·属同一不变量的域判定·非映射参数分段）。
        crate::hdr_layer::remap_sdr(crate::hdr_layer::Fp16Img::from_f16(
            linear, w, h,
        ));
        // D48：部分映射结果登记为「partial」键——普通 hdr_result_remap 即使覆盖
        // 列表相同也不能复用（掩膜 carve 结果不同），只用于避免同键重复计算。
        {
            let cache = PLACED_RAW.lock().unwrap();
            if let Some(c) = cache.as_ref() {
                *LAST_SDR_REMAP.lock().unwrap_or_else(|e| e.into_inner()) = Some(SdrRemapKey {
                    content: c.id,
                    adj,
                    overrides: override_screens.clone(),
                    partial: true,
                });
            }
        }
        crate::nlog!(
            "[hdrplace] 部分映射显示层混合已下发（{} 区域·{}·{}ms）",
            shapes.len(),
            kind.desc(),
            t0.elapsed().as_millis()
        );
        Ok(true)
    })
    .await
    .map_err(|e| format!("部分映射显示层渲染线程异常: {e}"))?
}

/// HDR 成品图放置实现（纯业务、无 app）：spawn_blocking worker 执行，主线程零阻塞。
#[allow(clippy::too_many_arguments)] // 与命令层 1:1 透传签名（见 hdr_result_place）
fn hdr_result_place_impl(
    adj: &crate::core::hdr::tonemap::ToneAdj,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    place_x: i32,
    place_y: i32,
    place_w: i32,
    place_h: i32,
    tgt_x: i32,
    tgt_y: i32,
    tgt_w: i32,
    tgt_h: i32,
    radius: f32,
    gen: u64,
) -> Result<(), String> {
    let d48_t0 = std::time::Instant::now();
    let raw = crate::core::snapshot::crop_region_raw(x, y, w, h, shape, free_pts)?;
    if crate::d48_log_on() {
        nlog!(
            "[d48][place] crop_region_raw {}x{} {:.2}ms",
            w,
            h,
            d48_t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    // 2.1a：选区形状 → u8（绿框描边判别；与 set_hdr_dim 的 shape 编码同口径）
    let shape_code: u8 = match shape {
        "ellipse" => 1,
        "free" => 2,
        _ => 0,
    };
    nlog!(
        "[hdrplace] 选区 FP16 裁剪 {w}x{h}（{shape}，f16 {} MB）→ 放置 {}x{}+({},{}) 半径 {radius}（保持 Awake，末拍再切 Annotate）",
        raw.data.len() * 2 / 1024 / 1024,
        place_w,
        place_h,
        place_x,
        place_y
    );
    // 2.1b：mapped SDR tonemap + 跨域提亮 + place_result 三步走共享 helper（选区/
    // 窗口两路同口径·严禁双份）；src = 选区裁剪原点 (x,y)。
    place_frame_display(
        raw.data, w, h, x, y, adj, place_x, place_y, place_w, place_h, tgt_x, tgt_y, tgt_w,
        tgt_h, radius, shape_code, gen,
    )
}

/// 改映射方式重映射源缓存（2026-10-19）：place 时存原始帧（**pre-boost**——mapped
/// 显示口径 = 与导出一致不 boost，见 place_frame_display 注释）供 hdr_result_remap
/// 重跑 tonemap。选区/窗口两路统一（都经 place_frame_display）。仅保存最新一次
/// 放置（新会话覆盖旧缓存）。
/// D3：内容身份——缓存属于「哪一场会话 / 第几次捕获」。缓存跨会话/跨重选复用
/// 就是「切到 SDR 预览闪上一次热键唤醒时画面」的根因，身份不匹配一律作废。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentId {
    session: u64,
    capture: u64,
}

/// 会话/捕获周期序号：dismiss 或回编辑态时递增，旧缓存结构性失配（不靠时序）。
static SESSION_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static CAPTURE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn current_session() -> u64 {
    SESSION_SEQ.load(std::sync::atomic::Ordering::SeqCst)
}

fn new_content_id() -> ContentId {
    ContentId {
        session: current_session(),
        capture: CAPTURE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1,
    }
}

/// 缓存身份是否属于当前会话（remap 消费前校验；纯比较，单测覆盖）。
fn cache_belongs_to_current_session(id: ContentId) -> bool {
    id.session == current_session()
}

/// 会话收尾 / 回编辑态：旧原始帧缓存与早到覆盖暂存一起作废（号前进 + 物理清空双保险）。
fn invalidate_placed_content() {
    SESSION_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    *PLACED_RAW.lock().unwrap() = None;
    *PENDING_REMAP.lock().unwrap() = None;
    *LAST_SDR_REMAP.lock().unwrap() = None;
}

struct PlacedRawCache {
    id: ContentId,
    data: Vec<half::f16>,
    w: i32,
    h: i32,
    src_x: i32,
    src_y: i32,
}

static PLACED_RAW: std::sync::Mutex<Option<PlacedRawCache>> = std::sync::Mutex::new(None);

/// D48：显示链 result_sdr 重映射去重键——内容身份 + 色调参数 + 逐屏覆盖（+是否
/// 部分映射掩膜）。全屏确认时前端会在 `region_resolve` 与 place 完成两处各发一次
/// `hdr_result_remap`（同内容同覆盖），旧实现每次重跑 build_mapped_display（含全图
/// 内容识别，~17ms）+ 上传 39MB ResultSdr（~12ms，渲染线程同步）→ 全屏确认多付
/// 一段重复延迟，且动画期间到达的那次还会导致收口后再补一帧内容更新。
/// 相同键已在位 = 结果纹理逐字节相同 → 直接跳过（返回 true，调用方语义不变）。
#[derive(Debug, Clone, PartialEq)]
struct SdrRemapKey {
    content: ContentId,
    adj: crate::core::hdr::tonemap::ToneAdj,
    overrides: Option<Vec<crate::core::snapshot::ScreenOverride>>,
    partial: bool,
}

static LAST_SDR_REMAP: std::sync::Mutex<Option<SdrRemapKey>> = std::sync::Mutex::new(None);

/// 早到的映射覆盖（2026-12-09 竞态根治）：remap 先于放置到达时暂存
/// (会话代际, override_screens 逐屏列表)；`place_frame_display` 在同一次
/// 放置里按同一代际应用，代际不同即丢弃。取代旧的 200ms 轮询等待。
/// **D6**：整帧布尔单值已删，列表长度 1 即单屏。
type PendingRemap = (u64, Option<Vec<crate::core::snapshot::ScreenOverride>>);
static PENDING_REMAP: std::sync::Mutex<Option<PendingRemap>> = std::sync::Mutex::new(None);

/// 构建显示用 mapped SDR 映射纹理（2026-10-19 抽自 place_frame_display mapped 段·
/// 选区/窗口两路共享·严禁双份）：与导出**同一 mapper**（tonemap_fp16_frame /
/// 同口径函数 → 线性 SDR 0~1）产出的映射纹理——hdr_layer PS 落 SDR 屏区域/SDR
/// 预览时采此纹理，与导出 PNG 逐像素一致。仅当拓扑存在 SDR 屏（成品图可能被拖
/// 到 SDR 屏）**或**源内容为 HDR（Bug B 第二行 SDR 预览）时才建，否则 None（纯
/// HDR 拓扑 + SDR 内容零额外开销）。
/// `override_screens`（D6）：唯一覆盖入参——逐屏列表，单屏即长度 1；逐屏按
/// `mapped` 应用，未命中屏回退内容识别（fallback_kind=None）。
/// 返回：mapped SDR 映射纹理（线性 SDR 0~1 FP16）——None = 纯 HDR 拓扑 + SDR 内容
/// （无 SDR 屏可落·零额外开销）。**不再**返回标注映射参数（问题二：标注锚定与底图
/// 映射解耦——标注不套 INV/×k/cs/sh/mask，只 ×显示域 anchor；anchor 由
/// place_frame_display 经 set_anno_sdr_white 下发，混合拓扑下 recompose 按 SDR 屏区域
/// 逐像素在两域值间选值·见 compose `InSdrRegion`）。
#[allow(clippy::too_many_arguments)] // 显示链映射家族签名一致（override_screens 逐屏覆盖·与导出链对齐）
/// D50：构建显示用 mapped SDR 映射纹理，并返回**实际生效**的逐屏映射决定（按
/// display_num 升序，含相交 SDR 屏 mapped=false）。显示链用它与前端随后下发的
/// 同义覆盖比较：判定结论与覆盖一致时直接跳过重建，不再重复全图内容识别 +
/// 39MB 上传（全屏确认前奏里省 ~18ms 识别 + ~12ms 上传）。
fn build_mapped_display_ex(
    data: &[half::f16],
    w: i32,
    h: i32,
    src_x: i32,
    src_y: i32,
    adj: &crate::core::hdr::tonemap::ToneAdj,
    override_screens: Option<&[crate::core::snapshot::ScreenOverride]>,
) -> Option<(
    crate::hdr_layer::Fp16Img,
    Vec<crate::core::snapshot::ScreenOverride>,
)> {
    let mons = crate::core::sys::monitors::enumerate();
    let (cx, cy) = (src_x + w / 2, src_y + h / 2);
    // 屏选择（2026-10-28 语义订正）：首个相交 HDR 屏优先（与 anno_map_for 同口径；
    // 全部相交屏皆 SDR 才回落中心屏）——旧实现只看中心点，SDR+HDR 时中心落 SDR
    // 屏 → is_hdr=false → 标注整张 k=1，HDR 那半边漏映射。
    let src = mons
        .iter()
        .find(|m| {
            let r = m.rect;
            m.hdr.is_hdr
                && src_x < r.x + r.width
                && src_x + w > r.x
                && src_y < r.y + r.height
                && src_y + h > r.y
        })
        .or_else(|| {
            mons.iter().find(|m| {
                let r = m.rect;
                cx >= r.x && cx < r.x + r.width && cy >= r.y && cy < r.y + r.height
            })
        });
    // is_hdr：源屏（首个相交 HDR 屏优先·否则中心屏）是否 HDR——决定是否有 SDR 屏
    // 可落映射纹理（下方 None 守卫）。标注锚定已解耦（不在此算 ws/k/lut·见函数 doc）。
    let is_hdr = src.map(|m| m.hdr.is_hdr).unwrap_or(false);
    if !(mons.iter().any(|m| !m.hdr.is_hdr) || is_hdr) {
        return None;
    }
    // 底图 mapped（逐屏块级·2026-10-25 跨屏逐屏映射 §B）：**复用导出链块级核心
    // map_blocks_to_linear**——显示链与保存链由同一份代码产出线性 SDR 0~1 FP16，
    // 从构造上杜绝两条链色彩口径分裂（风险1 生死线，优于事后断言对齐）；逐屏
    // INV/PureSdr 由 `override_screens` 列表给出（单屏 = 长度 1）。
    // data 为 RGBA f16（步长 4）选区帧切片、src_x/src_y = 选区并集原点（定位各
    // 像素所属屏）——与 region_tonemap_to_linear 完全同参同源。
    let mut effective: Vec<crate::core::snapshot::ScreenOverride> = Vec::new();
    let mapped = crate::core::snapshot::map_blocks_to_linear_ex(
        data,
        w as u32,
        h as u32,
        src_x,
        src_y,
        adj,
        None,
        override_screens,
        Some(&mut effective),
    );
    Some((crate::hdr_layer::Fp16Img::from_f16(mapped, w, h), effective))
}

/// 显示域 SDR 白（nits·问题二标注锚定单一真源消费点）：选区/src 矩形相交的**首个
/// HDR 屏**的 sdr_white_nits；无相交 HDR 屏回落 80.0（系统默认 SDR 白·anchor 中性
/// 1.0）。与 build_mapped_display / gated_kind_core 的「首个相交 HDR 屏优先」屏选择
/// 同口径。读 monitors::enumerate（问题三接入后台轮询原子缓存后此处零延迟读缓存）。
pub(crate) fn display_sdr_white(src_x: i32, src_y: i32, w: i32, h: i32) -> f32 {
    crate::core::sys::monitors::enumerate()
        .iter()
        .find(|m| {
            let r = m.rect;
            m.hdr.is_hdr
                && src_x < r.x + r.width
                && src_x + w > r.x
                && src_y < r.y + r.height
                && src_y + h > r.y
        })
        .map(|m| m.hdr.sdr_white_nits)
        .unwrap_or(80.0)
}

/// 显示链路共享放置（2.1b 抽自 hdr_result_place_impl·选区/窗口两路复用·严禁双份）：
/// 把一个 raw scRGB FP16 帧（形状/圆角透明已烘焙 alpha）放到 hdr_layer 前景——
/// mapped SDR 屏 tonemap + 跨域提亮 + place_result 三步口径统一。
/// data/w/h = 帧数据与尺寸；src_x/src_y = 帧在屏幕并集的原点（跨域提亮定位 SDR
/// 屏块 + mapped 源屏判定）；place_*/tgt_* = 放置/最终目标 rect；shape = 绿框描边判别。
#[allow(clippy::too_many_arguments)] // 与放置家族签名一致
fn place_frame_display(
    mut data: Vec<half::f16>,
    w: i32,
    h: i32,
    src_x: i32,
    src_y: i32,
    adj: &crate::core::hdr::tonemap::ToneAdj,
    place_x: i32,
    place_y: i32,
    place_w: i32,
    place_h: i32,
    tgt_x: i32,
    tgt_y: i32,
    tgt_w: i32,
    tgt_h: i32,
    radius: f32,
    shape: u8,
    gen: u64,
) -> Result<(), String> {
    let d48_t0 = std::time::Instant::now();
    // A′（2026-09-25 WYSIWYG 根治）：为 SDR 屏显示准备与导出**同一 mapper**
    // （tonemap_fp16_frame → 线性 SDR 0~1）产出的映射纹理；hdr_layer PS 落 SDR
    // 屏区域时采此纹理，与导出 PNG 逐像素一致。仅当拓扑存在 SDR 屏（成品图
    // 可能被拖到 SDR 屏）时才建，纯 HDR 屏零额外开销。用 **pre-boost** data（跨域
    // 提亮只服务 HDR 屏直出，SDR 屏显示要与导出口径一致 = 不 boost）。
    // 2026-10-19：mapped 构建段抽为 build_mapped_display（选区/窗口/重映射三路
    // 共享·严禁双份）；放置初始口径 = 无覆盖（判定）。
    // 2026-12-09：若本次放置之前有**同代际**的 remap 先到（用户已选处理方式），
    // 直接按它建映射纹理——覆盖优先于初始判定，且不靠任何等待。
    let pending = {
        let mut g = PENDING_REMAP.lock().unwrap();
        match g.as_ref() {
            Some((seq, _)) if *seq == gen => g.take(),
            _ => {
                *g = None; // 异代际（上一条链的迟到 remap）：丢弃，防串场
                None
            }
        }
    };
    let screens_pending = match &pending {
        Some((seq, screens)) => {
            nlog!("[remap] 应用暂存的映射覆盖（gen={seq}，随放置一起生效）");
            screens.clone()
        }
        None => None,
    };
    let content_id = new_content_id();
    // D50：原始帧缓存 clone（11~12ms，仅服务后续 remap）与 mapped 构建（全图内容
    // 识别 + 拷贝，~20ms）互不依赖、同为只读 data → 并行，确认前奏少付一份 clone
    // 时间（克隆结果随后落 PLACED_RAW；boost 才就地改 data，顺序不变）。
    let (mapped_built, cache_data) = std::thread::scope(|sc| {
        let cloned = sc.spawn(|| data.clone());
        let built = build_mapped_display_ex(
            &data,
            w,
            h,
            src_x,
            src_y,
            adj,
            screens_pending.as_deref(),
        );
        let cloned = cloned.join().unwrap_or_default();
        (built, cloned)
    });
    let (mapped_img, mapped_effective) = match mapped_built {
        Some((img, eff)) => (Some(img), Some(eff)),
        None => (None, None),
    };
    let d48_t_map = d48_t0.elapsed();
    // D50：记录本次放置**实际生效**的逐屏映射决定（判定/覆盖收敛后的结果）——
    // 随后前端下发的同义覆盖（如纯 SDR 内容判定的 no-map 覆盖）与本键相等即跳过
    // 重建/上传；仅在真有映射纹理时登记（None 保持原返回语义）。
    if let Some(eff) = mapped_effective {
        *LAST_SDR_REMAP.lock().unwrap_or_else(|e| e.into_inner()) = Some(SdrRemapKey {
            content: content_id,
            adj: *adj,
            overrides: Some(eff),
            partial: false,
        });
    }
    // 标注锚定 SDR 白**无条件下发**（不变量：标注只 ×anchor·根修「HDR 全不映射标注过低」）：
    // anchor 是显示域属性·不依赖 mapped 是否在位——mapped=None（纯 HDR 拓扑 + SDR
    // 内容·正是用户「全不映射过低」场景）时 base=raw（HDR 域）仍须 × white_scale，
    // 故绝不能 gated on mapped。display_sdr_white 读首个相交 HDR 屏 SDR 白（无则 80·
    // anchor 中性 1.0）。通道 FIFO：SetAnnoSdrWhite 先于 Result 处理·放置即联动。
    crate::hdr_layer::set_anno_sdr_white(display_sdr_white(src_x, src_y, w, h));
    // 改映射方式重映射源缓存（2026-10-19）：mapped 用 pre-boost 原始帧（与导出
    // 一致），boost 就地改 data 前先存，供 hdr_result_remap 重跑 tonemap。
    *PLACED_RAW.lock().unwrap() = Some(PlacedRawCache {
        id: content_id,
        data: cache_data,
        w,
        h,
        src_x,
        src_y,
    });
    let d48_t_clone = d48_t0.elapsed();
    // 跨域提亮（2026-09-06 显示链路，2026-09-07 判域修正）：SDR 屏块内容
    // （0~1 显示参考域，1.0=80 nits）直出 HDR 屏（scRGB 绝对域，SDR
    // 白=sdr_white_nits）会暗 sdr_white/80 倍——按**最终显示目标**（tgt_*，
    // 完成态收缩到焦点屏后的 rect 涉及的 HDR 屏）增益，与 JXR 路径
    // jxr_sdr_balance 同口径。place_*（动画起点选区原位）可能在 SDR 副屏
    // 上，与内容实际显示位置无关——按 place_* 判域会误得 gain=1（用户
    // 反馈：主屏唤起截副屏 SDR 内容放到主屏后暗到看不清）。boost 仍按源
    // 帧原点 (src_x,src_y) 定位 SDR 屏块（HDR 屏块不动——其数据已在绝对亮度域）。
    let gain = crate::core::save::cross_domain_gain(tgt_x, tgt_y, tgt_w, tgt_h);
    if gain > 1.0 {
        crate::core::save::boost_sdr_blocks(&mut data, w as usize, h as usize, src_x, src_y, gain);
        nlog!("[hdrplace] SDR 屏块跨域提亮 ×{gain:.2}（目标 HDR 屏 SDR 白点对齐）");
    }
    let d48_t_boost = d48_t0.elapsed();
    let img = crate::hdr_layer::Fp16Img::from_f16(data, w, h);
    // 完成态过渡（问题④/⑥）：**不在放置瞬间切 Annotate**——那会让背景立即全屏
    // 压暗模糊，而成品图纹理还在逐拍缩小（用户反馈的瞬跳感）。改为保持 Awake
    // （均匀压暗，hole 已由前端在进 HDR 路径时清除），纹理缩小到位后前端末拍再
    // hdr_stage_annotate 一次性转模糊（收缩→定格→虚化，与 SDR <img> 路径
    // onfinish 切 Annotate 同口径）。
    crate::hdr_layer::place_result(
        img,
        mapped_img,
        crate::core::types::Rect {
            x: place_x,
            y: place_y,
            width: place_w,
            height: place_h,
        },
        radius.max(0.0),
        shape,
        gen,
    );
    let d48_t_place = d48_t0.elapsed();
    // 收尾补挂（同一条竞态的另一半）：remap 也可能在**本次 place 执行期间**才到
    // （实机实证 09:30:17.017：place 已在跑，remap 读 PLACED_RAW 仍是 None 而暂存）。
    // 这里在 PLACED_RAW 落定后再查一次同代际的暂存——两个检查点覆盖"place 之前 /
    // place 期间"两种时序，place 之后到达的 remap 直接走正常路径（缓存已在位）。
    let late = {
        let mut g = PENDING_REMAP.lock().unwrap();
        match g.as_ref() {
            Some((seq, _)) if *seq == gen => g.take(),
            _ => None,
        }
    };
    if let Some((seq, screens)) = late {
        let cache = PLACED_RAW.lock().unwrap();
        let mut last = LAST_SDR_REMAP.lock().unwrap_or_else(|e| e.into_inner());
        let key = cache.as_ref().map(|c| SdrRemapKey {
            content: c.id,
            adj: *adj,
            overrides: screens.clone(),
            partial: false,
        });
        if key.is_some() && *last == key {
            // D48：同一覆盖已在本次放置的初始映射中生效 → 无需重算/重传。
            nlog!("[remap] 放置期间到达的覆盖与当前映射相同（gen={seq}）→ 无需重映射");
        } else {
            let rebuilt = cache.as_ref().and_then(|c| {
                build_mapped_display_ex(
                    &c.data,
                    c.w,
                    c.h,
                    c.src_x,
                    c.src_y,
                    adj,
                    screens.as_deref(),
                )
            });
            match rebuilt {
                Some((img, eff)) => {
                    nlog!("[remap] 放置期间到达的覆盖补挂（gen={seq}·用户覆盖生效）");
                    crate::hdr_layer::remap_sdr(img);
                    if let Some(k) = key {
                        // D50：键登记实际生效决定（同义覆盖再到达可直接跳过）。
                        *last = Some(SdrRemapKey {
                            overrides: Some(eff),
                            ..k
                        });
                    }
                }
                None => nlog!("[remap] 放置期间到达的覆盖无法重建映射纹理（gen={seq}）→ 跳过"),
            }
        }
    }
    if crate::d48_log_on() {
        nlog!(
            "[d48][place] place_frame_display {}x{} 总 {:.2}ms = 映射 {:.2} + 原始帧缓存clone {:.2} + 跨域提亮 {:.2} + place_result 入队 {:.2} + 尾巴 {:.2}",
            w,
            h,
            d48_t0.elapsed().as_secs_f64() * 1000.0,
            d48_t_map.as_secs_f64() * 1000.0,
            (d48_t_clone - d48_t_map).as_secs_f64() * 1000.0,
            (d48_t_boost - d48_t_clone).as_secs_f64() * 1000.0,
            (d48_t_place - d48_t_boost).as_secs_f64() * 1000.0,
            d48_t0.elapsed().saturating_sub(d48_t_place).as_secs_f64() * 1000.0,
        );
    }
    Ok(())
}

/// 标注元素列下发（2.2·主线B）：前端每次标注变更 invoke——els 转 hdr_layer
/// 窗口线程经 D2D1 绘入离屏 FP16 靶（PSMain t5 合成）。**返回 bool**：true=已下发。
/// 2.5 后无门控早退（compose 唯一路）。
/// els 坐标为成品图物理像素（与前端 AnnoEl 同系）。
/// 2.2-d：`selected_id`/`hover_id` = 选中/悬停候选元素 id（前端 camelCase selectedId/hoverId），
/// 后端据此在 t5 垫画高亮光晕（6 图形工具）。
/// 2.2(e)：`disp_scale` = 前端 dispScale（画布显示比例·compose UI 覆盖线宽反补偿）。
/// 2.3：`caret` = 文字输入光标矩形（UI 覆盖层闪烁竖线·None = 非输入期/隐藏相位）。
/// 2.5：`eraser` = 橡皮擦指示器（UI 覆盖层空心圆环·None = 非橡皮擦工具/不可见）。
#[tauri::command]
pub fn hdr_anno_place(
    els: Vec<crate::anno_d2d::AnnoEl>,
    selected_id: Option<i64>,
    hover_id: Option<i64>,
    disp_scale: Option<f32>,
    caret: Option<crate::anno_d2d::CaretRect>,
    eraser: Option<crate::anno_d2d::EraserRing>,
) -> bool {
    crate::hdr_layer::place_anno(
        els,
        selected_id,
        hover_id,
        disp_scale.unwrap_or(1.0),
        caret,
        eraser,
    );
    true
}

/// 窗口模式 HDR 成品图放置（2.1b·主线B）：窗口截图确认后前端 invoke——读取
/// WINDOW_FRAME_TAKE 暂存的窗口重抓 f16 帧（点击瞬间 WGC 重抓·窗口局部·抗遮挡·
/// raw scRGB 线性），走与选区路径同一显示口径（place_frame_display 共享）上传
/// hdr_layer 前景。**返回 bool**：2.5 门控退役后恒 true=已放置（前端隐藏 <img>
/// 透出本层·走 hdr 收缩动画）。
/// 窗口恒 rect（shape=0）。参数为屏幕物理坐标：x/y = 窗口帧在并集的原点（跨域提亮
/// 定位 + mapped 源屏判定）；place_* = 放置 rect（初始 = 窗口原位·缩放动画由
/// hdr_result_move 驱动）；tgt_* = 最终显示 rect（跨域提亮判域基准）；radius = 圆角 px。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 与放置家族签名一致
pub async fn hdr_window_place(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    place_x: i32,
    place_y: i32,
    place_w: i32,
    place_h: i32,
    tgt_x: i32,
    tgt_y: i32,
    tgt_w: i32,
    tgt_h: i32,
    radius: f32,
) -> Result<bool, String> {
    // S4：窗口确认 = 离散交互节点，立即重断言 overlay 置顶
    crate::window_manager::ensure_overlay_topmost(0);
    // 主线程纯净性：窗口帧 f16 克隆 + mapped tonemap + boost 是 CPU 重活，移入
    // spawn_blocking；place_result 是 channel push（off-main 安全，同 hdr_result_place）。
    // 配置快照在 async 层读（State 非 Send 同步，不进 spawn_blocking 闭包）
    let adj = {
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        cfg.tone_adj()
    };
    tauri::async_runtime::spawn_blocking(move || {
        hdr_window_place_impl(
            &adj, x, y, place_x, place_y, place_w, place_h, tgt_x, tgt_y, tgt_w, tgt_h, radius,
        )
    })
    .await
    .map_err(|e| format!("窗口 HDR 放置任务线程异常: {e}"))?
}

/// 窗口模式 HDR 放置实现（纯业务、无 app）：spawn_blocking worker 执行，主线程零阻塞。
#[allow(clippy::too_many_arguments)] // 与命令层 1:1 透传签名（见 hdr_window_place）
fn hdr_window_place_impl(
    adj: &crate::core::hdr::tonemap::ToneAdj,
    x: i32,
    y: i32,
    place_x: i32,
    place_y: i32,
    place_w: i32,
    place_h: i32,
    tgt_x: i32,
    tgt_y: i32,
    tgt_w: i32,
    tgt_h: i32,
    radius: f32,
) -> Result<bool, String> {
    // 2.5 Slice 2 窗口门控退役：不再判 NLS_HDR_WINDOW（恒 true）·恒走 hdr_layer。
    // 读取窗口重抓暂存帧（点击瞬间 WGC 重抓·窗口局部 scRGB FP16·raw 未 tonemap）；
    // Arc 共享 → 克隆出可变副本供 boost（窗口帧 ~8MB 级·一次性 memcpy·sub-ms）。
    let (frame, fw, fh) = crate::core::snapshot::window_frame_take()
        .ok_or("无窗口帧暂存（窗口未确认或已收口）")?;
    let data = frame.data.clone();
    let (w, h) = (fw as i32, fh as i32);
    nlog!(
        "[hdrwinplace] 窗口帧 f16 {w}x{h}（{} MB）→ 放置 {}x{}+({},{}) 半径 {radius}",
        data.len() * 2 / 1024 / 1024,
        place_w,
        place_h,
        place_x,
        place_y
    );
    // 窗口恒 rect（shape=0）；显示口径与选区路径统一（place_frame_display 共享）。
    place_frame_display(
        data, w, h, x, y, adj, place_x, place_y, place_w, place_h, tgt_x, tgt_y, tgt_w, tgt_h,
        radius, 0, 0,
    )?;
    Ok(true)
}

/// 完成态成品图放置更新（统一显示管线，2026-09-06）：滚轮缩放/双击复位时
/// 前端计算新放置 rect invoke——纹理复用仅更新放置（不重新裁剪 FP16）。
/// radius：圆角半径 px（随缩放等比——与 <img> CSS border-radius 视觉对齐）。
/// ③ mix：可选背景模糊混合（0~1）——单选区收缩动画逐拍传入实现「随移动逐渐
/// 模糊」；不传（None）=不改当前模糊度（滚轮缩放/双击复位）。参数为屏幕物理坐标。
/// 未走 HDR 放置路径（hdr_result_place 未调）时 no-op。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn hdr_result_move(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: f32,
    mix: Option<f32>,
    gen: u64,
    seq: u64,
) {
    // S4：放置平移缩放 = 连续交互节点（8ms 节流），200ms 节流重断言 overlay 置顶
    crate::window_manager::ensure_overlay_topmost(200);
    crate::hdr_layer::move_result(
        crate::core::types::Rect {
            x,
            y,
            width: w,
            height: h,
        },
        radius,
        mix,
        gen,
        seq,
    );
}

/// D10（R3-B4）：完成态过渡动画——**动画归后端**。前端只发这一条指令
/// （起点矩形 = 选区原位、终点矩形 = 已完成放置矩形，均为**屏幕物理坐标**），
/// 几何（平移 + 等比缩放）由 hdr_layer 的 WinRT Composition 姿态时间线驱动
/// （D34 P-4；回退路径由渲染线程逐拍推进），WebView 只发指令、
/// 不参与几何、不再逐帧插值（旧的 `resultStyle` placing 拉伸与 rAF 逐拍
/// `hdr_result_move` 均已删除）。
/// `bezier` = cubic-bezier 四点（与动效令牌同源）；`duration_ms` = 过渡时长；
/// `radius` = 起点圆角 px（hdr_layer 按宽度比缩到终点）。
/// 返回 true = 动画演完并按终态提交；false = 成品图 surface 未就绪 / 无 HDR 层 /
/// 代际已过期（前端直接进完成态——**不用选区矩形近似**）。
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 与放置家族签名一致（起终点矩形 + 曲线）
pub async fn hdr_place_animation(
    from_x: i32,
    from_y: i32,
    from_w: i32,
    from_h: i32,
    to_x: i32,
    to_y: i32,
    to_w: i32,
    to_h: i32,
    duration_ms: u32,
    bezier: Vec<f32>,
    radius: f32,
    gen: u64,
) -> Result<bool, String> {
    // S4：确认过渡起点 = 离散交互节点，立即重断言 overlay 置顶
    crate::window_manager::ensure_overlay_topmost(0);
    // 曲线四点必须齐；缺省回落到统一入场曲线 EASE_ENTER（D44：与 tokens.ts 同源，
    // 观感降级可观测，不 panic）
    let mut curve = crate::motion::EASE_ENTER;
    if bezier.len() >= 4 {
        for (i, v) in bezier.iter().take(4).enumerate() {
            curve[i] = *v;
        }
    } else {
        nlog!(
            "[hdrplace] 过渡曲线缺省（{} 点）→ 回落统一入场曲线 ({:.2},{:.2},{:.2},{:.2})",
            bezier.len(),
            curve[0],
            curve[1],
            curve[2],
            curve[3]
        );
    }
    let dur = duration_ms.clamp(1, 5000);
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    crate::hdr_layer::place_animation(
        crate::core::types::Rect {
            x: from_x,
            y: from_y,
            width: from_w,
            height: from_h,
        },
        crate::core::types::Rect {
            x: to_x,
            y: to_y,
            width: to_w,
            height: to_h,
        },
        dur,
        curve,
        radius,
        gen,
        tx,
    );
    nlog!(
        "[hdrplace] 过渡动画归后端：({},{} {}x{}) → ({},{} {}x{}) {}ms 曲线=({:.2},{:.2},{:.2},{:.2}) gen={}",
        from_x,
        from_y,
        from_w,
        from_h,
        to_x,
        to_y,
        to_w,
        to_h,
        dur,
        curve[0],
        curve[1],
        curve[2],
        curve[3],
        gen
    );
    // 等动画到期收口（不是固定节拍：层线程一收口就回；上限 = 时长 + 余量，只用来
    // 兜底"层已销毁 / 命令丢失"不把命令挂死）
    let wait = std::time::Duration::from_millis(dur as u64 + 1500);
    tauri::async_runtime::spawn_blocking(move || -> Result<bool, String> {
        Ok(rx.recv_timeout(wait).unwrap_or(false))
    })
    .await
    .map_err(|e| format!("过渡动画等待任务异常: {e}"))?
}

/// 完成态 → 编辑态（统一显示管线，2026-09-06）：前端 resetToEdit（切形状/模式
/// 重新开始）invoke——hdr_layer 清成品图/预览回 Awake 阶段（无模糊，选区 hole
/// 由后续 set_hdr_dim 拖拽节流驱动）。未走 HDR 路径时静默 no-op。
#[tauri::command]
pub fn hdr_edit_reset(gen: u64) {
    // S4：完成态→编辑态 = 阶段切换节点，立即重断言 overlay 置顶
    crate::window_manager::ensure_overlay_topmost(0);
    // D3：回编辑态 = 本次截图作废（下一步可重选/重截图）——旧原始帧缓存与
    // 早到覆盖不得再被新一次放置的早到 remap 复用（否则同场也会闪回旧画面）。
    invalidate_placed_content();
    crate::hdr_layer::reset(gen);
}

/// Bug B（2026-10-17）：切显示模式 SDR 预览——第二行「HDR 内容×HDR 显示」用户点
/// 「更改显示模式到 SDR」时前端下发。on=true → hdr_layer PSMain 成品图整片采
/// result_sdr(tonemap，与导出同源)；on=false 回 raw HDR 直出。非 HDR 放置路径时
/// send 内部兜底 no-op（无接收方/线程未启）。
/// 布局就绪上报（前端 → 就绪聚合）：几何对齐 + 屏数据到齐时调用。
/// 纯观测：只用于把"开发者认为可用"收成一行 `[ready] ★ ALL READY`，
/// 不参与任何功能判断。
#[tauri::command]
pub fn overlay_layout_ready(ready: bool) {
    crate::startup::readiness::set_layout(ready);
}

#[tauri::command]
pub fn hdr_set_sdr_preview(on: bool) {
    crate::hdr_layer::set_sdr_preview(on);
}

/// SDR 显示路径完成态收尾（统一显示管线，2026-09-06）：hdrPath=false（选区在
/// SDR 屏，成品图由前端 <img> 承载）时 hdr_layer 仍停留在 Awake+hole——洞内恒
/// 亮、背景无虚化（用户反馈：原截取位置没有恢复压暗/无虚化）。本命令让
/// hdr_layer 同步切 Annotate：全屏压暗+模糊（hole 清除），前端 <img> 成品图浮
/// 于其上，与 HDR 路径行为统一。纯 SDR 环境（hdr_layer 未建）由前端门控跳过。
/// ③ mix：可选初始模糊混合——单选区 HDR 收缩动画起点传 0（清晰压暗起步，随后
/// hdr_result_move 逐拍推 mix→1 渐显）；不传（None）=1 直切全模糊（SDR <img>/兜底）。
#[tauri::command]
pub fn hdr_stage_annotate(mix: Option<f32>, gen: u64) {
    // S4：进入标注态 = 阶段切换节点，立即重断言 overlay 置顶
    crate::window_manager::ensure_overlay_topmost(0);
    crate::hdr_layer::set_stage_annotate_mix(mix.unwrap_or(1.0), gen);
}


/// 保存结果（save_capture 返回）：PNG/JXR/TIFF 三文件完整路径（前端提示用；
/// 未生成的输出为空串）。PureSdr 恒出 PNG（tiff/jxr 空串）；HDR 内容按
/// hdr_formats 出任意组合。region_apps 为阶段3 区域应用识别列表（选区矩形
/// 相交的全部应用 exe，与候选清单自动记录同源；前端提示条数据源）。
#[derive(serde::Serialize, Clone)]
pub(crate) struct SaveResult {
    pub png: String,
    pub jxr: String,
    pub tiff: String,
    pub region_apps: Vec<String>,
}

/// 标记层初始状态判定（新方案 10.x 4.1）：确认选区时前端调用——返回第2/3/4
/// 层决议 kind（处理方式单选初始选中项口径）与路由说明。spawn_blocking
/// （裁剪+判定 CPU 活，与 hdr_result_place 并行不阻塞完成动画）。
#[derive(serde::Serialize, Clone)]
pub(crate) struct RegionResolve {
    pub kind: String,
    pub path: String,
    /// 逐屏初始决议（2026-10-25 跨屏逐屏映射 §C part1）：按 Windows 显示器编号
    /// （display_num）升序，
    /// 选区 intersect 的各屏块级内容 kind + 屏硬件 HDR 能力。单屏→单元素（向后
    /// 兼容：顶层 kind/path 仍为整选区 content-HDR 决议）。前端据此初始化每屏
    /// mappingChoice（HDR→map-all / pureSdr→no-map）并对 hdr=false 屏置灰。
    pub screens: Vec<ScreenResolve>,
}

/// 单屏初始决议（RegionResolve.screens 元素）：num = **Windows 显示器编号**
/// （`MonitorInfo::display_num`；`06 §5` 第 6 条 2026-12-12 用户裁定，不再另编
/// 阅读序）；
/// mon_x/mon_y = 屏矩形原点（前端回传 ScreenOverride 键控用，蛇形
/// 命名与 ScreenOverride 对齐）；hdr = 屏硬件 HDR（false 屏映射选择器恒置灰）。
#[derive(serde::Serialize, Clone)]
pub(crate) struct ScreenResolve {
    pub num: i32,
    pub mon_x: i32,
    pub mon_y: i32,
    pub hdr: bool,
    pub kind: String,
    pub path: String,
}

#[tauri::command]
pub async fn region_resolve(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<RegionResolve, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // 矩形裁剪与保存链同源（crop_region_raw 透传 rect；确认期无自由形状
        // 轨迹时按矩形判定——初始状态以整选区内容为准）
        let raw = crate::core::snapshot::crop_region_raw(x, y, w, h, "rect", &[])?;
        // 应用识别完整列表（名单四态匹配用，同保存口径；未经配置过滤）
        let exes = region_exes(&app, x, y, w, h);
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        let (kind, path) = crate::core::save::gated_kind_core(
            &raw.data, x, y, w, h, &exes, Some(&cfg), false,
        );
        // 逐屏初始决议（§C part1）：与 gated_kind_core 同源 screen_block_resolve
        // （块级统计隔离），按 Windows display_num 升序——跨屏返回两元素、单屏返回单元素。
        let screens: Vec<ScreenResolve> = crate::core::save::resolve_per_screen(
            &raw.data, x, y, w, h, &exes, Some(&cfg),
        )
        .into_iter()
        .map(|s| ScreenResolve {
            num: s.num,
            mon_x: s.mon_x,
            mon_y: s.mon_y,
            hdr: s.hdr,
            kind: crate::core::save::kind_key(s.kind).to_string(),
            path: s.path.to_string(),
        })
        .collect();
        // 定稿 15.2 第2层：白/黑名单命中归因（path = 设置层四态 / 判定层 / 全区
        // SDR）+ 主体应用（z 序首位，名单只看主体）。与部分映射决议同口径。
        crate::nlog!(
            "[resolve] 选区初始决议：{}（{}）逐屏={} 主体应用={}",
            kind.desc(),
            path,
            screens
                .iter()
                .map(|s| format!("屏{}:{}", s.num, s.kind))
                .collect::<Vec<_>>()
                .join(","),
            exes.first().map(|s| s.as_str()).unwrap_or("(桌面/未识别)")
        );
        Ok(RegionResolve {
            kind: crate::core::save::kind_key(kind).to_string(),
            path: path.to_string(),
            screens,
        })
    })
    .await
    .map_err(|e| format!("标记层初始判定线程异常: {e}"))?
}

/// 部分映射完成预览（定稿 10.3「完成后→后端渲染→结果投上」）：按区域列表
/// 混合渲染选区（mask 内映射 / mask 外 SDR 直通）→ 16-bit PNG 二进制返回
/// （前端 Blob URL 直投 <img>，SDR 预览视图；不落盘——落盘由保存链负责）。
/// 与保存链同源：crop_region_raw + tonemap_partial_masked + encode_png。
/// 映射区类型（D6）：唯一入参 = `override_screens` 逐屏列表，partial 屏项带
/// `{mapped:true, partial:true}`（单屏即长度 1）——预览与保存同源（所见即所得）。
/// 前端 partial 强制类型收敛二选一 [映射/不映射]（标记层零自动，模式选择即
/// 用户判定，2026-10-14 用户裁定）经此贯通。
/// **返回形态铁律（2026-10-14 根治）**：必须返回 tauri::ipc::Response（raw
/// body → 前端 ArrayBuffer）。旧签名 Result<Vec<u8>> 走 blanket impl 被
/// serde_json 序列化成 JSON 数字数组（9.7MB PNG → ~40MB 文本），前端
/// instanceof ArrayBuffer 恒 false → 静默丢弃——混合图从未投上过一次。
/// 与 crop_region_png / window_capture_take_png 同形态。
#[tauri::command]
pub async fn region_masked_png(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shapes: Vec<crate::core::save::MaskShape>,
    override_screens: Option<Vec<crate::core::snapshot::ScreenOverride>>,
) -> Result<Response, String> {
    // 配置快照在 async 层读（State 非 Send 同步，不进 spawn_blocking 闭包）
    let cfg = app.state::<crate::core::config::ConfigState>().read();
    let adj = cfg.tone_adj();
    let depth = cfg.png_depth;
    tauri::async_runtime::spawn_blocking(move || {
        let t0 = std::time::Instant::now();
        let raw = crate::core::snapshot::crop_region_raw(x, y, w, h, "rect", &[])?;
        let mask = crate::core::save::rasterize_mask(w as u32, h as u32, &shapes);
        // 决议与保存链同源（手动处理决议单轨化 2026-10-13）：partial=true 跳过
        // 设置层名单直接走判定层；逐屏覆盖由 override_screens 列表承载——预览与
        // 保存「最终类型」由同一函数产出，所见即所得。exes 不消费（partial 跳过
        // 名单），传空。
        let (kind, path) = crate::core::save::gated_kind_core(
            &raw.data, x, y, w, h, &[], Some(&cfg), true,
        );
        crate::nlog!("[snapshot] 部分映射决议：{}（{}）", kind.desc(), path);
        let linear = crate::core::save::tonemap_partial_masked(
            &raw, x, y, w, h, &mask, &adj, Some(kind), override_screens.as_deref(),
        );
        let png = crate::core::encode::encode_png(&linear, w as u32, h as u32, depth)?;
        // 耗时打点（3.7d 观测缺口）：与 crop_region_png 同口径，部分映射完成渲染
        // 可观测（mask 光栅化 + 混合映射 + 编码三段定位慢/失败）
        crate::nlog!(
            "[snapshot] region_masked_png {}x{} 区域 {} 个：光栅+混合映射+编码 {:.4}ms（PNG {} KB）",
            w,
            h,
            shapes.len(),
            t0.elapsed().as_secs_f64() * 1000.0,
            png.len() / 1024
        );
        Ok(Response::new(png))
    })
    .await
    .map_err(|e| format!("部分映射预览渲染线程异常: {e}"))?
}

/// 取色器采样（1.5，定稿 13.3 取色器）：读后端 FP16 帧指定像素，始终返回
/// raw（scRGB 线性全值，含 >1 亮度语义）+ mapped（复用最近显示链映射上下文，
/// 与显示 PNG 同一实现——映射参数后端自持于缓存，不随命令传参）。
/// mode=region/fullscreen 时 x/y 为选区相对坐标、sel_x/sel_y = 选区并集原点；
/// window 时 x/y 为窗口帧局部坐标。spawn_blocking
/// （锁 + f16 读取，主线程纯净性不变量）。
#[tauri::command]
pub async fn sample_color(
    mode: String,
    sel_x: i32,
    sel_y: i32,
    x: i32,
    y: i32,
    shapes: Vec<crate::core::save::MaskShape>,
) -> Result<crate::core::snapshot::SampleColor, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::core::snapshot::sample_pixel(&mode, sel_x, sel_y, x, y, &shapes)
    })
    .await
    .map_err(|e| format!("取色采样线程异常: {e}"))?
}

/// 取色器原生胶囊（R2）：`rect` = 胶囊屏幕物理矩形 [x,y,w,h]（null = 隐藏），
/// `chip` = 采样 raw（scRGB 线性全值，>1 = HDR 真亮度）。胶囊底/边框/阴影/色块
/// 由 hdr_layer 用 SDF 一次画进 FP16 WinRT Composition surface（压暗层之上），前端只叠文字。
/// HDR 层未启动（纯 SDR 回退）时静默 no-op。
#[tauri::command]
pub fn hdr_pick_cap(rect: Option<[i32; 4]>, chip: Option<[f32; 3]>) -> Result<(), String> {
    match rect {
        Some([x, y, w, h]) => crate::hdr_layer::set_pick_cap(
            Some(crate::core::types::Rect {
                x,
                y,
                width: w,
                height: h,
            }),
            chip.unwrap_or([1.0, 1.0, 1.0]),
        ),
        None => crate::hdr_layer::set_pick_cap(None, [0.0; 3]),
    }
    Ok(())
}

/// 保存成品图（阶段 C5，标注工具栏保存按钮）。**参数全部 config 化
/// （2026-09-02 设置重写；2026-09-01 对齐文档 v12.4 第六部分）**：色深、
/// HDR 保存多选（hdr_formats，批10）、色调映射、
/// 保存目录、文件名模板全部从设置读（前端不再传 depth）。文件名按模板渲染
/// （变量含窗口标题/应用名/显示器名，见 save::build_filename），同秒重名
/// 自动追加序号（不覆盖）。
/// **保存格式 F（D31：设置优先 → 最终域）**：命令层读设置（`hdr_formats`），
/// 勾了 HDR 容器才对最终合成帧判域，经 `display::plan_formats` 得出
/// `plan.formats`（唯一决策源）；save.rs 只按该结论逐项产出。
/// 非窗口模式裁剪一次后结定与构建共用同一 raw（build_gated，4K 全屏不重复
/// 裁剪）。
/// **C7 异步化**：命令体在 spawn_blocking 线程池执行（PNG/JXR 编码 + 落盘
/// 均不阻塞 UI）；JXR 计算与 PNG 并行（scope 线程）。
/// 窗口模式（mode=window）：PNG 用确认时重抓的成品图（所见即所得，避免与
/// 保存异帧），JXR 用同帧 f16（无暂存回退原始帧，降级可观测）；F 读 plan.formats。
/// **保存不退出会话**：操作语义为保存/复制独立可组合，用户可继续编辑或再次截图。
/// **2.6 标注合成（anno_els）**：前端传标注元素列表（AnnoEl 与 model.ts 镜像·
/// 成品图物理像素坐标，无标注传 null 走原路径），后端 compose 渲染——PNG
/// 走映射后合成（标注跟随映射 M），JXR/TIFF 走 raw 域恒等合成（标注全值）。
/// **保存侧只读 plan**：`plan` = 前端的映射结论（PNG 是否映射 / 逐屏 target·mapping）
/// + 命令层算定的容器结论 formats（设置 × 最终域）。`None` = 前端 plan 未建立
/// （窗口模式）→ 映射走内容识别兜底（见 `core::save`）；F 仍由命令层算出。
/// 参数平铺：选区几何组（x,y,w,h,shape,free_pts）为前端 invoke JSON 契约
/// （capturePayload 直展），与 core 裁剪家族签名一致——聚合结构体需前后端
/// 契约同步变更（实机验证成本高、收益为零），故豁免 too_many_arguments。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn save_capture(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: String,
    free_pts: Vec<(i32, i32)>,
    mode: String,
    anno_els: Option<Vec<crate::anno_d2d::AnnoEl>>,
    plan: Option<crate::core::save::SavePlan>,
    partial_shapes: Option<Vec<crate::core::save::MaskShape>>,
) -> Result<SaveResult, String> {
    // 配置快照与捕获上下文在 async 层读（State 非 Send 同步，不进 spawn_blocking 闭包）
    let cfg = app.state::<crate::core::config::ConfigState>().read();
    let ctx = app
        .state::<WindowState>()
        .capture
        .lock()
        .unwrap()
        .clone();
    // 保存侧结论：plan = 前端映射结论（None = 未建立 → 内容识别兜底）；
    // F 由 save_capture_impl 按设置 × 最终域算定写入 plan.formats。
    let app2 = app.clone();
    let (result, exes) = tauri::async_runtime::spawn_blocking(move || {
        // 阶段3 应用识别（新方案 6.x 矩形相交）：选区矩形与可见顶层窗口相交，
        // 区域内全部应用 exe（候选清单自动记录与提示条数据源同源）。**完整列表
        // 直接进名单匹配**（resolve_kind 四态依赖已配置应用命中；过滤只作用于
        // 候选记录/提示条消费端，2026-10-12 名单回归修复）
        let exes = region_exes(&app2, x, y, w, h);
        let result = save_capture_impl(
            &cfg,
            &ctx,
            x,
            y,
            w,
            h,
            &shape,
            &free_pts,
            &mode,
            anno_els.as_deref(),
            &exes,
            plan.as_ref(),
            partial_shapes.as_deref(),
        );
        (result, exes)
    })
    .await
    .map_err(|e| format!("保存任务线程异常: {e}"))?;
    let mut result = result;
    // 候选清单自动记录（新方案 7.4）：区域内**未配置名单**的应用自动入候选
    // （2026-10-12 用户裁定：已在白/黑名单的不再入候选；完整 exes 已用于
    // 名单匹配，此处只滤消费端）。config 层 sanitize 兑底双保险。
    let unconfigured: Vec<String> = {
        let cur = app.state::<crate::core::config::ConfigState>().read();
        exes.iter()
            .filter(|e| {
                let k = e.to_lowercase();
                !cur.inv_whitelist.iter().any(|x| x.exe.to_lowercase() == k)
                    && !cur.inv_blacklist.iter().any(|x| x.exe.to_lowercase() == k)
            })
            .cloned()
            .collect()
    };
    if !unconfigured.is_empty() {
        let cfg_state = app.state::<crate::core::config::ConfigState>();
        let cur = cfg_state.read().candidates;
        let merged = crate::core::hdr::route::record_candidates(&unconfigured, &cur);
        if merged.len() != cur.len() {
            match cfg_state.update(crate::core::config::SettingsPatch {
                candidates: Some(merged),
                ..Default::default()
            }) {
                Ok(_) => crate::nlog!("[inv] 候选清单自动记录：{unconfigured:?}"),
                Err(e) => crate::nlog!("[inv] 候选清单自动记录失败: {e}"),
            }
        }
    }
    // 阶段3 提示条数据：保存成功时区域未配置应用列表随结果返回前端（失败不返回）
    if let Ok(res) = &mut result {
        res.region_apps = unconfigured;
    }
    result
}

/// 阶段3 应用识别（新方案 6.x 矩形相交）：选区矩形与可见顶层窗口相交，
/// 区域内全部应用进程名（exe_key 同口径小写去重，保 z 序首次出现=最上层
/// 应用优先）；自家窗口/系统壳跳过（windows_intersecting 过滤链）。失败/
/// 桌面/无进程名 → 空列表 → 设置层与判定层均按未命中走。跑在 spawn_blocking
/// worker（EnumWindows 跨进程查询，不阻塞 UI/标记界面）。
fn region_exes(app: &tauri::AppHandle, x: i32, y: i32, w: i32, h: i32) -> Vec<String> {
    let skip = own_window_handles(app);
    let mut out: Vec<String> = Vec::new();
    for info in winext::windows_intersecting(x, y, w, h, &skip) {
        let name = winext::window_process_name(HWND(info.hwnd as *mut _));
        if name.is_empty() {
            continue;
        }
        // 系统服务进程兜底黑名单（2026-10-12 用户实机反馈列表混入无关项：IME
        // 服务器/UWP 壳/搜索/小组件等不可加名单的服务进程；类名过滤
        // REGION_SKIP_CLASS 未覆盖的窗口在此兜底。explorer 不在此列——资源管理器
        // 是真应用窗口，只滤其任务栏 XAML island 类）。
        // 注意：**不在此处过滤已配置白/黑名单应用**——完整 exes 列表供
        // resolve_kind 名单匹配（四态语义依赖），过滤只作用于候选记录/
        // 提示条消费端（save_capture 内 unconfigured）。
        let key = name.to_lowercase();
        if REGION_SKIP_EXES.iter().any(|s| key == *s) {
            continue;
        }
        // 诊断日志（定位残留壳窗口）：每条候选记 进程|类名|标题，实机一次即可看到漏网项
        nlog!("[inv] 区域候选 {name} | class={} | title={}",
            winext::window_class(HWND(info.hwnd as *mut _)),
            info.title);
        // file_stem 无路径无扩展，小写比较即 exe_key 口径；保 z 序首次
        if !out.iter().any(|e| e.to_lowercase() == key) {
            out.push(name);
        }
    }
    out
}

/// 连拍按压瞬间采集（连拍全案 §4）：焦点屏矩形（鼠标所在屏）+ 设置快照 +
/// 区域 exes + 应用名/标题。跑在 hotkey-msg 消息线程（非 tauri 主线程），全为
/// 轻 Win32 查询 + 一次 EnumWindows（region_exes），供 core::burst::on_burst_press 传入。
pub(crate) fn gather_burst_context(
    app: &tauri::AppHandle,
) -> (
    crate::core::types::Rect,
    crate::core::config::Settings,
    Vec<String>,
    String,
    String,
) {
    use crate::core::types::Rect;
    let pt = winext::cursor_position();
    let mon = winext::monitor_from_point(pt)
        .map(|r| Rect {
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
        })
        .unwrap_or_default();
    let cfg = app.state::<crate::core::config::ConfigState>().read();
    let target = winext::window_from_point(pt);
    let exes = if mon.width > 0 && mon.height > 0 {
        burst_exes_cached(app, &mon, target)
    } else {
        Vec::new()
    };
    let app_name = target.map(winext::window_process_name).unwrap_or_default();
    let title = target.map(winext::window_title).unwrap_or_default();
    (mon, cfg, exes, app_name, title)
}

/// 连拍高频入口的 exes 缓存（调度热点）：`region_exes` 每次 EnumWindows +
/// 逐窗 OpenProcess/QueryFullProcessImageNameW，连拍 5-7 次/秒在 hotkey 消息线程上
/// 累积成明显拖慢；光标下窗口与焦点屏不变（连拍期间常态）时 1s 内直接复用。
type BurstExesCache = Option<(isize, i32, i32, i32, i32, std::time::Instant, Vec<String>)>;
static BURST_EXES_CACHE: std::sync::Mutex<BurstExesCache> = std::sync::Mutex::new(None);

fn burst_exes_cached(
    app: &tauri::AppHandle,
    mon: &crate::core::types::Rect,
    target: Option<HWND>,
) -> Vec<String> {
    let key_hwnd = target.map(|h| h.0 as isize).unwrap_or(0);
    let now = std::time::Instant::now();
    {
        let cache = BURST_EXES_CACHE.lock().unwrap();
        let ttl = std::time::Duration::from_millis(1000);
        if let Some(c) = cache.as_ref().filter(|c| {
            c.0 == key_hwnd
                && c.1 == mon.x
                && c.2 == mon.y
                && c.3 == mon.width
                && c.4 == mon.height
                && now.duration_since(c.5) < ttl
        }) {
            return c.6.clone();
        }
    }
    let exes = region_exes(app, mon.x, mon.y, mon.width, mon.height);
    if let Ok(mut cache) = BURST_EXES_CACHE.lock() {
        *cache = Some((key_hwnd, mon.x, mon.y, mon.width, mon.height, now, exes.clone()));
    }
    exes
}

/// 区域应用识别进程黑名单（系统服务/壳进程，非用户可加名单的应用）
const REGION_SKIP_EXES: &[&str] = &[
    "textinputhost",
    "ctfmon",
    "metasequoiaimeserver",
    "applicationframehost",
    "shellexperiencehost",
    "searchhost",
    "widgets",
    "runtimebroker",
];

#[allow(clippy::too_many_arguments)] // 与命令层 1:1 透传签名（见 save_capture）
fn save_capture_impl(
    cfg: &crate::core::config::Settings,
    ctx: &CaptureContext,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    mode: &str,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    exes: &[String],
    plan: Option<&crate::core::save::SavePlan>,
    partial_shapes: Option<&[crate::core::save::MaskShape]>,
) -> Result<SaveResult, String> {
    let depth = cfg.png_depth;
    let adj = cfg.tone_adj();
    let t0 = std::time::Instant::now();
    // 部分映射区域掩码（定稿 10.3）：形状列表 → 选区尺寸 u8 掩码（spawn_blocking
    // 线程内光栅化，不占 UI）；None/空列表 = 常规全图映射
    let mask = partial_shapes.map(|s| crate::core::save::rasterize_mask(w as u32, h as u32, s));
    // **D31 保存格式 F（唯一决策源 = core::display）**：设置优先（没勾 HDR 容器 →
    // 仅 PNG、不判域）→ D32 映射档绑定：全映射只 PNG；全不映射/部分映射才判域
    // （按 M 档映射后的最终图像 + 标注）。
    // 设置由命令层读取（不依赖前端缓存），映射档/逐屏结论来自 plan；最终域由
    // save 侧按 plan 映射结论（png_mapped / 逐屏 screens / partial mask）合成判定；
    // 两者经
    // `display::plan_formats` 得出容器结论写入 plan.formats，save.rs 只消费。
    let containers = crate::core::display::SaveFormats::from(cfg.hdr_formats);
    let mapping_plan = plan.cloned().unwrap_or_default();
    let mapping_tier = mapping_plan.mapping_tier();
    let final_domain = if containers.has_hdr_container()
        && mapping_tier != crate::core::display::MapMode::All
    {
        Some(crate::core::save::final_domain(
            &mapping_plan,
            x,
            y,
            w,
            h,
            shape,
            free_pts,
            &adj,
            exes,
            Some(cfg),
            anno_els,
            mask.as_deref(),
            mode == "window",
        )?)
    } else {
        // 设置优先（没勾 HDR 容器）或全映射（只 PNG）→ 不判域（不合成/不扫描）。
        None
    };
    let formats = crate::core::display::plan_formats(
        containers,
        mapping_tier,
        final_domain.unwrap_or(crate::core::display::FinalDomain::Sdr),
    );
    crate::nlog!(
        "[save] F：映射档={:?} 设置(png={} jxr={} tiff={}) × 最终域={} → 输出(png={} jxr={} tiff={})",
        mapping_tier,
        containers.png,
        containers.jxr,
        containers.tiff,
        match final_domain {
            Some(d) => format!("{d:?}"),
            None => "未判域（设置未勾 HDR 容器或全映射仅 PNG）".to_string(),
        },
        formats.png,
        formats.jxr,
        formats.tiff
    );
    let resolved_plan = mapping_plan.with_formats(formats);
    // 导出门控：F 只读 plan.formats（上面按设置 × 最终域算定）；映射读
    // plan.png_mapped/逐屏 screens。窗口/选区共用这一条构建链（B1）——窗口由
    // build_gated 的 window 帧源取 WINDOW_FRAME_TAKE raw f16，不再走旧窗口家族
    // （旧捷径直返暂存 mapped PNG、不读 plan 映射档，已删除）。
    let (png, jxr, tiff): (Vec<u8>, Vec<u8>, Vec<u8>) = crate::core::save::build_gated(
        x, y, w, h, shape, free_pts, depth, anno_els, &adj, cfg.tiff_depth,
        exes, Some(cfg), &resolved_plan, mask.as_deref(), mode == "window",
    )?;
    let dir = crate::core::save::ensure_save_dir(&cfg.save_dir)?;
    // 文件名模板：{显示器名} = 选区中心所在屏名（跨屏取中心——用户视角的「在哪截的」）
    let mon_name = crate::core::sys::monitors::enumerate()
        .iter()
        .find(|m| {
            let cx = x + w / 2;
            let cy = y + h / 2;
            cx >= m.rect.x && cx < m.rect.x + m.rect.width && cy >= m.rect.y && cy < m.rect.y + m.rect.height
        })
        .map(|m| m.name.clone())
        .unwrap_or_default();
    let dir = crate::core::save::grouping_dir(
        &dir,
        &cfg.subfolder_template,
        mode,
        &ctx.target_app_name,
        &ctx.target_window_title,
        &mon_name,
    )?;
    let base = crate::core::save::build_filename(
        &cfg.filename_template,
        mode,
        &ctx.target_app_name,
        &ctx.target_window_title,
        &mon_name,
    );
    let png_path = if png.is_empty() {
        std::path::PathBuf::new()
    } else {
        crate::core::save::write_file(&dir, &base, "png", &png)?
    };
    let jxr_path = if jxr.is_empty() {
        std::path::PathBuf::new()
    } else {
        crate::core::save::write_file(&dir, &base, "jxr", &jxr)?
    };
    let tiff_path = if tiff.is_empty() {
        std::path::PathBuf::new()
    } else {
        crate::core::save::write_file(&dir, &base, "tiff", &tiff)?
    };
    nlog!(
        "[save] {mode} ({x},{y}) {w}x{h} {shape} → {} + {} + {}（{:?} 耗时，PNG {} KB + JXR {} KB + TIFF {} KB）",
        png_path.display(),
        jxr_path.display(),
        tiff_path.display(),
        t0.elapsed(),
        png.len() / 1024,
        jxr.len() / 1024,
        tiff.len() / 1024
    );
    Ok(SaveResult {
        png: png_path.display().to_string(),
        jxr: jxr_path.display().to_string(),
        tiff: tiff_path.display().to_string(),
        region_apps: Vec::new(),
    })
}

/// 复制成品图到剪贴板（阶段 C5，标注工具栏复制按钮）：裁剪 → BGRA8 →
/// CF_DIBV5（Office/画图/聊天窗口通用位图）+ CF_PNG（现代应用无损含 alpha）
/// 双格式放送。剪贴板 = SDR 图像（8-bit，与显示语义一致；JXR 仅存文件——文档 §4.3）。
/// **C7 异步化**：命令体在 spawn_blocking 线程池执行（编码/剪贴板不阻塞 UI）。
/// 窗口模式（mode=window）：与保存同一条 `prepare_gated` 构建链（B1）——
/// 帧源 = `WINDOW_FRAME_TAKE` raw f16，按 plan 映射档重建 PNG（含透明圆角、
/// 标注合成）；无暂存回退原始帧裁剪（降级可观测）。
/// **复制不退出会话**：与保存同语义，独立可组合。
/// **D4 标注合成**：annotation 为前端渲染的标注透明 PNG（无标注传 null 走原
/// 路径）；剪贴板内容 = 底图 + 标注干净合成（所见即所得）。
/// 参数平铺：同 save_capture（选区几何组 = 前端 invoke JSON 契约）。
/// **R4/D31**：`plan` = 前端映射结论（PNG 是否映射 / 逐屏 target·mapping）+
/// 命令层算定的容器结论 formats，复制与保存同一份结论；旧的逐屏 `override_screens`
/// 参数已删除（由 plan.screens 取代）。`None` = plan 未建立 → 内容识别兜底。
/// partial_shapes（定稿 10.3）：部分映射掩码与保存/预览同源渲染（mask 内映射 /
/// mask 外直通）——复制内容与屏上 SDR 预览所见一致；窗口模式防御性忽略。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn copy_capture(
    app: tauri::AppHandle,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: String,
    free_pts: Vec<(i32, i32)>,
    mode: Option<String>,
    anno_els: Option<Vec<crate::anno_d2d::AnnoEl>>,
    plan: Option<crate::core::save::SavePlan>,
    partial_shapes: Option<Vec<crate::core::save::MaskShape>>,
) -> Result<(), String> {
    // 配置与窗口名单在 async 层准备（与 save_capture 同口径）
    let cfg = app.state::<crate::core::config::ConfigState>().read();
    let mode = mode.unwrap_or_else(|| "region".to_string());
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let exes = region_exes(&app2, x, y, w, h);
        copy_capture_impl(
            &cfg,
            x,
            y,
            w,
            h,
            &shape,
            &free_pts,
            &mode,
            anno_els.as_deref(),
            &exes,
            plan.as_ref(),
            partial_shapes.as_deref(),
        )
    })
    .await
    .map_err(|e| format!("复制任务线程异常: {e}"))?
}

/// 复制到剪贴板（2026-12-06 统一管线）：**与保存同一条构建链**——先用
/// `prepare_gated`（窗口/选区同一帧源与映射结论，B1）生成「保存会写出的那张 PNG」（同一门控、
/// 同一色调映射，`ToneMapping::Custom` 的帧级 filmic 也一致、标注按元素几何由后端
/// 合成），再解码成 BGRA8 放进剪贴板。此前复制走 `crop_region_bgra8` + 前端渲染的
/// 标注位图，Custom 档下与保存亮度明显不同——复制/保存从此不再各有一条链。
#[allow(clippy::too_many_arguments)]
fn copy_capture_impl(
    cfg: &crate::core::config::Settings,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    mode: &str,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    exes: &[String],
    plan: Option<&crate::core::save::SavePlan>,
    partial_shapes: Option<&[crate::core::save::MaskShape]>,
) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let adj = cfg.tone_adj();
    let mask = partial_shapes.map(|s| crate::core::save::rasterize_mask(w as u32, h as u32, s));
    // D31：与保存同一份 F 决策（设置优先 → 最终域）；剪贴板恒为 SDR PNG，
    // 容器结论不改变复制产物，但保持 plan 单一来源、同一套日志可归因。
    let containers = crate::core::display::SaveFormats::from(cfg.hdr_formats);
    let mapping_plan = plan.cloned().unwrap_or_default();
    let mapping_tier = mapping_plan.mapping_tier();
    let final_domain = if containers.has_hdr_container()
        && mapping_tier != crate::core::display::MapMode::All
    {
        Some(crate::core::save::final_domain(
            &mapping_plan,
            x,
            y,
            w,
            h,
            shape,
            free_pts,
            &adj,
            exes,
            Some(cfg),
            anno_els,
            mask.as_deref(),
            mode == "window",
        )?)
    } else {
        None
    };
    let formats = crate::core::display::plan_formats(
        containers,
        mapping_tier,
        final_domain.unwrap_or(crate::core::display::FinalDomain::Sdr),
    );
    crate::nlog!(
        "[copy] plan：映射档={:?} 设置(png={} jxr={} tiff={}) × 最终域={} → 容器结论(png={} jxr={} tiff={})",
        mapping_tier,
        containers.png,
        containers.jxr,
        containers.tiff,
        match final_domain {
            Some(d) => format!("{d:?}"),
            None => "未判域（设置未勾 HDR 容器或全映射仅 PNG）".to_string(),
        },
        formats.png,
        formats.jxr,
        formats.tiff
    );
    let resolved_plan = mapping_plan.with_formats(formats);
    // **单一处理链**（2026-12-06 R3 收口）：与保存共用 prepare_gated —— 内容门控、
    // 色调映射（含 Custom 帧级 filmic）、标注合成只发生一次；这里只把同一份已处理
    // 图像编码成 8bit PNG，再无损解码出 DIBV5 字节。不存在第二条处理链。
    // **R4/D31**：映射只读 plan 结论（不再自判），与保存同一份输入。
    let prep = crate::core::save::prepare_gated(
        x, y, w, h, shape, free_pts, anno_els, &adj, exes, Some(cfg),
        &resolved_plan, mask.as_deref(), mode == "window",
    )?;
    // CF_PNG **跟随设置位深**（16bit 设置就放 16bit PNG，与保存写出的字节同源）——
    // Windows 剪贴板只按格式原样存字节，不做压缩/降位；支持 PNG 的消费端拿到
    // 16bit 原精度，只认 DIB 的老程序走下面的 8bit DIBV5 兜底。
    let png = crate::core::save::encode_prepared_png(&prep, cfg.png_depth)?;
    // DIBV5 必须由**8bit 直出**派生：16bit PNG 经 WIC 解成 8bit 会走线性化，暗部
    // 偏 2~4 级（实测）。8bit PNG 解码无损 → DIB 与 PNG8 同字节。
    let png8 = if cfg.png_depth == 8 {
        png.clone()
    } else {
        crate::core::save::encode_prepared_png(&prep, 8)?
    };
    let (bgra, w2, h2) = crate::core::encode::decode_png_to_bgra8(&png8)?;
    crate::core::clipboard::copy_bgra8(&bgra, w2, h2, Some(&png))?;
    nlog!(
        "[copy] {mode} ({x},{y}) {w}x{h} {shape} 已复制（与保存同链·DIBV5+PNG，{:?}）",
        t0.elapsed()
    );
    Ok(())
}
/// 自家窗口句柄列表（overlay/settings）：窗口截图不能截自己。
/// 两个句柄均读 setup 主线程缓存的原子量——window_capture_confirm 现为 async 命令，跑在
/// tokio worker（非主线程），此处实时 w.hwnd() 走 tauri proxy 消息通道必失败返 0
/// （r14 实锤"the underlying handle is not available"）→ 设置窗漏出 skip 列表被
/// EnumWindows 当目标返回（窗口截图截到自家设置窗根因）。与 OVERLAY_HWND 同构统一走缓存。
fn own_window_handles(_app: &tauri::AppHandle) -> [isize; 2] {
    [
        crate::window_manager::OVERLAY_HWND.load(std::sync::atomic::Ordering::SeqCst),
        crate::window_manager::settings_hwnd(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::{CaptureBackend, CapturedFrame};

    /// 色彩域对齐门禁（2026-10-25 跨屏逐屏映射 §B·用户风险1 生死线）：显示链
    /// build_mapped_display 的底图 mapped 必须与导出链 region_tonemap_to_linear
    /// **逐字节相等**——两条链共用 map_blocks_to_linear 块级核心后的构造级保证。
    /// 本测试守护「参数对齐」（i32 尺寸/原点 → u32/切片参、adj/override 透传不
    /// 错位），并防止未来有人给显示链另起一套 tonemap 重新引入口径分裂（隐患#2
    /// 显示≠保存 复发）。需真实屏幕（selection_blocks/gating 依赖 enumerate 拓扑）：
    /// cargo test --release --lib display_export_colordomain_equal -- --ignored --nocapture
    #[test]
    #[ignore]
    fn display_export_colordomain_equal() {
        let mons = crate::core::sys::monitors::enumerate();
        assert!(!mons.is_empty(), "需真实屏幕拓扑（enumerate 非空）");
        // 合成帧：定位到首屏原点，尺寸取该屏与 512 的较小值（控内存/耗时）。
        // 单块覆盖已足以守护参数对齐——build_mapped_display 把 i32 尺寸/原点转成
        // map_blocks_to_linear 的 u32/切片参，任一处错位即字节不等。跨屏多块路径的
        // 逐屏一致性由同一函数结构性保证，实机 2 屏布局下运行本测试即覆盖。
        let m0 = &mons[0];
        let (x, y) = (m0.rect.x, m0.rect.y);
        let w = m0.rect.width.min(512);
        let h = m0.rect.height.min(512);
        // 确定性伪随机 RGBA f16（0~2.0 线性域·跨 SDR 白点覆盖 INV 与直通两段·
        // alpha=1）：两链同输入，任何字节差只可能来自参数错位或口径分裂。
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut data: Vec<half::f16> = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            for _c in 0..3 {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                data.push(half::f16::from_f32(
                    ((state >> 33) % 2000) as f32 / 1000.0,
                ));
            }
            data.push(half::f16::from_f32(1.0));
        }
        let frame = CapturedFrame {
            width: w as u32,
            height: h as u32,
            scale: 1.0,
            backend: CaptureBackend::Wgc,
            data: data.clone(),
            ts_micros: 0,
        };
        let adj = crate::core::hdr::tonemap::ToneAdj::default();
        // 导出链（保存 PNG16 源）
        let export =
            crate::core::snapshot::region_tonemap_to_linear(&frame, x, y, &adj, None, None);
        // 显示链（hdr_layer result_sdr 源）：纯 HDR 拓扑 + SDR 内容时返回 None
        // → 无映射纹理可比，跳过（门禁只约束建纹理的路径）。
        let Some((img, _)) = build_mapped_display_ex(&data, w, h, x, y, &adj, None) else {
            nlog!("[colordomain] build_mapped_display=None（纯 HDR 拓扑无 SDR 屏）→ 跳过比对");
            return;
        };
        // Fp16Img.bytes = f16 缓冲 reinterpret（half::f16 repr(transparent) u16）；
        // 导出 Vec<f16> 同法转字节，逐字节比对（严于 f16 epsilon——同源应完全相等）。
        let export_bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(export.as_ptr() as *const u8, export.len() * 2)
        };
        assert_eq!(
            img.bytes.len(),
            export_bytes.len(),
            "显示/导出缓冲长度不等（尺寸参数错位）"
        );
        let diff = img
            .bytes
            .iter()
            .zip(export_bytes.iter())
            .position(|(a, b)| a != b);
        assert!(
            diff.is_none(),
            "显示链与导出链色彩口径分裂，首个差异字节 @ {diff:?}"
        );
        nlog!(
            "[colordomain] 显示链 == 导出链 逐字节相等（{}×{}，{} 字节）",
            w,
            h,
            img.bytes.len()
        );
    }

    /// D3：旧帧残留根治——会话收尾/回编辑态必须作废原始帧缓存与早到覆盖，
    /// 且旧会话的缓存身份在 remap 读取时结构性失配（即使物理清空被绕过）。
    /// 锁死的不变量：新会话/新一次捕获的 remap 不会拿上一场画面 tonemap 出
    /// result_sdr（那正是「切到 SDR 预览闪一下上一次热键唤醒画面」的根因）。
    #[test]
    fn placed_raw_cache_invalidated_across_sessions() {
        // 构造一场中的缓存身份与物理缓存条目（本测试独占这两个静态量）。
        let old = new_content_id();
        assert!(cache_belongs_to_current_session(old), "刚生成的缓存属当前会话");
        *PLACED_RAW.lock().unwrap() = Some(PlacedRawCache {
            id: old,
            data: Vec::new(),
            w: 0,
            h: 0,
            src_x: 0,
            src_y: 0,
        });
        *PENDING_REMAP.lock().unwrap() = Some((old.capture, None));
        let old_session = old.session;

        // 会话收尾（dismiss_session / hdr_edit_reset 共同调用点）。
        invalidate_placed_content();

        assert_ne!(old_session, current_session(), "收尾后会话号必须前进");
        assert!(
            !cache_belongs_to_current_session(old),
            "上一场/上一次捕获的缓存身份必须失配（结构性保证）"
        );
        assert!(PLACED_RAW.lock().unwrap().is_none(), "旧原始帧缓存必须被物理清空");
        assert!(PENDING_REMAP.lock().unwrap().is_none(), "旧早到覆盖暂存必须作废");

        // 新一场重新放置后的缓存属于当前会话，可被 remap 使用。
        let new = new_content_id();
        assert!(cache_belongs_to_current_session(new));
        *PLACED_RAW.lock().unwrap() = Some(PlacedRawCache {
            id: new,
            data: Vec::new(),
            w: 0,
            h: 0,
            src_x: 0,
            src_y: 0,
        });
        assert!(PLACED_RAW.lock().unwrap().is_some());
        // 清理，避免污染其它测试（本测试独占；防御式收尾）。
        invalidate_placed_content();
    }

    /// D50：去重键按「实际生效的逐屏映射决定」登记——前端随后下发的同义覆盖
    /// （判定结论 = 覆盖值）与键逐值相等 → 命中跳过重建/上传；映射值或 partial
    /// 不同则必须重建（不误跳过）。
    #[test]
    fn effective_remap_key_matches_same_mapping_request() {
        use crate::core::snapshot::ScreenOverride;
        let id = ContentId { session: 7, capture: 3 };
        let adj = crate::core::hdr::tonemap::ToneAdj::default();
        let effective = vec![ScreenOverride {
            mon_x: 0,
            mon_y: 0,
            mapped: Some(false),
            partial: false,
        }];
        let stored = SdrRemapKey {
            content: id,
            adj,
            overrides: Some(effective),
            partial: false,
        };
        let request = SdrRemapKey {
            content: id,
            adj,
            overrides: Some(vec![ScreenOverride {
                mon_x: 0,
                mon_y: 0,
                mapped: Some(false),
                partial: false,
            }]),
            partial: false,
        };
        assert_eq!(stored, request, "生效决定键必须与同义覆盖请求相等（去重命中）");
        let changed = SdrRemapKey {
            overrides: Some(vec![ScreenOverride {
                mon_x: 0,
                mon_y: 0,
                mapped: Some(true),
                partial: false,
            }]),
            ..request.clone()
        };
        assert_ne!(stored, changed, "映射值不同必须重建");
        let partial = SdrRemapKey {
            partial: true,
            ..request
        };
        assert_ne!(stored, partial, "部分映射键不得与普通键混用");
    }
}

/// 消费端显示决策：按**当前真实屏列表**算一次 `plan()` 下发（`06` 唯一真相）。
/// 前端只读该结果，不再自己推导默认显示/可用性/亮度。
/// 编号 = **Windows 显示器编号**（`MonitorInfo::display_num`），不按阅读序重排。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn hdr_display_plan(
    app: tauri::AppHandle,
    content_hdr: bool,
    view: Option<String>,
    mapping: Option<String>,
    // 逐屏映射意图按**屏幕原点**传（mon_x, mon_y, tier），避免前后端编号不一致
    screen_mapping: Vec<(i32, i32, String)>,
    // 选区并集矩形 [x0,y0,x1,y1]；给了就只把与选区相交的屏纳入决策
    // （亮度能力/支持集只按覆盖屏算；06 §5 显示逻辑以显示屏幕为准）。
    region: Option<Vec<f32>>,
    // 唤醒时鼠标(光标)所在屏的矩形 [x0,y0,x1,y1]：成品图的落点屏（06 §5）。
    // D38：唤醒瞬间由 `window_manager::record_hotkey_moment`（GetCursorPos →
    // 物理坐标命中显示器）唯一解析，前端只透传同一结果，焦点窗口不参与。
    landing: Option<Vec<f32>>,
    // 最终域判定结果（加标注后的最终合成帧是否超 SDR）；前端不传 = SDR。
    // 保存链会按真实最终合成帧重新算定 F（唯一权威）。
    final_hdr: Option<bool>,
) -> Result<crate::core::display::DisplayPlan, String> {
    use crate::core::display::{self, FinalDomain, Intent, MapMode, SaveFormats, Screen, View};
    let pv = |s: &str| match s {
        "hdr" => Some(View::Hdr),
        "sdr" => Some(View::Sdr),
        _ => None,
    };
    let pm = |s: &str| match s {
        "all" => Some(MapMode::All),
        "none" => Some(MapMode::None),
        "partial" => Some(MapMode::Partial),
        _ => None,
    };
    // MonitorInfo 内含 HMONITOR（非 Send），直接同步枚举（与既有调用点一致）。
    let mons = crate::core::sys::monitors::enumerate();
    let covered_only = |m: &crate::core::sys::monitors::MonitorInfo| -> bool {
        match region.as_deref() {
            Some(r) if r.len() == 4 => {
                let (x0, y0, x1, y1) = (m.rect.x as f32, m.rect.y as f32,
                                        (m.rect.x + m.rect.width) as f32,
                                        (m.rect.y + m.rect.height) as f32);
                r[0] < x1 && x0 < r[2] && r[1] < y1 && y0 < r[3]
            }
            _ => true,
        }
    };
    let screens: Vec<Screen> = mons
        .iter()
        .filter(|m| covered_only(m))
        .map(|m| Screen {
            num: m.display_num().max(1) as u32,
            hdr: m.hdr.is_hdr,
            sdr_white_nits: m.hdr.sdr_white_nits,
            rect_union_local: [
                m.rect.x as f32,
                m.rect.y as f32,
                (m.rect.x + m.rect.width) as f32,
                (m.rect.y + m.rect.height) as f32,
            ],
        })
        .collect();
    // 落点屏事实（**全体显示器**解析，不受选区覆盖屏过滤影响）——
    // 06 §5：支持集/亮度只看落点屏，与内容来源屏无关。
    let landing_info = landing.as_deref().and_then(|r| {
        if r.len() != 4 {
            return None;
        }
        let (cx, cy) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
        mons.iter()
            .find(|m| {
                let x0 = m.rect.x as f32;
                let y0 = m.rect.y as f32;
                cx >= x0
                    && cx < x0 + m.rect.width as f32
                    && cy >= y0
                    && cy < y0 + m.rect.height as f32
            })
            .map(|m| Screen {
                num: m.display_num().max(1) as u32,
                hdr: m.hdr.is_hdr,
                sdr_white_nits: m.hdr.sdr_white_nits,
                rect_union_local: [
                    m.rect.x as f32,
                    m.rect.y as f32,
                    (m.rect.x + m.rect.width) as f32,
                    (m.rect.y + m.rect.height) as f32,
                ],
            })
    });
    let containers = {
        let cfg = app.state::<crate::core::config::ConfigState>().read();
        SaveFormats::from(cfg.hdr_formats)
    };
    let final_domain = if final_hdr.unwrap_or(false) {
        FinalDomain::Hdr
    } else {
        FinalDomain::Sdr
    };
    let intent = Intent {
        view: view.as_deref().and_then(pv),
        mapping: mapping.as_deref().and_then(pm),
        screen_mapping: screen_mapping
            .iter()
            .filter_map(|(mx, my, s)| {
                let tier = pm(s)?;
                mons.iter()
                    .find(|m| m.rect.x == *mx && m.rect.y == *my)
                    .map(|m| (m.display_num().max(1) as u32, tier))
            })
            .collect(),
        // 落点屏 = **唤醒时鼠标(光标)所在屏**（06 §5；D38 无焦点回退），不是选区中心。
        landing_screen: landing_info.map(|s| s.num),
        landing: landing_info,
        containers,
        final_domain,
    };
    Ok(display::plan(content_hdr, &screens, &intent))
}
