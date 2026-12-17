//! 快速连拍（burst）核心（连拍全案 §1）：内存槽池 + 会话状态机 + worker 管线复用。
//!
//! 设计前提（对齐代码实证，见定稿计划「设计前提修正」）：
//! - 现 WGC 为 `CreateFreeThreaded` 帧池 + 回调只 swap 帧引用（零像素拷贝）；连拍
//!   入队点是**热键后主动 pull**：热键回调只做「占用一个空闲槽（`AtomicBool` CAS）+
//!   投递轻任务」即刻返回（微秒级，不阻塞钩子回调线程——B5 去钩子化纪律）；真正的
//!   staging 取帧拷贝在连拍 worker 线程做（`capture_screen` allow_stale 兜底静止屏）。
//! - **抓帧/编码解耦（2026-10-27 调度根治）**：按压后由 burst-capture 线程**立即落帧**
//!   （帧时刻≈按压附近，不再被编码积压拖后），再交 burst-encode 线程池并行编码落盘。
//!   抓帧快、编码重，解耦后吞吐随编码路数提升；槽位是**在途上限令牌**（背压深度，池满
//!   即丢新帧 + 红闪，用户裁定 8），在途内存由池深天然约束。
//! - 不引入 crossbeam CAS 环，帧索引/任务传递用 `std::sync::mpsc`（存量能力，零新依赖）。
//! - 保存语义 100% 继承普通截图管线：worker 直接调 `core` 既有函数（`gated_kind_core`
//!   →`gate_outputs`→`encode_*`→`write_file`），**不复制**管线逻辑（复用点见
//!   `save::build_gated_from_raw`）；Panic/Err 任一下落流式无压缩 TIFF 兜底。
//!
//! 层级纪律：本模块属 core 纯逻辑层，**零 `tauri::` 依赖**；焦点屏 exes（需 EnumWindows +
//! AppHandle）由上层在触发时刻计算后随任务传入，core 不反向依赖命令层。

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::core::capture::{self, CapturePolicy};
use crate::core::config::Settings;
use crate::core::sys::monitors::enumerate;
use crate::core::sys::threads::low_priority_guard;
use crate::core::types::{CapturedFrame, Rect};
use crate::core::{encode, save};

/// 池深（并发在途上限令牌数，用户裁定 8）：8 槽全被占用（worker 尚未消化）时新按压
/// 被丢弃 + 红闪。单飞行者下单帧 ~63MB（4K RGBA FP16）瞬时持有，峰值在途内存远小于
/// 「8 帧常驻」——槽是背压深度而非缓冲，内存上限天然受 worker 消化速度约束。
pub const BURST_POOL_SLOTS: usize = 8;

/// 停手休眠阈值（用户裁定：从最后一拍起算 5s 无新按压 → Dormant）。
pub const BURST_COOLDOWN: Duration = Duration::from_millis(5000);

/// Toast 波次结算窗口（提示系统 v3.0 §二-2「按毫秒数推」：每 300ms 一个绝对时间桶，
/// 桶内所有按压打包成一条独立 Toast，后台洗完就地改写为终态）。按压时刻与帧完成
/// 均据此同式取桶，保证同一波次在 UI 侧落到同一条。
pub const BURST_BATCH_US: u64 = 300_000;

/// worker 空闲轮询粒度（冷却计时分辨率，非忙等——有任务立即被唤醒）。
const IDLE_TICK: Duration = Duration::from_millis(250);

/// 编码并发度（抓帧已与编码解耦）：多个 encode worker 并行消化积压，吞吐随路数提升，
/// 在途帧数仍由池深约束（内存上限不变）。编码为 below-normal，抑制对前台抢占。
/// 2→4（2026-10-29 分段打点裁决）：TIFF deflate 降档后单帧构建 ~280ms，
/// 2 路结案率 7/s 仍低于按压峰值 10/s；4 路 ≈ 14/s 从数学上消除池满（16 核实测待验）。
pub const BURST_ENCODE_WORKERS: usize = 4;

/// 连拍会话状态（`AtomicU8` 承载，供外部只读归因）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BurstState {
    /// 休眠：热键未活跃、光晕窗隐藏、连拍侧无会话引用。
    Dormant = 0,
    /// 生效中：刚按压，worker 活跃消化。
    Active = 1,
    /// 冷却：停手但未满 5s（积压帧仍在处理，窗口停留）。
    CoolingDown = 2,
}

impl BurstState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => BurstState::Active,
            2 => BurstState::CoolingDown,
            _ => BurstState::Dormant,
        }
    }
}

/// 槽池：`BURST_POOL_SLOTS` 个 `AtomicBool` 占用位。热键回调 CAS 占一个空闲槽作
/// 「在途令牌」，worker 处理完释放。**纯逻辑、可单测**（不触捕获/编码）。
struct BurstPool {
    busy: Vec<AtomicBool>,
}

