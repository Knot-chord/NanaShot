//! 快照背景链（§B3，P0-INT-5 修复正式化）：
//! 热键瞬间逐屏并行捕获 → 虚拟桌面拼接 → 钳位 sRGB OETF → BGR8 → WIC JPEG → base64。
//!
//! 根因（POC 实证）：Chromium 系应用（bilibili 客户端等）有遮挡检测，被全屏
//! Overlay 覆盖时停绘视频区，透明层直透桌面会露黑。修复：show 前先抓全屏快照
//! 作 `<img>` 背景（Snipaste 同款），截图语义 = 热键瞬间所见。
//!
//! 性能预算（§5.2）：逐屏并行同步段 ≤1000ms（POC 双屏 866~962ms）；
//! JPEG 编码异步 ≤500ms（WIC 全分辨率 345ms；半分辨率方案已被 200% 缩放实测推翻）。
//! 任何一环失败都打日志并返回 Err（壳层降级纯透明层，防静默黑屏）。

use std::sync::{Arc, LazyLock, Mutex};

use crate::core::capture::{capture_screen, CapturePolicy};
use crate::core::encode;
use crate::core::hdr::filmic;
use crate::core::hdr::tonemap::{self, FrameKind, InvMap, ToneAdj};
use crate::core::config::ToneMapping;
use crate::core::sys::monitors::{enumerate, MonitorInfo};
use crate::core::types::{CapturedFrame, Rect};
use crate::core::sys::lock::{
    lock_with_watch, LOCK_NAME_LATEST_FRAMES, LOCK_NAME_REGION_MAPS, LOCK_NAME_WINDOW_FRAME_TAKE,
};

/// 本次会话捕获的原始帧（全屏并集，线性 scRGB FP16）：确认时从**原始帧**无损
/// 裁剪成品图（PNG），替代从 JPEG 快照裁剪（有损 + 模糊，用户要求：放大缩小
/// 时时刻保证清晰）。会话收口（dismiss_session_windows）时清空释放内存。
/// **Arc 共享**：确认裁剪只 O(1) 克隆指针——全量克隆原始帧（多屏 4K FP16 ≈
/// 数百 MB）是确认路径隐藏大坑（资源调度原则：大内存避免瞬时双份）。
/// 本次会话原始帧共享句柄（多屏 4K FP16 数百 MB，Arc 共享避免确认裁剪时全量克隆）
type LatestFrames = Arc<Vec<(Rect, CapturedFrame)>>;

static LATEST_FRAMES: LazyLock<Mutex<Option<LatestFrames>>> = LazyLock::new(|| Mutex::new(None));

/// 原始帧就绪门（2026-09-01 批 C）：轮询 LATEST_FRAMES（50ms 间隔）≤ 超时。
/// 单状态源设计：LATEST_FRAMES 本身就是门，免 AtomicBool 双状态在异常路径
/// 失同步（计划口径「就绪门 AtomicBool」的等价实现，无冗余状态）。
const FRAMES_READY_TIMEOUT_MS: u64 = 2000;

