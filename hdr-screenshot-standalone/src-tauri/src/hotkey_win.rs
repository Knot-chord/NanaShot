//! 全局热键自实现通道（r10 根治）：原生 RegisterHotKey + 隐藏顶层消息窗 +
//! 独立消息线程。替换 tauri-plugin-global-shortcut（其 Windows 实现同为
//! RegisterHotKey + 隐藏窗，但 23:44 后事件未到达 handler 时插件内部无日志
//! 可归因——自实现全链路打点 + 前台窗口指纹，一次定位「原神焦点热键失效」）。
//!
//! 消息窗必须是**隐藏顶层窗**（WS_EX_TOOLWINDOW 无 WS_VISIBLE，与
//! global-hotkey crate 同配方）：HWND_MESSAGE 只收消息不收 WM_DISPLAYCHANGE
//! 广播（修订 1），顶层窗可收——主副屏调换自动留痕并刷新 overlay 常驻几何。
//!
//! 链路：消息线程 GetMessage 循环 → WM_HOTKEY（nlog + 前台窗口指纹）→
//! run_on_main_thread → lib.rs on_hotkey_pressed 执行现有会话逻辑（与旧
//! 插件 handler 行为一致）。WM_DISPLAYCHANGE → 日志 + 主线程并集几何刷新。
//!
//! 强制退出（2026-10-28 建立，2026-11-29 用户裁定升级语义）：常驻热键 HOTKEY_ID_EMERG
//! （默认 Ctrl+Alt+Esc，可由设置「系统」页改绑）在本消息线程直接处理，绝不
//! 经 run_on_main_thread——本功能的前提恰是「主线程/窗口线程可能已卡死」。
//! 触发后：先对自家顶层窗 ShowWindowAsync(SW_HIDE) 把屏幕还给用户，然后
//! **直接终止整个进程**（ExitProcess）——托盘图标/后台一起没，需重新启动。
//! 与 Esc 的分工：Esc = 普通收口（只关截图会话，软件继续常驻）；本键 = 整软件退出。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_F1, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClassNameW, GetForegroundWindow,
    GetMessageW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterDeviceNotificationW, SendMessageTimeoutW,
    ShowWindowAsync, DEVICE_NOTIFY_WINDOW_HANDLE, DEV_BROADCAST_DEVICEINTERFACE_W,
    DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE, SW_HIDE,
    TranslateMessage, MSG, SMTO_ABORTIFHUNG, WINDOW_EX_STYLE, WM_APP, WM_DISPLAYCHANGE,
    WM_HOTKEY, WM_INPUT, WM_DEVICECHANGE, WNDCLASSW, WS_EX_TOOLWINDOW,
};

/// 热键 ID（消息窗上唯一注册一个热键）
const HOTKEY_ID: i32 = 1;
/// 连拍独立热键 ID（连拍全案 §4）：与主键 1 共存于同一常驻消息窗，
/// WM_HOTKEY 按 wparam ID 分派。进程启动注册一次，常驻生效。
const HOTKEY_ID_BURST: i32 = 4;
/// 统一强制退出（应急解套）热键 ID：常驻注册（启动即注、永不自动注销），与本窗
/// 其余键同一消息线程处理。默认 Ctrl+Alt+Esc。
const HOTKEY_ID_EMERG: i32 = 5;
/// GUID_DEVINTERFACE_DISPLAY_ADAPTER —— 外接显卡/显示适配器热插拔通知。
/// 与 `windows::Win32::Devices::Display::GUID_DEVINTERFACE_DISPLAY_ADAPTER` 同值；
/// 本地定义避免为单个 GUID 额外引入 Win32_Devices_Display feature。
const GUID_DEVINTERFACE_DISPLAY_ADAPTER: GUID =
    GUID::from_u128(0x5b45201d_f2f2_4f3b_85bb_30ff1f953599);
/// VK_ESCAPE（应急键主键）。
const VK_ESCAPE: u32 = 0x1B;
/// 心跳探测消息（缺口 5 存活矩阵）：health 线程 PostMessage 唤醒消息窗，
/// wndproc 处理时更新 logger 心跳——消息线程死/窗毁/循环坏都表现为心跳停。
const WM_HEARTBEAT: u32 = WM_APP + 3;
/// 主全局热键注册/注销的线程桥消息（WM_APP 私有段）：RegisterHotKey 要求
/// hwnd 属调用线程——set_hotkey/begin_hotkey_recording/关闭兜底恢复均跑在
/// 主线程，消息窗属本模块消息线程 → 跨线程注册实证失败 0x80070580
/// （RegisterHotKey 线程亲和）。wparam=mods 位、lparam=vk。
const WM_HOTKEY_REG: u32 = WM_APP + 4;
const WM_HOTKEY_UNREG: u32 = WM_APP + 5;
/// 连拍热键注册/注销的线程桥消息（WM_APP 私有段）：与 WM_HOTKEY_REG 同根因
/// （RegisterHotKey 线程亲和）——设置页改连拍键跑主线程，投递至此在消息线程注册。
const WM_BURST_REG: u32 = WM_APP + 6;
const WM_BURST_UNREG: u32 = WM_APP + 7;
/// 连拍反馈重绘路由消息（WM_APP 私有段）：burst_win 窗归本消息线程所有，worker 线程
/// 经 request_burst_repaint PostMessage 此消息请求重绘，wndproc 在归属线程串行 repaint，
/// 杜绝 worker 跨线程操作窗口与 DRAW 锁互锁死锁（连拍全案 2026-10-27 根治）。
const WM_BURST_PAINT: u32 = WM_APP + 8;
/// 应急解套热键注册/注销的线程桥消息（WM_APP 私有段）：与 WM_BURST_REG 同根因
/// （RegisterHotKey 线程亲和）——设置页改绑跑主线程，投递至此在消息线程注册。
const WM_EMERG_REG: u32 = WM_APP + 9;
const WM_EMERG_UNREG: u32 = WM_APP + 10;
// WM_APP + 11/12 曾为观测钩装卸的线程桥消息（投递到消息线程去装）：2026-11-02
// 对照实验定论「装在消息线程的钩从不派发（连本进程自己注入的 F24 都收不到）」，
// 装卸改在命令线程（Tauri 主线程，实测可收回调）直接执行，桥与两常量随之作废。
// 编号保留不再赋新语义（避免旧日志检索时同一段义对不上号）。
/// 消息窗类名（本进程唯一）
const MSG_CLASS: PCWSTR = windows::core::w!("NahidaHotkeyMsgWnd");

/// 应用句柄（消息线程 → 主线程会话逻辑投递用）
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
/// N1 修复（2026-11-27 压测）：热键通道在建窗之前 `preinit`——进程启动后
/// 0~0.6s 内按下主键不再丢失（旧实现 setup 才注册，窗口期按键静默吞掉）。
/// 此时 APP 还没挂上，WM_HOTKEY 无处投递 → 置此标志，`init` 挂上 APP 后
/// 在主线程补触发一次（只补一次，避免重复会话）。
static PENDING_PRESS: AtomicBool = AtomicBool::new(false);
/// 当前已注册的主键文本（preinit 与 setup 的口径对比；不一致则换绑）。
static CUR_TEXT: Mutex<String> = Mutex::new(String::new());
/// 消息窗句柄（isize 中转：tauri 依赖的 windows 版本与本 crate 不互认 HWND）
static MSG_HWND: OnceLock<isize> = OnceLock::new();
/// 消息线程注册失败的错误文本（跨线程桥回传：wndproc 注册失败时写入，命令
/// 线程 SendMessageTimeoutW 返回后读回——错误文本不能经消息返回值传递）
static REG_ERR: Mutex<Option<String>> = Mutex::new(None);
/// 已挂上的 AppHandle（Esc 原生兜底用；setup 之前为 None）。
pub(crate) fn app_handle() -> Option<tauri::AppHandle> {
    APP.get().cloned()
}

/// 消息窗句柄（isize 中转：tauri 依赖的 windows 版本与本 crate 不互认 HWND）
pub fn msg_hwnd() -> Option<isize> {
    MSG_HWND.get().copied()
}

/// init 幂等保护（进程生命周期只建一次消息窗/线程）
static INITED: AtomicBool = AtomicBool::new(false);
/// 应急解套热键当前是否注册成功（防坑③：撞车/被占用时供设置页展示占用提示）。
static EMERG_REGISTERED: AtomicBool = AtomicBool::new(false);

/// 应急解套热键是否已注册（设置「系统」页查询用；false = 被系统/他应用占用或解析失败）。
pub fn emergency_registered() -> bool {
    EMERG_REGISTERED.load(Ordering::SeqCst)
}

