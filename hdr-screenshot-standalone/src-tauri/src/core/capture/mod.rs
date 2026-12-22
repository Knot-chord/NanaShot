//! 捕获引擎：三级降级（WGC FP16 → DXGI → GDI）内部完成，返回值记录实际后端。
//!
//! 接口契约：`capture_screen(monitor, policy) -> Result<CapturedFrame, CaptureError>`
//! - 全黑帧返回显式变体供上层提示；授权失败走"先捕后补"重试（§B1c WGC 接入时落地）
//! - 帧域统一：线性 scRGB FP16（见 types.rs），阶段 C 的色调映射/编码直接在此域工作
//!
//! 落地进度：B1a=GDI 兜底；B1b=DXGI；B1c=WGC FP16 + 授权缓存（本目录全部落地）。

pub mod dxgi;
pub mod gdi;
pub mod wgc;

use std::sync::Mutex;

use crate::core::sys::monitors::MonitorInfo;
use crate::core::types::{CaptureError, CapturedFrame};

/// 抓帧时刻单调时钟 µs（DXGI/GDI 兜底 & WGC SystemRelativeTime 读取失败时用）。
/// 进程启动为纪元——引擎只用同会话内差值 Δt，纪元无关；WGC 帧优先用
/// SystemRelativeTime（真实抓帧时刻、QPC 基准）。时间戳生成归属 core/capture（层级纪律）。
pub fn monotonic_micros() -> u64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let t0 = T0.get_or_init(std::time::Instant::now);
    t0.elapsed().as_micros() as u64
}

/// 捕获策略（B5 起逐项生效：指针显示/延迟等设置项的入口）。
#[derive(Debug, Clone, Copy, Default)]
pub struct CapturePolicy {
    /// 是否绘制鼠标指针（设置项"显示鼠标指针"，默认关）
    pub include_cursor: bool,
    /// 允许用会话保留的「最近帧」兜底（2026-10-01 静止屏抓帧慢根治）。
    /// P6 ① 后：显示器会话只常驻 latest 一帧（池 2），它由 WGC 按桌面刷新节律
    /// 持续换新——latest 在位时两条路径都零等待，「静止屏」不再需要第二张兜底帧。
    /// 本标志保留为语义开关（latest 空缺时的等待策略仍由 capture_fast 统一处理），
    /// 连拍静止屏取帧用（burst.rs），默认 false。
    pub allow_stale: bool,
}

/// 捕获一屏（三级降级调度）。
/// 禁止无声降级：每次实际落点写入 `CapturedFrame.backend`，降级事件打日志标记。
pub fn capture_screen(
    monitor: &MonitorInfo,
    policy: &CapturePolicy,
) -> Result<CapturedFrame, CaptureError> {
    if monitor.rect.width <= 0 || monitor.rect.height <= 0 {
        return Err(CaptureError::MonitorUnavailable);
    }
    // 三级降级：WGC FP16（首选，HDR 唯一来源）→ DXGI → GDI
    match wgc::capture(monitor, policy) {
        Ok(frame) => return finalize(frame),
        Err(err) => crate::nlog!("[capture] WGC 不可用（{err:?}），降级 DXGI"),
    }
    match dxgi::capture(monitor, policy) {
        Ok(frame) => return finalize(frame),
        Err(err) => crate::nlog!("[capture] DXGI 不可用（{err:?}），降级 GDI"),
    }
    let frame = gdi::capture(monitor, policy)?;
    finalize(frame)
}

/// 窗口捕获（窗口模式成品图用）：WGC CreateForWindow 捕获窗口自身内容（不受
/// 遮挡影响 + 帧小性能好），无降级后端（DXGI/GDI 无窗口捕获能力）——失败由
/// 上层（快照裁剪）兜底，禁止静默交付黑帧（finalize 出口统一质检）。
pub fn capture_window(hwnd: isize, dpi_scale: f64) -> Result<CapturedFrame, CaptureError> {
    finalize(wgc::capture_window(hwnd, dpi_scale)?)
}

/// hover 预热窗口捕获会话（窗口模式性能，2026-08-31）：确认前建好 WGC 会话，
/// 点击确认时直接读帧。失败静默（确认路径再走 capture_window 懒建）。
pub fn prewarm_window_session(hwnd: isize) {
    wgc::prewarm_window_session(hwnd);
}