fn wait_latest_frames(timeout_ms: u64) -> Option<LatestFrames> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        if let Some(f) = lock_with_watch(&LATEST_FRAMES, LOCK_NAME_LATEST_FRAMES).clone() {
            return Some(f);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// 确认裁剪的 BGRA8 输出缓冲池（原神内存池思想迁移，2026-08-31）：全屏选区
/// 33MB 级缓冲每次确认都分配+memset 是端到端时长的隐藏大头（release 实测
/// 占总时长的可观比例）——池化后首次分配、后续复用容量（clear+resize 保留
/// capacity）。确认路径低频单发（confirming 防抖），锁无争用。
static BGRA_POOL: LazyLock<Mutex<Vec<u8>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// 存入本次会话原始帧（present 链路调用，帧已在手零拷贝 move）。
pub fn store_latest_frames(frames: Vec<(Rect, CapturedFrame)>) {
    // 排障 step 埋点（2026-09-29 缺口 4）：NAHIDA_LOG=debug 开闸可见——「进入」
    // 行在 lock 之前：死锁卡在 lock 上时「进入后无原始帧保留行」直接暴露卡点
    // （今日死锁案：两次热键重唤醒均卡死在此 lock，日志「定格完成」后戛然而止）。
    crate::nlog_debug!("[snapshot] store_latest_frames 进入: {} 屏", frames.len());
    let mut slot = lock_with_watch(&LATEST_FRAMES, LOCK_NAME_LATEST_FRAMES);
    let n = frames.len();
    let px: usize = frames
        .iter()
        .map(|(_, f)| f.width as usize * f.height as usize)
        .sum();
    *slot = Some(Arc::new(frames));
    // 无阻塞日志（本函数在捕获线程执行；统一走 logger 防管道阻塞）
    crate::nlog!(
        "[snapshot] 原始帧保留 {} 屏 {} MPix（FP16，会话期成品图无损裁剪源）",
        n,
        px / 1_000_000
    );
}

/// 清空本次会话原始帧（会话收口时调用，释放 ~100MB 级显存镜像）。
pub fn clear_latest_frames() {
    // 取色 mapped 缓存随原始帧同生命周期（InvMap 持帧统计参数，帧清则缓存无义）
    *lock_with_watch(&LAST_REGION_MAPS, LOCK_NAME_REGION_MAPS) = None;
    if lock_with_watch(&LATEST_FRAMES, LOCK_NAME_LATEST_FRAMES).take().is_some() {
        crate::nlog_key!("[snapshot] 会话收口，原始帧已释放");
    } else {
        // 负样本留痕（2026-09-29 缺口 3）：空 take 也打 debug——排障时
        // NAHIDA_LOG=debug 开闸可见（确认「清理调用发生过但帧已空」，如
        // 滚动收口清帧后的二次收口）。
        crate::nlog_debug!("[snapshot] 会话收口清理：原始帧已空（无可释放）");
    }
}

/// 窗口模式确认暂存（capture_window_png 主/回退路径成功时写入，下次确认覆盖，
/// 会话收口清空）：PNG 成品图（前端显示取回，确认时映射档的 WYSIWYG 预览）+
/// 同帧内缩 f16 帧（**保存/复制唯一的窗口帧源**——按 plan 映射档重建 PNG /
/// 域判定 / JXR·TIFF，与普通选区同一链；B1 起不再把暂存 PNG 当保存底图）。
/// Arc 共享：保存路径只 O(1) 克隆指针（窗口帧 f16 ~8MB 级，避免瞬时双份）。
pub struct WindowFrameTake {
    pub png: Vec<u8>,
    pub frame: Arc<CapturedFrame>,
    pub w: u32,
    pub h: u32,
    /// 映射模式（window_map_mode 结果，暂存自持）：取色 mapped 与成品图 PNG
    /// 同一实现同一参数（1.5）——不重算（窗口帧无屏块分派可反推）。
    pub(crate) mode: MapMode,
}

static WINDOW_FRAME_TAKE: LazyLock<Mutex<Option<WindowFrameTake>>> =
    LazyLock::new(|| Mutex::new(None));

/// 存窗口确认暂存（capture_window_png 内调用，主/回退路径成功时）。
pub(crate) fn store_window_take(png: Vec<u8>, frame: Arc<CapturedFrame>, w: u32, h: u32, mode: MapMode) {
    *lock_with_watch(&WINDOW_FRAME_TAKE, LOCK_NAME_WINDOW_FRAME_TAKE) =
        Some(WindowFrameTake { png, frame, w, h, mode });
}

/// 取窗口成品图 PNG 字节（克隆：前端显示取回，不取走——会话收口统一清空；
/// 保存/复制不读它，走 [`window_frame_take`] 的 raw f16 按 plan 重建）。
pub fn window_take_png() -> Option<Vec<u8>> {
    lock_with_watch(&WINDOW_FRAME_TAKE, LOCK_NAME_WINDOW_FRAME_TAKE)
        .as_ref()
        .map(|t| t.png.clone())
}

/// 取窗口内缩 f16 帧（Arc 指针克隆：JXR 底片编码用）。
pub fn window_frame_take() -> Option<(Arc<CapturedFrame>, u32, u32)> {
    lock_with_watch(&WINDOW_FRAME_TAKE, LOCK_NAME_WINDOW_FRAME_TAKE)
        .as_ref()
        .map(|t| (t.frame.clone(), t.w, t.h))
}

/// 清空窗口确认暂存（会话收口调用，释放窗口帧 f16 + PNG 字节）。
pub fn clear_window_take() {
    if lock_with_watch(&WINDOW_FRAME_TAKE, LOCK_NAME_WINDOW_FRAME_TAKE)
        .take()
        .is_some()
    {
        crate::nlog!("[snapshot] 会话收口，窗口帧暂存已释放");
    } else {
        // 负样本留痕（2026-09-29 缺口 3）：空 take 也打 debug（同上）。
        crate::nlog_debug!("[snapshot] 会话收口清理：窗口帧暂存已空（无可释放）");
    }
}

/// overlay 快照载荷（core 层纯数据；壳层加 cap_ms/encode_ms 后 emit）。
#[derive(Debug)]
pub struct Snapshot {
    /// 虚拟桌面尺寸（物理像素）与并集原点（负坐标屏存在时 < 0）
    pub virtual_rect: Rect,
    /// 全屏 scRGB 快照（唯一显示数据源）：f16 RGBA LE 字节流（8 字节/像素）
    /// + 宽高。显示链只有这一条——不存在 JPEG/SDR 回退管线。
    pub scrgb: (Vec<u8>, i32, i32),
}

/// 显示器信息跨线程包装：windows-rs 的 HMONITOR（*mut c_void）默认非 Send，
/// 但显示器句柄实为全系统有效的查询键（WGC CreateForMonitor 自由线程可用），
/// 显式声明安全后移入逐屏并行捕获线程。
struct SendMon(MonitorInfo);
unsafe impl Send for SendMon {}

impl SendMon {
    /// 方法调用整体捕获接收者：2024 edition 闭包捕获精化下，闭包内直接写 `m.0`
    /// 会按字段路径捕获内部非 Send 字段，绕过上方手工 Send 实现。
    fn info(&self) -> &MonitorInfo {
        &self.0
    }
}

/// 逐屏并行捕获干净帧（必须在 overlay show 之前调用：show 后 Chromium 系应用
/// 会因遮挡检测停绘，且 WGC 屏捕会把半透明叠层一起合成进去）。
/// 并行依据（#78）：各屏捕获会话相互独立，双屏串行 ~1500ms → 并行 866~962ms。
/// 任何一屏失败即整体失败（快照缺一屏会露洞，宁走透明层降级）。
/// include_cursor：overlay 背景快照 true（定格画面与所见一致）；窗口成品图
/// false（对齐 ShareX/Win11 默认语义：截图不带捕获瞬间的光标）。
pub fn capture_all_frames(include_cursor: bool) -> Result<Vec<(Rect, CapturedFrame)>, String> {
    let mons = enumerate();
    if mons.is_empty() {
        crate::nlog!("[snapshot] 未枚举到显示器");
        return Err("未枚举到显示器".into());
    }
    // 唤起快照要「点击时刻的新鲜画面」，allow_stale=false（不用最近帧兜底）。
    let policy = CapturePolicy { include_cursor, allow_stale: false };
    std::thread::scope(|s| {
        let handles: Vec<_> = mons
            .into_iter()
            .map(SendMon)
            .map(|m| {
                s.spawn(move || -> Result<(Rect, CapturedFrame), String> {
                    let info = m.info();
                    capture_screen(info, &policy)
                        .map(|f| (info.rect, f))
                        .map_err(|e| format!("显示器 {} ({}) 捕获失败: {e}", info.name, e))
                })
            })
            .collect();
        let mut frames = Vec::with_capacity(handles.len());
        for h in handles {
            match h.join() {
                Ok(Ok(f)) => frames.push(f),
                Ok(Err(e)) => {
                    crate::nlog!("[snapshot] {e}");
                    return Err(e);
                }
                Err(_) => {
                    crate::nlog!("[snapshot] 捕获线程异常退出");
                    return Err("捕获线程异常退出".into());
                }
            }
        }
        Ok(frames)
    })
}

/// 各屏帧 → 并集拼接（钳位 + sRGB OETF → BGR8）→ 全分辨率 JPEG 首帧。
///
/// 唤起即清晰（2026-09-02 用户裁定）：半分辨率首帧 + 后台 HD 替换的「渐进
/// 清晰」过渡观感奇怪（唤起时模糊→逐渐变清晰，内容难以识别）——改为 show
/// 前同步编码全分辨率 JPEG，首帧即完全清晰。代价：WIC 全分辨率编码
/// ~345ms@4K 并入同步段（预算放宽 ≤1500ms，见 §5.2）。
///
/// HDR 屏帧按设置档位色调映射（fix5 四档：自动/明亮/自然/自定义 EV，见
/// build_inv_map）；SDR 屏帧纯线性缩放。
///
/// 恒生成 scRGB 快照（**全环境**——纯 SDR 桌面同样直搬，DWM 输出级线性→
/// sRGB），并跳过 JPEG 垫底编码（统一显示层恒定开启，2026-10-07 用户裁定
/// 移除开关）。
pub fn build_snapshot(frames: &[(Rect, CapturedFrame)]) -> Result<Snapshot, String> {
    // 单一管线：scRGB FP16 是唯一显示数据源。无 JPEG/虚化降级——
    // 旧回退分支（stitch→WIC JPEG→blur）在 `snapshot_scrgb` 失败时同样必然
    // 失败（同一并集判据），属于不可达死路，已整体删除。
    let rects: Vec<Rect> = frames.iter().map(|(r, _)| *r).collect();
    let u = union_of(&rects).ok_or_else(|| {
        crate::nlog!("[snapshot] 并集矩形计算失败（空帧列表）");
        "空帧列表".to_string()
    })?;
    let scrgb = snapshot_scrgb(frames).ok_or_else(|| "scRGB 快照生成失败".to_string())?;
    Ok(Snapshot {
        virtual_rect: u,
        scrgb,
    })
}
/// 区域/帧映射模式（阶段 C 接入）：
/// - `Sdr`：SDR 屏捕获（线性 0~1 归一域）——OETF LUT 直出（旧路径）；
/// - `Hdr`：HDR 屏捕获（scRGB 绝对亮度域）——内容识别 + INV/PureSdr 自动选
///   路径后 OETF（色调映射四档：自动/明亮(+1EV)/自然(G3)/自定义 EV，
///   默认自动，总览 §13.4 裁定#6）。
///
/// 判定依据 = 显示器 HDR 状态（不是内容）：SDR 屏帧绝不能用 tone_map_pixel
/// （其内容在 0~1 归一域，套 INV 会按绝对亮度压暗 3 倍）。
#[derive(Clone)]
pub(crate) enum MapMode {
    Sdr,
    Hdr(InvMap),
}

/// 区域/全屏成品图（确认时调用）：从**原始帧**（LATEST_FRAMES）按并集物理矩形
/// 裁剪 → 线性 scRGB → sRGB → BGRA8 → 形状透明（rect/ellipse/free）→ PNG 字节。
/// 与快照 JPEG 完全解耦：无损、原始分辨率——滚轮放大到 100% 仍清晰（用户要求：
/// 放大缩小时刻保证清晰）。跨屏选区逐屏取交拼接；无原始帧（会话已收口）返回 Err。
/// free_pts：任意形状轨迹（并集物理坐标），形状透明判定用（非 free 形状传空）。
/// `override_screens`（D6）：唯一的逐屏映射入参——单屏即长度 1；像素链按屏
/// `mapped` 逐块应用，未命中屏回退内容识别（判定层）。
/// 返回 PNG 字节（命令层决定传输形态：base64 dataURL 或二进制 IPC）。
#[allow(clippy::too_many_arguments)] // 裁剪家族签名一致（与 crop_region_raw 对齐）
pub fn crop_region_png(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    adj: &ToneAdj,
    override_screens: Option<&[ScreenOverride]>,
) -> Result<Vec<u8>, String> {
    if w <= 0 || h <= 0 {
        return Err("选区尺寸非法".into());
    }
    let t0 = std::time::Instant::now();
    // 裁剪核心（线性 f16 + 形状透明）→ 逐屏分派映射 → BGRA8 → PNG（阶段 C）
    let raw = crop_region_raw(x, y, w, h, shape, free_pts)?;
    let t1 = std::time::Instant::now();
    // BGRA8 透明底（PNG 形状透明需要 alpha）：池化复用（原神内存池思想，
    // 2026-08-31——33MB 级缓冲每次确认分配+memset 是端到端时长的隐藏大头）
    // 池化复用但**不持锁做重活**：take 出池后在锁外映射/编码，完成（含错误）
    // 后按最大容量归还——锁只覆盖取/还两次 O(1)。
    let mut bgra = {
        let mut g = BGRA_POOL.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    };
    bgra.clear();
    bgra.resize(w as usize * h as usize * 4, 0);
    let mapped = region_tonemap_to_bgra8(&raw, x, y, &mut bgra, adj, None, override_screens)
        .and_then(|()| {
            let t2 = std::time::Instant::now();
            let png = encode::png_encode_bgra8(&bgra, w as u32, h as u32)?;
            let t3 = std::time::Instant::now();
            crate::nlog!(
                "[snapshot] crop_region_png {w}x{h} {shape}: 裁剪 {:?} + 映射转换 {:?} + 编码 {:?}（PNG {} KB）",
                t1.duration_since(t0),
                t2.duration_since(t1),
                t3.duration_since(t2),
                png.len() / 1024
            );
            Ok(png)
        });
    {
        let mut g = BGRA_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if g.capacity() < bgra.capacity() {
            *g = bgra;
        }
    }
    mapped
}

/// 全屏 scRGB 快照（统一显示层数据源，2026-09-06 根本重构）：
/// **全分辨率（1:1）**覆盖**所有屏并集**：HDR 屏区域 scRGB 原样直搬（真 HDR
/// 直出），SDR 屏区域同样原样直搬（SDR 屏捕获本就 0~1 显示参考域，DWM 在
/// SDR 屏自动线性→sRGB；此处若套映射会引入 sdr_white 回退 240 的压暗 3 倍
/// 陷阱）。压暗/模糊由 hdr_layer GPU 管线后处理（不修改本缓冲）。
/// **全环境生成**（2026-09-21 统一显示层裁定：压暗/虚化/滚动预览效果与格式
/// 无关，纯 SDR 桌面同样启动——SDR 捕获帧 0~1 线性域直搬，G10 swapchain 由
/// DWM 输出级转 sRGB，往返恒等；旧「无 HDR 屏返回 None」门控已删）。
pub fn snapshot_scrgb(frames: &[(Rect, CapturedFrame)]) -> Option<(Vec<u8>, i32, i32)> {
    let rects: Vec<Rect> = frames.iter().map(|(r, _)| *r).collect();
    let u = union_of(&rects)?;
    let pw = u.width.max(1) as usize;
    let ph = u.height.max(1) as usize;
    let t0 = std::time::Instant::now();
    let mut out = vec![0u8; pw * ph * 8]; // f16 RGBA = 8 字节/像素
    let threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4))
    .clamp(1, 8);
    let alpha_one = half::f16::from_f32(1.0).to_bits().to_le_bytes();
    // 逐帧块（帧矩形 = 屏矩形）：全分辨率 1:1 直搬（零 scale、零映射——
    // HDR 屏 scRGB 绝对亮度域原样直送 DWM；SDR 屏 0~1 显示参考域同样
    // 原样，由 DWM 在 SDR 屏做线性→sRGB）。
    // 每帧独立 thread::scope：同一 scope 内多帧 split 会因闭包持有 'scope
    // 借用而冲突（前一轮 part 未释放，下一帧无法再切）
    for (rect, frame) in frames {
        let fw = frame.width as usize;
        let fh = frame.height as usize;
        let x0 = (rect.x - u.x).max(0) as usize;
        let x1 = ((rect.x + rect.width - u.x) as usize).min(pw);
        let y0 = (rect.y - u.y).max(0) as usize;
        let y1 = ((rect.y + rect.height - u.y) as usize).min(ph);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        // 退化帧（0 尺寸）无源可填：跳过（该 rect 保留初值 alpha=0，属捕获失败极端场景）
        if fw == 0 || fh == 0 {
            crate::nlog!(
                "[snapshot][覆盖缺口] rect={}x{} 帧尺寸退化 0，无法填充（跳过）",
                rect.width, rect.height
            );
            continue;
        }
        // 覆盖缺口取证（问题③ 2026-10-24）：帧尺寸 ≠ monitor rect 尺寸 → 短帧。
        // 旧 `sy>=frame.height||sx>=fw → continue` 漏写 → out 保留初值 alpha=0 =
        // 透明带（概率取决于哪屏/哪后端出短帧）。下方 clamp 边缘填充消除透明带，
        // 此日志归因成因（复现后裁定短帧根因：哪屏/哪后端/尺寸差多少）。
        if (rect.width as usize, rect.height as usize) != (fw, fh) {
            crate::nlog!(
                "[snapshot][覆盖缺口] rect={}x{} 帧={}x{}（短帧边缘填充，透明带已消除）",
                rect.width, rect.height, fw, fh
            );
        }
        let rows = y1 - y0;
        let chunk = rows.div_ceil(threads);
        let src_data = &frame.data;
        std::thread::scope(|s| {
            let (_, rest) = out.split_at_mut(y0 * pw * 8);
            let mut out_part = rest;
            let mut row_block = 0usize;
            while row_block < rows {
                let n_rows = (row_block + chunk).min(rows) - row_block;
                let (part, rest) = out_part.split_at_mut(n_rows * pw * 8);
                out_part = rest;
                s.spawn(move || {
                    for i in 0..n_rows {
                        let py = y0 + row_block + i;
                        // clamp 源行到帧末行（短帧用边缘行填充，保证覆盖区 alpha=1）
                        let sy = ((u.y + py as i32 - rect.y).max(0) as usize).min(fh - 1);
                        for px in x0..x1 {
                            // clamp 源列到帧末列（短帧用边缘列填充）
                            let sx = ((u.x + px as i32 - rect.x).max(0) as usize).min(fw - 1);
                            let sp = (sy * fw + sx) * 4;
                            let d = (i * pw + px) * 8;
                            // scRGB 原样直搬（零转换）：RGB 三通道 f16 位模式拷贝，
                            // alpha 置 1（不透明背景）
                            part[d..d + 2].copy_from_slice(&src_data[sp].to_bits().to_le_bytes());
                            part[d + 2..d + 4].copy_from_slice(&src_data[sp + 1].to_bits().to_le_bytes());
                            part[d + 4..d + 6].copy_from_slice(&src_data[sp + 2].to_bits().to_le_bytes());
                            part[d + 6..d + 8].copy_from_slice(&alpha_one);
                        }
                    }
                });
                row_block += chunk;
            }
        });
    }
    crate::nlog!(
        "[snapshot] snapshot_scrgb {}x{}: scRGB 直搬 {:?}（f16 RGBA {} MB）",
        pw,
        ph,
        t0.elapsed(),
        out.len() / (1024 * 1024)
    );
    Some((out, pw as i32, ph as i32))
}

