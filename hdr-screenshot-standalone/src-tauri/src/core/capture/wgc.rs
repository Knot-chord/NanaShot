//! WGC (Windows Graphics Capture) 后端（首选）：R16G16B16A16_FLOAT 帧池，
//! 输出即 DWM 合成空间 CCCS = scRGB 线性 FP16——HDR 高光的唯一来源。
//!
//! 移植自 POC capture/wgc.rs（16/16 验收实证），正式化改动：
//! - **授权缓存**：授权通过后跳过查询（POC 实测每帧授权查询 170.5ms 是延迟主因）；
//!   全黑帧时走"先捕后补"——复核授权重试一次（24H2+ 授权竞态对策）
//! - FramePool/会话显式 Close（防显存泄漏，P0-HDR-3 观察项的纪律）
//! - 错误归因日志：混合 GPU/RDP/无授权场景静默降级前必须可观测
//!
//! 24H2+ 已确认：程序化捕获（CreateForMonitor）无授权则帧内容全黑。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use windows::core::{factory, IInspectable, Interface};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
    GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use super::{is_black_frame, CapturePolicy};
use crate::core::sys::monitors::{topology_epoch, MonitorInfo};
use crate::core::types::{CaptureBackend, CaptureError, CapturedFrame};
use crate::core::sys::lock::{
    lock_with_watch, LOCK_NAME_MONITOR_SESSION_CACHE, LOCK_NAME_WINDOW_SESSION_CACHE,
};

/// 授权缓存：授权通过后不再查询；全黑重试时 force 复核（"先捕后补"）。
static AUTH_GRANTED: AtomicBool = AtomicBool::new(false);

/// D48：WGC 会话建流时的光标策略（与用户设置 `capture_cursor` 同步；默认 false
/// 与 Settings 默认一致）。prewarm 在无捕获请求上下文建会话时按此建流——旧实现
/// 恒以 cursor=true 建流，热键（capture_cursor=false）时 capture_fast 发现策略不
/// 一致就丢弃 latest 等「次帧」，静止副屏无新帧 → 150ms 超时 → 降级 DXGI（实测
/// 唤醒 47ms → 255~260ms）。设置变更仍走 capture_fast 的次帧生效切换，语义不变。
static DESIRED_CURSOR: AtomicBool = AtomicBool::new(false);

/// 设置层同步光标策略（启动 setup 与 update_settings 调用）。
pub fn set_cursor_policy(include_cursor: bool) {
    DESIRED_CURSOR.store(include_cursor, Ordering::SeqCst);
}

/// 显示器 key：物理矩形 + HMONITOR 句柄。矩形覆盖分辨率/布局变化；句柄覆盖
/// 「同矩形拔出重插 = 新显示器实例」——只用矩形会让新显示器命中旧 GraphicsCaptureItem/
/// 设备，捕获失败直到重启应用（D28 根因之二）。
type MonitorKey = (i32, i32, i32, i32, isize);
fn monitor_key(m: &MonitorInfo) -> MonitorKey {
    (
        m.rect.x,
        m.rect.y,
        m.rect.width,
        m.rect.height,
        m.hmonitor.0 as isize,
    )
}

/// D3D11 设备缓存（per-monitor）：EnumAdapters1 + EnumOutputs 全量枚举 +
/// D3D11CreateDevice 是每次捕获 50~150ms 级固定开销（窗口模式确认「卡」的
/// 主因之一，用户反馈）；设备在显示器生命周期内稳定，缓存后后续捕获零枚举。
#[derive(Clone)]
struct CachedD3dDevice {
    device: ID3D11Device,
    /// 设备实际所在 DXGI 适配器 LUID (LowPart, HighPart)；显示器输出改挂别的
    /// 显卡（eGPU 插拔/混合 GPU 切换）时即使 HMONITOR/矩形没变也能识别并重建。
    luid: (u32, i32),
}

static DEVICE_CACHE: LazyLock<Mutex<HashMap<MonitorKey, CachedD3dDevice>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// GraphicsCaptureItem 缓存（per-monitor）：CreateForMonitor 创建捕获项
/// 30~150ms（Starward 实测），窗口模式确认卡的另一个主因；捕获项在显示器
/// 生命周期内稳定（画面内容变化不影响 item 本身），分辨率变化自动换 key。
/// item 为非 Send 的 WinRT 对象，手工 Send 后入缓存（仅缓存访问，跨线程
/// 使用均回到调用线程）。
struct SendItem(GraphicsCaptureItem);
unsafe impl Send for SendItem {}
static ITEM_CACHE: LazyLock<Mutex<HashMap<MonitorKey, SendItem>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 窗口捕获**活会话**（per-hwnd 常驻，2026-08-31 深度性能优化）：
/// FramePool + CaptureSession + 最新帧一次建好长期复用，确认时直接读最新帧——
/// 消除每次确认「建池→注册回调→建会话→等首帧→Close」的 100~300ms 固定开销
/// （用户反馈：窗口模式选中后还是很卡）。回调每帧替换最新帧（旧帧即 Close，
/// 任何时刻只占 1 个池缓冲），读取方 take 后回读再 Close。
/// 窗口 resize（帧尺寸 ≠ 建会话时尺寸）或销毁（IsWindow 失败）时重建；
/// 全黑帧时清会话重建重试一次（hwnd 复用为新窗口）。
/// 清理：会话收口（dismiss_session_windows）调 `clear_window_sessions`。
struct WindowLiveSession {
    /// 捕获项（显式持有防提前 drop；池/会话生命周期不保证持项引用）
    #[allow(dead_code)]
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// 建会话时的窗口尺寸（resize 检测基准）
    size: (u32, u32),
    /// 最新帧（FrameArrived 回调写入，读取方 take 后 **移入 `stale` 复用**）；
    /// None=首帧未到
    latest: Mutex<Option<SendFrame>>,
    /// 上一张读到的帧（2026-12-09 回归修复）：**窗口** 与显示器不同——窗口在
    /// 静止/被遮挡时不产生新帧（WGC 只在窗口重新渲染时投递），旧实现取走即 Close，
    /// 于是第二次确认必等满 1s 且拿不到帧 → 回退「唤起快照裁剪」→ 结果里出现
    /// 挡在它前面的窗口（用户反馈「窗口截图会被前边的窗口挡住，老早之前不会」）。
    /// 这里保留最后一张帧（不 Close，占 1 个池缓冲；池因此取 3），没有新帧时
    /// 直接复用——静止窗口零等待、被遮挡窗口也不再退化成屏捕裁剪。
    stale: Mutex<Option<SendFrame>>,
    /// 帧到达通知：回调 notify_all，读取方 wait_timeout（首帧 16~66ms）
    cv: Condvar,
    /// 会话创建时刻：首帧预算锚点（含 hover 预热等待期，见 capture_window_fast）
    created_at: Instant,
    /// 是否曾产出过帧（粘性）：区分「窗口不产 WGC 帧」（false → 超宽限即快速
    /// 失败走回退裁剪）与「帧被上次读取 take 空、窗口本可捕获」（true → 正常等）
    ever_got_frame: AtomicBool,
}

/// Direct3D11CaptureFrame 非 Send（WinRT）：仅在本缓存内转移（回调线程 →
/// 读取线程），手工声明安全（WGC 帧为 free-threaded，POC 实证跨线程可用）。
struct SendFrame(Direct3D11CaptureFrame);
unsafe impl Send for SendFrame {}

/// WinRT 组合对象同样非 Send：缓存项仅跨线程转移所有权，方法调用均回各自线程。
unsafe impl Send for WindowLiveSession {}

static WINDOW_SESSION_CACHE: LazyLock<Mutex<HashMap<isize, Arc<WindowLiveSession>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 显示器捕获**活会话**（per-monitor 常驻，2026-08-31 深度性能优化）：
/// 与窗口活会话（WINDOW_SESSION_CACHE）同构——FramePool + CaptureSession +
/// 最新帧一次建好长期复用，热键唤起时直接读最新帧（~10-30ms），消除每次唤起
/// 「建池→注册回调→建会话→等首帧→Close」的 100~300ms 固定开销（用户反馈：
/// 热键唤起及其卡顿；旧 attempt_with_item 注释「复用得不偿失」被窗口模式
/// WINDOW_SESSION_CACHE 的实证推翻——常驻后唤起是质变）。
/// 与窗口会话的差异：**跨会话常驻，收口不清理**——显示器在进程生命周期内
/// 稳定（拔插/分辨率变化自动换 key 换新缓存项），清掉会让下次唤起重新付建
/// 会话开销；显存代价 = 每屏 2 张 FP16 池帧（4K ≈ 66MB/张；旧 3 张 → 现 2 张，
/// P6 ① 净省 1 张/屏）。陈旧项（已拔屏）在缓存 miss 时顺手清理，防累积。
/// 光标策略动态切换：唤起快照 include_cursor=true、窗口确认回退路径 false——
/// 会话建后按需 SetIsCursorCaptureEnabled（属性可动态改，次帧生效）。
///
/// P1-b 降频预热（2026-12-14）：会话常驻**不等于流常驻**——见 `LiveStream`：
/// 空闲期捕获流（池+会话）整体关掉，只在最近有用过（租约）或每 N ms 一次
/// 间歇刷新时才起流。
struct MonitorLiveSession {
    /// 捕获项（显式持有防提前 drop；池/会话生命周期不保证持项引用）
    item: GraphicsCaptureItem,
    /// 帧池设备（per-monitor 缓存，显示器生命周期内稳定）：起流时复用它建帧池，
    /// 省掉建 D3D11 设备的 50~150ms。
    device: IDirect3DDevice,
    /// 当前捕获流（帧池 + 会话）：**None = 空闲停流**（P1-b）。
    /// 为什么连帧池一起关：实测「Close 会话后在同一帧池上 CreateCaptureSession」
    /// 恒失败（E_UNEXPECTED）——WinRT 的捕获会话没有暂停/恢复，池与会话是一对
    /// 同生共死的资源。重建「池+会话」到首帧实测 17~47ms（见 P1-b 注释）。
    live: Mutex<Option<LiveStream>>,
    /// 建会话时的显示器尺寸（resize 检测基准；分辨率变化会换 key，兜底用）
    size: (u32, u32),
    /// 最新帧（FrameArrived 回调写入，读取方 take 后负责 Close）；None=首帧未到。
    /// **池 2 的唯一常驻帧**：回调持 1 帧时仍余 1 缓冲，桌面刷新节律下最新帧
    /// 持续换新；capture 取走后回读并立即 Close 归还缓冲。旧 `last_frame`
    /// （allow_stale GPU 兜底）已删——它常驻会占掉第 3 个缓冲，而 latest 持续
    /// 换新已覆盖「静止屏免空等」语义（P6 ① 实测：池 1 + 持帧 4s 零新帧，
    /// 释放后立刻恢复 60fps；故 2 是「持 1 帧 + 继续投递」的下限）。
    latest: Mutex<Option<SendFrame>>,
    /// 帧到达通知：回调 notify_all，读取方 wait_timeout（首帧 16~66ms）
    cv: Condvar,
    /// D48：探针/捕获流状态变更通知（见 stream / StreamCtl.probing）。
    stream_cv: Condvar,
    /// D48：抓帧到达时打断正在等待的间歇刷新探针（探针见之立即让出帧）。
    probe_abort: AtomicBool,
    /// 当前光标捕获开关（动态切换基准：与请求策略不一致时 Set + 更新）
    cursor: AtomicBool,
    /// 会话创建时刻：首帧超时取证锚点（问题① 2026-10-24，与 WindowLiveSession 同构）
    created_at: Instant,
    /// 是否曾 FrameArrived 产出过帧（粘性）：区分「会话从未产帧」（prewarm 建会话
    /// 失败/DWM 不推帧）与「帧被上次读取 take 空、本可捕获」——wake 超时归因取证。
    ever_got_frame: AtomicBool,
    /// 捕获流控制（P1-b 降频预热）：空闲停流 / 租约 / 间歇刷新探针的串行化点。
    stream: Mutex<StreamCtl>,
}

