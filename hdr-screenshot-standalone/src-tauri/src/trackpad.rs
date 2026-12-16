//! 触控板 HID 原始触点通道（路线 X，2026-10-20）：
//!
//! 目的：标注界面完成态「两轴自由平移」。PTP 触控板双指滑动经 ninput 手势
//! 引擎合成 WM_MOUSEWHEEL 时按起手向量锁主轴（近轴起手只发单轴合成消息，
//! 斜向起手才自由），前端拿不到自由两轴。Raw Input 注册 digitizer TLC
//! （0x0D/0x05）可旁路拿到**手势引擎的输入源**——原始触点 HID 报告
//! （判定实验实测 ~95-141Hz 零损耗），本模块按报告描述符解析触点，算双指
//! 中心 delta，每帧经 `tauri::ipc::Channel`（sync_streams::send_pan）推前端平移，
//! 绕开轴锁定。P1 车道（2026-12-05）：原 `tp-pan` 事件已废除——事件是低频广播，
//! 本流 60~140Hz 连续量走 Channel（有序、跳过事件分发）。
//! 旁路性：未加 RIDEV_NOLEGACY，系统手势/光标/合成滚动全不受影响。
//!
//! 字段布局以 HidP_GetValueCaps 描述符为准（不猜字节）：取 Contact Count
//! （0x54）、X（0x30）、Y（0x31）的 BitSize/LogicalMin/Max，每报告按 caps
//! 解析。双指判定 = Contact Count == 2；中心点逐报告差分累计 delta；
//! **每输入帧一次发送**——不设毫秒窗口/帧率常量，实际频率由前端 latest-wins
//! 与合成器背压决定（P2 车道，2026-12-05）；手势断裂（count != 2）重置中心
//! 基准并强制冲刷残余 delta。
//!
//! 消费端：前端 useResultView 完成态收 `pan` 通道两轴平移 + 触点活动窗内
//! 忽略 DOM wheel 平移（去重防双计；鼠标滚轮无触点活动时不发，零改动）。
//!
//! 线程模型：input_raw::on_raw_input 在 hotkey_win 消息线程 wndproc 内调用，
//! 本模块全程单线程（Mutex 仅形式防御）；发送经 sync_streams 全局通道表
//! （Channel 内部 Arc，可跨线程）。
//!
//! 归属：原 scroll/tp.rs，长截图剔除 S1 共享点提取（2026-11-25）迁至 crate 根；
//! 零锚触点读口与 corpus tap 随滚动语料工装退役，会话门改完成态可见门。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Devices::HumanInterfaceDevice::{
    HidP_GetCaps, HidP_GetUsageValue, HidP_GetValueCaps, HidP_Input, HIDP_CAPS,
    HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, HRAWINPUT, RAWHID, RAWINPUT, RAWINPUTHEADER,
    RIDI_DEVICENAME, RIDI_PREPARSEDDATA, RID_INPUT,
};

/// Digitizer usage page（Contact ID 0x51 / Scan Time 0x56 / Contact Count 0x54）
const DIG_PAGE: u16 = 0x0D;
/// Generic Desktop usage page（X 0x30 / Y 0x31 坐标 usage 所在——HID 规范
/// 坐标永远在 GD page；实机 caps dump 铁证 2026-10-20，首版按 0x0D 筛
/// X/Y 全部跳过致「缺少 X/Y value caps」）
const GD_PAGE: u16 = 0x01;
/// PTP 报告关键 usage（微软 PTP 认证规范）
const U_CONTACT_COUNT: u16 = 0x54;
const U_X: u16 = 0x30;
const U_Y: u16 = 0x31;
/// 单报告触点槽位上限（PTP 设备常见 4~5 触点；超上限 = 非触控板报告，忽略）
const MAX_SLOTS: usize = 5;
// 注：P2 车道（2026-12-05）已删除原「16ms 聚合窗口」常量与计时器。本模块**不
// 持有任何频率/节奏值**：每个 HID 输入帧处理完即发送一次，实际发送频率由管线
// 背压与前端 rAF/latest-wins 决定，不由后端定时。

