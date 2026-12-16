//! 前后端共享的核心类型：前端经 commands 层 JSON 镜像
//! （与前端 `src/types/screenshot.ts` 一一对应，改一处必须同步另一处）。

use serde::{Deserialize, Serialize};

/// 热键瞬间定格的捕获上下文。
/// 必须在任何窗口 show 之前同步记录（避免被自家窗口污染焦点与目标窗口）。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureContext {
    /// 光标位置（屏幕坐标）
    pub cursor_x: i32,
    pub cursor_y: i32,
    /// 光标下的目标窗口标题（空串表示桌面或无法获取）
    pub target_window_title: String,
    /// 目标窗口所属进程名（不含扩展名；文件名模板 {应用名} 变量；空串 = 桌面/失败）
    pub target_app_name: String,
    /// 热键按下前的焦点窗口是否已记录（可恢复）
    pub focus_recorded: bool,
    /// D38 落点屏矩形（并集坐标系物理像素）：唤醒瞬间**只按光标（鼠标）位置**解析
    /// （GetCursorPos → 物理坐标命中显示器；焦点窗口/前台窗口不参与，无焦点回退）。
    /// 唤起反馈/全屏/动画与 `hdr_display_plan` 的 landing 共用这一处结果。
    /// 全零 = 无显示器（前端 resolveAnchorMon 以真实屏兜底）。
    pub landing_monitor_rect: Rect,
}

/// 并集坐标系矩形（物理像素）：多屏并集空间，副屏可为负坐标。
/// 选区/捕获/拼接的所有几何都以此坐标系为准（§B2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// 显示器布局（前端镜像）：overlay 选区跨屏定位用。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorLayout {
    pub rect: Rect,
    pub work_rect: Rect,
    pub scale: f64,
    pub is_primary: bool,
}

/// 捕获后端（三级降级的实际落点，写入帧供上层归因与提示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureBackend {
    /// Windows Graphics Capture，FP16 scRGB（首选，HDR 唯一来源）
    Wgc,
    /// DXGI Desktop Duplication（二级）
    Dxgi,
    /// GDI BitBlt（末级兜底，仅 SDR 8bit）
    Gdi,
}

/// 捕获帧：**线性 scRGB FP16（RGBA，行主序）**——跨后端统一语义。
/// - WGC R16G16B16A16_FLOAT 原生即此域（HDR 时 >1.0）；
/// - GDI 8bit sRGB 捕获后经 sRGB 解码转线性；
/// - 色调映射/编码在此域上工作（阶段 C）。
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    /// 显示器缩放比（物理像素/逻辑像素），选区几何换算用
    pub scale: f64,
    /// 实际使用的后端（降级链内部决定）
    pub backend: CaptureBackend,
    /// RGBA 线性 scRGB，len = width * height * 4
    pub data: Vec<half::f16>,
    /// 抓帧时刻时间戳（µs）——位置连续性公理的时间轴来源（步骤2）。
    /// WGC 后端 = 帧 SystemRelativeTime（QPC 基准、100ns tick ÷10）；DXGI/GDI 兜底
    /// = 抓帧瞬间进程单调时钟。同会话内基准一致（引擎只用差值 Δt，绝对纪元无关）。
    pub ts_micros: u64,
}

/// 捕获错误语义（接口契约：全黑帧返回显式变体供上层提示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// 目标显示器不可用（拔线/索引越界）
    MonitorUnavailable,
    /// 三级后端全部失败
    AllBackendsFailed,
    /// 捕获成功但全黑（WGC 授权竞态/DRM 等），上层可提示或重试
    BlackFrame(CaptureBackend),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MonitorUnavailable => write!(f, "显示器不可用"),
            Self::AllBackendsFailed => write!(f, "全部捕获后端失败"),
            Self::BlackFrame(b) => write!(f, "捕获到全黑帧（后端：{b:?}）"),
        }
    }
}

impl std::error::Error for CaptureError {}