// ==================== 热键录制期「按键观测钩」（PowerToys 同源做法 · 2026-10-30 装 / 2026-11-02 E3 吞键实装） ====================
//
// 实机根因（用户 2026-10-29 回报「按 Ctrl+Shift+Esc 任务管理器直接弹出、设置页毫无反应」）：
// 组合若已被系统/他程序以 RegisterHotKey 占走，按键在系统层被消费，**WM_KEYDOWN 不会
// 投递到我们的焦点窗口**，WebView2 页面收不到任何事件 → 前端连“用户按了什么”都不知道，
// 只能靠超时猜测（旧看门狗）——既慢又指不出是哪一组。
//
// PowerToys Keyboard Manager 的录制面板能“看见”任意物理按键，靠的不是枚举热键表
// （Windows 无此公开接口，它也拿不到占用者名称），而是在 **WH_KEYBOARD_LL 上游**观察
// 物理按键：LL 钩子在所有 RegisterHotKey 消费之前先行回调。本钩照此配方，且严守：
//   · **观测永远透传；吞键是 E3 裁定的定点例外（2026-11-02 实装）**——同时满足
//     「录制期 + 前台窗属本进程 + 可录主键（A-Z/0-9/F1-F12/Esc）的按下事件」三条件才
//     Suppress（返回 1，事件止步·RegisterHotKey 不再派发·页面也收不到），其余一律
//     CallNextHookEx 透传，keyup 永不吞（防修饰/主键卡死）。取证③：PowerToys 检测窗
//     期间对**每个**事件逐键 Suppress（file-scoped 钩），本实现比它更窄——只吞改键
//     现场可能被全局热键吃掉的按下事件，他软件输入完全不受影响（前台判据挡住）；
//     与"接管输入的常规键盘钩"仍本质不同（那是本文件头部去钩子化纪律禁止的）；
//   · **仅录制期存在**——进入录制装、离开录制（取消/关窗/卸载）即卸，不留常驻钩；
//   · **回调零重活**——三次 GetAsyncKeyState + 一次前台 pid + 一次原子写，微秒级返回，
//     杜绝超时惩罚（低级钩超时会像滚动钩那样被系统静默摘除）。
// 用途有二：① 把"按下去但页面没反应"升级为"按下去的是这一组"的确指提示；② E3：
// 吞掉改键现场的按下事件，被占用/被本软件另两键占用的组合不再现场生效（任务管理器/
// Windows 截图等弹窗类劫持被止于钩上层）。注：吞键后"按键没到页面"是设计行为而非占用
// 证据——前端判定改为以观测快照为组合输入源（hotkey_observation 返回组合文本，前端
// 据此驱动提交/取消；set_* 的 RegisterHotKey 成败即全系统权威占用判据）。
//
// 吞键面已知边界（如实记录·E3 裁定原文即吞"可录主键"全集）：改键期间本软件自己的
// RegisterHotKey 热键（含应急 Ctrl+Alt+Esc）也不会现场生效；若改键现场页面 JS 卡死，
// 收口靠鼠标关设置窗（close_settings_window 无条件卸钩兜底）。
//
// 2026-11-05/06 生产实证（定论）：主进程（含 WebView2/Chromium 的完整 GUI 进程）里装
// WH_KEYBOARD_LL，SetWindowsHookExW 返回 Ok（installed=true）、专用线程存活并泵消息数秒，
// 但回调**恒 0**——阻塞 GetMessageW 与 PeekMessage 轮询两种泵都试过、每一轮录制无一例外，
// 钩装上却从不被调用，故进程内 E3 吞键从未发生（任务管理器照弹）。而键盘 Raw Input 每轮
// 都收到物理键并能发布快照（Ctrl+S 案例实证前端改键成功）。同款 LL 钩写法放进干净独立
// 进程（hookprobe.exe）却能收到回调并成功吞键——教训正是「独立进程探针可用 ≠ 生产进程
// 可用」，别被测试方法误导。
//
// 定型方案（2026-11-06）：E3 吞键下沉到**独立子进程**（src/bin/hkswallow.rs，录制期由
// begin 拉起、end 收口）——本机唯一被证明能真正拦下 Ctrl+Shift+Esc 的路径。子进程专职在
// 「本软件为前台」时吞掉可录主键按下（return 1），并经 stdout 把组合回报本进程发布进观测
// 快照（吞键后物理键不进本软件页面，捕获必须来自子进程）。主进程侧：① 进程内 LL 钩已彻底
// 移除（回调恒 0 的死机制，不留误导日志）；② obs_note_raw_key（键盘 Raw Input）作只观测
// 第二源，与子进程成败解耦——子进程拉起失败时占用点名仍走 Raw Input（无拦截能力，只是
// 本轮不吞键）。诚实边界：Ctrl+Alt+Del / Win+L 是内核级 SAS/系统保留，任何用户态钩都拦
// 不住，UI 须如实告知（不假装能吞）。

/// Raw Input 观测源开闸：begin_hotkey_observe 一进录制现场就开，退出录制/关窗兜底关。
/// 与吞键子进程解耦——子进程负责 E3 吞键并回报组合，Raw Input 作只观测的第二源
/// （无拦截能力），两路都写同一观测快照（OBS_TS/OBS_META）。
static OBS_RAW_ARMED: AtomicBool = AtomicBool::new(false);
/// 最后一次“我们窗为前台时按下的合法主键组合”的墙钟毫秒（0 = 本次录制尚无捕获）。
/// 与 `OBS_META` 配对写（先写数据后写时间戳），读取端以时间戳为“有货”判据。
static OBS_TS: AtomicU64 = AtomicU64::new(0);
/// 最后一次捕获的 mods/vk/序号打包：mods 位 0..5、vk 位 8..15、序号位 16..31（递增，
/// 供前端区分同一毫秒内的重复捕获；u32 零额外字段成本）。
static OBS_META: AtomicU32 = AtomicU32::new(0);
/// 捕获日志上次时刻（ms）：吞键子进程回报/Raw Input 写日志必须节流（防长按刷屏）。
static OBS_LOG_TS: AtomicU64 = AtomicU64::new(0);
/// 捕获日志节流间隔（ms）：同一波按键只留一行证据（够定位即可，不刷屏）。
const OBS_LOG_MIN_INTERVAL_MS: u64 = 500;

// 观测取证计数（退出录制时一次性打印，定位「捕获断在哪一环」）：
/// 剔除的纯修饰键条数（Shift/Ctrl/Alt/Win 单独按下，不构成可设组合）
static OBS_N_VK: AtomicU32 = AtomicU32::new(0);
/// 剔除的「前台窗不属本进程」条数（改键现场被别的窗抢走）
static OBS_N_FG: AtomicU32 = AtomicU32::new(0);
/// 最后一次判前台时看到的窗口归属 pid（0=取不到前台窗）
static OBS_FG_PID: AtomicU32 = AtomicU32::new(0);
/// E3 吞键子进程回报并已发布的条数（子进程吞掉后回报的组合数）
static OBS_N_HELPER: AtomicU32 = AtomicU32::new(0);
/// Raw Input 第二源发布条数（与子进程回报分计，交叉定位捕获来源）
static OBS_N_RAW: AtomicU32 = AtomicU32::new(0);

/// E3 吞键子进程句柄（录制期由 begin 拉起、end 收口 TerminateProcess；Mutex 保证
/// begin/end 幂等不双开）。子进程 = src/bin/hkswallow.rs，专职在本软件为前台时吞掉
/// 可录主键按下（打断已注册热键启动），并经 stdout 回报组合供本进程发布快照。
static SWALLOW_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);

/// 捕获现场写入：顺序 = 先 META 后 TS（TS 是发布标志，写它时数据必已就位）。
fn obs_publish(now_ms: u64, mods: u32, vk: u32) {
    let seq = (OBS_META.load(Ordering::Relaxed) >> 16) + 1;
    OBS_META.store(
        (mods & 0x3F) | ((vk & 0xFF) << 8) | (seq << 16),
        Ordering::SeqCst,
    );
    OBS_TS.store(now_ms, Ordering::SeqCst);
}

/// 「改键期吞到注入组合」的中性信号哨兵 vk（0xFF 无真实键码占用）：代表“系统功能键
/// （如 PrtSc 系统截图）已被系统占用、已拦下”，前端据此只提示、不提交注册。
const SYSKEY_NOTICE_VK: u32 = 0xFF;
/// 上哨兵对应的前端识别文本（不与任何真实组合文本冲突）。
const SYSKEY_NOTICE_TEXT: &str = "__SYSKEY__";

/// 读回捕获现场：(时间戳 ms, 组合文本)；时间戳 0 = 本次录制内无捕获。
fn obs_read() -> (u64, String) {
    let now_ms = OBS_TS.load(Ordering::SeqCst);
    if now_ms == 0 {
        return (0, String::new());
    }
    let meta = OBS_META.load(Ordering::SeqCst);
    let vk = (meta >> 8) & 0xFF;
    if vk == SYSKEY_NOTICE_VK {
        return (now_ms, SYSKEY_NOTICE_TEXT.to_string());
    }
    (
        now_ms,
        display(&HotKey { mods: meta & 0x3F, vk }),
    )
}