/// 描述符缓存（进程级，首次 HID 报告到达时一次性解析）：None = 解析失败
/// 已放弃（不再重试，防每报告风暴）；Desc 持 preparsed 原始缓冲保证 ppd
/// 指针存活（Vec 堆数据不随结构体移动）。
static DESC: OnceLock<Option<Desc>> = OnceLock::new();
/// 解析失败只记一次日志（DESC_FAIL 计数门）
static DESC_FAIL: AtomicU32 = AtomicU32::new(0);
/// 双指中心基准（None = 手势断裂/未开始；count==2 时逐报告差分）
static CENTER: Mutex<Option<(i64, i64)>> = Mutex::new(None);
/// 单帧累计 delta（设备逻辑坐标）：一个 HID 输入帧处理完即冲刷发送，不跨帧
/// 蓄积——累计器只负责把「同一帧内的多次增量」合成一次发送，不承担节流职责。
static ACC: Mutex<(i64, i64)> = Mutex::new((0, 0));
/// 通道未注册/发送失败的一次性提示门（P1：Channel 替代事件；只打一次，高频不刷屏）
static PAN_SEND_WARNED: AtomicU32 = AtomicU32::new(0);

struct Desc {
    /// preparsed 原始缓冲（生命周期持有者；ppd 指向其堆数据）
    _buf: Vec<u8>,
    ppd: PHIDP_PREPARSED_DATA,
    x_bits: u16,
    y_bits: u16,
    x_lmin: i32,
    y_lmin: i32,
    /// 逻辑最大值（预留：实机跟手度微调时的设备坐标→像素换算基准）
    #[allow(dead_code)]
    x_lmax: i32,
    #[allow(dead_code)]
    y_lmax: i32,
    /// 每个 X 实例的 LinkCollection（逐触点独立 value，非数组——
    /// NTSTATUS 0xC011000B=NOT_VALUE_ARRAY 实证 2026-10-20）
    x_lcs: Vec<u16>,
    y_lcs: Vec<u16>,
}

