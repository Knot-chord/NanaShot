//! 显示器枚举：混合 DPI、负坐标、并集坐标系（旋转屏预留字段，补验待阶段 F）。
//!
//! 全部捕获/选区几何按"并集坐标系"（物理像素）计算：原点是虚拟桌面左上角，
//! 主屏不一定在原点、副屏可为负坐标——POC 混合 DPI 双屏 6720×2160 实证口径。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Once, RwLock};
use std::time::Duration;

use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, POINT, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};

use crate::core::hdr::detect::{query_display_hdr, HdrInfo};
use crate::core::types::{MonitorLayout, Rect};

/// 钉死进程 DPI 感知为 Per-Monitor V2（幂等，失败即已有更高级别声明，忽略）。
/// 根因（实机实证）：DXGI 输出坐标恒为物理像素，而 EnumDisplayMonitors 随感知级别变化，
/// 不钉死则两套坐标系在混合 DPI 下必然对不上（DuplicateOutput E_INVALIDARG/尺寸翻倍）。
pub fn ensure_dpi_awareness() {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

/// 显示器信息（物理像素，并集坐标系）。
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    /// 枚举序号（系统枚举顺序，稳定但不保证跨会话不变——跨会话按矩形匹配）
    pub index: usize,
    /// 系统句柄（WGC CreateForMonitor 等 interop 入口需要）
    pub hmonitor: HMONITOR,
    /// 设备名（如 `\\.\DISPLAY1`）
    pub name: String,
    /// 全屏矩形（并集坐标系，副屏可为负）
    pub rect: Rect,
    /// 工作区矩形（扣除任务栏）
    pub work_rect: Rect,
    /// 缩放比（effective DPI / 96，混合 DPI 场景逐屏独立）
    pub scale: f64,
    pub is_primary: bool,

    /// HDR 能力快照（DXGI_OUTPUT_DESC1 + DisplayConfig SDR 白点，阶段 C 接入）：
    /// 查询失败为默认 SDR（is_hdr=false, sdr_white=240）——快照/成品图映射按此分派。
    pub hdr: HdrInfo,
}

impl MonitorInfo {
    /// 屏幕编号 = **Windows 的显示器编号**（`\\.\DISPLAYn` 的 n；`06 §5` 第 6 条
    /// 2026-12-12 用户裁定：屏幕编号统一使用 Windows 的显示器编号，不另行编号）。
    /// 这是全仓唯一的屏编号来源：`display::plan` 的 `ScreenPlan.num`、
    /// `region_resolve.screens[].num`、overlay 监视器列表 `num` 全部取本值；
    /// 不得再按物理布局阅读序另编一套。设备名解析失败时回退枚举序号（index+1）。
    pub fn display_num(&self) -> i32 {
        self.name
            .trim_start_matches(r"\\.\DISPLAY")
            .parse::<i32>()
            .unwrap_or(self.index as i32 + 1)
    }
}

/// 会话级权威 HDR 拓扑快照：会话入口一次查询、全程复用，杜绝同屏 is_hdr/sdr_white
/// 在不同调用点抖动。根因：DXGI find_output_desc1/query_sdr_white 可瞬时失败 →
/// 静默降级默认 SDR，每次 enumerate 重查会让同一屏得到不一致的 HDR 判定 →
/// cross_domain_gain / k / region 判域互相打架 → 跨屏漏提亮「太暗」（历史实证）。
/// 会话外为 None：enumerate 走即时查询（显示器热插拔 / HDR 切换即时反映）。
/// MonitorInfo 内含 HMONITOR（*mut c_void，windows-rs 保守标记 !Send/!Sync），
/// 无法直接入 static；HMONITOR 是进程级显示器句柄（值语义、跨线程有效，与
/// wgc.rs SendItem/SendFrame 同口径），手工补 Send+Sync 令快照可跨线程共享。
struct TopoCache(Option<Vec<MonitorInfo>>);
// SAFETY: 唯一裸指针 HMONITOR 为进程级句柄、跨线程有效（同 wgc.rs 缓存口径）；
// 其余字段 Rect/String/HdrInfo/usize/bool/f64/u32 均 Send+Sync。
unsafe impl Send for TopoCache {}
unsafe impl Sync for TopoCache {}

static TOPOLOGY: RwLock<TopoCache> = RwLock::new(TopoCache(None));

// ===================== D28：唤醒/显示变化 → 拓扑刷新判定 =====================
//
// 每次唤醒必须重新采样「显示器拓扑 + 每屏 HDR/SDR 模式 + SDR 白点」，
// 并且只有「显示器身份/几何」变化才需要丢弃派生的捕获缓存（WGC 显示器会话 /
// D3D 设备 / GraphicsCaptureItem）——它们按矩形缓存，显示器拔出重插后旧捕获项
// 已失效，不刷新就会沿用启动时的旧拓扑直到重启应用。HDR 模式 / 白点变化只影响
// 判域与显示金额，不改变帧来源，故不触发捕获缓存重建。

/// 显示器记录（紧凑、可跨线程保存）：捕获缓存失效判定的唯一输入。
/// 含 HMONITOR 句柄值——同矩形重插往往拿到新句柄，仅靠矩形无法发现热插拔。
#[derive(Debug, Clone, PartialEq)]
struct MonitorRecord {
    name: String,
    hmon: isize,
    rect: (i32, i32, i32, i32),
    scale_milli: i32,
    hdr: bool,
    white: f32,
}

fn topology_records(list: &[MonitorInfo]) -> Vec<MonitorRecord> {
    let mut out: Vec<MonitorRecord> = list
        .iter()
        .map(|m| MonitorRecord {
            name: m.name.clone(),
            hmon: m.hmonitor.0 as isize,
            rect: (m.rect.x, m.rect.y, m.rect.width, m.rect.height),
            scale_milli: (m.scale * 1000.0).round() as i32,
            hdr: m.hdr.is_hdr,
            white: m.hdr.sdr_white_nits,
        })
        .collect();
    // 系统枚举顺序不保证稳定，按身份排序后比较，避免无变化却判成变化。
    out.sort_by(|a, b| {
        (&a.name, a.hmon, a.rect, a.scale_milli).cmp(&(&b.name, b.hmon, b.rect, b.scale_milli))
    });
    out
}

fn records_union(records: &[MonitorRecord]) -> Option<Rect> {
    let first = records.first()?.rect;
    let (mut min_x, mut min_y) = (first.0, first.1);
    let (mut max_x, mut max_y) = (first.0 + first.2, first.1 + first.3);
    for r in &records[1..] {
        min_x = min_x.min(r.rect.0);
        min_y = min_y.min(r.rect.1);
        max_x = max_x.max(r.rect.0 + r.rect.2);
        max_y = max_y.max(r.rect.1 + r.rect.3);
    }
    Some(Rect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    })
}