/// 区域/全屏成品图 BGRA8（剪贴板复制路径，C5）：裁剪核心 → 逐屏分派映射 →
/// BGRA8 透明底。与 crop_region_png 共用裁剪与映射，仅编码环节分叉
/// （PNG 编码 vs 剪贴板 DIBV5+PNG 双格式）。
/// `base_kind` 为整帧兜底判定 kind；用户覆盖只走 `override_screens` 逐屏列表。
#[allow(clippy::too_many_arguments)] // 裁剪家族签名一致（与 crop_region_raw 对齐）
pub fn crop_region_bgra8(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    adj: &ToneAdj,
    base_kind: Option<FrameKind>,
    override_screens: Option<&[ScreenOverride]>,
) -> Result<Vec<u8>, String> {
    if w <= 0 || h <= 0 {
        return Err("选区尺寸非法".into());
    }
    let raw = crop_region_raw(x, y, w, h, shape, free_pts)?;
    let mut bgra = vec![0u8; w as usize * h as usize * 4];
    region_tonemap_to_bgra8(&raw, x, y, &mut bgra, adj, base_kind, override_screens)?;
    Ok(bgra)
}

/// 选区裁剪核心（阶段 C 保存管线与显示路径共用）：从**原始帧**（LATEST_FRAMES，
/// 线性 scRGB FP16）按并集物理矩形裁剪为单帧（跨屏选区逐屏取交拼接）+ 形状透明
/// （ellipse/free 外 alpha 0 且 RGB 清零——PNG straight alpha 下 alpha=0 的 RGB 是
/// 未定义值，清零后 Sub 滤波差分更小，压缩快 40%，release 实测 2026-08-31）。
/// 返回值 = 线性 scRGB 原始域：JXR 直接编码；PNG（显示/保存）经
/// region_tonemap_to_bgra8 / region_tonemap_to_linear 逐屏分派映射。
pub fn crop_region_raw(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
) -> Result<CapturedFrame, String> {
    if w <= 0 || h <= 0 {
        return Err("选区尺寸非法".into());
    }
    // 排障 step 埋点（2026-09-29 缺口 4）：NAHIDA_LOG=debug 开闸可见——进入/退出
    // 配对用于定位确认裁剪链路的卡死点（今日死锁案的取证盲区：本函数卡死在
    // lock 上时日志无任何行，只能靠「行后戛然而止」反推）。
    let t_enter = std::time::Instant::now();
    crate::nlog_debug!(
        "[snapshot] crop_region_raw 进入: x={x} y={y} w={w} h={h} shape={shape}"
    );
    // 就绪门：确认命令在 present 链路（FP16 前置）完成后才可能到达，正常路径
    // LATEST_FRAMES 已就位零等待；仅极端异常（确认先于捕获完成）时轮询 ≤2s，
    // 仍超时直接报错（无 8-bit 降级源——双阶段与 fast fallback 已退役）。
    // ⚠ 守卫必须先释放再 match（2026-09-29 实机死锁根治）：match 判别式的
    // 临时 MutexGuard 生命周期延长到整个 match 结束——None 分支内
    // wait_latest_frames 对同一把非重入锁二次 lock = 同线程永久死锁，
    // 锁被永久持有后快照 store/收口 clear 全部级联阻塞（历史实机：收口清帧后
    // 标记界面切模式 → hdrplace 死锁 → 热键重唤醒全被互斥吞 → 杀进程）。
    let cached = lock_with_watch(&LATEST_FRAMES, LOCK_NAME_LATEST_FRAMES).clone();
    let frames = match cached {
        Some(f) => f,
        None => {
            crate::nlog_warn!(
                "[snapshot] 原始帧缺失（会话未捕获/已收口或滚动收口未回填），轮询就绪门 ≤{}ms",
                FRAMES_READY_TIMEOUT_MS
            );
            wait_latest_frames(FRAMES_READY_TIMEOUT_MS)
                .ok_or_else(|| "无原始帧（会话未捕获或已结束）".to_string())?
        }
    };
    let (fw, fh) = (w as usize, h as usize);
    // 线性 f16 透明底（形状外 alpha 0 + RGB 0）
    let mut raw = vec![half::f16::ZERO; fw * fh * 4];
    // 跨屏选区：逐帧与选区求交，交区域从帧拷贝到输出对应位置（f16 memcpy 级，
    // 开销 = 选区大小，窗口/区域模式 ms 级）
    // 跨屏几何取证（2026-10-24 透明带案）：仅当选区 intersect ≥2 屏时汇总每屏
    // rect/帧尺寸/交集/拷贝行数，供实机复现后裁定垂直错位根因（H1 帧高≠rect 高
    // / H2 坐标空间不一致 / H3 显示端）。
    let mut xgeom: Vec<String> = Vec::new();
    for (rect, frame) in frames.iter() {
        let ix0 = x.max(rect.x);
        let iy0 = y.max(rect.y);
        let ix1 = (x + w).min(rect.x + rect.width);
        let iy1 = (y + h).min(rect.y + rect.height);
        if ix1 <= ix0 || iy1 <= iy0 {
            continue;
        }
        let fw_ = (ix1 - ix0) as usize;
        let fh_ = (iy1 - iy0) as usize;
        xgeom.push(format!(
            "rect=({},{},{}x{}) frame={}x{} 交=({},{})-({},{}) 拷={}x{} 帧高{}rect高{}",
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            frame.width,
            frame.height,
            ix0,
            iy0,
            ix1,
            iy1,
            fw_,
            fh_,
            frame.height,
            if frame.height as i32 == rect.height { "==" } else { "!=" }
        ));
        let (sx, sy) = ((ix0 - rect.x) as usize, (iy0 - rect.y) as usize);
        let (dx, dy) = ((ix0 - x) as usize, (iy0 - y) as usize);
        // 源索引越界守卫（问题③ 2026-10-24）：交集按 rect 求，短帧（frame 尺寸 <
        // rect）时 sy+row 或 sx+fw_ 越界 → 源切片 OOB panic。行 clamp 到帧末行、
        // 列拷贝宽 clamp 到帧右边界（与 snapshot_scrgb 同口径），alpha 仍覆盖整
        // fw_ 宽 → 短帧未拷列填不透明黑，杜绝透明带。
        let (frame_w, frame_h) = (frame.width as usize, frame.height as usize);
        if frame_w == 0 || frame_h == 0 {
            continue; // 退化帧无源可拷（该交集保留透明底，属捕获失败极端场景）
        }
        for row in 0..fh_ {
            let src_y = (sy + row).min(frame_h - 1);
            let copy_w = fw_.min(frame_w.saturating_sub(sx));
            let d = ((dy + row) * fw + dx) * 4;
            if copy_w > 0 {
                let s = (src_y * frame_w + sx) * 4;
                raw[d..d + copy_w * 4].copy_from_slice(&frame.data[s..s + copy_w * 4]);
            }
            // alpha 强制 1（2026-09-01 修复「PNG 透明、HDR 屏部分透明」）：
            // WGC 合成帧的 alpha 通道未定义（HDR 屏常为 0）——直拷会把
            // 源帧 alpha 带进成品图：16-bit PNG 保存（encode_png 直写源 alpha）
            // 与 PQ 预览（alpha<=0 视为形状外跳过）整块透明/空洞。
            // alpha 语义的唯一来源是形状透明（ellipse/free 后续置 0），
            // rect 截图恒不透明。覆盖整 fw_ 宽：短帧未拷列也置不透明。
            for c in (0..fw_ * 4).step_by(4) {
                raw[d + c + 3] = half::f16::ONE;
            }
        }
    }
    if xgeom.len() >= 2 {
        crate::nlog!(
            "[snapshot][跨屏几何] 选区=({x},{y},{w}x{h}) 屏数={} ｜ {}",
            xgeom.len(),
            xgeom.join(" ｜ ")
        );
    }
    // 形状透明（S2）：与显示层**同一遮罩真源** `core::mask::MaskSpec`——
    // 显示层把该 spec 光栅化成覆盖率纹理供压暗/亮区采样；保存裁剪用同一 spec 的
    // 同一区间规则按像素中心置透明（二值语义不变：形状外 alpha=0 且 RGB 清零）。
    // 删除原「ellipse 逐像素 + free 扫描线」两段各自实现。
    // 2026-10-05 k5 单源化：free_pts 已是前端唯一几何源产出的细分折线
    // （freeSimpPhys 控制点 → 循环 Catmull-Rom 8 点/段，与绿框曲线同公式
    // 同控制点），后端零几何算法——直接转输出图坐标。
    let shape_mask = if shape == "ellipse" {
        Some(crate::core::mask::MaskSpec::ellipse(Rect {
            x: 0,
            y: 0,
            width: fw as i32,
            height: fh as i32,
        }))
    } else if shape == "free" && free_pts.len() >= 3 {
        Some(crate::core::mask::MaskSpec::free(
            Rect {
                x: 0,
                y: 0,
                width: fw as i32,
                height: fh as i32,
            },
            free_pts
                .iter()
                .map(|(px, py)| [(*px - x) as f32, (*py - y) as f32])
                .collect(),
        ))
    } else {
        None
    };
    if let Some(mask) = shape_mask {
        mask.apply_binary_alpha_f16(&mut raw, fw, fh);
    }
    crate::nlog_debug!(
        "[snapshot] crop_region_raw 退出: {w}x{h} 耗时 {:?}",
        t_enter.elapsed()
    );
    Ok(CapturedFrame {
        width: w as u32,
        height: h as u32,
        scale: 1.0,
        backend: crate::core::types::CaptureBackend::Wgc,
        data: raw,
        // 快照重组帧（非滚动拼接路径）：抓帧瞬间单调时钟戳（信息性）
        ts_micros: crate::core::capture::monotonic_micros(),
    })
}