/// tp-pan 事件载荷已删除（P1 车道，2026-12-05）：高频流改走
/// `crate::sync_streams::PanDelta`（`tauri::ipc::Channel`），字段 dx/dy 一一对应。
/// WM_INPUT HID 报告入口（input_raw::on_raw_input 调用，消息线程；
/// tp-pan emit 由 flush_agg 完成态可见门拦住）。
/// hdev = RAWINPUTHEADER.hDevice（设备句柄——GetRawInputDeviceInfoW 要求
/// 设备句柄而非 HRAWINPUT 消息句柄，首版传错致 preparsed 询大小失败）。
pub fn on_hid_report(hraw: HRAWINPUT, hdev: HANDLE) {
    let Some(report) = read_hid_report(hraw) else {
        return;
    };
    let desc = match DESC.get_or_init(|| load_desc(hdev)) {
        Some(d) => d,
        None => return,
    };
    // Contact Count（本报告有效触点数）
    let mut cnt: u32 = 0;
    let st = unsafe {
        HidP_GetUsageValue(
            HidP_Input,
            DIG_PAGE,
            None,
            U_CONTACT_COUNT,
            &mut cnt,
            desc.ppd,
            &report,
        )
    };
    if st != HIDP_STATUS_SUCCESS {
        return;
    }
    // 仅双指（count==2）做中心差分；其余（0/1/3+ 指 = 系统手势区）重置基准
    if cnt != 2 {
        let had = CENTER.lock().unwrap().is_some();
        *CENTER.lock().unwrap() = None;
        if had {
            flush_agg(); // 手势断裂：强制冲刷残余 delta（最后一段也不丢）
        }
        return;
    }
    let mut xs = [0i64; MAX_SLOTS];
    let mut ys = [0i64; MAX_SLOTS];
    if !read_vals(desc, &report, GD_PAGE, U_X, desc.x_bits, desc.x_lmin < 0, &desc.x_lcs, &mut xs)
        || !read_vals(desc, &report, GD_PAGE, U_Y, desc.y_bits, desc.y_lmin < 0, &desc.y_lcs, &mut ys)
    {
        return;
    }
    // 双指中心点（触点 ID 无关：中心轨迹在手势期内连续，交叉/换槽均稳定）。
    // 但一指抬起/另一指替换时 contact count 可短暂仍为 2，中心会瞬移；用
    // 设备逻辑量程的 1/6 作为跳变门限，超过即只重置基准、不产生平移。
    let cx = (xs[0] + xs[1]) / 2;
    let cy = (ys[0] + ys[1]) / 2;
    // 首次双指解析取证（只一次）：确认 read_vals 成功后实际值非零且合理
    static FIRST_CALC: AtomicU32 = AtomicU32::new(0);
    if FIRST_CALC.fetch_add(1, Ordering::SeqCst) == 0 {
        crate::nlog!(
            "[tpx] 首次双指解析：x=[{},{}] y=[{},{}] center=({cx},{cy})",
            xs[0], xs[1], ys[0], ys[1]
        );
    }
    let max_dx = (desc.x_lmax - desc.x_lmin).abs().max(600) as i64;
    let max_dy = (desc.y_lmax - desc.y_lmin).abs().max(600) as i64;
    let (delta, jumped) = {
        let mut c = CENTER.lock().unwrap();
        match *c {
            Some((pcx, pcy)) => {
                let d = (cx - pcx, cy - pcy);
                if d.0.abs() > max_dx / 6 || d.1.abs() > max_dy / 6 {
                    *c = Some((cx, cy));
                    ((0, 0), true)
                } else {
                    *c = Some((cx, cy));
                    (d, false)
                }
            }
            None => {
                *c = Some((cx, cy));
                ((0, 0), false)
            }
        }
    };
    if jumped {
        // 丢弃跳变帧；先把跳变前的正常残余刷出去，避免下一帧叠加。
        flush_agg();
        return;
    }
    if delta.0 != 0 || delta.1 != 0 {
        let mut a = ACC.lock().unwrap();
        a.0 += delta.0;
        a.1 += delta.1;
    }
    // 本输入帧处理到此结束：立即发送本帧累计 delta（一帧一次，无毫秒窗口）。
    flush_agg();
}

/// 全量读取 HID 报告字节（RAWHID.bRawData 柔性数组 → 动态缓冲；
/// 报告长度按 RAWHID.dwSizeHid/dwCount 校验）。
fn read_hid_report(hraw: HRAWINPUT) -> Option<Vec<u8>> {
    let hdr_sz = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut size: u32 = 0;
    if unsafe { GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_sz) } == u32::MAX
        || size == 0
    {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe {
        GetRawInputData(
            hraw,
            RID_INPUT,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            &mut size,
            hdr_sz,
        )
    } == u32::MAX
    {
        return None;
    }
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    let off = std::mem::offset_of!(RAWINPUT, data) + std::mem::offset_of!(RAWHID, bRawData);
    // raw.data 为 union（RAWINPUT_0），字段访问需 unsafe
    let len = unsafe {
        let hid = &raw.data.hid;
        hid.dwSizeHid as usize * hid.dwCount.max(1) as usize
    };
    if off + len > buf.len() {
        return None; // 报告长度不符（防御：dwSizeHid×dwCount 应落在缓冲内）
    }
    Some(buf[off..off + len].to_vec())
}