/// D48：设置层同步抓帧光标策略（启动与设置更新调用）——WGC 会话按用户真实策略
/// 建流，避免唤醒时因「会话 cursor=true ≠ 设置 false」丢弃 latest 等次帧（静止屏
/// 无新帧 → 150ms 超时 → 降级 DXGI）。抓帧语义不变：策略仍随 CapturedFrame 实际
/// 光标态生效（capture_fast 继续按策略动态切换/校验）。
pub fn set_cursor_policy(include_cursor: bool) {
    wgc::set_cursor_policy(include_cursor);
}

/// 全局捕获预热互斥（2026-09-01 批 C）：启动 prewarm 与会话期 prewarm 串行——
/// 两者都建 WGC 常驻会话，并发重复建池竞争 DWM（资源调度原则）。
/// 唤起捕获不持此锁：捕获优先，prewarm 排队等待（WGC 会话池内部自带同步）。
pub static PREWARM_MUTEX: Mutex<()> = Mutex::new(());

/// 预热全部显示器捕获会话（热键唤起性能，2026-08-31 第三轮优化，使用场景
/// 角度）：常驻会话池跨会话保留——本会话交互期后台建好各屏 WGC 会话，下次
/// 热键唤起直接读帧（省首次建池+建会话+等首帧的 30~150ms）。失败静默
/// （唤起路径再走 capture_screen 懒建，双保险）。
///
/// P1-b（2026-12-14）：本函数只**建/复用会话**，不再让捕获流常驻——空闲期由
/// `run_prewarm_controller` 停流 + 每 N ms 间歇刷新（见 wgc 侧策略注释）。
/// 接口与语义不变：唤起时 capture_screen 起流取新帧，调用方无感。
pub fn prewarm_monitor_sessions() {
    let _guard = PREWARM_MUTEX.lock().unwrap();
    let mons = crate::core::sys::monitors::enumerate();
    for m in &mons {
        wgc::prewarm_monitor_session(m);
    }
}

/// 外接显卡/显示适配器热插拔信号（WM_DEVICECHANGE）：立即丢弃全部 WGC 缓存，
/// 避免 HMONITOR/矩形未变但 GPU 输出适配器已切换时继续使用旧设备。
pub fn invalidate_capture_caches(reason: &str) {
    wgc::invalidate_all_capture_caches(reason);
}

/// 降频预热控制器（P1-b，用户裁定 B「降频预热」）：常驻线程入口，**阻塞运行**，
/// 由壳层 setup 的 prewarm 线程承载（不可在主/UI 线程调用）。
///
/// 语义：租约期内保持流运行（交互/连拍/滚动取帧零额外延迟）；租约过期停流
/// （待机 dwm 回到基线）；每 N ms 一次「起流→取一帧→停流」间歇刷新（保持会话
/// 热态/自检）。N 与租约阈值由 wgc 侧读环境变量（NLS_WGC_PREWARM_REFRESH_MS /
/// NLS_WGC_IDLE_STOP_MS，默认 3000 / 800 ms；N=0 = 关闭间歇刷新）。
pub fn run_prewarm_controller() {
    wgc::run_prewarm_controller();
}

/// 出口统一质检：全黑帧显式上报（WGC 授权竞态/DRM 遮挡会产出全黑，禁止静默交付）。
fn finalize(frame: CapturedFrame) -> Result<CapturedFrame, CaptureError> {
    if is_black_frame(&frame) {
        return Err(CaptureError::BlackFrame(frame.backend));
    }
    // 帧域指纹取证（问题③ 2026-10-24）：三后端单点收口，非侵入
    log_domain_fingerprint(&frame);
    Ok(frame)
}

/// 等间隔采样线性 scRGB 帧的 peak（RGB 最大）/mean（Rec.709 luma）——域指纹
/// 取证共用（log_domain_fingerprint 节流版 + dxgi read_texture 内联版同口径）。
/// data 为 RGBA 线性 scRGB FP16（px*4 元素）；等间隔采样 ≤16384 点。
pub(crate) fn sample_peak_mean(data: &[half::f16], px: usize) -> (f32, f32) {
    if px == 0 {
        return (0.0, 0.0);
    }
    let step = (px / 16384).max(1);
    let mut peak = 0f32;
    let mut sum = 0f32;
    let mut n = 0usize;
    for i in (0..px).step_by(step) {
        let o = i * 4;
        let r = data[o].to_f32();
        let g = data[o + 1].to_f32();
        let b = data[o + 2].to_f32();
        peak = peak.max(r.max(g).max(b));
        sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
        n += 1;
    }
    if n == 0 {
        (0.0, 0.0)
    } else {
        (peak, sum / n as f32)
    }
}