/// 从拼接帧提取子矩形为连续 f16 缓冲（跨屏块统计用，行 memcpy 级）。
/// 坐标 clamp 到帧内，退化（宽/高 ≤0）返回 None。调用方保证仅在块未覆盖
/// 全帧时调用（全覆盖直接借用原帧零拷贝）。
pub(crate) fn extract_block_f16(data: &[half::f16], fw: usize, rx: usize, ry: usize, rw: usize, rh: usize) -> Option<Vec<half::f16>> {
    if rw == 0 || rh == 0 || ry >= data.len() / (fw * 4).max(1) {
        return None;
    }
    let rh = rh.min(data.len() / (fw * 4).max(1) - ry);
    let rw = rw.min(fw.saturating_sub(rx));
    let mut out = Vec::with_capacity(rw * rh * 4);
    for row in 0..rh {
        let s = ((ry + row) * fw + rx) * 4;
        out.extend_from_slice(&data[s..s + rw * 4]);
    }
    Some(out)
}

/// 逐屏映射覆盖（跨屏手动分屏设置·定稿 §10.2/§14.2）：按屏矩形原点键控
/// （顺序无关，最稳）。mapped 语义：Some(true)=全映射(Hdr)/Some(false)=全不映射
/// (PureSdr)/None=该屏不覆盖走判定。仅对该屏内容为 HDR 的块生效（SDR 屏块恒
/// 直通，覆盖无意义）；查不到对应屏则回退整帧 fallback_kind（无逐屏列表时
/// 完全走判定链，零回归）。**D6**：单屏也是长度 1 的列表，不再有整帧单值路径。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenOverride {
    pub mon_x: i32,
    pub mon_y: i32,
    pub mapped: Option<bool>,
    /// 该 HDR 屏是否走「部分映射」（掩膜治理）：true = 底图先按 mapped 整片映射，
    /// 再由 `tonemap_partial_masked` 把掩膜外覆写为直通；false = 整片按 mapped（全映射/全不映射）。
    /// 仅 `tonemap_partial_masked` 消费本标志（逐屏 carve 门控）；`selection_blocks`/取色器忽略。
    /// 跨屏逐屏部分映射合并（2026-11-07）新增，`serde(default)` 保证旧调用/单屏零回归。
    #[serde(default)]
    pub partial: bool,
}

/// 选区与各屏的交块（并集坐标 + 映射模式）：跨屏选区（HDR 屏 + SDR 屏）时每块按
/// 所在屏分派——同一选区可能同时含 scRGB 绝对亮度域与归一域内容，映射必须逐块。
/// override 逐屏（定稿 10.x 4.1；D6 后唯一入口）：用户覆盖仅 HDR 屏块生效
/// （SDR 屏 0~1 域映射语义不适用，恒直拷）。overrides（跨屏逐屏覆盖）：HDR 块
/// 按所属屏矩形原点查表得逐屏 mapped，查不到回退 fallback_kind。
#[allow(clippy::too_many_arguments)] // 块级映射家族签名一致（切片参 + 逐屏 overrides·显示/导出两链共用）
fn selection_blocks(
    data: &[half::f16],
    frame_w: u32,
    frame_h: u32,
    x: i32,
    y: i32,
    adj: &ToneAdj,
    fallback_kind: Option<FrameKind>,
    overrides: Option<&[ScreenOverride]>,
    mut effective: Option<&mut Vec<ScreenOverride>>,
) -> Vec<(Rect, MapMode)> {
    let mons = enumerate();
    let mut blocks = Vec::new();
    let fw = frame_w as usize;
    let fh = frame_h as usize;
    for m in &mons {
        let ix0 = x.max(m.rect.x);
        let iy0 = y.max(m.rect.y);
        let ix1 = (x + frame_w as i32).min(m.rect.x + m.rect.width);
        let iy1 = (y + frame_h as i32).min(m.rect.y + m.rect.height);
        if ix1 > ix0 && iy1 > iy0 {
            // HDR 块统计范围收窄到本屏块（2026-10-25 问题③终裁落地：用户裁定
            // 「色彩分屏幕，各自管线处理后简单拼合」）：旧实现用整张拼接帧跑
            // detect——跨屏选区时 SDR 屏归一域内容 + 短帧黑填充污染内容识别
            // （white_ref p99/peak/kind 全帧混合）= HDR 块映射参数被拉偏、拼合
            // 两侧色差根因。块覆盖全帧（单屏常见路径）零拷贝直通不变；否则
            // 提取子矩形后统计（行 memcpy 级，仅保存/显示链一次性成本）。
            let mode = if m.hdr.is_hdr {
                let (rx, ry) = ((ix0 - x) as usize, (iy0 - y) as usize);
                let (rw, rh) = ((ix1 - ix0) as usize, (iy1 - iy0) as usize);
                let block_owned = if rx == 0 && ry == 0 && rw == fw && rh == fh {
                    None
                } else {
                    extract_block_f16(data, fw, rx, ry, rw, rh)
                };
                let stat_data: &[half::f16] = block_owned.as_deref().unwrap_or(data);
                // 逐屏覆盖优先（跨屏手动分屏）：按本屏矩形原点查表 → mapped 解析
                // 为 FrameKind；查不到/未覆盖回退整帧 fallback_kind（无列表时走判定）。
                let hit = overrides.and_then(|ov| {
                    ov.iter()
                        .find(|o| o.mon_x == m.rect.x && o.mon_y == m.rect.y)
                });
                let block_kind = hit
                    .and_then(|o| crate::core::save::mapped_to_kind(o.mapped))
                    .or(fallback_kind);
                // 「跨屏改屏幕N映射无反应」可观测点（2026-10-28）：区分三种静默——
                // ①键没匹配上（屏矩形原点变了：DPI 变化/主副屏调换）②发的是
                // mapped=null（不覆盖）③覆盖生效但目标 kind 与判定同值（像素不变）。
                if overrides.is_some() {
                    crate::nlog!(
                        "[map] 屏块({},{}) {}x{} HDR屏 覆盖={} block_kind={} 整帧兜底={}",
                        m.rect.x,
                        m.rect.y,
                        ix1 - ix0,
                        iy1 - iy0,
                        match hit {
                            Some(o) => match o.mapped {
                                Some(true) => "命中 mapped=true(映射)",
                                Some(false) => "命中 mapped=false(直通)",
                                None => "命中 mapped=null(不覆盖)",
                            },
                            None => "未命中(屏原点不匹配)",
                        },
                        block_kind.map(|k| k.desc()).unwrap_or("走判定"),
                        fallback_kind.map(|k| k.desc()).unwrap_or("无"),
                    );
                }
                let mapped_mode = MapMode::Hdr(tonemap::build_inv_map(
                    stat_data,
                    m.hdr.sdr_white_nits,
                    adj,
                    crate::core::hdr::detect::hdr_peak_nits(&m.hdr),
                    block_kind,
                ));
                // D50：记录本屏块**实际生效**的映射决定（判定/覆盖收敛后的 kind），
                // 供显示链做「同一有效映射」去重（早期无覆盖的放置与随后同义覆盖
                // 的 remap 不再重复识别+上传）。只读不改变任何映射语义。
                if let Some(eff) = effective.as_deref_mut() {
                    if let MapMode::Hdr(ref map) = mapped_mode {
                        eff.push(ScreenOverride {
                            mon_x: m.rect.x,
                            mon_y: m.rect.y,
                            mapped: Some(matches!(map.kind, FrameKind::Hdr)),
                            partial: false,
                        });
                    }
                }
                mapped_mode
            } else {
                // SDR 屏块归一域恒直拷（覆盖对该屏无效）——有覆盖时也留一条可观测
                // 日志，避免用户对 SDR 屏改映射（UI 已置灰，理论上不会）后找不到原因。
                if overrides.is_some() {
                    crate::nlog!(
                        "[map] 屏块({},{}) {}x{} SDR屏 → 恒直拷（逐屏覆盖对该屏无效）",
                        m.rect.x,
                        m.rect.y,
                        ix1 - ix0,
                        iy1 - iy0,
                    );
                }
                if let Some(eff) = effective.as_deref_mut() {
                    eff.push(ScreenOverride {
                        mon_x: m.rect.x,
                        mon_y: m.rect.y,
                        mapped: Some(false),
                        partial: false,
                    });
                }
                MapMode::Sdr
            };
            blocks.push((
                Rect {
                    x: ix0,
                    y: iy0,
                    width: ix1 - ix0,
                    height: iy1 - iy0,
                },
                mode,
            ));
        }
    }
    // D50：有效映射列表按 Windows 显示器编号升序（与前端逐屏列表/region_resolve
    // 同序），逐屏列表去重键可直接比较。
    if let Some(eff) = effective {
        let all = enumerate();
        eff.sort_by_key(|o| {
            all.iter()
                .find(|m| m.rect.x == o.mon_x && m.rect.y == o.mon_y)
                .map(|m| m.display_num().max(1))
                .unwrap_or(0)
        });
    }
    // 取色 mapped 复用缓存更新（1.5）：本次显示链映射上下文（每屏块 MapMode）——
    // 取色命令复用，与显示 PNG 同一实现同一参数（region_masked_png 的 mask 语义
    // 不在此缓存，由命令入参 shapes 单像素判定）。x/y/frame_w/frame_h 不再入缓存：
    // 显示帧可能只是选区的一部分，取色坐标以选区原点换算（见 sample_pixel）。
    *lock_with_watch(&LAST_REGION_MAPS, LOCK_NAME_REGION_MAPS) = Some(RegionMapCache {
        blocks: blocks.clone(),
    });
    blocks
}

/// 取色器采样结果（1.5 命令契约，定稿 13.3）：raw = FP16 scRGB 线性全值
/// （1.0 = 80 nits SDR 白，>1 为 HDR 亮度语义）；mapped = 单像素复用显示链
/// 映射的 sRGB 编码 0~1（所见即所得——与显示 PNG 同一实现同一参数）。
#[derive(serde::Serialize, Clone)]
pub struct SampleColor {
    pub raw: [f32; 3],
    pub mapped: [f32; 3],
    /// 单点像素相对亮度（线性 scRGB，1.0 = 80 nits SDR 白）。
    pub luminance: f32,
    /// 该像素所属屏的 Windows SDR 白点（nits）：显示亮度需除以 sdr_white/80。
    pub sdr_white_nits: f32,
}