/// 一路活着的捕获流（帧池 + 会话）：P1-b 起每屏只在「有用」期间存在。
struct LiveStream {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

unsafe impl Send for MonitorLiveSession {}
// Sync 同步声明（P1-b 起结构体持有 `IDirect3DDevice`）：windows-rs 只给
// GraphicsCaptureItem/FramePool 标了 Send+Sync，IDirect3DDevice 未标；但其底层
// D3D11 设备本身线程安全（D3D11CreateDevice 创建的设备可跨线程使用）、WinRT
// 包装对象为 agile。本缓存只用它 CreateFreeThreaded 建帧池，跨线程共享安全
// ——与上面 Send 同口径的手工声明（FrameArrived 回调要求 Weak<T>: Send）。
unsafe impl Sync for MonitorLiveSession {}

static MONITOR_SESSION_CACHE: LazyLock<Mutex<HashMap<MonitorKey, Arc<MonitorLiveSession>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// ───────────────────────── D28：拓扑代际 → 捕获缓存失效 ─────────────────────────
//
// 显示器会话 / D3D 设备 / GraphicsCaptureItem 三张缓存都按显示器 key 长期保留：
// 物理拔出重插（尤其同矩形重插）后，旧 GraphicsCaptureItem 已随旧显示器实例
// 失效，WGC 捕获失败/全黑直到重启应用。拓扑代际（monitors::topology_epoch）
// 在每次唤醒/轮询发现显示器身份·几何·DPI 变化时 +1；这里在读缓存前比对代际，
// 变化即整体清空并关闭会话。**惰性失效**：清缓存只发生在真正要用捕获的线程。
static SEEN_TOPO_EPOCH: AtomicU64 = AtomicU64::new(0);
static CACHE_EPOCH_LOCK: Mutex<()> = Mutex::new(());

/// 拓扑代际变化时丢弃全部显示器捕获缓存（显示器会话/设备/捕获项）。
/// 代际未变直接返回（常规热路径仅一次原子读）。
fn sync_monitor_cache_epoch() {
    let now = topology_epoch();
    if SEEN_TOPO_EPOCH.load(Ordering::Acquire) == now {
        return;
    }
    // 串行化并发清理：多个捕获线程同时发现代际变化只清一次。
    let _guard = CACHE_EPOCH_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = topology_epoch();
    if SEEN_TOPO_EPOCH.load(Ordering::Acquire) == now {
        return;
    }
    let removed = {
        let mut cache =
            lock_with_watch(&MONITOR_SESSION_CACHE, LOCK_NAME_MONITOR_SESSION_CACHE);
        let n = cache.len();
        for (_, s) in cache.drain() {
            close_monitor_session(&s);
        }
        n
    };
    // 先释放显示器会话锁再锁其余两张（与 get_or_create_monitor_session 的
    // MONITOR→ITEM/DEVICE 锁序一致，避免与并发创建互锁）。
    ITEM_CACHE.lock().unwrap().clear();
    DEVICE_CACHE.lock().unwrap().clear();
    SEEN_TOPO_EPOCH.store(now, Ordering::Release);
    crate::nlog!(
        "[capture][wgc] 显示器拓扑代际变化（epoch {now}）→ 失效捕获缓存：显示器会话 {removed} 个 + 设备 + 捕获项"
    );
}

/// 外接显卡/显示适配器热插拔：不等拓扑代际变化，直接丢弃全部 WGC 缓存。
/// 热插拔后 HMONITOR / 矩形可能不变，但输出所属适配器与 D3D 设备已经换人；
/// 全部按显示器 key 缓存的会话、设备、捕获项与窗口会话都必须重建。
/// 与拓扑代际推进共用 CACHE_EPOCH_LOCK 串行化；捕获/预热线程若正持有旧 Arc，
/// 其起流失败会走各自的失效/重试路径，不会把坏设备写回缓存。
pub fn invalidate_all_capture_caches(reason: &str) {
    let _serial = CACHE_EPOCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let monitors = {
        let mut cache =
            lock_with_watch(&MONITOR_SESSION_CACHE, LOCK_NAME_MONITOR_SESSION_CACHE);
        let n = cache.len();
        for (_, s) in cache.drain() {
            close_monitor_session(&s);
        }
        n
    };
    ITEM_CACHE.lock().unwrap().clear();
    DEVICE_CACHE.lock().unwrap().clear();
    let windows = {
        let mut cache =
            lock_with_watch(&WINDOW_SESSION_CACHE, LOCK_NAME_WINDOW_SESSION_CACHE);
        let n = cache.len();
        for (_, s) in cache.drain() {
            close_window_session(&s);
        }
        n
    };
    crate::nlog!(
        "[capture][wgc] 外接显卡/显示设备变化（{reason}）→ 失效全部捕获缓存：显示器会话 {monitors} 个 + 窗口会话 {windows} 个 + 设备/捕获项"
    );
}

// ───────────────────────── P1-b 降频预热（2026-12-14 用户裁定 B） ─────────────────────────
//
// 实测背景：常驻会话「建好就一直产帧」时，只要桌面内容有变化（光标/动画/滚动），
// WGC 屏捕就按桌面刷新节律逐帧驱动 DWM 合成拷贝——待机 dwm 24.5~29.3%（同机
// 无本进程基线 0.2~1.0%）。静止桌面看似无成本，是因为没有内容变化就没有帧，
// 一旦用户动一下鼠标就回升，故必须让流在空闲期真的停下来。
//
// 策略（降频而非停用）：
// - **租约**：每次 capture_fast 入口续租 last_use；租约内（idle_stop）流保持运行，
//   交互/连拍/滚动连续取帧零额外延迟；
// - **空闲停流**：租约过期即关帧池+关会话（WinRT 无 StopCapture，且实测同一帧池
//   关会话后 CreateCaptureSession 恒失败 → 池与会话同生共死）。空闲期零产帧 →
//   dwm 回到基线（实测待机 29.3% → 0.17~0.34%）；
// - **间歇刷新（N 可配置，默认 3000ms）**：流已停且距上次刷新 ≥ N → 起流取一帧
//   后立即停流。作用是保持会话热态/自检（显示器模式切换、驱动重置能提前发现
//   并在下一次唤醒前重建），代价 = 每 N ms 一次起流窗口（实测 avg 10.3ms /
//   max 12ms，占空比 ≈0.3%，折算 dwm ≈0.1%）。
//
// 唤醒语义不变：capture_fast 起流后等首帧（实测 15~25ms），仍返回**新帧**
// （起流前清残留旧帧，绝不把停流前的旧内容当新帧交付）；只有起流失败才降级 DXGI。
// 代价实测（单屏 2880x1800 HDR，同一 A/B 协议）：cap_ms 17~21 → 33~36（+10~16ms，
// 其中等首帧 6~11ms、建池+建会话 ~5ms），远低于「≤+90ms」上限、也守住了 +30ms 量级。

/// 间歇刷新默认周期 N（ms）：目标「待机 dwm ≤5%」下取 3s——探针窗口实测
/// avg 10.3ms / max 12ms（占空比 ≈0.3%），按满载 24.5~29.3% 折算 ≈0.1% 均摊。
pub(crate) const DEFAULT_PREWARM_REFRESH_MS: u64 = 3000;
/// 空闲停流阈值默认值（ms）：最近一次捕获请求后此时长内不再停流（覆盖连拍
/// 节奏与滚动取帧的空档，避免交互中途停/起流）。
pub(crate) const DEFAULT_IDLE_STOP_MS: u64 = 800;
/// N 的可配区间：下限 500ms（更短等于常驻，违背降频目的）；0 = 显式关闭间歇
/// 刷新（只保留空闲停流，等价「完全停用预热」的实测对照档）。
pub(crate) const MIN_PREWARM_REFRESH_MS: u64 = 500;
pub(crate) const MAX_PREWARM_REFRESH_MS: u64 = 60_000;
/// 空闲停流阈值的可配区间。
pub(crate) const MIN_IDLE_STOP_MS: u64 = 200;
pub(crate) const MAX_IDLE_STOP_MS: u64 = 10_000;
/// 控制器巡检间隔（ms）：空闲时纯内存判定（4 次/s，CPU 可忽略）。
const CONTROLLER_TICK: Duration = Duration::from_millis(250);
/// 间歇刷新等首帧预算（ms）：起流后首帧实测 6~11ms，200ms 留足余量；
/// 超时只记 warn（探针是自检性质，不阻断巡检）。
const PROBE_FRAME_WAIT: Duration = Duration::from_millis(200);
/// 流已在跑时的首帧等待预算（ms，P6 ① 既有值不变）：正常路径 latest 已在位，
/// 实际等待 ≈0。
const FIRST_FRAME_WAIT_MS: u64 = 150;
/// 流刚从空闲态起跑时的首帧预算（ms）：起流首帧实测 6~11ms，300ms 留冗余，仍远低于
/// 旧实现的 1s；只是超时兜底上限，不影响健康路径延迟。
const STREAM_RESTART_WAIT_MS: u64 = 300;

/// 捕获流控制块（per-monitor，锁内串行化「续租/起流/停流」）。
struct StreamCtl {
    /// 捕获流是否在跑（起流后 true，停流后 false）
    started: bool,
    /// D48：间歇刷新探针进行中——抓帧入口据此等探针让出/停流后再续跑，
    /// 避免两条路径抢同一个 latest（见 capture_fast / take_frame_probe）。
    probing: bool,
    /// 最近一次捕获请求时刻（capture_fast 入口续租）
    last_use: Instant,
    /// 最近一次间歇刷新发起时刻
    last_probe: Instant,
    /// 累计起流次数（取证：唤醒重启次数）
    starts: u64,
}

impl StreamCtl {
    fn new(now: Instant) -> Self {
        Self { started: true, probing: false, last_use: now, last_probe: now, starts: 1 }
    }
}

/// 降频预热参数（N = 间歇刷新周期；idle_stop = 空闲停流阈值）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct PrewarmConfig {
    pub refresh: Duration,
    pub idle_stop: Duration,
}

