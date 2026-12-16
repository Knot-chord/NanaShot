//! 独立吞键子进程（E3 生产落地，2026-11-06）：录制期由主进程拉起，专职在本软件为
//! 前台时吞掉「可录主键」的按下事件（WH_KEYBOARD_LL return 1），以打断已被系统/他程序
//! 注册的热键对应启动（如 Ctrl+Shift+Esc → 任务管理器）。
//!
//! 为什么要独立进程（实证根因）：主进程（含 WebView2/Chromium 的完整 GUI 进程）里装
//! WH_KEYBOARD_LL，无论阻塞 GetMessageW 还是 PeekMessage 轮询泵，回调**恒 0**（钩装上
//! 却从不被调用，见 hotkey_win.rs 头注释 2026-11-05/06 取证）。而**同款钩写法放进干净
//! 独立进程就能收到回调并成功吞键**（hookprobe.exe 本机 A/B 实证：SUPPRESS=true 时任务
//! 管理器不弹、吞键计数递增）。故把吞键职责下沉到这个极小子进程——本机唯一被证明能真正
//! 拦下系统 shell 热键的路径。
//!
//! 职责边界（刻意极简）：
//!   · 全开放吞键（2026-11-06）：本软件为前台时吞掉一切「非注入 + 按下」的事件（不再限
//!     主键白名单，含 PrtSc / Win 组合 / 方向键），确保录制期不误触任何系统/他程序功能；
//!     其余（keyup、前台是他程序）一律 CallNextHookEx 透传，keyup 永不吞（防卡键），前台
//!     是他程序时完全不干预（不截他软件输入）。内核级 SAS（Win+L / Ctrl+Alt+Del）任何
//!     用户态钩都拦不住，属系统硬限制。
//!   · 仅「非修饰主键」的按下把组合（mods vk）经 stdout 回报主进程——主进程据此发布观测
//!     快照，驱动前端提交/取消与占用点名（吞键后物理键不进本软件页面，捕获必须来自这里；
//!     修饰键-only 按下吞但不报，避免残缺组合）。mods 由钩内自跟踪（HELD_MODS）：吞键会
//!     让 GetAsyncKeyState 读不到被抑制的修饰键，不能依赖它取组合的修饰位。
//!   · 生命周期 = 一次录制：主进程 begin 时拉起、end 时 TerminateProcess 收口；本子
//!     进程另设父进程存活看门狗（父崩溃则自清理，绝不留孤儿继续吞键）。
//!
//! 运行：由主进程 CreateProcess/Command 拉起（CREATE_NO_WINDOW 无窗口），参数 = 父 pid。
//! 不面向用户手动运行。

use std::io::Write;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, WaitForSingleObject, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, PeekMessageW,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, MSG, PM_NOREMOVE, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// 钩句柄（isize 中转；专用线程内装、进程退出前卸）。
static HOOK: AtomicIsize = AtomicIsize::new(0);
/// 钩线程 OS 线程 id（父进程死亡看门狗经 PostThreadMessageW(WM_QUIT) 唤醒其 GetMessageW 退出）。
static HOOK_TID: AtomicU32 = AtomicU32::new(0);
/// 父进程 pid（前台归属判据：只吞「本软件为前台」的按下事件，绝不干预他程序输入）。
static PARENT_PID: AtomicU32 = AtomicU32::new(0);
/// 本轮吞掉的按下事件计数（客观留痕；随父进程收口一并退出，不打印到主进程日志）。
static N_SWALLOWED: AtomicU32 = AtomicU32::new(0);
/// 钩内自跟踪的「当前按住的修饰键」位掩码（MOD_* 位）。**必须自跟踪**：吞键 return 1 会
/// 抑制修饰键的 keydown，而被 WH_KEYBOARD_LL 抑制的按键**不更新 GetAsyncKeyState**——实证
/// 2026-11-06：吞掉 Win/Shift 后 obs_mods() 读回 0，Win+Shift+S 被报成裸 "S"，前端裸键
/// 安全门据此误拒（"需至少包含一个修饰键"）。故钩回调里对每个修饰键 keydown 置位、keyup
/// 清位，回报组合时以此为准（再 OR 一次 obs_mods() 兜底录制前就已按住、本钩没看见的修饰键）。
static HELD_MODS: AtomicU32 = AtomicU32::new(0);