/// 一次性描述符解析：设备名（本体确认）+ preparsed data + value caps 字段布局。
fn load_desc(hdev: HANDLE) -> Option<Desc> {
    let dev_name = device_name(hdev);
    let mut sz: u32 = 0;
    // pData=NULL 询大小：返回值恒 0（MSDN 规定），所需大小写在 pcbSize，
    // 判据只看 sz；首版按返回值==0 判失败 → 把正常成功误判为失败。
    unsafe { GetRawInputDeviceInfoW(Some(hdev), RIDI_PREPARSEDDATA, None, &mut sz) };
    if sz == 0 {
        fail_log("preparsed 数据询大小失败");
        return None;
    }
    let mut buf = vec![0u8; sz as usize];
    let r = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdev),
            RIDI_PREPARSEDDATA,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            &mut sz,
        )
    };
    if r == 0 || r == u32::MAX {
        fail_log("preparsed 数据读取失败");
        return None;
    }
    let ppd = PHIDP_PREPARSED_DATA(buf.as_ptr() as isize);
    let mut caps = HIDP_CAPS::default();
    if unsafe { HidP_GetCaps(ppd, &mut caps) } != HIDP_STATUS_SUCCESS {
        fail_log("HidP_GetCaps 失败");
        return None;
    }
    // value caps 两遍读取（MSDN：NULL + 0 得所需数量，再分配填充）
    let mut n: u16 = 0;
    unsafe {
        let _ = HidP_GetValueCaps(HidP_Input, std::ptr::null_mut(), &mut n, ppd);
    }
    if n == 0 {
        fail_log("无 input value caps");
        return None;
    }
    let mut vcaps = vec![HIDP_VALUE_CAPS::default(); n as usize];
    let mut got = n;
    if unsafe { HidP_GetValueCaps(HidP_Input, vcaps.as_mut_ptr(), &mut got, ppd) }
        != HIDP_STATUS_SUCCESS
    {
        fail_log("HidP_GetValueCaps 失败");
        return None;
    }
    let mut x_info = None;
    let mut y_info = None;
    let mut x_lcs: Vec<u16> = Vec::new();
    let mut y_lcs: Vec<u16> = Vec::new();
    for c in vcaps.iter().take(got as usize) {
        // X/Y 在 Generic Desktop page (0x01)——实机 caps dump 铁证（2026-10-20）：
        // [1]p=0001/0030/b=16/log=[0,1584]、[2]p=0001/0031/b=16/log=[0,924]；
        // Digitizer page (0x0D) 下只有 Contact ID/Scan Time/Contact Count。
        if c.UsagePage != GD_PAGE {
            continue;
        }
        // X/Y 两种描述形态都要认：NotRange（Usage 精确 0x30/0x31）或 Range
        // （UsageMin..UsageMax 区间覆盖——PTP 设备常见 X/Y 坐标对合并为一个
        // Range caps）；首版只认 NotRange 致「缺少 X/Y value caps」误判
        // （2026-10-20 实机日志实证断点）。
        let (hits_x, hits_y) = if c.IsRange {
            let r = unsafe { c.Anonymous.Range };
            (
                r.UsageMin <= U_X && U_X <= r.UsageMax,
                r.UsageMin <= U_Y && U_Y <= r.UsageMax,
            )
        } else {
            let u = unsafe { c.Anonymous.NotRange.Usage };
            (u == U_X, u == U_Y)
        };
        // 每触点一个独立 LinkCollection（非 value array——0xC011000B 实证）
        if hits_x {
            if x_info.is_none() {
                x_info = Some((c.BitSize, c.LogicalMin, c.LogicalMax));
            }
            x_lcs.push(c.LinkCollection);
        }
        if hits_y {
            if y_info.is_none() {
                y_info = Some((c.BitSize, c.LogicalMin, c.LogicalMax));
            }
            y_lcs.push(c.LinkCollection);
        }
    }
    let (Some((x_bits, x_lmin, x_lmax)), Some((y_bits, y_lmin, y_lmax))) = (x_info, y_info) else {
        // 失败即 dump 全部 value caps（OnceLock 保证一次性，不刷屏）：描述符
        // 真实布局进日志，下一轮按数据修正，不靠猜。
        let mut dump = String::new();
        for (i, c) in vcaps.iter().take(got as usize).enumerate() {
            let u = if c.IsRange {
                let r = unsafe { c.Anonymous.Range };
                format!("R{:04X}-{:04X}", r.UsageMin, r.UsageMax)
            } else {
                let u = unsafe { c.Anonymous.NotRange.Usage };
                format!("{u:04X}")
            };
            dump.push_str(&format!(
                " [{i}]p={:04X}/{u}/b={}/rid={}/log=[{},{}]",
                c.UsagePage, c.BitSize, c.ReportID, c.LogicalMin, c.LogicalMax
            ));
        }
        crate::nlog_warn!(
            "[tpx] 缺少 X/Y value caps（非触控板报告形态）；caps dump {got} 条：{dump}"
        );
        return None;
    };
    crate::nlog!(
        "[tpx] 触控板描述符解析成功（设备={}；X bits={x_bits} log=[{x_lmin},{x_lmax}] lcs={x_lcs:?}；Y bits={y_bits} log=[{y_lmin},{y_lmax}] lcs={y_lcs:?}；valueCaps={}）",
        dev_name,
        got
    );
    Some(Desc {
        _buf: buf,
        ppd,
        x_bits,
        y_bits,
        x_lmin,
        y_lmin,
        x_lmax,
        y_lmax,
        x_lcs,
        y_lcs,
    })
}