/// Rec.709 相对亮度（scRGB 线性 RGB）。
fn relative_luminance(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// 取色器 mapped 复用缓存（1.5）：最近一次显示链映射构建上下文。
/// selection_blocks 是区域映射必经路径（crop_region_png 预览 / region_masked_png
/// 部分映射 / 保存链）——每次构建即更新，缓存恒与当前显示一致；单像素采样
/// 不现场重建映射（build_inv_map 恒全帧内容识别统计，重；复用同一 InvMap
/// 才与显示 PNG 逐位一致）。
///
/// 只留「每屏块 + 映射域」：显示帧原点/尺寸不再参与取色坐标换算（显示帧可能只是
/// 选区的一部分，越界判定改用选区原点），故不再缓存 x/y/w/h。
struct RegionMapCache {
    blocks: Vec<(Rect, MapMode)>,
}

static LAST_REGION_MAPS: LazyLock<Mutex<Option<RegionMapCache>>> =
    LazyLock::new(|| Mutex::new(None));

/// 取色器单像素采样（1.5，定稿 13.3）：读后端 FP16 帧指定像素，始终返回
/// raw（scRGB 线性全值）+ mapped（与显示链同一实现）。
/// mode：region/fullscreen = LATEST_FRAMES 并集坐标（x/y 为选区相对坐标，
/// sel_x/sel_y = 选区并集原点）；window = WINDOW_FRAME_TAKE 帧局部坐标
/// （暂存自持映射模式，无 mask）。
/// shapes = 部分映射区域（相对选区原点）：mapped 在映射区外按显示链直通
/// （HDR 屏块 k=80/sdr_white 缩放钳 1；SDR 屏块原值直拷，tonemap_partial_masked 同口径）。
/// 屏 SDR 白点（nits）：Hdr map 的 scale=80/sdr_white；Sdr 屏按 80 处理（取色亮度
/// 本身在 SDR 路径固定 1.0，不消费此值）。
fn map_sdr_white(ctx: &MapMode) -> f32 {
    match ctx {
        MapMode::Hdr(map) if map.scale > 1e-6 => 80.0 / map.scale,
        _ => 80.0,
    }
}

pub fn sample_pixel(
    mode: &str,
    sel_x: i32,
    sel_y: i32,
    x: i32,
    y: i32,
    shapes: &[crate::core::save::MaskShape],
) -> Result<SampleColor, String> {
    if mode == "window" {
        let take = lock_with_watch(&WINDOW_FRAME_TAKE, LOCK_NAME_WINDOW_FRAME_TAKE);
        let take = take.as_ref().ok_or("无窗口帧暂存（窗口未确认）")?;
        if x < 0 || y < 0 || x >= take.w as i32 || y >= take.h as i32 {
            return Err("采样点超出窗口帧".into());
        }
        let p = (y as usize * take.w as usize + x as usize) * 4;
        let raw = [
            take.frame.data[p].to_f32(),
            take.frame.data[p + 1].to_f32(),
            take.frame.data[p + 2].to_f32(),
        ];
        let mapped = map_pixel_ctx(&take.mode, None, raw);
        return Ok(SampleColor { raw, mapped, luminance: relative_luminance(raw), sdr_white_nits: map_sdr_white(&take.mode) });
    }
    if mode != "region" && mode != "fullscreen" {
        return Err(format!("不支持的采样模式: {mode}"));
    }
    // 选区相对坐标 → 并集全局坐标：**以选区原点为基准**（x/y 就是 crop 内坐标）。
    // 显示帧缓存（LAST_REGION_MAPS）只描述「显示链实际贴出去的那块」，它可能只是
    // 选区的一部分（跨屏被钳、完成态重新裁切），原点/尺寸都与 crop 不同——所以它
    // 只能用来取映射域，不能参与越界判定（旧实现拿它卡边界 → 图下半部分取色误报
    // 「采样点超出选区」，实测帧 1818x539 而取色点 y=641）。
    let gx = sel_x + x;
    let gy = sel_y + y;
    let cache = lock_with_watch(&LAST_REGION_MAPS, LOCK_NAME_REGION_MAPS);
    let cache = cache.as_ref().ok_or("无映射上下文（预览未渲染）")?;
    // 映射域：取包含该点的屏块；点若落在显示帧外（选区内但显示链没铺到），
    // 退化为距离最近的块（mapped 仅影响取色浮层的 SDR 色，不回写内容）。
    let ctx = cache
        .blocks
        .iter()
        .find(|(r, _)| gx >= r.x && gy >= r.y && gx < r.x + r.width && gy < r.y + r.height)
        .map(|(_, c)| c)
        .or_else(|| {
            cache
                .blocks
                .iter()
                .min_by_key(|(r, _)| {
                    let dx = (r.x - gx).max(gx - (r.x + r.width)).max(0) as i64;
                    let dy = (r.y - gy).max(gy - (r.y + r.height)).max(0) as i64;
                    dx * dx + dy * dy
                })
                .map(|(_, c)| c)
        })
        .ok_or("采样点不在任何屏")?;
    // raw：原始帧（并集坐标逐帧判定）
    let frames = lock_with_watch(&LATEST_FRAMES, LOCK_NAME_LATEST_FRAMES);
    let frames = frames.as_ref().ok_or("无原始帧（会话未捕获或已结束）")?;
    let mut raw = None;
    for (rect, frame) in frames.iter() {
        if gx >= rect.x && gy >= rect.y && gx < rect.x + rect.width && gy < rect.y + rect.height {
            let p = ((gy - rect.y) as usize * frame.width as usize + (gx - rect.x) as usize) * 4;
            raw = Some([
                frame.data[p].to_f32(),
                frame.data[p + 1].to_f32(),
                frame.data[p + 2].to_f32(),
            ]);
            break;
        }
    }
    let raw = raw.ok_or("采样点不在任何帧")?;
    // 部分映射态：映射区外直通（与显示链 tonemap_partial_masked 同口径）
    let masked = crate::core::save::mask_at(shapes, x, y);
    let mapped = map_pixel_ctx(ctx, Some(masked), raw);
    Ok(SampleColor { raw, mapped, luminance: relative_luminance(raw), sdr_white_nits: map_sdr_white(ctx) })
}

/// 单像素映射（1.5 与显示链同一实现）：Sdr = 原值 OETF 直出（LUT 同钳制语义）；
/// Hdr = 映射区 tone_map_pixel / 映射区外 k=scale×ev_gain 直通缩放钳 1 → OETF
/// （非映射区直通含 EV，与 tone_map_pixel PureSdr 分支统一，2026-10-14）。
fn map_pixel_ctx(ctx: &MapMode, masked: Option<bool>, raw: [f32; 3]) -> [f32; 3] {
    match ctx {
        MapMode::Sdr => [
            encode::oetf_srgb(raw[0]),
            encode::oetf_srgb(raw[1]),
            encode::oetf_srgb(raw[2]),
        ],
        MapMode::Hdr(map) => {
            if masked.unwrap_or(true) {
                let (r, g, b) = tonemap::tone_map_pixel(map, raw[0], raw[1], raw[2]);
                [
                    encode::oetf_srgb(r),
                    encode::oetf_srgb(g),
                    encode::oetf_srgb(b),
                ]
            } else {
                // 非映射区直通含 EV（与 tone_map_pixel PureSdr 分支 / 渲染路径
                // tonemap_partial_masked 统一——旧缺 ev_gain，2026-10-14 修复）
                [
                    encode::oetf_srgb(raw[0] * map.scale * map.ev_gain),
                    encode::oetf_srgb(raw[1] * map.scale * map.ev_gain),
                    encode::oetf_srgb(raw[2] * map.scale * map.ev_gain),
                ]
            }
        }
    }
}

/// 选区线性帧 → BGRA8（逐屏块分派：HDR 屏块内容识别 + INV/PureSdr，SDR 屏块
/// OETF 直出）。输出由调用方持有（BGRA_POOL 池化）。
pub(crate) fn region_tonemap_to_bgra8(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    bgra: &mut [u8],
    adj: &ToneAdj,
    fallback_kind: Option<FrameKind>,
    overrides: Option<&[ScreenOverride]>,
) -> Result<(), String> {
    let lut = srgb_oetf_lut_cached();
    let blocks = selection_blocks(
        &raw.data,
        raw.width,
        raw.height,
        x,
        y,
        adj,
        fallback_kind,
        overrides,
        None,
    );
    for (b, mode) in &blocks {
        linear_scrgb_to_bgra8_region(
            &raw.data,
            lut,
            bgra,
            raw.width as usize,
            (b.x - x) as usize,
            (b.y - y) as usize,
            b.width as usize,
            b.height as usize,
            raw.width as usize,
            (b.x - x) as usize,
            (b.y - y) as usize,
            mode.clone(),
        );
    }
    Ok(())
}

/// 选区线性帧 → 线性 SDR 0~1 FP16 切片版核心（逐屏块分派；SDR 屏块直拷、
/// HDR 屏块 INV/PureSdr 映射）。**显示链（build_mapped_display）与导出链
/// （region_tonemap_to_linear）共用同一实现**——从构造上杜绝两条链色彩口径
/// 分裂（2026-10-25 跨屏逐屏映射方案 §B）。data=选区帧切片、frame_w/h=选区
/// 尺寸、x/y=选区并集原点（定位各像素所属屏）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn map_blocks_to_linear(
    data: &[half::f16],
    frame_w: u32,
    frame_h: u32,
    x: i32,
    y: i32,
    adj: &ToneAdj,
    fallback_kind: Option<FrameKind>,
    overrides: Option<&[ScreenOverride]>,
) -> Vec<half::f16> {
    map_blocks_to_linear_ex(
        data,
        frame_w,
        frame_h,
        x,
        y,
        adj,
        fallback_kind,
        overrides,
        None,
    )
}