/// 参数钳制（纯函数·单测 prewarm_clamp_*）：refresh=0 保留为「关闭间歇刷新」；
/// 其余钳到 [MIN, MAX]，防止环境变量写成 0.001s（等于常驻）或 10 分钟
/// （唤醒时才发现会话已失效）。
pub(crate) fn clamp_prewarm_ms(refresh_ms: u64, idle_stop_ms: u64) -> (u64, u64) {
    let refresh = if refresh_ms == 0 {
        0
    } else {
        refresh_ms.clamp(MIN_PREWARM_REFRESH_MS, MAX_PREWARM_REFRESH_MS)
    };
    let idle_stop = idle_stop_ms.clamp(MIN_IDLE_STOP_MS, MAX_IDLE_STOP_MS);
    (refresh, idle_stop)
}

/// 读环境变量（缺省/非法 → default）。
fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

/// 生效的降频预热参数（环境变量可配，启动时读一次）：
/// - `NLS_WGC_PREWARM_REFRESH_MS`：间歇刷新周期 N（默认 3000；0 = 关闭间歇刷新）
/// - `NLS_WGC_IDLE_STOP_MS`：空闲停流阈值（默认 800）
pub(crate) fn prewarm_config() -> PrewarmConfig {
    let (refresh, idle_stop) = clamp_prewarm_ms(
        env_u64("NLS_WGC_PREWARM_REFRESH_MS", DEFAULT_PREWARM_REFRESH_MS),
        env_u64("NLS_WGC_IDLE_STOP_MS", DEFAULT_IDLE_STOP_MS),
    );
    PrewarmConfig {
        refresh: Duration::from_millis(refresh),
        idle_stop: Duration::from_millis(idle_stop),
    }
}

/// 单屏捕获流的处置动作（纯函数·单测 stream_action_*）：
/// - 流在跑且租约过期 → `StopIdle`（空闲零负担）；
/// - 流已停且距上次刷新 ≥ N → `Probe`（起流取一帧再停，保持热态/自检）；
/// - 其余 `Hold`（活跃期不动流；空闲期不重复刷新）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamAction {
    StopIdle,
    Probe,
    Hold,
}

pub(crate) fn stream_action(
    started: bool,
    idle_ms: u64,
    since_probe_ms: u64,
    idle_stop_ms: u64,
    refresh_ms: u64,
) -> StreamAction {
    if started {
        if idle_ms >= idle_stop_ms {
            StreamAction::StopIdle
        } else {
            StreamAction::Hold
        }
    } else if refresh_ms > 0 && since_probe_ms >= refresh_ms {
        StreamAction::Probe
    } else {
        StreamAction::Hold
    }
}

/// 一次巡检的统计（调用方聚合成低频日志）。
#[derive(Debug, Default)]
pub(crate) struct PrewarmTick {
    /// 本次停流的屏数
    pub stopped: usize,
    /// 本次发起间歇刷新的屏数
    pub probed: usize,
    /// 每次间歇刷新「起流→取到首帧→停流」耗时（ms）
    pub probe_ms: Vec<u128>,
}

/// WGC 捕获一屏。全黑帧触发一次"复核授权 + 重试"，仍黑则重建会话重试一次。
pub fn capture(
    monitor: &MonitorInfo,
    policy: &CapturePolicy,
) -> Result<CapturedFrame, CaptureError> {
    ensure_access(false)?;
    let frame = capture_fast(monitor, policy)?;
    if !is_black_frame(&frame) {
        return Ok(frame);
    }
    // 先捕后补：全黑大概率是授权竞态/会话瞬态，复核授权重试一次
    crate::nlog!("[capture][wgc] 全黑帧，复核授权重试一次");
    ensure_access(true)?;
    let frame2 = capture_fast(monitor, policy)?;
    if !is_black_frame(&frame2) {
        return Ok(frame2);
    }
    // 复核后仍黑：会话可能已失效（显示器模式切换/驱动重置等）——重建重试一次
    crate::nlog!("[capture][wgc] 复核后仍全黑，重建会话重试一次");
    invalidate_monitor_session(monitor);
    capture_fast(monitor, policy)
}

/// WGC 窗口捕获（窗口模式确认用，2026-08-31）：CreateForWindow 捕获**窗口自身
/// 内容**（DWM 窗口纹理），不受其他窗口遮挡影响（用户需求：叠起来的部分也不能
/// 有遮挡）；帧 = 窗口尺寸（回读/转换/编码全链路比整屏捕获小一个量级——窗口
/// 模式确认"很卡"的根治，用户反馈）。
/// 2026-08-31 深度性能优化：活会话常驻（WINDOW_SESSION_CACHE），确认即读最新帧
/// （~10ms），不再每次建池/建会话/等首帧（100~300ms）。
pub fn capture_window(hwnd: isize, dpi_scale: f64) -> Result<CapturedFrame, CaptureError> {
    ensure_access(false)?;
    // 外接显卡/驱动重置后 default_device 的旧设备可能已 paused：create_window_session
    // 失败时清窗口会话重试一次，让 default_device 的健康检查换到新设备。
    let frame = match capture_window_fast(hwnd, dpi_scale) {
        Ok(f) => f,
        Err(e) => {
            crate::nlog!("[capture][wgc] 窗口捕获快速路径失败 → 清会话重建重试一次");
            invalidate_window_session(hwnd);
            capture_window_fast(hwnd, dpi_scale).map_err(|_| e)?
        }
    };
    if !is_black_frame(&frame) {
        return Ok(frame);
    }
    // 窗口销毁/重建后会话可能失效（旧 hwnd 复用为新窗口）：清会话重建一次
    crate::nlog!("[capture][wgc] 窗口捕获全黑帧，清会话重建重试一次");
    invalidate_window_session(hwnd);
    capture_window_fast(hwnd, dpi_scale)
}

/// 窗口会话首帧宽限（ms）：会话创建（含 hover 预热）后此时长内仍无任何帧到达
/// = 该窗口不产 WGC 帧（浏览器硬件加速/跨适配器等），快速失败走回退裁剪。
/// 可捕获窗口首帧典型 16~66ms，此值（300ms）远超，不会误伤慢首帧窗口。
const WINDOW_FIRST_FRAME_GRACE_MS: u64 = 300;

/// 已有上一帧时的"新鲜度预算"（ms）：窗口在动/重绘时吃到点击瞬间的新帧，静止窗口
/// 不空等（旧实现固定等满 1s = 用户感知的"点完卡一下"）。
const WINDOW_FRESH_WAIT_MS: u64 = 150;

/// 快速路径：取（或懒建）常驻会话 → 等最新帧（首帧 16~66ms；窗口静止/被遮挡时
/// 不产新帧 → 复用上一帧，见 `stale`）→ 回读。
fn capture_window_fast(hwnd: isize, dpi_scale: f64) -> Result<CapturedFrame, CaptureError> {
    let session = get_or_create_window_session(hwnd)?;
    // 已有上一帧 → 只等一小段"新鲜度预算"（窗口在动/重绘时吃到新帧；静止窗口
    // 0 帧到达则不空等，直接复用上一帧——用户感知的"点完卡一下"就是旧实现的 1s 空等）。
    let has_stale = session.stale.lock().unwrap().is_some();
    // ① 尝试取一张**新**帧；拿到就换进 stale（旧 stale Close 归还缓冲）
    let mut got_new = false;
    {
        let mut guard = session.latest.lock().unwrap();
        // 首帧预算锚定**会话创建时刻**（含 hover 预热等待期）：从未产帧且创建至今
        // 已超宽限 → 预算已耗尽，直接走"无帧"分支（有 stale 则复用，没有才失败）。
        let deadline = if has_stale {
            Instant::now() + Duration::from_millis(WINDOW_FRESH_WAIT_MS)
        } else if session.ever_got_frame.load(Ordering::Relaxed) {
            Instant::now() + Duration::from_millis(1000)
        } else {
            session.created_at + Duration::from_millis(WINDOW_FIRST_FRAME_GRACE_MS)
        };
        loop {
            if let Some(f) = guard.take() {
                session.ever_got_frame.store(true, Ordering::Relaxed);
                let mut st = session.stale.lock().unwrap();
                if let Some(old) = st.take() {
                    let _ = old.0.Close();
                }
                *st = Some(f);
                got_new = true;
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (g, _) = session
                .cv
                .wait_timeout(guard, deadline - now)
                .map_err(|_| CaptureError::AllBackendsFailed)?;
            guard = g;
        }
    }
    // ② 读 stale（= 刚取到的新帧，或上一张）：窗口静止/被遮挡时不再退化到屏捕裁剪
    //    （那条路径用的是唤起瞬间的快照，里面还带着挡在它前面的窗口）。
    let frame = session.stale.lock().unwrap().as_ref().map(|f| f.0.clone());
    let Some(frame) = frame else {
        crate::nlog!(
            "[capture][wgc] 窗口会话等待首帧超时（会话龄 {:?}，从未产帧）→ 回退裁剪",
            session.created_at.elapsed()
        );
        return Err(CaptureError::AllBackendsFailed);
    };
    if !got_new {
        crate::nlog!(
            "[capture][wgc] 窗口静止/被遮挡：无新帧，复用上一帧（会话龄 {:?}）",
            session.created_at.elapsed()
        );
    }
    // 窗口 resize 后帧尺寸 ≠ 建会话时尺寸：旧池尺寸过期 → 重建会话重试一次
    let result = read_live_frame(&frame, dpi_scale);
    if let Ok(f) = &result {
        if (f.width, f.height) != session.size {
            crate::nlog!(
                "[capture][wgc] 窗口尺寸变化 {}x{} → {}x{}，重建会话",
                session.size.0, session.size.1, f.width, f.height
            );
            invalidate_window_session(hwnd);
            return capture_window_fast(hwnd, dpi_scale);
        }
    }
    result
}

/// 帧纹理回读（活会话帧：Surface → ID3D11Texture2D → staging 回读）。
fn read_live_frame(
    frame: &Direct3D11CaptureFrame,
    scale: f64,
) -> Result<CapturedFrame, CaptureError> {
    // 抓帧时刻时间戳（步骤2）：WGC 帧 SystemRelativeTime = QPC 基准 100ns tick，
    // ÷10 转 µs（真实抓帧时刻、非回读/处理时刻）；读取失败退回进程单调时钟
    //（同会话基准一致，引擎只用 Δt）。API 签名已核 windows-0.62.2 本地 registry 源码。
    let ts_micros = frame
        .SystemRelativeTime()
        .map(|ts| (ts.Duration / 10).max(0) as u64)
        .unwrap_or_else(|_| super::monotonic_micros());
    let surface = wgc_err(frame.Surface(), "读取帧 Surface")?;
    let access = wgc_err(
        surface.cast::<IDirect3DDxgiInterfaceAccess>(),
        "cast IDirect3DDxgiInterfaceAccess",
    )?;
    let texture = wgc_err(
        unsafe { access.GetInterface::<ID3D11Texture2D>() },
        "GetInterface<ID3D11Texture2D>",
    )?;
    read_texture(&texture, scale, ts_micros)
}

/// hover 预热窗口会话（窗口模式确认「卡」的根治，2026-08-31 第二轮优化）：
/// 建池+建会话+等首帧是每次**首次确认**的 100~300ms 固定开销（不同窗口都要
/// 付一次——用户反馈窗口截屏还是卡）；hover 查询（window_at_point）期间用户
/// 停在窗口上，空闲窗口期正好建会话——点击确认时直接读帧 ~10ms。
/// 失败静默（不阻断查询结果；确认路径会再走 get_or_create_window_session）。
pub fn prewarm_window_session(hwnd: isize) {
    if let Err(e) = get_or_create_window_session(hwnd) {
        crate::nlog!("[capture][wgc] 窗口会话预热失败（确认时再试）: {e:?}");
    }
}

/// 预热显示器捕获会话（2026-08-31 第三轮优化，使用场景角度）：常驻会话池跨
/// 会话保留——本会话交互期（框选/标注/保存）后台建好各屏 WGC 会话，**下次**
/// 热键唤起直接读帧（省首次建池+建会话+等首帧的 30~150ms 固定开销）。
/// 失败静默（唤起路径会再走 get_or_create_monitor_session 懒建，双保险）。
pub fn prewarm_monitor_session(monitor: &MonitorInfo) {
    sync_monitor_cache_epoch();
    if let Err(e) = get_or_create_monitor_session(monitor) {
        crate::nlog!("[capture][wgc] 显示器会话预热失败（唤起时再试）: {e:?}");
    }
}

/// 取（或创建）per-hwnd 窗口活会话：懒创建（首次确认时建池+会话+启动捕获，
/// 后续确认直接读最新帧）。窗口已销毁清理缓存并报错（hwnd 可能被新窗口复用）。
fn get_or_create_window_session(hwnd: isize) -> Result<Arc<WindowLiveSession>, CaptureError> {
    // 窗口已销毁：清缓存（会话/捕获项一并失效）
    let alive =
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(hwnd as *mut _))) };
    if !alive.as_bool() {
        invalidate_window_session(hwnd);
        crate::nlog!("[capture][wgc] 窗口已销毁，清理窗口捕获会话");
        return Err(CaptureError::AllBackendsFailed);
    }
    let mut cache = lock_with_watch(&WINDOW_SESSION_CACHE, LOCK_NAME_WINDOW_SESSION_CACHE);
    if let Some(s) = cache.get(&hwnd) {
        return Ok(s.clone());
    }
    let session = create_window_session(hwnd)?;
    cache.insert(hwnd, session.clone());
    Ok(session)
}