/// 修饰键 vk → 对应 MOD_* 位（非修饰键返回 0，兼作「是否修饰键」判据）。左右变体与通用码
/// 都归一：LL 钩收到的是具体 VK_L*/VK_R*（0xA0-0xA5、0x5B/0x5C），通用 VK_SHIFT/CONTROL/
/// MENU（0x10-0x12）一并纳入以防万一。覆盖面与 hotkey_win::is_modifier_vk 一致。
fn mod_bit(vk: u32) -> u32 {
    match vk {
        0x10 | 0xA0 | 0xA1 => MOD_SHIFT.0,   // VK_SHIFT / VK_LSHIFT / VK_RSHIFT
        0x11 | 0xA2 | 0xA3 => MOD_CONTROL.0, // VK_CONTROL / VK_LCONTROL / VK_RCONTROL
        0x12 | 0xA4 | 0xA5 => MOD_ALT.0,     // VK_MENU / VK_LMENU / VK_RMENU
        0x5B | 0x5C => MOD_WIN.0,            // VK_LWIN / VK_RWIN
        _ => 0,
    }
}

/// 当前修饰键按下态（GetAsyncKeyState 高位置判定；左右合并，位值与主进程 display() 一致——
/// 均取 windows crate MOD_*.0，回报的 mods 直接可被主进程格式化）。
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

/// 前台窗归属 pid（0 = 取不到）。
unsafe fn foreground_pid() -> u32 {
    let mut pid = 0u32;
    let fg = GetForegroundWindow();
    GetWindowThreadProcessId(fg, Some(&mut pid));
    pid
}

/// 低级键盘钩回调：本软件为前台时吞掉一切「按下」的事件（物理 + 注入都吞，全开放，不再限
/// 白名单），return 1（事件止步·系统热键链收不到完整组合·任务管理器/系统截图等不被唤起）；
/// 仅「物理 + 非修饰主键」的按下回报组合，其余（keyup、前台是他程序）透传、注入组合吞但不报。
/// 修饰键按下/抬起在钩内自跟踪（HELD_MODS）：吞键抑制 keydown 会让 GetAsyncKeyState 读不到
/// 该修饰键，故回报的 mods 以自跟踪位为准（详见 HELD_MODS 注释）。回调内零重活（位运算 +
/// 数次 GetAsyncKeyState + 一次前台 pid + 一次管道行写），微秒级返回，杜绝超时被系统静默摘除。
unsafe extern "system" fn proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == 0 {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        let bit = mod_bit(k.vkCode);
        match w.0 as u32 {
            // 修饰键抬起：清跟踪位。keyup 永不吞（防卡键），一律透传。
            WM_KEYUP | WM_SYSKEYUP => {
                if bit != 0 {
                    HELD_MODS.fetch_and(!bit, Ordering::SeqCst);
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                // 先记修饰键按下态（吞键会抑制它、GetAsyncKeyState 不反映，故必须自跟踪）。
                if bit != 0 {
                    HELD_MODS.fetch_or(bit, Ordering::SeqCst);
                }
                // 注入键（SendInput/自动化）不吞不报。
                let injected =
                    k.flags.0 & (LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0) != 0;
                let fg = foreground_pid();
                let par = PARENT_PID.load(Ordering::SeqCst);
                // 改键期前台是本软件时，物理 + 注入的按下都吞。注入也要吞的实证根因（2026-11-06
                // trace + 用户肉眼复核）：Windows「使用 Print Screen 键捕获屏幕」开启时，PrtSc 在
                // 钩子链更底层被系统翻译成一组**注入的 Win+Shift+S**（本钩只见注入组合、不见
                // vk=0x2C）；旧逻辑对注入一律放行 → 系统截图照样弹。故改键期连注入一起吞（仅这几秒）。
                let swallow = fg == par;
                if swallow {
                    N_SWALLOWED.fetch_add(1, Ordering::SeqCst);
                    // 回报分两路：物理非修饰主键 → "mods vk"（进捕获→注册→占用提示链）；
                    // 注入非修饰主键 → "I mods vk"（系统功能键翻译产物，如 PrtSc→Win+Shift+S，
                    // 主进程只提示“已占用已拦下”、不提交注册，避免误设热键）；修饰键-only 吞但不报。
                    if bit == 0 {
                        let mods = HELD_MODS.load(Ordering::SeqCst) | obs_mods();
                        if injected {
                            // 注入组合（系统功能键翻译产物，如 PrtSc→Win+Shift+S）：发 "I" 前缀行，
                            // 主进程据此只提示“系统功能键已占用、已拦下”、不提交注册（避免误设热键）。
                            let _ = writeln!(std::io::stdout(), "I {mods} {}", k.vkCode);
                        } else {
                            let _ = writeln!(std::io::stdout(), "{mods} {}", k.vkCode);
                        }
                    }
                    // 吞：事件止步，被占用/被本软件另两键占用的组合不再现场生效。
                    return LRESULT(1);
                }
            }
            _ => {}
        }
    }
    CallNextHookEx(None, code, w, l)
}