/// 前后两次拓扑快照的差异（纯函数·单测覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct TopologyDelta {
    /// 显示器身份/几何/DPI 变化（集合、HMONITOR、矩形、缩放）
    monitors_changed: bool,
    /// 并集包围盒变化
    union_changed: bool,
    /// 任一屏 HDR/SDR 模式变化
    hdr_changed: bool,
    /// 任一屏 SDR 白点变化
    white_changed: bool,
}

impl TopologyDelta {
    fn any(&self) -> bool {
        self.monitors_changed || self.union_changed || self.hdr_changed || self.white_changed
    }

    /// 派生捕获缓存是否必须失效（D28）：只有显示器身份/几何/DPI 变化才影响
    /// 帧来源（WGC 会话按矩形 + 设备缓存）；HDR 模式/白点变化由权威快照刷新，
    /// 捕获帧来源不变，不清缓存（避免"拖动 SDR 亮度滑杆 → 每隔 1.5s 清一次"）。
    fn invalidates_capture_caches(&self) -> bool {
        self.monitors_changed
    }
}

fn topology_delta(prev: &[MonitorRecord], next: &[MonitorRecord]) -> TopologyDelta {
    let same_count = prev.len() == next.len();
    let monitors_changed = !same_count
        || prev.iter().zip(next).any(|(a, b)| {
            a.name != b.name || a.hmon != b.hmon || a.rect != b.rect || a.scale_milli != b.scale_milli
        });
    let hdr_changed =
        !same_count || prev.iter().zip(next).any(|(a, b)| a.hdr != b.hdr);
    let white_changed = !same_count
        || prev
            .iter()
            .zip(next)
            .any(|(a, b)| (a.white - b.white).abs() > 0.01);
    let union_changed = records_union(prev) != records_union(next);
    TopologyDelta {
        monitors_changed,
        union_changed,
        hdr_changed,
        white_changed,
    }
}

/// 最近一次观测到的拓扑记录（跨会话保留：invalidate_topology 不清它，
/// 否则拔插后再唤醒无从判定"上次长什么样"）。
static LAST_TOPOLOGY: RwLock<Option<Vec<MonitorRecord>>> = RwLock::new(None);

/// 拓扑代际：显示器身份/几何/DPI 每次变化 +1。捕获缓存（wgc）据此惰性失效。
static TOPO_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 拓扑代际（wgc 捕获缓存失效判定读）。
pub fn topology_epoch() -> u64 {
    TOPO_EPOCH.load(Ordering::Acquire)
}

/// 记录一次拓扑观测并返回与上次的差异；发生变化时打可观测日志，身份/几何
/// 变化时代际 +1。`source` = wake / display / poll（日志归因）。
fn note_topology(list: &[MonitorInfo], source: &str) -> TopologyDelta {
    let next = topology_records(list);
    let mut last = LAST_TOPOLOGY.write().unwrap();
    let delta = match last.as_ref() {
        Some(prev) => topology_delta(prev, &next),
        None => topology_delta(&[], &next),
    };
    if delta.any() {
        if delta.invalidates_capture_caches() {
            TOPO_EPOCH.fetch_add(1, Ordering::AcqRel);
        }
        crate::nlog!(
            "[topo] 拓扑变化 source={} monitors={} union={} hdr={} white={} epoch={} 屏={}",
            source,
            delta.monitors_changed,
            delta.union_changed,
            delta.hdr_changed,
            delta.white_changed,
            TOPO_EPOCH.load(Ordering::Acquire),
            next.len()
        );
    }
    *last = Some(next);
    delta
}

/// 重建会话级权威快照（会话入口调用：overlay 呈现 / 滚动会话启动）：无条件
/// 即时重查 + 覆盖缓存 + 逐屏落可观测日志，作为整会话色彩判域的唯一权威源。
pub fn refresh_topology() {
    // 计划 C3：从后台轮询确认缓存装配权威快照——移除热键路径上的内联
    // enumerate_uncached + query_display_hdr（DXGI 枚举含 3×5ms 重试·数十 ms·且会
    // 把显示重配瞬态锁进整会话 = 问题三根因）。零延迟消费滞回后确认态；仅
    // 冷启动首帧（缓存未就绪）回落即时枚举一次。
    let list = read_poll_cache().unwrap_or_else(enumerate_uncached);
    publish_topology(list);
}

/// 唤醒/显示变化时强制即时采样：不读轮询缓存、不等 HDR 滞回——常驻后台期间
/// Windows 改了 HDR/SDR 模式、SDR 白点、DPI 缩放或屏幕布局，下一次捕捉必须用
/// 当前状态。代价是一次 enumerate（数十 ms），只发生在会话入口。
pub fn refresh_topology_now() {
    refresh_topology_now_reason("session");
}

/// 同 `refresh_topology_now`，`reason` 写入 [topo]/[dpi] 观测日志
/// （wake = 热键/托盘唤起；display = WM_DISPLAYCHANGE 显示器拓扑变更）。
pub fn refresh_topology_now_reason(reason: &str) {
    let list = enumerate_uncached();
    // 先比较并推进捕获缓存代际，再发布新快照（消费者读到的必是本次新拓扑）。
    let _ = note_topology(&list, reason);
    // 让在途轮询的旧枚举结果作废（否则它可能把旧拓扑/hist 写回 POLL_CACHE）。
    FORCE_GEN.fetch_add(1, Ordering::AcqRel);
    HYST_RESET.store(true, Ordering::Release);
    // 同步回轮询缓存：会话外的 enumerate（并集/几何刷新）也立即看到新拓扑。
    *POLL_CACHE.write().unwrap() = PollCache(Some(list.clone()));
    publish_topology(list);
}

fn publish_topology(list: Vec<MonitorInfo>) {
    for m in &list {
        crate::nlog!(
            "[topo] 权威快照 屏{} {:?} HDR={} SDR白={}nits 峰值={}nits",
            m.index,
            m.rect,
            m.hdr.is_hdr,
            m.hdr.sdr_white_nits,
            m.hdr.peak_nits
        );
    }
    // 定稿 15.2 第0层环境感知：设备能力（CPU 逻辑核 = 截图并行度主基准，大图留 1
    // 核给前台，见 tonemap::par_threads）。GPU/内存探测属 16.1 能力探测（实测驱动 +
    // 陌生 API 需查证），本轮不引入。
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    crate::nlog!("[topo] 设备能力：CPU 逻辑核 {}（会话级环境感知）", cores);
    TOPOLOGY.write().unwrap().0 = Some(list);
}