impl BurstPool {
    fn new() -> Self {
        Self { busy: (0..BURST_POOL_SLOTS).map(|_| AtomicBool::new(false)).collect() }
    }
    /// CAS 占用首个空闲槽，返回槽索引；池满返回 None（调用侧据此丢帧 + 红闪）。
    fn acquire(&self) -> Option<usize> {
        for (i, b) in self.busy.iter().enumerate() {
            if b.compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                return Some(i);
            }
        }
        None
    }
    /// 释放槽（worker 处理完，或上层丢弃未投递的占用）。
    fn release(&self, i: usize) {
        if let Some(b) = self.busy.get(i) {
            b.store(false, Ordering::Release);
        }
    }
    fn in_use(&self) -> usize {
        self.busy.iter().filter(|b| b.load(Ordering::Acquire)).count()
    }
}

/// 一次连拍任务（热键回调构造、worker 消费）。帧不在此——worker 按 `mon` 现取。
struct Job {
    /// 占用的槽索引（处理完 `release`）。
    slot: usize,
    /// 焦点屏物理矩形（并集坐标系）；worker 用它重定位 `MonitorInfo` 并捕获。
    mon: Rect,
    /// 设置快照（克隆，Send）：png_depth/burst_formats/tiff_depth/save_dir/模板/光标。
    cfg: Settings,
    /// 名单匹配数据源（上层触发时算好；Step1 最小闭环可传空 → 走判定层兜底）。
    exes: Vec<String>,
    /// 文件名 {应用名}/{窗口标题} 变量（触发瞬间定格）。
    app: String,
    title: String,
    /// 按压时刻（冷却从此起算）。
    press: Instant,
    /// 所属 Toast 波次桶 id（`monotonic_micros / BURST_BATCH_US`，按压瞬间定桶）；
    /// 帧完成经 `BurstEvent::Frame` 回传，UI 据此把结果就地改写进对应条。
    batch_id: u64,
}

/// 单帧处理结局（供汇总计数 / Step3 Toast 结果态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// 主管线落盘成功（携带写出文件数）。
    Saved(usize),
    /// 落兜底无压缩 TIFF（橙点）。
    Fallback,
    /// 捕获失败 / 焦点屏丢失 / 兜底也失败（红点，未产出文件）；携带用户可读短原因
    /// （Part A：经 BurstEvent::Frame.reason 上抛 → toast「N 张失败（原因）」）。
    Rejected(&'static str),
}

/// 按压结果（上层据此决定红闪/绿闪）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressResult {
    /// 已占槽入队（绿：入队）。
    Enqueued,
    /// 池满被丢（红：池满）。
    PoolFull,
    /// 盘满熔断中且空间仍不足（红：拒绝连拍 + 一次性弹窗提示清理磁盘）。
    DiskFull,
    /// worker 未就绪（内部异常，按红处理）。
    NotReady,
}

/// 帧结局（公开镜像，供上层 UI 着色：Saved→绿 / Fallback→橙 / Rejected→红）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeKind {
    Saved,
    Fallback,
    Rejected,
}

/// worker → 上层反馈事件（core 不依赖 UI，经注册 sink 上抛；对齐连拍全案 §3
/// 「后端 → 窗绘制指令走自有线程通道，不走 tauri 主线程消息通道」）。
pub enum BurstEvent {
    /// 单帧处理完成：携带本帧结局 + 所属波次 `batch_id` + 焦点屏 + 会话累计计数
    /// （captured/success/fallback/rejected 供日志归因；UI 分条对账以 batch_id 为准）。
    Frame {
        outcome: OutcomeKind,
        /// 失败短原因（Part A）：仅 Rejected 帧 Some（同波次首因胜出，见 burst_win::reconcile）。
        reason: Option<&'static str>,
        batch_id: u64,
        screen: Rect,
        captured: u64,
        success: u64,
        fallback: u64,
        rejected: u64,
    },
    /// 会话进入休眠（积压已空）：上层隐藏光晕窗 / Toast 收口。
    Dormant,
    /// 空闲心跳（会话未休眠时的 recv_timeout 唤醒）：驱动上层光晕/Toast 到期淡出
    /// （burst_win 无自有消息泵，借 worker 250ms 粒度 tick，零轮询线程）。
    Tick,
}

impl Outcome {
    fn kind(&self) -> OutcomeKind {
        match self {
            Outcome::Saved(_) => OutcomeKind::Saved,
            Outcome::Fallback => OutcomeKind::Fallback,
            Outcome::Rejected(_) => OutcomeKind::Rejected,
        }
    }
    /// 失败短原因（Part A）：仅 Rejected 携带，供 Frame.reason 上抛。
    fn reason(&self) -> Option<&'static str> {
        match self {
            Outcome::Rejected(r) => Some(r),
            _ => None,
        }
    }
}

/// 反馈 sink 类型（上层注册，worker 经此上抛 BurstEvent；拆别名避 type_complexity）。
type FeedbackSink = Box<dyn Fn(&BurstEvent) + Send + Sync>;

/// 进程级单例：池 + 投递通道 + 状态。
struct BurstManager {
    pool: Arc<BurstPool>,
    tx: Mutex<Sender<Job>>,
    state: Arc<AtomicU8>,
    /// 反馈 sink（上层 setup 注册，驱动 burst_win；未注册时事件静默丢弃）。
    sink: Mutex<Option<FeedbackSink>>,
    /// 强制退出静默位：burst_win 可点区点击置真 → emit_feedback 不再上抛（光晕/Toast 不再
    /// 上屏），已入队任务仍照常落盘不丢拍；下次按压（on_burst_press）自动清假恢复反馈。
    quiet: Arc<AtomicBool>,
}