/// D50：同 `map_blocks_to_linear`，并输出逐屏**实际生效**的映射决定（`effective`，
/// 按 display_num 升序；含相交的 SDR 屏 mapped=false）。显示链据此登记去重键。
#[allow(clippy::too_many_arguments)]
pub(crate) fn map_blocks_to_linear_ex(
    data: &[half::f16],
    frame_w: u32,
    frame_h: u32,
    x: i32,
    y: i32,
    adj: &ToneAdj,
    fallback_kind: Option<FrameKind>,
    overrides: Option<&[ScreenOverride]>,
    effective: Option<&mut Vec<ScreenOverride>>,
) -> Vec<half::f16> {
    let mut out = vec![half::f16::ZERO; data.len()];
    let blocks = selection_blocks(
        data,
        frame_w,
        frame_h,
        x,
        y,
        adj,
        fallback_kind,
        overrides,
        effective,
    );
    let fw = frame_w as usize;
    for (b, mode) in &blocks {
        let (rx, ry) = ((b.x - x) as usize, (b.y - y) as usize);
        let (rw, rh) = (b.width as usize, b.height as usize);
        match mode {
            MapMode::Sdr => {
                // 直拷块（f16 行拷贝）
                for row in 0..rh {
                    let s = ((ry + row) * fw + rx) * 4;
                    let d = s;
                    out[d..d + rw * 4].copy_from_slice(&data[s..s + rw * 4]);
                }
            }
            MapMode::Hdr(map) => {
                if adj.mode == ToneMapping::Custom {
                    // Custom：ACES 拟合 + guided filter 局部暗部/高光（逐屏块）。
                    let mut block = vec![half::f16::ZERO; rw * rh * 4];
                    for row in 0..rh {
                        let s = ((ry + row) * fw + rx) * 4;
                        block[row * rw * 4..(row + 1) * rw * 4]
                            .copy_from_slice(&data[s..s + rw * 4]);
                    }
                    let mapped =
                        filmic::tonemap_custom_frame(&block, rw, rh, map.white_scale, adj);
                    for row in 0..rh {
                        let d = ((ry + row) * fw + rx) * 4;
                        out[d..d + rw * 4].copy_from_slice(&mapped[row * rw * 4..(row + 1) * rw * 4]);
                    }
                    continue;
                }
                // 行块并行映射（同整屏版逻辑，输出线性不 OETF）
                let threads = (std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4))
                .clamp(1, 8);
                let chunk = rh.div_ceil(threads);
                let map = map.clone();
                std::thread::scope(|s| {
                    for (row_block, out_part) in (0..rh)
                        .step_by(chunk)
                        .zip(out[ry * fw * 4..].chunks_mut(chunk * fw * 4))
                    {
                        let map = map.clone();
                        s.spawn(move || {
                            for i in 0..(row_block + chunk).min(rh) - row_block {
                                let row = row_block + i;
                                let base = (i * fw + rx) * 4;
                                for col in 0..rw {
                                    let p = ((ry + row) * fw + rx + col) * 4;
                                    let d = base + col * 4;
                                    let r = data[p].to_f32().max(0.0);
                                    let g = data[p + 1].to_f32().max(0.0);
                                    let b = data[p + 2].to_f32().max(0.0);
                                    let (ro, go, bo) = tonemap::tone_map_pixel(&map, r, g, b);
                                    out_part[d] = half::f16::from_f32(ro);
                                    out_part[d + 1] = half::f16::from_f32(go);
                                    out_part[d + 2] = half::f16::from_f32(bo);
                                    out_part[d + 3] = data[p + 3];
                                    // alpha 拷源（2026-09-02 修复「PNG HDR 屏部分透明」）：
                                    // out 初始 ZERO，HDR 块映射曾只写 RGB——形状内 alpha=0
                                    // → 16-bit PNG HDR 屏块整块透明。裁剪层（crop_region_raw）
                                    // 已把形状内强制 1、形状外置 0，此处直拷即两者兼得。
                                }
                            }
                        });
                    }
                });
            }
        }
    }
    out
}

/// 选区线性帧 → 线性 SDR 0~1 FP16（逐屏块分派；SDR 屏块直拷——内容已在归一域，
/// HDR 屏块 INV/PureSdr 映射）。保存管线 PNG16 用（encode_png 内做 OETF）。
/// 委托切片版核心 map_blocks_to_linear（与显示链 build_mapped_display 同源）。
pub(crate) fn region_tonemap_to_linear(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    adj: &ToneAdj,
    fallback_kind: Option<FrameKind>,
    overrides: Option<&[ScreenOverride]>,
) -> Vec<half::f16> {
    map_blocks_to_linear(&raw.data, raw.width, raw.height, x, y, adj, fallback_kind, overrides)
}



// 扫描线多边形填充区间已下沉 `core::mask`（S2 单一真源，`MaskSpec::row_spans`
// / `mask::polygon_spans`）；保存裁剪与显示层共用同一实现。