/// 清空权威快照（会话收口调用：overlay 隐藏 / 滚动收尾）：此后 enumerate 回到
/// 即时查询。幂等——重复调用或与 refresh 交错均无害。
pub fn invalidate_topology() {
    TOPOLOGY.write().unwrap().0 = None;
}

/// 拓扑快照代际：每次向前端推送 +1。前端只接受更大的 gen（丢弃乱序/重放）。
static TOPO_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 推送用的拓扑快照（唯一生产者：会话入口/显示变化后调用一次）。
/// 只描述"当前时刻的屏事实"，不做任何坐标换算——换算在前端 coords 一处完成。
pub fn topology_snapshot_json(reason: &str) -> Option<serde_json::Value> {
    let list = enumerate();
    let union = union_bounds(&list)?;
    let gen = TOPO_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let monitors: Vec<serde_json::Value> = list
        .iter()
        .map(|m| {
            serde_json::json!({
                "x": m.rect.x,
                "y": m.rect.y,
                "w": m.rect.width,
                "h": m.rect.height,
                "scale": m.scale,
                "hdr": m.hdr.is_hdr,
                "sdrWhite": m.hdr.sdr_white_nits,
            })
        })
        .collect();
    let hdr: Vec<&str> = list
        .iter()
        .map(|m| if m.hdr.is_hdr { "hdr" } else { "sdr" })
        .collect();
    let whites: Vec<String> = list
        .iter()
        .map(|m| format!("{:.0}", m.hdr.sdr_white_nits))
        .collect();
    crate::nlog!(
        "[dpi] gen={} reason={} union=({},{} {}x{}) 屏={} hdr=[{}] sdrWhite=[{}]",
        gen,
        reason,
        union.x,
        union.y,
        union.width,
        union.height,
        monitors.len(),
        hdr.join(","),
        whites.join(",")
    );
    Some(serde_json::json!({
        "gen": gen,
        "reason": reason,
        "union": { "x": union.x, "y": union.y, "w": union.width, "h": union.height },
        "monitors": monitors,
    }))
}

/// 枚举全部显示器：会话内优先返回权威快照（保证同会话各调用点判域一致）；
/// 会话外（无快照）即时枚举（失败返回空列表，上层自行兜底提示）。
pub fn enumerate() -> Vec<MonitorInfo> {
    // 会话内优先返回权威快照（保证同会话各调用点判域一致·不变）
    if let Some(cached) = TOPOLOGY.read().unwrap().0.as_ref() {
        return cached.clone();
    }
    // 会话外：零延迟读后台轮询确认缓存（滞回后·屏幕显示状态唯一真源）——取代
    // 旧即时 enumerate_uncached（内联系统查询·慢且无防抖）；仅冷启动首帧回落即时枚举。
    read_poll_cache().unwrap_or_else(enumerate_uncached)
}

/// 即时枚举（不读不写权威快照）：refresh_topology 与会话外 enumerate 共用。
fn enumerate_uncached() -> Vec<MonitorInfo> {
    ensure_dpi_awareness();
    let mut out: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut out as *mut Vec<MonitorInfo> as isize),
        );
    }
    out
}

// ===================== 问题三：后台轮询基座 + 无锁缓存（唯一真源） =====================
//
// 病根（计划 §一·问题三）：屏幕类型检测无防抖 + 多源碎片化 + 热键内联查询——
// 09:55 一次显示重配（8bit SDR·分辨率变更）的**瞬态**被 refresh_topology 锁进
// 权威快照，整会话（约 7.5min）误判纯 SDR。根治：后台低频轮询基座持续刷新 +
// is_hdr 滞回防抖吸收瞬态 + 消费端零延迟只读缓存（否决 WM_ACTIVATEAPP/热键即时查询）。

/// 后台轮询间隔：1.5s（计划 C1「1~2s」中值——足够吸收亚秒级重配瞬态，又让
/// Windows「SDR 内容亮度」滑杆调整近实时反映到标注锚定）。单次 enumerate_uncached
/// 数十 ms、后台线程执行、功耗可忽略（不在热键/捕获热路径）。
const POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// is_hdr 滞回阈值（计划 C2）：连续 N 次轮询一致才翻转确认态。N=3 × 1.5s ≈ 4.5s
/// 收敛真实持续变化（如 09:55 的 7.5min SDR），亚秒级重配瞬态（1~2 次不一致观测）
/// 被吸收。sdr_white **不**滞回（滑杆调整属真实变化·须近实时跟随·见 debounce_hdr）。
const IS_HDR_HYSTERESIS: u32 = 3;

/// 已确认（滞回后）显示器快照——问题三屏幕显示状态**唯一真源**。后台轮询线程独占
/// 写、消费端只读（clone·零系统 API·零延迟）。None = 尚未完成首次轮询（冷启动窗口·
/// 消费端回落 enumerate_uncached 一次）。
/// 用 RwLock<Option<Vec<_>>>（整快照发布·clone-on-read·与既有 TopoCache 同口径同
/// 模式）而非逐屏 AtomicU32/AtomicBool：整快照一次性发布保证同屏 is_hdr/sdr_white/
/// rect/peak **跨字段一致读**（分离原子量会撕裂出「is_hdr 新值 + sdr_white 旧值」的
/// 非法组合），且天然承载可变屏数——契合「单一真源·去碎片化」纪律（计划 §五裁决的
/// 原子缓存意图·以更纯净的整快照实现）。MonitorInfo 内含 HMONITOR（*mut c_void·
/// windows-rs 保守标记 !Send/!Sync）无法直接入 static；同 TopoCache 口径手工补
/// Send+Sync（HMONITOR 为进程级句柄·跨线程有效·后台轮询线程写 / 消费线程读正依赖此语义）。
struct PollCache(Option<Vec<MonitorInfo>>);
// SAFETY: 唯一裸指针 HMONITOR 为进程级显示器句柄、跨线程有效（同 TopoCache/wgc.rs
// 缓存口径）；其余字段 Vec<MonitorInfo> 内 Rect/String/HdrInfo 均 Send+Sync。
unsafe impl Send for PollCache {}
unsafe impl Sync for PollCache {}

static POLL_CACHE: RwLock<PollCache> = RwLock::new(PollCache(None));

/// 轮询线程一次性启动守卫（幂等·杜绝重复 spawn 线程泄漏）。
static POLL_STARTED: Once = Once::new();

/// 强制采样后要求轮询线程清空 is_hdr 滞回状态：否则旧的 confirmed 值可能
/// 在下一轮把刚确认的新模式覆盖回去，导致唤醒后仍读旧拓扑。
static HYST_RESET: AtomicBool = AtomicBool::new(false);