impl BurstManager {
    fn state(&self) -> BurstState {
        BurstState::from_u8(self.state.load(Ordering::Acquire))
    }
}

static MANAGER: OnceLock<BurstManager> = OnceLock::new();

/// 启动连拍 worker（幂等：进程生命周期只起一次）。由 setup 阶段调用一次。
pub fn ensure_worker_started() {
    if MANAGER.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Job>();
    let (etx, erx) = mpsc::channel::<EncodeTask>();
    let pool = Arc::new(BurstPool::new());
    let state = Arc::new(AtomicU8::new(BurstState::Dormant as u8));
    let counters = Arc::new(Counters::default());
    let manager = BurstManager { pool: Arc::clone(&pool), tx: Mutex::new(tx), state: Arc::clone(&state), sink: Mutex::new(None), quiet: Arc::new(AtomicBool::new(false)) };
    if MANAGER.set(manager).is_err() {
        return; // 并发首启：另一线程已 set，本线程的 rx 丢弃即可
    }
    // 抓帧流水线（快、即时）：按压 → 立即落帧（帧时刻正确，不被编码积压拖后）→ 交编码队列。
    std::thread::Builder::new()
        .name("burst-capture".into())
        .spawn({
            let pool = Arc::clone(&pool);
            let state = Arc::clone(&state);
            let counters = Arc::clone(&counters);
            move || capture_loop(rx, etx, pool, state, counters)
        })
        .expect("burst-capture 线程创建失败");
    // 编码流水线（重、below-normal）：N 路并行消化积压，受池深在途上限约束。
    let encode_rx = Arc::new(Mutex::new(erx));
    for i in 0..BURST_ENCODE_WORKERS {
        std::thread::Builder::new()
            .name(format!("burst-encode-{i}"))
            .spawn({
                let rx = Arc::clone(&encode_rx);
                let pool = Arc::clone(&pool);
                let counters = Arc::clone(&counters);
                move || encode_loop(rx, pool, counters)
            })
            .expect("burst-encode 线程创建失败");
    }
    crate::nlog!("[burst-pool] 流水线就绪（抓帧 1 + 编码 {BURST_ENCODE_WORKERS}，池深 {BURST_POOL_SLOTS} 槽，冷却 {}s）", BURST_COOLDOWN.as_secs());
}

/// 连拍热键按压入口（上层热键回调调用——微秒级：占槽 CAS + 投递轻任务即返回）。
/// 焦点屏 exes / 应用名 / 标题由上层在触发瞬间算好后传入（core 不 EnumWindows）。
pub fn on_burst_press(
    mon: Rect,
    cfg: Settings,
    exes: Vec<String>,
    app: String,
    title: String,
) -> (PressResult, u64) {
    // 波次桶 id：按压瞬间定桶（UI 侧与帧完成均用同式），同一 300ms 窗口内的按压归一到同一条。
    let batch_id = crate::core::capture::monotonic_micros() / BURST_BATCH_US;
    let Some(manager) = MANAGER.get() else {
        return (PressResult::NotReady, batch_id);
    };
    // ── 盘满熔断 / 余量预检（问题一）：仅「熔断态」或「会话启动」才查磁盘，健康连拍
    // 中途零 syscall（守热键回调微秒级纪律）。熔断态：热键重按做轻量余量预检，已腾
    // 空间则复位恢复；仍满则拒绝（红闪 + 一次性弹窗，不再抓帧/产废片）。会话启动：
    // 按单帧估算预检，不足即早失败（不抓帧不编码）。
    {
        let need = save::frame_estimate_bytes(mon.width.max(0) as u32, mon.height.max(0) as u32);
        if save::disk_full_tripped() {
            let recovered = save::resolve_save_dir(&cfg.save_dir)
                .map(|dir| save::reset_disk_full_if_space(&dir, need))
                .unwrap_or(false);
            if !recovered {
                crate::nlog_warn!("[burst-pool] 盘满熔断中且空间仍不足 → 拒绝连拍（红闪 + 一次性提示）");
                return (PressResult::DiskFull, batch_id);
            }
            crate::nlog!("[burst-pool] 盘满熔断已复位（用户已腾空间）→ 恢复连拍");
        } else if current_state() == BurstState::Dormant {
            // 会话启动前余量预检（早失败，不产废片）；查询失败(None)不阻断（降级）。
            if let Some(dir) = save::resolve_save_dir(&cfg.save_dir) {
                if save::ensure_space(&dir, need).is_err() {
                    return (PressResult::DiskFull, batch_id);
                }
            }
        }
        // Part B：会话启动统一预建格式子目录（organize_by_format 开启时）——state==Dormant
        // 即会话首拍，覆盖「正常启动」与「盘满熔断恢复后首次入队」两条路径：后者走上面
        // disk_full_tripped 分支复位后 fall-through、不经 else-if，故预建必须置于 if/else-if
        // 块之后（否则恢复路径漏建子目录 → 写盘报「保存路径无效」误导用户）。同步执行、先于
        // 帧入队，保证首帧写盘前目录已就位；失败记 WARN 不阻断（真缺目录时写盘带分类原因失败）。
        // 防坑建议2：create_dir_all 只此处一次，每帧写盘纯拼接零 syscall。
        if cfg.organize_by_format && current_state() == BurstState::Dormant {
            match save::ensure_save_dir(&cfg.save_dir) {
                Ok(root) => {
                    if let Err(e) = save::precreate_burst_dirs(&root, cfg.burst_formats, true) {
                        crate::nlog_warn!("[burst-pool] 连拍分类目录预建失败（{e}）");
                    }
                }
                Err(e) => crate::nlog_warn!("[burst-pool] 保存目录不可用（{e}）——分类目录预建跳过"),
            }
        }
    }
    // 新按压 = 新会话：清强制退出静默位，恢复反馈上屏（若此前用户点过左上角 Toast 强制退出）。
    manager.quiet.store(false, Ordering::Release);
    // 占槽（在途令牌）：池满即丢新帧（红闪由上层据 PressResult 触发，Step3）。
    let Some(slot) = manager.pool.acquire() else {
        crate::nlog_warn!(
            "[burst-pool] 池满（{BURST_POOL_SLOTS} 槽全占用·在途 {}）——丢弃新帧（红闪）",
            manager.pool.in_use()
        );
        return (PressResult::PoolFull, batch_id);
    };
    let job = Job { slot, mon, cfg, exes, app, title, press: Instant::now(), batch_id };
    match manager.tx.lock().unwrap().send(job) {
        Ok(()) => (PressResult::Enqueued, batch_id),
        Err(_) => {
            // worker 已退出（通道断开）：归还槽位，避免令牌泄漏。
            manager.pool.release(slot);
            crate::nlog_err!("[burst-pool] 投递失败（worker 已退出）——释放槽位");
            (PressResult::NotReady, batch_id)
        }
    }
}

