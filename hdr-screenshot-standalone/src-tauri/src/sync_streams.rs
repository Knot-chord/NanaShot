//! 后→前高频有序流（`tauri::ipc::Channel`，P1 车道）：
//!
//! **Event 只传生命周期**（就绪/收口/错误等低频广播）；**高频有序流走 Channel**
//! ——Tauri 官方定位即如此：事件是 JSON + 逐 webview eval JS 的广播，适合低频、
//! 允许丢拍的通知；Channel 逐条有序（每条带 index，JS 侧缓冲乱序）且跳过事件
//! 系统的多监听器分发，更适合 60~140Hz 连续量。
//!
//! 本模块持有前端在页面就绪后注册一次的两条通道：
//! - `pan`：触控板双指平移 delta（设备逻辑坐标，后端 16ms 聚合，~60Hz；
//!   前端乘增益换算 css 像素）——原 `tp-pan` 事件；
//! - `rect`：HDR 垫层成品图**实际放置 rect**（屏幕物理坐标：已加回并集原点，
//!   「变化即发」+ 8ms 心跳节流）——原 `hdr-result-rect` 事件。
//!
//! 生命周期：**通道的生命周期 = 页面（webview）的生命周期，不是会话的生命周期**。
//! 页面只在启动时加载一次、会话间复用（dismiss 只把窗口停靠到虚拟桌面之外，不
//! reload），因此注册一次即对后续所有会话有效；通道真正失效（页面被导航/重载、
//! 消费端已死）由**发送失败**判据统一处置——[`send_pan`] / [`send_result_rect`]
//! 发送失败即置 None，下次页面挂载时重新注册。此前在 `window_manager::session_leave`
//! 里按会话收口清空（理由写的是「旧页面会随 reload 失效」——那是旧架构的假设），
//! 结果**第二个会话起整场无 rect 通知**（实机日志实证：`rect 通道未注册，放置 rect
//! 丢弃`，done 态几何/平移全部失效）。一处判据（发送失败）胜过两处边界。
//!
//! 并发：全局 `Mutex<Option<Streams>>`，锁只护「注册/取通道」，**发送在锁外**
//! （Channel 克隆 = Arc 计数；send 内部走 webview eval，绝不持全局锁跨越 IPC）。
//! 单条发送微秒级、两条流各自 8~16ms 聚合节流，不构成热路径瓶颈。poison 一律
//! `into_inner` 取回，单线程崩溃不传染全局。

use std::sync::Mutex;

use serde::Serialize;
use tauri::ipc::Channel;

/// 双指平移增量（设备逻辑坐标 delta；前端乘增益换算 css 像素）。
#[derive(Clone, Serialize)]
pub struct PanDelta {
    pub dx: i64,
    pub dy: i64,
}

/// 成品图实际放置 rect（屏幕物理坐标：已加回并集原点，前端减 winOrigin 得 css 几何）。
#[derive(Clone, Serialize)]
pub struct ResultRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 已注册的两条通道（一个结构体一把锁：注册/收口原子切换，避免两通道短暂错配）。
struct Streams {
    pan: Channel<PanDelta>,
    rect: Channel<ResultRect>,
}

/// 全局流表：None = 前端尚未注册或会话已收口。
static STREAMS: Mutex<Option<Streams>> = Mutex::new(None);

/// 持锁（poison 取回内部值，不传播 panic：热路径不能因一次崩溃永久断流）。
fn lock() -> std::sync::MutexGuard<'static, Option<Streams>> {
    STREAMS.lock().unwrap_or_else(|e| e.into_inner())
}

/// 注册后→前高频流（页面就绪后由前端调用一次，覆盖旧值即重建）。
pub fn register(pan: Channel<PanDelta>, rect: Channel<ResultRect>) {
    *lock() = Some(Streams { pan, rect });
    // 证据化：注册成功必须可从日志判定（否则「流不通」只能靠猜）
    crate::nlog!("[streams] 后→前通道已注册（pan + rect）");
}

/// 清空流表（**只由发送失败判据调用**：通道失效即置 None，等页面挂载重新注册）。
fn clear() {
    *lock() = None;
}

/// 发送一条双指平移增量。未注册 → false；发送失败（页面已死/通道失效）→
/// 清空流表并 false（下次注册前不再尝试，避免对死通道反复 eval）。
pub fn send_pan(d: PanDelta) -> bool {
    // 先把通道克隆出锁（Channel 克隆 = Arc 计数，纳秒级），**发送在锁外**：
    // send 内部要走 webview eval（可能跨线程投递），绝不能持全局锁跨越 IPC。
    let chan = lock().as_ref().map(|s| s.pan.clone());
    let Some(chan) = chan else {
        return false;
    };
    if chan.send(d).is_err() {
        clear();
        return false;
    }
    true
}

/// 发送一条成品图放置 rect。语义同 [`send_pan`]（同样锁外发送）。
pub fn send_result_rect(r: ResultRect) -> bool {
    let chan = lock().as_ref().map(|s| s.rect.clone());
    let Some(chan) = chan else {
        return false;
    };
    if chan.send(r).is_err() {
        clear();
        return false;
    }
    true
}