/// 强制刷新代际：refresh_topology_now 每次 +1。轮询线程在开始枚举前记下
/// 该值，写完前发现已变化则丢弃本轮结果——否则一次在途的旧枚举可能把
/// 热插拔前的布局/HDR 判定写回 POLL_CACHE（唤醒已发布的新拓扑被污染）。
static FORCE_GEN: AtomicU64 = AtomicU64::new(0);

/// is_hdr 滞回状态（每屏一份·键 = GDI 设备名 `\\.\DISPLAYn`——跨分辨率重配稳定，
/// 而 rect 会在重配时变·用 rect 键恰好在最需要防抖时丢状态）。步进逻辑纯函数化。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HystState {
    /// 已确认态（消费端读到的 is_hdr）
    confirmed: bool,
    /// 当前连续观测到的候选值
    streak_val: bool,
    /// 候选值连续命中次数
    streak: u32,
}

/// is_hdr 滞回单步（纯函数·计划 C2「连续 N 次一致才翻转」）：观测值与候选相同则
/// 累加连击、否则重置连击为 1 并切换候选；连击达阈值且与确认态不同才翻转确认态。
/// 亚秒级瞬态（连击 < 阈值）被吸收，真实持续变化（连续 N 次）收敛。
fn hysteresis_next(state: HystState, observed: bool, threshold: u32) -> HystState {
    let (streak_val, streak) = if observed == state.streak_val {
        (state.streak_val, state.streak.saturating_add(1))
    } else {
        (observed, 1)
    };
    let confirmed = if streak >= threshold && state.confirmed != streak_val {
        streak_val
    } else {
        state.confirmed
    };
    HystState {
        confirmed,
        streak_val,
        streak,
    }
}

/// 确保后台轮询线程已启动（幂等·首次访问惰性启动·无需 app setup 钩子）。线程为
/// 进程级 daemon：随应用生命周期存活、进程退出即回收——Once 守卫杜绝重复 spawn
/// （无线程/句柄泄漏）；线程不持有跨轮资源（每轮 enumerate_uncached 自清理）。
fn ensure_polling() {
    POLL_STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("mon-poll".into())
            .spawn(poll_loop);
    });
}

/// 后台轮询主体：每 POLL_INTERVAL 枚举全部屏 → is_hdr 滞回防抖 → 发布确认快照。
fn poll_loop() {
    // 每屏滞回状态（线程本地·跨轮持久·键 = 设备名·屏消失即淘汰）
    let mut hyst: HashMap<String, HystState> = HashMap::new();
    loop {
        let gen_before = FORCE_GEN.load(Ordering::Acquire);
        if HYST_RESET.swap(false, Ordering::AcqRel) {
            hyst.clear();
        }
        let confirmed = debounce_hdr(enumerate_uncached(), &mut hyst);
        // 发布与强制刷新互斥：持 POLL_CACHE 写锁时再核代际——ensure_if 顺序
        // 保证「强制刷新写的新快照」一定晚于本轮判定，旧枚举既不能写回缓存，
        // 也不能污染 LAST_TOPOLOGY（否则刚发布的新拓扑被旧值顶掉）。
        let mut cache = POLL_CACHE.write().unwrap();
        if FORCE_GEN.load(Ordering::Acquire) != gen_before {
            // 本轮枚举期间发生了强制刷新：结果可能含旧拓扑 → 丢弃，并清滞回
            // 让下一轮从新的观测重新播种（不让旧 confirmed 覆盖回新快照）。
            drop(cache);
            hyst.clear();
            continue;
        }
        let _ = note_topology(&confirmed, "poll");
        *cache = PollCache(Some(confirmed));
        drop(cache);
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// 读后台轮询确认缓存（零延迟·clone·消费端唯一入口）；顺带确保轮询线程已启动。
/// None = 尚未完成首次轮询（冷启动首帧·调用方回落 enumerate_uncached）。
fn read_poll_cache() -> Option<Vec<MonitorInfo>> {
    ensure_polling();
    POLL_CACHE.read().unwrap().0.clone()
}

/// 对一批原始枚举结果施加 is_hdr 滞回（纯逻辑·与系统查询解耦·可 test --lib 覆盖）：
/// 逐屏按设备名取/播种滞回状态（**首见即以观测值播种确认态**·免冷启动 4.5s 盲区）、
/// 步进、覆写 is_hdr 为确认态；sdr_white/rect/peak 保留最新原始值（滑杆调整须近实时）；
/// 淘汰已拔除屏的滞回状态（防 HashMap 无界增长·热插拔不泄漏）。
fn debounce_hdr(raw: Vec<MonitorInfo>, hyst: &mut HashMap<String, HystState>) -> Vec<MonitorInfo> {
    let mut seen: Vec<String> = Vec::with_capacity(raw.len());
    let out: Vec<MonitorInfo> = raw
        .into_iter()
        .map(|mut m| {
            let st = hyst.entry(m.name.clone()).or_insert(HystState {
                confirmed: m.hdr.is_hdr,
                streak_val: m.hdr.is_hdr,
                streak: IS_HDR_HYSTERESIS,
            });
            *st = hysteresis_next(*st, m.hdr.is_hdr, IS_HDR_HYSTERESIS);
            m.hdr.is_hdr = st.confirmed;
            seen.push(m.name.clone());
            m
        })
        .collect();
    hyst.retain(|name, _| seen.iter().any(|s| s == name));
    out
}

/// 所有显示器**工作区**的并集包围盒（overlay 窗口几何）：系统已扣除任务栏/停靠栏
/// （rcWork），截图会话期间任务栏与托盘区域完全让出——全屏并集会盖住任务栏，
/// 点击被 overlay 吞掉（用户反馈：点托盘展开按钮被吞，UI 卡死无法操作）。
pub fn work_union_bounds(list: &[MonitorInfo]) -> Option<Rect> {
    let first = list.first()?.work_rect;
    let (mut min_x, mut min_y) = (first.x, first.y);
    let (mut max_x, mut max_y) = (first.x + first.width, first.y + first.height);
    for m in &list[1..] {
        min_x = min_x.min(m.work_rect.x);
        min_y = min_y.min(m.work_rect.y);
        max_x = max_x.max(m.work_rect.x + m.work_rect.width);
        max_y = max_y.max(m.work_rect.y + m.work_rect.height);
    }
    Some(Rect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    })
}

/// 所有显示器的并集包围盒（快照背景全桌面捕获的几何）。
pub fn union_bounds(list: &[MonitorInfo]) -> Option<Rect> {
    let first = list.first()?.rect;
    let (mut min_x, mut min_y) = (first.x, first.y);
    let (mut max_x, mut max_y) = (first.x + first.width, first.y + first.height);
    for m in &list[1..] {
        min_x = min_x.min(m.rect.x);
        min_y = min_y.min(m.rect.y);
        max_x = max_x.max(m.rect.x + m.rect.width);
        max_y = max_y.max(m.rect.y + m.rect.height);
    }
    Some(Rect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    })
}