/// 专用钩线程体（逐字复刻 hookprobe.exe 本机实证可收到回调并吞键的形态）：先 PeekMessage
/// 强制建消息队列（新线程默认无队列，LL 钩回调靠它派发），再装 WH_KEYBOARD_LL + GetMessageW
/// 阻塞循环；退出经 PostThreadMessageW(WM_QUIT) 唤醒。
fn hook_thread_body() {
    let mut msg = MSG::default();
    unsafe {
        // PM_NOREMOVE 只为触发消息队列创建，不取走消息。
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), None, 0) {
            Ok(h) => HOOK.store(h.0 as isize, Ordering::SeqCst),
            Err(_) => HOOK.store(0, Ordering::SeqCst),
        }
    }
    HOOK_TID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break; // WM_QUIT 或错误
        }
        unsafe {
            let _ = TranslateMessage(&msg);
        }
    }
    let cur = HOOK.swap(0, Ordering::SeqCst);
    if cur != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(cur as *mut _));
        }
    }
}

fn main() {
    // 参数 = 父进程 pid（前台归属判据 + 存活看门狗目标）。
    let parent_pid: u32 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    PARENT_PID.store(parent_pid, Ordering::SeqCst);

    // 起专用钩线程并等钩就位（最多 ~2s）。
    let th = std::thread::Builder::new()
        .name("hkswallow-hook".into())
        .spawn(hook_thread_body)
        .expect("hkswallow 钩线程创建失败");
    for _ in 0..100 {
        if HOOK.load(Ordering::SeqCst) != 0 || HOOK_TID.load(Ordering::SeqCst) != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // 父进程存活看门狗：正常收口由父进程 TerminateProcess 强杀本子进程；此处兜底父崩溃
    // 场景——阻塞等父进程句柄信号（父退出即 WAIT_OBJECT_0 返回），随后唤醒钩线程优雅退出，
    // 绝不留孤儿继续吞键。parent_pid=0（异常拉起）时直接退出。
    if parent_pid == 0 {
        let tid = HOOK_TID.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        let _ = th.join();
        return;
    }
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, parent_pid) } {
        Ok(h) => {
            // 阻塞直到父进程退出（本子进程正常路径由父 TerminateProcess 提前结束，不会走到这）。
            unsafe {
                let _ = WaitForSingleObject(h, INFINITE);
                let _ = CloseHandle(h);
            }
            let tid = HOOK_TID.load(Ordering::SeqCst);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            let _ = th.join();
        }
        Err(_) => {
            // 打不开父句柄（权限/已退出）：无从看门狗，直接收口退出（不吞键）。
            let tid = HOOK_TID.load(Ordering::SeqCst);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            let _ = th.join();
        }
    }
}