/// RIDI_DEVICENAME 设备名（本体确认；截断 60 字符防长路径刷屏）。
/// MSDN 铁律：RIDI_DEVICENAME 的 pcbSize 是「字符计数」而非字节计数；
/// pData=NULL 询大小时返回值恒 0（大小写在 pcbSize），判据只看 pcbSize。
/// 首版两个错误叠加：按字节数/2 分配（缓冲只有所需一半，第二遍写入
/// 堆溢出 = STATUS_HEAP_CORRUPTION 真凶）+ 按返回值判失败（误判）。
fn device_name(hdev: HANDLE) -> String {
    let mut nsz: u32 = 0;
    unsafe { GetRawInputDeviceInfoW(Some(hdev), RIDI_DEVICENAME, None, &mut nsz) };
    if nsz == 0 {
        return "?".into();
    }
    // 字符数语义：分配 nsz+1 个 wchar（含终止符余量）
    let mut name = vec![0u16; nsz as usize + 1];
    let r = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdev),
            RIDI_DEVICENAME,
            Some(name.as_mut_ptr() as *mut core::ffi::c_void),
            &mut nsz,
        )
    };
    if r == 0 || r == u32::MAX {
        return "?".into();
    }
    // 返回值 = 复制的字节数（pcbSize 虽是字符数，返回值仍是字节数）
    let chars = (r as usize / 2).min(name.len());
    let s = String::from_utf16_lossy(&name[..chars]);
    if s.len() > 60 {
        format!("{}…", &s[..60])
    } else {
        s
    }
}

fn fail_log(msg: &str) {
    if DESC_FAIL.fetch_add(1, Ordering::SeqCst) == 0 {
        crate::nlog_warn!("[tpx] 触控板 HID 通道解析失败（放弃重试）：{msg}");
    }
}

/// 逐 LinkCollection 读取 usage value（每触点一个独立 value，非数组类型——
/// HidP_GetUsageValueArray 返回 0xC011000B=NOT_VALUE_ARRAY 实证 2026-10-20；
/// 正确 API = HidP_GetUsageValue + 指定 LinkCollection 逐实例读取）。
#[allow(clippy::too_many_arguments)]
fn read_vals(
    desc: &Desc,
    report: &[u8],
    page: u16,
    usage: u16,
    bits: u16,
    signed: bool,
    lcs: &[u16],
    out: &mut [i64; MAX_SLOTS],
) -> bool {
    for (i, &lc) in lcs.iter().enumerate().take(MAX_SLOTS) {
        let mut val: u32 = 0;
        let st = unsafe {
            HidP_GetUsageValue(HidP_Input, page, Some(lc), usage, &mut val, desc.ppd, report)
        };
        if st != HIDP_STATUS_SUCCESS {
            static RV_LOG: AtomicU32 = AtomicU32::new(0);
            if RV_LOG.fetch_add(1, Ordering::SeqCst) == 0 {
                crate::nlog_warn!(
                    "[tpx] read_vals 失败：page={page:04X} usage={usage:04X} lc={lc} status=0x{:08X}",
                    st.0 as u32
                );
            }
            return false;
        }
        out[i] = if signed && bits < 32 {
            let mask = (1u32 << bits) - 1;
            let v = val & mask;
            if v & (1 << (bits - 1)) != 0 {
                (v | !mask) as i32 as i64
            } else {
                v as i64
            }
        } else {
            val as i64
        };
    }
    true
}