/// 屏矩形 → 指定坐标系下的 `[x0, y0, x1, y1]`：**屏矩形唯一的换算点**。
///
/// `origin` = 该坐标系左上角，只有两个合法取值：
/// - `(0, 0)` = 虚拟桌面坐标（**屏幕原点原样保留**）。`core::display::plan` 的
///   `Screen.rect_union_local` 用此口径——屏的唯一标识是屏幕原点，`rect.x/y` 只是
///   它的载体；
/// - `union_origin(..)` = **并集局部坐标**。显示层（`hdr_layer` 的 SDR 屏区域、
///   PS 的 `SdrRects`、纹理/窗口像素）用此口径。
///
/// 同一份数学、同一个来源（显示器枚举），差别只在参考原点。**其它层禁止再手写
/// `rect.x ± 原点`**（`07 §3.13` H3/H8 的「两套坐标」温床）。
pub fn rects_in_frame(list: &[MonitorInfo], origin: (i32, i32)) -> Vec<[f32; 4]> {
    list.iter()
        .map(|m| {
            let (x0, y0) = (m.rect.x - origin.0, m.rect.y - origin.1);
            [
                x0 as f32,
                y0 as f32,
                (x0 + m.rect.width) as f32,
                (y0 + m.rect.height) as f32,
            ]
        })
        .collect()
}

/// 并集原点（虚拟桌面左上角，副屏在左/上时为负）；空列表 → `(0, 0)`。
/// 「并集局部坐标」的唯一原点定义（与 `union_bounds` 同源，不再各算一份）。
pub fn union_origin(list: &[MonitorInfo]) -> (i32, i32) {
    union_bounds(list).map(|u| (u.x, u.y)).unwrap_or((0, 0))
}

/// `MonitorInfo` 列表 → **并集局部坐标**矩形 `Vec<[x0, y0, x1, y1]>`（顺序同入参）。
///
/// 纯函数、无 D3D 依赖：显示层 SDR 屏区域直接消费；决策层的 `Screen.rect_union_local`
/// 用 `rects_in_frame(list, (0, 0))`（屏幕原点），两者是同一函数、同一份几何。
pub fn rects_union_local(list: &[MonitorInfo]) -> Vec<[f32; 4]> {
    rects_in_frame(list, union_origin(list))
}

/// 物理坐标命中显示器（纯函数）：矩形包含判定（左/上闭、右/下开）；不在任何屏内返回 None。
pub fn hit_at_point(list: &[MonitorInfo], x: i32, y: i32) -> Option<&MonitorInfo> {
    list.iter().find(|m| contains(m.rect, x, y))
}

/// D38 落点屏唯一解析（纯函数）：唤醒瞬间光标所在显示器（物理坐标包含判定）。
/// 光标解析失败（`pt = None`，GetCursorPos 失败）或光标不在任何屏内 → 主屏 → 首项；
/// 无显示器 → None。**不读取焦点窗口/前台窗口**（用户裁定：鼠标优先、焦点不作回退）。
pub fn landing_monitor(list: &[MonitorInfo], pt: Option<POINT>) -> Option<&MonitorInfo> {
    pt.and_then(|p| hit_at_point(list, p.x, p.y))
        .or_else(|| list.iter().find(|m| m.is_primary))
        .or_else(|| list.first())
}

/// 光标（或任意点）所在显示器：物理坐标包含判定；不在任何屏内时回退主屏。
pub fn from_point(pt: POINT) -> Option<MonitorInfo> {
    let list = enumerate();
    hit_at_point(&list, pt.x, pt.y)
        .or_else(|| list.iter().find(|m| m.is_primary))
        .or_else(|| list.first())
        .cloned()
}

/// Windows 官方判定（MonitorFromPoint）——与矩形包含判定互为校验（混合 DPI 边界偏差排查用）。
pub fn system_from_point(pt: POINT) -> Option<MonitorInfo> {
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    if hmon.is_invalid() {
        return None;
    }
    query(hmon, 0)
}

impl From<&MonitorInfo> for MonitorLayout {
    fn from(m: &MonitorInfo) -> Self {
        MonitorLayout {
            rect: m.rect,
            work_rect: m.work_rect,
            scale: m.scale,
            is_primary: m.is_primary,
        }
    }
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

unsafe extern "system" fn enum_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<MonitorInfo>);
    if let Some(info) = query(hmon, list.len()) {
        list.push(info);
    }
    TRUE
}

fn query(hmon: HMONITOR, index: usize) -> Option<MonitorInfo> {
    unsafe {
        let mut mie = MONITORINFOEXW::default();
        mie.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let ptr =
            &mut mie as *mut MONITORINFOEXW as *mut windows::Win32::Graphics::Gdi::MONITORINFO;
        if !GetMonitorInfoW(hmon, ptr).as_bool() {
            return None;
        }
        // 设备名：szDevice 为 32 位宽字符定长数组，截至首个 \0
        let nul = mie
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(mie.szDevice.len());
        let name = String::from_utf16_lossy(&mie.szDevice[..nul]);

        // effective DPI：混合 DPI 场景逐屏独立；失败回退 96
        let mut dpi_x = 0u32;
        let mut dpi_y = 0u32;
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_y > 0
        {
            dpi_y as f64 / 96.0
        } else {
            1.0
        };

        Some(MonitorInfo {
            index,
            hmonitor: hmon,
            name,
            rect: to_rect(mie.monitorInfo.rcMonitor),
            work_rect: to_rect(mie.monitorInfo.rcWork),
            scale,
            // MONITORINFO_F_PRIMARY = 0x1（windows 0.62 中 dwFlags 为裸 u32）
            is_primary: mie.monitorInfo.dwFlags & 0x1 != 0,
            hdr: query_display_hdr(hmon),
        })
    }
}