/// 内容域矛盾峰值阈（问题三 C6 交叉校验）：全 SDR 拓扑下捕获帧为 0~1 归一域
/// （SDR 屏 capture 输出·peak ≤ 1.0）；peak 明显 > 此阈 = 帧实为 scRGB 绝对亮度域
/// （HDR 内容）而显示模式查询却为全 SDR → 物理矛盾（疑似显示重配瞬态·09:55 场景）。
/// 取 1.15 留 ≈1.0 边界余量（防 SDR 白点量化/采样噪声误报·与 C7 滞回同旨）。
const DOMAIN_PEAK_CONTRADICTION: f32 = 1.15;

/// 显示模式 × 内容峰值交叉校验（问题三 C6·纯函数可测）：any_display_hdr = 拓扑是否
/// 含 HDR 屏（读零延迟滞回缓存）；peak = 帧内容峰值。返回不一致的可观测描述（一致/
/// 无法判定 None）。内容峰值是「要不要 tonemap」的地面真相——显示全 SDR 但内容峰值
/// >1（scRGB/HDR 域）= 矛盾，映射决策以内容为准（显示模式仅决定阈值锚点）。
fn domain_mismatch(any_display_hdr: bool, peak: f32) -> Option<&'static str> {
    if !any_display_hdr && peak > DOMAIN_PEAK_CONTRADICTION {
        Some("显示模式=全SDR 但内容峰值>1（scRGB/HDR 域）——疑似显示重配瞬态·以内容为准")
    } else {
        None
    }
}

/// 帧域指纹（问题③取证 2026-10-24）：等间隔采样线性 scRGB 帧的 peak/mean，
/// 归因「炸过饱和」是否源于编码域混淆——正常 HDR 帧 peak≫1（B站4K 实测
/// 3~26×白点）；若 peak≤1 却观感炸 = 编码值被当线性处理（域混淆实锤），
/// 反之 peak≫1 = 帧域正常，问题在显示/合成端而非捕获端。节流 2s 一次防滚动刷屏。
fn log_domain_fingerprint(frame: &CapturedFrame) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    // 本进程首帧强制放行：LAST 初值 0 与 monotonic 进程纪元重合，wake 首帧常
    // 落在启动 2s 内被时间窗误吞（首次标志绕过）；节流仅约束滚动高频路径。
    static FIRST: AtomicBool = AtomicBool::new(true);
    let first = FIRST.swap(false, Ordering::Relaxed);
    let now = monotonic_micros();
    let last = LAST.load(Ordering::Relaxed);
    if !first && now.saturating_sub(last) < 2_000_000 {
        return; // 2s 内已打过：滚动高频路径静默，只留周期采样（首帧除外）
    }
    if LAST
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return; // 并发争用：让另一线程打，本帧跳过（指纹是观测非关键路径）
    }
    let px = (frame.width as usize) * (frame.height as usize);
    if px == 0 {
        return;
    }
    let (peak, mean) = sample_peak_mean(&frame.data, px);
    crate::nlog!(
        "[capture][域指纹] backend={:?} {}x{} peak={:.3} mean={:.4}（正常HDR peak≫1；≤1而观感炸=编码域混淆）",
        frame.backend,
        frame.width,
        frame.height,
        peak,
        mean
    );
    // 问题三 C6：显示模式（拓扑是否含 HDR 屏·读零延迟滞回缓存）× 内容峰值交叉校验——
    // 不一致落可观测告警（内容峰值是 tonemap 决策地面真相·显示模式仅定阈值锚点）。
    let any_hdr = crate::core::sys::monitors::enumerate()
        .iter()
        .any(|m| m.hdr.is_hdr);
    if let Some(msg) = domain_mismatch(any_hdr, peak) {
        crate::nlog_warn!("[capture][域校验] {msg}（peak={peak:.3}）");
    }
}