/// 拉起 E3 吞键子进程（begin 调用，幂等）：定位 current_exe 同级目录的 hkswallow.exe，
/// CREATE_NO_WINDOW 无窗口拉起，参数传本进程 pid（子进程据此只在「本软件为前台」时吞键）。
/// 子进程 stdout 起专用读线程，把回报的 "mods vk" 行发布进观测快照（吞键后物理键不进
/// 本软件页面，捕获必须来自子进程；Raw Input 作只观测第二源）。
fn spawn_swallow_helper() {
    // 幂等：先收口可能残留的上一子进程。
    stop_swallow_helper();
    let Ok(exe) = std::env::current_exe() else {
        crate::nlog_warn!("[hotkey] 吞键子进程拉起跳过：取不到 current_exe");
        return;
    };
    let Some(helper) = exe.parent().map(|d| d.join("hkswallow.exe")) else {
        crate::nlog_warn!("[hotkey] 吞键子进程拉起跳过：无父目录");
        return;
    };
    if !helper.exists() {
        crate::nlog_warn!(
            "[hotkey] ⚠ 吞键子进程不存在（{}）——本轮不吞键（占用点名仍走 Raw Input）",
            helper.display()
        );
        return;
    }
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    // CREATE_NO_WINDOW：子进程无控制台窗口（不闪黑框）。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let pid = unsafe { GetCurrentProcessId() };
    match Command::new(&helper)
        .arg(pid.to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            if let Some(so) = child.stdout.take() {
                std::thread::Builder::new()
                    .name("hkswallow-read".into())
                    .spawn(move || helper_stdout_pump(so))
                    .ok();
            }
            crate::nlog!(
                "[hotkey] E3 吞键子进程已拉起（pid={} · 目标前台 pid={pid}）",
                child.id()
            );
            *SWALLOW_CHILD.lock().unwrap() = Some(child);
        }
        Err(e) => crate::nlog_warn!(
            "[hotkey] ⚠ 吞键子进程拉起失败（{e}）——本轮不吞键（占用点名仍走 Raw Input）"
        ),
    }
}

/// 收口吞键子进程（end 调用，幂等）：TerminateProcess 强杀 + wait 回收。子进程内另有
/// 父进程存活看门狗兜底（父崩溃则自清理），正常路径由此显式收口。
fn stop_swallow_helper() {
    if let Some(mut child) = SWALLOW_CHILD.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// 吞键子进程 stdout 读线程：逐行解析 "mods vk"，发布进观测快照（与 Raw Input 同一
/// 快照/同一前端轮询）。子进程被 kill 后管道 EOF，读循环自然结束、线程退出。
fn helper_stdout_pump(so: std::process::ChildStdout) {
    use std::io::BufRead;
    let reader = std::io::BufReader::new(so);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let mut it = line.split_whitespace();
        let Some(first) = it.next() else { continue };
        // "I …" = 子进程吞掉了一组**注入**组合（系统功能键的翻译产物，如 PrtSc→Win+Shift+S）：
        // 发布 vk 哨兵信号，前端只提示“系统功能键已占用、已拦下”、不提交注册（避免误设热键）。
        if first == "I" {
            let now = crate::window_manager::now_ms_pub();
            obs_publish(now, 0, SYSKEY_NOTICE_VK);
            if now - OBS_LOG_TS.load(Ordering::Relaxed) >= OBS_LOG_MIN_INTERVAL_MS {
                OBS_LOG_TS.store(now, Ordering::Relaxed);
                crate::nlog!("[hotkey] 吞键子进程拦下注入的系统功能键(E3)（如 PrtSc 系统截图）");
            }
            continue;
        }
        let Some(vs) = it.next() else { continue };
        let (Ok(mods), Ok(vk)) = (first.parse::<u32>(), vs.parse::<u32>()) else {
            continue;
        };
        let now = crate::window_manager::now_ms_pub();
        obs_publish(now, mods, vk);
        OBS_N_HELPER.fetch_add(1, Ordering::Relaxed);
        // 捕获留痕（500ms 节流，与 Raw Input 共用时锤）：行首写明来源=吞键子进程。
        if now - OBS_LOG_TS.load(Ordering::SeqCst) >= OBS_LOG_MIN_INTERVAL_MS {
            OBS_LOG_TS.store(now, Ordering::SeqCst);
            crate::nlog!(
                "[hotkey] 吞键子进程回报并已吞(E3) {}",
                display(&HotKey { mods, vk })
            );
        }
    }
}

/// 前台窗类名（捕获留痕用：区分“前台是自家设置窗”还是“已交给别的窗”）；失败回退
/// 句柄十六进制，日志不因取证失败而中断。
unsafe fn fg_class(fg: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = GetClassNameW(fg, &mut buf);
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        format!("hwnd=0x{:X}", fg.0 as usize)
    }
}

/// 是否纯修饰键（Shift/Ctrl/Alt/Win 及左右变体）：吞键/观测只认「非修饰主键」，
/// 修饰键单独按下不构成可设组合（上报它会让前端拿到无主键的残缺组合）。全开放后
/// 主键范围不再设白名单——任意非修饰键都可尝试注册，由 RegisterHotKey 成败定占用。
fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 // VK_SHIFT / VK_CONTROL / VK_MENU
            | 0x5B | 0x5C // VK_LWIN / VK_RWIN
            | 0xA0..=0xA5 // VK_LSHIFT..VK_RMENU（左右变体）
    )
}

/// 当前修饰键按下态（GetAsyncKeyState 高位置判定；左右键合并，与 RegisterHotKey
/// 的 MOD_CONTROL/ALT/SHIFT 语义一致，不带 MOD_NOREPEAT）。
/// Win 键也要收（2026-10-30 实机补）：用户拿 Win+Shift+S（Windows 截图）试占用时，
/// 不含 Win 会把它报成“Shift+S”——报出来的名字对不上用户按的那一组，提示看着像
/// “名字不合法”而不是“已被占用”。2026-11-06 全开放后 Win 已是一等修饰键（parse 认
/// MOD_WIN、display 渲染“Win”）：obs_mods 收 Win 既保上报名字准确，也让 Win 组合能
/// 原样往返提交路径（快照文本 → set_* → RegisterHotKey 权威判占用）。
unsafe fn obs_mods() -> u32 {
    let mut m = 0u32;
    if (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16) & 0x8000 != 0 {
        m |= MOD_CONTROL.0;
    }
    if (GetAsyncKeyState(VK_MENU.0 as i32) as u16) & 0x8000 != 0 {
        m |= MOD_ALT.0;
    }
    if (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16) & 0x8000 != 0 {
        m |= MOD_SHIFT.0;
    }
    if (GetAsyncKeyState(VK_LWIN.0 as i32) as u16) & 0x8000 != 0
        || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16) & 0x8000 != 0
    {
        m |= MOD_WIN.0;
    }
    m
}