/// 多边形简化（剔除近共线点）：鼠标轨迹点密集（每帧采样），相邻三点近共线
/// （中间点到两端点连线距离 < eps px）时移除——形状保持，N 从数千降到数百。
/// 环形处理（含首尾跨越边）；迭代至稳定（前轮移除可能让后轮新三元组共线）。
/// 2026-10-05 k5 单源化后裁剪路径不再调用（前端 freeSimpPhys 承担），保留供
/// 单元测试与几何分析使用。
#[cfg(test)]
fn simplify_polygon(pts: &[(f64, f64)], eps: f64) -> Vec<(f64, f64)> {
    let n = pts.len();
    if n < 3 {
        return pts.to_vec();
    }
    let mut kept: Vec<bool> = vec![true; n];
    loop {
        let order: Vec<usize> = (0..n).filter(|&i| kept[i]).collect();
        if order.len() <= 2 {
            break;
        }
        let mut changed = false;
        // 环形三元组：窗口内 + 首尾跨越两组
        for w in order.windows(3) {
            let (i, j, k) = (w[0], w[1], w[2]);
            let (x1, y1) = pts[i];
            let (x2, y2) = pts[j];
            let (x3, y3) = pts[k];
            // 点到线段 (i→k) 距离 = |cross| / len；< eps 视为共线可移除
            let cross = (x2 - x1) * (y3 - y2) - (y2 - y1) * (x3 - x2);
            let len = ((x3 - x1).powi(2) + (y3 - y1).powi(2)).sqrt();
            if cross.abs() <= eps * len.max(1e-9) {
                kept[j] = false;
                changed = true;
            }
        }
        let last = order.len() - 1;
        for (i, j, k) in [(last - 1, last, 0usize), (last, 0, 1)] {
            let (i, j, k) = (order[i], order[j], order[k]);
            let (x1, y1) = pts[i];
            let (x2, y2) = pts[j];
            let (x3, y3) = pts[k];
            let cross = (x2 - x1) * (y3 - y2) - (y2 - y1) * (x3 - x2);
            let len = ((x3 - x1).powi(2) + (y3 - y1).powi(2)).sqrt();
            if cross.abs() <= eps * len.max(1e-9) {
                kept[j] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    pts.iter()
        .enumerate()
        .filter(|(i, _)| kept[*i])
        .map(|(_, p)| *p)
        .collect()
}

/// 窗口成品图统一构建（主路径 = WGC 窗口帧；回退路径 = 全屏帧裁剪区域）：
/// 区域局部 BGRA8 转换（透明角需要 alpha）+ 内缩 f16 帧拷贝（同帧 JXR 底片，
/// 保存/复制与 PNG 完全同帧同区域）+ 圆角 alpha（bgra 置 0 且 f16 通道清零，
/// 与裁剪层形状透明同口径——PNG straight alpha 下透明像素 RGB 是未定义值，
/// 清零后 Sub 滤波差分更小）。返回 (png, 内缩 f16 帧)。
/// frame：源帧；sx/sy：内缩前裁剪起点（窗口帧 = 2,2；全屏帧 = 窗口∩屏 + 2）；
/// w/h：内缩后目标尺寸；dpi_scale：圆角半径缩放依据。
#[allow(clippy::too_many_arguments)]
fn build_window_outputs(
    frame: &CapturedFrame,
    sx: usize,
    sy: usize,
    w: usize,
    h: usize,
    dpi_scale: f64,
    mode: MapMode,
) -> Result<(Vec<u8>, CapturedFrame), String> {
    let fw = frame.width as usize;
    let mut bgra = vec![0u8; w * h * 4];
    let lut = srgb_oetf_lut_cached();
    linear_scrgb_to_bgra8_region(&frame.data, lut, &mut bgra, fw, sx, sy, w, h, w, 0, 0, mode);
    // 内缩 f16 帧拷贝：同帧 JXR 底片（帧尺寸 = 内缩后，圆角通道下方统一清零）
    let mut f16 = CapturedFrame {
        width: w as u32,
        height: h as u32,
        scale: frame.scale,
        backend: frame.backend,
        data: vec![half::f16::ZERO; w * h * 4],
        ts_micros: frame.ts_micros,
    };
    for row in 0..h {
        let s = ((sy + row) * fw + sx) * 4;
        let d = row * w * 4;
        f16.data[d..d + w * 4].copy_from_slice(&frame.data[s..s + w * 4]);
        // alpha 强制 1（同 crop_region_raw 口径）：WGC 帧 alpha 未定义，
        // 直拷会让 JXR 底片带 alpha=0；圆角角部由下方逻辑统一置 0。
        for c in (0..w * 4).step_by(4) {
            f16.data[d + c + 3] = half::f16::ONE;
        }
    }
    // Win11 窗口圆角外透明角区：内缩 2px 后圆角同步内缩（曲线贴合窗口），
    // 角部像素按到圆角圆心的距离置 alpha 0（PNG 透明，成品图无背景角）。
    // 半径按屏幕缩放（8 逻辑 px × dpi_scale - 2）：内缩 2px 后同心圆半径同步
    // 减 2，曲线贴合窗口实际圆角（用户反馈的「略微的背景边」；不减会多裁内容）
    let r = ((8.0 * dpi_scale - 2.0).round() as usize)
        .min(w.min(h) / 2)
        .max(1);
    for row in 0..h {
        // 行只在角带内才参与（上半 r 行 / 下半 r 行）
        let cy = if row < r {
            r - row
        } else if row >= h - r {
            row - (h - 1 - r)
        } else {
            continue;
        };
        for col in 0..w {
            let cx = if col < r {
                r - col
            } else if col >= w - r {
                col - (w - 1 - r)
            } else {
                continue;
            };
            if cx * cx + cy * cy > r * r {
                bgra[(row * w + col) * 4 + 3] = 0;
                let p = (row * w + col) * 4;
                f16.data[p] = half::f16::ZERO;
                f16.data[p + 1] = half::f16::ZERO;
                f16.data[p + 2] = half::f16::ZERO;
                f16.data[p + 3] = half::f16::ZERO;
            }
        }
    }
    let png = encode::png_encode_bgra8(&bgra, w as u32, h as u32)?;
    Ok((png, f16))
}

/// 窗口成品图（窗口模式确认时调用——用户反馈「窗口截图还有缝隙」）。
/// 对齐优秀工具（ShareX/Snipaste/Win11 截图）「点击瞬间按窗口边界抓屏」语义：
/// 唤起快照是热键瞬间的定格，窗口在 hover→点击之间可能移动/内容变化，按旧快照
/// 裁剪会错位露出背景缝隙——此处点击瞬间重抓窗口帧（**不含光标**，
/// ShareX/Win11 默认语义），按**最新**窗口内容直裁。
///
/// **2026-08-31 主路径 = WGC 窗口捕获**（CreateForWindow）：
/// - 遮挡：捕获窗口自身内容（DWM 窗口纹理），**不受其他窗口遮挡影响**——
///   窗口被 qoder 等盖住时，叠起来的区域仍完整（用户需求「叠起来的部分也
///   不能有遮挡」；整屏捕获拿到的遮挡区 = 遮挡窗口内容，这是「截的还是
///   qoder」的根因，用户反馈）
/// - 性能：帧 = 窗口尺寸，回读/转换/编码全链路比整屏捕获小一个量级——
///   「窗口模式选中后还是很卡」的根治（用户反馈）；无需隐藏自家窗口
///   （窗口捕获不含其他窗口），无 50ms DWM 等待
/// - 失败（UWP 特殊窗口等）：返回 Err，上层回退唤起快照裁剪（内容旧一帧，
///   位置错位仅当窗口移动过——窗口捕获失败本就罕见，可接受）
///
/// 边缘内缩 2px：窗口边框线 + 圆角抗锯齿过渡（屏捕路径同口径）；圆角半径 =
/// 8 逻辑 px × dpi_scale - 2（同心圆半径同步减 2，曲线贴合窗口实际圆角）。
/// 返回**二进制 PNG**（Vec<u8>，命令层经 Response 传前端——与全屏成品图同
/// 口径；旧 dataURL/base64 链路是窗口确认「卡」的传输大头，用户反馈）与
/// 裁剪后矩形（并集物理像素，以**帧尺寸**为准——帧与 DWM 可见矩形可能存
/// 在 1~2px 级差异，位置用窗口矩形、尺寸用帧，前端显示不拉伸）。
pub fn capture_window_png(
    hwnd: isize,
    win: Rect,
    dpi_scale: f64,
    adj: &ToneAdj,
) -> Result<(Vec<u8>, Rect), String> {
    let frame = crate::core::capture::capture_window(hwnd, dpi_scale)
        .map_err(|e| format!("窗口捕获失败: {e}"))?;
    let fw = frame.width as usize;
    let fh = frame.height as usize;
    if fw <= 4 || fh <= 4 {
        return Err("窗口捕获帧尺寸过小".into());
    }
    // 帧四周内缩 2 物理像素（切掉 DWM 边框线 + 圆角抗锯齿过渡）
    let w = fw - 4;
    let h = fh - 4;
    // 窗口帧 = WGC CreateForWindow：帧随合成器色彩空间，HDR 屏上的窗口帧也是
    // scRGB 绝对域 → 按窗口中心所在屏 HDR 状态分派映射（阶段 C）
    let mode = window_map_mode(win, &frame.data, adj);
    // 区域局部转换直接输出 BGRA8（透明角需要 alpha）：region 版行块并行、
    // 跳过区域外像素；窗口帧小整帧转换开销可忽略，且免 BGR8 中间缓冲与
    // BGR→BGRA 串行重排（旧两段式链路的一整轮全帧内存写，2026-08-31）
    let (png, f16) = build_window_outputs(&frame, 2, 2, w, h, dpi_scale, mode.clone())?;
    // 确认暂存（PNG + 同帧 f16 + 映射模式）：保存/复制/取色 mapped 所见即所得
    store_window_take(png.clone(), Arc::new(f16), w as u32, h as u32, mode);
    Ok((
        png,
        Rect {
            x: win.x + 2,
            y: win.y + 2,
            width: w as i32,
            height: h as i32,
        },
    ))
}

/// 窗口成品图**原始帧裁剪回退**（2026-09-01 会话架构根治 B3）：
/// WGC 窗口捕获失败（UWP 特殊窗口等）时从本次会话原始帧（LATEST_FRAMES，
/// 热键瞬间定格）按窗口矩形裁剪——**不再隐藏 overlay 做屏捕裁剪**：屏捕合成
/// 全屏，自家 UI 可见即入画（必须 hide + 等 DWM 合成）；hide 破坏「会话期间
/// overlay 恒可见」不变量（历史窗口回退路径 overlay 永久消失、会话死透的根因）。
/// 语义代价：内容定格在热键瞬间（窗口在 hover→点击间移动会错位——与前端
/// 快照 canvas 裁剪同源，可接受）；窗口捕获失败本就罕见。
/// 内缩 2 物理像素 + 圆角与主路径同口径；返回**二进制 PNG**（命令层统一经
/// Response 传前端）。
pub fn capture_window_from_latest(
    win: Rect,
    dpi_scale: f64,
    adj: &ToneAdj,
) -> Result<(Vec<u8>, Rect), String> {
    // 内缩 2 物理像素（切掉 DWM 边框线 + 圆角抗锯齿过渡），与主路径同口径
    let x = win.x + 2;
    let y = win.y + 2;
    let w = win.width - 4;
    let h = win.height - 4;
    if w <= 0 || h <= 0 {
        return Err("窗口矩形过小".into());
    }
    // 原始帧裁剪（rect 形状不置透明；窗口跨屏/部分出桌面时帧外区域 alpha 0）
    let frame = crop_region_raw(x, y, w, h, "rect", &[])?;
    // 窗口帧映射模式：窗口中心所在屏 HDR 状态（与主路径同口径）
    let mode = window_map_mode(win, &frame.data, adj);
    // 区域局部转换 + 内缩 f16 帧拷贝 + 圆角透明（build_window_outputs 统一
    // 处理；帧已是内缩后区域，裁剪起点 0,0）
    let (png, f16) = build_window_outputs(&frame, 0, 0, w as usize, h as usize, dpi_scale, mode.clone())?;
    // 确认暂存（PNG + 同帧 f16 + 映射模式）：保存/复制/取色 mapped 所见即所得，
    // 与主路径同口径
    store_window_take(png.clone(), Arc::new(f16), w as u32, h as u32, mode);
    Ok((
        png,
        Rect {
            x,
            y,
            width: w,
            height: h,
        },
    ))
}

/// sRGB OETF 查找表：以 f16 位模式直接索引（65536 项穷举全部位模式，
/// 负数/NaN/Inf 钳到 0/1）。全屏逐像素算 powf 达千万次（秒级），LUT 化后纯查表。
/// 缓存版：LUT 内容恒定，每次快照/成品图重建（~ms 级）是纯浪费，进程级缓存。
fn srgb_oetf_lut_cached() -> &'static [u8] {
    static LUT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    LUT.get_or_init(srgb_oetf_lut)
}

fn srgb_oetf_lut() -> Vec<u8> {
    let mut lut = vec![0u8; 65536];
    for bits in 0..65536u32 {
        let v = half::f16::from_bits(bits as u16).to_f32();
        let lin = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else if v > 0.0 {
            1.0
        } else {
            0.0
        };
        let g = if lin <= 0.0031308 {
            lin * 12.92
        } else {
            1.055 * lin.powf(1.0 / 2.4) - 0.055
        };
        lut[bits as usize] = (g * 255.0).round() as u8;
    }
    lut
}

/// 线性 scRGB FP16 → BGRA8 的**区域版**（成品图裁剪专用）：源帧指定矩形区域
/// （rx,ry 起 rw×rh）转换到 dst 的 (ox,oy) 位置（dst 为 fw×fh×4 行主序）。
/// 区域外像素不读不写（dst 透明底）。按屏 HDR 状态分派（与整屏版同口径）。
#[allow(clippy::too_many_arguments)]
fn linear_scrgb_to_bgra8_region(
    src: &[half::f16],
    lut: &[u8],
    dst: &mut [u8],
    src_w: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    dst_w: usize,
    ox: usize,
    oy: usize,
    mode: MapMode,
) {
    match mode {
        MapMode::Sdr => {
            linear_scrgb_to_bgra8_region_sdr(src, lut, dst, src_w, rx, ry, rw, rh, dst_w, ox, oy)
        }
        MapMode::Hdr(map) => linear_scrgb_to_bgra8_region_hdr(
            src, lut, dst, src_w, rx, ry, rw, rh, dst_w, ox, oy, map,
        ),
    }
}

/// SDR 屏区域（线性 0~1 归一域）：OETF LUT 直出（阶段 C 前旧路径）。
#[allow(clippy::too_many_arguments)]
fn linear_scrgb_to_bgra8_region_sdr(
    src: &[half::f16],
    lut: &[u8],
    dst: &mut [u8],
    src_w: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    dst_w: usize,
    ox: usize,
    oy: usize,
) {
    let threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4))
    .clamp(1, 8);
    let chunk = rh.div_ceil(threads);
    std::thread::scope(|s| {
        // 目标区域共 rh 行：先跳过 oy 行，再按 chunk 行逐块 split（块内行号 =
        // 全局行 oy+row_block+i，与源帧行 row_block+i 一一对应）
        let (_, rest) = dst.split_at_mut(oy * dst_w * 4);
        let mut dst = rest;
        let mut row_block = 0usize;
        while row_block < rh {
            let rows = (row_block + chunk).min(rh) - row_block;
            let (part, rest) = dst.split_at_mut(rows * dst_w * 4);
            dst = rest;
            s.spawn(move || {
                for i in 0..rows {
                    let row = row_block + i;
                    let src_row =
                        &src[((ry + row) * src_w + rx) * 4..((ry + row) * src_w + rx + rw) * 4];
                    let d_base = (i * dst_w + ox) * 4;
                    for col in 0..rw {
                        let p = col * 4;
                        let d = d_base + col * 4;
                        part[d] = lut[src_row[p + 2].to_bits() as usize]; // B
                        part[d + 1] = lut[src_row[p + 1].to_bits() as usize]; // G
                        part[d + 2] = lut[src_row[p].to_bits() as usize]; // R
                        part[d + 3] = 255; // A
                    }
                }
            });
            row_block += chunk;
        }
    });
}

/// HDR 屏区域（scRGB 绝对亮度域）：按设置色调映射分派（ToneMap 预计算）+
/// 每像素 tone_map_pixel 映射 + OETF LUT。
#[allow(clippy::too_many_arguments)]
fn linear_scrgb_to_bgra8_region_hdr(
    src: &[half::f16],
    lut: &[u8],
    dst: &mut [u8],
    src_w: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    dst_w: usize,
    ox: usize,
    oy: usize,
    map: InvMap,
) {
    let threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4))
    .clamp(1, 8);
    let chunk = rh.div_ceil(threads);
    std::thread::scope(|s| {
        let (_, rest) = dst.split_at_mut(oy * dst_w * 4);
        let mut dst = rest;
        let mut row_block = 0usize;
        while row_block < rh {
            let rows = (row_block + chunk).min(rh) - row_block;
            let (part, rest) = dst.split_at_mut(rows * dst_w * 4);
            dst = rest;
            let map = map.clone();
            s.spawn(move || {
                for i in 0..rows {
                    let row = row_block + i;
                    let src_row =
                        &src[((ry + row) * src_w + rx) * 4..((ry + row) * src_w + rx + rw) * 4];
                    let d_base = (i * dst_w + ox) * 4;
                    for col in 0..rw {
                        let p = col * 4;
                        let d = d_base + col * 4;
                        let r = src_row[p].to_f32().max(0.0);
                        let g = src_row[p + 1].to_f32().max(0.0);
                        let b = src_row[p + 2].to_f32().max(0.0);
                        let (ro, go, bo) = tonemap::tone_map_pixel(&map, r, g, b);
                        // 映射结果经 f16 量化后 OETF LUT（lut 对非有限位模式钳 0/255）
                        part[d] = lut[half::f16::from_f32(bo).to_bits() as usize]; // B
                        part[d + 1] = lut[half::f16::from_f32(go).to_bits() as usize]; // G
                        part[d + 2] = lut[half::f16::from_f32(ro).to_bits() as usize]; // R
                        part[d + 3] = 255; // A
                    }
                }
            });
            row_block += chunk;
        }
    });
}