/// 建窗口活会话：interop CreateForWindow → 池（2 帧缓冲）→ 回调（替换最新帧）
/// → 会话 → 启动捕获。回调持会话 Arc，读取方经缓存取回。
fn create_window_session(hwnd: isize) -> Result<Arc<WindowLiveSession>, CaptureError> {
    let interop = wgc_err(
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>(),
        "获取 IGraphicsCaptureItemInterop 工厂",
    )?;
    let item: GraphicsCaptureItem = wgc_err(
        unsafe { interop.CreateForWindow(HWND(hwnd as *mut _)) },
        "CreateForWindow",
    )?;
    let size = wgc_err(item.Size(), "读取窗口捕获项尺寸")?;
    if size.Width <= 0 || size.Height <= 0 {
        crate::nlog!("[capture][wgc] 窗口捕获项尺寸非法: {size:?}");
        return Err(CaptureError::AllBackendsFailed);
    }
    let device = default_device()?;
    // FP16 帧池：**3 帧缓冲**（2026-12-09 起）——回调持最新 1 帧 + `stale` 常驻 1 帧
    // + 1 帧余量供窗口继续投递新帧。池 2 + 常驻 stale 会把缓冲占满，窗口重新渲染时
    // 回调拿不到帧（旧 `last_frame` 被删的正是这个原因；正确的解法是加缓冲而不是丢
    // 掉最后一帧）。
    let pool = wgc_err(
        Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::R16G16B16A16Float,
            3,
            size,
        ),
        "CreateFreeThreaded 帧池",
    )?;
    // 会话先建（结构体字段求值按源码顺序：pool 在 session 前被 move）
    let cap_session = wgc_err(pool.CreateCaptureSession(&item), "CreateCaptureSession")?;
    let session = Arc::new(WindowLiveSession {
        item: item.clone(),
        pool,
        session: cap_session,
        size: (size.Width as u32, size.Height as u32),
        latest: Mutex::new(None),
        stale: Mutex::new(None),
        cv: Condvar::new(),
        created_at: Instant::now(),
        ever_got_frame: AtomicBool::new(false),
    });
    let weak = Arc::downgrade(&session);
    wgc_err(
        session.pool.FrameArrived(
            &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                move |pool_opt, _| {
                    // 池/会话可能已被清理（弱引用失效）：回调立即返回
                    let Some(arc) = weak.upgrade() else {
                        return Ok(());
                    };
                    // 0.62 回调参数为 Ref<Direct3D11CaptureFramePool>：Deref 目标是
                    // Option<T>（Type::Default），需经 .ok() 解到 &T 再取帧
                    let pool = pool_opt.ok().map_err(|e| {
                        crate::nlog!("[capture][wgc] 窗口会话 FrameArrived 池为空: {e:?}");
                        e
                    })?;
                    if let Ok(frame) = pool.TryGetNextFrame() {
                        let mut guard = arc.latest.lock().unwrap();
                        // 旧帧立即 Close（释放池缓冲：任何时刻只占 1 帧）
                        if let Some(old) = guard.take() {
                            let _ = old.0.Close();
                        }
                        *guard = Some(SendFrame(frame));
                        drop(guard);
                        arc.cv.notify_all();
                    }
                    Ok(())
                },
            ),
        ),
        "注册 FrameArrived",
    )?;
    // 去边框必做；窗口成品图不含光标（对齐 ShareX/Win11 默认语义）
    let _ = session.session.SetIsBorderRequired(false);
    let _ = session.session.SetIsCursorCaptureEnabled(false);
    // 启动捕获会话（不调用则帧永不到达）
    wgc_err(session.session.StartCapture(), "StartCapture")?;
    unlock_frame_rate(&session.session, true);
    Ok(session)
}

/// 清理单个窗口的活会话（重建路径：全黑/尺寸变化/窗口销毁）。
fn invalidate_window_session(hwnd: isize) {
    let removed =
        lock_with_watch(&WINDOW_SESSION_CACHE, LOCK_NAME_WINDOW_SESSION_CACHE).remove(&hwnd);
    if let Some(s) = removed {
        close_window_session(&s);
    }
}

/// 关闭活会话全部资源（帧 Close → 会话 Close → 池 Close），防显存泄漏。
fn close_window_session(s: &WindowLiveSession) {
    if let Some(f) = s.latest.lock().unwrap().take() {
        let _ = f.0.Close();
    }
    if let Some(f) = s.stale.lock().unwrap().take() {
        let _ = f.0.Close();
    }
    let _ = s.session.Close();
    let _ = s.pool.Close();
}

/// 清空全部窗口活会话（会话收口时调用：dismiss_session_windows）。
pub fn clear_window_sessions() {
    let mut cache = lock_with_watch(&WINDOW_SESSION_CACHE, LOCK_NAME_WINDOW_SESSION_CACHE);
    for (hwnd, s) in cache.drain() {
        crate::nlog!("[capture][wgc] 会话收口，清理窗口捕获会话 (hwnd=0x{hwnd:X})");
        close_window_session(&s);
    }
}