/// 键盘 Raw Input 观测源（2026-11-02 双源发布·只观测不吞键）：录制期且前台属本
/// 进程时，把物理按下键发布进与钩同一条观测快照（OBS_TS/OBS_META），前端同一条
/// `hotkey_observation` 轮询即可拿到。
/// 为何需要：与钩成败**解耦**的第二源——钩装不上（极端环境/被安全产品拦）时，占用
/// 点名与吞键后的提交输入源不至于同时挂掉（Raw Input 是本进程另一条能看见物理按键的
/// 通道）。Raw Input 无拦截能力，本路径只观测不吞键；钩可用时两源写同一快照，前端无感。
/// 调用点：消息线程 WM_INPUT 派发内（input_raw::on_raw_input）——观测钩迁入
/// 命令线程后两源可能不同线程，发布均为 SeqCst 单字写（META 打包一次写、TS 作发布
/// 标志），竞态最坏跳一帧不撕快照；零重活纪律与钩回调一致（日志走既有 500ms 节流）。
pub fn obs_note_raw_key(vk: u32, down: bool) {
    if !down || !OBS_RAW_ARMED.load(Ordering::SeqCst) {
        return;
    }
    if is_modifier_vk(vk) {
        OBS_N_VK.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut pid = 0u32;
    let fg = unsafe { GetForegroundWindow() };
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    if pid != unsafe { GetCurrentProcessId() } {
        OBS_N_FG.fetch_add(1, Ordering::Relaxed);
        OBS_FG_PID.store(pid, Ordering::Relaxed);
        return;
    }
    let mods = unsafe { obs_mods() };
    let now = crate::window_manager::now_ms_pub();
    obs_publish(now, mods, vk);
    OBS_N_RAW.fetch_add(1, Ordering::Relaxed);
    // 与钩共用节流时锤：同一波按键只留一行，但源不混（行首写明 Raw Input）。
    if now - OBS_LOG_TS.load(Ordering::SeqCst) >= OBS_LOG_MIN_INTERVAL_MS {
        OBS_LOG_TS.store(now, Ordering::SeqCst);
        crate::nlog!(
            "[hotkey] Raw Input 观测到 {}（前台窗 {}）",
            display(&HotKey { mods, vk }),
            unsafe { fg_class(fg) }
        );
    }
}

/// 全局 Alt 按下状态（2026-10-09 触控板手势冲突根治；S1 自 scroll/hooks.rs 迁入）：
/// Raw Input 键盘 make/break 跟踪（VK_MENU，input_raw::on_raw_input 写入）。
/// 页面 keydown 依赖 overlay 焦点——Alt 被系统吞（菜单激活）/WebView2 未转发
/// keydown 时页面直收不可靠（用户实机：按住 Alt 双指滑仍间歇性退化为平移）；
/// Raw Input 直投消息窗不经前台分发，全局可靠。前端 done 态轮询 os_alt_down()
/// 兑底 altActive 判定。
static ALT_DOWN: AtomicBool = AtomicBool::new(false);
/// Alt make 时刻（防卡死锚点）：break 丢失时 ALT_DOWN 残留 true，超时强制回落。
static ALT_EVT_MS: AtomicU64 = AtomicU64::new(0);

/// Alt make/break 跟踪写入口（input_raw 键盘分支调用，消息线程）：静默更新
/// 无打点（高频修饰键，不刷屏）；make/break 对由 OS 保证配对投递。
pub fn note_alt_raw(is_break: bool) {
    ALT_DOWN.store(!is_break, Ordering::SeqCst);
    if !is_break {
        ALT_EVT_MS.store(crate::window_manager::now_ms_pub(), Ordering::SeqCst);
    }
}

/// 全局 Alt 按下判定（前端 done 态 Alt+滚轮图层循环手势兑底，2026-10-09）：
/// Raw Input make/break 跟踪为主 + GetAsyncKeyState 实时查询兜底——前者
/// 全局可靠（不依赖 overlay 焦点/消息路由），后者无状态自愈（break 丢失后
/// ALT_DOWN 超时回落时仍能顶住真实长按）。超时 15s：Alt 长按 15s 内必有
/// 后续事件（松开 break），无事件即 break 丢失 → 强制回落防永久卡死。
pub fn os_alt_down() -> bool {
    if ALT_DOWN.load(Ordering::SeqCst) {
        let t = ALT_EVT_MS.load(Ordering::SeqCst);
        if crate::window_manager::now_ms_pub().saturating_sub(t) > 15_000 {
            ALT_DOWN.store(false, Ordering::SeqCst);
        } else {
            return true;
        }
    }
    unsafe { (GetAsyncKeyState(VK_MENU.0 as i32) as u16) & 0x8000 != 0 }
}

/// 进入录制：清零现场 + 开 Raw Input 第二源 + 拉起独立吞键子进程（E3）。
/// 返回 true = 已开启观测。子进程拉起失败（找不到 hkswallow.exe / spawn 报错）时本轮
/// 不吞键，占用点名仍靠 Raw Input 第二源；成败见 spawn_swallow_helper 内日志。
pub fn begin_hotkey_observe() -> bool {
    // 清零：上一轮录制的残留不得泄进本轮。
    OBS_TS.store(0, Ordering::SeqCst);
    OBS_META.store(0, Ordering::SeqCst);
    OBS_N_VK.store(0, Ordering::SeqCst);
    OBS_N_FG.store(0, Ordering::SeqCst);
    OBS_N_HELPER.store(0, Ordering::SeqCst);
    OBS_N_RAW.store(0, Ordering::SeqCst);
    OBS_FG_PID.store(0, Ordering::SeqCst);
    // Raw Input 第二源与子进程成败解耦：先进闸，占用点名不挂在子进程链上（无拦截能力）。
    OBS_RAW_ARMED.store(true, Ordering::SeqCst);
    // E3 吞键下沉独立子进程（本机唯一被证明能真正拦下系统 shell 热键的路径）。
    spawn_swallow_helper();
    true
}

/// 退出录制：关 Raw Input 第二源 → 收口吞键子进程（kill+wait）→ 打印本轮计数。幂等：
/// 退出录制 / 关窗兜底 / 页面销毁均经此，与 begin 配对，子进程零常驻。
pub fn end_hotkey_observe() {
    OBS_RAW_ARMED.store(false, Ordering::SeqCst);
    stop_swallow_helper();
    crate::nlog!(
        "[hotkey] 观测本轮计数：E3 吞键子进程回报 {} · Raw Input 源 {} · 纯修饰键剔除 {} · 前台非本进程 {}（末次 pid {}）· 本进程 pid {}（与末次前台对比：相等=录制现场在本窗）",
        OBS_N_HELPER.load(Ordering::SeqCst),
        OBS_N_RAW.load(Ordering::SeqCst),
        OBS_N_VK.load(Ordering::SeqCst),
        OBS_N_FG.load(Ordering::SeqCst),
        OBS_FG_PID.load(Ordering::SeqCst),
        unsafe { GetCurrentProcessId() }
    );
}

/// 录制期取回最后一次被截获的组合：返回 (时间戳 ms, 组合文本)；(0, "") = 无。
/// 时间戳供前端自行判新旧（与本次录制起点对比，不吃上一轮残留）。
pub fn hotkey_observation() -> (u64, String) {
    obs_read()
}

/// 心跳探测（缺口 5）：health 线程每拍 PostMessage WM_HEARTBEAT 到消息窗——
/// 消息线程存活时 wndproc 处理它并更新 logger 心跳；线程死/窗毁/循环坏则
/// 心跳停，health 死检 >20s 判死。返回 false = 通道未就绪（init 失败/未调用）。
pub fn heartbeat_probe() -> bool {
    let Some(h) = MSG_HWND.get().copied() else {
        return false;
    };
    unsafe {
        PostMessageW(
            Some(HWND(h as *mut _)),
            WM_HEARTBEAT,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    }
}

/// 连拍反馈重绘请求（worker 线程调用，非阻塞 PostMessage）：投递 WM_BURST_PAINT 到
/// 本消息窗，由归属线程 wndproc 串行执行 burst_win::repaint（连拍死锁根治：窗口 API
/// 只在归属线程跑，worker 绝不直接 SetWindowPos/ShowWindow 他线程窗）。
pub fn request_burst_repaint() {
    let Some(h) = msg_hwnd() else { return };
    unsafe {
        let _ = PostMessageW(
            Some(HWND(h as *mut _)),
            WM_BURST_PAINT,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// 热键组合（解析产物：RegisterHotKey 直接可用）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HotKey {
    /// HOT_KEY_MODIFIERS 位（MOD_CONTROL/MOD_ALT/MOD_SHIFT/MOD_WIN/MOD_NOREPEAT）
    pub mods: u32,
    /// 主键虚拟键码（任意非修饰键：A-Z/0-9/F1-F24/Esc/编辑键/标点等，见 key_vk）
    pub vk: u32,
}

/// 应急解套默认热键：Ctrl+Alt+Esc。必须带修饰键——裸 Esc 常驻注册会劫持全系统
/// Esc 语义（取消/退出/游戏内映射），与零钩子纪律的初衷相背。
pub fn default_emergency_hotkey() -> HotKey {
    HotKey {
        mods: MOD_CONTROL.0 | MOD_ALT.0,
        vk: VK_ESCAPE,
    }
}

/// 默认热键：Shift+F1（文档第六部分口径，与配置默认值一致）
pub fn default_hotkey() -> HotKey {
    HotKey {
        mods: MOD_SHIFT.0,
        vk: VK_F1.0 as u32,
    }
}

/// 解析热键字符串（"Shift+F1" / "Ctrl+Alt+A" / "Win+Shift+F5" / "Ctrl+Alt+Esc"）→ HotKey。
/// 修饰键支持 Ctrl / Alt / Shift / Win；主键支持 A-Z / 0-9 / F1-F24 / Esc / 编辑键 /
/// 标点 / 小键盘，及任意未命名 vk 的通用兜底 "VK_{hex}"（与 display 严格互逆）。
/// 能否设成由调用方 RegisterHotKey 成败动态判定 + has_modifier 裸键安全门；解析失败
/// 返回 None（调用方回退默认键，降级可观测）。
pub fn parse(text: &str) -> Option<HotKey> {
    let mut mods = 0u32;
    let mut vk: Option<u32> = None;
    for part in text.split('+').map(str::trim) {
        match part.to_ascii_uppercase().as_str() {
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL.0,
            "ALT" => mods |= MOD_ALT.0,
            "SHIFT" => mods |= MOD_SHIFT.0,
            "WIN" | "WINDOWS" | "LWIN" | "RWIN" => mods |= MOD_WIN.0,
            other => {
                if vk.is_some() {
                    return None; // 多个主键非法（"Ctrl+A+B"）
                }
                vk = Some(key_vk(other)?);
            }
        }
    }
    Some(HotKey {
        // 长按只触发一次（对齐直觉，防事件风暴）
        mods: mods | MOD_NOREPEAT.0,
        vk: vk?,
    })
}

/// 主键文本 → 虚拟键码（parse 已把文本转大写）：A-Z / 0-9 走单字符 ASCII；F1-F24 /
/// 小键盘 Num0-9 / 编辑键 / 标点走命名表；任意未命名 vk 走通用兜底 "VK_{hex}"
/// （display 的兜底产物，保证文本往返闭环、不因命名缺口而"设不了"）。其他返回 None。
fn key_vk(text: &str) -> Option<u32> {
    // 单字符字母/数字：VK = ASCII（parse 已大写化）。
    if text.len() == 1 {
        let c = text.chars().next()?;
        if c.is_ascii_alphanumeric() {
            return Some(c.to_ascii_uppercase() as u32);
        }
    }
    // 功能键 F1-F24。
    if let Some(n) = text.strip_prefix('F').and_then(|s| s.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x70 + (n - 1));
        }
    }
    // 小键盘 Num0-Num9。
    if let Some(n) = text.strip_prefix("NUM").and_then(|s| s.parse::<u32>().ok()) {
        if n <= 9 {
            return Some(0x60 + n);
        }
    }
    // 通用兜底：VK_{hex}（display 对未命名 vk 的产物，严格互逆）。
    if let Some(hex) = text.strip_prefix("VK_") {
        return u32::from_str_radix(hex, 16).ok();
    }
    Some(match text {
        "ESC" | "ESCAPE" => VK_ESCAPE,
        "SPACE" => 0x20,
        "TAB" => 0x09,
        "ENTER" | "RETURN" => 0x0D,
        "BACKSPACE" => 0x08,
        "UP" => 0x26,
        "DOWN" => 0x28,
        "LEFT" => 0x25,
        "RIGHT" => 0x27,
        "PRTSC" | "PRINTSCREEN" => 0x2C,
        "INSERT" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PGUP" | "PAGEUP" => 0x21,
        "PGDN" | "PAGEDOWN" => 0x22,
        "-" => 0xBD,
        "=" => 0xBB,
        "[" => 0xDB,
        "]" => 0xDD,
        ";" => 0xBA,
        "'" => 0xDE,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        "`" => 0xC0,
        "\\" => 0xDC,
        _ => return None,
    })
}

/// 热键文本展示（日志用，与配置文本同格式）
pub fn display(hk: &HotKey) -> String {
    let mut parts = Vec::new();
    if hk.mods & MOD_CONTROL.0 != 0 {
        parts.push("Ctrl");
    }
    if hk.mods & MOD_ALT.0 != 0 {
        parts.push("Alt");
    }
    if hk.mods & MOD_SHIFT.0 != 0 {
        parts.push("Shift");
    }
    // Win 修饰（2026-11-06 全开放：parse 已认 Win，可被设为热键，能否注册由
    // RegisterHotKey 动态判定）：名字如实写全，与 parse/key_vk 严格互逆。
    if hk.mods & MOD_WIN.0 != 0 {
        parts.push("Win");
    }
    let key = match hk.vk {
        0x70..=0x87 => format!("F{}", hk.vk - 0x70 + 1),
        0x30..=0x39 => (((hk.vk - 0x30) as u8 + b'0') as char).to_string(),
        0x41..=0x5A => ((hk.vk as u8) as char).to_string(),
        0x60..=0x69 => format!("Num{}", hk.vk - 0x60),
        VK_ESCAPE => "Esc".to_string(),
        0x20 => "Space".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x08 => "Backspace".to_string(),
        0x26 => "Up".to_string(),
        0x28 => "Down".to_string(),
        0x25 => "Left".to_string(),
        0x27 => "Right".to_string(),
        0x2C => "PrtSc".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x24 => "Home".to_string(),
        0x23 => "End".to_string(),
        0x21 => "PgUp".to_string(),
        0x22 => "PgDn".to_string(),
        0xBD => "-".to_string(),
        0xBB => "=".to_string(),
        0xDB => "[".to_string(),
        0xDD => "]".to_string(),
        0xBA => ";".to_string(),
        0xDE => "'".to_string(),
        0xBC => ",".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xC0 => "`".to_string(),
        0xDC => "\\".to_string(),
        v => format!("VK_{v:X}"),
    };
    parts.push(key.as_str());
    parts.join("+")
}

/// 初始化热键通道（进程启动 setup 调用一次，幂等）：
/// spawn 消息线程 → 线程内创建隐藏顶层消息窗 + 注册热键 → 结果经 channel
/// 同步回传（setup 据此弹注册失败 MessageBox，保留可观测降级铁律）。
/// 之后 WM_HOTKEY 经 run_on_main_thread 投递主线程执行会话逻辑。
/// 早期注册（N1 修复）：Tauri 建窗之前调用——只建消息窗 + 注册热键，不需要 AppHandle。
/// 失败会复位 INITED，让 setup 的 `init` 走原路径重试（错误仍经 setup 的 MessageBox 暴露）。
pub fn preinit(text: &str) -> Result<(), String> {
    if INITED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let hk = parse(text).unwrap_or_else(default_hotkey);
    let hk_text = display(&hk);
    // 初始化结果回传通道类型（Sender/Receiver 复用）
    type InitAck = Result<(), String>;
    let (tx, rx): (std::sync::mpsc::Sender<InitAck>, Receiver<InitAck>) = channel();
    std::thread::Builder::new()
        .name("hotkey-msg".into())
        .spawn(move || {
        let result = (|| -> Result<(), String> {
            let hwnd = create_msg_window().map_err(|e| format!("消息窗创建失败: {e}"))?;
            MSG_HWND.set(hwnd).ok();
            register(hk).map_err(|e| format!("热键 {hk_text} 注册失败: {e}"))?;
            crate::nlog!(
                "[hotkey] 自实现通道就绪：消息窗 hwnd={} 热键 {}（消息线程）",
                hwnd,
                hk_text
            );
            Ok(())
        })();
        let _ = tx.send(result);
        crate::nlog!("[hotkey] 消息线程进入消息循环（线程 = hotkey-msg）");
        message_loop();
        crate::nlog!("[hotkey] 消息线程退出（循环结束）");
    })
        .expect("hotkey-msg 线程创建失败");
    let r = match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(r) => r,
        Err(RecvTimeoutError::Timeout) => {
            Err("热键通道初始化超时（消息线程未就绪）".to_string())
        }
        Err(RecvTimeoutError::Disconnected) => {
            Err("热键通道初始化失败（消息线程退出）".to_string())
        }
    };
    match &r {
        Ok(()) => {
            *CUR_TEXT.lock().unwrap() = text.to_string();
            crate::nlog!("[hotkey] 早期注册完成 {}（建窗之前，0~0.6s 窗口期不再丢键）", text);
        }
        Err(e) => {
            INITED.store(false, Ordering::SeqCst);
            crate::nlog!("[hotkey] 早期注册失败（交 setup 重试）: {e}");
        }
    }
    r
}

/// setup 入口：挂 APP + 补触发早期按键 + 必要时换绑。早期 `preinit` 已建通道则复用。
pub fn init(app: tauri::AppHandle, text: &str) -> Result<(), String> {
    let r = preinit(text);
    APP.set(app).ok();
    // 早期按键补触发：preinit 期按下的主键没有 APP 可投递，这里补一次（主线程执行）
    if PENDING_PRESS.swap(false, Ordering::SeqCst) {
        if let Some(a) = APP.get() {
            let a = a.clone();
            crate::nlog!("[hotkey] 早期按键补触发（preinit 期按下，APP 已就绪）");
            let _ = a.clone().run_on_main_thread(move || {
                crate::on_hotkey_pressed(&a);
            });
        }
    }
    r.as_ref()?;
    // 配置键与早期注册键不一致（早期读盘与 setup 之间被改）→ 换绑
    let cur = CUR_TEXT.lock().unwrap().clone();
    if cur == text {
        return Ok(());
    }
    let hk = parse(text).unwrap_or_else(default_hotkey);
    unregister();
    match register(hk) {
        Ok(()) => {
            *CUR_TEXT.lock().unwrap() = text.to_string();
            crate::nlog!("[hotkey] 换绑为 setup 配置键 {}", display(&hk));
            Ok(())
        }
        Err(e) => Err(format!("热键 {text} 注册失败: {e}")),
    }
}

/// 注册热键（换键时调用方先 unregister；注册失败 = 键被其他应用占用）。
/// 必须在消息窗归属线程调用（RegisterHotKey 线程亲和；跨线程注册实证失败 0x80070580）。
pub fn register(hk: HotKey) -> Result<(), String> {
    let Some(&hwnd_isize) = MSG_HWND.get() else {
        return Err("消息窗未初始化".to_string());
    };
    let hwnd = HWND(hwnd_isize as *mut _);
    // HOT_KEY_MODIFIERS 在 windows 0.62 为结构体（.0 取 u32 位）
    let mods = unsafe {
        std::mem::transmute::<u32, HOT_KEY_MODIFIERS>(hk.mods)
    };
    unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, mods, hk.vk) }
        .map_err(|e| format!("{e}"))
        .inspect(|_| {
            crate::nlog!("[hotkey] 注册成功 {}（消息窗 id={HOTKEY_ID}）", display(&hk));
        })
}