fn to_rect(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        width: r.right - r.left,
        height: r.bottom - r.top,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_bounds_covers_negative_coords() {
        let m = |index: usize, x: i32, w: i32, h: i32, is_primary: bool| MonitorInfo {
            index,
            hmonitor: HMONITOR::default(),
            name: String::new(),
            rect: Rect {
                x,
                y: 0,
                width: w,
                height: h,
            },
            work_rect: Rect::default(),
            scale: 1.0,
            is_primary,
            hdr: HdrInfo::default(),
        };
        let list = [m(0, -1920, 1920, 1080, false), m(1, 0, 2560, 1440, true)];
        let u = union_bounds(&list).unwrap();
        assert_eq!((u.x, u.y, u.width, u.height), (-1920, 0, 4480, 1440));
    }

    #[test]
    fn work_union_bounds_skips_taskbar_band() {
        // 两屏各带底部 40px 任务栏：工作区并集高度 = 最高屏工作区（1440-40），
        // 而非最高全屏 1440——任务栏区域（y 1400..1440）被排除
        let m = |index: usize, x: i32, w: i32, h: i32, is_primary: bool| MonitorInfo {
            index,
            hmonitor: HMONITOR::default(),
            name: String::new(),
            rect: Rect {
                x,
                y: 0,
                width: w,
                height: h,
            },
            work_rect: Rect {
                x,
                y: 0,
                width: w,
                height: h - 40,
            },
            scale: 1.0,
            is_primary,
            hdr: HdrInfo::default(),
        };
        let list = [m(0, -1920, 1920, 1080, false), m(1, 0, 2560, 1440, true)];
        let u = work_union_bounds(&list).unwrap();
        assert_eq!((u.x, u.y, u.width, u.height), (-1920, 0, 4480, 1400));
    }

    #[test]
    fn point_lookup_handles_negative_screen() {
        let pt = POINT { x: -100, y: 500 };
        let m = |index: usize, x: i32, w: i32, h: i32, is_primary: bool| MonitorInfo {
            index,
            hmonitor: HMONITOR::default(),
            name: String::new(),
            rect: Rect {
                x,
                y: 0,
                width: w,
                height: h,
            },
            work_rect: Rect::default(),
            scale: 1.0,
            is_primary,
            hdr: HdrInfo::default(),
        };
        let list = [m(0, -1920, 1920, 1080, false), m(1, 0, 2560, 1440, true)];
        let hit = list.iter().find(|m| contains(m.rect, pt.x, pt.y)).unwrap();
        assert_eq!(hit.index, 0);
    }

    /// D38：落点屏只按光标位置解析（物理坐标命中显示器；无焦点回退）。
    /// 拓扑按实机双屏：主屏 2880×1800 HDR @(0,0) 编号1；副屏 1920×1080 SDR
    /// @(487,-1080) 编号2（负 y、并集原点在副屏左上角）。
    #[test]
    fn landing_monitor_follows_cursor_only() {
        let m = |name: &str, x: i32, y: i32, w: i32, h: i32, is_primary: bool| MonitorInfo {
            index: 0,
            hmonitor: HMONITOR::default(),
            name: name.into(),
            rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            work_rect: Rect::default(),
            scale: 1.0,
            is_primary,
            hdr: HdrInfo::default(),
        };
        let list = [
            m(r"\\.\DISPLAY1", 0, 0, 2880, 1800, true),
            m(r"\\.\DISPLAY2", 487, -1080, 1920, 1080, false),
        ];
        let pick = |x: i32, y: i32| {
            landing_monitor(&list, Some(POINT { x, y }))
                .map(|m| m.name.clone())
                .unwrap()
        };
        // 光标在主屏（含主屏任意位置，例如窗口所在区之外）
        assert_eq!(pick(1400, 600), r"\\.\DISPLAY1");
        assert_eq!(pick(0, 0), r"\\.\DISPLAY1");
        // 光标在副屏（负坐标物理位置）→ 落点副屏
        assert_eq!(pick(1300, -700), r"\\.\DISPLAY2");
        // 副屏无窗口/桌面区域同样按光标命中副屏（不依赖前台窗口）
        assert_eq!(pick(1000, -50), r"\\.\DISPLAY2");
        // 边界：左上闭、右下开
        assert_eq!(pick(487, -1080), r"\\.\DISPLAY2");
        assert_eq!(pick(2406, -1), r"\\.\DISPLAY2");
        assert_eq!(pick(2407, -1), r"\\.\DISPLAY1", "右边界开 → 不在副屏");
        assert_eq!(pick(486, -1), r"\\.\DISPLAY1", "屏间空隙 → 回退主屏");
        // GetCursorPos 失败（None）→ 明确回退主屏（不是 (0,0) 或首项猜测）
        assert_eq!(
            landing_monitor(&list, None).map(|m| m.name.as_str()).unwrap(),
            r"\\.\DISPLAY1"
        );
        // 主屏不在枚举首项时仍回退主屏
        let swapped = [list[1].clone(), list[0].clone()];
        assert_eq!(
            landing_monitor(&swapped, None).map(|m| m.name.as_str()).unwrap(),
            r"\\.\DISPLAY1"
        );
        // 无显示器 → None（安全，不 panic）
        assert!(landing_monitor(&[], Some(POINT { x: 10, y: 10 })).is_none());
        assert!(landing_monitor(&[], None).is_none());
    }

    /// 问题三 C2：is_hdr 滞回单步——连续 N 次一致才翻转，亚秒级瞬态被吸收。
    #[test]
    fn hdr_hysteresis_absorbs_transient_until_threshold() {
        let seed = HystState {
            confirmed: true,
            streak_val: true,
            streak: IS_HDR_HYSTERESIS,
        };
        // 单次瞬态 false（1 < 3）：确认态保持 true（瞬态被吸收）
        let s1 = hysteresis_next(seed, false, IS_HDR_HYSTERESIS);
        assert!(s1.confirmed, "单次瞬态不得翻转确认态");
        // 第 2 次 false：连击未达阈值，仍 true
        let s2 = hysteresis_next(s1, false, IS_HDR_HYSTERESIS);
        assert!(s2.confirmed, "连击未达阈值不得翻转");
        // 第 3 次 false：达阈值 → 翻转 false（真实持续变化收敛）
        let s3 = hysteresis_next(s2, false, IS_HDR_HYSTERESIS);
        assert!(!s3.confirmed, "连续 N 次一致应翻转确认态");
    }

    /// 问题三 C2：观测中途抖动（回确认态）打断连击、复位计数——flip-flop 不翻转。
    #[test]
    fn hdr_hysteresis_streak_resets_on_flip_flop() {
        let seed = HystState {
            confirmed: false,
            streak_val: false,
            streak: IS_HDR_HYSTERESIS,
        };
        let a = hysteresis_next(seed, true, IS_HDR_HYSTERESIS); // 候选 true 连击=1
        let b = hysteresis_next(a, false, IS_HDR_HYSTERESIS); // 打断→候选 false 连击=1
        assert!(!b.confirmed && b.streak_val == b.confirmed);
        // false 已是确认态，继续 false 不翻转（连击累加但 confirmed==streak_val）
        let c = hysteresis_next(b, false, IS_HDR_HYSTERESIS);
        assert!(!c.confirmed);
    }

    /// 问题三 C1/C2：debounce_hdr 整批快照滞回——首见播种确认态（免冷启动盲区），
    /// sdr_white 每轮跟随最新原始值（不滞回·滑杆近实时），拔除屏淘汰滞回状态。
    #[test]
    fn debounce_hdr_seeds_first_sight_and_tracks_sdr_white() {
        let mon = |name: &str, is_hdr: bool, sdr_white: f32| MonitorInfo {
            index: 0,
            hmonitor: HMONITOR::default(),
            name: name.into(),
            rect: Rect::default(),
            work_rect: Rect::default(),
            scale: 1.0,
            is_primary: true,
            hdr: HdrInfo {
                is_hdr,
                sdr_white_nits: sdr_white,
                ..Default::default()
            },
        };
        let d1 = r"\\.\DISPLAY1";
        let mut hyst = HashMap::new();
        // 首见 HDR=true：立即播种确认态 true（无 4.5s 盲区）
        let r1 = debounce_hdr(vec![mon(d1, true, 172.0)], &mut hyst);
        assert!(r1[0].hdr.is_hdr, "首见应即以观测值为确认态");
        // 单轮瞬态 false：确认态仍 true，但 sdr_white 跟随最新原始值 80
        let r2 = debounce_hdr(vec![mon(d1, false, 80.0)], &mut hyst);
        assert!(r2[0].hdr.is_hdr, "瞬态不得翻转");
        assert_eq!(r2[0].hdr.sdr_white_nits, 80.0, "sdr_white 须近实时跟随");
        // 连续第 2/3 轮 false：第 3 轮达阈值翻转
        let r3 = debounce_hdr(vec![mon(d1, false, 80.0)], &mut hyst);
        assert!(r3[0].hdr.is_hdr, "第 2 次 false 未达阈值");
        let r4 = debounce_hdr(vec![mon(d1, false, 80.0)], &mut hyst);
        assert!(!r4[0].hdr.is_hdr, "连续 N 次 false 应翻转");
        // 拔除屏：滞回状态淘汰（HashMap 不无界增长·热插拔不泄漏）
        let _ = debounce_hdr(vec![], &mut hyst);
        assert!(hyst.is_empty(), "拔除屏应淘汰滞回状态");
    }

    /// R3-B2 几何一致性（H8/D9）：`rects_union_local` 的屏矩形必须与
    /// `core::display::plan` 的 `Screen.rect_union_local` **逐值相同**——屏矩形只有
    /// 一个来源，`plan` 只透传几何、不得二次换算。
    ///
    /// 合成拓扑（含负坐标）：HDR 屏 2560×1440 在上（y<0），SDR 屏 1920×1080 在左（x<0）。
    #[test]
    fn union_local_rects_match_plan_rect_union_local() {
        use crate::core::display::{self, Intent, Screen};

        let mk = |index: usize, name: &str, x: i32, y: i32, w: i32, h: i32, is_hdr: bool| {
            MonitorInfo {
                index,
                hmonitor: HMONITOR::default(),
                name: name.into(),
                rect: Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                },
                work_rect: Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                },
                scale: 1.0,
                is_primary: index == 1,
                hdr: HdrInfo {
                    is_hdr,
                    sdr_white_nits: 240.0,
                    ..Default::default()
                },
            }
        };
        let list = [
            mk(0, r"\\.\DISPLAY2", 0, -1440, 2560, 1440, true),
            mk(1, r"\\.\DISPLAY1", -1920, 0, 1920, 1080, false),
        ];

        // 1) 并集原点（负坐标）＝唯一原点定义
        assert_eq!(union_origin(&list), (-1920, -1440));

        // 2) 并集局部坐标（显示层 SdrRects 口径）：屏矩形减并集原点
        let local = rects_union_local(&list);
        assert_eq!(
            local,
            vec![[1920.0, 0.0, 4480.0, 1440.0], [0.0, 1440.0, 1920.0, 2520.0]],
            "并集局部矩形换算错误"
        );

        // 3) 虚拟桌面坐标（plan 的屏标识口径）：屏幕原点原样保留
        assert_eq!(
            rects_in_frame(&list, (0, 0)),
            vec![[0.0, -1440.0, 2560.0, 0.0], [-1920.0, 0.0, 0.0, 1080.0]],
            "屏幕原点矩形换算错误"
        );

        // 4) 与 plan 完全一致：用同一份换算构造假 Screen 直接调 plan，
        //    plan 必须原样透传（不做二次换算）。
        let screens: Vec<Screen> = list
            .iter()
            .zip(&local)
            .map(|(m, r)| Screen {
                num: m.display_num().max(1) as u32,
                hdr: m.hdr.is_hdr,
                sdr_white_nits: m.hdr.sdr_white_nits,
                rect_union_local: *r,
            })
            .collect();
        let p = display::plan(true, &screens, &Intent::unset());
        assert_eq!(p.screens.len(), local.len());
        for (sp, r) in p.screens.iter().zip(&local) {
            assert_eq!(
                sp.rect_union_local, *r,
                "屏{} 的 rect_union_local 与几何唯一来源不一致",
                sp.num
            );
        }

        // 5) 两种参考原点只差一个并集原点平移（不存在第三套换算）
        let (ox, oy) = union_origin(&list);
        let virt = rects_in_frame(&list, (0, 0));
        for (i, r) in local.iter().enumerate() {
            assert_eq!(
                virt[i],
                [
                    r[0] + ox as f32,
                    r[1] + oy as f32,
                    r[2] + ox as f32,
                    r[3] + oy as f32
                ],
                "屏{i} 两种参考原点不满足平移关系"
            );
        }
    }

    /// D28 单测夹具：紧凑构造一屏（含 HMONITOR 句柄值，模拟同矩形重插新句柄）。
    #[allow(clippy::too_many_arguments)]
    fn topo_mon(
        name: &str,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        scale: f64,
        hdr: bool,
        white: f32,
        hmon: isize,
    ) -> MonitorInfo {
        MonitorInfo {
            index: 0,
            hmonitor: HMONITOR(hmon as *mut core::ffi::c_void),
            name: name.into(),
            rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            work_rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            scale,
            is_primary: false,
            hdr: HdrInfo {
                is_hdr: hdr,
                sdr_white_nits: white,
                ..Default::default()
            },
        }
    }

    fn delta_of(a: &[MonitorInfo], b: &[MonitorInfo]) -> TopologyDelta {
        topology_delta(&topology_records(a), &topology_records(b))
    }

    /// 枚举顺序抖动（无实质变化）不得判成拓扑变化，也不得清捕获缓存。
    #[test]
    fn topology_delta_ignores_enumeration_order() {
        let d1 = topo_mon(r"\\.\DISPLAY1", 0, 0, 2880, 1800, 2.0, true, 240.0, 0x100);
        let d2 = topo_mon(r"\\.\DISPLAY2", 426, -1080, 1920, 1080, 1.0, false, 80.0, 0x200);
        let a = vec![d1.clone(), d2.clone()];
        let b = vec![d2, d1];
        let d = delta_of(&a, &b);
        assert!(!d.any(), "仅枚举顺序变化不得判成变化");
        assert!(!d.invalidates_capture_caches());
    }

    /// D28：接入副屏 → 并集变化 + 屏集合变化 → 捕获缓存必须失效。
    #[test]
    fn topology_delta_adding_monitor_invalidates_capture_caches() {
        let a = [topo_mon(
            r"\\.\DISPLAY1",
            0,
            0,
            2880,
            1800,
            2.0,
            true,
            240.0,
            0x100,
        )];
        let b = [
            a[0].clone(),
            topo_mon(
                r"\\.\DISPLAY2",
                426,
                -1080,
                1920,
                1080,
                1.0,
                false,
                80.0,
                0x200,
            ),
        ];
        let d = delta_of(&a, &b);
        assert!(d.monitors_changed);
        assert!(d.union_changed);
        assert!(d.hdr_changed, "新增屏改变了 HDR 模式集合");
        assert!(d.white_changed, "新增屏改变了白点集合");
        assert!(d.invalidates_capture_caches());
    }

    /// D28：拔掉副屏 → 并集/集合变化 → 捕获缓存失效（旧屏会话不得残留复用）。
    #[test]
    fn topology_delta_removing_monitor_invalidates_capture_caches() {
        let m1 = topo_mon(r"\\.\DISPLAY1", 0, 0, 2880, 1800, 2.0, true, 240.0, 0x100);
        let m2 = topo_mon(r"\\.\DISPLAY2", 426, -1080, 1920, 1080, 1.0, false, 80.0, 0x200);
        let d = delta_of(&[m1.clone(), m2], &[m1]);
        assert!(d.monitors_changed);
        assert!(d.union_changed);
        assert!(d.invalidates_capture_caches());
    }

    /// D28：仅 HDR/SDR 模式翻转 → 快照须刷新（hdr_changed）但捕获来源不变，
    /// 不清捕获缓存（避免每次模式切换都重建 WGC 会话）。
    #[test]
    fn topology_delta_hdr_flip_marks_hdr_without_capture_cache_invalidation() {
        let a = [topo_mon(
            r"\\.\DISPLAY1",
            0,
            0,
            2880,
            1800,
            2.0,
            true,
            240.0,
            0x100,
        )];
        let b = [topo_mon(
            r"\\.\DISPLAY1",
            0,
            0,
            2880,
            1800,
            2.0,
            false,
            240.0,
            0x100,
        )];
        let d = delta_of(&a, &b);
        assert!(d.hdr_changed);
        assert!(!d.monitors_changed);
        assert!(!d.union_changed);
        assert!(!d.white_changed);
        assert!(!d.invalidates_capture_caches());
    }

    /// D28：仅 SDR 白点变化（亮度滑杆/换 HDR 标定）→ white_changed，其余不动。
    #[test]
    fn topology_delta_white_change_only_marks_white() {
        let a = [topo_mon(
            r"\\.\DISPLAY1",
            0,
            0,
            2880,
            1800,
            2.0,
            false,
            80.0,
            0x100,
        )];
        let b = [topo_mon(
            r"\\.\DISPLAY1",
            0,
            0,
            2880,
            1800,
            2.0,
            false,
            240.0,
            0x100,
        )];
        let d = delta_of(&a, &b);
        assert!(d.white_changed);
        assert!(!d.hdr_changed);
        assert!(!d.monitors_changed);
        assert!(!d.union_changed);
        assert!(!d.invalidates_capture_caches());
    }

    /// D28：同矩形重插（句柄换新）必须判成捕获缓存失效——否则旧捕获项
    /// 被复用，必须重启应用才能恢复。
    #[test]
    fn topology_delta_handle_change_same_rect_invalidates_capture_caches() {
        let a = [topo_mon(
            r"\\.\DISPLAY2",
            426,
            -1080,
            1920,
            1080,
            1.0,
            false,
            80.0,
            0x100,
        )];
        let b = [topo_mon(
            r"\\.\DISPLAY2",
            426,
            -1080,
            1920,
            1080,
            1.0,
            false,
            80.0,
            0x200,
        )];
        let d = delta_of(&a, &b);
        assert!(d.monitors_changed, "HMONITOR 变化 = 显示器实例变化");
        assert!(!d.union_changed, "同矩形并集不变");
        assert!(!d.hdr_changed && !d.white_changed);
        assert!(d.invalidates_capture_caches());
    }

    /// D28：同屏分辨率/DPI 变化 → 矩形变、并集变、捕获缓存失效。
    #[test]
    fn topology_delta_resize_changes_union_and_invalidates_capture_caches() {
        let a = [topo_mon(
            r"\\.\DISPLAY1",
            0,
            0,
            2880,
            1800,
            2.0,
            true,
            240.0,
            0x100,
        )];
        let b = [topo_mon(
            r"\\.\DISPLAY1",
            0,
            0,
            3840,
            2160,
            2.0,
            true,
            240.0,
            0x100,
        )];
        let d = delta_of(&a, &b);
        assert!(d.monitors_changed);
        assert!(d.union_changed);
        assert!(d.invalidates_capture_caches());
    }

    /// H3/H8（06 §5.6）：屏幕编号唯一来源 = Windows 显示器编号（设备名
    /// `\\.\DISPLAYn` 的 n），与物理布局阅读序无关；设备名解析失败才回退枚举序号。
    #[test]
    fn display_num_is_windows_device_number_not_layout_order() {
        // 物理布局：DISPLAY1 在主屏右侧，DISPLAY2 在左侧（阅读序与 Windows 编号相反）
        let right = topo_mon(r"\\.\DISPLAY1", 0, 0, 2880, 1800, 2.0, true, 240.0, 0x100);
        let left = topo_mon(
            r"\\.\DISPLAY2",
            -1920,
            0,
            1920,
            1080,
            1.0,
            false,
            80.0,
            0x200,
        );
        assert_eq!(right.display_num(), 1, "主屏 DISPLAY1 → 编号 1");
        assert_eq!(left.display_num(), 2, "左副屏 DISPLAY2 → 编号 2（不按阅读序重排）");
        let mut odd = topo_mon("unknown", 0, 0, 1, 1, 1.0, false, 80.0, 0x300);
        odd.index = 4;
        assert_eq!(odd.display_num(), 5, "非标准设备名回退枚举序号 index+1");
    }
}