/// 当前连拍会话状态（外部只读归因 / 互斥判定）。
pub fn current_state() -> BurstState {
    MANAGER.get().map(|m| m.state()).unwrap_or(BurstState::Dormant)
}

/// 测试 / 会话重启用：当前在途槽数（0 = 全部空闲）。
pub fn in_flight() -> usize {
    MANAGER.get().map(|m| m.pool.in_use()).unwrap_or(0)
}

/// 上层注册反馈 sink（setup 调用一次）：worker 每帧结局/休眠经此回调上抛，
/// 由上层驱动 burst_win。未注册时事件静默丢弃（纯日志路径仍完整）。
pub fn set_feedback_sink<F>(f: F)
where
    F: Fn(&BurstEvent) + Send + Sync + 'static,
{
    if let Some(m) = MANAGER.get() {
        *m.sink.lock().unwrap() = Some(Box::new(f));
    }
}

/// 向 sink 上抛事件（无 sink 即无操作）——sink 锁粒度极小，不长持。
fn emit_feedback(ev: &BurstEvent) {
    if let Some(m) = MANAGER.get() {
        // 强制退出静默期：不上抛反馈（不重绘光晕/Toast），但 worker 仍继续落盘。
        if m.quiet.load(Ordering::Acquire) {
            return;
        }
        if let Some(sink) = m.sink.lock().unwrap().as_ref() {
            sink(ev);
        }
    }
}

/// 用户强制退出连拍（burst_win 左上角 Toast 可点区点击调用）：置静默位——后续反馈不再
/// 上屏，已入队任务仍照常落盘不丢拍；下次按压自动恢复。视觉立即隐藏由调用侧归属线程完成。
pub fn force_dormant_now() {
    if let Some(m) = MANAGER.get() {
        m.quiet.store(true, Ordering::Release);
    }
}

/// 会话累计计数（跨线程原子）：captured 在抓帧取任务时 +1；success/fallback/rejected
/// 在编码完成时 +1；cap_us/enc_us/build_us/io_us 累计分段耗时（抓帧/编码总/
/// 构建/写盘 I/O），供停手汇总归因（决定后续并发度与槽位解耦裁决）。
#[derive(Default)]
struct Counters {
    captured: AtomicU64,
    success: AtomicU64,
    fallback: AtomicU64,
    rejected: AtomicU64,
    cap_us: AtomicU64,
    enc_us: AtomicU64,
    build_us: AtomicU64,
    io_us: AtomicU64,
}

/// 抓帧 → 编码队列的移交体（帧已抓取，仅剩编码+落盘）。只带 `name`，不带
/// `MonitorInfo`（其含 HMONITOR 裸句柄，跨线程传递无必要且有负担）。
struct EncodeTask {
    job: Job,
    frame: CapturedFrame,
    name: String,
}