/// 注销当前热键（录制期间/换键前；幂等——未注册时失败静默忽略）。
pub fn unregister() {
    if let Some(&hwnd_isize) = MSG_HWND.get() {
        let hwnd = HWND(hwnd_isize as *mut _);
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        }
        crate::nlog!("[hotkey] 已注销当前热键");
    }
}

/// 命令线程请求「在消息线程注册主全局热键」（跨线程桥——跨线程
/// RegisterHotKey 失败 0x80070580 根因修复，r-bridge 2026-10）。
/// 成功 Ok(())；失败 Err（错误文本经 REG_ERR 回传：键被占用/消息线程无响应等）。
pub fn send_hotkey_register(hk: HotKey) -> Result<(), String> {
    let Some(&h) = MSG_HWND.get() else {
        return Err("消息窗未初始化".to_string());
    };
    *REG_ERR.lock().unwrap() = None;
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(h as *mut _),
            WM_HOTKEY_REG,
            WPARAM(hk.mods as usize),
            LPARAM(hk.vk as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
    };
    if sent.0 == 0 {
        return Err("消息线程无响应（注册超时）".to_string());
    }
    if result == 0 {
        return Err(REG_ERR
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| "注册失败（未知原因）".to_string()));
    }
    Ok(())
}

/// 命令线程请求「在消息线程注销主全局热键」（跨线程桥，幂等）。
pub fn send_hotkey_unregister() -> bool {
    let Some(&h) = MSG_HWND.get() else {
        return false;
    };
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(h as *mut _),
            WM_HOTKEY_UNREG,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
    };
    sent.0 != 0
}

