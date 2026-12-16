//! Raw Input 常驻注册与分派（长截图剔除 S1 共享点提取，2026-11-25；
//! 原 scroll/hooks.rs 的 init_raw_input + on_raw_input 会话外分支）。
//!
//! 职责：应用启动注册一次 RIDEV_INPUTSINK（鼠标+键盘+触控板 digitizer）→
//! hotkey_win 常驻消息窗（机制不随会话生死、无静默卸载、不受 UIPI）；
//! WM_INPUT 分派（消息线程 wndproc 臂，零重活）：
//! - 键盘 → 热键通道健康观测门（[rawkb] 节流打点，批1.5 原神提权复测结论的长期判据：
//!   「有 [rawkb] 行」= 输入到达、问题在消息通道；「无本行」= 输入未到达/UIPI；
//!   2026-11-27 起 F1 专用即时打印收口为统一节流）
//!   + 改键录制期观测第二源（obs_note_raw_key）+ Alt 全局按下跟踪
//!   （hotkey_win::note_alt_raw，前端 done 态 os_alt_down 兑底）；
//! - HID（digitizer 0x0D/0x05）→ trackpad::on_hid_report（完成态双指平移）；
//! - 鼠标 → 不消费（滚轮记账原属滚动会话钩子，随长截图剔除退役）。
//!
//! 不含：会话期 LL 钩子 install/uninstall、Enter/Esc 吞键热键——那些是
//! 已剔除的会话功能专属，随归档留存（2026-11-25）。

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_HEADER, RID_INPUT, RIM_TYPEHID, RIM_TYPEKEYBOARD,
};

/// 键盘观测打点节流间隔（ms）：同一打点至少间隔此时长才打印一条（防风暴刷屏）。
const RI_THROTTLE_MS: u64 = 1000;
/// 键盘 Raw Input 观测上次打印时刻（原神唤醒测量门）
static RI_KB: AtomicU64 = AtomicU64::new(0);

/// 节流判定：距上次打印 < RI_THROTTLE_MS 则返回 false（跳过打印）；
/// 否则更新时刻并返回 true。原子操作，消息线程内调用无并发重入。
fn ri_throttle(last: &AtomicU64) -> bool {
    let n = crate::window_manager::now_ms_pub();
    if n.saturating_sub(last.load(Ordering::SeqCst)) < RI_THROTTLE_MS {
        return false;
    }
    last.store(n, Ordering::SeqCst);
    true
}

/// 应用启动注册一次。载体 = hotkey_win 常驻消息窗。lib.rs setup 在
/// hotkey_win::init 成功后调用；失败仅日志（键盘观测/触控板平移不可用，可观测）。
pub fn init_raw_input() {
    let Some(hwnd) = crate::hotkey_win::msg_hwnd() else {
        crate::nlog!("[rawinput] Raw Input 注册跳过：消息窗未就绪");
        return;
    };
    // 鼠标类设备（HID_USAGE_PAGE_GENERIC / HID_USAGE_GENERIC_MOUSE，MSDN
    // 标准值）；RIDEV_INPUTSINK = 焦点在其他窗口时后台仍收。
    let rid = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: HWND(hwnd as *mut _),
    };
    // 键盘设备（HID_USAGE_PAGE_GENERIC / HID_USAGE_GENERIC_KEYBOARD）——热键
    // 通道健康观测门（批1.5，2026-10-08 原神提权复测出结论）：纯观测键盘
    // Raw Input 是否到达（RIT 直投、绕过前台分发与热键匹配）。实证结论：非提权
    // 进程在提权游戏前台时 WM_HOTKEY 与 Raw Input 双盲（UIPI），提权后双通——
    // 本门保留为「热键未到达 vs 已到达未处理」的长期判据；零行为变更。
    let rid_kb = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 6,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: HWND(hwnd as *mut _),
    };
    // 触控板 digitizer（HID_USAGE_PAGE_DIGITIZER / 0x05 触控板）——路线X 生产
    // 输入源（2026-10-20 判定实验已证实可达）：PTP 触控板原始触点 HID 报告经此
    // 旁路投递给 trackpad.rs，解析双指中心差分实现两轴自由平移（绕开 ninput 轴
    // 锁定；官方 portal 只推 WM_POINTER 家族，Raw Input 路线实测 ~95-141Hz 零损耗）。
    // 不加 RIDEV_NOLEGACY → 系统默认手势处理不受影响（纯旁路）。
    let rid_tp = RAWINPUTDEVICE {
        usUsagePage: 0x0D,
        usUsage: 0x05,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: HWND(hwnd as *mut _),
    };
    match unsafe {
        RegisterRawInputDevices(
            &[rid, rid_kb, rid_tp],
            std::mem::size_of::<RAWINPUTDEVICE>() as u32,
        )
    } {
        Ok(()) => {
            crate::nlog!(
                "[rawinput] Raw Input 已注册（RIDEV_INPUTSINK → 常驻消息窗 {hwnd}；鼠标+键盘+触控板 digitizer）"
            )
        }
        Err(e) => crate::nlog!("[rawinput] Raw Input 注册失败（键盘观测/触控板平移不可用）: {e:?}"),
    }
}