/// sRGB 8bit BGRA → 线性 scRGB FP16 RGBA（帧域统一的唯一定义处，GDI/DXGI 共用）。
pub(crate) fn bgra_to_linear_scrgb(bgra: &[u8]) -> Vec<half::f16> {
    let mut out = Vec::with_capacity(bgra.len());
    for px in bgra.chunks_exact(4) {
        out.push(half::f16::from_f32(srgb_to_linear(px[2]))); // R
        out.push(half::f16::from_f32(srgb_to_linear(px[1]))); // G
        out.push(half::f16::from_f32(srgb_to_linear(px[0]))); // B
        out.push(half::f16::from_f32(1.0)); // A
    }
    out
}

pub(crate) fn srgb_to_linear(v8: u8) -> f32 {
    let v = v8 as f32 / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// 全黑检测（等间隔采样 ≤65536 像素，口径沿用 §5.2 内容识别预算）。
pub fn is_black_frame(frame: &CapturedFrame) -> bool {
    let px_count = (frame.width as usize) * (frame.height as usize);
    if px_count == 0 {
        return true;
    }
    let step = (px_count / 65536).max(1);
    for i in (0..px_count).step_by(step) {
        let o = i * 4;
        if frame.data[o] > half::f16::ZERO
            || frame.data[o + 1] > half::f16::ZERO
            || frame.data[o + 2] > half::f16::ZERO
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::CaptureBackend;

    /// 问题三 C6：域交叉校验——显示全 SDR + 内容峰值>1 = 矛盾（告警）；含 HDR 屏
    /// 或峰值≤阈值 = 一致（None）。
    #[test]
    fn domain_cross_check_flags_sdr_display_hdr_content() {
        // 显示全 SDR（无 HDR 屏）但内容峰值 2.15（scRGB 域）→ 矛盾
        assert!(domain_mismatch(false, 2.15).is_some());
        // 显示全 SDR + 内容峰值 1.0（归一域·正常 SDR 内容）→ 一致
        assert!(domain_mismatch(false, 1.0).is_none());
        // 阈值边界内（1.15 下）不误报
        assert!(domain_mismatch(false, 1.1).is_none());
        // 拓扑含 HDR 屏 → peak>1 属正常（scRGB 绝对域）·不判矛盾
        assert!(domain_mismatch(true, 2.15).is_none());
        assert!(domain_mismatch(true, 26.0).is_none());
    }

    #[test]
    fn srgb_endpoints() {
        assert_eq!(srgb_to_linear(0), 0.0);
        assert!((srgb_to_linear(255) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn capture_policy_default_disables_stale() {
        // allow_stale 默认关：唤起快照/窗口确认抓帧行为零变化，
        // 仅连拍静止屏取帧（burst.rs）显式开启。
        let p = CapturePolicy::default();
        assert!(!p.allow_stale);
        assert!(!p.include_cursor);
    }

    #[test]
    fn bgra_channel_order_and_alpha() {
        // 红像素（BGRA = 00 00 FF xx）应落在 R 通道——通道级回归（彩色测试纪律）
        let f = bgra_to_linear_scrgb(&[0x00, 0x00, 0xFF, 0xFF]);
        assert_eq!(f.len(), 4);
        assert!((f[0].to_f32() - 1.0).abs() < 1e-3); // R=1
        assert!(f[1].to_f32() < 1e-4); // G=0
        assert!(f[2].to_f32() < 1e-4); // B=0
        assert_eq!(f[3].to_f32(), 1.0); // A
    }

    #[test]
    fn black_detection() {
        let frame = CapturedFrame {
            width: 2,
            height: 2,
            scale: 1.0,
            backend: CaptureBackend::Gdi,
            data: vec![half::f16::ZERO; 16],
            ts_micros: 0,
        };
        assert!(is_black_frame(&frame));
        let mut bright = frame.clone();
        bright.data[5] = half::f16::from_f32(0.5);
        assert!(!is_black_frame(&bright));
    }

    #[test]
    fn fp16_scrgb_passthrough_matches_frame_domain() {
        // HDR 路径零转换的语义锚点：>1.0 的 scRGB 值在帧域内保持原值（不做钳制）
        let v = half::f16::from_f32(4.0);
        assert_eq!(v.to_f32(), 4.0);
    }
}