/// 按配置注册/换绑连拍热键（连拍全案 §4）：先注销旧连拍键再注册新键。
/// 防撞：解析后与主 `hotkey` mods+vk 完全相同 → 拒绝注册 + WARN（不双开）。
/// 解析失败/与主键撞 → 保持未注册并返回 Err/Ok(())（调用方据日志归因）。
pub fn apply_burst_hotkey(main: &str, burst: &str) -> Result<(), String> {
    let Some(bhk) = parse(burst) else {
        let _ = send_burst_unregister();
        crate::nlog_warn!("[burst-win] 连拍热键文本无法解析（{burst}）——已注销不注册");
        return Ok(());
    };
    // 防撞：与主截图键完全相同则拒绝（否则一次按压同时触发两条会话）。
    if let Some(mhk) = parse(main) {
        if mhk == bhk {
            let _ = send_burst_unregister();
            crate::nlog_warn!(
                "[burst-win] 连拍热键与主截图热键相同（{burst}）——拒绝注册防撞"
            );
            return Ok(());
        }
    }
    let _ = send_burst_unregister(); // 幂等：未注册时静默失败
    send_burst_register(bhk)
}

/// 消息线程注册连拍热键（跨线程桥回传：失败写 REG_ERR，wparam=mods、lparam=vk）。
fn register_burst(hk: HotKey) -> Result<(), String> {
    let Some(&hwnd_isize) = MSG_HWND.get() else {
        return Err("消息窗未初始化".to_string());
    };
    let hwnd = HWND(hwnd_isize as *mut _);
    let mods = unsafe { std::mem::transmute::<u32, HOT_KEY_MODIFIERS>(hk.mods) };
    unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID_BURST, mods, hk.vk) }
        .map_err(|e| format!("{e}"))
        .inspect(|_| {
            crate::nlog!("[burst-win] 连拍热键注册成功 {}（消息窗 id={HOTKEY_ID_BURST}）", display(&hk));
        })
}

/// 注销连拍热键（幂等）。
fn unregister_burst() {
    if let Some(&hwnd_isize) = MSG_HWND.get() {
        unsafe {
            let _ = UnregisterHotKey(Some(HWND(hwnd_isize as *mut _)), HOTKEY_ID_BURST);
        }
    }
}

/// 命令线程请求「在消息线程注册连拍热键」（跨线程桥，同 send_hotkey_register）。
pub fn send_burst_register(hk: HotKey) -> Result<(), String> {
    let Some(&h) = MSG_HWND.get() else {
        return Err("消息窗未初始化".to_string());
    };
    *REG_ERR.lock().unwrap() = None;
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(h as *mut _),
            WM_BURST_REG,
            WPARAM(hk.mods as usize),
            LPARAM(hk.vk as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
    };
    if sent.0 == 0 {
        return Err("消息线程无响应（连拍键注册超时）".to_string());
    }
    if result == 0 {
        return Err(REG_ERR
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| "连拍热键注册失败（可能被其他应用占用）".to_string()));
    }
    Ok(())
}

/// 命令线程请求「在消息线程注销连拍热键」（跨线程桥，幂等）。
pub fn send_burst_unregister() -> bool {
    let Some(&h) = MSG_HWND.get() else {
        return false;
    };
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(h as *mut _),
            WM_BURST_UNREG,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
    };
    sent.0 != 0
}

// ============================== 统一强制退出（应急解套） ==============================

/// 消息线程内注册应急键（id=HOTKEY_ID_EMERG）。本函数与 `unregister_emerg` 是
/// `EMERG_REGISTERED` 的**唯一写入点**（消息线程单点写，命令侧桥不重复置位）。
fn register_emerg(hk: HotKey) -> Result<(), String> {
    let Some(&hwnd_isize) = MSG_HWND.get() else {
        return Err("消息窗未初始化".to_string());
    };
    let hwnd = HWND(hwnd_isize as *mut _);
    let mods = unsafe { std::mem::transmute::<u32, HOT_KEY_MODIFIERS>(hk.mods) };
    unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID_EMERG, mods, hk.vk) }
        .map_err(|e| format!("{e}"))
        .inspect(|_| {
            EMERG_REGISTERED.store(true, Ordering::SeqCst);
            crate::nlog!("[emergency] 强制退出热键注册成功 {}（消息窗 id={HOTKEY_ID_EMERG}）", display(&hk));
        })
        .map_err(|e| {
            // 防坑③：注册失败（被占用）不拖死任何功能，只置位供设置页展示提示。
            EMERG_REGISTERED.store(false, Ordering::SeqCst);
            crate::nlog_warn!("[emergency] ⚠ 强制退出热键注册失败（可能被系统/其他应用占用）: {e}");
            e
        })
}

/// 注销应急键（仅换绑期间短暂使用；幂等；唯一置 false 点）。
fn unregister_emerg() {
    if let Some(&hwnd_isize) = MSG_HWND.get() {
        unsafe {
            let _ = UnregisterHotKey(Some(HWND(hwnd_isize as *mut _)), HOTKEY_ID_EMERG);
        }
    }
    EMERG_REGISTERED.store(false, Ordering::SeqCst);
}

/// 命令线程请求「在消息线程注册应急键」（跨线程桥，同 send_burst_register）。
/// `EMERG_REGISTERED` 由消息线程侧 `register_emerg`/`unregister_emerg` 单点写（唯一
/// 真源），本桥只回传成败、不重复置位也不重复记日志。
pub fn send_emerg_register(hk: HotKey) -> Result<(), String> {
    let Some(&h) = MSG_HWND.get() else {
        return Err("消息窗未初始化".to_string());
    };
    *REG_ERR.lock().unwrap() = None;
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(h as *mut _),
            WM_EMERG_REG,
            WPARAM(hk.mods as usize),
            LPARAM(hk.vk as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
    };
    if sent.0 == 0 {
        return Err("消息线程无响应（强制退出键注册超时）".to_string());
    }
    if result == 0 {
        return Err(REG_ERR
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| "强制退出热键注册失败（可能被其他应用占用）".to_string()));
    }
    Ok(())
}

/// 命令线程请求「在消息线程注销应急键」（跨线程桥，幂等；置位由消息线程侧完成）。
pub fn send_emerg_unregister() -> bool {
    let Some(&h) = MSG_HWND.get() else {
        return false;
    };
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(h as *mut _),
            WM_EMERG_UNREG,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
    };
    sent.0 != 0
}

/// 裸 Esc 判定（无 Ctrl/Alt/Shift 任一修饰）：常驻注册会劫持全系统 Esc 语义，
/// 硬门拒绝（启动 apply 路径专用；改键时走更严的 has_modifier 一刀切安全门）。
pub fn is_bare_escape(hk: HotKey) -> bool {
    hk.vk == VK_ESCAPE && hk.mods & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0) == 0
}

/// 裸键安全门（一刀切·2026-11-06 用户裁定）：热键必须至少含一个修饰键
/// （Ctrl/Alt/Shift/Win），F1-F24 / PrtSc 不例外。**排除 MOD_NOREPEAT**——parse
/// 恒定 OR 进 mods，它不是用户按下的修饰键。裸键会系统级劫持正常输入，改键时一律拒。
pub fn has_modifier(hk: &HotKey) -> bool {
    hk.mods & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_WIN.0) != 0
}