/// 请求程序化捕获授权（24H2 起 CreateForMonitor 无授权则全黑）。
/// 首次调用弹系统授权对话框（需用户确认），结果由系统持久化；已授权时快速返回。
fn ensure_access(force: bool) -> Result<(), CaptureError> {
    if !force && AUTH_GRANTED.load(Ordering::Acquire) {
        return Ok(());
    }
    let op = wgc_err(
        GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Programmatic),
        "RequestAccessAsync 调用",
    )?;
    let done = Arc::new(AtomicBool::new(false));
    let done_cb = done.clone();
    wgc_err(
        op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(
            move |_, _| {
                done_cb.store(true, Ordering::SeqCst);
                Ok(())
            },
        )),
        "注册授权完成回调",
    )?;
    // 阻塞等待授权流程（含用户交互），上限 120 秒
    let deadline = Instant::now() + Duration::from_secs(120);
    while !done.load(Ordering::SeqCst) {
        if Instant::now() > deadline {
            crate::nlog!("[capture][wgc] 等待授权超时（120 秒）");
            return Err(CaptureError::AllBackendsFailed);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    wgc_err(op.GetResults(), "程序化捕获授权（被拒绝或失败）")?;
    AUTH_GRANTED.store(true, Ordering::Release);
    Ok(())
}

/// 取（或创建）per-monitor 捕获项缓存：创建 30~150ms（Starward 实测），
/// 是窗口模式确认卡的另一个主因；缓存命中后仅保留一次 Size 校验开销。
fn get_or_create_item(monitor: &MonitorInfo) -> Result<GraphicsCaptureItem, CaptureError> {
    let key = monitor_key(monitor);
    let mut cache = ITEM_CACHE.lock().unwrap();
    if let Some(item) = cache.get(&key) {
        return Ok(item.0.clone());
    }
    // interop 为 HMONITOR 创建捕获项
    let interop = wgc_err(
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>(),
        "获取 IGraphicsCaptureItemInterop 工厂",
    )?;
    let item: GraphicsCaptureItem = wgc_err(
        unsafe { interop.CreateForMonitor(monitor.hmonitor) },
        "CreateForMonitor",
    )?;
    cache.insert(key, SendItem(item.clone()));
    Ok(item)
}

/// 快速路径：取（或懒建）per-monitor 常驻会话 → 等最新帧（≤1s，首帧 16~66ms）
/// → 回读。显示器分辨率变化走 key 换新缓存项；同 key 内尺寸变化（异常）重建。
fn capture_fast(
    monitor: &MonitorInfo,
    policy: &CapturePolicy,
) -> Result<CapturedFrame, CaptureError> {
    capture_fast_impl(monitor, policy, true)
}

fn capture_fast_impl(
    monitor: &MonitorInfo,
    policy: &CapturePolicy,
    allow_retry: bool,
) -> Result<CapturedFrame, CaptureError> {
    let d48_t0 = Instant::now();
    // D28：拓扑变化（热插拔/换位/DPI 变化）先丢弃旧显示器实例的捕获缓存。
    sync_monitor_cache_epoch();
    let session = match get_or_create_monitor_session(monitor) {
        Ok(s) => s,
        Err(e) => {
            if allow_retry {
                // 缓存设备可能已被显卡驱动暂停/移除（WGC CreateFreeThreaded 报
                // DXGI_ERROR_DEVICE_REMOVED / 设备实例暂停）：清缓存用新设备重试，
                // 不要首次唤起就掉到 DXGI（外接显卡下 DXGI 可能黑屏）。
                invalidate_monitor_session(monitor);
                crate::nlog!(
                    "[capture][wgc] 建显示器会话/起流失败 → 已失效旧设备，120ms 后重建 WGC 重试一次"
                );
                std::thread::sleep(Duration::from_millis(120));
                return capture_fast_impl(monitor, policy, false);
            }
            return Err(e);
        }
    };
    // 光标策略动态切换（唤起快照 true / 窗口确认回退 false）：属性可动态改，
    // 次帧生效；失败不致命（旧系统不支持时静默，与建会话路径同口径）
    let d48_cursor_changed = session
        .cursor
        .swap(policy.include_cursor, Ordering::SeqCst)
        != policy.include_cursor;
    if d48_cursor_changed {
        // 会话存在（流在跑）时立即下发，次帧生效；空闲期（None）只存标志，
        // 下次起流时由 new_capture_session 按标志建会话。
        if let Some(live) = session.live.lock().unwrap().as_ref() {
            let _ = live.session.SetIsCursorCaptureEnabled(policy.include_cursor);
        }
        // 「次帧生效」→ 丢弃当前 latest（可能是策略生效前的旧帧，光标态与目标不符），
        // 强制下面等一帧新鲜的；否则 take 到旧帧 → 光标隐藏/显示失效（隐藏依旧 leaking）。
        if let Some(old) = session.latest.lock().unwrap().take() {
            let _ = old.0.Close();
        }
    }
    if crate::d48_log_on() {
        let (started, probing, starts) = {
            let ctl = session.stream.lock().unwrap();
            (ctl.started, ctl.probing, ctl.starts)
        };
        crate::nlog!(
            "[d48][cap] {}x{} 入口 cursor={} 光标策略变更={}（=true 会丢弃 latest 等新帧） {}ms started={} probing={} starts={} 会话龄={:?} latest={}",
            monitor.rect.width,
            monitor.rect.height,
            monitor.name,
            d48_cursor_changed,
            d48_t0.elapsed().as_millis(),
            started,
            probing,
            starts,
            session.created_at.elapsed(),
            session.latest.lock().unwrap().is_some()
        );
    }
    // 续租 + 必要时起流（P1-b 降频预热）：空闲期捕获流是**停的**（dwm 零负担），
    // 唤醒/连拍/滚动取帧的第一次抓帧在这里起流并续租。起流后首帧实测 6~11ms
    // （与建会话首帧同量级），故空流转跑时预算放宽到 STREAM_RESTART_WAIT_MS——
    // 这只是「帧不来」的兜底上限，健康路径上首帧到了就立刻返回，不产生延迟。
    let (restarted, wait) = {
        let mut ctl = session.stream.lock().unwrap();
        // D48：唤醒撞上「间歇刷新探针」窗口时先让探针让出：置 abort + 唤醒其取帧
        // 等待，等它结束（停流或保留未取走的帧）再继续。旧实现两条路径争同一个
        // latest：探针抢走唯一一帧后，抓帧在静止屏上等满 150ms → 降级 DXGI。
        if ctl.probing {
            let abort_t = Instant::now();
            session.probe_abort.store(true, Ordering::SeqCst);
            session.cv.notify_all();
            while ctl.probing && abort_t.elapsed() < Duration::from_millis(600) {
                let (g, _) = session
                    .stream_cv
                    .wait_timeout(ctl, Duration::from_millis(10))
                    .unwrap_or_else(|e| e.into_inner());
                ctl = g;
            }
        }
        ctl.last_use = Instant::now();
        if ctl.started {
            (false, Duration::from_millis(FIRST_FRAME_WAIT_MS))
        } else {
            if !start_stream(&session, false) {
                // 会话可能已失效（显示器模式切换/驱动重置/会话被系统回收）：清缓存
                // 立即换新设备重试一次（不静默交付旧帧或黑帧，也不让首次唤起直接掉 DXGI）。
                drop(ctl);
                crate::nlog!(
                    "[capture][wgc] 空闲会话起流失败 → 清理会话/设备缓存{}",
                    if allow_retry { "，120ms 后重建 WGC 重试一次" } else { "（重试仍失败，本次降级 DXGI）" }
                );
                invalidate_monitor_session(monitor);
                if allow_retry {
                    std::thread::sleep(Duration::from_millis(120));
                    return capture_fast_impl(monitor, policy, false);
                }
                return Err(CaptureError::AllBackendsFailed);
            }
            ctl.started = true;
            ctl.starts = ctl.starts.saturating_add(1);
            (true, Duration::from_millis(STREAM_RESTART_WAIT_MS))
        }
    };
    // 等帧：池 2 下 latest 常驻 1 帧、另 1 缓冲供回调持续投递；流在跑时 latest
    // 通常已在位（取走即回读，读后立即 Close 归还缓冲）。首帧未到（刚建会话 /
    // 刚起流 / 刚切换光标态被丢弃）时等到预算上限，超时直接交调用方降级 DXGI
    // ——不再有 last_frame 兜底帧（P6 ①）。
    // allow_stale（连拍静止屏）走同一路径：latest 本来就在持续换新，静止屏
    // 也不需要第二张缓存帧；语义由「latest 常驻」覆盖，不再单独空等。
    let t_wait = Instant::now();
    let Some(frame) = session.take_frame(wait) else {
        crate::nlog!(
            "[capture][wgc] 首帧 {}ms 未到（流重启={restarted}）→ 降级 DXGI（池 2 / 无 last_frame 兜底）",
            wait.as_millis()
        );
        return Err(CaptureError::AllBackendsFailed);
    };
    if crate::d48_log_on() {
        crate::nlog!(
            "[d48][cap] {}x{} 等帧 {:.2}ms restarted={} 起流后至取帧总 {:.2}ms",
            monitor.rect.width,
            monitor.rect.height,
            t_wait.elapsed().as_secs_f64() * 1000.0,
            restarted,
            d48_t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    session.ever_got_frame.store(true, Ordering::Relaxed);
    // 唤醒首帧取证（P1-b）：只在「空流转跑」这条路径打 info——每次唤醒/连拍起始
    // 一条，交互内高频取帧不打（不刷屏）。本行即「唤起首帧延迟」的实测口径。
    if restarted {
        let starts = session.stream.lock().unwrap().starts;
        crate::nlog!(
            "[capture][wgc] 空流转跑后首帧 {}ms（起流累计 {starts} 次）",
            t_wait.elapsed().as_millis()
        );
    }
    let t_read = Instant::now();
    let result = read_live_frame(&frame.0, monitor.scale);
    if crate::d48_log_on() {
        crate::nlog!(
            "[d48][cap] {}x{} 回读 stagin+mapped {:.2}ms（capture_fast 总 {:.2}ms）",
            monitor.rect.width,
            monitor.rect.height,
            t_read.elapsed().as_secs_f64() * 1000.0,
            d48_t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    // 帧尺寸 ≠ 建会话时尺寸（异常，正常会走 key 变化）：重建会话重试一次
    if let Ok(f) = &result {
        if (f.width, f.height) != session.size {
            crate::nlog!(
                "[capture][wgc] 显示器尺寸变化 {}x{} → {}x{}，重建会话",
                session.size.0, session.size.1, f.width, f.height
            );
            invalidate_monitor_session(monitor);
            let _ = frame.0.Close();
            return capture_fast(monitor, policy);
        }
    }
    // 回读完成立即 Close：归还池 2 的那 1 个缓冲，latest 才能继续换新
    // （持有不放 = 池 2 只剩 1 缓冲给回调，latest 一满就停摆——P6 ① 探针实测）。
    let _ = frame.0.Close();
    result
}

/// 取（或创建）per-monitor 活会话：懒创建（首次捕获建池+会话+启动，后续捕获
/// 直接读最新帧）。缓存 miss（新显示器/分辨率变化）时顺手清理陈旧项（已不在
/// 当前枚举列表的 key——拔插/断连残留，防显存累积；miss 低频，枚举成本可忽略）。
fn get_or_create_monitor_session(
    monitor: &MonitorInfo,
) -> Result<Arc<MonitorLiveSession>, CaptureError> {
    let key = monitor_key(monitor);
    let mut cache = lock_with_watch(&MONITOR_SESSION_CACHE, LOCK_NAME_MONITOR_SESSION_CACHE);
    if let Some(s) = cache.get(&key) {
        return Ok(s.clone());
    }
    // 缓存 miss：清理不在当前枚举列表的陈旧项（显示器已拔/已断连）
    let mons = crate::core::sys::monitors::enumerate();
    let current_keys: Vec<MonitorKey> = mons.iter().map(monitor_key).collect();
    cache.retain(|k, s| {
        if !current_keys.contains(k) {
            crate::nlog!("[capture][wgc] 清理陈旧显示器会话 (key={k:?})");
            close_monitor_session(s);
            false
        } else {
            true
        }
    });
    let session = create_monitor_session(monitor)?;
    cache.insert(key, session.clone());
    Ok(session)
}

/// 建显示器活会话：item（缓存）+ device（缓存）→ 结构体 → 起流（池+会话+回调）。
/// 回调持会话 Arc，读取方经缓存取回（同窗口会话模式）。
fn create_monitor_session(
    monitor: &MonitorInfo,
) -> Result<Arc<MonitorLiveSession>, CaptureError> {
    let item = get_or_create_item(monitor)?;
    let device = create_direct3d_device(monitor)?;
    let size = wgc_err(item.Size(), "读取捕获项尺寸")?;
    if size.Width <= 0 || size.Height <= 0 {
        crate::nlog!("[capture][wgc] 显示器捕获项尺寸非法: {size:?}");
        return Err(CaptureError::AllBackendsFailed);
    }
    let now = Instant::now();
    // D48：按当前用户光标策略建流（镜像真实 WGC 态，见下方注释）；不再恒 true。
    let cursor = DESIRED_CURSOR.load(Ordering::SeqCst);
    let session = Arc::new(MonitorLiveSession {
        item: item.clone(),
        device,
        live: Mutex::new(None),
        size: (size.Width as u32, size.Height as u32),
        latest: Mutex::new(None),
        cv: Condvar::new(),
        // ★ 初值镜像建会话时的真实 WGC 光标态（start_stream 按此建流并下发
        // SetIsCursorCaptureEnabled）——capture_fast 仅在 swap()!=policy 时才下发 Set；
        // 标志与真实态不一致 → 首次「关光标」下发被跳过（鼠标隐藏失效根因）。
        cursor: AtomicBool::new(cursor),
        stream_cv: Condvar::new(),
        probe_abort: AtomicBool::new(false),
        created_at: now,
        ever_got_frame: AtomicBool::new(false),
        // 建会话即起流：租约从建会话时刻起算，idle_stop 后由预热控制器停流（P1-b）。
        // 先跑一小段是刻意的——启动预热顺带验证捕获链路（授权/驱动/显示器）。
        stream: Mutex::new(StreamCtl::new(now)),
    });
    // 起流：首建走 log_ok=true，把帧率解锁结果打一次（与旧行为同口径）；
    // 后续「起流」全部静默（避免每 N ms 刷屏）。
    if !start_stream(&session, true) {
        // 首建失败不能把坏设备留在 DEVICE_CACHE（否则后续每次都会命中同一 paused
        // 设备、永久失败）；只清 item/device，调用方会负责重新创建会话。
        let key = monitor_key(monitor);
        ITEM_CACHE.lock().unwrap().remove(&key);
        DEVICE_CACHE.lock().unwrap().remove(&key);
        crate::nlog!("[capture][wgc] 显示器会话首建起流失败 → 丢弃捕获项/设备缓存");
        return Err(CaptureError::AllBackendsFailed);
    }
    Ok(session)
}

/// 起流（P1-b）：先清残留旧帧（停流前 / 光标态切换遗留），再重建「帧池+会话」
/// 并 StartCapture。顺序很重要——起流后到达的第一帧才是「这一刻的新内容」，
/// 旧帧绝不能被当新帧交付（唤醒画面必须反映按下热键的瞬间）。
/// 返回 false = 会话已失效（调用方降级/重建）。
fn start_stream(s: &Arc<MonitorLiveSession>, log_ok: bool) -> bool {
    if let Some(old) = s.latest.lock().unwrap().take() {
        let _ = old.0.Close();
    }
    let cursor = s.cursor.load(Ordering::SeqCst);
    match create_live_stream(s, cursor, log_ok) {
        Ok(live) => {
            *s.live.lock().unwrap() = Some(live);
            true
        }
        Err(_) => false,
    }
}

/// 建一路活捕获流：FP16 帧池（2 缓冲）→ FrameArrived 回调 → 捕获会话 →
/// StartCapture → 帧率解锁。应用内实测「建池+建会话+首帧」≈15~25ms（P1-b 唤醒代价；
/// 独立探针含冷设备/冷驱动时 17~47ms）。
fn create_live_stream(
    s: &Arc<MonitorLiveSession>,
    cursor: bool,
    log_ok: bool,
) -> Result<LiveStream, CaptureError> {
    // FP16 帧池（HDR 显示器输出 scRGB 线性）。**2 帧缓冲**（P6 ①，原 3）：
    // latest 常驻 1 + 回调投递余量 1。实测（examples 探针）池 1 + 持帧 4s 零新帧，
    // 释放后立刻恢复 60fps——持有 1 帧时继续投递的下限就是 2；旧 last_frame
    // 兜底帧因此删除（省 1 帧池缓冲/屏，4K ≈ 66MB）。
    let pool = wgc_err(
        Direct3D11CaptureFramePool::CreateFreeThreaded(
            &s.device,
            DirectXPixelFormat::R16G16B16A16Float,
            2,
            windows::Graphics::SizeInt32 {
                Width: s.size.0 as i32,
                Height: s.size.1 as i32,
            },
        ),
        "CreateFreeThreaded 帧池",
    )?;
    // 回调随池注册；池关即失效（弱引用 upgrade 失败时立即返回）。
    let weak = Arc::downgrade(s);
    wgc_err(
        pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            IInspectable,
        >::new(move |pool_opt, _| {
            // 池/会话可能已被清理（弱引用失效）：回调立即返回
            let Some(arc) = weak.upgrade() else {
                return Ok(());
            };
            let pool = pool_opt.ok().map_err(|e| {
                crate::nlog!("[capture][wgc] 显示器会话 FrameArrived 池为空: {e:?}");
                e
            })?;
            if let Ok(frame) = pool.TryGetNextFrame() {
                // 首帧到达取证（问题① 2026-10-24）：建会话后首帧时刻——会话年龄
                // 揭示 wake 仍超时是「首帧迟迟不到」还是「帧早到已被 take」。
                if !arc.ever_got_frame.swap(true, Ordering::SeqCst) {
                    crate::nlog!(
                        "[capture][wgc] 显示器会话首帧到达（会话年龄 {:?}）",
                        arc.created_at.elapsed()
                    );
                }
                let mut guard = arc.latest.lock().unwrap();
                // 旧帧立即 Close（释放池缓冲：任何时刻只占 1 帧）
                if let Some(old) = guard.take() {
                    let _ = old.0.Close();
                }
                *guard = Some(SendFrame(frame));
                drop(guard);
                arc.cv.notify_all();
            }
            Ok(())
        })),
        "注册 FrameArrived",
    )?;
    let session = new_capture_session(&pool, &s.item, cursor, log_ok)?;
    Ok(LiveStream { pool, session })
}

impl MonitorLiveSession {
    /// 停流（P1-b）：关会话 + 关帧池（WinRT 无 StopCapture，且池不能二次建会话）
    /// ——空闲期零产帧 → DWM 不再被屏捕驱动（实测：满载 32% → 基线 2~3%）。
    /// 失败只记 debug：资源可能已被系统回收，下次起流重建兜底。
    fn stop_stream(&self) {
        let taken = self.live.lock().unwrap().take();
        if let Some(live) = taken {
            if let Err(e) = live.session.Close() {
                crate::nlog_debug!("[capture][wgc] 停流失败（Close 会话）: {e:?}");
            }
            let _ = live.pool.Close();
        }
        // 残留帧一并归还池缓冲（空闲期不持帧）
        if let Some(f) = self.latest.lock().unwrap().take() {
            let _ = f.0.Close();
        }
    }

    /// 等一张最新帧（至多 wait）：latest 在位即取；否则等 FrameArrived 通知。
    fn take_frame(&self, wait: Duration) -> Option<SendFrame> {
        let mut guard = self.latest.lock().unwrap();
        let deadline = Instant::now() + wait;
        loop {
            if let Some(f) = guard.take() {
                return Some(f);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (g, _) = self.cv.wait_timeout(guard, deadline - now).ok()?;
            guard = g;
        }
    }

    /// D48：间歇刷新探针专用取帧——可被唤醒抓帧打断（`probe_abort`）：打断时
    /// **不拿帧**（`latest` 留给抓帧路径），由预热控制器在收尾时决定保留流或停流。
    /// 每 2ms 醒一次检查 abort，打断响应 ≤ 一个系统 tick。
    fn take_frame_probe(&self, wait: Duration) -> Option<SendFrame> {
        let mut guard = self.latest.lock().unwrap();
        let deadline = Instant::now() + wait;
        loop {
            if self.probe_abort.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(f) = guard.take() {
                return Some(f);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let step = (deadline - now).min(Duration::from_millis(2));
            let (g, _) = self.cv.wait_timeout(guard, step).ok()?;
            guard = g;
        }
    }
}

/// 预热控制器单次巡检（P1-b）：逐屏按 `stream_action` 裁决——
/// 空闲停流 / 到期探针（起流→取一帧→停流）/ 不动。
/// 探针的帧**取走即弃**（停流时统一清掉 latest）：停流期间留着的旧帧若被唤醒
/// 路径当新帧交付就是错画面，所以 latest 只在流运行时才有值。
pub(crate) fn prewarm_tick(cfg: &PrewarmConfig) -> PrewarmTick {
    let mut tick = PrewarmTick::default();
    // 先克隆会话列表（Arc）：巡检期间不持缓存锁，避免与捕获/重建路径互锁。
    let sessions: Vec<Arc<MonitorLiveSession>> = {
        let cache = lock_with_watch(&MONITOR_SESSION_CACHE, LOCK_NAME_MONITOR_SESSION_CACHE);
        cache.values().cloned().collect()
    };
    for s in sessions {
        let mut dead_session = false;
        let action = {
            let mut ctl = s.stream.lock().unwrap();
            let act = stream_action(
                ctl.started,
                ctl.last_use.elapsed().as_millis() as u64,
                ctl.last_probe.elapsed().as_millis() as u64,
                cfg.idle_stop.as_millis() as u64,
                cfg.refresh.as_millis() as u64,
            );
            match act {
                StreamAction::StopIdle => {
                    s.stop_stream();
                    ctl.started = false;
                    ctl.probing = false;
                    s.probe_abort.store(false, Ordering::SeqCst);
                    tick.stopped += 1;
                    act
                }
                StreamAction::Probe => {
                    ctl.last_probe = Instant::now();
                    if start_stream(&s, false) {
                        ctl.started = true;
                        ctl.probing = true;
                        s.probe_abort.store(false, Ordering::SeqCst);
                        ctl.starts = ctl.starts.saturating_add(1);
                        act
                    } else {
                        // 起流失败：设备可能已 paused/removed；立即失效缓存并在本次
                        // 循环末尾清掉，避免每 3s 对同一坏设备重复 CreateFreeThreaded。
                        dead_session = true;
                        StreamAction::Hold
                    }
                }
                StreamAction::Hold => act,
            }
        };
        if dead_session {
            evict_monitor_session_arc(&s);
            tick.stopped += 1;
        }
        // 锁外等帧：探针窗口只保一帧就收，占空比 ≈(10ms)/N。探针帧取走即弃
        // （不留 latest：停流期间的旧帧绝不能被唤醒路径当新帧交付）。
        if action == StreamAction::Probe {
            if crate::d48_log_on() {
                crate::nlog!(
                    "[d48][probe] 开始 屏 {}x{}（起流完成，等首帧/取帧期间若唤醒撞上将与捕获竞争同一帧）",
                    s.size.0,
                    s.size.1
                );
            }
            let t = Instant::now();
            // D48：探针取帧可被唤醒抓帧打断（probe_abort）：打断时不拿帧。
            let frame = s.take_frame_probe(PROBE_FRAME_WAIT);
            // D48：被唤醒抓帧打断（让出帧）不算「取帧超时」，不刷 warn。
            let aborted = s.probe_abort.load(Ordering::SeqCst);
            let got = frame.is_some();
            if let Some(f) = frame {
                let _ = f.0.Close();
            }
            tick.probed += 1;
            tick.probe_ms.push(t.elapsed().as_millis());
            if !got && !aborted {
                crate::nlog_warn!(
                    "[prewarm][wgc] 间歇刷新取帧超时（{}ms，起流后无帧）——唤醒时将重新起流",
                    PROBE_FRAME_WAIT.as_millis()
                );
            }
            // D48：探针结束处置——
            //  · 无捕获到来：照旧停流（空闲零帧）；
            //  · 捕获在探针期间到达且探针**未拿走帧**（被 abort 让出）：保留流，
            //    抓帧线程立即拿到 latest，零重启；
            //  · 捕获到达但探针已拿走那帧：停流并通知，抓帧线程醒来重新起流取新帧
            //    （不再让静止屏干等 150ms 后降级 DXGI）。
            let mut ctl = s.stream.lock().unwrap();
            let renewed = ctl.last_use >= t;
            ctl.probing = false;
            s.probe_abort.store(false, Ordering::SeqCst);
            if crate::d48_log_on() {
                crate::nlog!(
                    "[d48][probe] 结束 屏 {}x{} got={} 取帧耗时 {:.2}ms 期间有捕获续租={}（保留流={}）",
                    s.size.0,
                    s.size.1,
                    got,
                    t.elapsed().as_secs_f64() * 1000.0,
                    renewed,
                    renewed && !got
                );
            }
            let keep_stream = renewed && !got;
            if ctl.started && !keep_stream {
                s.stop_stream();
                ctl.started = false;
            }
            drop(ctl);
            s.stream_cv.notify_all();
        }
    }
    tick
}

/// 降频预热控制器（P1-b）：阻塞循环，由 lib.rs 的 prewarm 线程常驻承载。
/// 每 `CONTROLLER_TICK` 巡检一次（空闲时纯内存判定，CPU 可忽略）。日志低频：
/// 启动一行参数，此后每 60s 一行聚合（刷新次数 + avg/max 耗时 + 停流屏次），
/// 异常（探针取帧超时）逐条 warn——不刷屏。
pub fn run_prewarm_controller() {
    let cfg = prewarm_config();
    crate::nlog!(
        "[prewarm][wgc] 降频预热控制器启动：间歇刷新 N={}ms，空闲停流阈值={}ms（N=0 = 关闭间歇刷新，仅空闲停流）",
        cfg.refresh.as_millis(),
        cfg.idle_stop.as_millis()
    );
    let mut total: u64 = 0;
    let mut window_n: u64 = 0;
    let mut window_sum: u128 = 0;
    let mut window_max: u128 = 0;
    let mut window_stops: u64 = 0;
    let mut last_log = Instant::now();
    loop {
        std::thread::sleep(CONTROLLER_TICK);
        let tick = prewarm_tick(&cfg);
        total += tick.probed as u64;
        window_n += tick.probed as u64;
        window_stops += tick.stopped as u64;
        for ms in tick.probe_ms {
            window_sum += ms;
            window_max = window_max.max(ms);
        }
        if last_log.elapsed() >= Duration::from_secs(60) {
            if window_n > 0 || window_stops > 0 {
                let avg = if window_n > 0 {
                    window_sum as f64 / window_n as f64
                } else {
                    0.0
                };
                crate::nlog!(
                    "[prewarm][wgc] 降频预热：近 60s 间歇刷新 {window_n} 次（avg {:.1}ms / max {}ms），空闲停流 {window_stops} 屏次，累计刷新 {total} 次",
                    avg,
                    window_max
                );
            }
            window_n = 0;
            window_sum = 0;
            window_max = 0;
            window_stops = 0;
            last_log = Instant::now();
        }
    }
}

/// 清理单个显示器的活会话（重建路径：复核授权后仍全黑/尺寸变化）。
fn invalidate_monitor_session(monitor: &MonitorInfo) {
    let key = monitor_key(monitor);
    let removed =
        lock_with_watch(&MONITOR_SESSION_CACHE, LOCK_NAME_MONITOR_SESSION_CACHE).remove(&key);
    if let Some(s) = removed {
        close_monitor_session(&s);
    }
    // 重建必须彻底：旧显示器实例的 GraphicsCaptureItem / D3D 设备同样失效
    // （只删会话会命中旧 item/device 再次失败——D28 同矩形重插场景）。
    ITEM_CACHE.lock().unwrap().remove(&key);
    DEVICE_CACHE.lock().unwrap().remove(&key);
}

/// 预热路径按 Arc 失效会话（没有 MonitorInfo 回调）：按指针相等从缓存摘除，
/// 同时丢弃对应 item/device，防止坏设备留在 DEVICE_CACHE 被下次重建复用。
fn evict_monitor_session_arc(s: &Arc<MonitorLiveSession>) {
    let keys: Vec<MonitorKey> = {
        let mut cache =
            lock_with_watch(&MONITOR_SESSION_CACHE, LOCK_NAME_MONITOR_SESSION_CACHE);
        let mut hit = Vec::new();
        cache.retain(|k, v| {
            let same = Arc::ptr_eq(v, s);
            if same {
                hit.push(*k);
            }
            !same
        });
        hit
    };
    if keys.is_empty() {
        return;
    }
    close_monitor_session(s);
    {
        let mut items = ITEM_CACHE.lock().unwrap();
        for k in &keys {
            items.remove(k);
        }
    }
    {
        let mut devs = DEVICE_CACHE.lock().unwrap();
        for k in &keys {
            devs.remove(k);
        }
    }
    crate::nlog!("[capture][wgc] 预热起流失败 → 已失效显示器会话/设备/捕获项，等待捕获时重建");
}

/// 关闭活会话全部资源（帧 Close → 会话 Close → 池 Close），防显存泄漏。
fn close_monitor_session(s: &MonitorLiveSession) {
    if let Some(f) = s.latest.lock().unwrap().take() {
        let _ = f.0.Close();
    }
    if let Some(live) = s.live.lock().unwrap().take() {
        let _ = live.session.Close();
        let _ = live.pool.Close();
    }
}

/// 帧率解锁（规范 §10）：SetMinUpdateInterval=1ms 解除 60fps 硬上限（Windows 11
/// 24H2+/Build 26100，Magpie 实测 120fps）。实现为 cast IGraphicsCaptureSession5——
/// 低于 24H2 的系统接口不存在、调用天然失败 → 记录日志接受默认帧率（规范 §20
/// 兑底），无需 RtlGetVersion 前置探测（windows-rs 0.62 未暴露该绑定）。
/// 失败静默降级：滚动功能不受影响，快速滚动时可能丢帧（会话已启动，仅帧率项）。
/// `log_ok`：P1-b 起流每次重建会话都会调本函数——只有建会话那次打 info（成功
/// 与失败口径不变），起流复用路径静默，避免每 N 秒刷屏。
fn unlock_frame_rate(session: &GraphicsCaptureSession, log_ok: bool) {
    // 帧间隔下限 = 1ms（接口以 Duration 表示，100ns tick 内部换算）
    match session.SetMinUpdateInterval(TimeSpan::from(std::time::Duration::from_millis(1))) {
        Ok(()) => {
            if log_ok {
                crate::nlog!("[capture][wgc] MinUpdateInterval=1ms 已生效（24H2+，帧率解锁）");
            }
        }
        Err(e) => {
            if log_ok {
                crate::nlog!("[capture][wgc] MinUpdateInterval 设置失败（低于 Build 26100，接受默认帧率）: {e:?}");
            }
        }
    }
}

/// 建捕获会话（P1-b 起流/首建共用）：CreateCaptureSession → 去边框 → 光标态 →
/// StartCapture → 帧率解锁。池/捕获项常驻复用，故本函数是"起流"的全部成本
/// （实测 建池+建会话+首帧 ≈15~25ms，其中等首帧 6~11ms）。
fn new_capture_session(
    pool: &Direct3D11CaptureFramePool,
    item: &GraphicsCaptureItem,
    cursor: bool,
    log_ok: bool,
) -> Result<GraphicsCaptureSession, CaptureError> {
    let s = wgc_err(pool.CreateCaptureSession(item), "CreateCaptureSession")?;
    // 去边框必做；光标态随请求策略（窗口/全屏语义差异见 capture_fast 注释）
    let _ = s.SetIsBorderRequired(false);
    let _ = s.SetIsCursorCaptureEnabled(cursor);
    // 启动捕获会话（不调用则帧永不到达）
    wgc_err(s.StartCapture(), "StartCapture")?;
    unlock_frame_rate(&s, log_ok);
    Ok(s)
}

/// 包装 D3D11 设备为 WinRT IDirect3DDevice（帧池创建用）。
/// 适配器选择：优先输出所属适配器（混合 GPU），失败回退默认硬件设备。
/// 设备走 per-monitor 缓存（创建开销 50~150ms，见 DEVICE_CACHE 注释）。
fn create_direct3d_device(monitor: &MonitorInfo) -> Result<IDirect3DDevice, CaptureError> {
    let mut cache = DEVICE_CACHE.lock().unwrap();
    let key = monitor_key(monitor);
    // 每次建会话/重建时重新解析当前输出所属适配器（标准 DXGI，不依赖厂商）：
    // eGPU 插拔、混合 GPU 切换后 HMONITOR/矩形可能不变，但 LUID 已变。
    let target = find_output_adapter(monitor);
    let target_luid = target.as_ref().map(|(_, l)| *l);
    let cached = cache.get(&key).cloned();
    let d3d_device = match cached {
        Some(c) => {
            let healthy = unsafe { c.device.GetDeviceRemovedReason().is_ok() };
            let same_adapter = target_luid.is_none_or(|t| t == c.luid);
            if healthy && same_adapter {
                c.device
            } else {
                // 设备可能来自已重置/已拔出的外接显卡，或显示器输出已改挂别的
                // 适配器（LUID 变化）：paused/removed 设备在 CreateFreeThreaded
                // 会一直报 0x887A0005，必须重建到当前适配器。
                cache.remove(&key);
                crate::nlog!(
                    "[capture][wgc] 缓存 D3D11 设备失效（healthy={healthy} same_adapter={same_adapter} LUID {:?} → {:?}）→ 重建到当前输出适配器",
                    c.luid, target_luid
                );
                let fresh = create_d3d11_device_for_monitor(monitor, &target)
                    .ok_or(CaptureError::AllBackendsFailed)?;
                let luid = adapter_luid_of_device(&fresh).unwrap_or((0, 0));
                log_selected_adapter(monitor, &fresh);
                cache.insert(key, CachedD3dDevice { device: fresh.clone(), luid });
                fresh
            }
        }
        None => {
            let d = create_d3d11_device_for_monitor(monitor, &target)
                .ok_or(CaptureError::AllBackendsFailed)?;
            let luid = adapter_luid_of_device(&d).unwrap_or((0, 0));
            log_selected_adapter(monitor, &d);
            cache.insert(key, CachedD3dDevice { device: d.clone(), luid });
            d
        }
    };
    wrap_d3d_device(d3d_device)
}

/// 窗口捕获帧池设备：优先首个显示器设备（per-monitor 缓存，WGC 帧池内部
/// 负责跨适配器拷贝，同屏设备更稳）；无显示器（远程会话等）回退默认硬件。
fn default_device() -> Result<IDirect3DDevice, CaptureError> {
    if let Some(m) = crate::core::sys::monitors::enumerate().first() {
        return create_direct3d_device(m);
    }
    let d3d = create_d3d11_device_default().ok_or(CaptureError::AllBackendsFailed)?;
    wrap_d3d_device(d3d)
}

fn wrap_d3d_device(d3d_device: ID3D11Device) -> Result<IDirect3DDevice, CaptureError> {
    let dxgi_device = wgc_err(d3d_device.cast::<IDXGIDevice>(), "cast IDXGIDevice")?;
    let inspectable = wgc_err(
        unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) },
        "CreateDirect3D11DeviceFromDXGIDevice",
    )?;
    wgc_err(
        inspectable.cast::<IDirect3DDevice>(),
        "cast IDirect3DDevice",
    )
}

/// 解析显示器当前所属的输出适配器（标准 DXGI，不依赖厂商）：
/// 优先按输出设备名（`\\.\DISPLAYn`，与 MonitorInfo.name 同源）精确匹配；
/// 无设备名时按桌面坐标匹配。跳过软件适配器（Microsoft Basic Render Driver）。
fn find_output_adapter(monitor: &MonitorInfo) -> Option<(IDXGIAdapter1, (u32, i32))> {
    unsafe {
        let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
        let mut adapter_i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_i) {
            adapter_i += 1;
            let Ok(ad) = adapter.GetDesc1() else { continue };
            // DXGI_ADAPTER_FLAG_SOFTWARE = 2：软件渲染适配器不能承载 WGC 捕获。
            if (ad.Flags & 2) != 0 {
                continue;
            }
            let mut output_i = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_i) {
                output_i += 1;
                let Ok(odesc) = output.GetDesc() else { continue };
                let nul = odesc
                    .DeviceName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(odesc.DeviceName.len());
                let out_name = String::from_utf16_lossy(&odesc.DeviceName[..nul]);
                let name_match = !monitor.name.is_empty()
                    && out_name.eq_ignore_ascii_case(&monitor.name);
                let r = odesc.DesktopCoordinates;
                let rect_match = r.left == monitor.rect.x
                    && r.top == monitor.rect.y
                    && (r.right - r.left) == monitor.rect.width
                    && (r.bottom - r.top) == monitor.rect.height;
                if name_match || rect_match {
                    let luid = (ad.AdapterLuid.LowPart, ad.AdapterLuid.HighPart);
                    return Some((adapter, luid));
                }
            }
        }
        None
    }
}

/// 设备实际所在适配器的 LUID（用来识别“输出改挂了另一块显卡”）。
fn adapter_luid_of_device(device: &ID3D11Device) -> Option<(u32, i32)> {
    unsafe {
        let dxgi: IDXGIDevice = device.cast().ok()?;
        let adapter = dxgi.GetAdapter().ok()?;
        let desc = adapter.GetDesc().ok()?;
        Some((desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart))
    }
}

/// 创建 D3D11 设备：优先显示器输出所属适配器；失败再回退系统默认硬件适配器。
/// 用 BGRA_SUPPORT（WinRT/Direct2D 互操作的标准要求；三种厂商统一走此路径）。
fn create_d3d11_device_for_monitor(
    monitor: &MonitorInfo,
    target: &Option<(IDXGIAdapter1, (u32, i32))>,
) -> Option<ID3D11Device> {
    if let Some((adapter, _)) = target {
        if let Some(d) = create_d3d11_device_on(Some(adapter)) {
            return Some(d);
        }
        crate::nlog!(
            "[capture][wgc] 在输出所属适配器上创建 D3D11 设备失败，回退默认硬件适配器（显示器 {}）",
            monitor.name
        );
    }
    create_d3d11_device_on(None)
}

fn create_d3d11_device_on(adapter: Option<&IDXGIAdapter1>) -> Option<ID3D11Device> {
    unsafe {
        let mut device = None;
        let hr = match adapter {
            Some(a) => D3D11CreateDevice(
                a,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            ),
            None => D3D11CreateDevice(
                None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            ),
        };
        hr.ok()?;
        device
    }
}

/// 记录已选中的显卡（任意厂商统一：名称 / Vendor / Device / 显存 / LUID）。
fn log_selected_adapter(monitor: &MonitorInfo, device: &ID3D11Device) {
    unsafe {
        if let Ok(dxgi) = device.cast::<IDXGIDevice>() {
            if let Ok(adapter) = dxgi.GetAdapter() {
                if let Ok(desc) = adapter.GetDesc() {
                    let nul = desc
                        .Description
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.Description.len());
                    let name = String::from_utf16_lossy(&desc.Description[..nul]);
                    crate::nlog!(
                        "[capture][wgc] D3D11 设备就绪：显示器 {} → 适配器「{}」Vendor=0x{:04X} Device=0x{:04X} 显存={}MB LUID={:08X}:{:08X}",
                        monitor.name,
                        name,
                        desc.VendorId,
                        desc.DeviceId,
                        desc.DedicatedVideoMemory / (1024 * 1024),
                        desc.AdapterLuid.HighPart as u32,
                        desc.AdapterLuid.LowPart
                    );
                }
            }
        }
    }
}

/// 默认硬件适配器设备（无显示器/窗口捕获等无 monitor 上下文场景）。
fn create_d3d11_device_default() -> Option<ID3D11Device> {
    unsafe {
        // 回退：默认硬件适配器（None = 由系统选默认适配器）
        let mut device = None;
        D3D11CreateDevice(
            None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .ok()?;
        device
    }
}

/// WGC 帧纹理（FP16 scRGB 线性）读回：从纹理自身取设备/上下文（跨适配器安全），
/// staging 拷贝 + Map 逐行读。帧域与纹理格式完全一致，零转换。
fn read_texture(
    texture: &ID3D11Texture2D,
    scale: f64,
    ts_micros: u64,
) -> Result<CapturedFrame, CaptureError> {
    unsafe {
        let device = wgc_err(texture.GetDevice(), "获取帧纹理设备")?;
        let context = wgc_err(device.GetImmediateContext(), "获取设备上下文")?;

        let mut src_desc = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
        texture.GetDesc(&mut src_desc);
        let (w, h) = (src_desc.Width, src_desc.Height);
        if w == 0 || h == 0 {
            return Err(CaptureError::AllBackendsFailed);
        }

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: src_desc.Format,
            SampleDesc: src_desc.SampleDesc,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        wgc_err(
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging)),
            "创建 staging 纹理",
        )?;
        let staging = staging.ok_or(CaptureError::AllBackendsFailed)?;

        context.CopyResource(&staging, texture);
        // B1b 实证：拷贝异步入队，不 Flush 就 Map 可能读到未完成拷贝
        context.Flush();

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        wgc_err(
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)),
            "Map staging 纹理",
        )?;

        let base = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        // 行级 memcpy + 位保持 transmute（f16::from_bits 是恒等映射，half::f16 为
        // #[repr(transparent)] u16）：旧逐像素 read_unaligned+push 循环全屏 1470 万元素
        // 无法向量化，是 grab 27ms 的 CPU 大头（抓帧率被串行拖低的根源之一）。
        let row_elems = (w * 4) as usize;
        let mut buf: Vec<u16> = vec![0u16; row_elems * h as usize];
        for y in 0..h as usize {
            let row = base.add(y * pitch) as *const u16;
            buf[y * row_elems..(y + 1) * row_elems]
                .copy_from_slice(std::slice::from_raw_parts(row, row_elems));
        }
        context.Unmap(&staging, 0);
        let data: Vec<half::f16> = std::mem::transmute::<Vec<u16>, Vec<half::f16>>(buf);

        Ok(CapturedFrame {
            width: w,
            height: h,
            scale,
            backend: CaptureBackend::Wgc,
            data,
            ts_micros,
        })
    }
}