/// 抓帧主循环（burst-capture 线程，普通优先级）：取任务 → **立即抓帧** → 交编码队列。
/// 关键调度：抓帧与编码解耦——每拍在按压后即刻落帧（帧时刻正确、不被编码积压拖后），
/// 重的判定/编码/落盘交给编码线程池并行消化。Dormant 仅在「队列空 + 池内无在途」触发。
fn capture_loop(
    rx: Receiver<Job>,
    encode_tx: Sender<EncodeTask>,
    pool: Arc<BurstPool>,
    state: Arc<AtomicU8>,
    counters: Arc<Counters>,
) {
    let mut last_press: Option<Instant> = None;
    loop {
        match rx.recv_timeout(IDLE_TICK) {
            Ok(job) => {
                last_press = Some(job.press);
                state.store(BurstState::Active as u8, Ordering::Release);
                counters.captured.fetch_add(1, Ordering::Relaxed);
                let t0 = Instant::now();
                match capture_job(&job) {
                    Some((frame, name)) => {
                        counters.cap_us.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
                        let slot = job.slot;
                        let task = EncodeTask { job, frame, name };
                        if encode_tx.send(task).is_err() {
                            // 编码线程全体退出（异常）：归还槽位，避免令牌泄漏。
                            crate::nlog_err!("[burst-worker] 编码队列断开——释放槽位");
                            pool.release(slot);
                        }
                    }
                    None => {
                        // 抓帧失败 → 红（本拍无产物）+ 释放槽位。
                        counters.rejected.fetch_add(1, Ordering::Relaxed);
                        emit_feedback(&BurstEvent::Frame {
                            outcome: OutcomeKind::Rejected,
                            reason: Some("画面捕获失败"),
                            batch_id: job.batch_id,
                            screen: job.mon,
                            captured: counters.captured.load(Ordering::Relaxed),
                            success: counters.success.load(Ordering::Relaxed),
                            fallback: counters.fallback.load(Ordering::Relaxed),
                            rejected: counters.rejected.load(Ordering::Relaxed),
                        });
                        pool.release(job.slot);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(lp) = last_press {
                    // 会话仍活跃（未休眠）：心跳驱动光晕/Toast 到期清除。
                    emit_feedback(&BurstEvent::Tick);
                    // 仍有在途（抓帧中/编码中）→ 保持 CoolingDown，积压未空不得 Dormant。
                    if pool.in_use() > 0 {
                        state.store(BurstState::CoolingDown as u8, Ordering::Release);
                        continue;
                    }
                    let ns = next_state_on_idle(lp.elapsed());
                    let prev = state.swap(ns as u8, Ordering::AcqRel);
                    if ns == BurstState::Dormant && prev != BurstState::Dormant as u8 {
                        // 停手汇总（一条 INFO）：计数 + 分段均值（抓帧/编码，决定并发度）。
                        let cap = counters.captured.load(Ordering::Relaxed);
                        let suc = counters.success.load(Ordering::Relaxed);
                        let fb = counters.fallback.load(Ordering::Relaxed);
                        let rj = counters.rejected.load(Ordering::Relaxed);
                        let cap_ms = counters.cap_us.load(Ordering::Relaxed).checked_div(cap).unwrap_or(0) / 1000;
                        let done = suc + fb + rj;
                        let enc_ms = counters.enc_us.load(Ordering::Relaxed).checked_div(done).unwrap_or(0) / 1000;
                        // 分段打点（性能裁决门）：构建/写盘均值把 enc_ms 黑箱拆成两段，
                        // 与 [save][probe] 逐帧 DEBUG（INV/编码/三格式总段）互补。
                        let build_ms = counters.build_us.load(Ordering::Relaxed).checked_div(done).unwrap_or(0) / 1000;
                        let io_ms = counters.io_us.load(Ordering::Relaxed).checked_div(done).unwrap_or(0) / 1000;
                        crate::nlog!(
                            "[burst-worker] 停手休眠：捕获 {cap} / 成功 {suc} / 兜底 {fb} / 拒绝 {rj}｜均值 抓帧 {cap_ms}ms·编码 {enc_ms}ms（构建 {build_ms}ms·写盘 {io_ms}ms）"
                        );
                        for c in [&counters.captured, &counters.success, &counters.fallback, &counters.rejected, &counters.cap_us, &counters.enc_us, &counters.build_us, &counters.io_us] {
                            c.store(0, Ordering::Relaxed);
                        }
                        emit_feedback(&BurstEvent::Dormant);
                        last_press = None;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                crate::nlog!("[burst-worker] 抓帧队列断开，抓帧线程退出");
                break;
            }
        }
    }
}

/// 编码主循环（burst-encode-N，below-normal）：从共享队列取已抓帧任务 → 编码落盘 →
/// 上抛帧结果 → 释放槽位（槽位释放=该拍真正结案，池深即在途帧上限）。
fn encode_loop(rx: Arc<Mutex<Receiver<EncodeTask>>>, pool: Arc<BurstPool>, counters: Arc<Counters>) {
    loop {
        // 共享 Receiver：持锁阻塞 recv——仅一名编码者在等，其余阻塞在锁上；
        // 任务到达后等者取走并释放锁，下一名接着等（std mpsc 多消费者标准用法）。
        let got = rx.lock().unwrap().recv();
        match got {
            Ok(t) => {
                let t0 = Instant::now();
                let outcome = encode_task(&t, &counters);
                counters.enc_us.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
                let kind = outcome.kind();
                match kind {
                    OutcomeKind::Saved => {
                        counters.success.fetch_add(1, Ordering::Relaxed);
                    }
                    OutcomeKind::Fallback => {
                        counters.fallback.fetch_add(1, Ordering::Relaxed);
                    }
                    OutcomeKind::Rejected => {
                        counters.rejected.fetch_add(1, Ordering::Relaxed);
                    }
                }
                crate::nlog_debug!(
                    "[burst-worker] slot={} 结案（编码 {}ms·在途 {}）",
                    t.job.slot,
                    t0.elapsed().as_millis(),
                    pool.in_use()
                );
                emit_feedback(&BurstEvent::Frame {
                    outcome: kind,
                    reason: outcome.reason(),
                    batch_id: t.job.batch_id,
                    screen: t.job.mon,
                    captured: counters.captured.load(Ordering::Relaxed),
                    success: counters.success.load(Ordering::Relaxed),
                    fallback: counters.fallback.load(Ordering::Relaxed),
                    rejected: counters.rejected.load(Ordering::Relaxed),
                });
                pool.release(t.job.slot);
            }
            Err(_) => {
                crate::nlog!("[burst-worker] 编码队列断开，编码线程退出");
                break;
            }
        }
    }
}

/// 空闲判定纯函数（可单测）：停手未满冷却 → CoolingDown；满 5s → Dormant。
fn next_state_on_idle(idle: Duration) -> BurstState {
    if idle >= BURST_COOLDOWN {
        BurstState::Dormant
    } else {
        BurstState::CoolingDown
    }
}

/// 抓帧阶段（burst-capture 线程，普通优先级）：立即抓当前屏 → 交编码队列。
/// 返回 None = 本拍无产物（已日志），调用侧发 Rejected 并释放槽位。
fn capture_job(job: &Job) -> Option<(CapturedFrame, String)> {
    let mons = enumerate();
    let Some(m) = mons.iter().find(|mm| mm.rect == job.mon) else {
        crate::nlog_err!(
            "[burst-worker] 焦点屏矩形丢失（会话中插拔/改分辨率）：{:?}",
            job.mon
        );
        return None;
    };
    // 静止屏无新帧是常态语义 → allow_stale=true（last_frame 兜底，每按压产文件）。
    let policy = CapturePolicy { include_cursor: job.cfg.capture_cursor, allow_stale: true };
    match capture::capture_screen(m, &policy) {
        Ok(f) => Some((f, m.name.clone())),
        Err(e) => {
            crate::nlog_err!("[burst-worker] 捕获失败（{e}）——本拍无产物");
            None
        }
    }
}

/// 编码阶段（burst-encode 线程，below-normal）：主管线落盘，Panic/Err 任一下兜底。
/// counters 供构建/写盘分段耗时记账（停手汇总三段均值）。
fn encode_task(t: &EncodeTask, counters: &Counters) -> Outcome {
    // 盘满熔断中：不再尝试写盘/刷日志（后续按压已在 on_burst_press 拦截），直接红。
    if save::disk_full_tripped() {
        return Outcome::Rejected("磁盘空间已满");
    }
    let _prio = low_priority_guard();
    if crate::core::hdr::tonemap::HDR_SCREEN_FORCE_HDR {
        crate::nlog_debug!("[burst-worker] 实验开关 HDR_SCREEN_FORCE_HDR 生效——判定归因于此");
    }
    // 每帧整体 catch_unwind 包裹（非每层分包）：主管线任一 panic → 落兜底。
    // 分段打点：构建/写盘耗时回传计入会话 Counters（停手汇总三段均值）。
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        build_and_write(&t.job, &t.name, &t.frame)
    }));
    match built {
        Ok(Ok((n, build_us, io_us))) => {
            counters.build_us.fetch_add(build_us, Ordering::Relaxed);
            counters.io_us.fetch_add(io_us, Ordering::Relaxed);
            Outcome::Saved(n)
        }
        Ok(Err(e)) => {
            // 主管线 Err：若已因盘满熔断（write 路径已置位并告警一次）→ 不再兜底/刷屏。
            if save::disk_full_tripped() {
                return Outcome::Rejected("磁盘空间已满");
            }
            crate::nlog_warn!("[burst-worker] 主管线 Err（{e}）→ 流式 TIFF 兜底");
            fallback_write(&t.job, &t.name, &t.frame)
        }
        Err(p) => {
            // panic 兜底前同样先看熔断（盘满引发的连锁失败不再刷）。
            if save::disk_full_tripped() {
                return Outcome::Rejected("磁盘空间已满");
            }
            crate::nlog_warn!(
                "[burst-worker] 主管线 panic（{}）→ 流式 TIFF 兜底",
                payload_str(&p)
            );
            fallback_write(&t.job, &t.name, &t.frame)
        }
    }
}

/// 主管线：判定 → 门控 → 编码 → 落盘（复用 `build_gated_from_raw`，同秒防撞现成）。
/// 返回（写出文件数, 构建耗时 µs, 写盘耗时 µs）——未勾选格式为空 Vec 不计；
/// 分段打点供停手汇总（构建 vs 写盘归因，槽位解耦/字节预算的裁决数据）。
fn build_and_write(job: &Job, name: &str, frame: &CapturedFrame) -> Result<(usize, u64, u64), String> {
    let adj = job.cfg.tone_adj();
    let (x, y) = (job.mon.x, job.mon.y);
    let (w, h) = (job.mon.width, job.mon.height);
    let t_build = Instant::now();
    // 快速截屏（连拍）没有用户手动映射档 M：统一按「全不映射 + 最终域判定」处理——
    // HDR 域且勾选了 HDR 容器时输出勾选的 HDR 容器 + PNG；SDR 域只 PNG。
    // PNG 自身仍由 build_gated_from_raw 按默认色调映射生成，不受这里影响。
    // （旧实现 HDR 内容→全映射→只 PNG，导致快速截屏永远没有 HDR 格式。）
    let containers = crate::core::display::SaveFormats::from(job.cfg.burst_formats);
    let (kind, _) =
        save::gated_kind_core(&frame.data, x, y, w, h, &job.exes, Some(&job.cfg), false);
    let mapping_tier = crate::core::display::MapMode::None;
    let domain = if containers.has_hdr_container()
        && mapping_tier != crate::core::display::MapMode::All
    {
        Some(save::final_domain_from_frame(frame, x, y, &adj, kind, None)?)
    } else {
        None
    };
    let formats = burst_formats_for(containers, mapping_tier, domain);
    crate::nlog_debug!(
        "[burst-worker] F：映射档={:?} 设置(png={} jxr={} tiff={}) × 最终域={:?} → 输出(png={} jxr={} tiff={})",
        mapping_tier,
        containers.png,
        containers.jxr,
        containers.tiff,
        domain,
        formats.png,
        formats.jxr,
        formats.tiff
    );
    let (png, jxr, tiff) = save::build_gated_from_raw(
        frame,
        x,
        y,
        w,
        h,
        job.cfg.png_depth,
        &adj,
        formats,
        job.cfg.tiff_depth,
        &job.exes,
        Some(&job.cfg),
    )?;
    let build_us = t_build.elapsed().as_micros() as u64;
    let t_io = Instant::now();
    let root = save::ensure_save_dir(&job.cfg.save_dir)?;
    let root = save::grouping_dir(
        &root,
        &job.cfg.subfolder_template,
        "fullscreen",
        &job.app,
        &job.title,
        name,
    )?;
    let base = save::build_filename(
        &job.cfg.filename_template,
        "fullscreen",
        &job.app,
        &job.title,
        name,
    );
    let mut n = 0usize;
    for (bytes, ext) in [(&png, "png"), (&jxr, "jxr"), (&tiff, "tiff")] {
        if bytes.is_empty() {
            continue;
        }
        // Part B：写盘瞬间纯路径拼接（organize 开 → root/{格式}，关 → root 平铺）；
        // 子目录已在会话启动 precreate_burst_dirs 预建，此处零额外 syscall。
        let dir = save::burst_out_dir(&root, ext, job.cfg.organize_by_format);
        let _ = std::fs::create_dir_all(&dir);
        let path = save::write_file(&dir, &base, ext, bytes)?;
        crate::nlog_debug!("[burst-worker] 写入 {}（{} KB）", path.display(), bytes.len() / 1024);
        n += 1;
    }
    let io_us = t_io.elapsed().as_micros() as u64;
    Ok((n, build_us, io_us))
}

/// 快速截屏（连拍）的导出格式结论：与普通保存共用 `display::plan_formats` 唯一决策源。
/// 连拍没有手动 M 档，调用方传入 `MapMode::None` + 最终域判定结果：
/// HDR 域且勾选 HDR 容器 → HDR 容器 + PNG；SDR 域或未勾 HDR 容器 → 仅 PNG。
fn burst_formats_for(
    containers: crate::core::display::SaveFormats,
    mapping_tier: crate::core::display::MapMode,
    domain: Option<crate::core::display::FinalDomain>,
) -> crate::core::display::SaveFormats {
    crate::core::display::plan_formats(
        containers,
        mapping_tier,
        domain.unwrap_or(crate::core::display::FinalDomain::Sdr),
    )
}

/// 绝对兜底：无视 gate_outputs 恒写目标目录，流式无压缩 TIFF（模式段=连拍兜底）。
/// 兜底也失败（磁盘坏）→ ERROR + 交回调用侧释放槽位。
fn fallback_write(job: &Job, name: &str, frame: &CapturedFrame) -> Outcome {
    let root = match save::ensure_save_dir(&job.cfg.save_dir) {
        Ok(d) => d,
        Err(e) => {
            crate::nlog_err!("[burst-fallback] 目录不可用（{e}）——兜底失败");
            return Outcome::Rejected("保存目录不可用");
        }
    };
    let root = match save::grouping_dir(
        &root,
        &job.cfg.subfolder_template,
        "burst_fallback",
        &job.app,
        &job.title,
        name,
    ) {
        Ok(d) => d,
        Err(e) => {
            crate::nlog_err!("[burst-fallback] 保存子目录不可用（{e}）——兜底失败");
            return Outcome::Rejected("保存子目录不可用");
        }
    };
    // Part B：保底 TIFF 恒进「保底」子目录（organize 开时与格式夹同级；关则平铺 root）。
    let dir = save::burst_out_dir(&root, "fallback", job.cfg.organize_by_format);
    let _ = std::fs::create_dir_all(&dir);
    let base = save::build_filename(
        &job.cfg.filename_template,
        "burst_fallback",
        &job.app,
        &job.title,
        name,
    );
    // 同秒防撞（与 write_file 同语义：重名追加 _2/_3，不覆盖）。
    let mut path = dir.join(format!("{base}.tiff"));
    let mut i = 2u32;
    while path.exists() {
        path = dir.join(format!("{base}_{i}.tiff"));
        i += 1;
    }
    // 原子兜底落盘（问题一）：经 save::atomic_write_with 写同目录 tmp → sync → rename，
    // 任一步失败即删 tmp（杜绝残缺 TIFF 废片）；命中盘满由 atomic_write_with 内部置熔断。
    match save::atomic_write_with(&path, |f| {
        use std::io::Write;
        let mut bw = std::io::BufWriter::new(f);
        encode::write_tiff_uncompressed_streaming(&frame.data, frame.width, frame.height, &mut bw)
            .map_err(std::io::Error::other)?;
        bw.flush()
    }) {
        Ok(()) => {
            crate::nlog_warn!(
                "[burst-fallback] 兜底无压缩 TIFF 落盘 {}（局限：若为全黑瞬态帧，保底的是原始数据而非画面正确性）",
                path.display()
            );
            Outcome::Fallback
        }
        Err(e) => {
            crate::nlog_err!("[burst-fallback] 流式兜底写入失败: {e}");
            Outcome::Rejected(save::classify_fail_reason(&e))
        }
    }
}

/// panic 载荷字符串化（轻量，不依赖可能已中毒的嵌套结构）。
fn payload_str(e: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = e.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = e.downcast_ref::<String>() {
        s.clone()
    } else {
        "非字符串载荷".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 冷却状态机纯逻辑：未满 5s → CoolingDown，满/超 5s → Dormant。
    #[test]
    fn cooldown_state_boundaries() {
        assert_eq!(next_state_on_idle(Duration::from_millis(0)), BurstState::CoolingDown);
        assert_eq!(next_state_on_idle(Duration::from_millis(4999)), BurstState::CoolingDown);
        assert_eq!(next_state_on_idle(BURST_COOLDOWN), BurstState::Dormant);
        assert_eq!(next_state_on_idle(BURST_COOLDOWN + Duration::from_secs(1)), BurstState::Dormant);
    }

    /// 槽池 CAS：占满 8 槽后第 9 次 acquire 失败（池满丢帧语义）；释放后复用最小空闲索引。
    #[test]
    fn pool_cas_acquire_release_backpressure() {
        let pool = BurstPool::new();
        assert_eq!(pool.in_use(), 0);
        let mut taken = Vec::new();
        for _ in 0..BURST_POOL_SLOTS {
            taken.push(pool.acquire().expect("未满应成功"));
        }
        assert_eq!(pool.in_use(), BURST_POOL_SLOTS);
        assert_eq!(taken.len(), BURST_POOL_SLOTS);
        assert_eq!(pool.in_use(), BURST_POOL_SLOTS);
        // 池满 → None（上层据此红闪丢帧）
        assert_eq!(pool.acquire(), None);
        // 释放中段一个槽，再取应拿到该索引（首个空闲）
        pool.release(3);
        assert_eq!(pool.in_use(), BURST_POOL_SLOTS - 1);
        assert_eq!(pool.acquire(), Some(3));
        assert_eq!(pool.in_use(), BURST_POOL_SLOTS);
    }

    /// 槽索引不重复：并发占满拿到的索引恰为 0..N 的排列（CAS 无重）。
#[test]
fn pool_indices_unique_under_contention() {
        let pool = Arc::new(BurstPool::new());
        let mut handles = Vec::new();
        for _ in 0..BURST_POOL_SLOTS {
            let p = Arc::clone(&pool);
            handles.push(std::thread::spawn(move || p.acquire()));
        }
        let mut got: Vec<usize> = handles.into_iter().filter_map(|h| h.join().unwrap()).collect();
        got.sort_unstable();
        let expect: Vec<usize> = (0..BURST_POOL_SLOTS).collect();
        assert_eq!(got, expect, "并发占满应得到互不重复的全索引");
    }

    /// BurstState u8 往返（AtomicU8 承载一致性）。
    #[test]
    fn state_u8_roundtrip() {
        for s in [BurstState::Dormant, BurstState::Active, BurstState::CoolingDown] {
            assert_eq!(BurstState::from_u8(s as u8), s);
        }
        // 越界值归 Dormant（防御）
        assert_eq!(BurstState::from_u8(99), BurstState::Dormant);
    }
}

#[test]
fn burst_hdr_content_keeps_selected_hdr_containers() {
    use crate::core::display::{FinalDomain, MapMode, SaveFormats};
    let all = SaveFormats { png: true, jxr: true, tiff: true };
    // HDR 内容 + 最终域 HDR → 全不映射语义，勾选的 HDR 容器 + PNG 全部保留。
    assert_eq!(
        burst_formats_for(all, MapMode::None, Some(FinalDomain::Hdr)),
        all
    );
    // SDR 域（或未勾 HDR 容器）→ 仅 PNG，不凭空产出 HDR 文件。
    let png_only = SaveFormats { png: true, jxr: false, tiff: false };
    assert_eq!(
        burst_formats_for(all, MapMode::None, Some(FinalDomain::Sdr)),
        png_only
    );
    assert_eq!(
        burst_formats_for(png_only, MapMode::None, Some(FinalDomain::Hdr)),
        png_only
    );
}