/// WM_INPUT 处理（hotkey_win 消息窗 wndproc 臂）：RID_HEADER 只读 header
/// 判型（鼠标高频事件最低成本），仅键盘事件才全量读（键盘远比鼠标稀疏），
/// HID 报告派发给 trackpad 通道。DefWindowProcW 内部释放原始输入缓冲（MSDN）。
pub fn on_raw_input(_wparam: WPARAM, lparam: LPARAM) {
    unsafe {
        let hraw = HRAWINPUT(lparam.0 as *mut _);
        let mut hdr = RAWINPUTHEADER::default();
        let hdr_sz = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        let mut buf_sz = hdr_sz;
        let got = GetRawInputData(
            hraw,
            RID_HEADER,
            Some(&mut hdr as *mut RAWINPUTHEADER as *mut core::ffi::c_void),
            &mut buf_sz,
            hdr_sz,
        );
        if got != u32::MAX && hdr.dwType == RIM_TYPEKEYBOARD.0 {
            let mut size: u32 = 0;
            if GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_sz) != u32::MAX
                && size > 0
                && size <= std::mem::size_of::<RAWINPUT>() as u32
            {
                let mut raw = RAWINPUT::default();
                if GetRawInputData(
                    hraw,
                    RID_INPUT,
                    Some(&mut raw as *mut RAWINPUT as *mut core::ffi::c_void),
                    &mut size,
                    hdr_sz,
                ) != u32::MAX
                {
                    let kb = &raw.data.keyboard;
                    // 改键录制期观测第二源（2026-11-02）：实机证明低级钩对物理键
                    // 不投递（录制轮「回调 0」），而键盘 Raw Input 可达本进程（同轮
                    // 同线程 [rawkb] 留痕）——此处把物理按下也发布进观测快照，让
                    // 「你按的是这一组」的点名不再挂在钩链上（只观测不吞键）。
                    crate::hotkey_win::obs_note_raw_key(kb.VKey as u32, (kb.Flags & 0x01) == 0);
                    // Alt 全局按下跟踪（2026-10-09 手势冲突根治）：静默更新
                    // 无打点（高频修饰键，不刷屏）；make/break 对由 OS 保证
                    // 配对投递。
                    if kb.VKey == VK_MENU.0 {
                        crate::hotkey_win::note_alt_raw((kb.Flags & 0x01) != 0);
                    }
                    if kb.VKey == VK_ESCAPE.0 && (kb.Flags & 0x01) == 0 {
                        // 强制退出双通道（2026-11-29）：RegisterHotKey 被别的软件占用、或
                        // WM_HOTKEY 丢失时，物理键仍然到这里——Ctrl+Alt+Esc 直接强退整个进程。
                        let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16) & 0x8000 != 0;
                        let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16) & 0x8000 != 0;
                        if ctrl && alt {
                            crate::startup::safety::force_quit("RawInput");
                        }
                        // 普通 Esc：页面活着 → 归页面；页面死了 → 原生兜底普通收口。
                        crate::startup::safety::on_escape_raw();
                    }
                    // 键盘健康观测（2026-11-27 收口）：原「F1 重点事件打印 + 前台指纹」
                    // 每按一次 F1 刷两行，属 2026-10 原神提权测量门的遗留取证——结论
                    // 已固化进模块头注释，噪声退化为下方统一节流打点。
                    if ri_throttle(&RI_KB) {
                        // 逐键事件属于**调试级细节**（此前是 INFO：每按一个键就一行，终端与文件
    // 都被刷屏——实测单场会话 1000+ 行，淹没真正的关键行）。
    // 诊断输入通道时用 NAHIDA_LOG=debug 打开。
    crate::nlog_debug!("[rawkb] 键盘 Raw Input 到达（VKey={}）", kb.VKey);
                    }
                }
            }
        } else if got != u32::MAX && hdr.dwType == RIM_TYPEHID.0 {
            // 触控板 digitizer（0x0D/0x05）HID 原始触点报告 → trackpad 通道
            // （路线 X 2026-10-20：双指中心 delta 两轴自由平移，绕开
            // ninput 轴锁定；字段以描述符解析为准，见 trackpad.rs）。
            crate::trackpad::on_hid_report(hraw, hdr.hDevice);
        }
    }
}