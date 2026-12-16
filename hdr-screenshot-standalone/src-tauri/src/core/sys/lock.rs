//! 关键共享状态锁等待观测（core 工具层）。
//!
//! 2026-09-29 实机死锁案（LATEST_FRAMES 同线程重入死锁）的取证盲区：业务线程
//! 永久卡死在 lock 上，日志无任何行，只能靠「行后戛然而止」反推。本观测在 lock
//! 返回后测等待耗时，>100ms 打 WARN，让「哪个锁先慢」直接可见。
//!
//! 分层纪律：本模块属 core（纯逻辑），不依赖 logger/tauri。告警出口由壳层在
//! 启动时注入（`set_warn_sink`），core 只负责测量与限流。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// 锁名常量（单点定义防拼写漂移；调用点 snapshot.rs / wgc.rs 引用）。
pub const LOCK_NAME_LATEST_FRAMES: &str = "LATEST_FRAMES";
pub const LOCK_NAME_WINDOW_FRAME_TAKE: &str = "WINDOW_FRAME_TAKE";
pub const LOCK_NAME_WINDOW_SESSION_CACHE: &str = "WINDOW_SESSION_CACHE";
pub const LOCK_NAME_MONITOR_SESSION_CACHE: &str = "MONITOR_SESSION_CACHE";
/// 取色器 mapped 复用缓存（1.5：最近显示链映射上下文）
pub const LOCK_NAME_REGION_MAPS: &str = "REGION_MAPS";

/// 慢锁告警出口（壳层注入：logger 初始化时注册）。
type WarnSink = fn(&'static str, Duration);
static WARN_SINK: OnceLock<WarnSink> = OnceLock::new();

/// 注册慢锁告警出口（幂等；须在 logger 就绪后调用）。
pub fn set_warn_sink(f: WarnSink) {
    let _ = WARN_SINK.set(f);
}

/// 限流基准（本模块自有，不依赖 logger 的 START）。
static START: OnceLock<Instant> = OnceLock::new();

/// 每桶上次 WARN 时刻（ms，START 单调基准）：同名锁 1s 限流窗口。
static LOCK_WARN_TS: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

/// 锁名 → 限流桶索引（0..=4；未知名走共享兜底桶 4）——分桶防「多锁同时慢」
/// 被全局单桶互吞：LATEST_FRAMES 卡死后其余锁级联慢，每锁独立 1s 窗口才能
/// 完整看到「哪个锁先慢」。
fn lock_bucket(name: &str) -> usize {
    match name {
        LOCK_NAME_LATEST_FRAMES => 0,
        LOCK_NAME_WINDOW_FRAME_TAKE => 1,
        LOCK_NAME_WINDOW_SESSION_CACHE => 2,
        LOCK_NAME_MONITOR_SESSION_CACHE => 3,
        LOCK_NAME_REGION_MAPS => 4,
        _ => 4,
    }
}

/// 带等待观测的 Mutex 加锁：中毒时取回内部值（与既有行为一致），
/// 等待 >100ms 经注入出口告警（按锁名 1s 限流）。热路径开销 ≈ 两次 Instant::now。
pub fn lock_with_watch<'a, T>(m: &'a Mutex<T>, name: &'static str) -> MutexGuard<'a, T> {
    let t0 = Instant::now();
    let guard = m.lock().unwrap_or_else(|e| e.into_inner());
    let dt = t0.elapsed();
    if dt > Duration::from_millis(100) {
        if let Some(sink) = WARN_SINK.get() {
            let idx = lock_bucket(name);
            let now_ms = START
                .get_or_init(Instant::now)
                .elapsed()
                .as_millis() as u64;
            let prev = LOCK_WARN_TS[idx].swap(now_ms, Ordering::Relaxed);
            if now_ms.saturating_sub(prev) >= 1000 {
                sink(name, dt);
            }
        }
    }
    guard
}