/// 按配置注册/换绑应急解套热键（镜像 apply_burst_hotkey）：先注销旧键再注册新键。
/// 三重防护（均不拖死其余功能）：
/// - **修饰键硬门**：vk=Esc 且无 Ctrl/Alt/Shift 任一修饰 → 拒绝注册 + Err（裸 Esc
///   常驻会劫持全系统 Esc 语义，零钩子纪律的初衷止此一发，用户裁定走可配但需带修饰）；
/// - **防撞**：与主截图键/连拍键 mods+vk 完全相同 → 拒绝 + WARN（否则一次按压双触发）；
/// - **解析失败回退**：文本无法解析 → 改注册默认 Ctrl+Alt+Esc（降级可观测，绝不留空防）。
pub fn apply_emergency_hotkey(main: &str, burst: &str, emerg: &str) -> Result<(), String> {
    let hk = match parse(emerg) {
        Some(h) => h,
        None => {
            crate::nlog_warn!("[emergency] 强制退出热键文本无法解析（{emerg}）——回退默认 Ctrl+Alt+Esc");
            default_emergency_hotkey()
        }
    };
    if is_bare_escape(hk) {
        crate::nlog_warn!("[emergency] ⚠ 拒绝注册裸 Esc（会劫持全系统 Esc 语义）");
        return Err("强制退出热键需含 Ctrl/Alt/Shift 修饰键（防劫持系统 Esc）".to_string());
    }
    for (name, other) in [("主截图热键", main), ("连拍热键", burst)] {
        if parse(other) == Some(hk) {
            let _ = send_emerg_unregister();
            crate::nlog_warn!("[emergency] 强制退出热键与{name}相同（{emerg}）——拒绝注册防撞");
            return Ok(());
        }
    }
    let _ = send_emerg_unregister(); // 幂等：未注册时静默失败
    send_emerg_register(hk)
}

/// 应急解套主体（**必须在 hotkey 消息线程内调用**，仿连拍键直走）：对自家全部
/// 顶层窗逐个 ShowWindowAsync(SW_HIDE)。
///
/// ⚠ 技术命门：用 Async 而非同步 ShowWindow——同步版会向窗口归属线程 SendMessage
/// 等 WM_SHOWWINDOW 处理完才返回，而本功能的前提恰是「归属线程（尤其 tauri 主线程）
/// 可能已卡死」，同步调用会把本消息线程一起拖死在解套路上（彻底死机 = 方案自我否定）。
/// Async 只投递请求即返回（不会把本线程拖死）。注意：**真卡死的归属线程不会处理
/// 这个请求**，所以隐藏只对「线程忙但没死」有效；真卡死由用户 Ctrl+Alt+Esc
/// 强制退出（startup::safety::force_quit→ExitProcess）。
///
/// 不取任何锁、不碰会话状态机：本函数只负责“把屏幕立刻还给用户”。调用方
/// （Ctrl+Alt+Esc 分支）随后会 `ExitProcess` 终止整个软件；Esc 的普通收口不经过这里。
///
/// 清单完备性（隐藏范围 = 全部**顶层**窗·逐窗据代码实证）：设置页预览已是 DOM 缩略图，无原生子窗；隐藏 settings 顶层窗即可。本消息窗自身
/// 无 WS_VISIBLE + TOOLWINDOW（不进任务栏不抢焦点），亦不入清单。
pub fn emergency_unstick() {
    let targets: [(&str, isize); 4] = [
        ("overlay", crate::window_manager::OVERLAY_HWND.load(Ordering::SeqCst)),
        ("settings", crate::window_manager::SETTINGS_HWND.load(Ordering::SeqCst)),
        ("hdr-layer", crate::hdr_layer::hwnd()),
        ("burst", crate::burst_win::hwnd()),
    ];
    let mut sent = 0usize;
    unsafe {
        for (name, h) in targets {
            if h == 0 {
                continue; // 窗未创建（本会话未用到该形态）
            }
            let _ = ShowWindowAsync(HWND(h as *mut _), SW_HIDE);
            sent += 1;
            crate::nlog!("[emergency] 已投递隐藏 {name} 窗（hwnd=0x{h:X}）");
        }
    }
    crate::nlog!("[emergency] ★ 强制退出：隐藏请求 {sent} 个已投递，随后终止整个进程（托盘/后台一起退出）");
}

/// 创建隐藏顶层消息窗（WS_EX_TOOLWINDOW 无 WS_VISIBLE——不进任务栏不抢
/// 焦点；顶层窗可收 WM_DISPLAYCHANGE 广播，HWND_MESSAGE 不可）。返回 hwnd isize。
fn create_msg_window() -> Result<isize, String> {
    unsafe {
        let hinst = GetModuleHandleW(PCWSTR::null())
            .map_err(|e| format!("GetModuleHandleW 失败: {e}"))?;
        let cls = WNDCLASSW {
            lpfnWndProc: Some(msg_wnd_proc),
            lpszClassName: MSG_CLASS,
            hInstance: hinst.into(),
            ..Default::default()
        };
        // RegisterClassW 返回 u16 原子值（0 = 失败，非 Result——windows 0.62 签名）
        if RegisterClassW(&cls) == 0 {
            return Err("RegisterClassW 失败（返回 0）".to_string());
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            MSG_CLASS,
            MSG_CLASS,
            windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW 失败: {e}"))?;
        // 注册显示适配器设备接口通知：eGPU 插拔时即使 HMONITOR/矩形不变，也能立即
        // 失效捕获缓存并刷新拓扑；只订阅 DISPLAY_ADAPTER，避免 USB 等无关设备打断会话。
        let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_reserved: 0,
            dbcc_classguid: GUID_DEVINTERFACE_DISPLAY_ADAPTER,
            dbcc_name: [0],
        };
        match RegisterDeviceNotificationW(
            HANDLE(hwnd.0),
            &filter as *const _ as *const core::ffi::c_void,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        ) {
            Ok(h) => {
                // 窗口生命周期 = 进程生命周期；句柄常驻避免提前注销。
                let _ = h;
                crate::nlog!("[display] 已注册显示适配器热插拔通知（GUID_DEVINTERFACE_DISPLAY_ADAPTER）");
            }
            Err(e) => {
                crate::nlog!("[display] 注册显示适配器热插拔通知失败: {e:?}");
            }
        }
        Ok(hwnd.0 as isize)
    }
}