/// 冲刷：发送累计 delta 并清零。P2 车道（2026-12-05）已删除「时间窗到点才发送」
/// 的节流逻辑——现在每个 HID 输入帧结束都会调用一次，即一帧一次发送，模块内
/// 不存在任何毫秒/频率判据；实际发送频率由前端 latest-wins（只消费最新值，
/// 中间值丢失无害）与合成器/管线背压决定。手势断裂与跳变帧两条非正常出口同样
/// 调用它，保证残余 delta 不被丢弃。
fn flush_agg() {
    let (dx, dy) = {
        let mut a = ACC.lock().unwrap();
        let v = *a;
        *a = (0, 0);
        v
    };
    if dx == 0 && dy == 0 {
        return;
    }
    // 完成态可见门（S1 提取时替代原滚动会话 active 门，2026-11-12 tp 断流
    // 根修语义延续）：overlay 不可见时双指手势没有平移消费端——滚动会话期
    // overlay 隐藏（穿透根治）、收口态同理，广播只会让隐藏的前端跟着移页。
    // 选区态 overlay 虽可见，前端 useResultView 的 phase!=done 门兜底。
    // 注意必须在首次发送打点之前，否则非完成态手势会偷跑「后端出口实证」信号。
    if !crate::window_manager::overlay_visible_win32() {
        return;
    }
    // 首次发送打点（后端出口实证，只一次）：与前端 [tp-pan] 首达打点对照，一轮
    // 测试即可判定 IPC 链路通断。日志串沿用原「emit tp-pan」字样不变——既有验证
    // 脚本按该串 grep（P1 改 Channel 是传输层替换，打点语义与抓取口径保持不变）。
    static FIRST_EMIT: AtomicU32 = AtomicU32::new(0);
    if FIRST_EMIT.fetch_add(1, Ordering::SeqCst) == 0 {
        crate::nlog!("[tpx] 首次 emit tp-pan（dx={dx} dy={dy}）——后端出口实证");
    }
    // 左键按住门控（2026-10-27 用户实锤根修）：绘制/拖拽必然「左键按住」，
    // 而正常双指平移是「悬空双指（左键未按）」。触控板「一指物理按住(左键down)
    // + 一指滑动绘制」的 Contact Count 同为 2，与双指平移在 HID 上无法区分——
    // 仅凭 count==2 会把绘制误判为双指平移致预览随绘制漂移（用户实锤）。故以
    // 「左键实时物理状态」作语义级区分：按住即不平移。GetAsyncKeyState 实时
    // 无状态、不经前端事件时序，是此处唯一不依赖指针事件序列的可靠判据
    // （前端 pointer 标志受 target/时序/pointerup 抖动影响，实测仍残留轻微移动）。
    if unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16) & 0x8000 != 0 } {
        return;
    }
    // 设置窗门控（2026-10-22 用户反馈根修）：设置窗占前时双指滑动是滚动
    // 设置页的动作，不得平移标注界面成品图（tp-pan 全局广播无焦点概念，
    // overlay 输入禁用挡不住——必须在广播源头斩断；门控标志由
    // finish_settings_present / close_settings_window 维护，原子读零开销）。
    if crate::window_manager::settings_front_now() {
        return;
    }
    // P1 车道（2026-12-05）：事件 → Channel（后→前高频有序流）。
    // 未注册（会话尚未握手 / 已收口）→ 静默丢弃 + 一次性日志：双指手势在无消费端
    // 时不该产生任何 IPC（原事件广播会被已隐藏/已死的监听器接走，纯浪费）。
    if !crate::sync_streams::send_pan(crate::sync_streams::PanDelta { dx, dy })
        && PAN_SEND_WARNED.fetch_add(1, Ordering::SeqCst) == 0
    {
        crate::nlog!(
            "[tpx] 通道未注册，双指平移丢弃（dx={dx} dy={dy}；等待前端 overlay_register_streams）"
        );
    }
}