/// 窗口帧映射模式：窗口中心所在屏的 HDR 状态（HDR 屏 = 内容识别自动映射）。
/// 窗口中心不在任何屏（极端布局）按 SDR 处理。帧数据用于内容识别预分派。
fn window_map_mode(win: Rect, data: &[half::f16], adj: &ToneAdj) -> MapMode {
    let cx = win.x + win.width / 2;
    let cy = win.y + win.height / 2;
    enumerate()
        .into_iter()
        .find(|m| {
            let r = m.rect;
            cx >= r.x && cx < r.x + r.width && cy >= r.y && cy < r.y + r.height
        })
        .map(|m| {
            if m.hdr.is_hdr {
                MapMode::Hdr(tonemap::build_inv_map(
                    data,
                    m.hdr.sdr_white_nits,
                    adj,
                    crate::core::hdr::detect::hdr_peak_nits(&m.hdr),
                    None,
                ))
            } else {
                MapMode::Sdr
            }
        })
        .unwrap_or(MapMode::Sdr)
}

/// 并集包围盒（基于 core::types::Rect）：快照拼接几何与壳层 overlay 窗口定位共用。
/// 含负坐标副屏时原点 < 0（§B2 并集坐标系）。
pub fn union_of(list: &[Rect]) -> Option<Rect> {
    let first = *list.first()?;
    let (mut min_x, mut min_y) = (first.x, first.y);
    let (mut max_x, mut max_y) = (first.x + first.width, first.y + first.height);
    for r in &list[1..] {
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.width);
        max_y = max_y.max(r.y + r.height);
    }
    Some(Rect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 射线法参照实现（产品代码已迁 `core::mask` 的扫描线——语义对照基准，
    /// 与扫描线同一 half-open 边规则，测试中互为验证）。
    fn point_in_polygon(px: f64, py: f64, poly: &[(f64, f64)]) -> bool {
        let mut inside = false;
        let n = poly.len();
        for i in 0..n {
            let (x1, y1) = poly[i];
            let (x2, y2) = poly[(i + 1) % n];
            if (y1 > py) != (y2 > py) {
                let t = (py - y1) / (y2 - y1);
                let ix = x1 + t * (x2 - x1);
                if px < ix {
                    inside = !inside;
                }
            }
        }
        inside
    }

    /// OETF LUT 彩色测试：已知线性值 → 解析期望码值（含端点/负值/超白/线性段）。
    #[test]
    fn oetf_lut_known_values() {
        let lut = srgb_oetf_lut();
        let at = |v: f32| lut[half::f16::from_f32(v).to_bits() as usize];
        assert_eq!(at(0.0), 0); // 黑
        assert_eq!(at(1.0), 255); // SDR 白
        assert_eq!(at(-0.5), 0); // 负分量钳 0（scRGB 色域外）
        assert_eq!(at(4.0), 255); // HDR 超白钳到白点
        assert_eq!(at(0.0031308), 10); // 线性段边界：12.92×0.0031308≈0.0405 → 码值 10
        assert_eq!(at(f32::NAN), 0); // NaN 钳 0（不大于 0）
    }

    /// 多边形射线法彩色测试：含边界/顶点沿规则。
    #[test]
    fn point_in_polygon_cases() {
        let tri = vec![(0.0, 0.0), (10.0, 0.0), (5.0, 10.0)];
        assert!(point_in_polygon(5.0, 5.0, &tri)); // 内
        assert!(!point_in_polygon(0.0, 5.0, &tri)); // 外
        assert!(!point_in_polygon(10.0, 5.0, &tri)); // 外
    }

    // 扫描线 vs 射线法一致性的对照测试已随 scanline_spans 下沉 `core::mask`
    // （见 mask.rs::free_polygon_spans_match_raycast，同一 half-open 边规则）。

    /// 多边形简化：共线点剔除、角点保留、形状不退化（正方形每条边中间塞 3
    /// 个共线点 → 只剩 4 个角点）。
    #[test]
    fn simplify_keeps_corners_drops_collinear() {
        // 逆时针正方形 + 每条边中间塞 3 个共线点（按环顺序）
        let corners = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let mut pts: Vec<(f64, f64)> = vec![];
        for i in 0..4 {
            let (x0, y0) = corners[i];
            let (x1, y1) = corners[(i + 1) % 4];
            pts.push((x0, y0)); // 角点
            for k in 1..=3 {
                pts.push((
                    x0 + (x1 - x0) * k as f64 / 4.0,
                    y0 + (y1 - y0) * k as f64 / 4.0,
                ));
            }
        }
        let simple = simplify_polygon(&pts, 0.75);
        assert_eq!(simple.len(), 4, "共线点应全部剔除，只剩 4 个角点");
        for corner in corners {
            assert!(simple.contains(&corner), "角点 {corner:?} 应保留");
        }
    }

    /// 并集矩形彩色测试：含负坐标副屏（实机布局：-2880 副屏 + 主屏）。
    #[test]
    fn union_rect_covers_negative_coords() {
        let rects = vec![
            Rect {
                x: -2880,
                y: 0,
                width: 2880,
                height: 1800,
            },
            Rect {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
            },
        ];
        let u = union_of(&rects).unwrap();
        assert_eq!((u.x, u.y, u.width, u.height), (-2880, 0, 6720, 2160));
    }

    /// free 形状链路性能基准（ignored，2026-08-31 任意形状仍卡排查）：3840×2160
    /// 合成帧 + 1200 点手绘轨迹（近全屏最坏情况），分段计时归因——转换/简化/
    /// 扫描线/编码各占总时长多少，先测后优化（理念：先验证理论再执行）。
    /// 运行：cargo test --release --lib free_shape_chain_bench -- --ignored --nocapture
    #[test]
    #[ignore]
    fn free_shape_chain_bench() {
        use crate::core::encode;
        use crate::core::types::CaptureBackend;
        use std::time::Instant;
        const W: usize = 3840;
        const H: usize = 2160;
        // 噪声级伪随机帧（相邻像素差异大 = PNG 压缩最坏情况，接近真实屏幕
        // 内容量级——早版渐变帧压缩率过高（79KB）导致编码耗时失真）
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let data: Vec<half::f16> = (0..W * H * 4)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                half::f16::from_f32(((state >> 33) & 0xFF) as f32 / 255.0)
            })
            .collect();
        // 手绘轨迹模拟：近全屏圆 + 抖动（1200 点，代表复杂描边）
        let mut pts: Vec<(i32, i32)> = (0..1200)
            .map(|k| {
                let a = k as f64 / 1200.0 * std::f64::consts::TAU;
                let r = 1600.0 + ((k * 37) % 11) as f64 * 3.0 - 15.0;
                (
                    (W as f64 / 2.0 + r * a.cos()).round() as i32,
                    (H as f64 / 2.0 + r * a.sin()).round() as i32,
                )
            })
            .collect();
        pts.push(pts[0]);
        let lut = srgb_oetf_lut_cached();

        // ① 转换（含 bgra 分配）：与产品路径同参
        let mut bgra = vec![0u8; W * H * 4];
        let t = Instant::now();
        linear_scrgb_to_bgra8_region(&data, lut, &mut bgra, W, 0, 0, W, H, W, 0, 0, MapMode::Sdr);
        println!("① 区域转换+分配: {:?}", t.elapsed());

        // ② 多边形简化
        let t = Instant::now();
        let raw: Vec<(f64, f64)> = pts
            .iter()
            .map(|(px, py)| (*px as f64, *py as f64))
            .collect();
        let poly = simplify_polygon(&raw, 0.75);
        println!(
            "② simplify_polygon: {:?}（{} → {} 点）",
            t.elapsed(),
            raw.len(),
            poly.len()
        );

        // ③ 扫描线求交（串行全行归因；产品为行块并行；S2 起同一实现下沉 core::mask）
        let t = Instant::now();
        for row in 0..H {
            let _ = crate::core::mask::polygon_spans(&poly, row as f64 + 0.5, W);
        }
        println!("③ scanline 串行全行: {:?}", t.elapsed());

        // ④ PNG 编码（free 形状 = 已置 alpha 的 bgra）
        let t = Instant::now();
        let png = encode::png_encode_bgra8(&bgra, W as u32, H as u32).expect("编码失败");
        println!("④ PNG 编码: {:?}（{} KB）", t.elapsed(), png.len() / 1024);

        // ④b 透明像素 RGB 清零后再编码（对照：alpha=0 像素的 RGB 是未定义值，
        // 清零后 Sub 滤波差分更小 → 压缩更快；任意形状/椭圆透明占比大时收益显著）。
        // 先模拟真实 free 形状 alpha（大圆内 255，圆外 0——透明占比 ~70%）
        let mut bgra_clear = bgra.clone();
        let (cx, cy, r) = (W as f64 / 2.0, H as f64 / 2.0, W as f64 * 0.42);
        for row in 0..H {
            let base = row * W * 4;
            for col in 0..W {
                let dx = (col as f64 + 0.5 - cx) / r;
                let dy = (row as f64 + 0.5 - cy) / r;
                if dx * dx + dy * dy > 1.0 {
                    let p = base + col * 4;
                    bgra_clear[p + 3] = 0;
                    bgra_clear[p] = 0;
                    bgra_clear[p + 1] = 0;
                    bgra_clear[p + 2] = 0;
                }
            }
        }
        let t = Instant::now();
        let png_c = encode::png_encode_bgra8(&bgra_clear, W as u32, H as u32).expect("编码失败");
        println!(
            "④b 透明RGB清零后编码: {:?}（{} KB，省 {:?}）",
            t.elapsed(),
            png_c.len() / 1024,
            png.len().saturating_sub(png_c.len()) / 1024
        );

        // ⑤ 端到端真实产品路径（含 alpha 行块并行填充）
        let frame = crate::core::types::CapturedFrame {
            width: W as u32,
            height: H as u32,
            scale: 1.0,
            backend: CaptureBackend::Wgc,
            data,
            ts_micros: 0,
        };
        store_latest_frames(vec![(
            Rect {
                x: 0,
                y: 0,
                width: W as i32,
                height: H as i32,
            },
            frame,
        )]);
        let t = Instant::now();
        let png2 = crop_region_png(
            0,
            0,
            W as i32,
            H as i32,
            "free",
            &pts,
            &ToneAdj::default(),
            None,
        )
        .expect("free 裁剪失败");
        println!(
            "⑤ 端到端 crop_region_png(free): {:?}（{} KB）",
            t.elapsed(),
            png2.len() / 1024
        );
    }
}