/// 消息循环（消息线程：GetMessage 阻塞循环；进程退出随进程终止）。
/// GetMessageW 返回值三态：>0 有消息 / 0 WM_QUIT / -1 错误。
/// 查证（windows 0.62.2 → windows-result 0.4.1 src/bool.rs）：BOOL::as_bool()
/// = `self.0 != 0`——-1 也会判 true，循环继续用未填充的 MSG 派发（UB 源）。
/// 必须显式三态处理。
fn message_loop() {
    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        match r.0 {
            -1 => {
                crate::nlog_err!("[hotkey] GetMessageW 返回 -1（错误），消息循环退出");
                break;
            }
            0 => break, // WM_QUIT（消息窗销毁）
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
    crate::nlog!("[hotkey] 消息循环退出");
}

/// 消息窗过程：WM_HOTKEY（指纹日志 + 主线程投递）/ WM_DISPLAYCHANGE
/// （拓扑日志 + 并集几何刷新投递）/ WM_DESTROY（退出循环）/ WM_HEARTBEAT
/// （心跳探测响应，缺口 5）。
///
/// 外层职责 = 心跳零风险分支 + panic 隔离：业务分支（inner）任何 panic 被
/// catch_unwind 捕获——panic 穿出 extern "system" 回调边界是 UB，且消息线程
/// 是热键唯一载体，绝不允许单条消息处理失败拖死线程（panic hook 已先落盘
/// 证词，此处再打隔离恢复行，双重留痕）。
unsafe extern "system" fn msg_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 心跳探测响应（纯原子 store，零分配零风险）：health 线程每 10s Post 一次，
    // 消息线程能处理它 = 线程存活（GetMessage 循环 + 消息窗双活）。
    if msg == WM_HEARTBEAT {
        crate::logger::hotkey_beat();
        return LRESULT(0);
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        msg_wnd_proc_inner(hwnd, msg, wparam, lparam)
    })) {
        Ok(r) => r,
        Err(e) => {
            crate::nlog_err!(
                "[hotkey] 消息处理 panic（已隔离，消息线程存活）: {:?}",
                payload_str(&e)
            );
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

/// panic 载荷提取（仅取字符串化轻量描述，不依赖可能已中毒的嵌套结构）。
fn payload_str(e: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = e.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = e.downcast_ref::<String>() {
        s.clone()
    } else {
        "非字符串载荷".to_string()
    }
}

/// 消息窗过程业务分支（原 msg_wnd_proc 体）：WM_HOTKEY /
/// WM_INPUT / WM_DISPLAYCHANGE / WM_DESTROY。
unsafe fn msg_wnd_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_HOTKEY {
        // 校验：lparam 低 16 位 = MOD 位，高 16 位 = VK
        let vk = ((lparam.0 >> 16) & 0xFFFF) as u32;
        let mods = (lparam.0 & 0xFFFF) as u32;
        // 热键 ID 分派（wparam）：1 = 全局截图键（本模块）
        // 应急解套键（id=HOTKEY_ID_EMERG）：**最先**且全在本消息线程直接处理——
        // 不跑会话逻辑、不经 run_on_main_thread、不动状态机，只隐藏自家顶层窗。
        if wparam.0 as i32 == HOTKEY_ID_EMERG {
            crate::nlog!(
                "[emergency] ★ 强制退出热键到达（消息线程）vk=0x{vk:X} mods=0x{mods:X}"
            );
            crate::startup::safety::force_quit("WM_HOTKEY")
        }
        // 连拍键（id=HOTKEY_ID_BURST）：走消息线程直接处理——抓焦点屏/算 exes/
        // 入队/光晕反馈全在此线程微秒级完成，绝不经 tauri 主线程消息通道（记忆 e02c9d5d）。
        if wparam.0 as i32 == HOTKEY_ID_BURST {
            crate::nlog!("[burst-win] WM_HOTKEY 连拍键到达（消息线程）vk=0x{vk:X} mods=0x{mods:X}");
            if let Some(app) = APP.get() {
                crate::on_burst_hotkey(app);
            }
            return LRESULT(0);
        }
        crate::nlog!("[hotkey] WM_HOTKEY 到达（消息线程）vk=0x{vk:X} mods=0x{mods:X}");
        log_foreground_fingerprint();
        if let Some(app) = APP.get() {
            let app = app.clone();
            // 主线程执行现有会话逻辑（lib.rs on_hotkey_pressed，与旧插件
            // handler 行为一致：可见→收口退出 / 不可见→互斥进入 + 触发会话）
            let _ = app.clone().run_on_main_thread(move || {
                crate::on_hotkey_pressed(&app);
            });
        } else {
            // N1：preinit 期（建窗前）按下——APP 还没挂上，先挂起，setup 补触发
            PENDING_PRESS.store(true, Ordering::SeqCst);
            crate::nlog!("[hotkey] 主键早到（APP 未就绪）→ 挂起，setup 完成后补触发");
        }
        return LRESULT(0);
    }
    if msg == WM_HOTKEY_REG {
        // 在拥有本 hwnd 的消息线程注册主全局热键（跨线程 RegisterHotKey 失败
        // 0x80070580 根因修复）——wparam=mods、lparam=vk；
        // 失败文本经 REG_ERR 回传（命令线程读回拼错误提示）。
        let hk = HotKey {
            mods: wparam.0 as u32,
            vk: lparam.0 as u32,
        };
        return match register(hk) {
            Ok(()) => LRESULT(1),
            Err(e) => {
                *REG_ERR.lock().unwrap() = Some(e);
                LRESULT(0)
            }
        };
    }
    if msg == WM_HOTKEY_UNREG {
        unregister();
        return LRESULT(0);
    }
    if msg == WM_BURST_REG {
        // 消息线程内注册连拍键（跨线程 RegisterHotKey 失败 0x80070580 根因规避）。
        let hk = HotKey {
            mods: wparam.0 as u32,
            vk: lparam.0 as u32,
        };
        return match register_burst(hk) {
            Ok(()) => LRESULT(1),
            Err(e) => {
                *REG_ERR.lock().unwrap() = Some(e);
                LRESULT(0)
            }
        };
    }
    if msg == WM_BURST_UNREG {
        unregister_burst();
        return LRESULT(0);
    }
    if msg == WM_BURST_PAINT {
        // 归属线程串行重绘连拍反馈窗（worker 经 request_burst_repaint 投递，见 burst_win）。
        crate::burst_win::repaint();
        return LRESULT(0);
    }
    if msg == WM_EMERG_REG {
        // 消息线程内注册应急键（跨线程 RegisterHotKey 失败 0x80070580 根因规避）。
        let hk = HotKey {
            mods: wparam.0 as u32,
            vk: lparam.0 as u32,
        };
        return match register_emerg(hk) {
            Ok(()) => LRESULT(1),
            Err(e) => {
                *REG_ERR.lock().unwrap() = Some(e);
                LRESULT(0)
            }
        };
    }
    if msg == WM_EMERG_UNREG {
        unregister_emerg();
        return LRESULT(0);
    }
    if msg == WM_INPUT {
        // Raw Input 常驻输入（S1 提取后归 input_raw）：启动时已注册 RIDEV_INPUTSINK
        // 指向本消息窗；WM_INPUT 解析在 input_raw（键盘健康观测 + Alt 跟踪 +
        // 触控板 HID 派发，零重活）。DefWindowProcW 内部释放原始输入缓冲（MSDN）。
        crate::input_raw::on_raw_input(wparam, lparam);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_DISPLAYCHANGE {
        let w = (lparam.0 & 0xFFFF) as u32;
        let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
        crate::nlog!(
            "[display] WM_DISPLAYCHANGE {}x{} 色彩深度 {}（主副屏调换/插拔/分辨率变更）",
            w,
            h,
            wparam.0
        );
        if let Some(app) = APP.get() {
            let app = app.clone();
            let _ = app.clone().run_on_main_thread(move || {
                crate::refresh_overlay_union(&app);
            });
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_DEVICECHANGE {
        let ev = wparam.0 as u32;
        if (ev == DBT_DEVICEARRIVAL || ev == DBT_DEVICEREMOVECOMPLETE) && lparam.0 != 0 {
            // 设备接口通知（DBT_DEVTYP_DEVICEINTERFACE）：核对 GUID 确实是显示适配器；
            // USB/蓝牙/音量等其它设备变化不打断当前截图会话。
            let is_display_adapter = unsafe {
                let p = lparam.0 as *const DEV_BROADCAST_DEVICEINTERFACE_W;
                (*p).dbcc_devicetype == DBT_DEVTYP_DEVICEINTERFACE.0
                    && (*p).dbcc_classguid == GUID_DEVINTERFACE_DISPLAY_ADAPTER
            };
            if is_display_adapter {
                crate::nlog!(
                    "[display] WM_DEVICECHANGE 显示适配器{}（0x{ev:x}）→ 失效捕获缓存并刷新拓扑",
                    if ev == DBT_DEVICEARRIVAL { "接入" } else { "移除" }
                );
                if let Some(app) = APP.get() {
                    let app = app.clone();
                    let _ = app.clone().run_on_main_thread(move || {
                        crate::on_display_adapter_changed(&app);
                    });
                }
            }
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// 前台窗口指纹日志（热键到达瞬间打点——「热键失灵」归因核心证据：
/// 类名/标题/进程名/窗口矩形/是否全屏，一次日志即可区分「事件未到达」
/// 「被前台独占」还是「会话逻辑短路」）。
/// pub(crate)：input_raw 键盘健康观测复用同源取证。
pub(crate) fn log_foreground_fingerprint() {
    unsafe {
        let fg = GetForegroundWindow();
        let mut cls = [0u16; 256];
        // GetClassNameW 返回 i32 字符数（失败 0，非 Result——windows 0.62 签名）
        let clen = GetClassNameW(fg, &mut cls);
        let cls_s = String::from_utf16_lossy(&cls[..clen.max(0) as usize]);
        let mut title = [0u16; 256];
        let tlen = GetWindowTextW(fg, &mut title);
        let title_s = String::from_utf16_lossy(&title[..tlen.max(0) as usize]);
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(fg, Some(&mut pid));
        let mut rc = windows::Win32::Foundation::RECT::default();
        let (rect_s, fullscreen) = match GetWindowRect(fg, &mut rc) {
            Ok(()) => (
                format!(
                    "({},{}) {}x{}",
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top
                ),
                is_fullscreen(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top),
            ),
            Err(_) => ("未知".to_string(), false),
        };
        crate::nlog!(
            "[hotkey] 前台窗口指纹: 类={cls_s} 标题={title_s} pid={pid} 进程={} rect={rect_s} 全屏={fullscreen}",
            process_name(pid)
        );
    }
}

/// 进程名（QueryFullProcessImageNameW；失败回退 pid 文本——日志不因取证失败中断）
fn process_name(pid: u32) -> String {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
            let _ = windows::Win32::Foundation::CloseHandle(h);
            if ok.is_ok() && len > 0 {
                let full = String::from_utf16_lossy(&buf[..len as usize]);
                return full
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(&full)
                    .to_string();
            }
        }
        pid.to_string()
    }
}

/// 窗口矩形是否覆盖某显示器全屏（指纹用：原神等独占全屏是热键失灵的
/// 首要嫌疑——与屏矩形精确/近似匹配均判定全屏，容忍边框误差）
fn is_fullscreen(x: i32, y: i32, w: i32, h: i32) -> bool {
    crate::core::sys::monitors::enumerate().iter().any(|m| {
        (x - m.rect.x).abs() <= 2
            && (y - m.rect.y).abs() <= 2
            && (w - m.rect.width).abs() <= 2
            && (h - m.rect.height).abs() <= 2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解析失败时的兜底默认键必须与配置默认值 Shift+F1 同口径。
    #[test]
    fn default_hotkey_matches_config_default() {
        let default = default_hotkey();
        let parsed = parse("Shift+F1").unwrap();
        assert_eq!(display(&default), "Shift+F1");
        assert_eq!(default.vk, parsed.vk);
        // parse 会附加 MOD_NOREPEAT（长按只触发一次）；兜底默认键不重复修饰判定。
        assert_eq!(default.mods & !MOD_NOREPEAT.0, parsed.mods & !MOD_NOREPEAT.0);
        assert_eq!(display(&parse("Shift+F2").unwrap()), "Shift+F2");
    }
}