/// 错误归因统一出口：失败打日志（降级必须可观测），对外只报"本级不可用"。
fn wgc_err<T, E: std::fmt::Debug>(r: Result<T, E>, what: &str) -> Result<T, CaptureError> {
    r.map_err(|e| {
        crate::nlog!("[capture][wgc] {what}失败: {e:?}");
        CaptureError::AllBackendsFailed
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE_STOP: u64 = 800;
    const REFRESH: u64 = 3000;

    /// 流在跑 + 租约过期 → 停流（空闲零负担的唯一入口）；租约内（活跃期）绝不动流。
    #[test]
    fn stream_action_stops_idle_stream_only_after_lease() {
        assert_eq!(
            stream_action(true, 0, 0, IDLE_STOP, REFRESH),
            StreamAction::Hold
        );
        assert_eq!(
            stream_action(true, IDLE_STOP - 1, 0, IDLE_STOP, REFRESH),
            StreamAction::Hold
        );
        // 边界取「≥」：恰好到阈值即停，避免阈值附近抖动多跑一帧
        assert_eq!(
            stream_action(true, IDLE_STOP, 0, IDLE_STOP, REFRESH),
            StreamAction::StopIdle
        );
        assert_eq!(
            stream_action(true, 60_000, 0, IDLE_STOP, REFRESH),
            StreamAction::StopIdle
        );
    }

    /// 流已停 + 距上次刷新不足 N → 不刷新（不空转）；到 N 才探针。
    #[test]
    fn stream_action_probes_stopped_stream_on_refresh_period() {
        assert_eq!(
            stream_action(false, 10_000, REFRESH - 1, IDLE_STOP, REFRESH),
            StreamAction::Hold
        );
        assert_eq!(
            stream_action(false, 10_000, REFRESH, IDLE_STOP, REFRESH),
            StreamAction::Probe
        );
        assert_eq!(
            stream_action(false, 10_000, 0, IDLE_STOP, REFRESH),
            StreamAction::Hold
        );
    }

    /// N=0 显式关闭间歇刷新：只保留空闲停流（≈"完全停用预热"的实测对照档）。
    #[test]
    fn stream_action_refresh_zero_disables_probe() {
        assert_eq!(
            stream_action(false, 10_000, 10_000, IDLE_STOP, 0),
            StreamAction::Hold
        );
        assert_eq!(
            stream_action(true, 10_000, 10_000, IDLE_STOP, 0),
            StreamAction::StopIdle
        );
    }

    /// 流在跑时「刷新到期」不抢占（停流优先）：活跃期的流不会被探针逻辑反复重启。
    #[test]
    fn stream_action_running_stream_never_probes() {
        for since_probe in [0u64, IDLE_STOP, REFRESH, REFRESH * 10] {
            for idle in [0u64, IDLE_STOP - 1] {
                assert_eq!(
                    stream_action(true, idle, since_probe, IDLE_STOP, REFRESH),
                    StreamAction::Hold
                );
            }
        }
    }

    /// 参数钳制：N=0 保留为关闭档；过短/过长都钳回可配区间（防"等于常驻"的 N）。
    #[test]
    fn prewarm_clamp_keeps_zero_and_clamps_range() {
        // 关闭档保留
        assert_eq!(clamp_prewarm_ms(0, 800).0, 0);
        // 过短 → 下限（500ms）：0.5s 已是降频下限，再短等于常驻
        assert_eq!(clamp_prewarm_ms(1, 800).0, MIN_PREWARM_REFRESH_MS);
        assert_eq!(clamp_prewarm_ms(499, 800).0, MIN_PREWARM_REFRESH_MS);
        // 过长 → 上限（60s）：再长等于停用预热又留着会话失效风险
        assert_eq!(clamp_prewarm_ms(120_000, 800).0, MAX_PREWARM_REFRESH_MS);
        // 默认值不被动：3s / 800ms 都落在区间内
        assert_eq!(
            clamp_prewarm_ms(DEFAULT_PREWARM_REFRESH_MS, DEFAULT_IDLE_STOP_MS),
            (DEFAULT_PREWARM_REFRESH_MS, DEFAULT_IDLE_STOP_MS)
        );
        // 空闲停流阈值同样钳制（过小 → 200ms 下限，过大 → 10s 上限）
        assert_eq!(clamp_prewarm_ms(3000, 0).1, MIN_IDLE_STOP_MS);
        assert_eq!(clamp_prewarm_ms(3000, u64::MAX).1, MAX_IDLE_STOP_MS);
    }

    /// 租约必须覆盖"连拍/滚动取帧的空档"：默认 idle_stop（800ms）大于 WGC 首帧
    /// 预算（150/300ms），否则一次取帧没等到就会把自己的流停掉 → 自激重启。
    #[test]
    fn idle_stop_lease_covers_first_frame_budgets() {
        let (idle_stop, restart, first, probe, refresh) = (
            DEFAULT_IDLE_STOP_MS,
            STREAM_RESTART_WAIT_MS,
            FIRST_FRAME_WAIT_MS,
            PROBE_FRAME_WAIT.as_millis() as u64,
            DEFAULT_PREWARM_REFRESH_MS,
        );
        assert!(idle_stop > first);
        assert!(idle_stop > restart);
        assert!(restart > probe);
        // N 必须远大于一次探针窗口：否则探针窗口互相重叠（占空比失控）
        assert!(refresh >= 4 * probe);
    }
}
