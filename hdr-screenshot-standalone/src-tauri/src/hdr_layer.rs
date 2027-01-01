//! 原生 HDR 显示层（hdr_layer，2026-09-06 统一显示管线根本重构）。
//!
//! 背景：PoC（poc/hdr-layer-poc）经两轮实机验收通过——真 HDR 亮度成立、
//! 关系统 HDR 变暗（DWM 按 HDR 合成确认）、SDR 屏 PQ 值灰暗（按屏 clip 实据），
//! 详见 poc/results/poc3-hdr-layer-results.md。本模块色彩空间走微软选项1
//! （scRGB 原生）：FP16 R16G16B16A16_FLOAT + SetColorSpace1(G10_NONE_P709)，
//! 捕获帧原样直送、零手动转换。
//!
//! ## 统一显示管线（《HDR 完整方案.md》§四/§五，2026-09-06 根本重构；
//! 2026-09-21 全环境统一：压暗/虚化效果与格式无关，纯 SDR 桌面同样
//! 启动本层——名字里的 "HDR" 是历史沿革，实质是**统一显示层**：SDR 捕获帧
//! 0~1 线性域直搬，G10 swapchain 由 DWM 输出级转 sRGB 恒等显示）
//! hdr_layer 是**所有截图内容显示需求的唯一通道**（原则⑥不堆砌）：窗口覆盖
//! **所有屏并集**（全尺寸 1:1——唤醒全分辨率清晰），HDR 屏区域 scRGB 直出
//! 真 HDR，SDR 屏区域原样直搬（SDR 屏捕获本就 0~1 显示参考域，DWM 在 SDR
//! 屏自动线性→sRGB）。前端 overlay 完全透明只画 UI（前端不碰截图内容，
//! 原则⑤）；仅统一层开关关闭/初始化失败时前端 JPEG 垫底兜底。
//!
//! ## 压暗/模糊 = GPU 管线后处理（与色调映射完全解耦，不修改原始帧）
//! 原始帧纹理 A → dim compute（选区 hole 外按屏压暗：系数 = 该屏显示模式 +
//! SDR 白点经 `core::display::dim_keep_linear` 换算，**唯一一处数学**·D16）
//! → B；
//! 标注期 B → 1/4 降采样 → box blur×3 → blur 纹理；合成 pixel shader
//! （背景 B/blur + 可选成品图按 rect）→ backbuffer。
//! 压暗是线性光物理衰减（scRGB 线性域直接乘系数，无需 PQ 编解码）。
//!
//! ## 两阶段状态机（命令通道驱动）
//! - `Awake`（唤起+拖拽选区期）：全屏压暗（矩形/椭圆/自由同一条 CSDim 数学，
//!   系数按屏由 `dim_keep_linear` 换算），hole（选区）内 ×1.0；
//!   前端选区变化节流发 `set_hdr_dim` 更新 hole。
//! - `Annotate`（标注期，confirm 后）：背景全屏压暗 + 模糊（模糊链
//!   SetStage 时只跑一次）；前景 = 成品图 FP16 纹理按放置 rect 采样
//!   （单选区=选区裁剪图）。焦点屏 HDR 时前端
//!   `<img>` 隐藏，透出本层真 HDR 成品图（裁定4）。
//!
//! ## 窗口线程常驻化
//! present（唤起）创建线程 + 窗口 + D3D 上下文后**不退出**，mpsc 命令通道
//! 接收 SetDim/SetStage/SetResult/Dismiss 持续驱动；dismiss
//! （仅 dismiss_session_windows 收口调用）发 Dismiss
//! 命令让线程自行销毁窗口退出（跨线程 DestroyWindow 唯一合法路径），
//! 同步轮询等窗口销毁完成（200ms 上限，超时打日志可观测降级）。
//!
//! ## swapchain（2026-12-15 D34 P-1：呈现层换到 WinRT Windows.UI.Composition）
//! 窗口线程 RoInitialize(RO_INIT_SINGLETHREADED) + CreateDispatcherQueueController（保活）；
//! CreateSwapChainForComposition + PREMULTIPLIED + WS_EX_NOREDIRECTIONBITMAP，经
//! ICompositorInterop::CreateCompositionSurfaceForSwapChain → CompositionSurfaceBrush →
//! SpriteVisual → root ContainerVisual → ICompositorDesktopInterop::CreateDesktopWindowTarget
//! (hdr_layer HWND, true)——逐像素 alpha 由 DWM 合成，形状透明（椭圆/自由形选区）透出窗下内容。
//! 旧 DirectComposition device/target/visual 树已在 P-1 移除；取色胶囊在 P-2 以
//! 独立小 FP16 scRGB composition swapchain（胶囊物理 w×h + CAP_PAD×2）→
//! CreateCompositionSurfaceForSwapChain → SpriteVisual 挂回同一 root（整帧内容之上），
//! 仍由生产 PS_PICK_CAP 绘制、按胶囊所在屏 SDR 白锚定（芯片保持采样 raw HDR）。
//! WinRT DQ/Compositor/target/surface 任一环失败 → 释放 WinRT 对象后回退旧路径：
//! 全尺寸（并集 1:1）+ CreateSwapChainForHwnd + DXGI_ALPHA_MODE_IGNORE
//! （2026-09-06 ① 修复·实证定稿：ForHwnd + FP16 (R16G16B16A16_FLOAT) 只接受
//! IGNORE——STRAIGHT 实测抛 DXGI_ERROR_INVALID_CALL 0x887A0001（微软官方
//! issue 佐证），PREMULTIPLIED 仅 ForComposition 支持）。回退路径行为与
//! 现状逐字节一致（PS Param.w=0 → 输出恒 alpha=1），
//! 全程日志可观测。
//! 窗口交互零拦截（WS_EX_TRANSPARENT 恒穿透）；不加 WS_EX_LAYERED。

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, Once};

use tauri::{AppHandle, Emitter};

use crate::anno_d2d::{AnnoEl, AnnoTarget, CaretRect, EraserRing};
use crate::compose::{compose, ComposePipeline};
use crate::core::edge_hint::{self, HintState};
use crate::core::sys::monitors::MonitorInfo;
use crate::core::types::Rect;
use crate::gpu_util::{compile_shader_cached, create_tex, SDR_RECT_MAX, VS_SRC};
use crate::{nlog, nlog_key};

/// 帧成本探针用：Draw 与 Present 的累计微秒（仅 NLS_HDR_PROF=1 时被写入）
pub(crate) static PROF_DRAW_US: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);
pub(crate) static PROF_PRESENT_US: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);
pub(crate) static PROF_FRAMES: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
/// 压暗 CS 的累计微秒（探针用）
pub(crate) static PROF_DIM_US: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);
/// 压暗 CS 覆盖的像素总数（探针用：判断是否退化成"接近全屏"）
pub(crate) static PROF_DIM_PX: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

use windows::core::*;
use windows::Foundation::TimeSpan;
use windows::Graphics::IGeometrySource2D;
use windows::System::DispatcherQueueController;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    Compositor, CompositionBrush, CompositionClip, CompositionColorBrush, CompositionEasingFunction,
    CompositionGeometricClip, CompositionGradientExtendMode, CompositionLinearGradientBrush,
    CompositionMappingMode, CompositionEllipseGeometry, CompositionPath, CompositionPathGeometry,
    CompositionRoundedRectangleGeometry, CompositionSpriteShape, CompositionStretch,
    CompositionStrokeCap, CompositionStrokeLineJoin, CompositionSurfaceBrush, ContainerVisual,
    ICompositionSurface, ShapeVisual, SpriteVisual,
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_WINDING,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1Geometry, ID2D1PathGeometry, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::System::WinRT::Composition::{ICompositorDesktopInterop, ICompositorInterop};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGeometrySource2DInterop, IGeometrySource2DInterop_Impl,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, RoInitialize, RoUninitialize,
    DQTAT_COM_ASTA, DQTYPE_THREAD_CURRENT, RO_INIT_SINGLETHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::{Vector2, Vector3};
use windows::Graphics::IGeometrySource2D_Impl;

/// 窗口类名（PoC 同款 hdr_layer_poc → 产品 nahida_hdr_layer）
const CLASS_NAME: PCWSTR = w!("nahida_hdr_layer");

/// D16：唤起压暗渐入时长（ms）。旧实现是 DComp 1×1 黑 visual 的 opacity
/// 动画（合成器时间线）；压暗载体统一到 CSDim 后，同一段渐入由渲染循环自驱
/// `dim_mix: 0→1` 逐拍重算 CSDim 系数实现（首帧先给未压暗冻结画面）。
const DIM_FADE_MS: u32 = crate::motion::DURATION_FAST_MS;

// D16（用户裁定 A：压暗统一为一条实现）：压暗系数**不再有本模块常量**。
// 唯一输入 = `core::display::DIM_KEEP_SRGB`（显示域保留比 0.45，输入值）；
// 唯一换算 = `core::display::dim_keep_linear(is_hdr, sdr_white_nits)`
// （显示域 → scRGB 线性域，走 sRGB OETF/EOTF，禁止任何标定字面量）。
// 会话建立时按 `monitors`（与 `plan()` 同源）算出 HdrCtx::dim_keep_sdr /
// dim_keep_hdr，CSDim 逐像素按屏取用；矩形不再单独走 DComp alpha visual——
// 两条载体换载时 Commit 与 Present 之间必夹一帧旧画面（D16 实测的「切形状闪」），
// 统一到 CSDim 后切换只改遮罩、不改压暗载体，逐帧原子。

/// HDR 层窗口句柄缓存（0 = 未创建；窗口线程写入，dismiss 读取清零）
static HWND_CACHE: AtomicIsize = AtomicIsize::new(0);
/// 窗口类注册一次性（进程级）
static CLASS_ONCE: Once = Once::new();
/// present/dismiss 序列化（防重入竞态）
static LAYER_MUTEX: Mutex<()> = Mutex::new(());
/// 窗口线程句柄（dismiss 不 join——收口关键路径零阻塞；下次 present 时
/// 轮询回收，超时 detach 由线程自行结束）
static LAYER_THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
/// 命令通道发送端（None = 窗口线程未运行；窗口线程退出后残留 sender 的
/// send 会失败，send 失败时顺手清理）
static CMD_TX: Mutex<Option<Sender<Cmd>>> = Mutex::new(None);

/// HDR 垫层窗句柄（0 = 未创建）——统一强制退出（hotkey_win::emergency_unstick）
/// 跨线程 ShowWindowAsync 解套用。只读快照，不判会话状态；**绝不同步调用任何
/// 需等本窗归属线程（hdr-layer 线程）响应的 API**，否则主线程卡死时解套自身会被拖死。
pub fn hwnd() -> isize {
    HWND_CACHE.load(Ordering::SeqCst)
}

#[cfg(test)]
mod adapter_affinity_tests {
    use super::*;

    /// 真实显示器上验证：用任一 DXGI 输出的桌面矩形反查，应得到拥有该输出的同一适配器。
    /// 需真实显示器，默认忽略；用于实机验证 HDR 层落点屏适配器解析逻辑。
    #[test]
    #[ignore = "需要真实显示器（DXGI 输出枚举）"]
    fn find_output_adapter_for_rect_matches_output_owner() {
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>().expect("DXGI factory");
            let mut ai = 0u32;
            let mut checked = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let Ok(ad) = adapter.GetDesc1() else { continue };
                if (ad.Flags & 2) != 0 {
                    continue;
                }
                let mut oi = 0u32;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let Ok(od) = output.GetDesc() else { continue };
                    let r = od.DesktopCoordinates;
                    let rect = Rect {
                        x: r.left,
                        y: r.top,
                        width: r.right - r.left,
                        height: r.bottom - r.top,
                    };
                    let found = find_output_adapter_for_rect(rect)
                        .expect("输出所属适配器应能反查");
                    let fd = found.GetDesc1().expect("found desc");
                    assert_eq!(fd.AdapterLuid.LowPart, ad.AdapterLuid.LowPart);
                    assert_eq!(fd.AdapterLuid.HighPart, ad.AdapterLuid.HighPart);
                    checked += 1;
                }
            }
            assert!(checked > 0, "至少应检查到一个 DXGI 输出");
        }
    }
}

/// scRGB 源缓冲区：并集坐标系全分辨率 f16 scRGB RGBA 字节流
/// （8 字节/像素）+ 尺寸（跨线程传递，数据自持）。
pub struct ScRgbBuf {
    pub bytes: Vec<u8>,
    pub w: i32,
    pub h: i32,
}

/// FP16 RGBA 图像（成品图/预览帧）：f16 4 通道字节流（8 字节/像素，
/// straight alpha——形状外 alpha=0 且 RGB 已清零，premultiplied 兼容）。
pub struct Fp16Img {
    pub bytes: Vec<u8>,
    pub w: i32,
    pub h: i32,
}

impl Fp16Img {
    /// 从 f16 像素缓冲构造（零拷贝 reinterpret；half::f16 为 repr(transparent)
    /// u16，内存布局与 u8 字节流逐字节一致）。
    pub fn from_f16(mut v: Vec<half::f16>, w: i32, h: i32) -> Self {
        let ptr = v.as_mut_ptr() as *mut u8;
        let len = v.len() * 2;
        let cap = v.capacity() * 2;
        std::mem::forget(v);
        let bytes = unsafe { Vec::from_raw_parts(ptr, len, cap) };
        Self { bytes, w, h }
    }
}

/// 显示阶段（命令通道 SetStage；见模块注释两阶段状态机）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Awake,
    Annotate,
}

/// 窗口线程命令（rect 均为**屏幕物理坐标**，线程内转并集坐标）。
enum Cmd {
    /// 选区 hole（拖拽期选区；None = 全屏压暗）+ 形状模式（0=rect/1=ellipse/
    /// 2=free 多边形）+ 多边形点列（屏幕物理坐标，free 时非空）。仅 Awake 生效。
    /// 一步到位：亮区精确等于选区形状（椭圆→椭圆、自由形→自由形），不再矩形包围盒。
    Dim(Option<Rect>, u8, Vec<[f32; 2]>, u64),
    /// D41：清 hover 状态/亮区/边框/标题（确认点击、模式切走时立即清）。
    ClearHover,
    /// 阶段切换：Annotate 时立即跑一次 dim(hole=None) + 模糊链。
    /// f32 = 初始 blur_mix（③ 仅 Annotate 有意义：1.0=全模糊默认；单选区渐显
    /// 路径传 0.0 起步，由后续 ResultMove(mix) 逐拍推到 1）。u64 = 显示状态代际。
    Stage(Stage, f32, u64),
    /// 成品图 FP16 纹理 + 屏幕放置 rect（并集坐标由线程换算）+ 圆角半径 px
    /// （0 = 无圆角——ellipse/free 形状透明已烘焙在纹理 alpha）。
    Result {
        img: Fp16Img,
        /// A′：SDR 屏显示用的映射纹理（与导出同一 tonemap_fp16_frame 产出的线性
        /// SDR 0~1）；拓扑无 SDR 屏时 None（不建、不采样）。
        mapped: Option<Fp16Img>,
        rect: Rect,
        radius: f32,
        /// 2.1a：选区形状（0=rect/1=ellipse/2=free）——绿框描边形状判别。
        shape: u8,
        /// D33：自由形结果距离场数据（f16·由结果 alpha 的 EDT 得到）——在 place
        /// 工作线程预计算后随 Result 一起送达；hdr-layer 渲染线程只做纹理上传
        /// （不在渲染线程跑 EDT）。非 free/尺寸非法时 None。
        sd_data: Option<Vec<half::f16>>,
        /// 显示状态代际（place 时前端递增；后端旧代际命令一律丢弃）。
        gen: u64,
    },
    /// 成品图放置 rect + 圆角半径 px 更新（完成态滚轮缩放/双击复位：纹理复用，
    /// 不重新上传；radius 随缩放等比变化——与 <img> CSS border-radius 视觉对齐）。
    ResultMove {
        rect: Rect,
        radius: f32,
        mix: Option<f32>,
        gen: u64,
        /// D57：同一会话内连续移动的单调序号（前端每次派发递增）——
        /// 后端只应用 >= 已应用序号的命令，乱序/迟到旧位置丢弃（0=旧调用方恒放行）。
        seq: u64,
    },
    /// 完成态 → 编辑态：清成品图/预览 + 回 Awake（无模糊，hole 恢复拖拽驱动）。
    Reset(u64),
    /// 取色器原生胶囊（R2）：屏幕物理矩形 + 芯片颜色（scRGB 线性全值，>1 为
    /// HDR 真亮度）。None = 隐藏。胶囊底色/边框/阴影/色块全部由后端 SDF 绘制，
    /// 前端只负责在其上画文字——取色「采样→显示」整条链归后端。
    PickCap(Option<Rect>, [f32; 3]),
    /// Bug B（2026-10-17）：显示模式切 SDR 预览——第二行「HDR 内容 × HDR 显示」用户
    /// 点「更改显示模式到 SDR」时前端下发。on=true → run_composite 置 cb.anno[1]，
    /// PSMain 对成品图整片采 t3(result_sdr tonemap，与导出同源) 而非 t1(raw HDR)；
    /// 标注层(t5)不受影响仍叠于其上。第一/三行 InSdrRegion 已恒采 SDR，本标志冗余
    /// 但无害；前端按 plan.view 同步（H1：视图唯一来源 = plan）、Cmd::Reset 清零，其余场景零回归。
    SetSdrPreview(bool),
    /// 改映射方式重映射（2026-10-19）：主工具栏 [全映射▾] 处理方式/强制类型切换后
    /// 前端下发**新 tonemap 纹理**（commands 层用原始帧 + 逐屏 override_screens 重跑
    /// 与导出同源映射）——仅更新 result_sdr（t3），rect/圆角/形状沿用现有（raw t1 不动）。
    /// 根因：迁移后前端 <img> 恒隐藏，旧「crop_region_png → img blob」重映射链路
    /// 死路——显示真源是 result_sdr，必须在后端显示管线层重映射（层级教训）。
    ResultSdr(Fp16Img),
    /// 标注锚定 SDR 白（不变量：域内 SDR 白 WYSIWYG·标注只 ×anchor）：commands 层每次
    /// 装配显示帧时下发当前显示域的 SDR 白（nits）——recompose 据此经
    /// `core::save::anno_anchor(sdr_preview, sdr_white)` 算 anchor（HDR 预览 →
    /// white_scale=sdr_white/80；SDR 预览 → 1.0）交 compose Over pass 对标注恒做
    /// `anno.rgb × anchor`（微软官方：SDR 内容合成进 FP16 scRGB 须 × SdrWhite/80）。
    /// 不再携带 mode/lut/mask/cs/sh 等映射参数（那些仅服务底图 tonemap·标注不套）。
    SetAnnoSdrWhite {
        sdr_white: f32,
    },
    /// 手势自驱（P3）：Some=进入手势（后端每帧自读光标算 hole，不再由前端逐 move
    /// 推 Dim）；None=结束。坐标换算与增量重绘复用 `Cmd::Dim` 路径，见 run_layer
    /// 的驱动段。free 形状不走本机制（仍由前端点列驱动）。
    Gesture(Option<crate::gestures::Spec>),
    /// D10（R3-B4）：完成态过渡动画——起点 = 选区原位、终点 = 已完成放置矩形。
    /// S1 起唯一呈现路径 = PSMain 按 `result.rect` 绘制（矩形/椭圆/自由同一条），
    /// 本线程按缓动曲线逐拍写 `result.rect`（并推背景模糊/圆角）。
    /// `done` 在动画到期收口时回 true；无 result 时回 false（调用方直接进完成态）。
    PlaceAnimation {
        from: Rect,
        to: Rect,
        duration_ms: u32,
        /// cubic-bezier 四点 x1,y1,x2,y2（与前端动效令牌同源）
        bezier: [f32; 4],
        /// 起点圆角 px（逐拍按宽度比缩到终点）
        radius: f32,
        gen: u64,
        done: std::sync::mpsc::Sender<bool>,
    },
    /// 2.2：标注元素列下发（成品图物理像素）——标注恒由后端构建/重绘 D2D1（旧 NLS_HDR_ANNO
    /// 离屏 FP16 靶（compose 合成层·恒开；Canvas 2D 已退役）。
    /// 2.2-d：`selected`/`hover` = 选中/悬停候选元素 id，后端据此在 t5 垫画高亮光晕。
    /// 2.2(e)：`disp_scale` = 前端 dispScale（画布显示比例·UI 覆盖 Pass 线宽反补偿）。
    Anno {
        els: Vec<AnnoEl>,
        selected: Option<i64>,
        hover: Option<i64>,
        disp_scale: f32,
        /// 2.3 文字输入光标（UI 覆盖层闪烁竖线·前端 caret Some/None toggle）。
        caret: Option<CaretRect>,
        /// 2.5 橡皮擦指示器（UI 覆盖层空心圆环·前端 eraser Some/None toggle）。
        eraser: Option<EraserRing>,
    },
    /// 销毁窗口退出线程（dismiss 专用）。
    Dismiss,
}

// SDR 屏区域槽数上限 `SDR_RECT_MAX` 已下沉 `gpu_util`（与 compose cb / 两处 HLSL 同真源）。

/// free 多边形 hole 点列上限（点纹理宽 = POLY_MAX×1 R32G32_FLOAT）。前端自适应
/// 细分（Catmull-Rom bezier 采样）+ 抽稀保证 ≤ 此值；CSDim even-odd O(n)/像素，
/// 上限约束拖拽期 GPU 成本（典型自由形 bbox ~1-3ms/拍）。
const POLY_MAX: usize = 512;

/// 2.2(e) 马赛克块化数据纹理上限（rect 纹理宽 = MOSAIC_MAX×2 R32G32B32A32_FLOAT，
/// 每马赛克 2 texel：[2i]=rect(x0,y0,x1,y1)、[2i+1].x=block，均成品图本地像素）。
/// 超出截断（典型马赛克数 ≪ 此值）。32×MOSAIC_MAX 字节须 256 对齐（Map RowPitch
/// 免填充，同 DYNAMIC 直写范式）；64×2×16=2048 ✓。
const MOSAIC_MAX: usize = 64;

/// 共享常量缓冲（dim cs / composite ps 共用；HLSL cb 声明需与之一致，16 字节对齐——
/// 尾部 sdr_rects/blur_mix/border/anno 仅 composite ps 读；S3 追加 hint/sel_bbox/
/// hint_cfg 仅 composite ps 的选区边框分支读；D41 追加 hover_rect/hover_title/
/// hover_style 仅 composite ps 的 hover chrome 分支读）。
/// 模糊按屏 clamp 参数（与 CS_DOWN_SRC/CS_BLUR_SRC 的 cbuffer 逐字节一致）。
#[repr(C)]
#[derive(Clone, Copy)]
struct BlurCb {
    rects: [[f32; 4]; 4],
    params: [f32; 4], // x=显示器数量
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Cb {
    /// dim cs：hole 矩形 x0,y0,x1,y1（并集坐标，hole 启用时生效）；
    /// ps：x=成品图圆角半径（px，≤0 禁用——矩形选区与 <img> CSS 圆角对齐）
    hole: [f32; 4],
    /// dim cs：x=遮罩启用(1)/禁用(0)，y=压暗系数；z/w 保留（S2 起形状模式/点数
    /// 不再进 cb——形状只存在于遮罩纹理）。ps：x=背景模式
    /// （0=dim 纹理 1:1、1=blur 纹理放大）、y=显示增益（PSMain `×Anno.w` 读；
    /// 唯一来源 `core::display::display_gain`）、w=预乘输出标志
    /// （1=WinRT Composition PREMULTIPLIED swapchain：输出带真实 alpha；
    /// 0=回退 ForHwnd IGNORE：输出恒 alpha=1）
    param: [f32; 4],
    /// ps：成品图放置 rect（x1<=x0 时禁用）
    result_rect: [f32; 4],
    /// dim cs（S2）：遮罩有效区 xyxy（并集局部物理像素；x1<=x0 时禁用）。
    /// ps（S1）：选区边框模式 = 遮罩有效区（距离场采样范围）；结果边框模式为 0。
    mask_rect: [f32; 4],
    /// ps：backbuffer 全尺寸 w,h（blur 放大采样 uv 换算）
    full_wh: [f32; 4],
    /// ps：成品图纹理尺寸 w,h（uv 换算）；zw 保留槽（恒 1，布局对齐）
    tex_wh: [f32; 4],
    /// dim cs：本次 dispatch 区域原点（增量重写偏移；全屏 = 0,0）
    origin: [f32; 4],
    /// ps：SDR 屏区域 xyxy（并集本地坐标，最多 SDR_RECT_MAX 个；未用槽零填充
    /// → `px<0` 恒不命中，无需 count）。成品图/前景跨到 SDR 屏时 PS 内高光
    /// tonemap 防 DWM 裁白爆炸（2026-09-19）。dim cs 不读。
    sdr_rects: [[f32; 4]; SDR_RECT_MAX],
    /// D47（S2 亮度过渡）：from 遮罩有效区 xyxy（并集局部物理像素；全 0 = 无
    /// from 遮罩）。dim cs 用 `Param.w` = 目标（新）遮罩覆盖率权重：新目标
    /// 覆盖率为 `cov1 * w + cov2 * (1 - w)`；稳态 w=1 时与旧单遮罩公式逐位一致。
    /// ps 不读。
    mask2_rect: [f32; 4],
    /// ps：完成态背景模糊混合 blur_mix（x∈[0,1]：0=清晰压暗底、1=全模糊）。
    /// mode1(Annotate) 用它在 dim 清晰底与 small1 模糊底间 cross-fade，随完成态
    /// 移动动画逐帧递增实现「随移动逐渐模糊」；x=1 与旧「一次性全模糊」逐字节一致。
    /// dim cs 不读（结构完整性）。
    blur_mix: [f32; 4],
    /// ps：S1 边框（唯一画源 PSMain）：x=mode（0 无 / 1 成品图边框 / 2 选区边框）、
    /// y=shape（0=rect/1=ellipse/2=free；成品图边框用）、z=线宽 px、w=alpha。
    /// dim cs 不读（结构完整性）。
    border: [f32; 4],
    /// ps：2.2 标注层：x=enable(0/1)。无标注时 0=不采样 t5=零回归（门控已退役·恒开）。
    /// 标注靶（D2D1 离屏 FP16 scRGB·预乘）与成品图同 uv 叠于 ResultRect 内 over 合成。
    /// y=SDR 预览标志（Bug B·2026-10-17）；z=马赛克数量；
    /// w=显示增益（B3-b）：PSMain 在 HDR 屏区域 `×Anno.w`；值只来自
    /// `core::display::display_gain`（唯一策略、唯一应用点）。
    /// dim cs 不读（结构完整性）。
    anno: [f32; 4],
    /// ps（S3）：选区边框直觉提示：x=hover zone 编码（0=无/1=左/2=右/3=上/4=下/
    /// 5=左上/6=右上/7=左下/8=右下）、y=悬停线宽 px、z=虚线实段 px、w=虚线周期 px。
    /// 非选区边框模式不读（恒 0 或占位）。
    hint: [f32; 4],
    /// ps（S3）：选区外接框 xyxy（并集局部物理像素）——悬停区域与虚线参数化用。
    sel_bbox: [f32; 4],
    /// ps（S3/D27）：提示配置：x=命中带半宽 px（与 `core::edge_hint::HIT_BAND_PX`
    /// 同源）；y=边框 SDR 白锚定倍率（当前边框所在屏 white/80，≥1；0=按 1 处理）——
    /// 边框是软件 UI 色，必须与同屏 WebView SDR UI 同亮度基准；zw 保留。
    /// dim cs / pick cap 不读（追加在尾部，既有字段偏移不变）。
    hint_cfg: [f32; 4],
    /// D41：窗口模式 hover 原生 chrome（仅 Awake + window hover 时非 0）
    /// hover_rect = 完整窗口框（并集局部物理像素 xyxy；x1<=x0 禁用）；
    /// hover_title = 标题胶囊/文本纹理绘制框（xyxy；x1<=x0 禁用）；
    /// hover_style = x 框线宽物理 px、y 框 alpha、z 外侧阴影宽物理 px、
    /// w 圆角半径物理 px（D43；0=直角）。
    /// hover_title_style = D43：x 标题 alpha（过渡淡入淡出；yzw 保留）。
    hover_rect: [f32; 4],
    hover_title: [f32; 4],
    hover_style: [f32; 4],
    hover_title_style: [f32; 4],
}

/// 动态放置图（成品图/预览帧）：纹理 + SRV + 并集坐标放置 rect。
struct PlacedImg {
    /// 纹理对象持有（防释放；渲染只用 SRV，字段本身不读）
    #[allow(dead_code)]
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    rect: Rect,
    /// 圆角半径（px，成品图矩形选区用；预览恒 0）
    radius: f32,
    w: i32,
    h: i32,
    /// 2.1a：选区形状（0=rect/1=ellipse/2=free）——成品图绿框描边用；默认 0。
    shape: u8,
}

/// WinRT Composition 呈现上下文（D34 P-1，D34 P-3 拆成四层内容源）。
///
/// 对象树（底→顶）：
/// 1. `content`（bg sharp）：原整帧交换链上的 PSMain mode0（清晰压暗底 + 选区
///    边框/悬停；Annotate 时 = dim_tex 全屏压暗，无成品图/无边框）。
/// 2. `blur`（bg blur）：独立全窗 FP16 surface，PSMain mode1 + blur_mix=1
///    （sharp=dim_tex、blur=small1）；cross-fade 由 SpriteVisual.Opacity 表达当前
///    blur_mix（Awake 恒 0，Annotate=blur_mix）。
/// 3. `result`：成品图 raw/mapped + 标注（真实内容源 = compose Tex_Final；compose
///    未就位时旧 v1 通路）经 `PS_RESULT` 烘进结果尺寸 surface，`SpriteVisual`
///    Size/Offset = 当前 result.rect（姿态由每拍该 rect 更新，本步不做合成器动画）。
/// 4. `border`：成品图边框 `ShapeVisual`（rect=圆角矩形几何/ellipse=椭圆/free=路径，
///    3px 居中描边、几何外扩 1.5px 以对齐现 PSMain 的「形状外 3px」语义；颜色
///    `CompositionColorBrush` 已由 DWM 按 SDR 白自动锚定，勿再 ×anchor），
///    **z-order 最上**（用户裁定 2026-12-15：边框压标注），在 result 之上。
/// 5. 取色胶囊（P-2）在 root 顶层（晚于上述四层 InsertAtTop）。
///
/// 任一层构建/更新失败 → 隐藏分层对象并降级整帧 PSMain 单 surface（P-1 行为），
/// 不崩溃、画面语义不变（见 `degrade_split`）。字段全部持有防释放；声明顺序 =
/// drop 顺序（先子后根、最后 compositor）。
struct WinComp {
    #[allow(dead_code)]
    brush: CompositionSurfaceBrush,
    #[allow(dead_code)]
    surface: ICompositionSurface,
    content: SpriteVisual,
    /// D34 P-3：背景模糊层（全窗独立 surface；None = 分层未建成，走整帧回退）。
    blur: Option<BlurLayer>,
    /// D34 P-3：结果层视图（sprite 常驻以固定 z 序；surface 随结果尺寸重建）。
    result: Option<ResultView>,
    /// Awake 矩形选区的独立亮框窗口（只覆盖选区的小 top-level 窗口）。
    /// 主窗口（6720×2160 压暗底）在整个拖动期间不再发生任何视觉树变更。
    reveal_window: Option<RevealWindow>,
    /// D34 P-3：成品图边框 ShapeVisual（同上，常驻固定 z 序）。
    border: Option<BorderView>,
    /// D51：矩形缩放过渡的廉价边框层（同上，z 序在 border 之上、取色胶囊之下）。
    cheap: Option<CheapBorder>,
    /// D34 P-3：四层分层通路是否生效。false = 整帧 PSMain 单 surface（P-1 行为）。
    split: bool,
    /// 退出淡出（Cmd::Dismiss）在 root 上做 Opacity 1→0 的 WinRT 关键帧动画。
    root: ContainerVisual,
    #[allow(dead_code)]
    target: DesktopWindowTarget,
    compositor: Compositor,
}

/// D34 P-3：背景 blur 层（全窗独立 composition swapchain + SpriteVisual）。
struct BlurLayer {
    swapchain: IDXGISwapChain4,
    #[allow(dead_code)]
    surface: ICompositionSurface,
    #[allow(dead_code)]
    brush: CompositionSurfaceBrush,
    sprite: SpriteVisual,
    opacity: f32,
}

/// 矩形选区 Clip 呈现的选区边框（四条原生虚线边；仅在 Clip 模式替代 PSMain
/// 边框，退出 Clip 模式后由原路径重绘精确边框。虚线由渐变刷重复实现，
/// 避开了 CompositionShape 每拍重建几何带来的 D2D/DWM 停顿）。
struct RevealBorder {
    edges: [SpriteVisual; 4],
    /// 每条边一支的虚线渐变刷（W 方向重复）；悬停时只改刷的实段颜色。
    brushes: [CompositionLinearGradientBrush; 4],
    /// 当前每条边是否处于悬停高亮（避免重复提交颜色属性）。
    hover: [bool; 4],
}

/// Awake 矩形选区的独立亮框窗口：
/// 主 overlay 窗口（全并集压暗底）保持完全静态；拖动时只移动/缩放这个小 top-level
/// 窗口（选区 + 边框外扩 4px），窗口内用 Stretch=None 的 surface brush 1:1 采样
/// 冻结帧。DWM 只需重合成小窗口的旧/新矩形（只落在落点屏适配器），不再让主窗口
/// 的整块 6720×2160 表面在每次选区变化时被跨适配器重新合成。
/// 尺寸标签纹理上限（物理像素；足够 200% 缩放下 "1920 × 1080 px" 胶囊）。
const LABEL_TEX_W: u32 = 400;
const LABEL_TEX_H: u32 = 80;

/// 0.1.17：亮框内椭圆/自由形的轮廓签名（决定何时重建 WinRT 几何）。
/// 矩形不使用（沿用四条渐变虚线边）。`poly` 为相对选区 bbox 的局部点列（free 模式）。
#[derive(Clone, PartialEq)]
struct RevealShapeSig {
    mode: u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hover: bool,
    poly: Vec<[f32; 2]>,
}

struct RevealWindow {
    hwnd: HWND,
    #[allow(dead_code)]
    target: DesktopWindowTarget,
    #[allow(dead_code)]
    root: ContainerVisual,
    frame: SpriteVisual,
    frame_brush: CompositionSurfaceBrush,
    border: RevealBorder,
    /// 原生尺寸标签（0.1.16）：小 BGRA8 composition swapchain + D2D/DirectWrite 胶囊
    /// 文本。随亮框窗口移动；仅尺寸文本变化才重画（移动/仅悬停不重画）。不经过全
    /// 并集 WebView2，因此拖拽中恢复实时 W×H 不会让 DWM 整窗重合成。
    label_swap: IDXGISwapChain4,
    /// D2D 渲染靶（BGRA8 纹理；D2D 画入后 CopyResource 到 label_swap 背缓冲再 Present）。
    label_tex: ID3D11Texture2D,
    #[allow(dead_code)]
    label_surface: ICompositionSurface,
    #[allow(dead_code)]
    label_brush: CompositionSurfaceBrush,
    label_sprite: SpriteVisual,
    label_renderer: crate::hdr_chrome::TitleRenderer,
    label_text: String,
    label_w: f32,
    label_h: f32,
    /// 0.1.17：椭圆/自由形的亮框几何。frame 挂 `shape_clip`（几何裁剪，只显示形状内的
    /// 冻结帧）；轮廓由独立 `shape_visual` 描边（虚线按弧长、线宽 3/4px、外扩 th/2）。
    /// 与矩形共用同一小窗口/标签/冻结帧，不再走 CSDim+PSMain。
    shape_clip: CompositionGeometricClip,
    clip_ellipse: CompositionEllipseGeometry,
    clip_path: CompositionPathGeometry,
    /// 当前挂在 frame 上的裁剪几何：0 无 / 1 ellipse / 2 path
    clip_kind: u8,
    shape_visual: ShapeVisual,
    shape_stroke: CompositionSpriteShape,
    shape_ellipse: CompositionEllipseGeometry,
    shape_path: CompositionPathGeometry,
    /// 路径源保活（裁剪用原始多边形；轮廓用外扩多边形）。
    clip_path_keep: Option<(CompositionPath, IGeometrySource2D)>,
    shape_path_keep: Option<(CompositionPath, IGeometrySource2D)>,
    shape_factory: ID2D1Factory,
    shape_color: CompositionColorBrush,
    shape_sig: Option<RevealShapeSig>,
    visible: bool,
}

/// D34 P-3：结果层当前 surface（尺寸 = 成品图纹理尺寸；换尺寸/换结果时重建）。
struct ResultSurf {
    swapchain: IDXGISwapChain4,
    #[allow(dead_code)]
    surface: ICompositionSurface,
    #[allow(dead_code)]
    brush: CompositionSurfaceBrush,
    w: u32,
    h: u32,
}

/// D34 P-3：结果层视图。`sprite` 常驻 root（固定 z 序在 border 之下）；`surf`
/// 仅在结果在位时存在（内容/参数变化时重绘并 Present）。
struct ResultView {
    sprite: SpriteVisual,
    surf: Option<ResultSurf>,
    offset: (f32, f32),
    size: (f32, f32),
    visible: bool,
}

/// D34 P-3：成品图边框签名（只在形状/矩形/圆角/结果代际变化时改几何）。
#[derive(Clone, Copy, PartialEq, Eq)]
struct BorderSig {
    shape: u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius_q: i32,
    gen: u64,
}

/// D34 P-3：成品图边框 ShapeVisual + 三种几何（rect=圆角矩形 / ellipse=椭圆 /
/// free=路径；含 1.5px 外扩）+ 颜色刷。ShapeVisual.Size 恒 = 整窗（绝不设成
/// 形状 bbox，否则描边被裁剪——spike round2 实测）。
struct BorderView {
    visual: ShapeVisual,
    shape: CompositionSpriteShape,
    rect_geo: CompositionRoundedRectangleGeometry,
    ell_geo: CompositionEllipseGeometry,
    path_geo: CompositionPathGeometry,
    #[allow(dead_code)]
    color_brush: CompositionColorBrush,
    factory: ID2D1Factory,
    /// 当前挂到 shape 的几何：0 无 / 1 rect / 2 ellipse / 3 path
    kind: u8,
    visible: bool,
    last_sig: Option<BorderSig>,
    /// 当前自由形路径源（保持 IGeometrySource2D 存活；CompositionPath 由
    /// D2D 几何 COM 包装创建）。
    path_keep: Option<(CompositionPath, IGeometrySource2D)>,
    /// D34 P-4：自由形 PathKeyFrameAnimation 的终点路径（动画期间保活；收口后清空）。
    anim_path_end: Option<(CompositionPath, IGeometrySource2D)>,
}

/// D51/D53：缩放过渡的"廉价边框层"（几何/尺寸静态，仅 Offset/一维 Scale/静态
/// RotationAngle 变换动画）。规避 ShapeVisual 的 Size/CornerRadius/Scale 或
/// Path/Center+Radius 几何动画（实测会在 ~220ms 触发一次 60–90ms DWM/D2D 重建
/// 停顿）；1:1 平移过渡（窗口/普通区域）不启用本层，仍走既有 ShapeVisual 路径。
/// 颜色刷与现边框同源（CompositionColorBrush，DWM 自动 SDR 白锚定）；终态收口隐藏
/// 本层，由现有 ShapeVisual 边框按终态几何精确显示（终态像素与改前逐值一致）。
/// D53 扩展：椭圆 = 128 段固定 3px 厚精灵段（弦逼近，旋转/法线静态，仅 Offset +
/// 长度 1D Scale）；自由形 = 偏移多边形每条边一段固定 3px 厚精灵段 + 顶点圆角
/// 连接点（静态圆几何 ShapeVisual，仅 Offset 平移，与 D51 弧角同侧）。
struct CheapBorder {
    /// [上, 下, 左, 右]：水平边基础 Size=(1,3) 沿 x 缩放；垂直边 Size=(3,1) 沿 y 缩放。
    edges: [SpriteVisual; 4],
    /// [左上, 右上, 右下, 左下]：固定半径弧角 ShapeVisual（静态几何，仅 Offset 平移）。
    corners: [ShapeVisual; 4],
    corner_geos: [CompositionPathGeometry; 4],
    /// 弧角路径源保活（半径变化重建时整体替换）。
    corner_sources: Vec<(CompositionPath, IGeometrySource2D)>,
    /// D53：椭圆/自由形段精灵池（基础 Size=(1,3) 水平，RotationAngle 静态，Scale.x=长度）。
    segs: Vec<SpriteVisual>,
    /// D53：自由形顶点圆角连接点池（固定半径 1.5 的实心圆 ShapeVisual，仅 Offset）。
    dots: Vec<ShapeVisual>,
    dot_geos: Vec<CompositionEllipseGeometry>,
    dot_shapes: Vec<CompositionSpriteShape>,
    /// 本次过渡激活的段数/连接点数（0 = 矩形路径）。
    active_segs: usize,
    active_dots: usize,
    #[allow(dead_code)]
    color_brush: CompositionColorBrush,
    factory: ID2D1Factory,
    /// 当前角几何半径（×1024 定点；None=未建）。
    radius_q: Option<i32>,
    visible: bool,
}

/// 取色胶囊内容签名（与 P-1 前 DComp `bake_pick_cap` 同义）：尺寸、芯片色或
/// 所在屏 SDR 白锚定任一变化 → 重绘小 swapchain；仅移动 → 只改 SpriteVisual.Offset。
#[derive(Clone, Copy, PartialEq, Eq)]
struct CapKey {
    w: u32,
    h: u32,
    chip_q: [i32; 3],
    /// 亮度锚定（×1024 定点）：胶囊跨屏移动时尺寸/色块可能不变、只有锚定变，
    /// 不进签名会命中缓存沿用旧屏亮度（HDR↔SDR 来回移动时肉眼可见）
    anchor_q: i32,
}

/// 取色胶囊 WinRT 载体（D34 P-2）：独立小 FP16 scRGB composition swapchain
/// （物理 w×h + CAP_PAD×2）+ 挂在本层 root 上的 SpriteVisual（整帧内容之上）。
/// 尺寸变化时重建 swapchain/surface/brush 并复用同一 sprite；字段全持有防释放。
struct PickCap {
    swapchain: IDXGISwapChain4,
    #[allow(dead_code)]
    surface: ICompositionSurface,
    #[allow(dead_code)]
    brush: CompositionSurfaceBrush,
    sprite: SpriteVisual,
    sw: u32,
    sh: u32,
    key: Option<CapKey>,
    active: bool,
    offset: (f32, f32),
}

/// WinRT Composition 线程公寓（D34 P-1）：`RoInitialize(RO_INIT_SINGLETHREADED)` +
/// 保活的 `DispatcherQueueController`。WinRT Composition 对象线程亲和，必须在
/// hdr_layer 窗口线程初始化；DQ 负责提交组合批次（退出淡出 StartAnimation 后泵一次）。
/// run_layer 中本结构早于 cleanup/WinComp 声明 → 更晚 drop：先释放 WinComp，再释放
/// DQ 控制器，最后平衡 RoUninitialize。
struct WinComApartment {
    ro_initialized: bool,
    dq: Option<DispatcherQueueController>,
}

impl WinComApartment {
    fn init() -> Self {
        let ro_initialized = match unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
            Ok(()) => true,
            Err(e) => {
                crate::nlog_warn!(
                    "[hdr-layer] RoInitialize(STA) 失败（{e:?}），WinRT Composition 不可用"
                );
                false
            }
        };
        let dq = if ro_initialized {
            let opts = DispatcherQueueOptions {
                dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_ASTA,
            };
            match unsafe { CreateDispatcherQueueController(opts) } {
                Ok(c) => Some(c),
                Err(e) => {
                    crate::nlog_warn!(
                        "[hdr-layer] CreateDispatcherQueueController 失败（{e:?}），WinRT Composition 不可用"
                    );
                    None
                }
            }
        } else {
            None
        };
        Self { ro_initialized, dq }
    }

    fn ready(&self) -> bool {
        self.dq.is_some()
    }
}

impl Drop for WinComApartment {
    fn drop(&mut self) {
        // 先释放 DQ 控制器（WinRT 对象），再平衡 RoInitialize。
        self.dq.take();
        if self.ro_initialized {
            unsafe { RoUninitialize() };
        }
    }
}

/// 泵窗口消息 `ms` 毫秒（1ms 粒度）：刷新 WinRT Composition 的 DispatcherQueue
/// 批处理。只用于首帧上屏前与退出淡出 StartAnimation 后的一次性提交（与旧 DComp
/// 的显式 Commit 等价）；不参与渲染节拍，不产生 Present。
unsafe fn pump_winrt_batch(ms: u64) {
    let t0 = std::time::Instant::now();
    let mut msg = MSG::default();
    while t0.elapsed() < std::time::Duration::from_millis(ms) {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// D3D 渲染上下文（窗口线程私有）。
///
/// **统一显示模型**：压暗/模糊/成品图/标注/边框全部由唯一合成路径（PSMain →
/// 整帧交换链）承载，D16 压暗**唯一载体 = CSDim**（GPU 遮罩乘算，矩形/椭圆/自由
/// 同一处数学）。呈现面由 WinRT Composition 的 SpriteVisual 承载（见 `WinComp`）；
/// 命令只改 CSP 参数并 Present，交互期零额外全屏 Draw。
struct HdrCtx {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swapchain: IDXGISwapChain4,
    /// P4：帧延迟可等待对象句柄（0 = 不可用，退回原节拍）。
    /// 渲染**前**等它 → 不在 Present 内部空等一整帧（微软 DXGI 1.3 低延迟范式）。
    frame_wait: isize,
    /// 取色胶囊（D34 P-2）：独立小 FP16 composition swapchain + SpriteVisual，
    /// 挂在 WinRT root 上、整帧内容 SpriteVisual 之上。None = 尚未创建/本会话未用取色。
    /// 声明在 `winrt` 之前（先于 root/compositor drop）。
    pick_cap: Option<PickCap>,
    /// WinRT Composition 呈现上下文（Some = 真透明路径生效；None = 回退 ForHwnd
    /// IGNORE）。持有防释放：target/surface 生存期 = swapchain 呈现生存期。
    winrt: Option<WinComp>,
    /// D16：压暗外系数（scRGB 线性域「保留比」），建上下文时由
    /// `core::display::dim_keep_linear` 按 monitors 真源（显示模式 + SDR 白点）
    /// 算好，CSDim 逐像素按屏取用。`dim_keep_sdr` / `dim_keep_hdr` 是**同一个
    /// 换算函数**的两个屏域取值；矩形/椭圆/自由共用它们（只有一处数学）。
    dim_keep_sdr: f32,
    dim_keep_hdr: f32,
    /// P1（按需呈现）：已 Present 的帧数。用 Cell 使只读路径（selftest_frame 等）
    /// 也能计数——「静止 10s 帧数不增」是"无变化零 Present"的客观证据；会话收尾
    /// 打一行 INFO（见 run_layer 循环之后）。
    presented: std::cell::Cell<u32>,
    /// PS Param.w：预乘输出标志（= winrt.is_some()，run_composite 填 cb 用）
    premult: bool,
    /// A：原始帧（全并集，SRV）
    src_tex: ID3D11Texture2D,
    src_srv: ID3D11ShaderResourceView,
    /// B：压暗输出（全并集，SRV+UAV；_tex 仅持有防释放，渲染用视图）
    #[allow(dead_code)]
    dim_tex: ID3D11Texture2D,
    dim_srv: ID3D11ShaderResourceView,
    dim_uav: ID3D11UnorderedAccessView,
    /// 降采样/模糊 ping-pong（1/4 尺寸，SRV+UAV；模糊链终点 = small1；
    /// _tex 仅持有防释放，渲染用视图）
    #[allow(dead_code)]
    small0_tex: ID3D11Texture2D,
    small0_srv: ID3D11ShaderResourceView,
    small0_uav: ID3D11UnorderedAccessView,
    #[allow(dead_code)]
    small1_tex: ID3D11Texture2D,
    small1_srv: ID3D11ShaderResourceView,
    small1_uav: ID3D11UnorderedAccessView,
    /// 全屏三角形 VS + 合成 PS + compute
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    /// 诊断 PS（无条件红色，不读 cbuffer/纹理）
    ps_diag: ID3D11PixelShader,
    /// 取色器原生胶囊 PS（圆角底/边框/阴影/芯片 → 预乘 FP16）。
    /// D34 P-2：由 `render_pick_cap` 绘制独立小 FP16 swapchain（胶囊底按所在屏
    /// SDR 白锚定，芯片保持采样 raw HDR）。
    ps_pick_cap: ID3D11PixelShader,
    /// D34 P-3：仅结果层 PS（把 compose Tex_Final / 旧 v1 raw+mapped 内容按与
    /// PSMain 相同的域/圆角/增益语义写进结果尺寸 surface → SpriteVisual 拉伸放置）。
    ps_result: ID3D11PixelShader,
    /// 光栅化状态（CullMode=None：全屏三角形免绕序依赖）
    rs: ID3D11RasterizerState,
    cs_dim: ID3D11ComputeShader,
    cs_down: ID3D11ComputeShader,
    cs_blur: ID3D11ComputeShader,
    sampler: ID3D11SamplerState,
    cb: ID3D11Buffer,
    /// S2 遮罩纹理（R16_FLOAT 单通道，并集尺寸，FP16 精度域与目标层一致）：
    /// `core::mask::MaskSpec::rasterize` 的覆盖率（0=选区外 1=选区内，1px AA）
    /// 由 CPU 一次生成、按 MaskKey 变化时只上传 bbox 子块（UpdateSubresource box）。
    /// CSDim t1 直接按并集局部像素坐标 Load：`f = lerp(外系数, 1.0, mask)`
    /// （外系数按屏取 `HdrCtx::dim_keep_sdr` / `dim_keep_hdr`，D16 统一换算），
    /// 压暗与亮区（hole）共用这一张遮罩（不再每帧按形状解析重算）。
    /// 桌面内容变化不重建（键只含形状/选区）。
    mask_tex: ID3D11Texture2D,
    mask_srv: ID3D11ShaderResourceView,
    /// D47（同一 S2 遮罩体系第二槽）：hover 亮度过渡的"from"遮罩（旧目标可见
    /// 区域）。与 `mask_tex` 同格式/同尺寸/同一 `MaskSpec::rasterize` 上传路径；
    /// 只在 hover 目标切换的过渡期与 `mask_tex`（新目标）一起被 CSDim 按权重混合，
    /// 不另立遮罩体系。CSDim t2 采样。
    #[allow(dead_code)]
    mask2_tex: ID3D11Texture2D,
    mask2_srv: ID3D11ShaderResourceView,
    /// S1 边框距离场（与 `mask_tex` 同一 MaskSpec 同一窗口；R16_FLOAT）：
    /// 选区框/成品图自由形状边框只按距离画环，形状不再决定呈现路径。
    mask_sd_tex: ID3D11Texture2D,
    mask_sd_srv: ID3D11ShaderResourceView,
    /// D26：选区边框虚线相位（`core::mask::rasterize_pair_arc` 的沿轮廓弧长，
    /// R32_FLOAT，与 mask_sd 同窗口同几何）：椭圆/自由形的真实等弧长参数；
    /// 矩形仍走 shader 轴坐标（本纹理对矩形为 0）。PSMain t7 Load。
    mask_arc_tex: ID3D11Texture2D,
    mask_arc_srv: ID3D11ShaderResourceView,
    /// 2.2(e) 马赛克块化数据纹理（R32G32B32A32_FLOAT MOSAIC_MAX×2×1 DYNAMIC）：
    /// PSMain t6 Load，落在马赛克 rect 内的像素把成品图采样 uv 吸附块网格中心
    /// （底图重采样像素化，取代前端 Canvas 降采样+最近邻放大）。会话级预分配，
    /// Cmd::Anno 下发时 Map(WRITE_DISCARD) 刷新；Anno.z=count 门控遍历。
    #[allow(dead_code)]
    mosaic_tex: ID3D11Texture2D,
    mosaic_srv: ID3D11ShaderResourceView,
    /// SDR 屏区域 xyxy（并集本地坐标，未用槽零填充）：run_layer 建上下文后
    /// 枚举显示器填充（会话级不变）；run_composite 逐帧填入 cb 供 PS tonemap。
    /// 模糊按屏 clamp 常量缓冲（2026-11-29 修「跨屏模糊渗色」）：显示器矩形列表
    /// （并集本地坐标）+ 数量，CSDown/CSBlur 用当前像素所在屏矩形 clamp 采样点。
    blur_cb: ID3D11Buffer,
    sdr_rects: [[f32; 4]; SDR_RECT_MAX],
    /// 并集原点（屏幕物理坐标）：result.rect 等放置 rect 为**并集本地坐标**
    /// （to_union 减原点存入），而屏/白点判定按**屏幕物理坐标**——显示链路
    /// 取显示增益（`display_gain_inputs_of_rect`）前须加回原点还原物理坐标（否则多屏
    /// 负原点拓扑下判域偏移 → SDR 预览增益误得 1.0 → HDR 屏上暗到看不清，与
    /// place 链 tgt_* 口径对齐）。run_layer 建上下文后填充（会话级不变）。
    union_origin: (i32, i32),
    /// 全并集尺寸（物理像素）：src/dim/blur 纹理尺寸 + dim/downsample/blur
    /// dispatch 基准 = backbuffer/viewport 尺寸（窗口恒全屏并集）
    w: u32,
    h: u32,
}

/// D41：选区 hole 源（Cmd::Dim，形状 0/1/2；与 hover 源分离，effective_hole 唯一解析）。
#[derive(Clone)]
struct SelHole {
    hole: Rect,
    mode: u8,
    poly: Vec<[f32; 2]>,
}

/// D41：hover 标题纹理 + 缓存键（标题文本 / scale·1000 / 完整窗口物理宽）。
type TitleKey = (String, u32, i32);

struct HoverTitle {
    key: TitleKey,
    tex: crate::hdr_chrome::TitleTexture,
}

fn title_key(h: &crate::hover::HoverSnapshot) -> TitleKey {
    (
        h.title.clone(),
        (h.scale * 1000.0).round().max(1.0) as u32,
        h.frame.width,
    )
}

/// D43：标题绘制引用（纹理键 + 布局基准 + 上/下档位）。
#[derive(Clone, Debug, PartialEq)]
struct TitleRef {
    key: TitleKey,
    monitor: Rect,
    scale: f64,
    /// 标题放框上（旧 CSS：框顶距屏顶 >30 逻辑）；放置时固定，动画中不抖动。
    above: bool,
}

/// D43：一帧 hover chrome 姿态（屏幕物理坐标；边框几何用 f32 便于平滑插值）。
#[derive(Clone, Debug, PartialEq)]
struct HoverPose {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    /// 圆角半径物理 px（0 = 直角）
    radius: f32,
    /// 边框 alpha（0..1；淡入/淡出）
    border_alpha: f32,
    /// 目标屏 scale（框线宽 = 2 逻辑 px × scale）
    scale: f32,
    /// 当前绘制的标题（纹理键 + 布局基准）
    title: Option<TitleRef>,
    /// 标题 alpha（0..1）
    title_alpha: f32,
}

/// D43：hover chrome 过渡类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HoverAnimKind {
    /// 旧窗→新窗（框/圆角几何插值 + 标题先淡出后淡入）
    Switch,
    /// 空桌面/无 chrome → 目标（同位置淡入）
    Enter,
    /// 离开/空桌面（同位置淡出）
    Leave,
}

/// D43：hover chrome 过渡状态（时长/起点姿态/终点姿态）。
#[derive(Clone)]
struct HoverAnim {
    t0: std::time::Instant,
    dur_ms: u32,
    kind: HoverAnimKind,
    from: HoverPose,
    /// 终点姿态；None = 淡出（离开）。
    to: Option<HoverPose>,
}

/// D44：hover chrome 过渡时长——统一动效令牌（不再自写 160/140/120）：
/// 进入与切换 = slow 220ms（与 CHROME_WAKE 同源）；离开 = exit 120ms。
/// D46：切换几何曲线改用统一 `standard`（CA 默认；见 `hover_pose_at`）。
const HOVER_SWITCH_MS: u32 = crate::motion::DURATION_SLOW_MS;
const HOVER_ENTER_MS: u32 = crate::motion::DURATION_SLOW_MS;
const HOVER_LEAVE_MS: u32 = crate::motion::DURATION_EXIT_MS;

fn lerp_f32(a: f32, b: f32, e: f32) -> f32 {
    a + (b - a) * e
}

/// D43/D44/D46：过渡时间线纯函数——t∈[0,1]、from→to（to=None = 淡出）→ 该时刻姿态。
/// - **切换（Switch）几何**：位置/圆角/scale 按统一 `standard` 曲线（Apple Core Animation
///   默认 kCAMediaTimingFunctionDefault）插值——这是屏幕内位置变化语义，尾段短、不"先冲后蹭"；
/// - **进入（Enter）几何/alpha** 与 **切换边框 alpha**：按统一入场曲线 `EASE_ENTER`（Ease Out）
///   插值（出现语义）；切换几何用 standard 时，边框可见度仍按入场语义收敛到 1；
/// - **离开**：原地淡出按统一退场曲线 `EASE_EXIT`（UIKit easeIn）插值；
/// - **标题**：同一纹理键 → alpha 直接按入场曲线插值；不同键 → 前半程旧标题按退场
///   曲线淡出、后半程新标题按入场曲线淡入（同一时刻只采样一张标题纹理，t=0.5 处两者 alpha 均为 0）。
fn hover_pose_at(kind: HoverAnimKind, t: f32, from: &HoverPose, to: Option<&HoverPose>) -> HoverPose {
    let tt = t.clamp(0.0, 1.0);
    let Some(to) = to else {
        let e = cubic_bezier_ease(crate::motion::EASE_EXIT, tt);
        return HoverPose {
            border_alpha: from.border_alpha * (1.0 - e),
            title_alpha: from.title_alpha * (1.0 - e),
            ..from.clone()
        };
    };
    let e_enter = cubic_bezier_ease(crate::motion::EASE_ENTER, tt);
    let e_geo = if kind == HoverAnimKind::Switch {
        cubic_bezier_ease(crate::motion::EASE_STANDARD, tt)
    } else {
        e_enter
    };
    let same_title = match (&from.title, &to.title) {
        (Some(a), Some(b)) => a.key == b.key,
        (None, None) => true,
        _ => false,
    };
    let (title, title_alpha) = if same_title {
        (to.title.clone(), lerp_f32(from.title_alpha, to.title_alpha, e_enter))
    } else if tt < 0.5 {
        let eo = cubic_bezier_ease(crate::motion::EASE_EXIT, tt / 0.5);
        (from.title.clone(), from.title_alpha * (1.0 - eo))
    } else {
        let ei = cubic_bezier_ease(crate::motion::EASE_ENTER, (tt - 0.5) / 0.5);
        (to.title.clone(), to.title_alpha * ei)
    };
    HoverPose {
        x0: lerp_f32(from.x0, to.x0, e_geo),
        y0: lerp_f32(from.y0, to.y0, e_geo),
        x1: lerp_f32(from.x1, to.x1, e_geo),
        y1: lerp_f32(from.y1, to.y1, e_geo),
        radius: lerp_f32(from.radius, to.radius, e_geo),
        border_alpha: lerp_f32(from.border_alpha, to.border_alpha, e_enter),
        scale: lerp_f32(from.scale, to.scale, e_geo),
        title,
        title_alpha,
    }
}

/// D43：由 hover 快照构造静止姿态（title 为已建好的标题引用）。
fn hover_pose_of(h: &crate::hover::HoverSnapshot, title: Option<TitleRef>) -> HoverPose {
    HoverPose {
        x0: h.frame.x as f32,
        y0: h.frame.y as f32,
        x1: (h.frame.x + h.frame.width) as f32,
        y1: (h.frame.y + h.frame.height) as f32,
        radius: h.corner_radius.max(0) as f32,
        border_alpha: 1.0,
        scale: if h.scale.is_finite() && h.scale > 0.0 { h.scale as f32 } else { 1.0 },
        title,
        title_alpha: 1.0,
    }
}

/// D47：hover 亮度过渡曲线——与同一 hover 动画的姿态曲线同源：Switch 几何用
/// 统一 `standard`，Enter 用统一入场 `enter`，Leave 用统一退场 `exit`。不新增曲线。
fn hover_dim_curve(kind: HoverAnimKind, t: f32) -> f32 {
    let tt = t.clamp(0.0, 1.0);
    match kind {
        HoverAnimKind::Switch => cubic_bezier_ease(crate::motion::EASE_STANDARD, tt),
        HoverAnimKind::Enter => cubic_bezier_ease(crate::motion::EASE_ENTER, tt),
        HoverAnimKind::Leave => cubic_bezier_ease(crate::motion::EASE_EXIT, tt),
    }
}

/// D47：hover 亮度过渡权重（目标遮罩覆盖率权重，0..1）。
/// 公式：`w = w0 + (1 - w0)·curve(kind,t)`——w0 为中断续起/起点的目标权重，
/// 正常切换 w0=0；t=1 时恒为 1（终态 = D41 精确可见区域）。
fn hover_dim_weight(kind: HoverAnimKind, t: f32, w0: f32) -> f32 {
    let w0 = w0.clamp(0.0, 1.0);
    (w0 + (1.0 - w0) * hover_dim_curve(kind, t)).clamp(0.0, 1.0)
}

/// D47：两矩形并集（None = 无）；用于亮度过渡每拍重写的区域（新旧遮罩有效区并集）。
fn union_rect(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(x), Some(y)) => {
            let x0 = x.x.min(y.x);
            let y0 = x.y.min(y.y);
            let x1 = (x.x + x.width).max(y.x + y.width);
            let y1 = (x.y + x.height).max(y.y + y.height);
            Some(Rect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            })
        }
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// D47：按当前目标槽返回（目标遮罩 SRV、from 遮罩 SRV）——CSDim t1/t2。
fn hover_mask_srvs(s: &LayerState) -> (&ID3D11ShaderResourceView, &ID3D11ShaderResourceView) {
    if s.mask_slot == 0 {
        (&s.ctx.mask_srv, &s.ctx.mask2_srv)
    } else {
        (&s.ctx.mask2_srv, &s.ctx.mask_srv)
    }
}

/// 窗口线程渲染状态。
struct LayerState {
    ctx: HdrCtx,
    stage: Stage,
    /// Awake 阶段 hole（并集坐标；None = 全屏压暗）
    hole: Option<Rect>,
    /// 上次 dim 渲染采用的 hole（增量重写基线：旧∪新洞才需重算）
    last_hole: Option<Rect>,
    /// Awake hole 形状模式（0=rect/1=ellipse/2=free 多边形）；free 点列见 hole_poly。
    hole_mode: u8,
    /// free 多边形点列（并集局部坐标物理像素）——遮罩几何的输入（S2 起不再上传
    /// GPU 点纹理，改为 CPU 光栅化 MaskSpec）。
    hole_poly: Vec<[f32; 2]>,
    /// D41：region 形状（窗口 hover 可见区域）的矩形并集（并集局部坐标）。
    /// 其余形状为空。
    hole_rects: Vec<Rect>,
    /// D43：region 形状的目标完整窗口圆角（并集局部坐标矩形 + 物理半径；None = 直角）。
    hole_round: Option<(Rect, i32)>,
    /// D41：选区 hole 源（Cmd::Dim 写入）；None = 无选区 hole。
    sel_hole: Option<SelHole>,
    /// D41：后端 hover 快照（全后端唯一 hover 状态；None = 无 hover）。
    hover: Option<crate::hover::HoverSnapshot>,
    /// D43：hover 标题纹理缓存（按 title_key；保留当前姿态/过渡两端所需，收尾裁剪）。
    hover_titles: Vec<HoverTitle>,
    /// D43：当前要画的 hover chrome 姿态（静止=目标快照；动画期=逐拍插值）。
    hover_pose: Option<HoverPose>,
    /// D43：hover chrome 过渡动画（None = 静止）。
    hover_anim: Option<HoverAnim>,
    /// D41：标题 D2D/DWrite 渲染器（惰性建；仅本渲染线程使用）。
    title_renderer: Option<crate::hdr_chrome::TitleRenderer>,
    /// S2 遮罩缓存：当前已上传遮罩的几何键（只含形状/选区；桌面内容不进键）。
    /// `mask_needs_rebuild(mask_key, new_key)` 为真才重建+上传。
    mask_key: Option<crate::core::mask::MaskKey>,
    /// D47：目标（新）遮罩所在纹理槽：0 = `ctx.mask_tex`，1 = `ctx.mask2_tex`。
    /// 稳态默认 0；hover 目标切换的亮度过渡会把新目标建到另一槽以保留旧目标
    /// 遮罩作 from，过渡结束后沿用该槽。
    mask_slot: u8,
    /// D47：hover 亮度过渡 from 遮罩有效区（在 `1 - mask_slot` 槽；None = from
    /// 覆盖率为 0 或不在过渡）。只在 `hover_dim_w0.is_some()` 时有效。
    mask_other_rect: Option<Rect>,
    /// D47：hover 亮度过渡是否进行中 + 起始权重（0..1；中断时从当前主导遮罩
    /// 权重续起，正常切换=0）。权重 = w0 + (1-w0)·hover_dim_curve(kind,t)，与
    /// 同一 hover 动画时间线/曲线同步；None = 无亮度过渡（稳态/不透明度立即切换）。
    hover_dim_w0: Option<f32>,
    /// 当前遮罩纹理里有效（本形状 bbox）的并集局部矩形（CSDim 只采样该区域，
    /// 区域外视为覆盖率 0——因此无需清除 bbox 外的旧遮罩内容）。
    mask_rect: Option<Rect>,
    /// 形状变更版本：free 点列每拍变但 bbox 可能不变（点加在既有 bbox 内），
    /// rect_eq 会误判"同 hole"跳过重算 → 亮区不跟手。mode 变或 poly 点列下发即
    /// ++，render_frame 据此强制重算（rect/ellipse 由 rect_eq 覆盖，不 bump）。
    hole_ver: u64,
    last_hole_ver: u64,
    /// dim 增量基线已建立（首帧/Reset 后 false：须全屏重建——dim_tex 尚未
    /// 初始化，rect_eq(None,None) 的跳过语义对"从未渲染"不成立）
    dim_inited: bool,
    /// Awake 阶段 dim 重跑标记（SetDim/初始置位）
    /// 手势自驱（P3）：Some = 手势进行中，渲染循环每帧自读光标算 hole（前端
    /// 不再逐 move 推 Dim）；None = 无手势。仅 Awake 阶段生效。
    gesture: Option<crate::gestures::Spec>,
    /// 上一次手势算出的 hole（屏幕物理坐标）：与本次相同则跳过渲染，
    /// 保证「光标没动 = 零 GPU」，也让手势期不产生无意义的重绘。
    gesture_rect: Option<crate::core::types::Rect>,
    /// 手势期统计（收口时打一行）：采样次数 / 洞真正变化次数。
    /// 这是"手势是否真的在工作"的客观依据（肉眼只能判断跟手与否）。
    /// 注意"采样"≠"渲染"：光标没动时只采样、不渲染（见驱动段的 1ms 退避）。
    gesture_samples: u32,
    gesture_changes: u32,
    /// 矩形选区 Clip 模式是否已激活（内容静态：bg 全压暗 + reveal 全亮裁洞；
    /// 洞变化只改 WinRT Clip / 边框 SpriteVisual，零 D3D 重绘、零 Present）。
    reveal_clip_on: bool,
    dim_dirty: bool,
    /// D16：压暗渐入进度（0=未压暗 → 1=终值）。旧实现是 DComp 1×1 黑 visual 的
    /// EffectGroup opacity 渐变；压暗载体统一到 CSDim 后，同一段 100ms 渐入改由
    /// `dim_fade` 驱动逐帧换算系数（首帧仍旧先给未压暗冻结画面，见 run_layer）。
    dim_mix: f32,
    /// D16：渐入起点（None = 未在渐入；渐入时渲染循环自驱逐拍推进，不阻塞命令）。
    dim_fade: Option<std::time::Instant>,
    /// 成品图（Annotate 前景，raw scRGB 绝对域 → HDR 屏直出）
    result: Option<PlacedImg>,
    /// A′：成品图的 SDR 域映射纹理（与导出同源 tonemap_fp16_frame 的线性 SDR
    /// 0~1）→ 落 SDR 屏区域时 PS 采此纹理，保证与导出 PNG 逐像素一致（WYSIWYG）。
    /// 拓扑无 SDR 屏时 None。
    result_sdr: Option<PlacedImg>,
    /// **早到的** SDR 重映射（2026-12-09 修 `hdr_result_remap` 抢跑）：
    /// 前端"改映射方式/初始处理方式"在确认链里可能与 `Cmd::Result` 抢跑（实机日志
    /// 实证：`ResultSdr：无现有成品图可挂接，忽略`）——丢掉会让本次覆盖（pureSdr /
    /// 强制映射）静默失效到下一次重映射。命令通道 FIFO，"暂存 → Result 时挂接"
    /// 是确定的；此处只保留最新一条（旧条目被覆盖即释放）。
    pending_sdr: Option<(u64, Fp16Img)>,
    /// 重映射序号（日志/取证用）：确认"暂存 → 挂接"走过哪一批
    sdr_remap_seq: u64,
    /// Bug B（2026-10-17）：SDR 预览标志（第二行 HDR 内容×HDR 显示，用户切显示模式
    /// 到 SDR）。true → run_composite 置 cb.anno[1]=1 → PSMain 成品图整片采 t3
    /// (result_sdr tonemap)。默认 false = raw HDR 直出（零回归）。仅 Cmd::Reset 清零。
    sdr_preview: bool,
    /// D3：待提交的显示域（Some = 已收到 SetSdrPreview，但内容重映射还未到）。
    /// 期间 sdr_preview 保持旧域、其它命令的重合成仍用旧域 → 不呈现「新域+旧内容」；
    /// 由 Cmd::Result/Cmd::ResultSdr 或超时兜底一次性提交（见 sdr_preview_resolve）。
    pending_sdr_preview: Option<bool>,
    /// D3：待提交域的登记时刻（超时兜底用）。
    pending_sdr_since: Option<std::time::Instant>,
    /// ③ 完成态背景模糊混合（0=清晰压暗底、1=全模糊）：mode1 cross-fade 用。
    /// 移动动画期逐帧 0→1 实现「随移动逐渐模糊」；静止 Annotate=1、Awake 不读。
    blur_mix: f32,
    /// 2.2：D2D1 标注渲染靶（离屏 FP16 scRGB·尺寸 = 成品图纹理；恒由后端渲染·旧门控已退役
    /// 时惰性构建）。None = 门控关 / 未下发标注 / 无成品图（t5 不绑·零回归）。
    anno: Option<AnnoTarget>,
    /// 2.2：最近下发的标注元素列（成品图物理像素）——2.2-c 逐类转 D2D1 几何重绘靶。
    anno_els: Vec<AnnoEl>,
    /// 2.2-d：选中/悬停候选元素 id——render_els 据此在 t5 垫画高亮光晕（None=无）。
    anno_sel: Option<i64>,
    anno_hover: Option<i64>,
    /// 2.2(e)：当前马赛克元素数量（≤MOSAIC_MAX）——run_composite 填 cb.anno[2]，
    /// PSMain 据此遍历 t6 数据纹理做块化。Cmd::Anno 下发时重算（门控关恒 0=零回归）。
    mosaic_n: u32,
    /// 2.2(e)：compose 统一管线（成品图尺寸惰性建/尺寸变重建；ping=Tex_Final·
    /// 预乘域）。None = 门控关 / compose 建失败 / 无成品图（t5 不绑·零回归）。
    compose: Option<ComposePipeline>,
    /// 2.2(e)：最近下发的 disp_scale（前端 dispScale·compose UI 覆盖线宽反补偿）。
    anno_disp_scale: f32,
    /// 2026-10-19 状态全同去重（用户反馈虚线框抽搐）：上次 Cmd::Anno 的
    /// (els, selected, hover, disp_scale, caret, eraser) 签名——全同则跳过（静止零重绘·防每帧
    /// 重绘的虚线相位/AA 蠕动）；前端 dispScale 已量化 3 位小数·f32 == 稳定。
    /// caret = 光标（颜色/alpha/位置）——alpha 平滑波形逐拍变化 = 闪烁重绘驱动。
    /// eraser = 2.5 橡皮擦指示器（位置/半径）——指针移动/Alt+滚轮 = 重绘驱动。
    anno_prev: Option<AnnoSig>,
    /// 2.3：文字输入光标（UI 覆盖层闪烁竖线·前端下发·None = 非输入期/隐藏相位）。
    anno_caret: Option<CaretRect>,
    /// 2.5：橡皮擦指示器（UI 覆盖层空心圆环·前端下发·None = 非橡皮擦工具/指针溢出）。
    anno_eraser: Option<EraserRing>,
    /// 标注锚定 SDR 白（nits·不变量：标注只 ×anchor）：commands 层每次装配显示帧时经
    /// Cmd::SetAnnoSdrWhite 下发；recompose 据此算 anchor（HDR 预览 → white_scale
    /// =sdr_white/80；SDR 预览 → 1.0）。缺省 80.0（=系统默认 SDR 白·anchor 中性 1.0）。
    anno_sdr_white: f32,
    /// S1：自由形状成品图的有符号距离纹理（由结果纹理 alpha 的 S2 形状透明派生，
    /// 会话内 Result 变化时重建）。矩形/椭圆结果边框用解析 SDF，该槽为 None。
    result_sd: Option<ID3D11ShaderResourceView>,
    /// 完成态背景模糊是否已烘焙进 V1（src 静态，一次即可；离开完成态后复位）
    bg_baked: bool,
    /// D34 P-3：bg sharp 内容层需要重绘（dim_tex 内容/选区边框/悬停变化时置位；
    /// 仅由 render_layers 在分层 WinRT 通路消费）。
    bg_sharp_dirty: bool,
    /// D34 P-3：bg blur 内容层需要重绘（dim 模糊链重建/阶段切换时置位）。
    bg_blur_dirty: bool,
    /// D34 P-3：结果层内容/参数需要重绘（recompose/结果 rect/域/增益变化时置位）。
    result_dirty: bool,
    /// D34 P-3：结果代际（边框/结果层重建判定用；每次 Cmd::Result ++）。
    result_gen: u64,
    /// D34 P-4：合成器时间线运行期间收到内容变更（D3/重映射/标注等）时，recompose
    /// 延后到时间线收口后一次执行（动画期间不切换内容；非本轮主场景）。
    recompose_pending: bool,
    /// D34 P-3：最近一次自由形选区点列（并集坐标，不随 hole=None 清除）——
    /// 成品图自由形边框 PathGeometry 的几何来源（与前端 crop freePts 同一多边形）。
    free_keep: Vec<[f32; 2]>,
    /// D34 P-3：自由形成品图边框的归一化多边形（相对结果 rect，[0..1] 视口坐标；
    /// 仅 shape=2 时 Some）。
    result_free_uv: Option<Vec<[f32; 2]>>,
    /// 显示状态代际：前端每次逻辑切换（place/取消/回编辑）递增并随命令下发；
    /// 后端丢弃旧代际命令（迟到的 settle/move/dim 不得把显示状态回退）。
    /// 0 = 后端内部命令（手势自驱 Dim），不参与代际比较。
    state_gen: u64,
    /// D57：ResultMove 单调序号（与 state_gen 互补：gen 管跨会话占位，seq 管同一
    /// 会话内连续移动）。只应用 >= 已应用序号的命令，乱序/重放旧位置丢弃；
    /// 0 = 无序号（旧调用方）恒放行且不推进序号。
    last_move_seq: u64,
    /// 最近一次 ResultMove 的并集矩形（settle 对账用）
    last_move_rect: Option<Rect>,
    /// D10：完成态过渡动画（合成器演几何；本线程按同一曲线推模糊/圆角/对账 rect）。
    /// Some = 动画进行中：交互期不接收静态变换写入（见 set_fg_transform 早退）。
    place_anim: Option<PlaceAnim>,
    /// S3：最近一次悬停命中态（None=尚未采样/无选区）。只在 zone/光标变化时置脏；
    /// 指针在区内移动不改变此值 → 静止仍 0 Present。
    hint: Option<HintState>,
    /// S3 取证：采样次数 / zone（含光标形状）变化次数。
    hint_samples: u32,
    hint_changes: u32,
    /// S3/D19：最近一次发给前端的 zone 枚举（0=无/已清除）。仅变化才发事件；
    /// 0 兼作 clear（会话结束/隐藏/确认/free）。
    zone_published: u8,
    /// S3/D19 取证：实际发出的 zone 事件次数（应 = zone 变化次数，不是每 tick）。
    zone_events: u32,
    /// P1（按需呈现，2026-12-14）：呈现脏标记。true = 自上次 Present 后画面确有
    /// 变化；只有置脏的帧才可能渲染/Present。空闲、静止、无动画、无手势时恒
    /// false → **零 Present**（flip model 下 DWM 保留最后一帧，屏幕定格）。
    /// 置脏唯一入口 = `mark_dirty`（所有会改变画面的命令/驱动都调它）。
    dirty: bool,
    /// P1：覆盖层（本线程的 HDR 图层窗口）是否可见。收口/隐藏后为 false——
    /// 此时一切 Present 都被 `decide_frame` 拦下（Present 到不可见窗口只会让
    /// DWM 白白合成整屏 surface）。
    overlay_visible: bool,
    /// D33 取证（`NLS_HDR_ANIMLOG=1`）：过渡动画期的阶段计数/耗时快照。
    /// 默认恒 0 开销可忽略；只在动画日志/收尾摘要里读。
    anim_stats: AnimStats,
    /// D33 取证：当前过渡动画序号（每次起步 +1；日志判断换动画用）
    anim_seq: u64,
    /// D33 取证：本动画起步瞬间的计数快照（首帧 delta 的基准）
    anim_base_stats: AnimStats,
    /// D33 取证：动画起步时刻（逐拍日志的 t=+ms 基准）
    anim_t0: Option<std::time::Instant>,
    /// D34 P-4：合成器时间线起步瞬间的 Present 计数基准（收口日志算窗口内
    /// Present 增量；旧逐拍路径不读）。
    anim_present_base: u32,
    /// D33 取证：drive_place_anim 本拍 recompose 的耗时（µs）与是否真跑了整帧合成
    anim_last_recompose_us: u64,
    anim_last_recompose_full: bool,
    /// D33 取证：drive_place_anim 本拍 prewait（等帧延迟对象）耗时与是否真等
    anim_last_wait_us: u64,
    anim_last_wait_called: bool,
    /// D35 取证（NLS_HDR_DRAGLOG=1）：框选拖动逐帧耗时分解（默认关）。
    drag: DragProbe,
}

/// D41/D43：有效 hole 的唯一解析（选区源 > hover 源 > 无）。返回
/// (bbox 并集坐标, shape, free 点列, region 矩形并集, region 目标圆角)。
type HoleSpec = (Option<Rect>, u8, Vec<[f32; 2]>, Vec<Rect>, Option<(Rect, i32)>);

fn effective_hole_spec(s: &LayerState) -> HoleSpec {
    if let Some(sel) = &s.sel_hole {
        return (Some(sel.hole), sel.mode, sel.poly.clone(), Vec::new(), None);
    }
    if let Some(h) = &s.hover {
        if !h.visible.is_empty() {
            let (ox, oy) = s.ctx.union_origin;
            let mut rects: Vec<Rect> = h
                .visible
                .iter()
                .map(|r| Rect {
                    x: r.x - ox,
                    y: r.y - oy,
                    width: r.width,
                    height: r.height,
                })
                .collect();
            rects.sort_by_key(|r| (r.y, r.x, r.width, r.height));
            let x0 = rects.iter().map(|r| r.x).min().unwrap_or(0);
            let y0 = rects.iter().map(|r| r.y).min().unwrap_or(0);
            let x1 = rects.iter().map(|r| r.x + r.width).max().unwrap_or(x0);
            let y1 = rects.iter().map(|r| r.y + r.height).max().unwrap_or(y0);
            // D43：目标完整窗圆角（并集局部坐标 + 物理半径）；radius≤0 → 直角。
            let round = (h.corner_radius > 0).then(|| {
                (
                    Rect {
                        x: h.frame.x - ox,
                        y: h.frame.y - oy,
                        width: h.frame.width,
                        height: h.frame.height,
                    },
                    h.corner_radius,
                )
            });
            return (
                Some(Rect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                }),
                crate::core::mask::SHAPE_REGION,
                Vec::new(),
                rects,
                round,
            );
        }
    }
    (None, 0, Vec::new(), Vec::new(), None)
}

/// D41：把有效 hole 落到渲染字段（`s.hole*`）；返回有效几何是否变化。
fn refresh_effective_hole(s: &mut LayerState) -> bool {
    let (hole, mode, poly, rects, round) = effective_hole_spec(s);
    let same = rect_eq(s.hole, hole)
        && s.hole_mode == mode
        && (mode != crate::core::mask::SHAPE_FREE || s.hole_poly == poly)
        && (mode != crate::core::mask::SHAPE_REGION
            || (s.hole_rects == rects && s.hole_round == round));
    if same {
        return false;
    }
    s.hole = hole;
    s.hole_mode = mode;
    s.hole_poly = poly;
    s.hole_rects = rects;
    s.hole_round = round;
    s.hole_ver = s.hole_ver.wrapping_add(1);
    true
}

/// D41：hover 监听条件——仅窗口模式（hover::enabled）且 Awake、无选区/结果、层可见。
fn hover_watch_active(s: &LayerState) -> bool {
    s.overlay_visible
        && matches!(s.stage, Stage::Awake)
        && s.result.is_none()
        && s.sel_hole.is_none()
        && crate::hover::enabled()
        && !crate::hover::suspended()
}

/// D52：确认点击后的 hover "保持"条件——监听已悬挂（不再更新）但亮区/chrome 必须
/// 保留到结果内容接管：仍处 Awake、无选区 hole、无结果、overlay 可见且窗口模式
/// hover 仍启用。与 `hover_watch_active` 的区别仅在不要求 `!suspended()`；任何
/// 真正失活（结果就位/Stage 非 Awake/选区/隐藏/模式切走）仍走立即清路径。
fn hover_watch_hold(s: &LayerState) -> bool {
    s.overlay_visible
        && matches!(s.stage, Stage::Awake)
        && s.result.is_none()
        && s.sel_hole.is_none()
        && crate::hover::enabled()
        && crate::hover::suspended()
}

fn ensure_title_texture(
    s: &mut LayerState,
    h: &crate::hover::HoverSnapshot,
) -> windows::core::Result<crate::hdr_chrome::TitleTexture> {
    if s.title_renderer.is_none() {
        let dev = s.ctx.device.clone();
        s.title_renderer = Some(unsafe { crate::hdr_chrome::TitleRenderer::new(&dev)? });
    }
    unsafe {
        s.title_renderer
            .as_ref()
            .expect("title renderer built above")
            .render(&h.title, h.scale, h.frame.width)
    }
}

/// D43：确保快照对应标题纹理在缓存中；返回标题绘制引用（D2D 失败 → None，只画框）。
fn ensure_hover_title(s: &mut LayerState, h: &crate::hover::HoverSnapshot) -> Option<TitleRef> {
    let key = title_key(h);
    if !s.hover_titles.iter().any(|t| t.key == key) {
        match ensure_title_texture(s, h) {
            Ok(tex) => s.hover_titles.push(HoverTitle { key: key.clone(), tex }),
            Err(e) => {
                static TITLE_WARN: std::sync::Once = std::sync::Once::new();
                TITLE_WARN.call_once(|| {
                    crate::nlog_warn!(
                        "[hdr-chrome] 标题 D2D/DirectWrite 渲染失败（降级为只画框不画标题，后续不再提示）: {e:?}"
                    );
                });
                return None;
            }
        }
    }
    Some(TitleRef {
        key,
        monitor: h.monitor,
        scale: h.scale,
        above: crate::hover::title_above(h.frame, h.monitor, h.scale),
    })
}

/// D46 取证开关（NLS_D46LOG=1）：hover 切换的首拍/重建/逐拍微秒级事件日志。
/// 默认关：生产路径只多一次 OnceLock 读取，不分配/不落盘。
fn d46_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("NLS_D46LOG").is_ok())
}

/// D46 取证：UTC 微秒时间戳（与测试进程 DateTime.UtcNow.Ticks/10 同源可对齐）。
fn d46_us() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros())
        .unwrap_or(0)
}

/// D46 取证：系统级单调 QPC 计数（跨进程与测试驱动 Stopwatch.GetTimestamp 同源）。
fn d46_qpc() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut v);
    }
    v
}

/// D47 取证开关（NLS_D47LOG=1）：hover 亮暗过渡（权重/遮罩槽/from 矩形）逐拍日志。
/// 默认关：生产路径只多一次 OnceLock 读取。
fn d47_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("NLS_D47LOG").is_ok())
}

/// D43：标题纹理缓存裁剪——只保留当前姿态/过渡两端引用的键。
fn prune_hover_titles(s: &mut LayerState) {
    let mut keep: Vec<TitleKey> = Vec::new();
    if let Some(t) = s.hover_pose.as_ref().and_then(|p| p.title.as_ref()) {
        keep.push(t.key.clone());
    }
    if let Some(a) = &s.hover_anim {
        if let Some(t) = &a.from.title {
            keep.push(t.key.clone());
        }
        if let Some(t) = a.to.as_ref().and_then(|p| p.title.as_ref()) {
            keep.push(t.key.clone());
        }
    }
    s.hover_titles.retain(|t| keep.contains(&t.key));
}

/// D43：当前视觉姿态（动画中按当前时刻求值；静止 = hover_pose）。
fn eval_hover_pose(s: &LayerState) -> Option<HoverPose> {
    if let Some(a) = &s.hover_anim {
        let t = a.t0.elapsed().as_secs_f32() / (a.dur_ms.max(1) as f32 / 1000.0);
        if t >= 1.0 {
            a.to.clone()
        } else {
            Some(hover_pose_at(a.kind, t, &a.from, a.to.as_ref()))
        }
    } else {
        s.hover_pose.clone()
    }
}

/// D41/D43：应用 hover 快照（None = 离开/空桌面）。返回 (是否变化, 需后台预热的 hwnd)。
/// 同快照不做事（静止 0 Present）；可见区域变化 → 有效 hole 变 → dim 重建；
/// 目标切换/进入/离开起 chrome 过渡动画（逐拍插值，静止后 0 Present）；亮区立即
/// 按新目标更新；动画期不重建标题纹理/不重算遮挡（只改 chrome 姿态与 bg sharp）。
fn apply_hover_snapshot(
    s: &mut LayerState,
    snap: Option<crate::hover::HoverSnapshot>,
) -> (bool, Option<isize>) {
    if s.hover == snap {
        return (false, None);
    }
    let old_hwnd = s.hover.as_ref().map(|h| h.hwnd);
    let new_hwnd = snap.as_ref().map(|h| h.hwnd);
    let old_hover_some = s.hover.is_some();
    // D47：亮度过渡现状（决策新过渡的 from / 续起权重用；必须在覆盖前取）。
    let prev_hole = s.hole;
    let prev_mask_slot = s.mask_slot;
    let prev_mask_rect = s.mask_rect;
    let prev_mask_other = s.mask_other_rect;
    let prev_dim_w = s.hover_dim_w0.map(|w0| {
        s.hover_anim
            .as_ref()
            .map(|a| {
                let t = a.t0.elapsed().as_secs_f32() / (a.dur_ms.max(1) as f32 / 1000.0);
                hover_dim_weight(a.kind, t, w0)
            })
            .unwrap_or(1.0)
    });
    let prev_pose = eval_hover_pose(s);
    let d46_detect_us = d46_us();
    let d46_title_before = s.hover_titles.len();
    let d46_t_title = std::time::Instant::now();
    let new_pose = snap.as_ref().map(|h| {
        let tref = ensure_hover_title(s, h);
        hover_pose_of(h, tref)
    });
    let d46_title_us = d46_t_title.elapsed().as_micros() as u64;
    let d46_title_created = s.hover_titles.len() != d46_title_before;
    let now = std::time::Instant::now();
    let (pose, anim) = match (new_pose, prev_pose) {
        (Some(target), Some(prev)) => {
            // 旧窗→新窗（或同一窗元数据变化）：从当前视觉姿态平滑过渡到目标。
            if prev == target {
                (Some(target), None)
            } else {
                let kind = if s.hover.is_some() {
                    HoverAnimKind::Switch
                } else {
                    HoverAnimKind::Enter
                };
                let dur = if kind == HoverAnimKind::Switch {
                    HOVER_SWITCH_MS
                } else {
                    HOVER_ENTER_MS
                };
                (
                    Some(prev.clone()),
                    Some(HoverAnim {
                        t0: now,
                        dur_ms: dur,
                        kind,
                        from: prev,
                        to: Some(target),
                    }),
                )
            }
        }
        (Some(target), None) => {
            // 进入：同位置同标题从 alpha 0 淡入。
            let from = HoverPose {
                border_alpha: 0.0,
                title_alpha: 0.0,
                ..target.clone()
            };
            (
                Some(from.clone()),
                Some(HoverAnim {
                    t0: now,
                    dur_ms: HOVER_ENTER_MS,
                    kind: HoverAnimKind::Enter,
                    from,
                    to: Some(target),
                }),
            )
        }
        (None, Some(prev)) => {
            // 离开/空桌面：旧姿态原地短淡出；亮区已立即恢复压暗（hole 解析为 None）。
            (
                Some(prev.clone()),
                Some(HoverAnim {
                    t0: now,
                    dur_ms: HOVER_LEAVE_MS,
                    kind: HoverAnimKind::Leave,
                    from: prev,
                    to: None,
                }),
            )
        }
        (None, None) => (None, None),
    };
    let started = anim
        .as_ref()
        .map(|a| (a.kind, a.dur_ms, a.from.clone(), a.to.clone()));
    s.hover = snap.clone();
    s.hover_pose = pose;
    s.hover_anim = anim;
    if d46_on() {
        crate::nlog!(
            "[d46] 目标变化 qpc={} wall_us={} 类型={:?} 时长={}ms 标题构建_us={} 新建标题={} 标题缓存={} 旧hwnd={:?} 新hwnd={:?}",
            d46_qpc(),
            d46_detect_us,
            s.hover_anim.as_ref().map(|a| a.kind),
            s.hover_anim.as_ref().map(|a| a.dur_ms).unwrap_or(0),
            d46_title_us,
            d46_title_created,
            s.hover_titles.len(),
            old_hwnd,
            new_hwnd
        );
    }
    let hole_changed = refresh_effective_hole(s);
    let mut d47_dim_log: Option<String> = None;
    if hole_changed && s.sel_hole.is_none() && (old_hover_some || snap.is_some()) {
        if s.hover_anim.is_some() {
            // D47：hover 目标切换/进入/离开且 chrome 有过渡动画 → 亮暗同时间线过渡。
            // 现有可作 from 的遮罩（最多两张）：旧目标槽（权重 = 当前目标权重）与
            // 旧 from 槽（权重 = 1 - 当前目标权重；仅中断时存在）。保留主导（权重 >0.5）
            // 的一张作新 from，新目标建到另一槽；若是进入/离开或主导权重 ≤0.5，则
            // 新目标从权重 0（或 1-q）起，视觉跳变有界（≤0.5）且不闪。
            let target_w = prev_dim_w.unwrap_or(1.0);
            let mut best: Option<(u8, Rect, f32)> = None;
            if prev_hole.is_some() {
                if let Some(r) = prev_mask_rect {
                    if target_w > 0.0 {
                        best = Some((prev_mask_slot, r, target_w));
                    }
                }
            }
            if let Some(wc) = prev_dim_w {
                if let Some(r) = prev_mask_other {
                    let w = 1.0 - wc;
                    if w > 0.0 && best.map(|b| w > b.2).unwrap_or(true) {
                        best = Some((1 - prev_mask_slot, r, w));
                    }
                }
            }
            let (from_rect, w0, target_slot) = match best {
                Some((slot, rect, q)) if q > 0.5 => (Some(rect), 1.0 - q, 1 - slot),
                Some((slot, _, _)) => (None, 0.0, slot),
                None => (None, 0.0, prev_mask_slot),
            };
            s.mask_other_rect = from_rect;
            s.mask_slot = target_slot;
            s.mask_key = None; // 强制目标槽重建（另一槽保留 from 遮罩）
            s.mask_rect = None;
            s.hover_dim_w0 = if s.hole.is_some() || from_rect.is_some() {
                Some(w0)
            } else {
                None
            };
            if s.hover_dim_w0.is_none() {
                s.mask_other_rect = None;
                // 过渡中途直接收敛到无亮区：过渡期写过的区域可能不在 last_hole 内，
                // 全屏重写一次保证无残留。
                if prev_dim_w.is_some() {
                    s.dim_inited = false;
                }
            }
            d47_dim_log = Some(format!(
                "from={:?} w0={w0:.3} target_slot={target_slot}",
                from_rect
            ));
        } else {
            // 无 chrome 动画（如遮挡变化改变可见区域）：亮区保持立即切换语义，
            // 原地重建目标遮罩（不等动画；与 D41/D43 一致）。
            s.hover_dim_w0 = None;
            s.mask_other_rect = None;
            s.mask_key = None;
            s.mask_rect = None;
            if prev_dim_w.is_some() {
                // 动画期收到无动画变化：终态立即切换，全屏重写防残留。
                s.dim_inited = false;
            }
        }
        s.dim_dirty = true;
    } else if !hole_changed {
        if s.hover_dim_w0.is_some() {
            // hole 未变但 chrome 动画重启/元数据变化：亮度无需过渡，立即收敛到目标
            // 覆盖（全屏重写一次以保证无残留）。
            s.hover_dim_w0 = None;
            s.mask_other_rect = None;
            s.dim_inited = false;
            s.dim_dirty = true;
        }
    } else {
        // 非 hover 源的 hole 变化（选区等）：清亮度过渡状态，按既有立即语义走。
        s.hover_dim_w0 = None;
        s.mask_other_rect = None;
        if prev_dim_w.is_some() {
            s.dim_inited = false;
        }
        s.dim_dirty = true;
    }
    s.bg_sharp_dirty = true;
    s.mark_dirty();
    prune_hover_titles(s);
    if d47_on() {
        if let Some(x) = d47_dim_log {
            crate::nlog!(
                "[d47] 亮度过渡开始 qpc={} 类型={:?} 时长={}ms {} 目标掩膜槽={} hole={:?}",
                d46_qpc(),
                s.hover_anim.as_ref().map(|a| a.kind),
                s.hover_anim.as_ref().map(|a| a.dur_ms).unwrap_or(0),
                x,
                s.mask_slot,
                s.hole
            );
        }
    }
    if let Some((kind, dur, from, to)) = started {
        if std::env::var("NLS_D41LOG").is_ok() {
            crate::nlog!(
                "[d43] hover 过渡开始: 类型={:?} 时长={}ms 起=({:.1},{:.1})-({:.1},{:.1}) r={:.1} α={:.2} 终={}",
                kind,
                dur,
                from.x0,
                from.y0,
                from.x1,
                from.y1,
                from.radius,
                from.border_alpha,
                match &to {
                    Some(t) => format!(
                        "({:.1},{:.1})-({:.1},{:.1}) r={:.1}",
                        t.x0, t.y0, t.x1, t.y1, t.radius
                    ),
                    None => "无(淡出)".to_string(),
                }
            );
        }
    }
    if std::env::var("NLS_D41LOG").is_ok() {
        crate::nlog!(
            "[d41] hover 状态变化: 目标={:?} frame={:?} 可见块={} 圆角={}px hole变化={} 标题缓存={} (ms={})",
            new_hwnd,
            snap.as_ref().map(|h| (h.frame.x, h.frame.y, h.frame.width, h.frame.height)),
            snap.as_ref().map(|h| h.visible.len()).unwrap_or(0),
            snap.as_ref().map(|h| h.corner_radius).unwrap_or(0),
            hole_changed,
            s.hover_titles.len(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
    }
    let prewarm = match (new_hwnd, old_hwnd) {
        (Some(n), Some(o)) if n == o => None,
        (Some(n), _) => Some(n),
        _ => None,
    };
    (true, prewarm)
}

/// D43：动画逐拍推进（返回本拍姿态是否变化 → 需要 Present）。到期钉终态并清动画
/// （之后静止 0 Present；P1 语义不变）。
fn drive_hover_anim(s: &mut LayerState) -> bool {
    let (t, dur_ms, kind) = match &s.hover_anim {
        Some(a) => (
            a.t0.elapsed().as_secs_f32() / (a.dur_ms.max(1) as f32 / 1000.0),
            a.dur_ms,
            a.kind,
        ),
        None => return false,
    };
    let finished = t >= 1.0;
    let new_pose = if finished {
        s.hover_anim.as_ref().and_then(|a| a.to.clone())
    } else {
        let a = s.hover_anim.as_ref().expect("checked above");
        Some(hover_pose_at(a.kind, t, &a.from, a.to.as_ref()))
    };
    if finished {
        s.hover_anim = None;
    }
    let changed = s.hover_pose != new_pose;
    if changed {
        s.hover_pose = new_pose;
        s.bg_sharp_dirty = true;
        // D47：亮暗过渡沿同一时间线逐拍推进（每拍只需 CSDim 混合，不重建遮罩）。
        if s.hover_dim_w0.is_some() {
            s.dim_dirty = true;
        }
        s.mark_dirty();
        if d47_on() {
            if let Some(w0) = s.hover_dim_w0 {
                crate::nlog!(
                    "[d47] 亮度拍 qpc={} t_ms={:.2} w={:.4} kind={:?} target_slot={} mask={:?} from={:?}",
                    d46_qpc(),
                    t * dur_ms as f32,
                    hover_dim_weight(kind, t, w0),
                    kind,
                    s.mask_slot,
                    s.mask_rect,
                    s.mask_other_rect
                );
            }
        }
        if d46_on() {
            if let Some(p) = &s.hover_pose {
                crate::nlog!(
                    "[d46] 动画拍 qpc={} wall_us={} t_ms={:.2} x0={:.2} y0={:.2} x1={:.2} y1={:.2} 标题α={:.2} 标题={}",
                    d46_qpc(),
                    d46_us(),
                    t * dur_ms as f32,
                    p.x0,
                    p.y0,
                    p.x1,
                    p.y1,
                    p.title_alpha,
                    p.title.as_ref().map(|tt| tt.key.0.as_str()).unwrap_or("")
                );
            }
        }
    }
    if finished {
        // D47：亮度过渡结束——清过渡态；全屏重写一次 dim（终态 = D41 精确可见区域，
        // 保证过渡期写过的所有区域无残留）。之后静止 0 Present。
        if s.hover_dim_w0.take().is_some() {
            s.mask_other_rect = None;
            s.dim_inited = false;
            s.dim_dirty = true;
            s.mark_dirty();
            if d47_on() {
                crate::nlog!(
                    "[d47] 亮度过渡完成 qpc={} 终态掩膜槽={} mask={:?} hole={:?}",
                    d46_qpc(),
                    s.mask_slot,
                    s.mask_rect,
                    s.hole
                );
            }
        }
        prune_hover_titles(s);
        if std::env::var("NLS_D41LOG").is_ok() {
            crate::nlog!(
                "[d43] hover 动画完成: 终态={} 标题缓存={}",
                match &s.hover_pose {
                    Some(p) => format!(
                        "({:.1},{:.1})-({:.1},{:.1}) r={:.1} α={:.2}",
                        p.x0, p.y0, p.x1, p.y1, p.radius, p.border_alpha
                    ),
                    None => "无".to_string(),
                },
                s.hover_titles.len()
            );
        }
    } else if changed && std::env::var("NLS_D41LOG").is_ok() {
        if let Some(p) = &s.hover_pose {
            crate::nlog!(
                "[d43] 动画拍 t={:.1}ms frame=({:.1},{:.1})-({:.1},{:.1}) r={:.1} 框α={:.2} 标题α={:.2} 标题={}",
                t * dur_ms as f32,
                p.x0,
                p.y0,
                p.x1,
                p.y1,
                p.radius,
                p.border_alpha,
                p.title_alpha,
                p.title.as_ref().map(|t| t.key.0.as_str()).unwrap_or("")
            );
        }
    }
    changed
}

/// D43：立即清 hover 状态/标题缓存/动画（确认、模式切走、进入完成态、会话收尾用；
/// 不做淡出——这些场景 chrome 本就不该再画）。返回是否曾有 hover 状态可清。
fn clear_hover_state(s: &mut LayerState) -> bool {
    let had = s.hover.is_some()
        || s.hover_anim.is_some()
        || s.hover_pose.is_some()
        || !s.hover_titles.is_empty();
    if !had {
        return false;
    }
    s.hover = None;
    s.hover_anim = None;
    s.hover_pose = None;
    s.hover_titles.clear();
    let had_dim = s.hover_dim_w0.take().is_some();
    s.mask_other_rect = None;
    let hole_changed = refresh_effective_hole(s);
    if hole_changed || had_dim {
        // D47：hover 亮区/过渡期间写过的区域可能不在 last_hole 内——全屏重写一次，
        // 杜绝残留亮区（确认/模式切走/清 hover 后立即回到精确终态）。
        s.dim_inited = false;
        s.dim_dirty = true;
    }
    s.bg_sharp_dirty = true;
    s.mark_dirty();
    true
}

/// D33 取证：过渡动画期阶段计数/耗时（只有 `NLS_HDR_ANIMLOG=1` 才读取并落日志；
/// 计数本身只是整数累加，生产路径零分配/零日志）。
#[derive(Debug, Default, Clone, Copy)]
struct AnimStats {
    /// S2 遮罩重建次数 / 耗时（rasterize+上传）
    mask_rebuilds: u32,
    mask_us: u64,
    /// S1 自由形结果距离场（EDT）构建次数 / 耗时
    sd_builds: u32,
    sd_us: u64,
    /// recompose 调用次数 / 真跑整帧合成次数 / 耗时
    recompose_calls: u32,
    recompose_full: u32,
    recompose_us: u64,
    /// compose 管线构建次数（结果尺寸变化才重建）
    compose_builds: u32,
    /// mark_dirty 置脏次数
    dirty_marks: u32,
    /// D34 P-5：内容重建次数——实际重算/重绘内容的操作计数（整帧 PSMain 合成、
    /// recompose 实体、bg sharp/blur/result 内容层重绘）。动画验收可断言窗口内为 0。
    content_rebuilds: u32,
    /// D34 P-5：姿态更新次数——过渡动画期的姿态推进。回退逐拍路径 = 每拍推进一步
    /// （逐拍写 result.rect/blur_mix）；合成器时间线 = 起步提交的姿态动画轨数
    /// （之后由合成器线程逐帧推进，应用侧不可见、不计数）。
    pose_updates: u32,
}

impl AnimStats {
    fn delta(&self, prev: &AnimStats) -> AnimStats {
        AnimStats {
            mask_rebuilds: self.mask_rebuilds.wrapping_sub(prev.mask_rebuilds),
            mask_us: self.mask_us.wrapping_sub(prev.mask_us),
            sd_builds: self.sd_builds.wrapping_sub(prev.sd_builds),
            sd_us: self.sd_us.wrapping_sub(prev.sd_us),
            recompose_calls: self.recompose_calls.wrapping_sub(prev.recompose_calls),
            recompose_full: self.recompose_full.wrapping_sub(prev.recompose_full),
            recompose_us: self.recompose_us.wrapping_sub(prev.recompose_us),
            compose_builds: self.compose_builds.wrapping_sub(prev.compose_builds),
            dirty_marks: self.dirty_marks.wrapping_sub(prev.dirty_marks),
            content_rebuilds: self.content_rebuilds.wrapping_sub(prev.content_rebuilds),
            pose_updates: self.pose_updates.wrapping_sub(prev.pose_updates),
        }
    }
}

/// D33 取证开关：只打过渡动画逐拍耗时分解（默认关，不刷屏）。
fn anim_log_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("NLS_HDR_ANIMLOG").is_ok())
}

/// D35 取证开关（默认关）：框选拖动期逐帧耗时分解。打开后只多几条计时/一行日志，
/// 不改变任何渲染语义；关闭时统计不落日志、计时点仍只读时钟。
fn drag_log_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("NLS_HDR_DRAGLOG").is_ok())
}

/// D35 取证：框选拖动逐帧分解。帧内计时由 render_frame 清零；命令/手势计数跨帧累计到
/// 本帧日志（日志即清零），用来观察"指针事件 → 合并后的实际渲染帧"。
#[derive(Debug, Default, Clone, Copy)]
struct DragProbe {
    /// 本帧日志区间合入的 Cmd::Dim 次数 / 手势采样次数 / 手势洞变化次数
    cmds: u32,
    gesture_samples: u32,
    gesture_changes: u32,
    /// 本帧遮罩是否重建 / 重建窗口像素数 / CPU raster 与 GPU upload 耗时（µs）
    mask_rebuilt: bool,
    mask_px: u64,
    raster_us: u64,
    upload_us: u64,
    /// 本帧 CSDim 耗时（µs）与重算像素数
    dim_us: u64,
    dim_px: u64,
    /// 本帧 bg sharp 重绘耗时（µs）/ 是否重绘
    bg_us: u64,
    bg_drawn: bool,
    /// 本帧 pose+border、DQ 泵、Present 耗时（µs）与 Present 次数
    pose_us: u64,
    pump_us: u64,
    present_us: u64,
    presents: u32,
    /// 本帧开始前的 recompose 计数基准
    recomp_start: u32,
    /// 本帧起点 / 上一帧起点（算帧间隔）
    frame_start: Option<std::time::Instant>,
    last_frame_start: Option<std::time::Instant>,
}

impl DragProbe {
    fn begin_frame(&mut self) {
        self.mask_rebuilt = false;
        self.mask_px = 0;
        self.raster_us = 0;
        self.upload_us = 0;
        self.dim_us = 0;
        self.dim_px = 0;
        self.bg_us = 0;
        self.bg_drawn = false;
        self.pose_us = 0;
        self.pump_us = 0;
        self.present_us = 0;
        self.presents = 0;
    }

    fn reset_pending(&mut self) {
        self.cmds = 0;
        self.gesture_samples = 0;
        self.gesture_changes = 0;
    }
}

impl LayerState {
    /// P1：置脏——"画面已变，需要一帧"。所有会产生视觉变化的命令/驱动共用此
    /// 入口（不直接写字段），使"哪里会置脏"可被 grep 审计。
    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.anim_stats.dirty_marks = self.anim_stats.dirty_marks.wrapping_add(1);
    }
}

/// Cmd::Anno 状态签名（els, selected, hover, disp_scale, caret, eraser）——状态全同去重比较用。
type AnnoSig = (
    Vec<AnnoEl>,
    Option<i64>,
    Option<i64>,
    f32,
    Option<CaretRect>,
    Option<EraserRing>,
);

thread_local! {
    static STATE: std::cell::RefCell<Option<LayerState>> = const { std::cell::RefCell::new(None) };
}

// ============================== 公共 API ==============================

/// 会话唤起：创建原生 HDR 层并常驻（调用方已判开关开启 + scRGB 数据存在）。
/// buf：全分辨率 scRGB 字节流（snapshot_scrgb 输出）；union：快照并集矩形
/// （物理像素，窗口几何 = 全屏并集）；app：供窗口线程发射 ready/unavailable
/// 事件（前端据此真实握手，不再盲目信任快照期望标志）。
///
/// 生命周期契约（2026-09-06 加固）：本函数异步 spawn 线程后立即返回，**不代表
/// HDR 层已建成**——线程内 swapchain/纹理/首帧渲染全部成功并 ShowWindow 后才
/// emit `hdr-layer-ready`；任一环节失败 emit `hdr-layer-unavailable`（带原因）
/// 并经 RAII guard 彻底清理（DestroyWindow + 缓存归零），杜绝残留窗口/死通道。
/// D48：启动期预热进程级着色器字节码缓存（低优先级后台线程调用）。唤醒重建
/// hdr_layer 时 build_context 从缓存取字节码，首帧不再付 ≈200ms 编译。
pub(crate) fn warm_shader_cache() {
    let t0 = std::time::Instant::now();
    unsafe {
        let _ = compile_shader_cached("nana_hdr_vs", VS_SRC, s!("VSMain"), s!("vs_5_0"));
        let _ = compile_shader_cached("nana_hdr_ps", &ps_src(), s!("PSMain"), s!("ps_5_0"));
        let _ = compile_shader_cached("nana_hdr_ps_diag", PS_DIAG_SRC, s!("PSMain"), s!("ps_5_0"));
        let _ = compile_shader_cached("nana_hdr_ps_cap", PS_PICK_CAP_SRC, s!("PSPickCap"), s!("ps_5_0"));
        let _ = compile_shader_cached("nana_hdr_ps_result", PS_RESULT_SRC, s!("PSMain"), s!("ps_5_0"));
        let _ = compile_shader_cached("nana_hdr_cs_dim", CS_DIM_SRC, s!("CSDim"), s!("cs_5_0"));
        let _ = compile_shader_cached("nana_hdr_cs_down", CS_DOWN_SRC, s!("CSDown"), s!("cs_5_0"));
        let _ = compile_shader_cached("nana_hdr_cs_blur", CS_BLUR_SRC, s!("CSBlur"), s!("cs_5_0"));
    }
    if crate::d48_log_on() {
        crate::nlog!(
            "[d48][shader-cache] hdr_layer 8 个着色器字节码预热完成 {:.1}ms",
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }
}

pub fn present(
    buf: ScRgbBuf,
    union: Rect,
    app: AppHandle,
    on_shown: Option<Box<dyn FnOnce() + Send + 'static>>,
    overlay_hwnd: Option<isize>,
    preferred_monitor: Option<Rect>,
) {
    // 探针自证：环境变量到底有没有传进来（仅诊断用，一行 INFO）
    crate::nlog!(
        "[prof] env NLS_HDR_PROF={:?} NLS_HDR_FULL_COMPOSE={:?}",
        std::env::var("NLS_HDR_PROF").ok(),
        std::env::var("NLS_HDR_FULL_COMPOSE").ok()
    );
    let _guard = LAYER_MUTEX.lock().unwrap();
    if buf.w <= 0 || buf.h <= 0 {
        return;
    }
    // 回收上一会话残留线程（正常已结束；轮询 500ms 上限，超时 detach 不阻塞唤起）
    if let Some(t) = LAYER_THREAD.lock().unwrap().take() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while !t.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if t.is_finished() {
            let _ = t.join();
        } else {
            crate::nlog_warn!("[hdr-layer] ⚠ 旧窗口线程未在 500ms 内退出，detach 交由线程自行结束");
        }
    }
    // 残留句柄兜底清理：上个线程若崩溃，RAII guard 已在其线程内 DestroyWindow
    // 并归零缓存；此处 swap(0) 双保险（防 guard 未覆盖的极端路径残留死句柄。
    // 跨线程 DestroyWindow 不合法，仅清缓存——窗口随其所属线程退出由系统销毁）
    let stale = HWND_CACHE.swap(0, Ordering::SeqCst);
    if stale != 0 {
        nlog!("[hdr-layer] 清理残留 HWND_CACHE={stale}（上会话线程已退出）");
    }
    let (tx, rx) = mpsc::channel();
    *CMD_TX.lock().unwrap() = Some(tx);
    let handle = std::thread::spawn(move || {
        layer_thread(buf, union, rx, app, on_shown, overlay_hwnd, preferred_monitor)
    });
    *LAYER_THREAD.lock().unwrap() = Some(handle);
}

/// 更新选区 hole（拖拽期节流调用；屏幕物理坐标；None = 全屏压暗）。mode：形状
/// （0=rect/1=ellipse/2=free 多边形）；pts：多边形点列（屏幕物理，free 时非空）。
/// 会话未活跃（无 HDR 层）时静默 no-op（纯 SDR 环境前端也可能发）。
pub fn set_dim(hole: Option<Rect>, mode: u8, pts: Vec<[f32; 2]>, gen: u64) {
    send(Cmd::Dim(hole, mode, pts, gen));
}

/// D41：立即清窗口 hover 状态/亮区/边框/标题（确认点击或模式切走时调用）。
pub fn clear_hover() {
    send(Cmd::ClearHover);
}

/// 手势自驱开关（P3）：Some = 后端每帧自读光标驱动 hole（拖拽期）；None = 结束。
///
/// 为什么由后端读光标：DOM 事件与原生层是两套合成器，前端算完再跨进程送必然落后
/// （用户实测「绿框跟手、亮区不跟」）。后端在同一线程同一帧里"读光标 → 算洞 →
/// 渲染"，相位差只剩一个 present 周期。
pub fn set_gesture(spec: Option<crate::gestures::Spec>) {
    send(Cmd::Gesture(spec));
}

/// ③ 切 Annotate 并指定初始 blur_mix（0=清晰压暗底、1=全模糊）：单选区完成态
/// 收缩动画起点用 mix=0（画面与 Awake hole=None 逐字节一致，无缝），随后由
/// move_result(mix) 逐拍推到 1 → 背景随成品图收缩逐渐模糊。
pub fn set_stage_annotate_mix(mix: f32, gen: u64) {
    send(Cmd::Stage(Stage::Annotate, mix.clamp(0.0, 1.0), gen));
}

/// 放置成品图（标注期前景）：FP16 纹理 + 屏幕放置 rect + 圆角半径 px
/// （矩形选区传前端换算的物理 px；ellipse/free 传 0——形状透明在纹理 alpha）。
/// shape：选区形状（0=rect/1=ellipse/2=free）——2.1a 绿框描边判别。
/// gen：显示状态代际（前端每次逻辑切换递增；后端丢弃旧代际命令）。
/// 调用方应先 set_stage(Annotate)（同一通道 FIFO 保证顺序）。
pub fn place_result(
    img: Fp16Img,
    mapped: Option<Fp16Img>,
    rect: Rect,
    radius: f32,
    shape: u8,
    gen: u64,
) {
    // D33：自由形结果距离场（EDT）在 place 工作线程预计算，随 Result 一起送入
    // 渲染线程——渲染线程只做纹理上传。旧实现把 EDT 放在渲染线程的 Cmd::Result
    // 里同步跑（本机 2250×1026 实测 36ms），会把已经排队的 Stage/PlaceAnimation
    // 一起压在后面，动画起步后随即出现 ~130ms 的 Present 卡顿（见 NLS_HDR_ANIMLOG
    // 逐拍日志）；矩形/椭圆不建该纹理 → 无此停顿。语义（距离场算法/精度/边框）
    // 完全不变，只是换了执行线程。
    let sd_data = if shape == 2 {
        let t0 = std::time::Instant::now();
        let d = result_sd_from_alpha(&img);
        if anim_log_on() {
            nlog!(
                "[animlog] result_sd 预计算 {}x{}（free 确认 EDT·place 线程）耗时 {:.1}ms",
                img.w,
                img.h,
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
        d
    } else {
        None
    };
    send(Cmd::Result {
        img,
        mapped,
        rect,
        radius,
        shape,
        sd_data,
        gen,
    });
}

/// 更新成品图放置 rect + 圆角半径（完成态滚轮缩放/双击复位：纹理复用不重新
/// 裁剪；radius 随缩放同步——CSS border-radius 视觉对齐）。
/// ③ mix=Some 时同步更新背景 blur_mix（单选区收缩动画逐拍推模糊）；None=不改
/// （滚轮缩放/双击复位保持当前模糊度，通常已 =1）。
pub fn move_result(rect: Rect, radius: f32, mix: Option<f32>, gen: u64, seq: u64) {
    send(Cmd::ResultMove {
        rect,
        radius: radius.max(0.0),
        mix: mix.map(|m| m.clamp(0.0, 1.0)),
        gen,
        seq,
    });
}

/// D10（R3-B4）：完成态过渡动画——**几何归后端**。`from` = 选区原位、`to` =
/// 已完成放置矩形（均屏幕物理坐标，线程内转并集坐标）；`bezier` = 缓动四点
/// （CSS cubic-bezier 口径）；`duration_ms` = 过渡时长；`radius` = 起点圆角 px。
/// `done` 回 true = 动画演完并按终态提交（S1：唯一合成路径逐拍写 result.rect）；
/// false = 无成品图可动 / 无 HDR 层 / 代际已过期（调用方直接进完成态，
/// **不用选区矩形近似**）。
pub fn place_animation(
    from: Rect,
    to: Rect,
    duration_ms: u32,
    bezier: [f32; 4],
    radius: f32,
    gen: u64,
    done: std::sync::mpsc::Sender<bool>,
) {
    send(Cmd::PlaceAnimation {
        from,
        to,
        duration_ms,
        bezier,
        radius,
        gen,
        done,
    });
}

/// 切回编辑态（完成态 → 重新框选）：清成品图 + 回 Awake 阶段（无模糊，
/// 选区 hole 由后续 set_dim 拖拽节流驱动；Reset 内置全屏压暗兜底）。
pub fn reset(gen: u64) {
    send(Cmd::Reset(gen));
}

/// 取色器原生胶囊（R2）：`rect` = 胶囊屏幕物理矩形（None = 隐藏），`chip` =
/// 采样得到的 scRGB 线性原始颜色（>1 为 HDR 真亮度）。胶囊底/边框/阴影/芯片
/// 全部后端绘制（压暗层之上），前端只叠 hex/亮度文字——取色「采样→显示」闭环。
pub fn set_pick_cap(rect: Option<Rect>, chip: [f32; 3]) {
    send(Cmd::PickCap(rect, chip));
}

/// Bug B（2026-10-17）：切显示模式到 SDR 预览——第二行「HDR 内容×HDR 显示」用户点
/// 「更改显示模式到 SDR」时前端下发。on=true → PSMain 成品图整片采 result_sdr
/// (tonemap，与导出同源 WYSIWYG)；on=false 回 raw HDR 直出。仅第二行有视觉差异
/// （第一/三行 InSdrRegion 已恒采 SDR），其余场景零回归。
pub fn set_sdr_preview(on: bool) {
    send(Cmd::SetSdrPreview(on));
}

/// 改映射方式重映射（2026-10-19）：前端 [全映射▾] 处理方式/强制类型切换后，commands
/// 层用原始帧 + 逐屏 override_screens 重跑与导出同源 tonemap，把新 SDR 映射纹理下发——
/// 仅更新 result_sdr（t3）；rect/圆角/形状沿用现有（raw t1 不动）。hdr_layer 未
/// 启动时静默 no-op（纯 SDR 环境）。
pub fn remap_sdr(img: Fp16Img) {
    send(Cmd::ResultSdr(img));
}

/// 标注锚定 SDR 白下发（不变量：域内 SDR 白 WYSIWYG·标注只 ×anchor）：commands 层每次
/// 装配显示帧时下发当前显示域的 SDR 白（nits）——recompose 据此经
/// `core::save::anno_anchor(sdr_preview, sdr_white)` 算 anchor（HDR 预览 → white_scale
/// =sdr_white/80；SDR 预览 → 1.0），交 compose Over pass 对标注恒做 `anno.rgb × anchor`。
/// 标注不再套 INV/×k/cs/sh/mask（仅服务底图 tonemap）。hdr_layer 未启动时静默 no-op
/// （纯 SDR 环境）。sdr_white 由后台轮询缓存零延迟读得（问题三基座·不内联调系统 API）。
pub fn set_anno_sdr_white(sdr_white: f32) {
    send(Cmd::SetAnnoSdrWhite { sdr_white });
}

/// 2.2：下发标注元素列（成品图物理像素）——后端 D2D1 渲染（恒开·旧门控已退役）
/// 渲染标注层（PSMain t5）；门控关时前端 Canvas 渲染，本函数不发命令（零回归）。
/// 2.2-d：`selected`/`hover` 供后端垫画选中/悬停高亮光晕。
/// 2.2(e)：`disp_scale` = 前端 dispScale（画布显示比例·compose UI 覆盖线宽反补偿）。
/// 2.3：`caret` = 文字输入光标（UI 覆盖层闪烁竖线·None = 非输入期/隐藏相位）。
/// 2.5：`eraser` = 橡皮擦指示器（UI 覆盖层空心圆环·None = 非橡皮擦工具/指针溢出）。
pub fn place_anno(
    els: Vec<AnnoEl>,
    selected: Option<i64>,
    hover: Option<i64>,
    disp_scale: f32,
    caret: Option<CaretRect>,
    eraser: Option<EraserRing>,
) {
    send(Cmd::Anno {
        els,
        selected,
        hover,
        disp_scale,
        caret,
        eraser,
    });
}

fn send(cmd: Cmd) {
    let mut guard = CMD_TX.lock().unwrap();
    if let Some(tx) = guard.as_ref() {
        if tx.send(cmd).is_err() {
            // 窗口线程已退出（异常路径）：清理残留 sender，后续命令全部 no-op
            nlog!("[hdr-layer] 命令发送失败（窗口线程已退出），通道清理");
            *guard = None;
        }
    }
}

/// 会话收口：发 Dismiss 命令让窗口线程自行销毁窗口（跨线程 DestroyWindow
/// 唯一合法路径）+ 轮询等销毁完成（v2 命令循环 rx.recv() 即时唤醒，不再依赖
/// 轮询节拍；200ms 上限），超时打日志（可观测降级铁律）。D3D 资源由窗口
/// 线程异步释放（零阻塞）。
pub fn dismiss() {
    let _guard = LAYER_MUTEX.lock().unwrap();
    let hwnd = HWND_CACHE.load(Ordering::SeqCst);
    if let Some(tx) = CMD_TX.lock().unwrap().take() {
        let _ = tx.send(Cmd::Dismiss);
    }
    if hwnd == 0 {
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    while unsafe { IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    if unsafe { IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool() {
        crate::nlog_err!("[hdr-layer] ⚠ dismiss：窗口未在 200ms 内销毁（窗口线程可能卡死，HDR 层或残留）");
    } else {
        nlog_key!("[hdr-layer] dismiss 完成（窗口已销毁）");
    }
}

// ============================== 窗口线程 ==============================

/// SDR 屏区域槽位（并集本地坐标 xyxy，最多 `SDR_RECT_MAX` 个；未用槽零填充 → PS
/// `px<x1(=0)` 恒不命中）。用途：成品图/前景跨到 SDR 屏时 PS 内高光 tonemap，
/// 防 scRGB>1.0 被 DWM 裁白爆炸。
///
/// 几何**只**来自 `monitors::rects_in_frame`（屏矩形唯一换算点，与 `plan` 的
/// `Screen.rect_union_local` 同一份数学、参考原点不同）。本函数只做「按 L1 能力
/// 筛选 + 入槽」，不再自行减原点——R3-B2 删除原 `sdr_regions_union_local`。
fn sdr_rect_slots(mons: &[MonitorInfo], origin: (i32, i32)) -> [[f32; 4]; SDR_RECT_MAX] {
    let mut out = [[0.0f32; 4]; SDR_RECT_MAX];
    let mut i = 0usize;
    for (m, r) in mons
        .iter()
        .zip(crate::core::sys::monitors::rects_in_frame(mons, origin))
    {
        if m.hdr.is_hdr {
            continue;
        }
        if i >= SDR_RECT_MAX {
            crate::nlog_warn!(
                "[hdr-layer] SDR 屏区域超 {SDR_RECT_MAX} 个，超出部分不做 tonemap（极端多屏）"
            );
            break;
        }
        out[i] = r;
        i += 1;
    }
    if i > 0 {
        nlog!("[hdr-layer] SDR 屏 tonemap 区域 {i} 处（并集本地坐标，防 HDR 高光裁白爆炸）");
    }
    out
}

fn layer_thread(
    buf: ScRgbBuf,
    union: Rect,
    rx: Receiver<Cmd>,
    app: AppHandle,
    on_shown: Option<Box<dyn FnOnce() + Send + 'static>>,
    overlay_hwnd: Option<isize>,
    preferred_monitor: Option<Rect>,
) {
    if let Err(e) = unsafe {
        run_layer(buf, union, rx, &app, on_shown, overlay_hwnd, preferred_monitor)
    } {
        // 初始化失败（建窗/swapchain/上传/首帧渲染）：RAII guard 已彻底清理
        // 窗口与缓存，此处如实上报 unavailable——前端不降级 SDR（HDR 环境绝不
        // 妥协），据 reason 归因并提示重试（再按热键 = 新会话重新 present 重建）。
        // 正常 dismiss 退出 run_layer 返回 Ok，不经此分支、不上报 unavailable。
        crate::nlog_event!(Error, "hdr-layer", "hdr.layer.init.failed", "窗口线程初始化失败（已清理，上报 unavailable）：{e:?}");
        let _ = app.emit("hdr-layer-unavailable", format!("init: {e:?}"));
    }
}

/// 空闲期窗口消息泵间隔（ms）：若 recv() 无限阻塞，阻塞期不泵消息
/// 会令窗口悬停被判定无响应（忙光标/画圈）。此值 = 命令到达的最大响应延迟上限，
/// 兼顾「空闲近零 CPU」（20 次/秒轻量泵取）与「窗口恒响应」。渲染仍由命令到达唤醒、
/// 超时分支只泵消息不渲染——不参与帧节拍（无 v1 recv_timeout 收集窗的按帧空等税）。
const PUMP_IDLE_MS: u64 = 50;
/// S3：选区活跃期 `GetCursorPos` 轮询间隔（ms）。只取样不推帧——zone 未变
/// 不进 decide_frame 的 dirty/self_driven → 0 Present；休眠仍回 PUMP_IDLE_MS。
const HINT_POLL_MS: u64 = 8;

/// D46：hover/hint 轮询的定时器分辨率（ms）。`recv_timeout(8ms)` 走系统等待对象，
/// 未提升分辨率时 Windows 默认 15.6ms tick 会把 8ms 实际放大成 ~15.6ms（D46 实测
/// 空闲采样间隔 p50=15.6ms → 光标进入新窗到 hover 快照变化 4~16.8ms）。轮询期间
/// 临时 `timeBeginPeriod(1)`，让 8ms 节拍真正 8ms；监听结束（或线程退出）立即恢复。
const POLL_TIMER_PERIOD_MS: u32 = 1;

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

/// D46：轮询期高分辨率定时器作用域（raise 一次 / drop 时配对恢复，绝不留全局状态）。
struct PollTimerResolution {
    raised: bool,
}

impl PollTimerResolution {
    fn new() -> Self {
        Self { raised: false }
    }

    fn set(&mut self, want: bool) {
        if want == self.raised {
            return;
        }
        // SAFETY: timeBeginPeriod/timeEndPeriod 是 winmm 的平衡配对调用（同一 uPeriod）。
        unsafe {
            if want {
                let _ = timeBeginPeriod(POLL_TIMER_PERIOD_MS);
            } else {
                let _ = timeEndPeriod(POLL_TIMER_PERIOD_MS);
            }
        }
        self.raised = want;
    }
}

impl Drop for PollTimerResolution {
    fn drop(&mut self) {
        self.set(false);
    }
}

// =================== D3：切换 HDR/SDR 预览不闪旧帧（域+内容原子提交） ===================
//
// 背景（2026-12-15 实机取证，ddagrab 16bit 读回）：切到 SDR 预览时前端先发
// Cmd::SetSdrPreview（域变），对应的 hdr_result_remap（内容变）随后才到（实测
// 间隔 5~20ms）。旧实现 SetSdrPreview 立即 recompose + mark_dirty，于是先呈现
// 一帧「新域 + 旧 result_sdr（上一档 target 的直通纹理 = 上一次热键唤醒时的
// 原始画面）」——亮部被 SDR 白锚定顶到 3.0 scRGB，随后才被映射后的新纹理替换。
// 用户看到的就是「闪一下上一次画面」。
//
// 修法：SetSdrPreview 只登记「待提交域」，不重合成、不置脏；等本次切换的
// Cmd::ResultSdr 到达时在同一段处理里一起提交域与内容（一次 recompose / 一次
// Present）。超时兜底见 DOMAIN_SWITCH_TIMEOUT_MS。纯函数，单测见 sdr_preview_*。

/// 域切换等待重映射内容到达的超时（ms）。正常 remap 5~30ms 即到；超过这个
/// 时间说明本次切换没有伴随内容更新（或重映射失败），以当前内容切换域——
/// 绝不永久停在旧域。只影响「切完这一下」，静止期无待提交域 → 仍 0 Present。
const DOMAIN_SWITCH_TIMEOUT_MS: u64 = 300;

/// 登记待提交域：on 与当前生效域相同 → 取消待提交（用户切回原域）；不同 →
/// 待提交 on。**不改变当前生效域**（由 `sdr_preview_resolve` 在内容到达时提交）。
fn sdr_preview_pending(current: bool, on: bool) -> Option<bool> {
    if on == current {
        None
    } else {
        Some(on)
    }
}

/// 把待提交域与内容一起落定：返回 (提交后的生效域, 是否真的改变)。
/// 只由 Cmd::Result / Cmd::ResultSdr / 超时兜底调用——三者都在同一次
/// recompose 前调用，故域与内容在同一帧生效。
fn sdr_preview_resolve(current: bool, pending: Option<bool>) -> (bool, bool) {
    match pending {
        Some(p) if p != current => (p, true),
        _ => (current, false),
    }
}

// =================== P1：按需呈现（dirty 驱动）判据 ===================
//
// 背景（2026-12-14 性能修复）：flip model 下 DWM 会一直保留交换链的最后一帧，
// **不 Present 屏幕就定格**——但反过来，只要本进程持续 Present，DWM 就必须每帧
// 重新合成整屏 surface（成本在 dwm，不在本进程：实测静止推帧时本进程 ≈0%、
// dwm 却 27%）。所以"空闲/静止不推帧"不是省 CPU，而是省 **DWM 的合成开销**。
//
// 判据只有三个布尔量（纯数据 + 纯函数 = 可脚本化单测，见 tests::frame_*）：
//   overlay_visible —— 图层窗口可见吗？不可见时 Present 是无意义合成 → 禁止；
//   dirty           —— 自上次 Present 后画面真的变了吗？否则不许推帧；
//   self_driven     —— 手势/过渡动画进行中吗？这类来源没有命令唤醒，需要按
//                      垂直同步节拍回来取样（本拍无脏 = 等下一拍，不 Present）。

/// `decide_frame` 的输入（纯数据，无冻结依赖）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameInput {
    /// 覆盖层（本线程的 HDR 图层窗口）当前是否可见。
    overlay_visible: bool,
    /// 自上次 Present 后画面是否确有变化（命令/手势/动画置脏）。
    dirty: bool,
    /// 是否存在"自驱"来源（手势采样 / 过渡动画）：需要按拍轮询，但**轮询不等于
    /// 推帧**——本拍没变化就等下一拍。
    self_driven: bool,
}

/// 本拍动作（三态互斥）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameAction {
    /// 渲染并 Present 一帧。
    Present,
    /// 自驱来源本拍无变化：等一记垂直同步（帧延迟可等待对象，带超时）后再取样；
    /// 不渲染、不 Present。
    WaitTick,
    /// 回到阻塞等命令（空闲/静止/覆盖层不可见）：零渲染、零 Present。
    Idle,
}

/// 纯函数：由判据决定本拍呈现动作。**这是"按需呈现"的唯一裁决点**——渲染循环
/// 只按它的输出执行，不再有"命令到达就渲染"的隐式路径。
///
/// 不变量（测试覆盖）：
/// 1. 不脏且非自驱 → Idle（空闲/静止永不 Present）；
/// 2. 覆盖层不可见 → Idle（即使脏/自驱）；
/// 3. 脏 → Present（命令帧即时呈现，不加人为延迟）；
/// 4. 自驱但本拍无脏 → WaitTick（按拍轮询，不推帧）；
/// 5. 动画/手势结束后（无脏、非自驱）→ Idle（停逐拍）。
fn decide_frame(input: FrameInput) -> FrameAction {
    if !input.overlay_visible {
        // 窗口不可见：Present 只会让 DWM 合成一张没人看得到的 surface。
        return FrameAction::Idle;
    }
    if input.dirty {
        return FrameAction::Present;
    }
    if input.self_driven {
        return FrameAction::WaitTick;
    }
    FrameAction::Idle
}

// =================== S3：选区边框直觉提示（命中/悬停全后端） ===================
//
// 命中区归属是纯函数（`core::edge_hint`），本节只负责：
//   1) 会话活跃期轮询 `GetCursorPos`（与 P3 手势同源）→ 纯函数算 zone；
//   2) 仅当 zone（或由其唯一决定的光标形状）变化 → `mark_dirty`；
//   3) D19（用户裁定 A）：**唯一命中源 = 后端 zone**。zone 变化时向后端→前端
//      emit `selection-zone`（载荷仅 u8 枚举，不含几何/bbox）；前端只做枚举→CSS
//      cursor 映射，拖拽模式（D18）也读同一枚举。后端不再 SetCursor/AttachThreadInput
//      ——单一光标写者（Chromium/CSS），根治与 WebView WM_SETCURSOR 的竞争闪烁；
//   4) 左键按下期冻结命中判定：不因拖拽中的几何变化重算 zone，也不发事件；
//      拖拽光标由前端按 dragState 维持（既有语义）；
//   5) 会话/选区不在、覆盖层隐藏、确认后、free 形即清空提示并停轮询，且若曾发布
//      过非 0 zone 就发一次 0 清除 → 前端不残留旧命中；P1 静止 0 Present 不破；
//   6) 范围：命中/悬停**只对矩形与椭圆**（用户裁定自由形不可二次调整）；
//      自由形仍画静态虚线选区框，但不参与命中与光标切换。

/// 当前是否绘制选区边框（S1 唯一画源 PSMain 的条件；与 run_composite 同判据）。
fn selection_border_active(s: &LayerState) -> bool {
    let result_border_on = s
        .result
        .as_ref()
        .map(|p| p.shape != 2 || s.result_sd.is_some())
        .unwrap_or(false);
    !result_border_on
        && s.stage == Stage::Awake
        && s.hole.is_some()
        && s.hole_mode != crate::core::mask::SHAPE_REGION
        && s.mask_rect.is_some()
}

/// 选区交互（S3 命中带轮询）的活跃条件——**纯交互层判定，只读选区事实源
/// `sel_hole`**（形状 + 并集局部矩形/点列）。
///
/// 设计约束（2026-01-02 回归的根因）：命中测试是交互，不是渲染。不得读
/// `mask_rect`（渲染层 `ensure_mask` 的产物；Clip 快路径为省 CPU 会跳过它），
/// 也不得读 `s.hole`（有效洞可能是 hover 的窗口洞，且由渲染状态机派生）。渲染层
/// 可以跳过遮罩烘焙，交互层不能因此静默消失。前端 `hitSel()` 对矩形/椭圆只读
/// 后端下发的 `selection-zone`，所以这里为 false 会让选区内所有按下退化成“重画新
/// 选区、无法移动/缩放”。
fn selection_hint_active(s: &LayerState) -> bool {
    let result_border_on = s
        .result
        .as_ref()
        .map(|p| p.shape != 2 || s.result_sd.is_some())
        .unwrap_or(false);
    let Some(sel) = s.sel_hole.as_ref() else {
        return false;
    };
    s.overlay_visible
        && matches!(s.stage, Stage::Awake)
        && !result_border_on
        && edge_hint::supports_hint(sel.mode)
}

/// 左键物理按下态（拖拽中冻结悬停提示/光标覆盖；与 trackpad 同源判定）。
fn left_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16) & 0x8000 != 0 }
}

/// 轮询一次指针并更新提示。返回 `(本拍是否需要一帧, 本拍要发给前端的 zone 事件)`。
/// zone 事件只在发布值变化时产生（`edge_hint::zone_event`），不是每 tick 发。
fn poll_selection_hint(s: &mut LayerState, union: Rect) -> (bool, Option<u8>) {
    // 拖拽中冻结：不重算 zone、不发事件（拖拽光标由前端按 dragState 维持）。
    let Some((cx, cy)) = crate::gestures::cursor() else {
        return (false, None);
    };
    if left_button_down() {
        return (false, None);
    }
    // 命中只认选区事实源 sel_hole（与渲染快路径是否生成 mask 纹理、hover 有效洞无关）。
    let Some(sel) = s.sel_hole.as_ref() else {
        return (false, None);
    };
    let px = (cx - union.x) as f32;
    let py = (cy - union.y) as f32;
    let spec = crate::core::mask::MaskSpec::new(sel.mode, sel.hole, sel.poly.clone());
    let zone = edge_hint::hit_zone(&spec, px, py, edge_hint::HIT_BAND_PX);
    let next = HintState::from_zone(zone);
    let prev = s.hint;
    s.hint_samples += 1;
    let redraw = edge_hint::needs_redraw(prev, next);
    if redraw {
        s.hint_changes += 1;
    }
    s.hint = Some(next);
    let zone_event = edge_hint::zone_event(s.zone_published, zone);
    if let Some(code) = zone_event {
        s.zone_published = code;
        s.zone_events += 1;
    }
    if redraw {
        crate::nlog!(
            "[hint] zone={:?} cursor={:?} ptr=({},{}) hole=({},{},{}x{}) shape={}",
            next.zone,
            next.cursor,
            cx,
            cy,
            sel.hole.x,
            sel.hole.y,
            sel.hole.width,
            sel.hole.height,
            sel.mode
        );
    }
    if redraw {
        s.mark_dirty();
        // D34 P-3：选区虚线/悬停画在 bg sharp 内容里 → 提示变化需重绘 bg sharp
        s.bg_sharp_dirty = true;
    }
    (redraw, zone_event)
}

/// 选区/会话不再活跃（会话结束/覆盖层隐藏/确认后/自由形）：清空提示态。
/// 返回 `Some(0)` = 需要向前端发一次 zone=0 清除（仅当曾发布过非 0）；否则 None。
/// 幂等：连续调用不会重复发事件。
fn clear_selection_hint(s: &mut LayerState) -> Option<u8> {
    let had = s.hint.is_some();
    s.hint = None;
    let ev = edge_hint::zone_clear_event(s.zone_published);
    if ev.is_some() {
        s.zone_published = 0;
        s.zone_events += 1;
    }
    if had {
        // D34 P-3：悬停高亮属于 bg sharp 内容（选区边框分支）；清除也要重绘
        s.bg_sharp_dirty = true;
    }
    ev
}

unsafe fn run_layer(
    mut buf: ScRgbBuf,
    union: Rect,
    rx: Receiver<Cmd>,
    app: &AppHandle,
    on_shown: Option<Box<dyn FnOnce() + Send + 'static>>,
    overlay_hwnd: Option<isize>,
    preferred_monitor: Option<Rect>,
) -> Result<()> {
    let d48_t0 = std::time::Instant::now();
    let (w, h) = (union.width.max(1) as u32, union.height.max(1) as u32);

    // 窗口类注册（一次性；重复注册返回 ERROR_CLASS_ALREADY_EXISTS 无害）
    let hinst = GetModuleHandleW(None)?;
    CLASS_ONCE.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });

    // WinRT Composition 线程公寓（D34 P-1）：对象线程亲和，必须在本窗口线程初始化。
    // 先强制建立线程消息队列（DispatcherQueue 依赖），再 RoInitialize(STA) +
    // CreateDispatcherQueueController（保活）。探针只建 DQ + Compositor；
    // DesktopWindowTarget/surface 在 build_context 里用真 HWND 建，任一环失败 →
    // 释放 WinRT 对象并回退旧 ForHwnd IGNORE 路径（见 build_context）。
    // 可用性决定窗口 exstyle——WS_EX_NOREDIRECTIONBITMAP 仅建窗时可加且不可事后
    // 追加，故先于建窗探测（回退路径已带 NOREDIRECTIONBITMAP 也无害：ForHwnd
    // swapchain 自带呈现，不依赖 GDI redirection surface）。
    {
        let mut probe_msg = MSG::default();
        let _ = PeekMessageW(&mut probe_msg, None, 0, 0, PM_NOREMOVE);
    }
    let winrt_apt = WinComApartment::init();
    let winrt_compositor: Option<Compositor> = if winrt_apt.ready() {
        match Compositor::new() {
            Ok(c) => Some(c),
            Err(e) => {
                crate::nlog_warn!(
                    "[hdr-layer] Compositor::new 失败（{e:?}），回退 ForHwnd IGNORE"
                );
                None
            }
        }
    } else {
        None
    };
    let use_winrt = winrt_compositor.is_some();
    nlog!(
        "[hdr-layer] WinRT Composition 探针：{use_winrt}（true=DesktopWindowTarget 真透明路径，false=回退 ForHwnd IGNORE）"
    );

    // 无边框普通 z 序窗口（overlay 是 topmost，恒在本层之上；HWND_TOP 提到
    // 普通组顶盖住用户窗口——快照定格语义）+ 交互零拦截（WS_EX_TRANSPARENT）。
    // 创建时不带 WS_VISIBLE：首帧渲染完成后才 ShowWindow（overlay 已可见
    // 盖在其上，本层显示无暴露帧——lib.rs 调用序：show_overlay 后才 present）
    let mut exstyle = WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW;
    if use_winrt {
        // 去 GDI redirection surface（WinRT Composition 内容全权呈现，省一份无用分配）
        exstyle |= WS_EX_NOREDIRECTIONBITMAP;
    }
    let hwnd = CreateWindowExW(
        exstyle,
        CLASS_NAME,
        w!(""),
        WS_POPUP,
        union.x,
        union.y,
        union.width,
        union.height,
        None,
        None,
        Some(hinst.into()),
        None,
    )?;
    // A0：自家层结构性截不上（创建即排除，见 window_manager::exclude_from_capture）
    crate::window_manager::exclude_from_capture(hwnd.0 as isize);
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_TOP),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
    HWND_CACHE.store(hwnd.0 as isize, Ordering::SeqCst);
    let d48_t_win = std::time::Instant::now();
    nlog_key!(
        "[hdr-layer] 窗口已创建 hwnd={} 几何=({},{},{},{}) 全尺寸 {}x{}",
        hwnd.0 as isize,
        union.x,
        union.y,
        union.width,
        union.height,
        w,
        h
    );

    // RAII 清理 guard（2026-09-06 生命周期加固）：窗口已创建即武装。此后任何
    // 提前返回（build_context/upload_img/render_frame 失败）都在 drop 时彻底
    // 清理——STATE 归零 + HWND_CACHE 归零（compare_exchange 只清本句柄，不偷
    // 新会话句柄）+ DestroyWindow（本线程内合法）。根治旧实现 `?` 跳过清理
    // 导致的窗口泄漏/死句柄残留（残留全屏窗口 = 黑屏/工具栏被盖根因之一）。
    struct Cleanup(HWND, bool);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if !self.1 {
                return;
            }
            STATE.with(|c| *c.borrow_mut() = None);
            if HWND_CACHE
                .compare_exchange((self.0).0 as isize, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }
    let cleanup = Cleanup(hwnd, true);

    let mut g = build_context(hwnd, w, h, winrt_compositor, preferred_monitor)?;
    let d48_t_ctx = std::time::Instant::now();
    // 并集原点（物理坐标）：本层一切「并集本地坐标」的零点（窗口/纹理/放置 rect
    // 全按它）。显示链路把并集本地放置 rect 还原为物理坐标后判 HDR 屏交集取
    // 白点倍率（`display_gain_inputs_of_rect`，与本层减原点换算互为反向）。
    let union_origin = (union.x, union.y);
    g.union_origin = union_origin;
    // SDR 屏区域（并集本地坐标）：成品图/前景跨到 SDR 屏时 PS 内高光 tonemap
    // 防裁白爆炸（2026-09-19 根治「HDR 内容拖到 SDR 屏爆炸」）；HDR 屏区域
    // scRGB 直出真 HDR 不动。会话级枚举一次（显示器拓扑会话期不变、06 §6
    // 「唤醒时取样，会话中不跟随」），几何来自 monitors 唯一换算点。
    let mons = crate::core::sys::monitors::enumerate();
    g.sdr_rects = sdr_rect_slots(&mons, union_origin);
    // D16：压暗外系数——**同一个换算函数**（显示域保留比 → 线性域保留系数），
    // 入参与 plan() 同源：该屏显示模式 + SDR 白点。两种屏域各算一次，CSDim 逐像素
    // 按 SdrRects 取用；矩形/椭圆/自由共用（只有这一处数学）。
    {
        use crate::core::display::{dim_keep_linear, SDR_WHITE_BASE};
        let hdr_white = mons
            .iter()
            .filter(|m| m.hdr.is_hdr)
            .map(|m| m.hdr.sdr_white_nits)
            .fold(SDR_WHITE_BASE, f32::max);
        g.dim_keep_sdr = dim_keep_linear(false, SDR_WHITE_BASE);
        g.dim_keep_hdr = dim_keep_linear(true, hdr_white);
        crate::nlog!(
            "[hdr-layer] D16 压暗系数（唯一换算 dim_keep_linear）：SDR 屏 {} / HDR 屏 {}（SDR 白点 {hdr_white} nits）",
            g.dim_keep_sdr,
            g.dim_keep_hdr
        );
    }
    // D41：标题 D2D/DWrite 渲染器随层会话构建（避免首次 hover 才建工厂/设备造成首帧卡顿）；
    // 失败 → None：后续按需重试，最终降级只画框不画标题。
    let title_renderer = match unsafe { crate::hdr_chrome::TitleRenderer::new(&g.device) } {
        Ok(r) => Some(r),
        Err(e) => {
            crate::nlog_warn!("[hdr-chrome] 标题渲染器初始化失败（降级只画框）: {e:?}");
            None
        }
    };
    let mut state = LayerState {
        ctx: g,
        stage: Stage::Awake,
        hole: None,
        last_hole: None,
        hole_mode: 0,
        // S2：free 点列在 Cmd::Dim 时转并集坐标写入；遮罩缓存初始为空（首帧重建）
        hole_poly: Vec::new(),
        hole_rects: Vec::new(),
        hole_round: None,
        sel_hole: None,
        hover: None,
        hover_titles: Vec::new(),
        hover_pose: None,
        hover_anim: None,
        title_renderer,
        mask_key: None,
        mask_rect: None,
        mask_slot: 0,
        mask_other_rect: None,
        hover_dim_w0: None,
        hole_ver: 0,
        last_hole_ver: 0,
        dim_inited: false, // 首帧 render_frame 全屏重建（§5.1 唤醒后全屏压暗）
        dim_dirty: true, // 初始：全屏压暗（系数由 dim_keep_linear 换算）
        // D16：首帧给未压暗冻结画面（dim_mix=0），渐入由首帧上屏后的事件驱动
        dim_mix: 0.0,
        dim_fade: None,
        // 手势自驱（P3）：None = 无手势；Some = 后端每帧自读光标驱动 hole
        gesture: None,
        // 上一次手势算出的 hole（屏幕物理坐标）：光标没动 → 不重算不渲染
        gesture_rect: None,
        gesture_samples: 0,
        gesture_changes: 0,
        reveal_clip_on: false,
        result: None,
        result_sdr: None,
        pending_sdr: None,
        sdr_remap_seq: 0,
        sdr_preview: false, // Bug B：SDR 预览默认关（raw HDR 直出）
        pending_sdr_preview: None, // D3：域切换等待重映射内容一起提交
        pending_sdr_since: None,
        blur_mix: 1.0, // ③ 静止默认全模糊（Awake 不读；进 Annotate 无动画时即刻全模糊≡旧行为）
        anno: None, // 2.2：标注靶惰性构建（首个 Cmd::Anno 且门控开时）
        anno_els: Vec::new(),
        anno_sel: None,  // 2.2-d：选中/悬停光晕 id（首个 Cmd::Anno 下发）
        anno_hover: None,
        mosaic_n: 0, // 2.2(e)：马赛克数量（首个 Cmd::Anno 下发·门控关恒 0）
        compose: None, // 2.2(e)：compose 管线惰性建（首个 Cmd::Anno 且门控开时）
        anno_disp_scale: 1.0,
        anno_prev: None, // 2026-10-19 状态全同去重（静止零重绘·防虚线框重绘蠕动）
        anno_caret: None, // 2.3 文字输入光标（UI 覆盖层闪烁竖线）
        anno_eraser: None, // 2.5 橡皮擦指示器（UI 覆盖层空心圆环·Canvas 迁入）
        anno_sdr_white: 80.0, // 问题二标注锚定 SDR 白（缺省 80=系统默认·随首帧装配下发）
        result_sd: None,     // S1：自由形状边框距离纹理（Result 时构建）
        bg_baked: false,     // 完成态背景模糊尚未烘焙
        bg_sharp_dirty: true, // D34 P-3：首帧渲染 bg sharp
        bg_blur_dirty: true,  // D34 P-3：首次进 Annotate 渲染 bg blur
        result_dirty: false,
        result_gen: 0,
        recompose_pending: false,
        free_keep: Vec::new(),
        result_free_uv: None,
        state_gen: 0,        // 显示状态代际（前端下发；旧代际命令丢弃）
        last_move_seq: 0,    // D57：ResultMove 单调序号（乱序旧位置丢弃）
        last_move_rect: None,
        place_anim: None, // D10：无在途过渡动画
        hint: None, // S3：悬停命中态（首采即置脏）
        hint_samples: 0,
        hint_changes: 0,
        zone_published: 0,
        zone_events: 0,
        // P1 按需呈现：首帧已在建链时 Present（下方 render_frame），入循环无脏；
        // 之后只有命令/手势/动画真正改变画面才置脏（见 mark_dirty）。
        dirty: false,
        // 覆盖层可见（ShowWindow 紧随首帧之后）；Dismiss 收口置 false（禁 Present）。
        overlay_visible: true,
        anim_stats: AnimStats::default(),
        anim_seq: 0,
        anim_base_stats: AnimStats::default(),
        anim_t0: None,
        anim_present_base: 0,
        anim_last_recompose_us: 0,
        anim_last_recompose_full: false,
        anim_last_wait_us: 0,
        anim_last_wait_called: false,
        drag: DragProbe::default(),
    };
    let d48_t_title = std::time::Instant::now();
    // 原始帧上传（D48：全并集一次性 UpdateSubresource 直传；动态放置图仍走 staging+CopyResource）
    {
        let src = state.ctx.src_tex.clone();
        upload_img_direct(&state.ctx, &src, &buf.bytes, buf.w, buf.h)?;
    }
    let d48_t_upload = std::time::Instant::now();
    buf.bytes = Vec::new(); // 立即释放（132MB 级@双4K）
    // 任务 2（D16 更新）：Awake 启动即用统一压暗载体（CSDim）。首帧 dim_mix=0
    // = 未压暗冻结画面，此后 100ms 内由渲染循环把系数渐入到终值（见下方
    // "首帧已上屏" 段）；不再有 DComp 1×1 黑 visual，也就没有「旧全屏合成 ↔
    // clip」换载帧（那一帧会先暗后亮 / 双压暗）。
    // 首帧渲染后再显示（overlay 已在 z 序上方，无暴露帧）
    render_frame(&mut state)?;
    let d48_t_render = std::time::Instant::now();
    // WinRT Composition 的视觉树改动按 DispatcherQueue 批处理（无显式 Commit）：
    // 首帧 Present 后、ShowWindow 前泵一次窗口消息，让 target/root/sprite 创建批次
    // 落地，避免窗口显示后出现一瞬透明空窗（与旧 DComp Commit 等价；仅此一次，
    // 不参与渲染节拍，不增加 Present）。
    if state.ctx.winrt.is_some() {
        pump_winrt_batch(16);
    }
    let d48_t_pump = std::time::Instant::now();
    STATE.with(|c| *c.borrow_mut() = Some(state));
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    // ---- 事件驱动（不再用死时间）----
    // 1) 等首帧真正被 DWM 取走（帧延迟等待对象 = 上屏的权威信号）；
    // 2) 此刻才把压暗从 0 渐入到 1（D16：CSDim 系数渐变，DIM_FADE_MS）；
    // 3) 同一时刻通知前端"原生层已上屏"，前端据此开始顶栏入场。
    let fw = STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.ctx.frame_wait)
            .unwrap_or(0)
    });
    if fw != 0 {
        unsafe {
            WaitForSingleObject(
                windows::Win32::Foundation::HANDLE(fw as *mut core::ffi::c_void),
                500,
            );
        }
    }
    if crate::d48_log_on() {
        let ms = |a: std::time::Instant, b: std::time::Instant| {
            b.duration_since(a).as_secs_f64() * 1000.0
        };
        let now = std::time::Instant::now();
        crate::nlog!(
            "[d48][hdr-first] 建链→首帧上屏 总 {:.1}ms = 建窗口 {:.1} + build_context {:.1} + SDR/D16/标题渲染器 {:.1} + scRGB上传 {:.1} + 首帧render {:.1} + WinRT泵 {:.1} + 帧延迟等待 {:.1}",
            ms(d48_t0, now),
            ms(d48_t0, d48_t_win),
            ms(d48_t_win, d48_t_ctx),
            ms(d48_t_ctx, d48_t_title),
            ms(d48_t_title, d48_t_upload),
            ms(d48_t_upload, d48_t_render),
            ms(d48_t_render, d48_t_pump),
            ms(d48_t_pump, now),
        );
    }
    // D16：压暗渐入 = CSDim 系数从「未压暗」逐拍换到终值（渲染循环自驱，见
    // 循环内 `dim_fade` 驱动段）。旧实现是 DComp 1×1 黑 visual 的 EffectGroup
    // opacity（合成器时间线）；载体统一到 CSDim 后改由系数渐变实现同一观感。
    let fade_armed = STATE.with(|c| {
        let mut b = c.borrow_mut();
        match b.as_mut() {
            Some(s) => {
                s.dim_fade = Some(std::time::Instant::now());
                s.dim_inited = false; // 渐入期系数每拍变 → 每拍全屏重写 dim
                s.dim_dirty = true;
                s.mark_dirty();
                true
            }
            None => false,
        }
    });
    crate::nlog!(
        "[hdr-layer] 首帧已上屏 → 压暗渐入 {DIM_FADE_MS}ms = {fade_armed}"
    );
    // 通知唤起方可以显示 overlay（docs/04 §9）；与压暗渐入同一时刻。
    if let Some(cb) = on_shown {
        cb();
        // 前端顶栏入场由本事件触发（与压暗渐入同一时刻）
        let _ = app.emit("hdr-layer-shown", serde_json::json!({}));
    }
    // 与原生层同一瞬间显示 overlay（异步调用：只投递 SW_SHOW，不跨线程同步等待）。
    // 根因（2026-12-07 实机日志）：交给主线程 show 会排队约 194ms，压暗先出、顶栏后到。
    if let Some(h) = overlay_hwnd {
        let _ = ShowWindowAsync(HWND(h as *mut core::ffi::c_void), SW_SHOWNOACTIVATE);
    }
    // ★ ready 握手（2026-09-06）：swapchain + 纹理上传 + 首帧渲染 + ShowWindow
    // 全部成功，HDR 层真正建成并显示——此刻才通知前端可信任。前端 hdrLayerReady
    // 由本事件驱动（不再盲目信任快照期望标志），杜绝“后端未验证就报 active、
    // 线程随即崩溃、前端隐藏 SDR 垫底走 HDR 路径 → 黑屏/透明”的沟通缺陷。
    // `clip` 字段 = WinRT 分层是否可用（保留给前端日志/兼容；选区边框始终由原生层绘制）
  let clip_on = STATE.with(|c| {
      c.borrow()
          .as_ref()
          .map(|s| s.ctx.winrt.is_some())
          .unwrap_or(false)
  });
  // 0.1.17：原生亮框（含原生实时尺寸标签）是否可用——true 时前端不再渲染 DOM 尺寸标签
  // （否则拖拽期每帧更新全并集 WebView2，DWM 整窗重合成会回来）；false 时保留 DOM 标签兜底。
  let reveal_on = STATE.with(|c| {
      c.borrow()
          .as_ref()
          .map(|s| {
              s.ctx
                  .winrt
                  .as_ref()
                  .map(|w| w.split && w.blur.is_some() && w.reveal_window.is_some())
                  .unwrap_or(false)
          })
          .unwrap_or(false)
  });
  let _ = app.emit(
      "hdr-layer-ready",
      serde_json::json!({ "clip": clip_on, "reveal": reveal_on }),
  );
    crate::startup::readiness::set_hdr(true);
    nlog_key!("[hdr-layer] ready：scRGB 上传完成并显示，已通知前端（统一显示管线就绪）");

    // 消息 + 命令驱动渲染循环（2026-09-06 性能，2026-09-07 延迟根治 ⅰ）：
    // 仅命令到达才渲染一帧并 Present——空闲（编辑静止/标注静止）零渲染：
    // flip model 下 DWM 保持最后帧，屏幕定格无闪烁；消除旧实现 16ms 死循环
    // + 60fps 全屏 PS 空转的持续 GPU/CPU 占用（整体卡顿/风扇负载来源）。
    // ★ v1 缺陷（用户反馈「动画更卡，任务管理器占用不高」）：recv_timeout
    // 16ms 收集在命令流里每次渲染前强制空等满超时——前端命令间隔 ≈18ms/
    // rAF 16.7ms > 16ms 窗口，帧周期 = 空等 + 渲染 + Present(1) vsync 阻塞
    // ≈ 25~30fps 且节奏抖动；线程大多在 sleep = 占用不高却卡。
    // ★ v2 = rx.recv() 阻塞等首条（到达即唤醒、零人为延迟）+ try_recv 排水
    // （同批连发命令合并为一帧渲染，状态覆盖式收敛），渲染节拍由 Present(1)
    // vsync 阻塞统一为 60fps 均匀帧——无命令时线程阻塞在 recv，零 GPU/CPU。
    // 窗口消息每轮循环顶部泵取：窗口无交互（WS_EX_TRANSPARENT）、销毁走
    // Cmd::Dismiss 由本线程 drop guard 执行，无 WM_QUIT/外部 DestroyWindow 依赖。
    // ★ v3（2026-09-19）：recv() 无限阻塞改 recv_timeout(PUMP_IDLE_MS)——旧「空闲期
    // 不泵消息无害」的假设不成立：recv() 阻塞期本线程不泵消息 → 窗口悬停被判定
    // 无响应（忙光标/画圈）。
    // recv_timeout 空闲每 ≤50ms 泵一次消息保窗口恒响应；渲染仍由命令到达唤醒（超时
    // 分支只泵不渲染、不参与帧节拍），v2 的动画流畅度与「空闲零 GPU」完全保留。
    let mut msg = MSG::default();
    let mut quit = false;
    let mut crashed = false;
    // D46：hover/hint 8ms 轮询期间临时提升进程定时器分辨率（见 POLL_TIMER_PERIOD_MS）。
    let mut poll_timer = PollTimerResolution::new();
    // ③ 绿框过渡动画（决策A 延伸，2026-10-05）：渲染后 emit 实际放置 rect 的
    // 节流戳（8ms——2026-10-06 降自 12ms：done 态移动视图（hdrDoneGeom）也由此
    // 驱动，8ms ≥120Hz 上限使绿框跟随纹理不丢帧）。
    let mut last_rect_emit = std::time::Instant::now();
    // Bug A 根治（2026-10-17）：上次 emit 的并集本地 rect——emit 触发从「纯 8ms
    // 时间节流」升级为「rect 变化即发 ∪ 8ms 心跳」，保证滚轮平移的终位必被 emit
    // （详见渲染循环 emit 处注释）。初值 None → 首帧 changed=true 必发（绿框初始化）。
    let mut last_emit_rect: Option<Rect> = None;
    // D33 取证（NLS_HDR_ANIMLOG=1）：逐拍日志的去重基准（动画序号/上次计数）。
    let mut anim_log_seq: u64 = 0;
    let mut anim_log_prev = AnimStats::default();
    /// P1（Channel）：rect 通道未注册/发送失败的一次性提示门——只打一次，不刷屏。
    static RECT_SEND_WARNED: AtomicU32 = AtomicU32::new(0);
    while !quit {
        // 窗口消息泵（不阻塞；WM_QUIT 快速退出）
        loop {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            if msg.message == WM_QUIT {
                quit = true;
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if quit {
            break;
        }
        // 命令：recv_timeout 等首条——命令到达**立即**返回处理（渲染由到达事件唤醒、
        // 零人为延迟）；空闲超时（PUMP_IDLE_MS）仅回循环顶部泵窗口消息、**不渲染**
        // （零 GPU）。收到命令后 try_recv 排水合并同批积压，一帧渲染反映最新状态
        // （渲染前状态覆盖式收敛）。
        // 手势期（P3）：不阻塞等待命令——0 超时立即回到渲染，节奏由 Present(1)
        // 的垂直同步自然决定（不设任何频率值）；光标没动则跳过渲染。
        let gesture_on = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(|s| s.gesture.is_some() && matches!(s.stage, Stage::Awake))
                .unwrap_or(false)
        });
        // D10：过渡动画进行中同样是"自驱渲染"——几何在合成器上跑，本线程按同一
        // 曲线逐拍推模糊/域掩码，节拍由 Present(1) 决定（不设帧频常量）。
        // D34 P-4：合成器时间线（compositor=true）由合成器演姿态——不逐拍自驱
        // Present；已起表后按剩余时长阻塞等待收口，未起表则等命令/内容就绪。
        let (anim_on, anim_comp, anim_comp_started, anim_remaining_ms) = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(|s| match s.place_anim.as_ref() {
                    Some(a) => {
                        let started = a.compositor && a.started;
                        let rem = if started {
                            (a.dur_ms.max(1) as u64).saturating_sub(a.t0.elapsed().as_millis() as u64)
                        } else {
                            0
                        };
                        (true, a.compositor, started, rem)
                    }
                    None => (false, false, false, 0),
                })
                .unwrap_or((false, false, false, 0))
        });
        // D16：唤起压暗渐入进行中同样是"自驱渲染"（系数每拍变，必须重跑 CSDim）。
        let fade_on = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(|s| s.dim_fade.is_some())
                .unwrap_or(false)
        });
        // D3：有「待提交的显示域」时不能走空闲 continue——否则重映射迟迟不到时
        // 超时兜底永远得不到执行（本线程平时在 recv_timeout 里按 PUMP_IDLE_MS 醒来）。
        let domain_pending = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(|s| s.pending_sdr_preview.is_some())
                .unwrap_or(false)
        });
        // S3：选区边框活跃期 → 以 HINT_POLL_MS 轮询指针（只取样，不推帧）。
        // 会话不可见/无选区/已有成品图边框时不轮询（覆盖层隐藏即停）。
        let hint_on = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(selection_hint_active)
                .unwrap_or(false)
        });
        // D41：窗口模式 hover 监听——复用同一 8ms 轮询节拍（仅 Awake + window +
        // 无选区/结果 + 层可见；光标不动且表不脏时下方采样不产生任何变化）。
        let hover_on = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(hover_watch_active)
                .unwrap_or(false)
        });
        // D43：hover chrome 过渡动画进行中 → 自驱逐拍（Present(1) 定节拍，静止后停）。
        let hover_anim_on = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(|s| s.hover_anim.is_some())
                .unwrap_or(false)
        });
        // D46：轮询活跃（窗口 hover 监听 / S3 提示）→ 保证 recv_timeout(HINT_POLL_MS)
        // 真正按 8ms 唤醒（否则系统 15.6ms tick 使 hover 目标检测延迟翻倍）。
        poll_timer.set(hover_on || hint_on || hover_anim_on);
        // S3/D19：提示不可用（选区/会话清空、覆盖层隐藏、确认后、free 形）→ 在
        // recv 等待之前立即清空并只发一次 zone=0。不能只靠循环末尾的 S3 段：
        // 非提示态空闲时 timeout 分支会 `continue` 跳过末尾段，遗留旧 zone。
        if !hint_on {
            let zone_clear = STATE.with(|c| {
                c.borrow_mut().as_mut().and_then(clear_selection_hint)
            });
            if zone_clear.is_some() {
                let _ = app.emit("selection-zone", 0u8);
            }
        }
        let recv_wait = if gesture_on || fade_on || hover_anim_on || (anim_on && !anim_comp) {
            std::time::Duration::ZERO
        } else if anim_comp_started {
            // 合成器时间线运行中：不逐帧泵/Present，睡到时间线终点再收口（命令到达
            // 仍会立即唤醒处理）。
            std::time::Duration::from_millis(anim_remaining_ms)
        } else if domain_pending {
            // D3：等待重映射内容到达期间按 PUMP_IDLE_MS 醒来检查超时兜底。
            std::time::Duration::from_millis(PUMP_IDLE_MS)
        } else if hint_on || hover_on {
            std::time::Duration::from_millis(HINT_POLL_MS)
        } else {
            std::time::Duration::from_millis(PUMP_IDLE_MS)
        };
        let mut woke_by_cmd = false;
        match rx.recv_timeout(recv_wait) {
            Ok(cmd) => {
                woke_by_cmd = true;
                if handle_cmd(cmd, union) {
                    break; // Dismiss：正常收口退出
                }
                while let Ok(c2) = rx.try_recv() {
                    if handle_cmd(c2, union) {
                        quit = true;
                        break;
                    }
                }
                if quit {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                // 空闲：本轮已在循环顶部泵过窗口消息，不渲染（零 GPU），
                // 继续等命令（阻塞期不再无上限不泵消息）。
                // 手势期例外：超时正是"该看一帧光标"的时刻，落到下面的驱动段。
                // 过渡动画期例外：同上，超时即"该推进下一拍模糊"。
                if !gesture_on
                    && !anim_on
                    && !fade_on
                    && !hint_on
                    && !hover_on
                    && !hover_anim_on
                    && !domain_pending
                {
                    continue;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                // 所有 sender 已 drop（dismiss 已 take）：收尾退出
                break;
            }
        }
        // ---- 手势驱动（P3）：每帧自读光标 → 合成 Dim（复用坐标换算与增量重绘）----
        // 只有"洞真的变了"才渲染：光标没动 → 零 GPU，这是本机制不烧显卡的关键。
        //
        // P4 顺序（关键，别调换）：**先等到点 → 再读光标 → 立刻渲染**。
        // 若先读光标再等待，洞里装的就是最多一个等待时长之前的位置——实测表现为
        // "亮区又跟不上绿框"（2026-12-05 踩过）。等待上限 8ms：超时也照走，
        // 保证命令与光标变化不会被无限期推后。
        let gesture_need_render = {
            let mut need = false;
            let gesture_spec = STATE.with(|c| {
                c.borrow().as_ref().and_then(|s| {
                    if matches!(s.stage, Stage::Awake) {
                        s.gesture
                    } else {
                        None
                    }
                })
            });
            if let Some(spec) = gesture_spec {
                let fw = STATE.with(|c| {
                    c.borrow()
                        .as_ref()
                        .map(|s| s.ctx.frame_wait)
                        .unwrap_or(0)
                });
                if fw != 0 && std::env::var("NLS_NO_PREWAIT").is_err() {
                    // SAFETY: fw 是交换链持有的有效句柄，等待不改其状态
                    unsafe {
                        WaitForSingleObject(windows::Win32::Foundation::HANDLE(fw as *mut _), 8);
                    }
                }
                if let Some(cur) = crate::gestures::cursor() {
                    // D23：选区框由本线程自驱，Shift 约束也必须在同一次自读里生效
                    // （否则按下/抬起 Shift 只改前端 sel，绿框要等松手 flush 才变）。
                    let rect = crate::gestures::hole_rect_shifted(
                        spec.origin,
                        cur,
                        union,
                        crate::gestures::shift_down(),
                    );
                    // 一次统计：本次是第几帧、洞是否变化（变化才需要渲染 + 下发给 Dim）
                    let (changed, first_change) = STATE.with(|c| {
                        let mut b = c.borrow_mut();
                        match b.as_mut() {
                            Some(s) => {
                                s.gesture_samples += 1;
                                s.drag.gesture_samples += 1;
                                if s.gesture_rect == Some(rect) {
                                    (false, false)
                                } else {
                                    s.gesture_rect = Some(rect);
                                    s.gesture_changes += 1;
                                    s.drag.gesture_changes += 1;
                                    (true, s.gesture_changes == 1)
                                }
                            }
                            None => (false, false),
                        }
                    });
                    if first_change {
                        nlog!(
                            "[gesture] 首次驱动 hole=({},{},{}x{})",
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height
                        );
                    }
                    if changed {
                        // 与前端 set_hdr_dim 同一入口：屏幕物理坐标 → 线程内转并集坐标。
                        // handle_cmd 返回 true 仅表示 Dismiss（收口），此时不渲染。
                        need = !handle_cmd(Cmd::Dim(Some(rect), spec.shape, Vec::new(), 0), union);
                    }
                }
            }
            need
        };
        // ---- D10 过渡动画驱动：几何在合成器，本线程只跟模糊/圆角/对账 rect ----
        // 有在途命令时已由命令处理推进过状态；仅"超时自驱"这一路需要本函数显式
        // 推进（否则纯靠合成器演几何、背景模糊不渐变——用户明确要过"随移动逐渐
        // 模糊"）。到期收口（钉终态 + 回调）也在这里。
        let anim_need_render = if anim_on {
            drive_place_anim(!woke_by_cmd)
        } else {
            false
        };
        // ---- D16：唤起压暗渐入驱动（自驱）----
        // dim_mix: 0→1 线性推进；每拍置 dim_inited=false + dim_dirty，让 render_frame
        // 全屏重跑 CSDim（系数在变，不能走增量）。到期钉终值 1.0 并停自驱。
        let fade_need_render = if fade_on {
            STATE.with(|c| {
                let mut b = c.borrow_mut();
                match b.as_mut() {
                    Some(s) => {
                        if let Some(t0) = s.dim_fade {
                            let t = t0.elapsed().as_secs_f32()
                                / (DIM_FADE_MS as f32 / 1000.0);
                            if t >= 1.0 {
                                s.dim_fade = None;
                                s.dim_mix = 1.0;
                            } else {
                                s.dim_mix = t;
                            }
                        }
                        s.dim_inited = false;
                        s.dim_dirty = true;
                        s.mark_dirty();
                        true
                    }
                    None => false,
                }
            })
        } else {
            false
        };
        // ---- S3 悬停提示驱动（只取样；zone 变化才置脏/发事件）----
        // 非活跃时清空提示态（幂等）：若曾发布过命中则发一次 zone=0（清除）。
        // 事件仅在变化时发（不是每 tick），不增加 IPC 频率。
        let (hint_need_render, zone_event) = STATE.with(|c| {
            match c.borrow_mut().as_mut() {
                Some(s) => {
                    // 命令处理后状态可能已变（确认/清选区/隐藏/free）：用**当前**状态
                    // 判定是否仍轮询，避免拿循环顶部旧 hint_on 再发一个过期 zone。
                    if selection_hint_active(s) {
                        poll_selection_hint(s, union)
                    } else {
                        (false, clear_selection_hint(s))
                    }
                }
                None => (false, None),
            }
        });
        if let Some(code) = zone_event {
            let _ = app.emit("selection-zone", code);
        }
        // D47：hover chrome 动画期按 DWM 合成节拍定拍——每合成帧最多渲染/提交
        // 一帧。此前动画期 recv_wait=0 忙循环，每 ~1.6ms 连发一个 Present（实测
        // 前 ~40ms 连发 ~26 帧，DWM 排队后在 60Hz 上把动画拉成 ~400ms 慢放），
        // 造成观感"前半堵、后半顺"且动画期 CPU/GPU 占用高。帧延迟可等待对象在
        // 本交换链上实测不节流（Present 前 wait 立即返回），故用 DwmFlush 对齐
        // 合成器时钟：姿态仍按 elapsed 实时求值，每合成帧取最新姿态上屏。
        {
            let (anim_on_hover, fade_active) = STATE.with(|c| {
                c.borrow()
                    .as_ref()
                    .map(|s| (s.hover_anim.is_some(), s.dim_fade.is_some()))
                    .unwrap_or((false, false))
            });
            // D48：D16 唤起压暗渐入（100ms）同样按 DWM 合成节拍定拍——旧实现渐入
            // 期 recv_wait=0 忙循环，100ms 内连发 30+ 次 Present（实测约 2~3ms/
            // 次），把 DWM 队列打满/动画窗口占用抬高（与 D47 hover 前半堵同根因）。
            // 系数仍按 elapsed 实时求值（时长不变），只是每合成帧最多提交一帧。
            if (anim_on_hover || fade_active) && std::env::var("NLS_NO_PREWAIT").is_err() {
                let t_wait = std::time::Instant::now();
                let r = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
                if r.is_err() {
                    // DWM 不可用（远程/禁用合成）兜底：至少让出一拍，避免忙转。
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                if d47_on() {
                    crate::nlog!(
                        "[d47] dwmflush ok={} dur_us={}",
                        r.is_ok(),
                        t_wait.elapsed().as_micros()
                    );
                }
                if crate::d48_log_on() && fade_active && !anim_on_hover {
                    crate::nlog!(
                        "[d48][fade] dwmflush ok={} dur_us={} dim_mix={:.3}",
                        r.is_ok(),
                        t_wait.elapsed().as_micros(),
                        STATE.with(|c| c.borrow().as_ref().map(|s| s.dim_mix).unwrap_or(0.0))
                    );
                }
            }
        }
        // ---- D41：窗口模式 hover 采样（复用 S3 轮询节拍/GetCursorPos）----
        // 光标不动且遮挡表不脏 → sample 查表返回同快照 → apply 不置脏/不 Present。
        // 事件修正：遮挡表脏（移动/遮挡/显隐/最小化等）→ 即使光标静止也重算可见区域。
        let (_hover_changed, prewarm_hwnd) = STATE.with(|c| {
            let mut b = c.borrow_mut();
            let Some(s) = b.as_mut() else {
                return (false, None);
            };
            if !hover_watch_active(s) {
                // D43：状态已不满足 hover 监听（确认/选区/结果/模式切走/隐藏）→ 立即清，
                // 不留过渡动画（此时 chrome 本就不该再画，淡出只会空推帧）。
                // D52：确认点击只 suspend——结果未就位前保持亮区/chrome（不黑一下），
                // 结果就位/Stage 非 Awake/隐藏/模式切走时再立即清。
                if hover_watch_hold(s) {
                    return (false, None);
                }
                let had = clear_hover_state(s);
                return (had, None);
            }
            let snap = match crate::gestures::cursor() {
                Some((cx, cy)) => crate::hover::sample(
                    windows::Win32::Foundation::POINT { x: cx, y: cy },
                ),
                None => None,
            };
            apply_hover_snapshot(s, snap)
        });
        if let Some(hwnd) = prewarm_hwnd {
            // 预热放后台线程（不阻塞 hover 首帧渲染）；失败静默（确认时再懒建）。
            let _ = std::thread::Builder::new()
                .name("d41-wgc-prewarm".to_string())
                .spawn(move || crate::core::capture::prewarm_window_session(hwnd));
        }
        // D43：hover chrome 过渡动画逐拍推进（姿态变化才置脏/Present；到期钉终态）。
        let hover_anim_need_render = STATE.with(|c| {
            let mut b = c.borrow_mut();
            match b.as_mut() {
                Some(s) => drive_hover_anim(s),
                None => false,
            }
        });
        if d46_on() && hover_on && !hover_anim_on {
            crate::nlog!("[d46] 采样 tick qpc={} wall_us={}", d46_qpc(), d46_us());
        }
        // ---- D3 超时兜底：域切换等待内容重映射超过上限 → 以当前内容提交域 ----
        // 正常路径由 Cmd::ResultSdr 同帧提交（不会走到这里）；这是"没有伴随
        // 重映射 / 重映射失败"时的退路，避免新域永远不生效。
        let _domain_timeout = STATE.with(|c| {
            let mut binding = c.borrow_mut();
            let Some(s) = binding.as_mut() else {
                return false;
            };
            let expired = s.pending_sdr_preview.is_some()
                && s.pending_sdr_since
                    .map(|t| t.elapsed() >= std::time::Duration::from_millis(DOMAIN_SWITCH_TIMEOUT_MS))
                    .unwrap_or(false);
            if !expired {
                return false;
            }
            let (new_domain, changed) =
                sdr_preview_resolve(s.sdr_preview, s.pending_sdr_preview.take());
            s.pending_sdr_since = None;
            if changed {
                s.sdr_preview = new_domain;
            }
            crate::nlog_warn!(
                "[hdr-layer] 域切换等待重映射超时（{DOMAIN_SWITCH_TIMEOUT_MS}ms）→ 以当前内容提交：SDR 预览={new_domain}"
            );
            recompose(s);
            s.mark_dirty();
            true
        });
        // ---- P1 按需呈现裁决（纯函数 `decide_frame`）：脏才渲染，静止/空闲零 Present ----
        // 三判据：覆盖层可见 / dirty（命令·手势·动画真的改了画面）/ 自驱来源
        // （手势·动画按拍轮询，但"轮询"不等于"推帧"）。裁决点唯一，便于审计/单测。
        let (state_dirty, overlay_visible) = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .map(|s| (s.dirty, s.overlay_visible))
                .unwrap_or((false, false))
        });
        // 自驱驱动函数的返回值 = "本拍确实要一帧"（与置脏互为保险，防漏置脏）
        let dirty = state_dirty
            || gesture_need_render
            || anim_need_render
            || fade_need_render
            || hint_need_render
            || hover_anim_need_render;
        let self_driven = gesture_on || anim_on || fade_on || hover_anim_on;
        match decide_frame(FrameInput {
            overlay_visible,
            dirty,
            self_driven,
        }) {
            FrameAction::Idle => continue,
            FrameAction::WaitTick => {
                // 自驱但本拍无变化：不渲染、不 Present。帧延迟等待已在**取样之前**
                // 做过（手势/动画入口，见 P4 注释）——这里只在句柄不可用时退避 1ms，
                // 防忙等空转（实测 2.28M 次/秒）。
                let fw = STATE.with(|c| {
                    c.borrow()
                        .as_ref()
                        .map(|s| s.ctx.frame_wait)
                        .unwrap_or(0)
                });
                if fw == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                } else if hover_anim_on {
                    // D43：hover 动画自驱但本拍姿态尚未变化（vsync 前重复采样）→ 等一记
                    // 帧延迟再推进，避免空转；姿态变化后下一拍正常 Present。
                    // SAFETY: fw 是交换链持有的有效帧延迟等待句柄。
                    unsafe {
                        WaitForSingleObject(windows::Win32::Foundation::HANDLE(fw as *mut _), 8);
                    }
                }
                continue;
            }
            FrameAction::Present => {}
        }
        let mut ok = true;
        // 帧耗时打点（3.7d）：仅掉帧（>33ms 单帧预算）时 DEBUG 落痕——常态零刷屏、
        // 卡顿可观测。
        let prof_draw0 = PROF_DRAW_US.load(Ordering::Relaxed);
        let prof_present0 = PROF_PRESENT_US.load(Ordering::Relaxed);
        let prof_dim0 = PROF_DIM_US.load(Ordering::Relaxed);
        let frame_t0 = std::time::Instant::now();
        STATE.with(|c| {
            let mut binding = c.borrow_mut();
            match binding.as_mut() {
                Some(state) => {
                    if drag_log_on() {
                        state.drag.begin_frame();
                        state.drag.frame_start = Some(frame_t0);
                        state.drag.recomp_start = state.anim_stats.recompose_calls;
                    }
                    if render_frame(state).is_err() {
                        ok = false;
                    }
                }
                None => ok = false,
            }
        });
        let frame_ms = frame_t0.elapsed().as_secs_f64() * 1000.0;
        if d46_on() {
            let (t_ms, x0, x1) = STATE.with(|c| {
                c.borrow()
                    .as_ref()
                    .map(|s| {
                        let t_ms = s
                            .hover_anim
                            .as_ref()
                            .map(|a| a.t0.elapsed().as_secs_f32() * 1000.0)
                            .unwrap_or(-1.0);
                        let p = s.hover_pose.as_ref();
                        (t_ms, p.map(|p| p.x0).unwrap_or(0.0), p.map(|p| p.x1).unwrap_or(0.0))
                    })
                    .unwrap_or((-1.0, 0.0, 0.0))
            });
            crate::nlog!(
                "[d46] 帧完成 qpc={} wall_us={} 帧耗时_us={} 动画t_ms={:.2} x0={:.2} x1={:.2}",
                d46_qpc(),
                d46_us(),
                frame_t0.elapsed().as_micros(),
                t_ms,
                x0,
                x1
            );
        }
        // D35 框选拖动逐帧取证（默认关）：只在确有拖动工作（遮罩/dim/bg）的帧落一行。
        if drag_log_on() {
            STATE.with(|c| {
                let mut b = c.borrow_mut();
                let Some(s) = b.as_mut() else { return };
                let p = s.drag;
                let did = p.cmds > 0 || p.mask_rebuilt || p.dim_us > 0 || p.bg_drawn;
                if !did {
                    s.drag.reset_pending();
                    return;
                }
                let gap_us = match (p.frame_start, p.last_frame_start) {
                    (Some(f), Some(l)) => f.duration_since(l).as_micros() as u64,
                    _ => 0,
                };
                crate::nlog!(
                    "[draglog] 帧={:.2}ms 间隔={:.2}ms Present={:.2}ms×{} ｜ Dim命令={}次(手势样本={} 变化={}) ｜ 遮罩重建={} {}px raster={:.2}ms upload={:.2}ms ｜ dimCS={:.2}ms({}px) ｜ bgSharp={:.2}ms({}) pose={:.2}ms pump={:.2}ms ｜ recompose={}次 hole={:?} shape={} ｜ stage={}",
                    frame_ms,
                    gap_us as f64 / 1000.0,
                    p.present_us as f64 / 1000.0,
                    p.presents,
                    p.cmds,
                    p.gesture_samples,
                    p.gesture_changes,
                    if p.mask_rebuilt { "是" } else { "否" },
                    p.mask_px,
                    p.raster_us as f64 / 1000.0,
                    p.upload_us as f64 / 1000.0,
                    p.dim_us as f64 / 1000.0,
                    p.dim_px,
                    p.bg_us as f64 / 1000.0,
                    if p.bg_drawn { "重绘" } else { "否" },
                    p.pose_us as f64 / 1000.0,
                    p.pump_us as f64 / 1000.0,
                    s.anim_stats.recompose_calls.wrapping_sub(p.recomp_start),
                    s.hole,
                    s.hole_mode,
                    if s.stage == Stage::Awake { "Awake" } else { "Annotate" },
                );
                s.drag.last_frame_start = p.frame_start;
                s.drag.reset_pending();
            });
        }
        // D33 过渡动画逐拍取证（默认关）：只记真实帧；输出本拍耗时分解——
        // 帧总耗时/遮罩重建/距离场(EDT)重建/recompose/整帧合成次数/置脏次数/实际帧数。
        if anim_log_on() {
            let draw_us = PROF_DRAW_US
                .load(Ordering::Relaxed)
                .wrapping_sub(prof_draw0);
            let present_us = PROF_PRESENT_US
                .load(Ordering::Relaxed)
                .wrapping_sub(prof_present0);
            let dim_us = PROF_DIM_US
                .load(Ordering::Relaxed)
                .wrapping_sub(prof_dim0);
            STATE.with(|c| {
                let mut b = c.borrow_mut();
                let Some(s) = b.as_mut() else { return };
                // 只在动画进行中（含起步/收口那一拍）记；动画结束后的普通帧不记。
                if s.place_anim.is_none() && !anim_on && !anim_need_render {
                    return;
                }
                let Some(t0) = s.anim_t0 else { return };
                if anim_log_seq != s.anim_seq {
                    anim_log_seq = s.anim_seq;
                    anim_log_prev = s.anim_base_stats;
                }
                let d = s.anim_stats.delta(&anim_log_prev);
                anim_log_prev = s.anim_stats;
                let e_now = s.place_anim.as_ref().map(|a| a.last_e).unwrap_or(1.0);
                let rect = s.result.as_ref().map(|p| p.rect);
                crate::nlog!(
                    "[animlog] t=+{:.2}ms e={:.3} 帧={:.2}ms Draw={:.2}ms Present={:.2}ms dimCS={:.2}ms 等待={:.2}ms/{} 命令唤醒={}（帧序 {}） \
                     recompose 本拍={:.2}ms/整帧={} ｜区间 recompose {}次(整帧{}次 {:.2}ms) \
                     mask重建={}次({:.2}ms) sd/EDT重建={}次({:.2}ms) compose重建={}次 内容重建={}次 姿态更新={}次 置脏={}次 \
                     stage={} anno={} compose={} rect={:?}",
                    t0.elapsed().as_secs_f64() * 1000.0,
                    e_now,
                    frame_ms,
                    draw_us as f64 / 1000.0,
                    present_us as f64 / 1000.0,
                    dim_us as f64 / 1000.0,
                    s.anim_last_wait_us as f64 / 1000.0,
                    s.anim_last_wait_called,
                    woke_by_cmd,
                    s.ctx.presented.get(),
                    s.anim_last_recompose_us as f64 / 1000.0,
                    s.anim_last_recompose_full,
                    d.recompose_calls,
                    d.recompose_full,
                    d.recompose_us as f64 / 1000.0,
                    d.mask_rebuilds,
                    d.mask_us as f64 / 1000.0,
                    d.sd_builds,
                    d.sd_us as f64 / 1000.0,
                    d.compose_builds,
                    d.content_rebuilds,
                    d.pose_updates,
                    d.dirty_marks,
                    if s.stage == Stage::Awake { "Awake" } else { "Annotate" },
                    s.anno.is_some(),
                    s.compose.is_some(),
                    rect
                );
            });
        }
        // ---- 帧成本探针（仅 NLS_HDR_PROF=1；只测量真实帧，不额外渲染）----
        // 双屏"每帧 ~28ms"到底花在 着色(Draw) 还是 呈现(Present)，直接决定有没有
        // 便宜的解法。累计 60 帧打一行；不改变任何渲染语义。
        if std::env::var("NLS_HDR_PROF").is_ok() {
            use std::sync::atomic::AtomicU32;
            static ACC_N: AtomicU32 = AtomicU32::new(0);
            static ACC_WAIT_US: std::sync::atomic::AtomicI64 =
                std::sync::atomic::AtomicI64::new(0);
            static ACC_FRAME_US: std::sync::atomic::AtomicI64 =
                std::sync::atomic::AtomicI64::new(0);
            ACC_N.fetch_add(1, Ordering::Relaxed);
            ACC_FRAME_US.fetch_add(
                (frame_ms * 1000.0) as i64,
                Ordering::Relaxed,
            );
            let n = ACC_N.load(Ordering::Relaxed);
            if n >= 60 {
                let frames = PROF_FRAMES.load(Ordering::Relaxed).max(1) as f64;
                let draw_ms = PROF_DRAW_US.load(Ordering::Relaxed) as f64 / frames / 1000.0;
                let present_ms =
                    PROF_PRESENT_US.load(Ordering::Relaxed) as f64 / frames / 1000.0;
                let frame_avg = ACC_FRAME_US.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0;
                let (pw, ph) = STATE.with(|c| {
                    c.borrow()
                        .as_ref()
                        .map(|s| (s.ctx.w, s.ctx.h))
                        .unwrap_or((0, 0))
                });
                let dim_ms = PROF_DIM_US.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0;
                let dim_px = PROF_DIM_PX.load(Ordering::Relaxed) as f64 / n as f64 / 1e6;
                crate::nlog!(
                    "[prof] 帧成本（{}x{}，{} 帧）：整帧 {:.2}ms ／ dim CS {:.2}ms(avg {:.2}Mpix) ／ Draw {:.2}ms ／ Present {:.2}ms",
                    pw,
                    ph,
                    n,
                    frame_avg,
                    dim_ms,
                    dim_px,
                    draw_ms,
                    present_ms
                );
                ACC_N.store(0, Ordering::Relaxed);
                ACC_WAIT_US.store(0, Ordering::Relaxed);
                ACC_FRAME_US.store(0, Ordering::Relaxed);
                PROF_DRAW_US.store(0, Ordering::Relaxed);
                PROF_PRESENT_US.store(0, Ordering::Relaxed);
                PROF_FRAMES.store(0, Ordering::Relaxed);
                PROF_DIM_US.store(0, Ordering::Relaxed);
                PROF_DIM_PX.store(0, Ordering::Relaxed);
            }
        }
        if frame_ms > 33.0 {
            crate::nlog_debug!(
                "[hdr-layer] 渲染帧耗时 {frame_ms:.1}ms > 33ms 掉帧预算"
            );
        }
        if !ok {
            crashed = true; // 渲染循环崩溃（render_frame 失败，非正常 dismiss 退出）
            break;
        }
        // P1：本帧已处理 → 清脏。下一次渲染/ Present 必须由**新的**视觉变化触发
        // （否则就是"无变化也推帧"——dwm 持续合成的根因）。
        STATE.with(|c| {
            if let Some(s) = c.borrow_mut().as_mut() {
                s.dirty = false;
            }
        });
        // ③ 绿框过渡动画（决策A 延伸，2026-10-05 用户验收「任意形状绿框贴不上」）：
        // 每帧渲染后 emit **实际放置 rect**——前端绿框 DOM
        // 逐拍跟随真实渲染（前端 18ms invoke move 驱动）。
        // Bug A 根治（2026-10-17）：每帧渲染后读实际放置 rect——**变化即 emit**
        // （滚轮平移末条 move 的终位必被前端绿框接管），未变化时保留 8ms 心跳节流
        // （命令驱动平移每批 render 后 rect 变即发）。旧纯时间节流下，末条 move 若
        // render 距上次 emit <8ms 则 emit 被跳过，停顿后无后续命令（recv 超时 continue
        // 不渲染不 emit）→ 图片已在终位、绿框（hdrDoneGeom 由 emit 驱动）永久停旧
        // rect → 持久上下错位（普通滚轮=纯垂直平移）；「有概率」=末条命令与上次
        // emit 的时序差是否 <8ms（负载/抖动决定）。变化即发使终位恒被 emit 根治。
        let cur_rect = STATE.with(|c| {
            c.borrow()
                .as_ref()
                .and_then(|s| s.result.as_ref().map(|p| p.rect))
        });
        if let Some(r) = cur_rect {
            if last_emit_rect != Some(r) || last_rect_emit.elapsed().as_millis() >= 8 {
                last_emit_rect = Some(r);
                last_rect_emit = std::time::Instant::now();
                // result.rect 是**并集本地坐标**（handle_cmd 经 to_union 减原点存入）；
                // 前端监听按**屏幕物理坐标**反算 css 几何（(x - winOrigin)/scaleX，
                // winOrigin=并集原点）。上行 emit 契约须与下行命令（place/move 收屏幕
                // 物理坐标、线程内减原点）对称——emit 前加回并集原点还原屏幕物理坐标，
                // 否则前端双减 winOrigin：单屏原点=0 无害，多屏负原点（如 -2880）时绿框/
                // Canvas 交互层整体偏移一个原点量，与 hdr_layer 图片错位（画在错位的框
                // 上、标注却渲染落在图片上）。加回后前端算得 r.x/scaleX = 本地/缩放 =
                // 窗口 css 原点偏移，任意屏组合成立；单屏 union=0 逐字节不变（零回归）。
                // P1 车道（2026-12-05）：事件 `hdr-result-rect` → Channel（后→前高频
                // 有序流）：载荷由 (x,y,w,h) JSON 数组改为同序字段对象 x/y/w/h，
                // **坐标口径逐字节不变**——仍在此处加回 union 原点（x/y），w/h 直接取
                // r 的宽高（不参与原点平移）。未注册/通道失效 → 静默丢弃 + 一次性日志。
                if !crate::sync_streams::send_result_rect(crate::sync_streams::ResultRect {
                    x: r.x + union.x,
                    y: r.y + union.y,
                    w: r.width,
                    h: r.height,
                }) && RECT_SEND_WARNED.fetch_add(1, Ordering::SeqCst) == 0
                {
                    nlog!(
                        "[hdr-layer] rect 通道未注册，放置 rect 丢弃（x={} y={} w={} h={}；等待前端 overlay_register_streams）",
                        r.x + union.x,
                        r.y + union.y,
                        r.width,
                        r.height
                    );
                }
            }
        }
    }

    // 窗口/缓存清理统一由 RAII guard 执行（正常 dismiss 与崩溃退出同路径）：
    // 杜绝旧实现 build_context/render_frame 失败时 `?` 提前返回跳过 DestroyWindow
    // 的窗口泄漏（残留全屏窗口 = 黑屏/工具栏被盖根因之一）。显式 drop 确保清理
    // 先于 unavailable 上报（前端收到信号时窗口已不存在，无残留视觉）。
    // S3/D19：收口前清除前端命中态（曾发布过非 0 zone 才发一次 0），避免残留旧
    // 命中导致下次会话沿用过期光标。前端同时在 session-reset/隐藏事件里本地复位。
    let zone_clear = STATE.with(|c| {
        c.borrow_mut().as_mut().and_then(clear_selection_hint)
    });
    if zone_clear.is_some() {
        let _ = app.emit("selection-zone", 0u8);
    }
    // P1：会话呈现统计——"按需呈现"的客观口径（静止/空闲期帧数不增）。
    let presented = STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.ctx.presented.get())
            .unwrap_or(0)
    });
    nlog!(
        "[hdr-layer] 呈现统计：会话共 Present {presented} 帧（按需呈现·静止/空闲 0 帧；NLS_HDR_FRAMELOG=1 可逐帧取证）"
    );
    // S3：悬停提示取证——采样次数 vs zone/光标变化次数 vs 实际事件数；静止期不
    // 推帧由上面的呈现统计佐证（同一静止期 Present 不增）。
    let (hint_samples, hint_changes, zone_events) = STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| (s.hint_samples, s.hint_changes, s.zone_events))
            .unwrap_or((0, 0, 0))
    });
    nlog!(
        "[hdr-layer] S3 悬停提示统计：采样 {hint_samples} 次，zone/光标变化 {hint_changes} 次，zone 事件 {zone_events} 次（仅变化发送/置脏；静止 0 Present）"
    );
    drop(cleanup);

    // ★ 崩溃握手：渲染循环非正常退出（render_frame 失败）——如实上报 unavailable。
    // 前端不降级 SDR（HDR 环境绝不妥协），据 reason 提示重试（再按热键 = 新会话
    // 重新 present 重建）。正常 dismiss 退出 crashed=false 不上报（会话正常收口，
    // 前端已随 dismiss/session-reset 复位 hdrLayerReady）。
    if crashed {
        crate::nlog_event!(Error, "hdr-layer", "hdr.layer.render.failed", "渲染循环崩溃（render_frame 失败），上报 unavailable");
        crate::startup::readiness::set_hdr(false);
        let _ = app.emit("hdr-layer-unavailable", "render-loop-crashed".to_string());
    }
    Ok(())
}

/// 2.2(e)：compose 全量重跑（Cmd::Anno 标注变化 / Cmd::SetSdrPreview base 源切换
/// 共用）。管线成品图尺寸惰性建/尺寸变重建（失败 → compose=None → 旧 v1 t5/t6
/// 兜底）；**base 每帧无条件重拷**（2026-10-19 残影根治：compose 是全量重绘管线，
/// ping 必须从 base 重置后重画全部 els——旧 compose_dirty 门控让 ping 保留上一帧
/// 合成结果（含旧位置元素），新元素 Over 叠上 = 旧帧元素残留）；随后切片循环
/// （严格 Z-order）+ UI 覆盖 Pass（末步置顶）。失败 → compose=None + 兜底重画 t5。
fn recompose(s: &mut LayerState) {
    // D34 P-4：合成器时间线运行期间不切换内容——仅登记待重算，收口后一次执行
    // （动画窗口内 recompose=0；D3 域/重映射等命令仍按现有路径暂存/登记，不抢跑）。
    if s
        .place_anim
        .as_ref()
        .map(|a| a.compositor && a.started)
        .unwrap_or(false)
    {
        s.result_dirty = true;
        s.recompose_pending = true;
        return;
    }
    // D33 取证：调用次数/整帧次数/耗时；无 anno 早退的调用也计数（cheap）。
    let t0 = std::time::Instant::now();
    let full = recompose_inner(s);
    let us = t0.elapsed().as_micros() as u64;
    s.anim_stats.recompose_calls = s.anim_stats.recompose_calls.wrapping_add(1);
    if full {
        s.anim_stats.recompose_full = s.anim_stats.recompose_full.wrapping_add(1);
        // D34 P-5：实际重算内容（compose/标注靶）才计内容重建。
        s.anim_stats.content_rebuilds = s.anim_stats.content_rebuilds.wrapping_add(1);
    }
    s.anim_stats.recompose_us = s.anim_stats.recompose_us.wrapping_add(us);
    if crate::d48_log_on() {
        crate::nlog!(
            "[d48][recompose] full={full} {:.2}ms composable={} result={}x{}",
            us as f64 / 1000.0,
            s.compose.is_some(),
            s.result.as_ref().map(|p| p.w).unwrap_or(0),
            s.result.as_ref().map(|p| p.h).unwrap_or(0),
        );
    }
}

/// recompose 实体：返回 true = 真跑了整帧合成（base 重拷/mix + compose）；
/// false = 门控早退（无 anno/无成品图，零 GPU 工作）。
fn recompose_inner(s: &mut LayerState) -> bool {
    // D34 P-3：结果层内容/参数（Tex_Final 或旧 v1 源 + 当前 rect/圆角/域/增益）
    // 需要重绘结果 surface（分层 WinRT 通路消费；回退整帧路径无视该标记）。
    s.result_dirty = true;
    // 门控关 / 无标注靶（无成品图）→ 无需 compose（t5 不绑·零回归）
    if s.anno.is_none() {
        return false;
    }
    // 管线尺寸 = 成品图纹理尺寸（anno 靶同尺寸同重建条件；无成品图防御早退）
    let (rw, rh) = match s.result.as_ref() {
        Some(p) if p.w > 0 && p.h > 0 => (p.w as u32, p.h as u32),
        _ => return false,
    };
    let compose_rebuild = match s.compose.as_ref() {
        Some(cp) => cp.size() != (rw, rh),
        None => true,
    };
    if compose_rebuild {
        s.anim_stats.compose_builds = s.anim_stats.compose_builds.wrapping_add(1);
        let built = unsafe { ComposePipeline::new(&s.ctx.device, &s.ctx.ctx, rw, rh) };
        match built {
            Ok(cp) => {
                nlog!(
                    "[hdr-layer] ★ compose 管线建成 {}x{}（Tex_Final 替代 t5/t6·2.2e）",
                    rw,
                    rh
                );
                s.compose = Some(cp);
            }
            Err(e) => {
                crate::nlog_event!(Error, "hdr-layer", "hdr.layer.compose.failed", "compose 管线构建失败（回退旧 v1 t5/t6 路径）：{e:?}");
                s.compose = None;
            }
        }
    }
    // 单域/区域锚定都要用显示屏模式（闭包内只有 &mut s.compose 可用，先取出）
    let (disp_hdr, disp_white) = display_mode_of(s);
    if let (Some(cp), Some(a)) = (&mut s.compose, &s.anno) {
        // 标注锚定（A′ 逐区域·2026-10-28 推翻旧「整帧恒用单一 anchor」）：anchor 必须
        // 在 base 落定**之后**设——底图经 Mix 已逐区域双域（SDR
        // 屏区采 result_sdr 归一 0~1、其余采 raw scRGB），旧实现整帧单标量（只看
        // sdr_preview 开关）必与其中一域错位：混合拓扑 + HDR 预览时 SDR 屏区标注
        // 过曝（white_scale 用在 0~1 域底图上），纯 SDR 屏 + HDR 显示器时（Mix 把
        // 全帧判进 SDR 区）标注整体过曝——即用户所报「hdr/sdr 预览切换或直接在 SDR
        // 模式下画时标记色彩映射有问题」根因。mix 成功 → 逐区域双 anchor（判据与
        // mix_pass 传值同源）；mix 失败回退 raw 拷贝 → 整帧 HDR 域单 anchor。
        let mut anchor_regions: Option<([[f32; 4]; SDR_RECT_MAX], [f32; 4])> = None;
        // base 每帧无条件重拷（残影根治·见函数 doc）。A′ 口径（2026-10-28 修订）：
        // SDR 预览（Bug B）→ 全图 result_sdr（tonemap·缺省回退 raw）；HDR 预览 +
        // 映射纹理在位 → Mix 域选择：SDR 屏区域取 result_sdr（与导出同源·Shader
        // 零曲线数学）、其余 raw——根治「SDR 屏上 HDR 预览不变灰」（旧 compose 分支
        // min 硬钳死白）；纯 HDR 拓扑无 result_sdr → 恒 raw 零回归。
        match (s.result.as_ref(), s.result_sdr.as_ref()) {
            (Some(raw), Some(mapped)) if !s.sdr_preview => {
                // result_offset = [x, y, sx, sy]：x,y = 放置 rect 原点（并集本地）；
                // sx,sy = rect 尺寸 / 纹理尺寸（滚轮缩放/收缩动画期 rect≠纹理）——
                // Mix 把成品图纹理像素 p 经 g = origin + p × scale 映射回并集坐标判屏。
                // 纹理尺寸为 0 防御回退 1.0（异常时序，避免 gx 恒定域判定失效）。
                let scale_x = if rw > 0 { raw.rect.width as f32 / rw as f32 } else { 1.0 };
                let scale_y = if rh > 0 { raw.rect.height as f32 / rh as f32 } else { 1.0 };
                let result_offset = [raw.rect.x as f32, raw.rect.y as f32, scale_x, scale_y];
                crate::nlog_debug!(
                    "[hdr-layer] Mix 域选择：off=({:.0},{:.0}) scale=({:.3},{:.3}) 纹理={}x{} rect={:.0}x{:.0} sdr_rects[0]=[{:.0},{:.0},{:.0},{:.0}]",
                    result_offset[0],
                    result_offset[1],
                    scale_x,
                    scale_y,
                    rw,
                    rh,
                    raw.rect.width,
                    raw.rect.height,
                    s.ctx.sdr_rects[0][0],
                    s.ctx.sdr_rects[0][1],
                    s.ctx.sdr_rects[0][2],
                    s.ctx.sdr_rects[0][3]
                );
                unsafe {
                    match cp.mix_pass(&raw.srv, &mapped.srv, &s.ctx.sdr_rects, result_offset) {
                        Ok(()) => {
                            // 逐区域 anchor 记账：rects/offset 与本行 mix_pass 传值**同源**
                            // （同一对值），保证标注域边界与底图域边界逐像素对齐。
                            anchor_regions = Some((s.ctx.sdr_rects, result_offset));
                        }
                        Err(e) => {
                            crate::nlog_err!("[hdr-layer] ⚠ Mix base 失败（回退 raw 拷贝）：{e:?}");
                            let dst: ID3D11Resource = cp.ping_tex().clone().cast().unwrap();
                            let src: ID3D11Resource = raw.tex.clone().cast().unwrap();
                            s.ctx.ctx.CopyResource(&dst, &src);
                        }
                    }
                }
            }
            _ => {
                let base_tex = if s.sdr_preview && s.result_sdr.is_some() {
                    s.result_sdr.as_ref().map(|p| p.tex.clone())
                } else {
                    s.result.as_ref().map(|p| p.tex.clone())
                };
                match base_tex {
                    Some(bt) => unsafe {
                        let dst: ID3D11Resource = cp.ping_tex().clone().cast().unwrap();
                        let src: ID3D11Resource = bt.cast().unwrap();
                        s.ctx.ctx.CopyResource(&dst, &src);
                    },
                    // 防御：无 base 纹理（异常时序）→ 清透明·杜绝陈旧内容残留
                    None => unsafe { cp.clear_ping([0.0, 0.0, 0.0, 0.0]) },
                }
            }
        }
        // 标注锚定下发（base 已落定·见函数开头根因注）：两域值由单一真源
        // `core::save::anno_anchor` 算（infallible）。mix 成功 → 逐区域（HDR 区
        // white_scale / SDR 区 1.0）；其余场景（SDR 预览整片 mapped、无映射纹理恒
        // raw）→ 整帧单域，域判定与 base 选择同条件防错配。
        match anchor_regions {
            Some((rects, off)) => {

                cp.set_anno_anchor_regions(
                    crate::core::save::anno_anchor(false, disp_white),
                    crate::core::save::anno_anchor(true, disp_white),
                    &rects,
                    off,
                );
                // D37-b/D37-c：逐区域拓扑的光晕域由 compose 按同帧 sdr_rects/result_offset
                // 逐像素判定（SDR 区映射后本体色 / HDR 区旧墨色）；单域标志不适用。
                cp.set_halo_sdr_domain(false);
            }
            None => {
                // 标注域必须与底图实际域同判定（与 base 选择同条件）：
                //   · SDR 预览且 result_sdr 在位 → base 是归一 SDR 映射纹理（0~1），
                //     即使显示侧是 HDR 屏，标注基准也归一到 SDR（anchor=1·cap=true），
                //     再由显示 PS 统一 ×gain 上屏（D37-c 修正：此前只看 !disp_hdr，
                //     SDR 预览在 HDR 屏上标注复用 anchor=white_scale，非饱和色被
                //     双倍/封顶放大 → 预览与保存/映射后观感不一致）；
                //   · 显示侧 SDR 屏 → SDR 域；其余（HDR 预览/raw 底图）→ HDR/raw 域
                //     （anchor=white_scale·不封顶，保持 HDR 标注能力）。
                let is_sdr_domain =
                    anno_is_sdr_domain(disp_hdr, s.sdr_preview, s.result_sdr.is_some());
                cp.set_anno_anchor(
                    crate::core::save::anno_anchor(is_sdr_domain, disp_white),
                    // 越界等比封顶与域同判定：归一 SDR 域 true / HDR.raw false
                    is_sdr_domain,
                );
                // D37-c：光晕墨色与标注同域——SDR 归一域取映射后本体色，HDR/raw
                // 域保持旧墨色（光晕层由显示 PS 在映射后叠加）。
                cp.set_halo_sdr_domain(is_sdr_domain);
            }
        }
        // 切片循环 + UI 覆盖（base 已就位；失败 → compose=None → 旧 v1 兜底）
        let r = unsafe {
            compose(
                cp,
                a,
                &s.anno_els,
                s.anno_sel,
                s.anno_hover,
                s.anno_disp_scale,
                s.anno_caret.clone(),
                s.anno_eraser.clone(),
            )
        };
        if let Err(e) = r {
            crate::nlog_err!("[hdr-layer] ⚠ compose 失败（回退旧 v1 t5/t6 路径·无标注或退化）：{e:?}");
            s.compose = None;
            // 兜底重画 t5（含光晕垫底·旧 v1 显示语义完整——compose 内
            // render_els 用 None,None，半成品靶无光晕）。
            if let Some(a) = s.anno.as_ref() {
                if let Err(e2) = unsafe { a.render_els(&s.anno_els, s.anno_sel, s.anno_hover) } {
                    crate::nlog_err!("[hdr-layer] ⚠ 兜底标注靶重绘失败：{e2:?}");
                }
            }
        }
    } else if let Some(a) = s.anno.as_ref() {
        // compose 未就位兜底：旧 v1 render_els（t5 本体 + 光晕垫底）。
        // text(2.3)/mosaic(2.2-e) 后续阶段接入；借用安全：anno 与 anno_els
        // 是 LayerState 两个不同字段，均不可变借，无冲突。
        if let Err(e) = unsafe { a.render_els(&s.anno_els, s.anno_sel, s.anno_hover) } {
            crate::nlog_err!("[hdr-layer] ⚠ 标注靶渲染失败（t5 保持上一帧）：{e:?}");
        }
    }
    // S1：不再重烘成品图 surface——compose ping（Tex_Final）由 PSMain 统一采样，
    // 标注/合成内容变化直接反映到唯一合成路径。
    true
}

/// D37-c：标注基准域（也是光晕墨色域）判定 —— 与 recompose 的 base 选择同条件：
/// 底图若为 SDR 归一映射（SDR 预览且 result_sdr 在位）或显示侧是 SDR 屏 → SDR 域
/// （anchor=1·cap=true）；否则 HDR/raw 域（anchor=white_scale·不封顶）。
fn anno_is_sdr_domain(disp_hdr: bool, sdr_preview: bool, has_mapped_sdr: bool) -> bool {
    (sdr_preview && has_mapped_sdr) || !disp_hdr
}

/// 成品图**显示屏**的显示模式与 SDR 白点：标注能力按显示模式判定
/// （HDR 模式 → 支持 HDR 标注，与内容本身是否 SDR 无关；只有显示侧在 SDR
/// 模式时才不支持）。屏幕热插拔/换位时逐次解析，不缓存假设。
fn display_mode_of(s: &LayerState) -> (bool, f32) {
    let Some(p) = s.result.as_ref() else {
        return (false, s.anno_sdr_white);
    };
    let (uo_x, uo_y) = s.ctx.union_origin;
    let cx = p.rect.x + p.rect.width / 2 + uo_x;
    let cy = p.rect.y + p.rect.height / 2 + uo_y;
    for m in crate::core::sys::monitors::enumerate() {
        let r = m.rect;
        if cx >= r.x && cx < r.x + r.width && cy >= r.y && cy < r.y + r.height {
            return (m.hdr.is_hdr, m.hdr.sdr_white_nits);
        }
    }
    (false, s.anno_sdr_white)
}

/// 屏能力快照（`display_gain` 的入参来源）：`(x, y, w, h, is_hdr, sdr_white_nits)`，
/// 屏幕**物理坐标**。
type ScreenSnap = (i32, i32, i32, i32, bool, f32);

/// **纯函数**：把「放置 rect（物理坐标）+ 屏快照」翻译成
/// `core::display::display_gain` 的 `(has_mapped, monitor_gain_sdr_white)` 两个入参。
///
/// - `has_mapped` = rect 与任一 **HDR 屏**相交（映射目标屏；SDR 屏区域不需白点倍率，
///   白点回落基准 80 → `sdr_gain` = 1.0）；
/// - `white` = 相交 HDR 屏白点的**最大值**（跨屏取最亮屏口径，与旧域判逐值等价）。
///
/// 显示层唯一呈现路径（PSMain 合成）经本函数构造入参——参数口径只有这一份，
/// 策略也只有 `display_gain` 一份。
fn display_gain_inputs(
    screens: &[ScreenSnap],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> (bool, f32) {
    let mut white = crate::core::display::SDR_WHITE_BASE;
    let mut has_mapped = false;
    for &(sx, sy, sw, sh, is_hdr, white_nits) in screens {
        if x < sx + sw && x + w > sx && y < sy + sh && y + h > sy && is_hdr {
            has_mapped = true;
            white = white.max(white_nits);
        }
    }
    (has_mapped, white)
}

/// 当前会话的屏快照（物理坐标；会话期拓扑不变，取值点与决策层同源）。
fn screen_snap() -> Vec<ScreenSnap> {
    crate::core::sys::monitors::enumerate()
        .iter()
        .map(|m| {
            let r = m.rect;
            (r.x, r.y, r.width, r.height, m.hdr.is_hdr, m.hdr.sdr_white_nits)
        })
        .collect()
}

/// 成品图放置 rect（**并集本地坐标**）→ `display_gain` 入参：先加回并集原点还原
/// 物理坐标（屏/白点判定按物理坐标；漏这一步在负原点拓扑下会误判"无 HDR 屏" →
/// 增益 1.0 → HDR 屏上 SDR 预览暗到看不清）。
fn display_gain_inputs_of_rect(s: &LayerState, rect: Rect) -> (bool, f32) {
    let (x, y) = (
        rect.x + s.ctx.union_origin.0,
        rect.y + s.ctx.union_origin.1,
    );
    display_gain_inputs(&screen_snap(), x, y, rect.width, rect.height)
}

/// D27：边框是软件 UI 色，必须与同屏 WebView SDR UI 同一亮度基准：WebView SDR
/// 面板由 DWM 按该屏 SDR 白合成（本机实测 240nit），而 FP16 scRGB 的 1.0 只等于
/// 80nit。与取色胶囊/标注锚定同一规则（white/80，无相交 HDR 屏 → 1.0）。
/// 取边框 rect 相交 HDR 屏白点最大值（与 `display_gain_inputs` 同口径）。
fn border_ui_anchor(s: &LayerState, rect: Rect) -> f32 {
    let (_, white) = display_gain_inputs_of_rect(s, rect);
    crate::core::display::sdr_gain(white)
}

/// SDR 域统计（settle 对账日志用：成品图是否跨 SDR/HDR 屏域）。
fn sdr_domain(rect: Rect, sdr_rects: &[[f32; 4]; SDR_RECT_MAX]) -> (u32, bool) {
    let (rx0, ry0) = (rect.x as f32, rect.y as f32);
    let (rx1, ry1) = (rx0 + rect.width as f32, ry0 + rect.height as f32);
    let total = (rect.width.max(0) as i64) * (rect.height.max(0) as i64);
    let mut mask = 0u32;
    let mut sdr_area = 0i64;
    for (i, r) in sdr_rects.iter().enumerate() {
        if r[2] <= r[0] || r[3] <= r[1] {
            continue;
        }
        let x0 = rx0.max(r[0]);
        let y0 = ry0.max(r[1]);
        let x1 = rx1.min(r[2]);
        let y1 = ry1.min(r[3]);
        if x1 > x0 && y1 > y0 {
            mask |= 1 << i;
            sdr_area += ((x1 - x0) as i64) * ((y1 - y0) as i64);
        }
    }
    (mask, sdr_area > 0 && sdr_area < total)
}

// ====================== D10：完成态过渡动画（动画归后端） ======================
//
// 现象（D10）：过渡动画原来由前端 CSS/WAAPI 驱动——`resultStyle` 的 placing 分支
// 把 `<img>` 拉伸到选区 `sel.w/sel.h`，与完成态后端几何不同源 → 任意宽高比下动画
// 期间被拉伸；WebView 合成也与 D3D 层不同相。
//
// 现在：几何（平移 + 等比缩放）由 **WinRT Composition 姿态时间线**驱动（D34 P-4：
// `CreateCubicBezierEasingFunction` 直接消费同一条 cubic-bezier），WebView 只发一条指令；
// 回退逐拍路径（ForHwnd IGNORE / `NLS_HDR_SPLIT_OFF=1` / 运行期降级）用下方
// `cubic_bezier_ease` 对同一曲线离散求值，逐拍写 `result.rect`。

/// 一次过渡动画的驱动状态（合成器演几何；本线程只按同一曲线推模糊/圆角/对账 rect）。
struct PlaceAnim {
    /// D34 P-4：true = 合成器时间线通路（内容只算一次、动画只改 Pose、期间 0 Present）；
    /// false = 旧逐拍通路（ForHwnd IGNORE / split 关闭 / 运行期降级）。
    compositor: bool,
    /// 合成器时间线是否已提交（内容就绪后才置 true；旧逐拍通路恒 false）。
    started: bool,
    /// 起点（并集坐标）= 选区原位
    from: Rect,
    /// 终点（并集坐标）= 已完成放置矩形（与 place 同源）
    to: Rect,
    /// 起点圆角 px；逐拍按宽度比缩到终点
    radius0: f32,
    /// cubic-bezier 四点 x1,y1,x2,y2
    bezier: [f32; 4],
    /// 总时长（ms）
    dur_ms: u32,
    /// 起始时刻：进度 = 经过时间 / 总时长（与合成器动画同一时间基准起点）
    t0: std::time::Instant,
    /// 已推送的最新进度（避免同进度重复渲染）
    last_e: f32,
    /// 收口回调（命令层阻塞等它；true = 动画演完并按终态提交）
    done: Option<std::sync::mpsc::Sender<bool>>,
}

/// 三次贝塞尔缓动（CSS `cubic-bezier(x1,y1,x2,y2)`）在横坐标 `x∈[0,1]` 处的值。
/// 参数曲线 x(u) 在 x1,x2∈[0,1] 时单调 → 二分反解 u 后取 y(u)。
fn cubic_bezier_ease(b: [f32; 4], x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    // 端点精确：t=0/1 返回 0/1（不再受二分近似误差影响，保证淡出终态严格为 0）。
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let (x1, y1, x2, y2) = (b[0], b[1], b[2], b[3]);
    let cx = |u: f32| -> f32 {
        let v = 1.0 - u;
        3.0 * v * v * u * x1 + 3.0 * v * u * u * x2 + u * u * u
    };
    let cy = |u: f32| -> f32 {
        let v = 1.0 - u;
        3.0 * v * v * u * y1 + 3.0 * v * u * u * y2 + u * u * u
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..40 {
        let mid = 0.5 * (lo + hi);
        if cx(mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    cy(0.5 * (lo + hi))
}

/// 矩形按缓动进度插值（宽高 ≥1，取整——与 place/move 的整数物理坐标口径一致）。
fn lerp_rect(from: Rect, to: Rect, e: f32) -> Rect {
    let l = |a: i32, b: i32| -> i32 { (a as f32 + (b - a) as f32 * e).round() as i32 };
    Rect {
        x: l(from.x, to.x),
        y: l(from.y, to.y),
        width: l(from.width, to.width).max(1),
        height: l(from.height, to.height).max(1),
    }
}

/// 圆角随宽度比缩放（与原前端 `hdrRadius(rw / r.w)` 同式）：0 = 椭圆/自由形
/// （形状透明已烘焙在纹理 alpha），保持 0。
fn lerp_radius(radius0: f32, from_w: i32, cur_w: i32) -> f32 {
    if radius0 <= 0.5 {
        return 0.0;
    }
    let ratio = cur_w as f32 / from_w.max(1) as f32;
    (radius0 * ratio).round().max(1.0)
}

/// 过渡动画单拍几何（纯函数·供回退逐拍 `drive_place_anim` 与单测）：进度 p（时间归一）
/// → 缓动 e、插值 rect/圆角、是否到终态。D34 P-4 起正常路径由合成器时间线推进
/// （端点由 `place_pose_timeline` 从本函数 p=0/1 取得）；本函数保留给回退逐拍路径，
/// 保证两条路径的起终点/曲线同源。
fn place_anim_step(
    from: Rect,
    to: Rect,
    radius0: f32,
    p: f32,
    bezier: [f32; 4],
) -> (Rect, f32, f32, bool) {
    let p = p.clamp(0.0, 1.0);
    let e = cubic_bezier_ease(bezier, p);
    let rect = lerp_rect(from, to, e);
    let radius = lerp_radius(radius0, from.width, rect.width);
    (rect, radius, e, p >= 1.0)
}

/// D34 P-4：合成器时间线的纯几何计划（与 `place_anim_step` 同源同终态）：
/// 结果层 Offset/Scale 起点→终点、blur Opacity 0→1、边框起点/终态圆角。
/// 动画对象只接收这些端点值；终态与逐拍 `place_anim_step(p=1)` 一致。
#[derive(Debug, Clone, Copy, PartialEq)]
struct PlacePoseTimeline {
    start_rect: Rect,
    final_rect: Rect,
    start_radius: f32,
    final_radius: f32,
    start_scale: (f32, f32),
    final_scale: (f32, f32),
    start_opacity: f32,
    final_opacity: f32,
}

fn place_pose_timeline(
    from: Rect,
    to: Rect,
    radius0: f32,
    bezier: [f32; 4],
) -> PlacePoseTimeline {
    let (start_rect, start_radius, _, _) = place_anim_step(from, to, radius0, 0.0, bezier);
    let (final_rect, final_radius, _, _) = place_anim_step(from, to, radius0, 1.0, bezier);
    let start_scale = (
        start_rect.width as f32 / final_rect.width.max(1) as f32,
        start_rect.height as f32 / final_rect.height.max(1) as f32,
    );
    PlacePoseTimeline {
        start_rect,
        final_rect,
        start_radius,
        final_radius,
        start_scale,
        final_scale: (1.0, 1.0),
        start_opacity: 0.0,
        final_opacity: 1.0,
    }
}

/// D51：矩形缩放过渡才启用廉价边框层（起点/终态尺寸不同）；1:1 平移（窗口/普通
/// 区域）保持既有 ShapeVisual 路径（几何端点相同、本来无尺寸变化→无停顿、零回归）。
fn place_uses_cheap_border(from: Rect, to: Rect) -> bool {
    let sx = from.width as f32 / to.width.max(1) as f32;
    let sy = from.height as f32 / to.height.max(1) as f32;
    (sx - 1.0).abs() > 1e-4 || (sy - 1.0).abs() > 1e-4
}

/// D51：廉价边框在进度 e 的部件位姿。圆角半径固定 = 终态圆角 R（D43 来源的最终
/// 物理半径），只有位置/尺寸随 e 线性变化（与 rect 插值同曲线）：
///   - 4 条边（上/下/左/右）：固定厚度 3px；水平边只沿 x、垂直边只沿 y 伸缩；
///   - 4 个角（左上/右上/右下/左下）：本地 box [0,R+3]² 的固定半径圆角原点。
///
/// 返回 (edges: [x,y,w,h;4], corners: [x,y;4])。
fn cheap_border_parts_at(
    from: Rect,
    to: Rect,
    radius: f32,
    e: f32,
) -> ([[f32; 4]; 4], [[f32; 2]; 4]) {
    let e = e.clamp(0.0, 1.0);
    let x = from.x as f32 + (to.x - from.x) as f32 * e;
    let y = from.y as f32 + (to.y - from.y) as f32 * e;
    let w = from.width as f32 + (to.width - from.width) as f32 * e;
    let h = from.height as f32 + (to.height - from.height) as f32 * e;
    let r = radius.max(0.0);
    let lh = (w - 2.0 * r).max(0.0);
    let lv = (h - 2.0 * r).max(0.0);
    let edges = [
        [x + r, y - 3.0, lh, 3.0],
        [x + r, y + h, lh, 3.0],
        [x - 3.0, y + r, 3.0, lv],
        [x + w, y + r, 3.0, lv],
    ];
    let corners = [
        [x - 3.0, y - 3.0],
        [x + w - r, y - 3.0],
        [x + w - r, y + h - r],
        [x - 3.0, y + h - r],
    ];
    (edges, corners)
}

/// D51：四分之一圆环（外半径 R+3、内半径 R、本地 box [0,R+3]²）多边形点列，
/// 角序 0=左上/1=右上/2=右下/3=左下；填充色刷与现边框同源（无描边、无几何动画）。
fn quarter_ring_points(corner: usize, radius: f32, seg: usize) -> Vec<[f32; 2]> {
    let r = radius.max(0.0);
    let s = r + 3.0;
    let (cx, cy, a0, a1) = match corner {
        0 => (s, s, 180.0_f32, 270.0_f32),
        1 => (0.0, s, 270.0, 360.0),
        2 => (0.0, 0.0, 0.0, 90.0),
        _ => (s, 0.0, 90.0, 180.0),
    };
    let seg = seg.max(4);
    let mut pts: Vec<[f32; 2]> = Vec::with_capacity(2 * (seg + 1));
    for i in 0..=seg {
        let a = (a0 + (a1 - a0) * i as f32 / seg as f32).to_radians();
        pts.push([cx + s * a.cos(), cy + s * a.sin()]);
    }
    for i in (0..=seg).rev() {
        let a = (a0 + (a1 - a0) * i as f32 / seg as f32).to_radians();
        pts.push([cx + r * a.cos(), cy + r * a.sin()]);
    }
    pts
}

/// D53：椭圆廉价边框段数。弦近似矢高 ≈ R·(1−cos(π/N))；顶点按 1/cos(π/N)
/// 外推使误差减半（2880×1800 椭圆 R≈1441 时中线偏差 ≤0.22px，4K 仍 <0.3px）。
const CHEAP_ELLIPSE_SEGS: usize = 128;

/// D53：廉价边框的一段（固定厚度 3px 的精灵段）。起点/终点中线位置由 off0/off1
/// 表示（已扣除厚度半宽的局部原点），长度 len0/len1；方向角在过渡两端一致
/// （缩放过渡保持选区宽高比 → 均匀缩放不改变各段方向）。两条曲线同缓动 →
/// 中途位置 = 端点线性插值，与几何真值一致。
#[derive(Debug, Clone, Copy, PartialEq)]
struct CheapSegAnim {
    /// 精灵本地原点（中线起点沿法线偏移 -1.5px）：Offset 起点/终点。
    off0: [f32; 2],
    off1: [f32; 2],
    len0: f32,
    len1: f32,
    /// 静态旋转角（度）。
    angle_deg: f32,
}

/// D53：缩放过渡的廉价边框方案（纯几何，起步位姿与动画同一份计划）。
enum CheapFrame {
    /// D51 矩形：4 边 + 4 固定半径弧角（现有实现）。
    Rect,
    /// D53 椭圆/自由形：精灵段 + 自由形圆角连接点（椭圆无连接点）。
    Ring {
        shape: u8,
        segs: Vec<CheapSegAnim>,
        dots0: Vec<[f32; 2]>,
        dots1: Vec<[f32; 2]>,
    },
}

/// D53：由渲染矩形与进度无关的端点矩形生成环顶点列（屏幕物理 px）。
/// 椭圆：中心/半径口径与 `apply_border_geometry` 的椭圆一致（半径 +1.5 外扩），
/// 顶点按 1/cos(π/N) 外推以抵消弦矢高；自由形：与现边框同一 `free_border_points`。
fn cheap_ring_points(
    shape: u8,
    rect: Rect,
    free_uv: Option<&[[f32; 2]]>,
    segs: usize,
) -> Option<Vec<[f32; 2]>> {
    match shape {
        1 => {
            let n = segs.max(8);
            let cx = rect.x as f32 + rect.width as f32 * 0.5;
            let cy = rect.y as f32 + rect.height as f32 * 0.5;
            let k = 1.0 / (std::f32::consts::PI / n as f32).cos();
            let rx = (rect.width as f32 * 0.5 + 1.5) * k;
            let ry = (rect.height as f32 * 0.5 + 1.5) * k;
            let mut pts = Vec::with_capacity(n);
            for i in 0..n {
                let a = 2.0 * std::f32::consts::PI * i as f32 / n as f32;
                pts.push([cx + rx * a.cos(), cy + ry * a.sin()]);
            }
            Some(pts)
        }
        2 => {
            let uv = free_uv?;
            let pts = free_border_points(uv, rect).ok()?;
            (pts.len() >= 3).then_some(pts)
        }
        _ => None,
    }
}

/// D53：由环顶点列（from/to 同拓扑）生成精灵段计划与顶点连接点。
/// 段方向取终态（缩放保持宽高比 → 两端方向一致）；`n = (-sinθ, cosθ)` 为本地
/// +y（厚度）轴在屏幕的方向，Offset = 中线起点 − 1.5·n 使 3px 厚精灵以中线居中。
fn cheap_ring_plan(
    shape: u8,
    from: Rect,
    to: Rect,
    free_uv: Option<&[[f32; 2]]>,
) -> Option<CheapFrame> {
    let segs_n = if shape == 1 {
        CHEAP_ELLIPSE_SEGS
    } else if shape == 2 {
        free_uv?.len().min(512)
    } else {
        return None;
    };
    let r0 = cheap_ring_points(shape, from, free_uv, segs_n)?;
    let r1 = cheap_ring_points(shape, to, free_uv, segs_n)?;
    if r0.len() != r1.len() || r0.len() < 3 {
        return None;
    }
    let n = r0.len();
    let mut segs = Vec::with_capacity(n);
    for i in 0..n {
        let a0 = r0[i];
        let b0 = r0[(i + 1) % n];
        let a1 = r1[i];
        let b1 = r1[(i + 1) % n];
        let (dx1, dy1) = (b1[0] - a1[0], b1[1] - a1[1]);
        let l1 = (dx1 * dx1 + dy1 * dy1).sqrt();
        let (dx0, dy0) = (b0[0] - a0[0], b0[1] - a0[1]);
        let l0 = (dx0 * dx0 + dy0 * dy0).sqrt();
        if l0 < 1e-3 || l1 < 1e-3 {
            return None;
        }
        let angle = dy1.atan2(dx1);
        let (nx, ny) = (-angle.sin(), angle.cos());
        segs.push(CheapSegAnim {
            off0: [a0[0] - 1.5 * nx, a0[1] - 1.5 * ny],
            off1: [a1[0] - 1.5 * nx, a1[1] - 1.5 * ny],
            len0: l0,
            len1: l1,
            angle_deg: angle.to_degrees(),
        });
        // 椭圆极小转角（2π/128）无需连接点；自由形顶点用 1.5 半径实心圆做圆角连接。
    }
    let dots0 = if shape == 2 { r0 } else { Vec::new() };
    let dots1 = if shape == 2 { r1 } else { Vec::new() };
    Some(CheapFrame::Ring {
        shape,
        segs,
        dots0,
        dots1,
    })
}

/// D53：统一计划入口——只有缩放过渡（尺寸变化）才走廉价层；矩形/椭圆/自由形
/// 各自给出变换-only 表达；几何不可用（自由形点列缺失/退化）返回 None → 调用方
/// 回退现有 ShapeVisual 路径（不隐藏边框、不丢信息）。
fn cheap_frame_plan(
    shape: u8,
    from: Rect,
    to: Rect,
    free_uv: Option<&[[f32; 2]]>,
) -> Option<CheapFrame> {
    if !place_uses_cheap_border(from, to) {
        return None;
    }
    match shape {
        0 => Some(CheapFrame::Rect),
        1 | 2 => cheap_ring_plan(shape, from, to, free_uv),
        _ => None,
    }
}

/// 取色胶囊内容几何常量（D34 P-2）：内边距（px）容纳 12px 柔和阴影 + 1px 圆角底；
/// 胶囊物理 w×h + CAP_PAD×2 = 小 FP16 scRGB composition swapchain（= PS_PICK_CAP
/// 的 FullWH），SpriteVisual.Offset = (胶囊左上 - CAP_PAD) 让 pad 居中；前端 CSS
/// 基准（高 30、芯片 18×18 圆角 4、左边距 9、胶囊圆角 8）按 h/30 等比缩放；
/// PS_PICK_CAP 着色器与其 Cb 字段（hole.x=8*scale / param=[CAP_PAD,anchor] /
/// result_rect=芯片矩形 / border=[0,0,1,0.22] / anno=芯片 raw 色）与 P-1 前逐字段一致。
const CAP_PAD: i32 = 14;

/// 取色胶囊所在显示器的 SDR 白（与 P-1 前 `bake_pick_cap` 完全同式）：先按胶囊
/// 屏幕物理矩形取所在屏 SDR 白；没落在 HDR 屏上（贴边/跨屏/枚举边界）时不能按
/// 80 画（会比旁边 SDR 面板暗一大截），取全场 HDR 屏 SDR 白最大值；仍无则 80。
/// 返回 `(white_nits, anchor=white/80)`；胶囊底/描边 ×anchor，芯片 raw 不乘。
fn pick_cap_anchor(ctx: &HdrCtx, rect: Rect) -> (f32, f32) {
    let (uo_x, uo_y) = ctx.union_origin;
    let mut white = crate::commands::display_sdr_white(
        rect.x + uo_x,
        rect.y + uo_y,
        rect.width,
        rect.height,
    );
    if white <= 80.5 {
        let mx = crate::core::sys::monitors::enumerate()
            .iter()
            .filter(|m| m.hdr.is_hdr)
            .map(|m| m.hdr.sdr_white_nits)
            .fold(80.0f32, f32::max);
        if mx > 80.5 {
            white = mx;
        }
    }
    let anchor = (white / 80.0).clamp(1.0, 8.0);
    (white, anchor)
}

/// 取色胶囊 Cb（与 P-1 前 `bake_pick_cap` 逐字段同义）：swapchain 尺寸 = 胶囊物理
/// w×h + CAP_PAD×2；PS_PICK_CAP 以 FullWH/Param.x 还原胶囊底/圆角/描边，芯片矩形
/// 按 h/30 等比（18×18 基准、左边距 9、垂直居中）。返回 `(cb, swapchain_w, h)`。
fn pick_cap_cb(ctx: &HdrCtx, rect: Rect, chip: [f32; 3], anchor: f32) -> (Cb, u32, u32) {
    let w = rect.width.max(16) as u32;
    let h = rect.height.max(16) as u32;
    let sw = w + 2 * CAP_PAD as u32;
    let sh = h + 2 * CAP_PAD as u32;
    let scale = h as f32 / 30.0;
    let chip_px = 18.0 * scale;
    let cx = CAP_PAD as f32 + 9.0 * scale;
    let cy = CAP_PAD as f32 + (h as f32 - chip_px) * 0.5;
    let cb = Cb {
        hole: [8.0 * scale, 0.0, 0.0, 0.0],
        param: [CAP_PAD as f32, anchor, 0.0, 0.0],
        result_rect: [cx, cy, cx + chip_px, cy + chip_px],
        mask_rect: [0.0; 4],
        full_wh: [sw as f32, sh as f32, 0.0, 0.0],
        tex_wh: [0.0; 4],
        origin: [0.0; 4],
        sdr_rects: ctx.sdr_rects,
        mask2_rect: [0.0; 4],
        blur_mix: [0.0; 4],
        border: [0.0, 0.0, 1.0, 0.22],
        anno: [chip[0], chip[1], chip[2], 1.0],
        hint: [0.0; 4],
        sel_bbox: [0.0; 4],
        hint_cfg: [0.0; 4],
        hover_rect: [0.0; 4],
        hover_title: [0.0; 4],
        hover_style: [0.0; 4],
        hover_title_style: [0.0; 4],
    };
    (cb, sw, sh)
}

/// 小尺寸 composition swapchain（D34 P-2 取色胶囊 / P-3 bg blur / 结果层共用）：
/// ForComposition + PREMULTIPLIED + FLIP_DISCARD + FP16 scRGB + RGB_FULL_G10_NONE_P709
/// （与整帧同设备/同色彩空间，spike round2 §3 同款）。无 waitable：Present(0)
/// 立即返回（结果层作为动画节拍源时用 Present(1)，见 render_layers_inner）。
unsafe fn create_comp_swapchain(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> Result<IDXGISwapChain4> {
    let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: w,
        Height: h,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    };
    let unk: IUnknown = device.cast()?;
    let sc1: IDXGISwapChain1 =
        factory.CreateSwapChainForComposition(&unk, &desc, None::<&IDXGIOutput>)?;
    let sc4: IDXGISwapChain4 = sc1.cast()?;
    sc4.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;
    Ok(sc4)
}

/// 0.1.16：选区尺寸标签专用的小 BGRA8（sRGB）composition swapchain。
unsafe fn create_label_swapchain(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> Result<IDXGISwapChain4> {
    let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: w,
        Height: h,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    };
    let unk: IUnknown = device.cast()?;
    let sc1: IDXGISwapChain1 =
        factory.CreateSwapChainForComposition(&unk, &desc, None::<&IDXGIOutput>)?;
    let sc4: IDXGISwapChain4 = sc1.cast()?;
    sc4.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)?;
    Ok(sc4)
}

/// 0.1.16：尺寸标签的 D2D 离屏靶（BGRA8，可作 D2D TARGET）。
unsafe fn create_label_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    Ok(tex.unwrap())
}

/// 用生产 PS_PICK_CAP 把胶囊（圆角底/1px 描边/阴影 pad/芯片 raw）画进小 swapchain
/// 并 Present（D34 P-2；状态链与 spike round2 `Gfx::draw_pick_cap` 相同：
/// VP/FullWH = swapchain 尺寸、Origin=0）。小 swapchain 的 Present 不参与主帧节拍，
/// 用 Present(0) 立即返回（不等 vsync，避免拖慢主内容 Present）。
unsafe fn render_pick_cap(g: &HdrCtx, swapchain: &IDXGISwapChain4, cb: &Cb) -> Result<()> {
    let backbuffer: ID3D11Texture2D = swapchain.GetBuffer(0)?;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    g.device.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))?;
    let rtv = rtv.unwrap();
    update_cb(g, cb);
    g.ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
    g.ctx.OMSetBlendState(None, None, u32::MAX);
    g.ctx.RSSetState(Some(&g.rs));
    g.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        Width: cb.full_wh[0],
        Height: cb.full_wh[1],
        MinDepth: 0.0,
        MaxDepth: 1.0,
    }]));
    g.ctx
        .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    g.ctx.IASetInputLayout(None);
    g.ctx.VSSetShader(Some(&g.vs), None);
    g.ctx.PSSetShader(Some(&g.ps_pick_cap), None);
    g.ctx
        .PSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));
    g.ctx.Draw(3, 0);
    // 解绑 RT 再 Present（flip 模型下 backbuffer 不应仍被绑定）。
    g.ctx.OMSetRenderTargets(None, None);
    swapchain.Present(0, DXGI_PRESENT(0)).ok()?;
    Ok(())
}

/// 隐藏取色胶囊（取消取色 / Stage 回 Awake / 会话 Reset）：只关 SpriteVisual 可见性
/// 并作废内容签名，保留小 swapchain/surface 供下次同尺寸复用（与旧 DComp
/// `hide_pick_cap` 同义）。返回 true = 此前处于显示态。
fn hide_pick_cap(s: &mut LayerState) -> bool {
    let Some(cap) = s.ctx.pick_cap.as_mut() else {
        return false;
    };
    let was = cap.active;
    if was {
        let _ = cap.sprite.SetIsVisible(false);
        cap.active = false;
        cap.key = None;
    }
    was
}

/// 取色胶囊更新（D34 P-2）：尺寸/芯片/锚定变 → 用 PS_PICK_CAP 重绘小 swapchain 并
/// Present；仅位置变 → 只改 SpriteVisual.Offset。首次或尺寸变化 → 建/换
/// swapchain+surface+brush（复用既有 sprite，保持在 root 顶层）。返回 true =
/// 胶囊画面/位置/显隐有变化；任一步失败只丢弃本次更新（旧胶囊保持原样），由调用方
/// 记日志，不影响整帧内容路径。
fn update_pick_cap(s: &mut LayerState, rect: Rect, chip: [f32; 3]) -> Result<bool> {
    // 无 WinRT 合成树（回退 ForHwnd IGNORE 路径）：胶囊不可用（调用方一次性告警）。
    let Some(wc) = s.ctx.winrt.as_ref() else {
        return Err(Error::from(E_FAIL));
    };
    let compositor = wc.compositor.clone();
    let root = wc.root.clone();
    let (uo_x, uo_y) = s.ctx.union_origin;
    let (white, anchor) = pick_cap_anchor(&s.ctx, rect);
    let (cb, sw, sh) = pick_cap_cb(&s.ctx, rect, chip, anchor);
    let w = sw - 2 * CAP_PAD as u32;
    let h = sh - 2 * CAP_PAD as u32;
    let q = |v: f32| -> i32 { (v.clamp(0.0, 8192.0) * 1024.0).round() as i32 };
    let key = CapKey {
        w,
        h,
        chip_q: [q(chip[0]), q(chip[1]), q(chip[2])],
        anchor_q: (anchor * 1024.0).round() as i32,
    };
    let offset = ((rect.x - CAP_PAD) as f32, (rect.y - CAP_PAD) as f32);
    let need_new = s
        .ctx
        .pick_cap
        .as_ref()
        .map(|c| c.sw != sw || c.sh != sh)
        .unwrap_or(true);

    if need_new {
        let sc = unsafe { create_comp_swapchain(&s.ctx.device, sw, sh)? };
        // 先渲染并 Present 一帧，再建 composition surface（spike round2 同序：
        // CreateCompositionSurfaceForSwapChain 绑定的是已呈现的 swapchain）。
        unsafe { render_pick_cap(&s.ctx, &sc, &cb)? };
        let sc1: IDXGISwapChain1 = sc.cast()?;
        let interop: ICompositorInterop = compositor.cast()?;
        let surface = unsafe { interop.CreateCompositionSurfaceForSwapChain(&sc1)? };
        let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
        if let Some(cap) = s.ctx.pick_cap.as_mut() {
            // 尺寸变：复用同一 sprite（保留 root 子项 z 序），换尺寸/offset/brush。
            cap.sprite.SetSize(Vector2::new(sw as f32, sh as f32))?;
            cap.sprite
                .SetOffset(Vector3::new(offset.0, offset.1, 0.0))?;
            cap.sprite.SetBrush(&brush)?;
            cap.sprite.SetIsVisible(true)?;
            cap.swapchain = sc;
            cap.surface = surface;
            cap.brush = brush;
            cap.sw = sw;
            cap.sh = sh;
            cap.key = Some(key);
            cap.active = true;
            cap.offset = offset;
        } else {
            let sprite = compositor.CreateSpriteVisual()?;
            sprite.SetSize(Vector2::new(sw as f32, sh as f32))?;
            sprite.SetOffset(Vector3::new(offset.0, offset.1, 0.0))?;
            sprite.SetBrush(&brush)?;
            sprite.SetIsVisible(true)?;
            // 最后加入 root = 位于整帧内容 SpriteVisual 之上（与旧 DComp 胶囊同层序；
            // 边框由内容 PSMain 画在内容表面内，故胶囊盖在边框之上 = 原行为）。
            root.Children()?.InsertAtTop(&sprite)?;
            s.ctx.pick_cap = Some(PickCap {
                swapchain: sc,
                surface,
                brush,
                sprite,
                sw,
                sh,
                key: Some(key),
                active: true,
                offset,
            });
        }
        let chip_px = 18.0 * h as f32 / 30.0;
        crate::nlog!(
            "[pick-cap] 胶囊烘焙（WinRT 小 FP16 swapchain）{}x{} 屏坐标=({},{})（swapchain {}x{} 芯片 {:.1} 颜色 {:.3}/{:.3}/{:.3} 屏SDR白 {:.0}nit 锚定×{:.2}）",
            w,
            h,
            rect.x + uo_x,
            rect.y + uo_y,
            sw,
            sh,
            chip_px,
            chip[0],
            chip[1],
            chip[2],
            white,
            anchor
        );
        return Ok(true);
    }

    // 同尺寸：内容签名变 / 隐藏后重现才重绘并 Present 小 swapchain；仅位置变只动 Offset。
    let need_render = s
        .ctx
        .pick_cap
        .as_ref()
        .map(|c| c.key != Some(key) || !c.active)
        .unwrap_or(false);
    let mut changed = false;
    if need_render {
        let Some(sc) = s.ctx.pick_cap.as_ref().map(|c| c.swapchain.clone()) else {
            return Err(Error::from(E_FAIL));
        };
        unsafe { render_pick_cap(&s.ctx, &sc, &cb)? };
        changed = true;
    }
    let Some(cap) = s.ctx.pick_cap.as_mut() else {
        return Err(Error::from(E_FAIL));
    };
    if need_render {
        cap.key = Some(key);
        if !cap.active {
            cap.sprite.SetIsVisible(true)?;
            cap.active = true;
        }
        crate::nlog!(
            "[pick-cap] 胶囊重绘（WinRT 小 swapchain {}x{} Present 一次）{}x{} 屏坐标=({},{}) 颜色 {:.3}/{:.3}/{:.3} 锚定×{:.2}",
            sw,
            sh,
            w,
            h,
            rect.x + uo_x,
            rect.y + uo_y,
            chip[0],
            chip[1],
            chip[2],
            anchor
        );
    }
    if (cap.offset.0 - offset.0).abs() > f32::EPSILON
        || (cap.offset.1 - offset.1).abs() > f32::EPSILON
    {
        cap.sprite
            .SetOffset(Vector3::new(offset.0, offset.1, 0.0))?;
        cap.offset = offset;
        changed = true;
    }
    Ok(changed)
}

/// 显示状态代际校验：旧代际命令直接丢弃（迟到异步命令不得回退显示状态）。
/// gen=0 表示后端内部命令（手势自驱 Dim），恒放行。
fn gen_ok(s: &mut LayerState, gen: u64) -> bool {
    match decide_gen(&mut s.state_gen, gen) {
        GenDecision::Accept => true,
        GenDecision::Stale => {
            crate::nlog!(
                "[stack] 丢弃旧代际命令 gen={gen} < state_gen={}（迟到异步工作已作废）",
                s.state_gen
            );
            false
        }
    }
}

/// 代际裁决结论（`gen_ok` 的唯一判据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenDecision {
    /// 同代际或新代际：命令生效（新代际同时前移 `state_gen`）。
    Accept,
    /// 旧代际：命令作废（不改 `state_gen`）。
    Stale,
}

/// 代际裁决**纯函数**（H6）：只看 (`state_gen`, `gen`) 两个值，不碰 `LayerState`——
/// 因此可单测"过期代际被丢弃 / 同代际生效"（remap 与 place 的竞态核心）。
/// `gen=0` 是后端内部命令（手势自驱 Dim），恒放行且不参与比较。
fn decide_gen(state_gen: &mut u64, gen: u64) -> GenDecision {
    if gen == 0 {
        return GenDecision::Accept;
    }
    if gen < *state_gen {
        return GenDecision::Stale;
    }
    if gen > *state_gen {
        *state_gen = gen;
    }
    GenDecision::Accept
}

/// D57：ResultMove 单调序号裁决（纯函数，与 `decide_gen` 同模式）：同一会话内
/// 连续移动只应用最新——乱序/迟到的旧 seq 丢弃；`seq=0`（无序号/旧调用方）恒
/// 放行且不推进序号。前端 moveSink 已是 latest-wins + 单飞（序列化），本裁决是
/// 后端侧兜底，保证即便 IPC/调度乱序也不会出现旧位置覆盖新位置。
fn accept_move_seq(last: &mut u64, seq: u64) -> bool {
    if seq == 0 {
        return true;
    }
    if seq < *last {
        return false;
    }
    *last = seq;
    true
}

/// 起一次过渡动画（S1：唯一呈现路径 = PSMain 按 `result.rect` 绘制）。
///
/// D34 P-4：WinRT 四层分层通路生效时建 `PlaceAnim`（compositor=true），内容按终态
/// 烘好后由合成器时间线演姿态（`start_compositor_place_animation`）；回退逐拍路径
/// （ForHwnd IGNORE / split 关闭 / 运行期降级）由 `drive_place_anim` 按同一曲线/时长
/// 逐拍更新 `result.rect` 并置脏呈现。形状只影响遮罩/边框参数。
/// 无 result → false（调用方直接进完成态，不近似）。
#[allow(clippy::too_many_arguments)]
fn start_place_animation(
    s: &mut LayerState,
    from: Rect,
    to: Rect,
    duration_ms: u32,
    bezier: [f32; 4],
    radius: f32,
    gen: u64,
    done: std::sync::mpsc::Sender<bool>,
) -> bool {
    if s.result.is_none() {
        crate::nlog!(
            "[hdr-layer] 过渡动画：成品图未就绪（无 result，不走动画，直接完成态）"
        );
        return false;
    }
    let dur_ms = duration_ms.max(1);
    // D33 取证：每段动画独立计账（上一段（含确认 EDT 构建）的累计计数作基准差）。
    s.anim_seq = s.anim_seq.wrapping_add(1);
    s.anim_base_stats = s.anim_stats;
    // D34 P-5：动画期 Present 增量基准（合成器起步时会在内容提交后再对齐一次）。
    s.anim_present_base = s.ctx.presented.get();
    s.anim_t0 = Some(std::time::Instant::now());
    s.anim_last_recompose_us = 0;
    s.anim_last_recompose_full = false;
    // D34 P-4：旧动画（若在途）作废并停掉其合成器动画，避免两段姿态叠加。
    if let Some(old) = s.place_anim.take() {
        if old.compositor {
            stop_compositor_place_anims(s);
        }
        if let Some(tx) = old.done {
            let _ = tx.send(false);
        }
    }
    // 合成器时间线只在 WinRT 四层分层通路生效时启用；ForHwnd IGNORE / split 关闭 /
    // 运行期降级走旧逐拍通路（语义不变）。
    let compositor = split_active(s);
    s.place_anim = Some(PlaceAnim {
        compositor,
        started: false,
        from,
        to,
        radius0: radius.max(0.0),
        bezier,
        dur_ms,
        t0: std::time::Instant::now(),
        last_e: -1.0,
        done: Some(done),
    });
    crate::nlog!(
        "[hdr-layer] ★ 过渡动画{}起步 \
         from=({},{} {}x{}) → to=({},{} {}x{}) {}ms 曲线=({:.2},{:.2},{:.2},{:.2}) gen={}",
        if compositor {
            "（D34 P-4：合成器时间线，内容就绪后起表）"
        } else {
            "（回退逐拍 result.rect）"
        },
        from.x,
        from.y,
        from.width,
        from.height,
        to.x,
        to.y,
        to.width,
        to.height,
        dur_ms,
        bezier[0],
        bezier[1],
        bezier[2],
        bezier[3],
        gen
    );
    true
}

/// D10 逐拍驱动（**几何不在这里**，由合成器动画对象承载）：进度 = 经过时间 /
/// 总时长，按同一条曲线推背景模糊 / 圆角 / 对账 rect（跨屏逐像素域判定要跟着
/// rect 走，与改动前的逐帧 move 同一语义）。节拍由 Present(1) 垂直同步决定——
/// 与手势自驱同一范式，不引入帧频常量。到期在这里收口（钉死终态 + 回调）。
/// `prewait` = 是否先等一拍垂直同步（有命令刚唤醒时不空等，命令即时性优先）。
/// 返回 true = 本拍需要渲染。
fn drive_place_anim(prewait: bool) -> bool {
    // D34 P-4：合成器时间线分支——姿态在合成器跑，本线程不 recompose/不重绘/不
    // Present；只等到点收口（停动画 → 静态终值 → 清 place_anim → done → 置脏）。
    let comp_info = STATE.with(|c| {
        c.borrow().as_ref().and_then(|s| {
            s.place_anim
                .as_ref()
                .filter(|a| a.compositor)
                .map(|a| (a.started, a.t0, a.dur_ms))
        })
    });
    if let Some((started, t0, dur_ms)) = comp_info {
        if !started {
            return false; // 内容未就绪，等命令/内容渲染后起表
        }
        if t0.elapsed() < std::time::Duration::from_millis(dur_ms.max(1) as u64) {
            return false;
        }
        let (finished, presents, d, dur) = STATE.with(|c| {
            let mut binding = c.borrow_mut();
            let Some(s) = binding.as_mut() else {
                return (None, 0u32, AnimStats::default(), 0u32);
            };
            let dur = s.place_anim.as_ref().map(|a| a.dur_ms).unwrap_or(0);
            let tx = finalize_compositor_place_animation(s);
            let d = s.anim_stats.delta(&s.anim_base_stats);
            let presents = s.ctx.presented.get().wrapping_sub(s.anim_present_base);
            (tx, presents, d, dur)
        });
        crate::nlog!(
            "[hdr-layer] ★ D34 P-4 合成器时间线完成：{}ms 动画期 Present={}（应用 0） 内容重建={}次 姿态更新={}轨（起步提交） recompose={}次 compose重建={} mask重建={} sd重建={} → 静态终值（Scale=1/Opacity=目标/边框终态几何）、清 place_anim、置脏收口",
            dur,
            presents,
            d.content_rebuilds,
            d.pose_updates,
            d.recompose_calls,
            d.compose_builds,
            d.mask_rebuilds,
            d.sd_builds
        );
        // 动画期间登记的内容变更（D3 重映射/标注等，非本轮主场景）在收口后一次应用；
        // 仍走现有 recompose/渲染路径，不抢跑、不影响动画窗口计数。
        let applied = STATE.with(|c| {
            let mut binding = c.borrow_mut();
            let Some(s) = binding.as_mut() else {
                return false;
            };
            let pending = s.recompose_pending;
            if pending {
                s.recompose_pending = false;
                recompose(s);
            }
            s.mark_dirty();
            pending
        });
        if applied {
            crate::nlog!(
                "[hdr-layer] D34 P-4 动画期间收到内容变更 → 时间线收口后应用（现有 recompose/渲染路径）"
            );
        }
        if let Some(tx) = finished {
            let _ = tx.send(true);
        }
        return true;
    }
    let Some((from, to, t0, dur_ms, bezier, radius0, last_e)) = STATE.with(|c| {
        c.borrow().as_ref().and_then(|s| {
            s.place_anim
                .as_ref()
                .map(|a| (a.from, a.to, a.t0, a.dur_ms, a.bezier, a.radius0, a.last_e))
        })
    }) else {
        return false;
    };
    // 先等到点 → 再读进度 → 立刻渲染（与手势自驱同序，见 loop 内 P4 注释）
    let fw = STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.ctx.frame_wait)
            .unwrap_or(0)
    });
    let mut wait_us = 0u64;
    let mut waited = false;
    if prewait && fw != 0 && std::env::var("NLS_NO_PREWAIT").is_err() {
        waited = true;
        let _tw = std::time::Instant::now();
        unsafe {
            WaitForSingleObject(
                windows::Win32::Foundation::HANDLE(fw as *mut core::ffi::c_void),
                8,
            );
        }
        wait_us = _tw.elapsed().as_micros() as u64;
    }
    let p = (t0.elapsed().as_secs_f64() * 1000.0 / dur_ms.max(1) as f64).clamp(0.0, 1.0) as f32;
    let (rect, radius, e, done_now) = place_anim_step(from, to, radius0, p, bezier);
    let mut need_render = false;
    let mut finished: Option<std::sync::mpsc::Sender<bool>> = None;
    let mut final_result: Option<Rect> = None;
    let mut final_stats = AnimStats::default();
    let mut final_presents = 0u32;
    STATE.with(|c| {
        let mut binding = c.borrow_mut();
        let Some(s) = binding.as_mut() else { return };
        if s.place_anim.is_none() {
            return;
        }
        // 同进度（Present 提前返回）不必重推：模糊/域掩码都没变
        if !done_now && (e - last_e).abs() < 1e-4 {
            return;
        }
        if let Some(a) = s.place_anim.as_mut() {
            a.last_e = e;
        }
        if let Some(pi) = s.result.as_mut() {
            pi.rect = rect;
            pi.radius = radius;
        }
        // A′：SDR 映射纹理与 raw 同图同位，rect/圆角同步
        if let Some(pi) = s.result_sdr.as_mut() {
            pi.rect = rect;
            pi.radius = radius;
        }
        s.last_move_rect = Some(rect);
        s.blur_mix = if done_now { 1.0 } else { e.clamp(0.0, 1.0) };
        // D34 P-5：回退逐拍路径每拍推进一步姿态（result.rect/圆角/blur_mix）。
        s.anim_stats.pose_updates = s.anim_stats.pose_updates.wrapping_add(1);
        // rect/blur 变了 → compose 的逐像素域掩码要跟着重烘（改动前逐帧 move 同款）
        // D33 取证：本拍 recompose 单独计时 + 是否真跑整帧合成。
        let _full_before = s.anim_stats.recompose_full;
        let _t_rec = std::time::Instant::now();
        recompose(s);
        s.anim_last_recompose_us = _t_rec.elapsed().as_micros() as u64;
        s.anim_last_recompose_full = s.anim_stats.recompose_full != _full_before;
        s.anim_last_wait_us = wait_us;
        s.anim_last_wait_called = waited;
        need_render = true;
        if done_now {
            // 终态收口：清 place_anim，结果 rect 已按终值写入（唯一合成路径无
            // 独立变换载体可写）。
            let anim = s.place_anim.take();
            final_result = s.result.as_ref().map(|p| p.rect);
            final_stats = s.anim_stats.delta(&s.anim_base_stats);
            final_presents = s.ctx.presented.get().wrapping_sub(s.anim_present_base);
            finished = anim.and_then(|a| a.done);
        }
    });
    if let Some(tx) = finished {
        crate::nlog!(
            "[hdr-layer] ★ 过渡动画完成（按终态提交）：({},{} {}x{}) 模糊=1 result={:?} ｜ 动画期 Present={} 内容重建={}次 姿态更新={}次",
            to.x,
            to.y,
            to.width,
            to.height,
            final_result,
            final_presents,
            final_stats.content_rebuilds,
            final_stats.pose_updates
        );
        let _ = tx.send(true);
    }
    need_render
}

/// 处理单条命令（返回 true = 会话结束退出循环）。rect 均为屏幕物理坐标，
/// 此处统一转并集坐标（窗口原点 = 并集原点）。
fn handle_cmd(cmd: Cmd, union: Rect) -> bool {
    let to_union = |r: Rect| Rect {
        x: r.x - union.x,
        y: r.y - union.y,
        width: r.width,
        height: r.height,
    };
    match cmd {
        Cmd::Dismiss => {
            // D10：会话收口 → 在途过渡动画立即作废（等待方回 false，不悬空）
            STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    // P1：收口即"覆盖层不可见"——此后一律不 Present（退出渐隐只走
                    // WinRT 合成器 Opacity 动画，不碰交换链）。
                    s.overlay_visible = false;
                    s.dirty = false;
                    if s.place_anim.as_ref().map(|a| a.compositor).unwrap_or(false) {
                        stop_compositor_place_anims(s);
                    }
                    if let Some(a) = s.place_anim.take() {
                        if let Some(tx) = a.done {
                            let _ = tx.send(false);
                        }
                    }
                }
            });
            // 退出渐隐（D34 P-1/D44）：WinRT root visual `Opacity` 1→0 线性关键帧动画
            // 时长取统一退场令牌 DURATION.EXIT（120ms；无 Present）。
            // DQ 批处理语义（spike 结论）：StartAnimation 后必须泵一次窗口消息才会
            // 启动/提交，之后图层线程 sleep 等淡出走完，合成器自行跑完剩余时间。
            let out_s: f64 = crate::motion::DURATION_EXIT_MS as f64 / 1000.0;
            const OUT_PUMP_MS: u64 = 30;
            let ok: bool = STATE.with(|c| unsafe {
                let b = c.borrow();
                let Some(s) = b.as_ref() else { return false };
                let Some(w) = s.ctx.winrt.as_ref() else {
                    return false;
                };
                let Ok(anim) = w.compositor.CreateScalarKeyFrameAnimation() else {
                    return false;
                };
                let dur = TimeSpan {
                    Duration: (out_s * 1000.0) as i64 * 10_000,
                };
                // 线性 1→0（与原 DComp AddCubic 的同一条直线一致；时长取 exit 令牌）。
                if anim.InsertKeyFrame(0.0, 1.0).is_err()
                    || anim.InsertKeyFrame(1.0, 0.0).is_err()
                    || anim.SetDuration(dur).is_err()
                    || w.root
                        .StartAnimation(&HSTRING::from("Opacity"), &anim)
                        .is_err()
                {
                    return false;
                }
                // 泵一次窗口消息刷新 DispatcherQueue 组合批次（动画此时启动，此后
                // 无需逐帧泵消息、不得 Present）。
                pump_winrt_batch(OUT_PUMP_MS);
                true
            });
            crate::nlog!(
                "[hdr-layer] 退出渐隐 {}ms = {}",
                crate::motion::DURATION_EXIT_MS,
                ok
            );
            // 等淡出走完（图层线程即将退出，短暂等待不阻塞任何交互）。已泵过的
            // OUT_PUMP_MS 计入总时长：总等待仍为 DURATION.EXIT + 20ms 余量。
            let until = std::time::Instant::now()
                + std::time::Duration::from_millis(
                    (crate::motion::DURATION_EXIT_MS as u64 + 20).saturating_sub(OUT_PUMP_MS),
                );
            while std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            return true;
        }
        Cmd::Gesture(spec) => {
            // 进入/退出手势：清掉"上次算出的洞"基线——退出后前端会 flush 一次终值
            // Dim；进入时第一帧必须真的重算，不能拿旧 rect 命中"未变化"而跳过。
            STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    match spec {
                        Some(g) => {
                            nlog!(
                                "[gesture] begin {:?} origin=({},{}) shape={}",
                                g.kind,
                                g.origin.0,
                                g.origin.1,
                                g.shape
                            );
                            s.gesture = Some(g);
                            s.gesture_rect = None;
                            s.gesture_samples = 0;
                            s.gesture_changes = 0;
                        }
                        None => {
                            // 收口统计：驱动帧数 / 洞真正变化次数（客观依据）
                            if s.gesture.is_some() {
                                nlog!(
                                    "[gesture] end（采样 {} 次，洞变化 {} 次）",
                                    s.gesture_samples,
                                    s.gesture_changes
                                );
                            }
                            s.gesture = None;
                            s.gesture_rect = None;
                            // 退出 Clip 模式后必须立刻重绘一次精确的 CSDim+PSMain 路径
                            s.mark_dirty();
                        }
                    }
                }
            });
        }
        Cmd::PlaceAnimation {
            from,
            to,
            duration_ms,
            bezier,
            radius,
            gen,
            done,
        } => {
            let ur_from = to_union(from);
            let ur_to = to_union(to);
            let started = STATE.with(|c| {
                let mut binding = c.borrow_mut();
                let Some(s) = binding.as_mut() else { return false };
                if !gen_ok(s, gen) {
                    return false;
                }
                start_place_animation(
                    s,
                    ur_from,
                    ur_to,
                    duration_ms,
                    bezier,
                    radius,
                    gen,
                    done.clone(),
                )
            });
            // 未起步：立刻回调（调用方直接进完成态——**不用选区矩形近似**）
            if !started {
                let _ = done.send(false);
            } else {
                // P1：动画起步 = 画面已变（第一拍几何/模糊要上屏；后续每拍由
                // drive_place_anim 的返回值置脏，收口后自动停）。
                STATE.with(|c| {
                    if let Some(s) = c.borrow_mut().as_mut() {
                        s.mark_dirty();
                    }
                });
            }
        }
        Cmd::Dim(hole, mode, pts, gen) => {
            STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    if !gen_ok(s, gen) {
                        return;
                    }
                    // Annotate 期间 Dim 必须是 no-op：洞只在 Awake 有意义。前端在
                    // 样式面板/取色等交互里会顺手 flush 一次 set_hdr_dim；若走
                    // 「非 Awake → deactivate」，会收起视觉栈、把背景从
                    // 「模糊+压暗」切成清晰快照。
                    if s.stage != Stage::Awake {
                        return;
                    }
                    s.drag.cmds += 1;
                    // 完成态衔接（慢放定位）：place 后前端先发 Dim(null) 清洞、再发
                    // Stage(Annotate)；两条命令相隔约 7ms，120Hz 下夹住一帧 →
                    // 「洞先消失、成品图还没上来」。结果已就位时把清洞推迟到
                    // Stage：enter_annotate 在同一命令内清洞 + 显示成品图，原子切换。
                    if hole.is_none() && s.stage == Stage::Awake && s.result.is_some() {
                        return;
                    }
                    // D41：选区 hole 只写入 sel_hole 源；有效 hole 由
                    // effective_hole_spec 唯一解析（选区 > hover > 无）。
                    // region（3）只由后端 hover 产生，前端选区契约仅 0/1/2。
                    let new_mode = if hole.is_some() && mode <= 2 { mode } else { 0 };
                    s.sel_hole = match hole {
                        Some(h) => {
                            // free 多边形：点列转并集坐标（S2：CPU 光栅化 MaskSpec 输入）
                            let mut poly = Vec::new();
                            if new_mode == 2 && !pts.is_empty() {
                                let union_pts: Vec<[f32; 2]> = pts
                                    .iter()
                                    .map(|p| [p[0] - union.x as f32, p[1] - union.y as f32])
                                    .collect();
                                poly = union_pts.into_iter().take(POLY_MAX).collect();
                                // D34 P-3：保留最近自由形选区点列（不随后续 hole=None 丢失）
                                s.free_keep = poly.clone();
                            }
                            Some(SelHole {
                                hole: to_union(h),
                                mode: new_mode,
                                poly,
                            })
                        }
                        None => None,
                    };
                    let _ = refresh_effective_hole(s);
                    // S1：形状只更新 MaskSpec 几何（遮罩/选区框都从同一遮罩派生），
                    // 不再切换任何呈现载体；任何几何变化重跑 CSDim + 合成 + Present。
                    s.dim_dirty = true;
                    s.mark_dirty();
                }
            });
        }
        Cmd::ClearHover => {
            STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    // D43：确认/模式切走立即清 hover（含过渡动画/标题缓存，不淡出）。
                    if clear_hover_state(s) && std::env::var("NLS_D41LOG").is_ok() {
                        crate::nlog!("[d41] hover 清除（ClearHover）");
                    }
                }
            });
        }
        Cmd::Stage(stage, mix, gen) => {
            STATE.with(|c| {
                let mut binding = c.borrow_mut();
                let Some(s) = binding.as_mut() else { return };
                let d48_t = std::time::Instant::now();
                if !gen_ok(s, gen) {
                    return;
                }
                // 状态有效性：Annotate 必须有成品图（语义兜底，代际已在上层拦截）。
                if stage == Stage::Annotate && s.result.is_none() {
                    crate::nlog!("[stack] Stage(Annotate) 无成品图（非法状态）→ 保持当前显示状态");
                    return;
                }
                crate::nlog!(
                    "[stack] Stage({}) mix={} 前态 stage={} result={}（唯一合成路径）",
                    if stage == Stage::Awake { "Awake" } else { "Annotate" },
                    mix,
                    if s.stage == Stage::Awake { "Awake" } else { "Annotate" },
                    s.result.is_some()
                );
                if stage == Stage::Annotate && s.stage != Stage::Annotate {
                    let settled = s.result.as_ref().map(|p| p.rect);
                    let mixed_now = settled
                        .map(|r| sdr_domain(r, &s.ctx.sdr_rects).1)
                        .unwrap_or(false);
                    crate::nlog!(
                        "[hdr-layer] settle 对账：last_move={:?} result={:?} mixed={}",
                        s.last_move_rect,
                        settled,
                        mixed_now
                    );
                }
                let entering_annotate = stage == Stage::Annotate && s.stage != Stage::Annotate;
                let stage_changed = s.stage != stage;
                s.stage = stage;
                if stage == Stage::Awake {
                    // 回编辑态：背景下次入 Annotate 重烘；取色胶囊归位隐藏（与旧 DComp
                    // 同语义：只关 SpriteVisual 可见性并作废签名，小 swapchain 保留复用）。
                    s.bg_baked = false;
                    let _ = hide_pick_cap(s);
                }
                s.dim_dirty = true;
                if entering_annotate {
                    // D41：进入完成态 = hover 结束（状态机由确认点击悬挂 + 此处清状态）。
                    // 选区 hole 与 hover hole 一并清空（与既有「Stage 清洞」语义一致）。
                    // D52：窗口确认不再在点击瞬间 clear_hover（亮区保持到结果接管）；
                    // 此处同时收掉 hover 亮暗过渡状态（确认时若 hover 过渡未完成，
                    // 防止 hover_dim_w0/mask_other_rect 残留到后续 Awake 渲染）。
                    let had_hover_dim = s.hover_dim_w0.take().is_some();
                    s.mask_other_rect = None;
                    if had_hover_dim {
                        s.dim_inited = false;
                    }
                    s.sel_hole = None;
                    s.hover = None;
                    s.hover_anim = None;
                    s.hover_pose = None;
                    s.hover_titles.clear();
                    let _ = refresh_effective_hole(s);
                    crate::hover::suspend();
                    s.blur_mix = mix.clamp(0.0, 1.0);
                    // S1：形状不再分派呈现路径——矩形/椭圆/自由走同一条背景烘焙
                    // （CSDim 遮罩 → 压暗 → 模糊），成品图始终由 PSMain 采样。
                    // 仅需在 blur_mix=0 起点（清晰压暗、与 Awake 同画面）保留正确底色。
                    if !s.bg_baked {
                        match run_dim_blur_chain(s) {
                            Ok(()) => {
                                s.bg_baked = true;
                                // D34 P-3：dim 全屏重写 + 模糊链重建 → 两张背景 surface 都要重绘
                                s.bg_sharp_dirty = true;
                                s.bg_blur_dirty = true;
                            }
                            Err(e) => {
                                crate::nlog_warn!("[hdr-layer] 完成态背景烘焙失败：{e:?}");
                                s.bg_baked = false;
                            }
                        }
                    }
                    crate::nlog!(
                        "[hdr-layer] ★ Stage(Annotate)：背景烘焙={}（压暗唯一载体 CSDim）",
                        s.bg_baked
                    );
                } else if stage == Stage::Awake {
                    nlog!("[hdr-layer] Stage(Awake)（reset 后回编辑态）");
                }
                // P1：阶段切换/落定会改画面（压暗/模糊/成品图入场）→ 置脏推一帧。
                if stage_changed {
                    // D34 P-3：阶段切换 → bg sharp 内容（模式/选区边框）与 bg blur 需重绘
                    s.bg_sharp_dirty = true;
                    s.bg_blur_dirty = true;
                }
                s.mark_dirty();
                if crate::d48_log_on() {
                    crate::nlog!(
                        "[d48][stage] Cmd::Stage -> {} mix={} 处理 {:.2}ms（含背景烘焙/命令排入）",
                        if stage == Stage::Annotate { "Annotate" } else { "Awake" },
                        mix,
                        d48_t.elapsed().as_secs_f64() * 1000.0
                    );
                }
            });
        }
        Cmd::Result {
            img,
            mapped,
            rect,
            radius,
            shape,
            sd_data,
            gen,
        } => {
            STATE.with(|c| {
                let mut binding = c.borrow_mut();
                let Some(s) = binding.as_mut() else { return };
                let d48_t = std::time::Instant::now();
                if !gen_ok(s, gen) {
                    return;
                }
                let ur = to_union(rect);
                let rad = radius.max(0.0);
                // 早到的重映射：与本次 Result 在同一处理内挂接（FIFO 决定顺序，见
                // `pending_sdr` 注释）。有它就以它为准——用户覆盖优先于初始映射。
                let pending = s.pending_sdr.take();
                // 先构建（不可变借 ctx）再赋值，避免借用冲突。A′：mapped 与 raw
                // 同图同 rect/圆角，仅像素域不同（SDR 线性 vs raw scRGB）。
                let (sdr_placed, raw_placed) = {
                    let ctx = &s.ctx;
                    let sd = match pending {
                        Some((seq, img)) => match build_placed(ctx, &img, ur, rad) {
                            Ok(p) => {
                                nlog!(
                                    "[hdr-layer] 暂存的重映射随 Result 挂接（seq={seq}·用户覆盖生效）"
                                );
                                Some(p)
                            }
                            Err(e) => {
                                nlog!("[hdr-layer] 暂存重映射构建失败: {e:?}");
                                None
                            }
                        },
                        None => mapped.as_ref().and_then(|m| match build_placed(ctx, m, ur, rad) {
                            Ok(p) => Some(p),
                            Err(e) => {
                                nlog!("[hdr-layer] Result SDR 映射纹理构建失败: {e:?}");
                                None
                            }
                        }),
                    };
                    let rw = match build_placed(ctx, &img, ur, rad) {
                        Ok(p) => Some(p),
                        Err(e) => {
                            nlog!("[hdr-layer] SetResult 纹理构建失败: {e:?}");
                            None
                        }
                    };
                    (sd, rw)
                };
                // 2.1a：覆写成品图 shape（绿框描边用；SDR 映射纹理同 rect 不独立存 shape）
                let raw_placed = raw_placed.map(|mut p| {
                    p.shape = shape;
                    p
                });
                // S1：自由形状成品图边框的距离纹理（由结果纹理 alpha 的 S2 形状透明
                // 派生；矩形/椭圆边框用解析 SDF，不建纹理）。仅 Result 变化时重建。
                // D33：距离场 EDT 已由 place 工作线程预计算在 sd_data 里送达——本线程
                // 按纯函数 decide_result_sd 判定「复用预计算载荷（只上传） / 兜底现算 /
                // 不建」，正常路径只做纹理创建+UpdateSubresource（亚毫秒级）。
                let new_result_sd = if raw_placed.is_some() {
                    let src = decide_result_sd(shape, img.w, img.h, sd_data.as_ref().map(|v| v.len()));
                    if src == SdSource::None {
                        None
                    } else {
                        let _t_sd = std::time::Instant::now();
                        let built = match src {
                            SdSource::Precomputed => upload_result_sd(
                                &s.ctx,
                                img.w,
                                img.h,
                                sd_data.as_deref().unwrap_or(&[]),
                            ),
                            SdSource::Recompute => result_sd_from_alpha(&img)
                                .ok_or_else(|| Error::from(E_INVALIDARG))
                                .and_then(|d| upload_result_sd(&s.ctx, img.w, img.h, &d)),
                            SdSource::None => unreachable!("decide_result_sd(None) 已在上方早退"),
                        };
                        let sd_us = _t_sd.elapsed().as_micros() as u64;
                        s.anim_stats.sd_builds = s.anim_stats.sd_builds.wrapping_add(1);
                        s.anim_stats.sd_us = s.anim_stats.sd_us.wrapping_add(sd_us);
                        if anim_log_on() {
                            nlog!(
                                "[animlog] result_sd {} {}x{}（渲染线程仅上传/兜底）耗时 {:.1}ms",
                                if src == SdSource::Precomputed { "复用预计算" } else { "兜底现算" },
                                img.w,
                                img.h,
                                sd_us as f64 / 1000.0
                            );
                        }
                        match built {
                            Ok(srv) => Some(srv),
                            Err(e) => {
                                crate::nlog_warn!("[hdr-layer] 自由形状边框距离纹理构建失败（该形状边框降级为不画）：{e:?}");
                                None
                            }
                        }
                    }
                } else {
                    None
                };
                if let Some(p) = &raw_placed {
                    nlog!(
                        "[hdr-layer] Result 纹理已就位 {}x{} 放置=({},{}) {}x{}（并集）SDR映射={}",
                        p.w,
                        p.h,
                        p.rect.x,
                        p.rect.y,
                        p.rect.width,
                        p.rect.height,
                        sdr_placed.is_some()
                    );
                }
                s.result_sd = new_result_sd;
                s.result_sdr = sdr_placed;
                s.result = raw_placed;
                // D34 P-3：自由形成品图边框的归一化多边形（相对本次初始放置 rect；
                // 与前端 crop freePts 同一多边形 = 成品图 alpha 形状的几何真源）。
                s.result_free_uv = if shape == 2 && s.result.is_some() {
                    let w = ur.width.max(1) as f32;
                    let h = ur.height.max(1) as f32;
                    let poly: Vec<[f32; 2]> = s
                        .free_keep
                        .iter()
                        .map(|p| [(p[0] - ur.x as f32) / w, (p[1] - ur.y as f32) / h])
                        .collect();
                    if poly.len() >= 3 {
                        Some(poly)
                    } else {
                        crate::nlog_warn!(
                            "[hdr-layer] ⚠ D34 P-3：自由形成品图边框缺少选区点列（边框将降级整帧 PSMain）"
                        );
                        None
                    }
                } else {
                    None
                };
                s.result_gen = s.result_gen.wrapping_add(1);
                // D34 P-3：结果出现可能关掉选区边框（改由 ShapeVisual 画结果边框）→
                // bg sharp 内容重绘；结果层需重绘。
                s.bg_sharp_dirty = true;
                s.result_dirty = true;
                // D3：若此前已登记待提交显示域（如确认前 syncDisplayPlan 下发的
                // 默认视图），与本次成品图一起提交——同一帧域+内容。
                let (new_domain, domain_changed) =
                    sdr_preview_resolve(s.sdr_preview, s.pending_sdr_preview.take());
                s.pending_sdr_since = None;
                if domain_changed {
                    s.sdr_preview = new_domain;
                }
                // base 时序缺口根治（2026-10-28）：Result 设置新成品图后**立即** recompose——
                // 否则要等后续 Cmd::Anno 才重跑，「Result→Anno」窗口内 run_composite 用
                // **新 ResultRect** 采**旧尺寸 ping**（compose 管线未重建）→ uv 错位 →
                // 局部变灰/变暗（用户实机「启动后 SDR 预览突然暗一部分」「HDR 预览概率
                // 变灰」根因）。s.compose 在位 ⟹ s.anno 在位（compose 仅于 recompose 内
                // anno 就位后建）→ 此处 recompose 必重建 compose + Mix 新 base；compose
                // 未在（首次放置 anno 未建）→ 早退，PSMain 走旧 v1 采 t1/t3 零影响。
                recompose(s);
                // P1：新成品图/映射内容 = 画面已变（唯一合成路径推一帧）。
                s.mark_dirty();
                if crate::d48_log_on() {
                    crate::nlog!(
                        "[d48][cmd] Cmd::Result {}x{} 处理 {:.2}ms（build_placed 上传含在内）",
                        img.w,
                        img.h,
                        d48_t.elapsed().as_secs_f64() * 1000.0
                    );
                }
            });
        }
        Cmd::ResultMove {
            rect,
            radius,
            mix,
            gen,
            seq,
        } => {
            STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    if !gen_ok(s, gen) {
                        return;
                    }
                    if !accept_move_seq(&mut s.last_move_seq, seq) {
                        crate::nlog!(
                            "[stack] 丢弃过期 move seq={seq} < last={}（乱序/重放旧位置）",
                            s.last_move_seq
                        );
                        return;
                    }
                    let ur = to_union(rect);
                    let rad = radius.max(0.0);
                    // P1：同一 rect/圆角/模糊混合的重复下发（滚轮末条/复位）不产生
                    // 新画面——不置脏、不推帧（静止期前端重复 flush 不再打 DWM）。
                    let mut changed = match mix {
                        Some(m) => (m.clamp(0.0, 1.0) - s.blur_mix).abs() > f32::EPSILON,
                        None => false,
                    };
                    if let Some(p) = s.result.as_ref().or(s.result_sdr.as_ref()) {
                        changed |= !rect_eq(Some(p.rect), Some(ur))
                            || (p.radius - rad).abs() > f32::EPSILON;
                    }
                    if let Some(p) = s.result.as_mut() {
                        p.rect = ur;
                        p.radius = rad;
                    }
                    // A′：SDR 映射纹理与 raw 同图同位，rect/圆角同步
                    if let Some(p) = s.result_sdr.as_mut() {
                        p.rect = ur;
                        p.radius = rad;
                    }
                    s.last_move_rect = Some(ur);
                    // ③ mix=Some：随收缩动画逐拍推背景模糊混合（None=不改，滚轮/复位）
                    if let Some(m) = mix {
                        s.blur_mix = m.clamp(0.0, 1.0);
                    }
                    // Mix 烘焙跟 rect 动态走（2026-10-28·Bug 2「HDR 预览概率变灰」根治）：
                    // Mix 域选择烘焙在 compose 离屏 ping（用 ResultOffset=放置 rect 原点+scale），
                    // rect 变更（滚轮缩放 / morph 收缩动画逐帧插值）后已烘焙的 SDR/HDR 屏边界
                    // 相对成品图内容偏移 → HDR 屏区域误采 mapped 变灰。此处 rect 已更新，立即
                    // 重烘焙跟上动态 rect（记忆：GPU 离屏烘焙的 per-pixel 域判定须随放置 rect
                    // 重跑）。s.compose 未在位则早退，PSMain 走旧 v1 零影响。
                    recompose(s);
                    if changed {
                        s.mark_dirty();
                    }
                }
            });
        }
        Cmd::ResultSdr(img) => {
            STATE.with(|c| {
                let mut binding = c.borrow_mut();
                let Some(s) = binding.as_mut() else { return };
                let d48_t = std::time::Instant::now();
                let (ur, rad, shape) = match (s.result_sdr.as_ref(), s.result.as_ref()) {
                    (Some(p), _) => (p.rect, p.radius, p.shape),
                    (None, Some(p)) => (p.rect, p.radius, p.shape),
                    (None, None) => {
                        // 成品图还没到（前端覆盖先到）：暂存，随 Cmd::Result 一起挂接，
                        // 否则这次覆盖静默丢失（实机日志：ResultSdr：无现有成品图可挂接）。
                        s.sdr_remap_seq += 1;
                        let seq = s.sdr_remap_seq;
                        s.pending_sdr = Some((seq, img));
                        nlog!(
                            "[hdr-layer] ResultSdr 早于成品图到达 → 暂存（seq={seq}），随 Result 挂接"
                        );
                        return;
                    }
                };
                s.pending_sdr = None; // 成品图已在位：本次直接生效，作废任何暂存
                match build_placed(&s.ctx, &img, ur, rad) {
                    Ok(mut p) => {
                        p.shape = shape;
                        let (d48_pw, d48_ph) = (p.w, p.h);
                        nlog!(
                            "[hdr-layer] ResultSdr 重映射纹理已就位 {}x{}（放置沿用 rect/圆角）",
                            p.w,
                            p.h
                        );
                        s.result_sdr = Some(p);
                        // D3：视图切换的显示域与本次重映射内容**同帧提交**——先应用
                        // 待提交域，再 recompose；这样本次呈现在同一帧用上新域+新内容，
                        // 不会出现「新域+旧 result_sdr（上一次画面）」的中间帧。
                        let (new_domain, domain_changed) =
                            sdr_preview_resolve(s.sdr_preview, s.pending_sdr_preview.take());
                        s.pending_sdr_since = None;
                        if domain_changed {
                            s.sdr_preview = new_domain;
                            nlog!(
                                "[hdr-layer] 域切换与重映射同帧生效：SDR 预览={new_domain}"
                            );
                        }
                        // 刷新（2026-10-19 实机根治）：base 源已换（t3 新映射）→ compose
                        // 立即重跑（ping 重拷 base·Tex_Final 反映新映射）——缺此步 ping
                        // 保持旧 t3 合成结果，PSMain 采 Tex_Final 画面不变（改映射方式/
                        // 部分映射完成均不刷新·「切一下 sdr/hdr 才有」= SetSdrPreview 臂
                        // 的 recompose 才触发重拷）。与 SetSdrPreview 臂同款。
                        recompose(s);
                        // P1：映射源替换 = 画面已变（唯一合成路径推一帧）。
                        s.mark_dirty();
                        if crate::d48_log_on() {
                            crate::nlog!(
                                "[d48][cmd] Cmd::ResultSdr {}x{} 处理 {:.2}ms（含映射纹理上传/重合成排入）",
                                d48_pw,
                                d48_ph,
                                d48_t.elapsed().as_secs_f64() * 1000.0
                            );
                        }
                    }
                    Err(e) => nlog!("[hdr-layer] ResultSdr 纹理构建失败: {e:?}"),
                }
            });
        }
        Cmd::SetAnnoSdrWhite { sdr_white } => {
            // 标注锚定 SDR 白（不变量：标注只 ×anchor）：commands 层装配显示帧时下发；
            // recompose 据此算 anchor（HDR 预览 → white_scale / SDR 预览 → 1.0）——
            // 值变更立即重跑（标注锚定随用户调 SDR 内容亮度滑杆近实时联动）。
            STATE.with(|c| {
                let mut binding = c.borrow_mut();
                let Some(s) = binding.as_mut() else { return };
                // P1：commands 层每次装配显示帧都会下发本命令——值未变时画面不会变，
                // 不置脏（静止期不再因重复下发推帧）。
                let changed = (s.anno_sdr_white - sdr_white).abs() > f32::EPSILON;
                s.anno_sdr_white = sdr_white;
                recompose(s);
                if changed {
                    s.mark_dirty();
                }
            });
        }
        Cmd::Reset(gen) => {
            STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    if !gen_ok(s, gen) {
                        return;
                    }
                    crate::nlog!(
                        "[stack] Reset 前态 stage={} result={}",
                        if s.stage == Stage::Awake { "Awake" } else { "Annotate" },
                        s.result.is_some()
                    );
                    // 压暗载体是 CSDim（不随视觉栈隐藏）。取色胶囊 = WinRT root 上的
                    // 独立 SpriteVisual：Reset 只隐藏并作废内容签名（小 swapchain 保留，
                    // 下次同尺寸直接复用）。
                    let _ = hide_pick_cap(s);
                    s.bg_baked = false;
                    s.stage = Stage::Awake;
                    s.result = None;
                    s.result_sd = None;
                    s.result_sdr = None;
                    // D34 P-3：结果/自由形点列/结果层与背景层缓存作废
                    s.result_dirty = true;
                    s.result_gen = s.result_gen.wrapping_add(1);
                    s.result_free_uv = None;
                    s.free_keep.clear();
                    s.bg_sharp_dirty = true;
                    s.bg_blur_dirty = true;
                    s.pending_sdr = None; // 早到的重映射跨会话不保留（纹理由 Option 析构释放）
                    s.sdr_preview = false; // Bug B：会话收尾清 SDR 预览标志（下会话重新同步）
                    s.pending_sdr_preview = None; // D3：收尾作废未提交的显示域
                    s.pending_sdr_since = None;
                    // D10：复位 = 过渡动画作废（等待方回 false；合成器动画对象随
                    // 下一次起步被替换，视觉上内容已隐藏，无残留）
                    if s.place_anim.as_ref().map(|a| a.compositor).unwrap_or(false) {
                        stop_compositor_place_anims(s);
                    }
                    if let Some(a) = s.place_anim.take() {
                        if let Some(tx) = a.done {
                            let _ = tx.send(false);
                        }
                    }
                    s.recompose_pending = false;
                    // D41：复位清选区/hover 两个 hole 源与 chrome；hover 在 Awake 可重新武装
                    // D52：一并清 hover 亮暗过渡状态（与 clear_hover_state 同口径）。
                    let had_hover_dim_reset = s.hover_dim_w0.take().is_some();
                    s.mask_other_rect = None;
                    if had_hover_dim_reset {
                        s.dim_inited = false;
                    }
                    s.sel_hole = None;
                    s.hover = None;
                    s.hover_anim = None;
                    s.hover_pose = None;
                    s.hover_titles.clear();
                    s.hole_poly.clear();
                    s.hole_rects.clear();
                    s.hole_round = None;
                    s.hole_mode = 0;
                    s.hole = None;
                    s.hole_ver = s.hole_ver.wrapping_add(1);
                    s.last_hole = None;
                    crate::hover::resume();
                    s.dim_inited = false; // 基线失效：下次渲染全屏重建
                    s.dim_dirty = true; // 全屏压暗（§5.1）
                    s.compose = None; // 2.2(e)：会话收尾释放 compose 管线（下会话随 Cmd::Anno 懒重建）
                    s.anno_prev = None; // 2026-10-19：会话收尾清状态签名（防跨会话误去重）
                    s.anno_sdr_white = 80.0; // 问题二：会话收尾复位标注锚定 SDR 白（下会话随装配下发）
                    // P1：复位清掉成品图/洞（dim_inited=false 全屏重建压暗）——画面已变。
                    s.mark_dirty();
                }
            });
        }
        Cmd::PickCap(rect, chip) => {
            // D34 P-2：取色胶囊 = WinRT 小 FP16 swapchain + SpriteVisual（root 顶层）。
            // 命令内直接完成小 surface 的绘制/Present 与 Offset 更新，不触发主内容
            // 帧重合成（P1 静止零 Present 不变）；视觉树/Offset 变更由渲染循环顶部
            // 的消息泵按 DispatcherQueue 批处理落地。
            STATE.with(|c| {
                let mut binding = c.borrow_mut();
                let Some(s) = binding.as_mut() else { return };
                if s.ctx.winrt.is_none() {
                    // 回退 ForHwnd IGNORE 路径没有 WinRT visual 树：胶囊不可用，但
                    // 主内容路径完全不受影响（仅记录一次）。
                    static NO_WINRT: std::sync::Once = std::sync::Once::new();
                    NO_WINRT.call_once(|| {
                        crate::nlog_warn!(
                            "[pick-cap] WinRT Composition 未就绪（回退 ForHwnd IGNORE 路径）：取色胶囊不可用（主体内容不受影响）"
                        );
                    });
                    return;
                }
                match rect {
                    Some(r) => {
                        let ur = to_union(r);
                        if let Err(e) = update_pick_cap(s, ur, chip) {
                            // 创建/渲染/呈现失败（swapchain/surface/DQ 任一环）：不崩溃，
                            // 旧胶囊保持原样、主内容继续；同一进程只记首次失败。
                            static UPDATED_FAILED: std::sync::Once = std::sync::Once::new();
                            UPDATED_FAILED.call_once(|| {
                                crate::nlog_warn!(
                                    "[pick-cap] WinRT 胶囊创建/更新失败（已忽略本次更新，旧胶囊保留、主内容不受影响；后续同类失败不再重复记录）：{e:?}"
                                );
                            });
                        }
                    }
                    None => {
                        let _ = hide_pick_cap(s);
                    }
                }
            });
        }
        Cmd::SetSdrPreview(on) => {
            // Bug B：切显示模式 SDR 预览标志（run_composite 读 → cb.anno[1] → PSMain 采 t3）
            STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    let changed = s.sdr_preview != on;
                    // 域可观测（2026-10-27）：「预览域切换」是成品图整体变灰/变亮的
                    // 直接开关——不带这行时用户报「标记界面意外变灰」只能靠猜。
                    // sdr_preview 由前端按 plan.view 自动下发（H1：视图唯一来源 = plan），
                    // 故 on=true 不等于用户手动切模式，日志必须能区分。
                    // 增益不在切换时在这里应用（B3-b）：唯一合成路径在渲染时取一次
                    // （S1 起唯一合成 cb），值都来自 `core::display::display_gain`。
                    nlog!(
                        "[hdr-layer] SDR 预览={on} result_sdr={}（D3：待重映射到达后与内容同帧提交）",
                        s.result_sdr.is_some()
                    );
                    if changed {
                        // D3：只登记待提交域——不在这里 recompose/置脏！立即改域会用
                        // 旧的 result_sdr（上一档 target 直通纹理）先呈现一帧新域+旧
                        // 内容 = 用户看到「闪一下上一次画面」。待本次切换的
                        // Cmd::ResultSdr 到达时与内容一起提交（那一次才 recompose+置脏）。
                        let next = sdr_preview_pending(s.sdr_preview, on);
                        if s.pending_sdr_preview != next {
                            s.pending_sdr_preview = next;
                            s.pending_sdr_since = Some(std::time::Instant::now());
                        }
                    } else {
                        // 与当前生效域相同（P1：重复下发不置脏；D3：用户切回原域）
                        // → 撤销尚未提交的切换。
                        s.pending_sdr_preview = None;
                        s.pending_sdr_since = None;
                    }
                }
            });
        }
        Cmd::Anno {
            els,
            selected,
            hover,
            disp_scale,
            caret,
            eraser,
        } => {
            STATE.with(|c| {
                let mut binding = c.borrow_mut();
                let Some(s) = binding.as_mut() else { return };
                // 2026-10-19 状态全同去重（用户反馈虚线框抽搐）：静止/无变化帧
                // （悬停微抖/rAF 空转下发的同状态命令）直接跳过——零重绘画面
                // 完全静止；disp_scale 前端已量化 3 位小数·f32 == 比较稳定。
                // caret Some/None = 光标闪烁相位（500ms toggle·签名变即重绘）；
                // eraser = 2.5 橡皮擦指示器（指针移动/半径变化 = 重绘驱动）。
                if let Some((pe, ps, ph, pd, pc, pr)) = &s.anno_prev {
                    if pe == &els
                        && *ps == selected
                        && *ph == hover
                        && *pd == disp_scale
                        && *pc == caret
                        && *pr == eraser
                    {
                        return;
                    }
                }
                s.anno_prev = Some((
                    els.clone(),
                    selected,
                    hover,
                    disp_scale,
                    caret.clone(),
                    eraser.clone(),
                ));
                s.anno_els = els;
                s.anno_sel = selected;
                s.anno_hover = hover;
                s.anno_disp_scale = disp_scale;
                s.anno_caret = caret;
                s.anno_eraser = eraser;
                // P1：签名变了 = 标注层内容真的变了（去重早退在上面，不会到这里）→
                // 置脏推帧（clip 子树下由 recompose/重烘 Commit 生效）。
                s.mark_dirty();
                // 靶尺寸 = 成品图纹理尺寸（无成品图/非法尺寸则不建·t5 不绑）
                let (rw, rh) = match s.result.as_ref() {
                    Some(p) if p.w > 0 && p.h > 0 => (p.w as u32, p.h as u32),
                    _ => {
                        s.anno = None;
                        s.compose = None;
                        s.mosaic_n = 0;
                        return;
                    }
                };
                // 2.2(e)：马赛克块化数据纹理上传（rect+block → t6·PSMain uv 量化用）。
                // compose 路径（slot5=Tex_Final）不读 t6；上传保留作 compose 未就位时
                // 旧 v1 路径兜底（Anno.x=1）。el 坐标即成品图本地像素；block=
                // max(4,floor(strokeWidth))（同 render.ts）；每马赛克 2 float4
                // （[x0,y0,x1,y1] + [block,0,0,0]）。借用安全：先 collect 成 owned
                // Vec 再写 mosaic_n / 借 ctx 上传，无字段间冲突。
                let mosaic_rects: Vec<[f32; 4]> = s
                    .anno_els
                    .iter()
                    .filter(|e| e.kind == "mosaic")
                    .take(MOSAIC_MAX)
                    .flat_map(|e| {
                        let block = e.stroke_width.floor().max(4.0);
                        [[e.x, e.y, e.x + e.w, e.y + e.h], [block, 0.0, 0.0, 0.0]]
                    })
                    .collect();
                s.mosaic_n = (mosaic_rects.len() / 2) as u32;
                // 2.3 性能（2026-10-19 缩放卡顿）：compose 路径（slot5=Tex_Final）不读
                // t6——compose 就位后跳过上传（每帧 GPU 上传浪费）；未就位时保留
                // 旧 v1 路径（Anno.x=1）兜底。
                if s.compose.is_none() {
                    if let Err(e) = unsafe { upload_mosaic(&s.ctx, &mosaic_rects) } {
                        crate::nlog_warn!("[hdr-layer] ⚠ 马赛克数据纹理上传失败（t6 保持上一帧）：{e:?}");
                    }
                }
                // 尺寸变化才重建（同尺寸复用·仅重绘）——anno 靶（Tex_Anno）与 compose
                // 管线（ping/pong=Tex_Final）同尺寸同重建条件。
                let need_rebuild = match s.anno.as_ref() {
                    Some(a) => a.size() != (rw, rh),
                    None => true,
                };
                if need_rebuild {
                    // 先构建（不可变借 ctx）再赋值，避免借用冲突
                    let built = unsafe { AnnoTarget::new(&s.ctx.device, &s.ctx.ctx, rw, rh) };
                    match built {
                        Ok(a) => s.anno = Some(a),
                        Err(e) => {
                            crate::nlog_err!("[hdr-layer] ⚠ 标注靶构建失败（t5 不绑·前端 Canvas 兜底）：{e:?}");
                            s.anno = None;
                            return;
                        }
                    }
                }
                // 2.2(e)：compose 全量重跑（管线惰性建/尺寸变重建 + base 无条件重拷 +
                // 切片循环 + UI 覆盖；失败 → 旧 v1 t5/t6 兜底）——见 recompose。
                recompose(s);
            });
        }
    }
    false
}

/// 压暗 + 模糊链（标注期背景，一次性）：A → dim(hole=None) → B →
/// 1/4 降采样 → box blur×3 → 终点 small1（composite Annotate 背景读 small1）。
/// ⚠ 历史缺陷（2026-09-06 修复）：原循环 3 轮 ping-pong = 6 次 blur，终点落在
/// small0（small1 只有 5 次 blur 的中间值）——改为固定 3 次、末次写 small1。
fn run_dim_blur_chain(s: &mut LayerState) -> Result<()> {
    // 批9 测量打点（2026-10-19·级别 2026-10-20 修正 DEBUG→INFO）：一次性链提交
    // 耗时（GPU 空闲时提交≈执行·量级判断够用）——>10ms 才落痕，常态零刷屏（if
    // 门控·同 3.7d 帧耗时先例）。⚠ 原 nlog_debug!（DEBUG 默认滤除·NAHIDA_LOG=
    // debug 才放行）→ 即使 >10ms 异常也不落盘、测量形同虚设；改 nlog!（INFO）
    // 后默认级别即可采集，if 门控保证常态零刷屏。
    let t0 = std::time::Instant::now();
    unsafe {
        run_dim_cs(
            &s.ctx,
            None,
            s.dim_mix,
            DimMaskPass {
                mask: None,
                mask2: None,
                weight: 1.0,
                mask_srv: &s.ctx.mask_srv,
                mask2_srv: &s.ctx.mask2_srv,
            },
        );
        s.dim_inited = true; // 全屏重写完成，基线有效（None 全屏态）
        s.last_hole = None; // 全屏压暗已成（标注期基线），清增量基线防陈旧
        run_downsample(&s.ctx); // → small0
        // 3 次 5×5 box blur，末次写 small1（与 composite 读端一致）
        run_blur(&s.ctx, &s.ctx.small0_srv.clone(), &s.ctx.small1_uav.clone());
        run_blur(&s.ctx, &s.ctx.small1_srv.clone(), &s.ctx.small0_uav.clone());
        run_blur(&s.ctx, &s.ctx.small0_srv.clone(), &s.ctx.small1_uav.clone());
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    if ms > 10.0 {
        nlog!(
            "[hdr-layer] dim+blur 链提交耗时 {ms:.1}ms > 10ms（并集 {}x{}）",
            s.ctx.w,
            s.ctx.h
        );
    }
    Ok(())
}

// ============================== D3D 构建 ==============================

/// WinRT Composition 呈现链（D34 P-1）：已有 ForComposition PREMULTIPLIED swapchain →
/// `ICompositorInterop::CreateCompositionSurfaceForSwapChain` →
/// `CompositionSurfaceBrush` → `SpriteVisual`（Size=并集物理尺寸、Offset=(0,0)）→
/// root `ContainerVisual`（RelativeSizeAdjustment 1.0）→
/// `ICompositorDesktopInterop::CreateDesktopWindowTarget(hwnd, topmost=true)`。
/// 任一环失败时局部 WinRT 对象（target/root/sprite/surface/brush）全部 drop，
/// 由调用方回退旧 ForHwnd IGNORE 路径；同一 HWND 不会同时存在 WinRT target 与
/// ForHwnd 交换链两套呈现。注意：本函数前不得对该 HWND 做 ForHwnd 交换链探针——spike
/// 实测先建一次 ForHwnd 交换链会让随后的 DesktopWindowTarget 内容不可见。
unsafe fn create_winrt_presentation(
    compositor: &Compositor,
    hwnd: HWND,
    width: u32,
    height: u32,
    sc1: &IDXGISwapChain1,
) -> Result<WinComp> {
    let desktop: ICompositorDesktopInterop = compositor.cast()?;
    // topmost=true：visual 内容画在窗口非客户区之上（NOREDIRECTIONBITMAP 下必须
    // true，否则内容不可见——微软文档语义）。
    let target = desktop.CreateDesktopWindowTarget(hwnd, true)?;
    let root = compositor.CreateContainerVisual()?;
    root.SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))?;
    target.SetRoot(&root)?;

    let interop: ICompositorInterop = compositor.cast()?;
    let surface = interop.CreateCompositionSurfaceForSwapChain(sc1)?;
    let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
    let sprite = compositor.CreateSpriteVisual()?;
    // Composition 单位 = 物理像素（spike 实测不随 DPI 缩放）：整帧交换链 1:1 铺满
    // 窗口，Offset (0,0)（与 WinRT root 下整帧内容 SpriteVisual 的放置一致）。
    sprite.SetSize(Vector2::new(width as f32, height as f32))?;
    sprite.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
    sprite.SetBrush(&brush)?;
    root.Children()?.InsertAtTop(&sprite)?;
    Ok(WinComp {
        brush,
        surface,
        content: sprite,
        blur: None,
        result: None,
        reveal_window: None,
        border: None,
        cheap: None,
        split: false,
        root,
        target,
        compositor: compositor.clone(),
    })
}

// ============================== D34 P-3：内容层拆分 ==============================

/// 线性 scRGB 颜色分量 → 8-bit sRGB（CompositionColorBrush 的 Color 是 sRGB 8-bit，
/// DWM 自动按 SDR 白提升：白 #ffffff 读回 = SDR白/80，与 PSMain `border_rgb×anchor`
/// 同义；由 `edge_hint::BORDER_COLOR_LINEAR` 单一真源换算，不写第二份颜色字面量）。
fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// 自由形闭合多边形外扩（屏幕 px，miter 近似）：PSMain 成品图边框环覆盖
/// `d∈[-0.5, hw+0.5]`（以形状边界为 d=0、外为正；3px 环整体外移 1.5px），而
/// CompositionShape 描边居中——把中心线外扩 1.5px 即与旧外扩 3px 语义对齐
/// （round2/round3 spike 结论）。`pts` 为屏幕坐标（y 向下），按有向面积定外法线方向。
fn offset_closed_polygon(pts: &[[f32; 2]], d: f32) -> Vec<[f32; 2]> {
    // 去掉连续重复点与首尾重复（前端点列可能自带闭合点 / 细分偶有重合点）
    let mut clean: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
    for p in pts {
        if let Some(last) = clean.last() {
            if (last[0] - p[0]).abs() < 1e-6 && (last[1] - p[1]).abs() < 1e-6 {
                continue;
            }
        }
        clean.push(*p);
    }
    if clean.len() > 1 {
        let a = clean[0];
        let b = clean[clean.len() - 1];
        if (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6 {
            clean.pop();
        }
    }
    let pts = clean.as_slice();
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    let mut area = 0.0f32;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        area += a[0] * b[1] - b[0] * a[1];
    }
    let orient = if area >= 0.0 { 1.0 } else { -1.0 };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let p0 = pts[(i + n - 1) % n];
        let p1 = pts[i];
        let p2 = pts[(i + 1) % n];
        let norm = |a: [f32; 2], b: [f32; 2]| -> [f32; 2] {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l = (dx * dx + dy * dy).sqrt();
            if l > 1e-6 {
                [dx / l, dy / l]
            } else {
                [0.0, 0.0]
            }
        };
        let e1 = norm(p0, p1);
        let e2 = norm(p1, p2);
        // 外法线（y 向下坐标下按有向面积定方向）：(dy, -dx) * orient
        let n1 = [e1[1] * orient, -e1[0] * orient];
        let n2 = [e2[1] * orient, -e2[0] * orient];
        let (mut nx, mut ny) = (n1[0] + n2[0], n1[1] + n2[1]);
        let nl = (nx * nx + ny * ny).sqrt();
        if nl > 1e-4 {
            nx /= nl;
            ny /= nl;
        } else {
            nx = n1[0];
            ny = n1[1];
        }
        // miter：d / cos(半角)；凹角/极尖处封顶 2d（防尖刺爆炸）
        let cos = (nx * n1[0] + ny * n1[1]).max(0.5);
        let len = d / cos;
        out.push([p1[0] + nx * len, p1[1] + ny * len]);
    }
    out
}

/// D2D 路径几何的 WinRT `IGeometrySource2D` 包装（同 spike round2/3 的 GeoSource）。
#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct GeoSource {
    geom: ID2D1Geometry,
}

impl IGeometrySource2D_Impl for GeoSource_Impl {}

impl IGeometrySource2DInterop_Impl for GeoSource_Impl {
    fn GetGeometry(&self) -> Result<ID2D1Geometry> {
        Ok(self.geom.clone())
    }
    fn TryGetGeometryUsingFactory(
        &self,
        _factory: windows::core::Ref<'_, ID2D1Factory>,
    ) -> Result<ID2D1Geometry> {
        Ok(self.geom.clone())
    }
}

/// 闭合多边形（屏幕物理像素）→ D2D ID2D1PathGeometry → CompositionPath。
/// 返回源对象由调用方保活（CompositionPath/PathGeometry 生命周期内）。
unsafe fn make_composition_path(
    factory: &ID2D1Factory,
    pts: &[[f32; 2]],
) -> Result<(CompositionPath, IGeometrySource2D)> {
    if pts.len() < 3 {
        return Err(Error::new(E_FAIL, "polygon needs >= 3 points"));
    }
    let path: ID2D1PathGeometry = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.SetFillMode(D2D1_FILL_MODE_WINDING);
    sink.BeginFigure(Vector2::new(pts[0][0], pts[0][1]), D2D1_FIGURE_BEGIN_FILLED);
    for p in &pts[1..] {
        sink.AddLine(Vector2::new(p[0], p[1]));
    }
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    let geom: ID2D1Geometry = path.cast()?;
    let source: IGeometrySource2D = GeoSource { geom }.into();
    let comp_path = CompositionPath::Create(&source)?;
    Ok((comp_path, source))
}

/// D34 P-3：构建三张分层内容源对象（不插入 root；插入与失败清理见调用方）。
/// 任一环失败返回 Err，由 build_context 记录并保持 `split=false`（整帧 PSMain
/// 单 surface = P-1 行为，画面语义不变）。
unsafe fn create_split_layers(
    compositor: &Compositor,
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(BlurLayer, ResultView, BorderView, CheapBorder)> {
    // 1) bg blur：全窗独立 FP16 surface + SpriteVisual（opacity 初始 0）
    let blur_sc = create_comp_swapchain(device, width, height)?;
    let blur_sc1: IDXGISwapChain1 = blur_sc.cast()?;
    let interop: ICompositorInterop = compositor.cast()?;
    let blur_surface = interop.CreateCompositionSurfaceForSwapChain(&blur_sc1)?;
    let blur_brush = compositor.CreateSurfaceBrushWithSurface(&blur_surface)?;
    let blur_sprite = compositor.CreateSpriteVisual()?;
    blur_sprite.SetSize(Vector2::new(width as f32, height as f32))?;
    blur_sprite.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
    blur_sprite.SetBrush(&blur_brush)?;
    blur_sprite.SetOpacity(0.0)?;
    let blur = BlurLayer {
        swapchain: blur_sc,
        surface: blur_surface,
        brush: blur_brush,
        sprite: blur_sprite,
        opacity: 0.0,
    };
    // 2) 结果层：sprite 常驻（固定 z 序），隐藏无 brush，等 Cmd::Result 建 surface
    let result_sprite = compositor.CreateSpriteVisual()?;
    result_sprite.SetSize(Vector2::new(0.0, 0.0))?;
    result_sprite.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
    result_sprite.SetIsVisible(false)?;
    let result = ResultView {
        sprite: result_sprite,
        surf: None,
        offset: (0.0, 0.0),
        size: (0.0, 0.0),
        visible: false,
    };

    // 3) 成品图边框：ShapeVisual（整窗尺寸，防描边裁剪）+ rect/ellipse/path 三几何
    let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
    let border_color = edge_hint::BORDER_COLOR_LINEAR;
    let border_srgb = Color {
        A: 255,
        R: linear_to_srgb_u8(border_color[0]),
        G: linear_to_srgb_u8(border_color[1]),
        B: linear_to_srgb_u8(border_color[2]),
    };
    let color_brush = compositor.CreateColorBrushWithColor(border_srgb)?;
    let rect_geo = compositor.CreateRoundedRectangleGeometry()?;
    rect_geo.SetSize(Vector2::new(1.0, 1.0))?;
    rect_geo.SetCornerRadius(Vector2::new(0.0, 0.0))?;
    let ell_geo = compositor.CreateEllipseGeometry()?;
    ell_geo.SetCenter(Vector2::new(0.5, 0.5))?;
    ell_geo.SetRadius(Vector2::new(0.5, 0.5))?;
    let path_geo = compositor.CreatePathGeometry()?;
    let shape = compositor.CreateSpriteShapeWithGeometry(&rect_geo)?;
    shape.SetStrokeBrush(&color_brush)?;
    shape.SetStrokeThickness(edge_hint::BORDER_WIDTH_PX)?;
    shape.SetStrokeLineJoin(CompositionStrokeLineJoin::Round)?;
    shape.SetStrokeStartCap(CompositionStrokeCap::Round)?;
    shape.SetStrokeEndCap(CompositionStrokeCap::Round)?;
    shape.SetIsStrokeNonScaling(true)?;
    let visual = compositor.CreateShapeVisual()?;
    // 整窗尺寸（绝不设成 bbox：ShapeVisual.Size 会裁剪描边——spike round2 实测）
    visual.SetSize(Vector2::new(width as f32, height as f32))?;
    visual.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
    visual.Shapes()?.Append(&shape)?;
    visual.SetIsVisible(false)?;
    let border = BorderView {
        visual,
        shape,
        rect_geo,
        ell_geo,
        path_geo,
        color_brush,
        factory: factory.clone(),
        kind: 1,
        visible: false,
        last_sig: None,
        path_keep: None,
        anim_path_end: None,
    };

    // 4) D51：矩形缩放过渡的廉价边框层（初始隐藏；半径/位姿在过渡起步时设置）。
    let cheap = create_cheap_border(compositor, factory.clone(), border_srgb)?;
    Ok((blur, result, border, cheap))
}

/// 矩形选区 Clip 模式的四条虚线边（初始隐藏；只在 Clip 模式显示）。
unsafe fn create_reveal_border(compositor: &Compositor, color: Color) -> Result<RevealBorder> {
    // 四边的可视化尺寸比选区向外多扩 HOVER_WIDTH_PX（几何常量，不随悬停变）：
    // 虚线相位起点仍是选区左上角（渐变起点偏移同样的量），粗细变化不移动虚线相位。
    let margin = edge_hint::HOVER_WIDTH_PX;
    let mk_brush = |vertical: bool| -> Result<CompositionLinearGradientBrush> {
        let b = compositor.CreateLinearGradientBrush()?;
        b.SetMappingMode(CompositionMappingMode::Absolute)?;
        b.SetExtendMode(CompositionGradientExtendMode::Wrap)?;
        if vertical {
            b.SetStartPoint(Vector2::new(0.0, margin))?;
            b.SetEndPoint(Vector2::new(0.0, margin + edge_hint::DASH_PERIOD_PX))?;
        } else {
            b.SetStartPoint(Vector2::new(margin, 0.0))?;
            b.SetEndPoint(Vector2::new(margin + edge_hint::DASH_PERIOD_PX, 0.0))?;
        }
        let stops = b.ColorStops()?;
        let on = color;
        let off = Color {
            A: 0,
            R: color.R,
            G: color.G,
            B: color.B,
        };
        let d = edge_hint::DASH_ON_PX / edge_hint::DASH_PERIOD_PX;
        for (pos, c) in [(0.0f32, on), (d, on), (d + 0.0001, off), (1.0, off)] {
            let st = compositor.CreateColorGradientStopWithOffsetAndColor(pos, c)?;
            stops.Append(&st)?;
        }
        Ok(b)
    };
    let brushes = [
        mk_brush(false)?,
        mk_brush(false)?,
        mk_brush(true)?,
        mk_brush(true)?,
    ];
    let mut edges = Vec::with_capacity(4);
    for (i, b) in brushes.iter().enumerate() {
        let sp = compositor.CreateSpriteVisual()?;
        let (w, h) = if i < 2 {
            (1.0, edge_hint::BORDER_WIDTH_PX)
        } else {
            (edge_hint::BORDER_WIDTH_PX, 1.0)
        };
        sp.SetSize(Vector2::new(w, h))?;
        sp.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
        sp.SetBrush(b)?;
        sp.SetOpacity(edge_hint::BORDER_ALPHA)?;
        sp.SetIsVisible(false)?;
        edges.push(sp);
    }
    Ok(RevealBorder {
        edges: [edges.remove(0), edges.remove(0), edges.remove(0), edges.remove(0)],
        brushes,
        hover: [false; 4],
    })
}

/// Awake 矩形选区亮框窗口的窗口类/窗口过程：点击穿透（HTTRANSPARENT）+ 不抢焦点。
const REVEAL_CLASS_NAME: PCWSTR = w!("nahida_hdr_reveal");
static REVEAL_CLASS_ONCE: Once = Once::new();

unsafe extern "system" fn reveal_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 创建 Awake 矩形选区用的独立亮框窗口：小 top-level 窗口（owner = 主 overlay），
/// 自己的 WinRT DesktopWindowTarget（同一 Compositor），内含 frame 小视觉（冻结帧
/// 1:1 采样，Stretch=None + 负 Offset）与四条虚线边。初始隐藏，进入选区编辑态才显示。
unsafe fn create_reveal_window(
    compositor: &Compositor,
    owner: HWND,
    blur_surface: &ICompositionSurface,
    device: &ID3D11Device,
) -> Result<RevealWindow> {
    let hinst = GetModuleHandleW(None)?;
    REVEAL_CLASS_ONCE.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(reveal_wndproc),
            hInstance: hinst.into(),
            lpszClassName: REVEAL_CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
    let exstyle = WS_EX_TRANSPARENT
        | WS_EX_TOOLWINDOW
        | WS_EX_NOACTIVATE
        | WS_EX_NOREDIRECTIONBITMAP;
    let hwnd = CreateWindowExW(
        exstyle,
        REVEAL_CLASS_NAME,
        w!(""),
        WS_POPUP,
        0,
        0,
        1,
        1,
        Some(owner),
        None,
        Some(hinst.into()),
        None,
    )?;
    crate::window_manager::exclude_from_capture(hwnd.0 as isize);
    let desktop: ICompositorDesktopInterop = compositor.cast()?;
    let target = desktop.CreateDesktopWindowTarget(hwnd, false)?;
    let root = compositor.CreateContainerVisual()?;
    target.SetRoot(&root)?;
    let frame_brush = compositor.CreateSurfaceBrushWithSurface(blur_surface)?;
    frame_brush.SetStretch(CompositionStretch::None)?;
    frame_brush.SetHorizontalAlignmentRatio(0.0)?;
    frame_brush.SetVerticalAlignmentRatio(0.0)?;
    frame_brush.SetOffset(Vector2::new(0.0, 0.0))?;
    let frame = compositor.CreateSpriteVisual()?;
    frame.SetSize(Vector2::new(0.0, 0.0))?;
    frame.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
    frame.SetBrush(&frame_brush)?;
    frame.SetIsVisible(false)?;
    root.Children()?.InsertAtTop(&frame)?;
    let bc = edge_hint::BORDER_COLOR_LINEAR;
    let srgb = Color {
        A: 255,
        R: linear_to_srgb_u8(bc[0]),
        G: linear_to_srgb_u8(bc[1]),
        B: linear_to_srgb_u8(bc[2]),
    };
    let border = create_reveal_border(compositor, srgb)?;
    for sp in border.edges.iter() {
        root.Children()?.InsertAtTop(sp)?;
    }
    // 0.1.17：椭圆/自由形的亮框——几何裁剪 + 轮廓虚线（矩形走上面的四条渐变边）。
    let shape_factory: ID2D1Factory =
        D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
    let shape_color = compositor.CreateColorBrushWithColor(srgb)?;
    let shape_clip = compositor.CreateGeometricClip()?;
    let clip_ellipse = compositor.CreateEllipseGeometry()?;
    let clip_path = compositor.CreatePathGeometry()?;
    let shape_ellipse = compositor.CreateEllipseGeometry()?;
    let shape_path = compositor.CreatePathGeometry()?;
    let shape_stroke = compositor.CreateSpriteShape()?;
    shape_stroke.SetStrokeBrush(&shape_color)?;
    shape_stroke.SetStrokeThickness(edge_hint::BORDER_WIDTH_PX)?;
    shape_stroke.SetStrokeLineJoin(CompositionStrokeLineJoin::Round)?;
    shape_stroke.SetStrokeStartCap(CompositionStrokeCap::Flat)?;
    shape_stroke.SetStrokeEndCap(CompositionStrokeCap::Flat)?;
    shape_stroke.SetStrokeDashCap(CompositionStrokeCap::Flat)?;
    shape_stroke.SetStrokeMiterLimit(4.0)?;
    shape_stroke.SetIsStrokeNonScaling(true)?;
    // StrokeDashArray 数值单位 = 线宽倍数：按当前线宽换算，保证实际虚线段长恒为 px。
    let dashes = shape_stroke.StrokeDashArray()?;
    dashes.Append(edge_hint::DASH_ON_PX / edge_hint::BORDER_WIDTH_PX)?;
    dashes.Append(
        (edge_hint::DASH_PERIOD_PX - edge_hint::DASH_ON_PX) / edge_hint::BORDER_WIDTH_PX,
    )?;
    let shape_visual = compositor.CreateShapeVisual()?;
    shape_visual.SetSize(Vector2::new(0.0, 0.0))?;
    shape_visual.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
    shape_visual.Shapes()?.Append(&shape_stroke)?;
    shape_visual.SetIsVisible(false)?;
    root.Children()?.InsertAtTop(&shape_visual)?;
    // 0.1.16：原生尺寸标签——小 BGRA8 sRGB swapchain，D2D/DirectWrite 胶囊文本。
    let label_swap = create_label_swapchain(device, LABEL_TEX_W, LABEL_TEX_H)?;
    let label_tex = create_label_texture(device, LABEL_TEX_W, LABEL_TEX_H)?;
    let label_sc1: IDXGISwapChain1 = label_swap.cast()?;
    let interop: ICompositorInterop = compositor.cast()?;
    let label_surface = interop.CreateCompositionSurfaceForSwapChain(&label_sc1)?;
    let label_brush = compositor.CreateSurfaceBrushWithSurface(&label_surface)?;
    label_brush.SetStretch(CompositionStretch::None)?;
    label_brush.SetHorizontalAlignmentRatio(0.0)?;
    label_brush.SetVerticalAlignmentRatio(0.0)?;
    label_brush.SetOffset(Vector2::new(0.0, 0.0))?;
    let label_sprite = compositor.CreateSpriteVisual()?;
    label_sprite.SetSize(Vector2::new(0.0, 0.0))?;
    label_sprite.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
    label_sprite.SetBrush(&label_brush)?;
    label_sprite.SetIsVisible(false)?;
    root.Children()?.InsertAtTop(&label_sprite)?;
    let label_renderer = crate::hdr_chrome::TitleRenderer::new(device)?;
    Ok(RevealWindow {
        hwnd,
        target,
        root,
        frame,
        frame_brush,
        border,
        label_swap,
        label_tex,
        label_surface,
        label_brush,
        label_sprite,
        label_renderer,
        label_text: String::new(),
        label_w: 0.0,
        label_h: 0.0,
        shape_clip,
        clip_ellipse,
        clip_path,
        clip_kind: 0,
        shape_visual,
        shape_stroke,
        shape_ellipse,
        shape_path,
        clip_path_keep: None,
        shape_path_keep: None,
        shape_factory,
        shape_color,
        shape_sig: None,
        visible: false,
    })
}

/// D51：创建廉价边框层（4 边 sprite + 4 角实心弧角 ShapeVisual，全部初始隐藏）。
/// 边用 ColorBrush 固定厚度（水平 Size=(1,3)/垂直 Size=(3,1)，运行时只沿长度 1D Scale）；
/// 角用 CompositionPathGeometry 填充色刷（几何在过渡起步按终态半径 R 构建，运行期只
/// Offset 平移）。与现边框共用同一 sRGB 颜色值 → DWM 同样自动 SDR 白锚定。
unsafe fn create_cheap_border(
    compositor: &Compositor,
    factory: ID2D1Factory,
    color: Color,
) -> Result<CheapBorder> {
    let color_brush = compositor.CreateColorBrushWithColor(color)?;
    let mk_edge = |horizontal: bool| -> Result<SpriteVisual> {
        let sp = compositor.CreateSpriteVisual()?;
        let (w, h) = if horizontal { (1.0, 3.0) } else { (3.0, 1.0) };
        sp.SetSize(Vector2::new(w, h))?;
        sp.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
        sp.SetBrush(&color_brush)?;
        sp.SetIsVisible(false)?;
        Ok(sp)
    };
    let edges = [mk_edge(true)?, mk_edge(true)?, mk_edge(false)?, mk_edge(false)?];
    let mk_corner = || -> Result<(ShapeVisual, CompositionPathGeometry)> {
        let geo = compositor.CreatePathGeometry()?;
        let shape = compositor.CreateSpriteShapeWithGeometry(&geo)?;
        shape.SetFillBrush(&color_brush)?;
        let visual = compositor.CreateShapeVisual()?;
        visual.SetSize(Vector2::new(1.0, 1.0))?;
        visual.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
        visual.Shapes()?.Append(&shape)?;
        visual.SetIsVisible(false)?;
        Ok((visual, geo))
    };
    let (c0, g0) = mk_corner()?;
    let (c1, g1) = mk_corner()?;
    let (c2, g2) = mk_corner()?;
    let (c3, g3) = mk_corner()?;
    Ok(CheapBorder {
        edges,
        corners: [c0, c1, c2, c3],
        corner_geos: [g0, g1, g2, g3],
        corner_sources: Vec::new(),
        segs: Vec::new(),
        dots: Vec::new(),
        dot_geos: Vec::new(),
        dot_shapes: Vec::new(),
        active_segs: 0,
        active_dots: 0,
        color_brush,
        factory,
        radius_q: None,
        visible: false,
    })
}

/// D51：按终态圆角半径 R 重建 4 个弧角几何（静态；仅半径变化时重建）。本地 box
/// [0,R+3]²；实心四分之一圆环（内 R 外 R+3）。ShapeVisual 略放大 2px 防 AA 被裁。
unsafe fn cheap_border_set_radius(cb: &mut CheapBorder, radius: f32) -> Result<()> {
    let r = radius.max(0.0);
    let rq = (r * 1024.0).round() as i32;
    if cb.radius_q == Some(rq) {
        return Ok(());
    }
    let s = r + 3.0;
    let mut keep: Vec<(CompositionPath, IGeometrySource2D)> = Vec::with_capacity(4);
    for i in 0..4 {
        let pts = quarter_ring_points(i, r, 16);
        let (path, src) = make_composition_path(&cb.factory, &pts)?;
        cb.corner_geos[i].SetPath(&path)?;
        cb.corners[i].SetSize(Vector2::new(s + 2.0, s + 2.0))?;
        keep.push((path, src));
    }
    cb.corner_sources = keep;
    cb.radius_q = Some(rq);
    Ok(())
}

/// D51：设置廉价边框静态/起点位姿（4 边 Offset+长度 Scale、4 角 Offset，全部可见）。
fn cheap_border_set_pose(
    cb: &mut CheapBorder,
    edges: &[[f32; 4]; 4],
    corners: &[[f32; 2]; 4],
) -> Result<()> {
    for (i, e) in edges.iter().enumerate() {
        cb.edges[i].SetOffset(Vector3::new(e[0], e[1], 0.0))?;
        let sc = if i < 2 {
            Vector3::new(e[2], 1.0, 1.0)
        } else {
            Vector3::new(1.0, e[3], 1.0)
        };
        cb.edges[i].SetScale(sc)?;
        cb.edges[i].SetIsVisible(true)?;
    }
    for (i, c) in corners.iter().enumerate() {
        cb.corners[i].SetOffset(Vector3::new(c[0], c[1], 0.0))?;
        cb.corners[i].SetIsVisible(true)?;
    }
    cb.visible = true;
    Ok(())
}

/// D51：为廉价边框发起同一 380ms 时间线的变换动画（4 边 Offset+1D Scale、4 角
/// Offset）。只改 Transform/一维 Scale，不触发任何 ShapeVisual 几何/尺寸动画。
fn cheap_border_animate(
    cb: &CheapBorder,
    compositor: &Compositor,
    easing: &CompositionEasingFunction,
    dur: TimeSpan,
    edges1: &[[f32; 4]; 4],
    corners1: &[[f32; 2]; 4],
) -> Result<u32> {
    let mut tracks = 0u32;
    for (i, e) in edges1.iter().enumerate() {
        let off = compositor.CreateVector3KeyFrameAnimation()?;
        off.InsertKeyFrameWithEasingFunction(1.0, Vector3::new(e[0], e[1], 0.0), easing)?;
        off.SetDuration(dur)?;
        cb.edges[i].StartAnimation(&HSTRING::from("Offset"), &off)?;
        tracks += 1;
        let sc = if i < 2 {
            Vector3::new(e[2], 1.0, 1.0)
        } else {
            Vector3::new(1.0, e[3], 1.0)
        };
        let scl = compositor.CreateVector3KeyFrameAnimation()?;
        scl.InsertKeyFrameWithEasingFunction(1.0, sc, easing)?;
        scl.SetDuration(dur)?;
        cb.edges[i].StartAnimation(&HSTRING::from("Scale"), &scl)?;
        tracks += 1;
    }
    for (i, c) in corners1.iter().enumerate() {
        let off = compositor.CreateVector3KeyFrameAnimation()?;
        off.InsertKeyFrameWithEasingFunction(1.0, Vector3::new(c[0], c[1], 0.0), easing)?;
        off.SetDuration(dur)?;
        cb.corners[i].StartAnimation(&HSTRING::from("Offset"), &off)?;
        tracks += 1;
    }
    Ok(tracks)
}

/// D53：按需扩展椭圆/自由形段精灵池（基础 Size=(1,3) 水平，ColorBrush 同源；
/// 新精灵插到 root 顶层——过渡期取色胶囊隐藏，z 序仍在 result/border 之上）。
fn cheap_border_ensure_segs(
    cb: &mut CheapBorder,
    compositor: &Compositor,
    root: &ContainerVisual,
    n: usize,
) -> Result<()> {
    if cb.segs.len() >= n {
        return Ok(());
    }
    let children = root.Children()?;
    let brush = cb.color_brush.clone();
    while cb.segs.len() < n {
        let sp = compositor.CreateSpriteVisual()?;
        sp.SetSize(Vector2::new(1.0, 3.0))?;
        sp.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
        sp.SetBrush(&brush)?;
        sp.SetIsVisible(false)?;
        children.InsertAtTop(&sp)?;
        cb.segs.push(sp);
    }
    Ok(())
}

/// D53：按需扩展自由形顶点圆角连接点池（固定半径 1.5 实心圆 ShapeVisual，
/// 几何静态、仅 Offset 平移）。与 D51 弧角同构，不触发几何/尺寸动画。
fn cheap_border_ensure_dots(
    cb: &mut CheapBorder,
    compositor: &Compositor,
    root: &ContainerVisual,
    n: usize,
) -> Result<()> {
    if cb.dots.len() >= n {
        return Ok(());
    }
    let children = root.Children()?;
    let brush = cb.color_brush.clone();
    while cb.dots.len() < n {
        let geo = compositor.CreateEllipseGeometry()?;
        geo.SetCenter(Vector2::new(1.5, 1.5))?;
        geo.SetRadius(Vector2::new(1.5, 1.5))?;
        let shape = compositor.CreateSpriteShapeWithGeometry(&geo)?;
        shape.SetFillBrush(&brush)?;
        let visual = compositor.CreateShapeVisual()?;
        visual.SetSize(Vector2::new(3.0, 3.0))?;
        visual.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
        visual.Shapes()?.Append(&shape)?;
        visual.SetIsVisible(false)?;
        children.InsertAtTop(&visual)?;
        cb.dots.push(visual);
        cb.dot_geos.push(geo);
        cb.dot_shapes.push(shape);
    }
    Ok(())
}

/// D53：设置椭圆/自由形廉价边框起点位姿（段：静态旋转角 + Offset + 长度 1D Scale；
/// 连接点：Offset）。只写变换属性，不改几何/尺寸。
fn cheap_border_set_ring_pose(
    cb: &mut CheapBorder,
    compositor: &Compositor,
    root: &ContainerVisual,
    frame: &CheapFrame,
) -> Result<()> {
    let CheapFrame::Ring {
        shape,
        segs,
        dots0,
        ..
    } = frame
    else {
        return Ok(());
    };
    cheap_border_hide(cb);
    cheap_border_ensure_segs(cb, compositor, root, segs.len())?;
    for (i, s) in segs.iter().enumerate() {
        let sp = &cb.segs[i];
        sp.SetRotationAngleInDegrees(s.angle_deg)?;
        sp.SetOffset(Vector3::new(s.off0[0], s.off0[1], 0.0))?;
        sp.SetScale(Vector3::new(s.len0, 1.0, 1.0))?;
        sp.SetIsVisible(true)?;
    }
    let with_dots = *shape == 2 && !dots0.is_empty();
    if with_dots {
        cheap_border_ensure_dots(cb, compositor, root, dots0.len())?;
        for (i, d) in dots0.iter().enumerate() {
            let v = &cb.dots[i];
            v.SetOffset(Vector3::new(d[0] - 1.5, d[1] - 1.5, 0.0))?;
            v.SetIsVisible(true)?;
        }
    }
    cb.active_segs = segs.len();
    cb.active_dots = if with_dots { dots0.len() } else { 0 };
    cb.visible = true;
    Ok(())
}

/// D53：为椭圆/自由形廉价边框发起同一时间线的变换动画（段 Offset+1D Scale、
/// 连接点 Offset；与 D51 矩形同缓动/同时长）。静态旋转角/几何不变。
fn cheap_border_animate_ring(
    cb: &CheapBorder,
    compositor: &Compositor,
    easing: &CompositionEasingFunction,
    dur: TimeSpan,
    frame: &CheapFrame,
) -> Result<u32> {
    let CheapFrame::Ring {
        shape,
        segs,
        dots1,
        ..
    } = frame
    else {
        return Ok(0);
    };
    let mut tracks = 0u32;
    for (i, s) in segs.iter().enumerate().take(cb.active_segs) {
        let sp = &cb.segs[i];
        let off = compositor.CreateVector3KeyFrameAnimation()?;
        off.InsertKeyFrameWithEasingFunction(
            1.0,
            Vector3::new(s.off1[0], s.off1[1], 0.0),
            easing,
        )?;
        off.SetDuration(dur)?;
        sp.StartAnimation(&HSTRING::from("Offset"), &off)?;
        tracks += 1;
        let scl = compositor.CreateVector3KeyFrameAnimation()?;
        scl.InsertKeyFrameWithEasingFunction(1.0, Vector3::new(s.len1, 1.0, 1.0), easing)?;
        scl.SetDuration(dur)?;
        sp.StartAnimation(&HSTRING::from("Scale"), &scl)?;
        tracks += 1;
    }
    if *shape == 2 {
        for (i, d) in dots1.iter().enumerate().take(cb.active_dots) {
            let v = &cb.dots[i];
            let off = compositor.CreateVector3KeyFrameAnimation()?;
            off.InsertKeyFrameWithEasingFunction(
                1.0,
                Vector3::new(d[0] - 1.5, d[1] - 1.5, 0.0),
                easing,
            )?;
            off.SetDuration(dur)?;
            v.StartAnimation(&HSTRING::from("Offset"), &off)?;
            tracks += 1;
        }
    }
    Ok(tracks)
}

/// D51：停掉廉价边框动画并隐藏所有部件（终态/Reset/Dismiss/降级；随后由现
/// ShapeVisual 边框按当前 result 终态几何精确恢复显示）。
fn cheap_border_hide(cb: &mut CheapBorder) {
    for sp in cb.edges.iter() {
        let _ = sp.StopAnimation(&HSTRING::from("Offset"));
        let _ = sp.StopAnimation(&HSTRING::from("Scale"));
        let _ = sp.SetIsVisible(false);
    }
    for v in cb.corners.iter() {
        let _ = v.StopAnimation(&HSTRING::from("Offset"));
        let _ = v.SetIsVisible(false);
    }
    // D53：椭圆/自由形段与连接点同样停动画并隐藏（池保留复用）。
    for sp in cb.segs.iter() {
        let _ = sp.StopAnimation(&HSTRING::from("Offset"));
        let _ = sp.StopAnimation(&HSTRING::from("Scale"));
        let _ = sp.SetIsVisible(false);
    }
    for v in cb.dots.iter() {
        let _ = v.StopAnimation(&HSTRING::from("Offset"));
        let _ = v.SetIsVisible(false);
    }
    cb.active_segs = 0;
    cb.active_dots = 0;
    cb.visible = false;
}

/// D34 P-3：把三张分层对象按 z 序挂到 root（bg sharp 已在底）：
/// bg blur → 结果层 → 边框（最上）。任一步插入失败回滚已插入项并返回 Err。
unsafe fn attach_split_layers(
    wc: &mut WinComp,
    blur: &BlurLayer,
    result: &ResultView,
    border: &BorderView,
    cheap: &CheapBorder,
) -> Result<()> {
    let children = wc.root.Children()?;
    let res = (|| -> Result<()> {
        // InsertAtTop：后插入的在上。z 序（下→上）：content 压暗底 → blur 层
        // （Annotate 用，Awake 隐藏）→ result → border → cheap。
        children.InsertAtTop(&blur.sprite)?;
        children.InsertAtTop(&result.sprite)?;
        children.InsertAtTop(&border.visual)?;
        // D51：廉价边框层在现边框之上、取色胶囊（后续 InsertAtTop）之下。
        for sp in cheap.edges.iter() {
            children.InsertAtTop(sp)?;
        }
        for v in cheap.corners.iter() {
            children.InsertAtTop(v)?;
        }
        Ok(())
    })();
    if res.is_err() {
        // 失败回滚：隐藏并尝试移除所有分层部件（不在树中的 Remove 失败无副作用）。
        let _ = blur.sprite.SetIsVisible(false);
        let _ = result.sprite.SetIsVisible(false);
        let _ = border.visual.SetIsVisible(false);
        let _ = children.Remove(&blur.sprite);
        let _ = children.Remove(&result.sprite);
        let _ = children.Remove(&border.visual);
        for sp in cheap.edges.iter() {
            let _ = sp.SetIsVisible(false);
            let _ = children.Remove(sp);
        }
        for v in cheap.corners.iter() {
            let _ = v.SetIsVisible(false);
            let _ = children.Remove(v);
        }
    }
    res
}

unsafe fn find_output_adapter_for_rect(rect: Rect) -> Option<IDXGIAdapter1> {
    let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
    let mut ai = 0u32;
    while let Ok(adapter) = factory.EnumAdapters1(ai) {
        ai += 1;
        let Ok(ad) = adapter.GetDesc1() else { continue };
        if (ad.Flags & 2) != 0 {
            continue; // 软件渲染适配器
        }
        let mut oi = 0u32;
        while let Ok(output) = adapter.EnumOutputs(oi) {
            oi += 1;
            let Ok(od) = output.GetDesc() else { continue };
            let r = od.DesktopCoordinates;
            if r.left == rect.x
                && r.top == rect.y
                && (r.right - r.left) == rect.width
                && (r.bottom - r.top) == rect.height
            {
                return Some(adapter);
            }
        }
    }
    None
}

unsafe fn create_hdr_d3d_device(
    adapter: Option<&IDXGIAdapter1>,
) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device: Option<ID3D11Device> = None;
    let mut ctx: Option<ID3D11DeviceContext> = None;
    match adapter {
        Some(a) => D3D11CreateDevice(
            a,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?,
        None => D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?,
    }
    Ok((device.unwrap(), ctx.unwrap()))
}

/// 记录 HDR 层实际 D3D11 适配器（排查多 GPU / eGPU 负载归属）。
unsafe fn log_hdr_adapter(device: &ID3D11Device, tag: &str) {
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
                    "[hdr-layer] D3D11 设备就绪（{tag}）：适配器「{name}」Vendor=0x{:04X} Device=0x{:04X} LUID={:08X}:{:08X}",
                    desc.VendorId,
                    desc.DeviceId,
                    desc.AdapterLuid.HighPart as u32,
                    desc.AdapterLuid.LowPart
                );
            }
        }
    }
}

/// D3D11 设备 + scRGB(FP16) swapchain（WinRT Composition PREMULTIPLIED 首选，
/// 失败回退 ForHwnd IGNORE）+ 纹理/着色器管线。
unsafe fn build_context(
    hwnd: HWND,
    width: u32,
    height: u32,
    winrt_compositor: Option<Compositor>,
    preferred_monitor: Option<Rect>,
) -> Result<HdrCtx> {
    let d48_t0 = std::time::Instant::now();
    // 2026-12-31：HDR 原生层跟随**落点屏所属适配器**（混合 GPU / eGPU 多屏）。
    // 之前用系统默认硬件设备：当外接 AMD 4K 屏是主屏时，即使热键发生在 Intel 内屏，
    // 整个 6720×2160 原生层也建在 AMD 上（外接卡占用高/拖拽卡顿）；现在优先在
    // 落点屏输出适配器上建，失败回退默认硬件适配器。
    let preferred = preferred_monitor.and_then(|r| find_output_adapter_for_rect(r));
    let (device, ctx) = if let Some(adapter) = preferred.as_ref() {
        match create_hdr_d3d_device(Some(adapter)) {
            Ok(v) => {
                log_hdr_adapter(&v.0, "落点屏所属适配器");
                v
            }
            Err(e) => {
                nlog!("[hdr-layer] 落点屏适配器创建设备失败，回退默认硬件适配器: {e:?}");
                let v = create_hdr_d3d_device(None)?;
                log_hdr_adapter(&v.0, "默认硬件适配器（回退）");
                v
            }
        }
    } else {
        let v = create_hdr_d3d_device(None)?;
        log_hdr_adapter(&v.0, "默认硬件适配器");
        v
    };
    let d48_t_dev = std::time::Instant::now();
    let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        // 默认回退态 IGNORE（2026-09-06 ① 实证定稿：ForHwnd + FP16 唯一合法
        // alpha 模式）；WinRT 分支成功则整体改走 ForComposition PREMULTIPLIED。
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: 0,
    };
    let unk: IUnknown = device.cast()?;
    // P4 帧延迟可等待对象开关：flip 模型下能否带 FRAME_LATENCY_WAITABLE_OBJECT。
    let waitable_flag = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    // WinRT Composition 真透明分支（D34 P-1）：ForComposition + PREMULTIPLIED +
    // DesktopWindowTarget + SpriteVisual 呈现整帧交换链。任一环失败 → WinRT 对象
    // 全部释放 → 回退 ForHwnd IGNORE（旧路径零回归）；成功则 PS Param.w=1 走预乘
    // 输出（逐像素真透明）。
    //
    // ⚠ 关键顺序（spike 实测）：WinRT target 建立之前，不能对该 HWND 创建/丢弃
    // 任何 ForHwnd 交换链——那会让随后的 DesktopWindowTarget 内容完全不可见（且
    // 无任何 API 报错）。因此 WinRT 路径不再用 ForHwnd 探针测 waitable 支持，而是
    // 直接"带 waitable flag 建 ForComposition 交换链，失败则无 flag 重建"；
    // ForHwnd 探针只在回退/非 WinRT 路径执行。
    let mut winrt: Option<WinComp> = None;
    let mut swapchain4: Option<IDXGISwapChain4> = None;
    let mut waitable_ok = false;
    if let Some(comp) = winrt_compositor {
        let attempt: Result<(WinComp, IDXGISwapChain4, bool)> = (|| {
            let mut premult_desc = desc;
            premult_desc.AlphaMode = DXGI_ALPHA_MODE_PREMULTIPLIED;
            let wait_desc = DXGI_SWAP_CHAIN_DESC1 {
                Flags: waitable_flag.0 as u32,
                ..premult_desc
            };
            let (sc1, used_waitable): (IDXGISwapChain1, bool) =
                match factory.CreateSwapChainForComposition(
                    &unk,
                    &wait_desc,
                    None::<&IDXGIOutput>,
                ) {
                    Ok(sc) => (sc, true),
                    Err(e) => {
                        crate::nlog_warn!(
                            "[hdr-layer] WinRT 路径帧延迟可等待对象不支持（{e:?}），退回无等待对象描述（无回归）"
                        );
                        (
                            factory.CreateSwapChainForComposition(
                                &unk,
                                &premult_desc,
                                None::<&IDXGIOutput>,
                            )?,
                            false,
                        )
                    }
                };
            let wc = create_winrt_presentation(&comp, hwnd, width, height, &sc1)?;
            let sc4: IDXGISwapChain4 = sc1.cast()?;
            Ok((wc, sc4, used_waitable))
        })();
        match attempt {
            Ok((mut wc, sc4, used_waitable)) => {
                nlog!(
                    "[hdr-layer] ★ WinRT Composition 真透明路径建成：DesktopWindowTarget(hwnd topmost) + ForComposition PREMULTIPLIED swapchain → CompositionSurfaceBrush → SpriteVisual → root ContainerVisual（RelativeSizeAdjustment 1.0）"
                );
                // 显示器 HDR 真源快照（标注/边框亮度锚定按屏 SDR 白）。
                for m in crate::core::sys::monitors::enumerate() {
                    nlog!(
                        "[mon] 屏 ({},{}) {}x{} HDR={} SDR白={:.0}nit",
                        m.rect.x,
                        m.rect.y,
                        m.rect.width,
                        m.rect.height,
                        m.hdr.is_hdr,
                        m.hdr.sdr_white_nits
                    );
                }
                // D34 P-3：构建并挂载拆分内容层（bg blur + 结果层 + 边框 ShapeVisual）。
                // 任一环失败只关闭分层（split=false）→ 保留 WinRT 整帧 PSMain 单
                // surface（P-1 行为），不影响主内容路径。
                if std::env::var("NLS_HDR_SPLIT_OFF").is_ok() {
                    // 诊断/取证开关：强制保持整帧 PSMain 单 surface（与拆分通路 A/B 对比）
                    nlog!(
                        "[hdr-layer] NLS_HDR_SPLIT_OFF=1：D34 P-3 拆分内容层关闭，保持整帧 PSMain 单 surface（A/B 对比/回退）"
                    );
                } else {
                match create_split_layers(&wc.compositor, &device, width, height) {
                    Ok((blur, result, border, cheap)) => {
                        match attach_split_layers(&mut wc, &blur, &result, &border, &cheap) {
                            Ok(()) => {
                                wc.blur = Some(blur);
                                wc.result = Some(result);
                                wc.border = Some(border);
                                wc.cheap = Some(cheap);
                                wc.split = true;
                                // 选区亮框独立窗口（小 top-level）：主窗口压暗底在拖动期
                                // 保持完全静态；创建失败只退回 CSDim+PSMain，无功能影响。
                                let comp = wc.compositor.clone();
                                let surf = wc.blur.as_ref().map(|b| b.surface.clone());
                                if let Some(surf) = surf {
                                    match create_reveal_window(&comp, hwnd, &surf, &device) {
                                        Ok(rw) => wc.reveal_window = Some(rw),
                                        Err(e) => crate::nlog_warn!(
                                            "[hdr-layer] ⚠ 选区亮框窗口创建失败（{e:?}）→ 矩形选区继续走 CSDim+PSMain（无 Clip 加速）"
                                        ),
                                    }
                                }
                                nlog!(
                                    "[hdr-layer] ★ D34 P-3 拆分内容层建成：bg sharp（原 surface）→ bg blur（全窗 FP16 surface，opacity=blur_mix）→ result（compose Tex_Final/v1 → 结果尺寸 FP16 surface）→ border（ShapeVisual，rect/ellipse/free，3px 外扩1.5，SDR 白锚定）→ 取色胶囊（root 顶）；边框最上"
                                );
                            }
                            Err(e) => {
                                crate::nlog_warn!(
                                    "[hdr-layer] ⚠ WinRT 拆分内容层挂载失败（{e:?}）→ 保持整帧 PSMain 单 surface（P-1 行为，画面语义不变）"
                                );
                            }
                        }
                    }
                    Err(e) => {
                        crate::nlog_warn!(
                            "[hdr-layer] ⚠ WinRT 拆分内容层构建失败（{e:?}）→ 保持整帧 PSMain 单 surface（P-1 行为，画面语义不变）"
                        );
                    }
                }
                }
                winrt = Some(wc);
                swapchain4 = Some(sc4);
                waitable_ok = used_waitable;
            }
            Err(e) => {
                crate::nlog_warn!(
                    "[hdr-layer] ⚠ WinRT Composition 构建失败（{e:?}），已释放 WinRT 对象，回退 ForHwnd IGNORE（现状路径）"
                );
            }
        }
    } else {
        nlog!("[hdr-layer] WinRT Composition 未就绪，直接走 ForHwnd IGNORE 旧路径");
    }
    let swapchain4 = match swapchain4 {
        Some(sc) => sc,
        None => {
            // 旧 ForHwnd 路径（回退/非 WinRT）：P4 能力探测在此做——绝不早于 WinRT target。
            let probe = DXGI_SWAP_CHAIN_DESC1 {
                Flags: waitable_flag.0 as u32,
                ..desc
            };
            waitable_ok = match factory.CreateSwapChainForHwnd(&unk, hwnd, &probe, None, None) {
                Ok(sc) => {
                    drop(sc);
                    true
                }
                Err(e) => {
                    crate::nlog_warn!(
                        "[hdr-layer] 帧延迟可等待对象不支持（{e:?}），退回原呈现节拍（无回归）"
                    );
                    false
                }
            };
            let desc = if waitable_ok {
                DXGI_SWAP_CHAIN_DESC1 {
                    Flags: waitable_flag.0 as u32,
                    ..desc
                }
            } else {
                desc
            };
            let swapchain: IDXGISwapChain1 =
                factory.CreateSwapChainForHwnd(&unk, hwnd, &desc, None, None)?;
            swapchain.cast()?
        }
    };
    let d48_t_sc = std::time::Instant::now();
    // scRGB 色彩空间声明（微软选项1）：捕获帧本就是 DWM 合成后的 scRGB(CCCS)，
    // 原样直送由 DWM Display Kernel 阶段2 自动映射到显示器原生(BT.2020/PQ)；
    // scRGB 非 HDR10 编码内容，无需 ST.2086 静态元数据。
    swapchain4.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;

    // P4：最大延迟 1 + 取等待句柄。用法（微软 DXGI 1.3 低延迟范式）：
    // 渲染**前**等该句柄——它只在交换链能收下一帧时 signal，于是"渲染完再在
    // Present 里空等 vsync"变成"等到点再渲染"，稳定态少等将近一整帧。
    let frame_wait: isize = if waitable_ok {
        let sc2: IDXGISwapChain2 = swapchain4.cast()?;
        sc2.SetMaximumFrameLatency(1)?;
        let h = sc2.GetFrameLatencyWaitableObject();
        nlog!("[hdr-layer] 帧延迟可等待对象已启用（最大延迟 1）");
        h.0 as isize
    } else {
        0
    };

    // 纹理：A/B 全尺寸（SRV；B 加 UAV）；small 1/4 尺寸（SRV+UAV ping-pong）
    let tex_flags_srv = D3D11_BIND_SHADER_RESOURCE.0 as u32;
    let tex_flags_srv_uav = (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_UNORDERED_ACCESS).0 as u32;
    let src_tex = create_tex(&device, width, height, tex_flags_srv)?;
    let dim_tex = create_tex(&device, width, height, tex_flags_srv_uav)?;
    let (sw, sh) = (width.div_ceil(4), height.div_ceil(4));
    let small0_tex = create_tex(&device, sw, sh, tex_flags_srv_uav)?;
    let small1_tex = create_tex(&device, sw, sh, tex_flags_srv_uav)?;
    let (src_srv, dim_srv, dim_uav, small0_srv, small0_uav, small1_srv, small1_uav) = {
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 },
            },
        };
        let mk_srv = |t: &ID3D11Texture2D| -> Result<ID3D11ShaderResourceView> {
            let mut v: Option<ID3D11ShaderResourceView> = None;
            device.CreateShaderResourceView(t, Some(&srv_desc), Some(&mut v))?;
            Ok(v.unwrap())
        };
        let mk_uav = |t: &ID3D11Texture2D| -> Result<ID3D11UnorderedAccessView> {
            let mut v: Option<ID3D11UnorderedAccessView> = None;
            device.CreateUnorderedAccessView(t, Some(&uav_desc), Some(&mut v))?;
            Ok(v.unwrap())
        };
        (
            mk_srv(&src_tex)?,
            mk_srv(&dim_tex)?,
            mk_uav(&dim_tex)?,
            mk_srv(&small0_tex)?,
            mk_uav(&small0_tex)?,
            mk_srv(&small1_tex)?,
            mk_uav(&small1_tex)?,
        )
    };
    let d48_t_tex = std::time::Instant::now();
    // 着色器（D3DCompile 运行时编译，d3dcompiler_47 系统组件）
    // D48：进程级着色器字节码缓存——唤醒重建 hdr_layer 不再重复 D3DCompile
    //（实测单次唤醒 8 个着色器编译 ≈200ms，是热键→首帧最大单段）。语义不变：
    // 同一份源码/入口/目标，同样 `?` 失败即初始化失败；缓存只省编译。
    let vs_blob = compile_shader_cached("nana_hdr_vs", VS_SRC, s!("VSMain"), s!("vs_5_0"))?;
    let ps_blob = compile_shader_cached("nana_hdr_ps", &ps_src(), s!("PSMain"), s!("ps_5_0"))?;
    let ps_diag_blob = compile_shader_cached("nana_hdr_ps_diag", PS_DIAG_SRC, s!("PSMain"), s!("ps_5_0"))?;
    let ps_cap_blob = compile_shader_cached("nana_hdr_ps_cap", PS_PICK_CAP_SRC, s!("PSPickCap"), s!("ps_5_0"))?;
    let ps_result_blob = compile_shader_cached("nana_hdr_ps_result", PS_RESULT_SRC, s!("PSMain"), s!("ps_5_0"))?;
    let cs_dim_blob = compile_shader_cached("nana_hdr_cs_dim", CS_DIM_SRC, s!("CSDim"), s!("cs_5_0"))?;
    let cs_down_blob = compile_shader_cached("nana_hdr_cs_down", CS_DOWN_SRC, s!("CSDown"), s!("cs_5_0"))?;
    let cs_blur_blob = compile_shader_cached("nana_hdr_cs_blur", CS_BLUR_SRC, s!("CSBlur"), s!("cs_5_0"))?;
    let mut vs: Option<ID3D11VertexShader> = None;
    let mut ps: Option<ID3D11PixelShader> = None;
    let mut ps_diag: Option<ID3D11PixelShader> = None;
    let mut ps_cap: Option<ID3D11PixelShader> = None;
    let mut ps_result: Option<ID3D11PixelShader> = None;
    let mut cs_dim: Option<ID3D11ComputeShader> = None;
    let mut cs_down: Option<ID3D11ComputeShader> = None;
    let mut cs_blur: Option<ID3D11ComputeShader> = None;
    let vs_bytes =
        std::slice::from_raw_parts(vs_blob.GetBufferPointer() as *const u8, vs_blob.GetBufferSize());
    let ps_bytes =
        std::slice::from_raw_parts(ps_blob.GetBufferPointer() as *const u8, ps_blob.GetBufferSize());
    let psd_bytes = std::slice::from_raw_parts(
        ps_diag_blob.GetBufferPointer() as *const u8,
        ps_diag_blob.GetBufferSize(),
    );
    let csd_bytes = std::slice::from_raw_parts(
        cs_dim_blob.GetBufferPointer() as *const u8,
        cs_dim_blob.GetBufferSize(),
    );
    let csn_bytes = std::slice::from_raw_parts(
        cs_down_blob.GetBufferPointer() as *const u8,
        cs_down_blob.GetBufferSize(),
    );
    let csb_bytes = std::slice::from_raw_parts(
        cs_blur_blob.GetBufferPointer() as *const u8,
        cs_blur_blob.GetBufferSize(),
    );
    device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;
    device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;
    device.CreatePixelShader(psd_bytes, None, Some(&mut ps_diag))?;
    let psc_bytes = std::slice::from_raw_parts(
        ps_cap_blob.GetBufferPointer() as *const u8,
        ps_cap_blob.GetBufferSize(),
    );
    device.CreatePixelShader(psc_bytes, None, Some(&mut ps_cap))?;
    let psr_bytes = std::slice::from_raw_parts(
        ps_result_blob.GetBufferPointer() as *const u8,
        ps_result_blob.GetBufferSize(),
    );
    device.CreatePixelShader(psr_bytes, None, Some(&mut ps_result))?;
    device.CreateComputeShader(csd_bytes, None, Some(&mut cs_dim))?;
    device.CreateComputeShader(csn_bytes, None, Some(&mut cs_down))?;
    device.CreateComputeShader(csb_bytes, None, Some(&mut cs_blur))?;
    let d48_t_shader = std::time::Instant::now();


    // 线性采样器（blur 放大/成品图/预览采样；CLAMP 边缘）
    let sampler_desc = D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut sampler: Option<ID3D11SamplerState> = None;
    device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;

    // 光栅化状态：不剔除背面（默认 Back 剔除可能把全屏三角形整体剔掉 → Draw 空转黑屏）
    let rs_desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: D3D11_CULL_NONE,
        FrontCounterClockwise: false.into(),
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: true.into(),
        ScissorEnable: false.into(),
        MultisampleEnable: false.into(),
        AntialiasedLineEnable: false.into(),
    };
    let mut rs: Option<ID3D11RasterizerState> = None;
    device.CreateRasterizerState(&rs_desc, Some(&mut rs))?;
    // D48 取证（仅计时、不改路径）：着色器字节码缓存后，WinRT/交换链建好之后的
    // 首个资源创建仍有 ~38~55ms 停顿——默认落在本常量缓冲 CreateBuffer；把它提前
    // 到 WinRT 之前则转移到遮罩纹理创建（实测），预热一次性设备也消不掉。判定为
    // 设备/WinRT 组合的固定驱动同步成本，未改设备/窗口生命周期（按约定只记录）。
    let d48_t_rs = std::time::Instant::now();

    // 无硬件混合状态：合成 PS 已在 shader 内
    // 完成全程预乘 Porter-Duff（背景 + 成品图 + 边框），逐像素输出
    // **最终**颜色；全屏三角形覆盖每个像素 → PS 输出直写 backbuffer 即正确。
    // 此前挂 ONE/INV_SRC_ALPHA 硬件混合且正常路径不清屏：透明输出 (0,0,0,0)
    // 时 result = 0 + dst×(1−0) = dst（上一帧残留）→ 旧帧层层叠加。
    // 关闭混合（run_composite 里 OMSetBlendState(None)）= PS 直写、零残影。

    // 常量缓冲（176 字节，每帧 UpdateSubresource）
    let cb_desc = D3D11_BUFFER_DESC {
        ByteWidth: std::mem::size_of::<Cb>() as u32,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb: Option<ID3D11Buffer> = None;
    device.CreateBuffer(&cb_desc, None, Some(&mut cb))?;
    let d48_t_cb = std::time::Instant::now();

    // S2 遮罩纹理（覆盖率；会话级预分配，形状/选区变化时按 bbox 上传子块）
    let (mask_tex, mask_srv) = create_mask_tex(&device, width, height)?;
    // D47：同一 S2 遮罩体系的第二槽（hover 亮度过渡的 from 遮罩；同格式/同尺寸）
    let (mask2_tex, mask2_srv) = create_mask_tex(&device, width, height)?;
    // S1 边框距离场（同一 MaskSpec/同一窗口；与覆盖率一起重建上传）
    let (mask_sd_tex, mask_sd_srv) = create_mask_tex(&device, width, height)?;
    // D26 边框等弧长坐标（同一 MaskSpec/同一窗口；R32 全精度：大轮廓弧长可达数千 px）
    let (mask_arc_tex, mask_arc_srv) = create_mask_arc_tex(&device, width, height)?;
    // 2.2(e) 马赛克块化数据纹理（PSMain t6 uv 量化；会话级预分配，Cmd::Anno 刷新）
    let (mosaic_tex, mosaic_srv) = create_mosaic_tex(&device)?;
    let d48_t_masks = std::time::Instant::now();
    // 模糊按屏 clamp（2026-11-29）：显示器矩形（并集本地坐标）。
    let blur_data = {
        let mons = crate::core::sys::monitors::enumerate();
        let rects: Vec<crate::core::types::Rect> = mons.iter().map(|m| m.rect).collect();
        let u = crate::core::snapshot::union_of(&rects);
        let (ux, uy) = u.map(|u| (u.x, u.y)).unwrap_or((0, 0));
        let mut arr = [[0.0f32; 4]; 4];
        let n = mons.len().min(4);
        for i in 0..n {
            let r = mons[i].rect;
            arr[i] = [
                (r.x - ux) as f32,
                (r.y - uy) as f32,
                r.width as f32,
                r.height as f32,
            ];
        }
        BlurCb {
            rects: arr,
            params: [n as f32, 0.0, 0.0, 0.0],
        }
    };
    let blur_desc = D3D11_BUFFER_DESC {
        ByteWidth: std::mem::size_of::<BlurCb>() as u32,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut blur_cb: Option<ID3D11Buffer> = None;
    device.CreateBuffer(&blur_desc, None, Some(&mut blur_cb))?;
    let blur_cb = blur_cb.unwrap();
    {
        let res: ID3D11Resource = blur_cb.cast().unwrap();
        ctx.UpdateSubresource(
            &res,
            0,
            None,
            &blur_data as *const BlurCb as *const _,
            std::mem::size_of::<BlurCb>() as u32,
            0,
        );
    }
    if crate::d48_log_on() {
        let ms = |a: std::time::Instant, b: std::time::Instant| {
            b.duration_since(a).as_secs_f64() * 1000.0
        };
        crate::nlog!(
            "[d48][hdr-init] build_context 总 {:.1}ms = D3D设备 {:.1} + 交换链/WinRT/拆分 {:.1} + 全屏纹理 {:.1} + 着色器编译 {:.1} + 采样器/光栅 {:.1} + 首建停顿 {:.1} + 遮罩纹理 {:.1} + 尾部 {:.1}",
            ms(d48_t0, std::time::Instant::now()),
            ms(d48_t0, d48_t_dev),
            ms(d48_t_dev, d48_t_sc),
            ms(d48_t_sc, d48_t_tex),
            ms(d48_t_tex, d48_t_shader),
            ms(d48_t_shader, d48_t_rs),
            ms(d48_t_rs, d48_t_cb),
            ms(d48_t_cb, d48_t_masks),
            ms(d48_t_masks, std::time::Instant::now()),
        );
    }

    Ok(HdrCtx {
        device,
        ctx,
        swapchain: swapchain4,
        frame_wait,
        pick_cap: None,
        premult: winrt.is_some(),
        winrt,
        // run_layer 建上下文后按 monitors 真源填真值（与 sdr_rects 同批）
        dim_keep_sdr: 1.0,
        dim_keep_hdr: 1.0,
        presented: std::cell::Cell::new(0),
        src_tex,
        src_srv,
        dim_tex,
        dim_srv,
        dim_uav,
        small0_tex,
        small0_srv,
        small0_uav,
        small1_tex,
        small1_srv,
        small1_uav,
        vs: vs.unwrap(),
        ps: ps.unwrap(),
        ps_diag: ps_diag.unwrap(),
        ps_pick_cap: ps_cap.unwrap(),
        ps_result: ps_result.unwrap(),
        cs_dim: cs_dim.unwrap(),
        cs_down: cs_down.unwrap(),
        cs_blur: cs_blur.unwrap(),
        sampler: sampler.unwrap(),
        cb: cb.unwrap(),
        mask_tex,
        mask_srv,
        mask2_tex,
        mask2_srv,
        mask_sd_tex,
        mask_sd_srv,
        mask_arc_tex,
        mask_arc_srv,
        mosaic_tex,
        mosaic_srv,
        blur_cb,
        sdr_rects: [[0.0; 4]; SDR_RECT_MAX],
        union_origin: (0, 0), // run_layer 建上下文后填真实并集原点
        rs: rs.unwrap(),
        w: width,
        h: height,
    })
}

/// S2 遮罩纹理（R16_FLOAT 单通道·并集尺寸）：`core::mask` 覆盖率上传目标；
/// 上传按 bbox 子块（UpdateSubresource box），CSDim t1 采样。
unsafe fn create_mask_tex(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    create_single_channel_tex(device, w, h, DXGI_FORMAT_R16_FLOAT)
}

/// D26：边框等弧长坐标纹理（R32_FLOAT 单通道·并集尺寸）：弧长可达数千像素，
/// FP16 步长会到 1-2px → 虚线相位抖动，故用全精度 f32。
unsafe fn create_mask_arc_tex(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    create_single_channel_tex(device, w, h, DXGI_FORMAT_R32_FLOAT)
}

unsafe fn create_single_channel_tex(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w.max(1),
        Height: h.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    let tex = tex.unwrap();
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
    Ok((tex, srv.unwrap()))
}

/// 2.2(e) 马赛克块化数据纹理（R32G32B32A32_FLOAT MOSAIC_MAX×2×1 DYNAMIC + SRV）。
/// 每马赛克占 2 texel：[2i]=rect(x0,y0,x1,y1)、[2i+1].x=block（均成品图本地像素）。
/// 全精度 float32 存本地坐标（数千 px 量级 FP16 步长不够）；DYNAMIC 供 Map
/// (WRITE_DISCARD) 标注变更时刷新，PSMain t6 Load 做块网格吸附（同 mosaic 直写范式）。
unsafe fn create_mosaic_tex(
    device: &ID3D11Device,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: (MOSAIC_MAX * 2) as u32,
        Height: 1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    let tex = tex.unwrap();
    let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    device.CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv))?;
    Ok((tex, srv.unwrap()))
}

/// 2.2(e) 刷新马赛克数据纹理（rect+block 交替 float4 列 → DYNAMIC Map WRITE_DISCARD
/// 直写，免 staging）。rects 长度 = 2×马赛克数（每马赛克 [rect, block] 两 float4）；
/// 只写前 min(len, MOSAIC_MAX×2) 个，PSMain 按 Anno.z=count 只读 [0,count)。1 行纹理
/// RowPitch=宽×16（2048·256 对齐免填充），从 pData 连续写安全（同 upload_poly_pts）。
unsafe fn upload_mosaic(g: &HdrCtx, rects: &[[f32; 4]]) -> Result<()> {
    let n = rects.len().min(MOSAIC_MAX * 2);
    if n == 0 {
        return Ok(());
    }
    let res: ID3D11Resource = g.mosaic_tex.clone().cast()?;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    g.ctx
        .Map(&res, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
    let dst = std::slice::from_raw_parts_mut(mapped.pData as *mut [f32; 4], n);
    dst.copy_from_slice(&rects[..n]);
    g.ctx.Unmap(&res, 0);
    Ok(())
}

/// 动态放置图构建：DEFAULT 纹理（staging 中转上传）+ SRV + 放置 rect。
fn build_placed(g: &HdrCtx, img: &Fp16Img, rect: Rect, radius: f32) -> Result<PlacedImg> {
    if img.w <= 0 || img.h <= 0 {
        return Err(Error::from(E_INVALIDARG));
    }
    unsafe {
        let tex = create_tex(&g.device, img.w as u32, img.h as u32, D3D11_BIND_SHADER_RESOURCE.0 as u32)?;
        upload_img(g, &tex, &img.bytes, img.w, img.h)?;
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        g.device.CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv))?;
        Ok(PlacedImg {
            tex,
            srv: srv.unwrap(),
            rect,
            radius,
            w: img.w,
            h: img.h,
            shape: 0, // 2.1a 默认；Result handler 覆写成品图 shape
        })
    }
}

/// D33：结果距离场的来源判定（纯函数·单测覆盖）——决定 Cmd::Result 是复用
/// place 线程预计算的载荷、兜底在渲染线程现算、还是根本不建（矩形/椭圆解析 SDF）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SdSource {
    /// 不建距离纹理（非 free / 尺寸非法）——矩形/椭圆走解析 SDF，零额外开销。
    None,
    /// 复用 place 线程预计算的载荷（长度 = w×h）——渲染线程只创建纹理+上传。
    Precomputed,
    /// 载荷缺失或长度不符 → 渲染线程兜底现算（语义不变，正常路径不会走到）。
    Recompute,
}

/// D33 纯函数：自由形结果距离场来源判定。
/// 判定只看 (shape, w, h, 预计算载荷长度)：形状/尺寸不合法 → 不建；载荷长度
/// 与 w×h 一致 → 复用（Precomputed）；否则兜底现算（Recompute）。
fn decide_result_sd(shape: u8, w: i32, h: i32, payload_len: Option<usize>) -> SdSource {
    if shape != 2 || w <= 0 || h <= 0 {
        return SdSource::None;
    }
    let need = (w as usize).saturating_mul(h as usize);
    match payload_len {
        Some(n) if n == need => SdSource::Precomputed,
        _ => SdSource::Recompute,
    }
}

/// S1/D33：由结果纹理 alpha（S2 形状透明）求有符号距离场（f16 数据）。
/// 纯 CPU、只读 img——在 place 工作线程（spawn_blocking）执行（旧实现在 hdr-layer
/// 渲染线程同步跑，确认瞬间阻塞渲染线程 → 过渡动画随即 Present 卡顿）。
/// 仅自由形状成品图边框使用；数据尺寸 = 结果纹理尺寸。
fn result_sd_from_alpha(img: &Fp16Img) -> Option<Vec<half::f16>> {
    let w = img.w.max(0) as usize;
    let h = img.h.max(0) as usize;
    if w == 0 || h == 0 || img.bytes.len() < w * h * 8 {
        return None;
    }
    let mut inside = vec![false; w * h];
    for (i, v) in inside.iter_mut().enumerate() {
        let off = i * 8 + 6; // RGBA16F alpha 字节（每像素 8 字节）
        let bits = u16::from_le_bytes([img.bytes[off], img.bytes[off + 1]]);
        *v = half::f16::from_bits(bits).to_f32() >= 0.5;
    }
    let sd = crate::core::mask::signed_distance_field(&inside, w, h);
    Some(sd.into_iter().map(half::f16::from_f32).collect())
}

/// S1/D33：把距离场上载为 R16_FLOAT SRV（渲染线程只做纹理创建 + UpdateSubresource）。
fn upload_result_sd(
    g: &HdrCtx,
    w: i32,
    h: i32,
    data: &[half::f16],
) -> Result<ID3D11ShaderResourceView> {
    let (wu, hu) = (w.max(0) as u32, h.max(0) as u32);
    if wu == 0 || hu == 0 || data.len() < (wu as usize) * (hu as usize) {
        return Err(Error::from(E_INVALIDARG));
    }
    unsafe {
        let (tex, srv) = create_mask_tex(&g.device, wu, hu)?;
        let res: ID3D11Resource = tex.cast()?;
        g.ctx.UpdateSubresource(
            &res,
            0,
            None,
            data.as_ptr() as *const core::ffi::c_void,
            wu * 2,
            0,
        );
        Ok(srv)
    }
}

/// CPU 字节流 → DEFAULT 纹理（临时 staging Map 写入 + CopyResource 异步拷贝）。
unsafe fn upload_img(g: &HdrCtx, dst_tex: &ID3D11Texture2D, bytes: &[u8], w: i32, h: i32) -> Result<()> {
    let d48_t0 = std::time::Instant::now();
    let tdesc = D3D11_TEXTURE2D_DESC {
        Width: w.max(1) as u32,
        Height: h.max(1) as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    g.device.CreateTexture2D(&tdesc, None, Some(&mut staging))?;
    let staging = staging.unwrap();
    let res: ID3D11Resource = staging.cast()?;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    g.ctx.Map(&res, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped))?;
    let row_bytes = w as usize * 8; // f16 RGBA
    let dst = std::slice::from_raw_parts_mut(mapped.pData as *mut u8, mapped.RowPitch as usize * h as usize);
    for y in 0..h as usize {
        let s = y * row_bytes;
        let d = y * mapped.RowPitch as usize;
        dst[d..d + row_bytes].copy_from_slice(&bytes[s..s + row_bytes]);
    }
    g.ctx.Unmap(&res, 0);
    let dst_res: ID3D11Resource = dst_tex.cast()?;
    g.ctx.CopyResource(&dst_res, &res);
    if crate::d48_log_on() {
        crate::nlog!(
            "[d48][upload] upload_img {}x{} {:.1}MB（staging Map+CopyResource）{:.2}ms",
            w,
            h,
            bytes.len() as f64 / (1024.0 * 1024.0),
            d48_t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    Ok(())
}

/// D48：首帧全屏 scRGB 上传专用——此时设备没有任何在途 GPU 命令，`UpdateSubresource`
/// 直传（省去每次新建 63MB staging 的驱动分配 + 一次 CPU 行拷）实测 14.8→9~13ms；
/// 动态放置图（Result/ResultSdr）仍用 `upload_img` 的 staging+CopyResource（异步，
/// 不阻塞渲染线程等待在途 GPU 工作——D48 实测 UpdateSubresource 在那里反而更慢）。
unsafe fn upload_img_direct(g: &HdrCtx, dst_tex: &ID3D11Texture2D, bytes: &[u8], w: i32, h: i32) -> Result<()> {
    let d48_t0 = std::time::Instant::now();
    let row_bytes = w.max(1) as u32 * 8; // f16 RGBA
    let dst_res: ID3D11Resource = dst_tex.cast()?;
    g.ctx.UpdateSubresource(
        &dst_res,
        0,
        None,
        bytes.as_ptr() as *const core::ffi::c_void,
        row_bytes,
        0,
    );
    if crate::d48_log_on() {
        crate::nlog!(
            "[d48][upload] upload_img_direct {}x{} {:.1}MB（UpdateSubresource）{:.2}ms",
            w,
            h,
            bytes.len() as f64 / (1024.0 * 1024.0),
            d48_t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    Ok(())
}

// ============================== 渲染 ==============================

/// P1：记一帧真实 Present（计数 + 可选逐帧日志，无渲染语义）。会话收尾的
/// "呈现统计"与 `NLS_HDR_FRAMELOG=1` 的逐帧日志都以它为准——静止 10s 帧数不增
/// 即"无变化零 Present"的客观证据。
fn note_present(g: &HdrCtx) {
    let n = g.presented.get() + 1;
    g.presented.set(n);
    static FRAME_LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *FRAME_LOG.get_or_init(|| std::env::var("NLS_HDR_FRAMELOG").is_ok()) {
        crate::nlog!("[hdr-layer] Present 第 {n} 帧（按需呈现）");
    }
}

/// 渲染一帧：Awake 先跑 dim（脏时）；再 composite 合成 → backbuffer → present。
unsafe fn render_frame(s: &mut LayerState) -> Result<()> {
    // D16：**唯一渲染路径**——每帧（脏时）dim → composite → backbuffer → Present。
    // 矩形选区 Awake 的 Clip 静态呈现已在 render_layers_inner 开头提前返回；
    // 其余形状/阶段继续走 CSDim → PSMain → backbuffer → Present（唯一 D3D 呈现路径），
    // 保证矩形↔非矩形/阶段切换时不存在“压暗第二套载体”的中间帧（无露白/双压暗）。
    // ★ 自检模式（NLS_HDR_SELFTEST=1）：跳过全部管线（dim/composite/cbuffer/
    // 纹理上传），直接清屏纯色白帧（scRGB 1.0 = 80 nits）+ Present。用途：
    // 隔离"显示路径"（swapchain + DWM 合成）与"数据/管线"——两屏白 = 显示
    // 路径 OK（问题在数据/管线）；两屏黑 = 显示路径不行（换 PoC 实证配置）。
    static SELFTEST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *SELFTEST.get_or_init(|| {
        let on = std::env::var("NLS_HDR_SELFTEST").is_ok();
        if on {
            nlog!("[hdr-layer] ★ SELFTEST 已启用：纯色白帧（80nits scRGB），验证显示路径");
        }
        on
    }) {
        return selftest_frame(&s.ctx);
    }
    // Clip 模式退出统一兜底：任何原因使 selection_clip_eligible 变 false
    // （松手 / 切阶段 / 隐藏 / 出现 hover）都先清 Clip 与实线边并恢复原路径。
    if s.reveal_clip_on && !selection_clip_eligible(s) {
        exit_reveal_selection(s)?;
    }
    match s.stage {
        Stage::Awake => {
            let mut drag_dim_us = 0u64;
            let mut drag_dim_px = 0u64;
            let clip_now = selection_clip_eligible(s);
            if s.reveal_clip_on && !clip_now {
                exit_reveal_selection(s)?;
            }
            if clip_now {
                if !s.reveal_clip_on {
                    // 进入矩形选区 Clip 模式：先把 dim_tex 填成全屏压暗（无洞），供静态 bg 使用
                    let g = &s.ctx;
                    run_dim_cs(
                        g,
                        None,
                        s.dim_mix,
                        DimMaskPass {
                            mask: None,
                            mask2: None,
                            weight: 1.0,
                            mask_srv: &g.mask_srv,
                            mask2_srv: &g.mask2_srv,
                        },
                    );
                    s.dim_inited = true;
                    s.last_hole = None;
                    s.bg_sharp_dirty = true;
                }
                s.dim_dirty = false;
            } else if s.dim_dirty {
                // S2：遮罩唯一重建点——只在 MaskKey（形状 + 选区几何）变化时重建
                // 并上传；桌面内容/帧/阶段变化不改变键 → 不重建。必须在 dim 之前
                // 确保遮罩与当前选区几何一致（同一命令更新几何与遮罩，单一真源）。
                ensure_mask(s);
                let g = &s.ctx;
                // 增量重写（2026-09-06 性能）：只有 旧洞 ∪ 新洞（差集 bbox）
                // 需要重算——dim 为逐像素乘算、无跨像素依赖，区域外像素自上次
                // 渲染后未变。拖动期 dispatch 从全屏 226,800 组降到洞级 ~千组
                // （拖拽卡顿/洞跟手延迟的根治）；区域含屏外部分由 CS 越界剔除。
                // 与上次同 hole（含全屏 None）时不重复执行——矩形整体平移等
                // 重复 flush 零开销；首次/Reset 后基线未建立，须全屏重建。
                let mut dim_ran = false;
                let (mask_srv, mask2_srv) = {
                    let (a, b) = hover_mask_srvs(s);
                    (a.clone(), b.clone())
                };
                if let Some(w0) = s.hover_dim_w0 {
                    // D47：hover 亮暗过渡——同一时间线/曲线逐拍算权重；每拍只做 CSDim
                    // 混合（两张预建遮罩纹理），不重建遮罩。重写区域 = 新旧遮罩有效区
                    // 并集（基线未建立/渐入时全屏）；过渡期不更新 last_hole，收尾那拍
                    // 走常规分支全屏/并集重写终态（= D41 精确可见区域，无残留）。
                    let t = s
                        .hover_anim
                        .as_ref()
                        .map(|a| {
                            a.t0.elapsed().as_secs_f32() / (a.dur_ms.max(1) as f32 / 1000.0)
                        })
                        .unwrap_or(1.0);
                    let w = s
                        .hover_anim
                        .as_ref()
                        .map(|a| hover_dim_weight(a.kind, t, w0))
                        .unwrap_or(1.0);
                    let region = if s.dim_inited {
                        union_rect(s.mask_rect, s.mask_other_rect)
                    } else {
                        None
                    };
                    let px = match region {
                        Some(r) => (r.width.max(0) as u64) * (r.height.max(0) as u64),
                        None => (g.w as u64) * (g.h as u64),
                    };
                    let t_dim = std::time::Instant::now();
                    run_dim_cs(
                        g,
                        region,
                        s.dim_mix,
                        DimMaskPass {
                            mask: s.mask_rect,
                            mask2: s.mask_other_rect,
                            weight: w,
                            mask_srv: &mask_srv,
                            mask2_srv: &mask2_srv,
                        },
                    );
                    drag_dim_us = drag_dim_us.wrapping_add(t_dim.elapsed().as_micros() as u64);
                    drag_dim_px = drag_dim_px.wrapping_add(px);
                    s.dim_inited = true;
                    dim_ran = true;
                } else if !s.dim_inited {
                    let t_dim = std::time::Instant::now();
                    run_dim_cs(
                        g,
                        None,
                        s.dim_mix,
                        DimMaskPass {
                            mask: s.mask_rect,
                            mask2: None,
                            weight: 1.0,
                            mask_srv: &mask_srv,
                            mask2_srv: &mask2_srv,
                        },
                    );
                    drag_dim_us = drag_dim_us.wrapping_add(t_dim.elapsed().as_micros() as u64);
                    drag_dim_px = drag_dim_px.wrapping_add((g.w as u64) * (g.h as u64));
                    s.dim_inited = true;
                    dim_ran = true;
                } else if !rect_eq(s.last_hole, s.hole) || s.last_hole_ver != s.hole_ver {
                    // 形状版本变更（free 点列变但 bbox 未变）也须重算，否则亮区不跟手
                    let region = dim_region(s.last_hole, s.hole);
                    let px = match region {
                        Some(r) => (r.width.max(0) as u64) * (r.height.max(0) as u64),
                        None => (g.w as u64) * (g.h as u64),
                    };
                    let t_dim = std::time::Instant::now();
                    run_dim_cs(
                        g,
                        region,
                        s.dim_mix,
                        DimMaskPass {
                            mask: s.mask_rect,
                            mask2: None,
                            weight: 1.0,
                            mask_srv: &mask_srv,
                            mask2_srv: &mask2_srv,
                        },
                    );
                    drag_dim_us = drag_dim_us.wrapping_add(t_dim.elapsed().as_micros() as u64);
                    drag_dim_px = drag_dim_px.wrapping_add(px);
                    dim_ran = true;
                }
                if s.hover_dim_w0.is_none() {
                    s.last_hole = s.hole;
                    s.last_hole_ver = s.hole_ver;
                }
                s.dim_dirty = false;
                if dim_ran {
                    // D34 P-3：dim_tex 内容变了 → bg sharp 内容层需重绘
                    s.bg_sharp_dirty = true;
                }
            }
            if drag_log_on() {
                s.drag.dim_us = s.drag.dim_us.wrapping_add(drag_dim_us);
                s.drag.dim_px = s.drag.dim_px.wrapping_add(drag_dim_px);
            }
        }
        Stage::Annotate => {}
    }
    // D34 P-3：WinRT 四层分层通路生效时走 render_layers；否则保持整帧 PSMain
    // 单 surface（ForHwnd IGNORE 回退 / split 构造失败 / 运行期降级 = P-1 行为）。
    if split_active(s) {
        render_layers(s)
    } else {
        s.anim_stats.content_rebuilds = s.anim_stats.content_rebuilds.wrapping_add(1);
        run_composite(s)
    }
}

/// 自检帧：GetBuffer(0) → RTV → ClearRenderTargetView(白) → Present(1,0)。
/// 不依赖任何纹理/cbuffer/shader/上传数据——纯验证 swapchain 显示路径。
unsafe fn selftest_frame(g: &HdrCtx) -> Result<()> {
    let backbuffer = g.swapchain.GetBuffer::<ID3D11Texture2D>(0)?;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    g.device.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))?;
    let rtv = rtv.unwrap();
    g.ctx.ClearRenderTargetView(&rtv, &[1.0, 1.0, 1.0, 1.0]);
    let sw: IDXGISwapChain = g.swapchain.cast()?;
    let _pt_present = std::time::Instant::now();
    note_present(g);
    sw.Present(1, DXGI_PRESENT(0)).ok()?;
    if std::env::var("NLS_HDR_PROF").is_ok() {
        PROF_PRESENT_US.fetch_add(
            _pt_present.elapsed().as_micros() as i64,
            Ordering::Relaxed,
        );
        PROF_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

/// 两 hole 状态是否相同（Rect 未实现 PartialEq，四字段手工比较）。
fn rect_eq(a: Option<Rect>, b: Option<Rect>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => {
            x.x == y.x && x.y == y.y && x.width == y.width && x.height == y.height
        }
        (None, None) => true,
        _ => false,
    }
}

/// 增量重写区域 = 旧洞 ∪ 新洞的 bbox（Option 语义：
/// - (None, Some) = 新洞写入（洞外已是压暗基底）
/// - (Some, None) = 洞区恢复压暗
/// - (Some, Some) = 两洞都要重写（拖拽最频繁路径）
/// - (None, None) = 全屏（仅初始全屏压暗/Reset 兜底）
fn dim_region(old: Option<Rect>, new: Option<Rect>) -> Option<Rect> {
    match (old, new) {
        (Some(a), Some(b)) => {
            let x0 = a.x.min(b.x);
            let y0 = a.y.min(b.y);
            let x1 = (a.x + a.width).max(b.x + b.width);
            let y1 = (a.y + a.height).max(b.y + b.height);
            Some(Rect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            })
        }
        (Some(a), None) => Some(a), // 洞恢复压暗基底
        (None, Some(b)) => Some(b), // 新洞写入
        (None, None) => None,       // 全屏
    }
}

/// S2：遮罩重建判定 + 上传（唯一重建点）。
///
/// 键 = `MaskKey`（形状 + 选区几何，`core::mask::mask_key_of`）——桌面内容变化、
/// WGC 新帧、阶段切换都不进键，`mask_needs_rebuild` 恒 false → **不重建**。
/// 重建时：`MaskSpec::rasterize` 只光栅化选区 bbox（clamp 到并集），再以
/// `UpdateSubresource(..., Some(&box))` 只上传该子块；CSDim 依 `mask_rect` 限定
/// 有效区（区域外视为覆盖率 0，因此 bbox 外的旧遮罩内容无需清除）。
unsafe fn ensure_mask(s: &mut LayerState) {
    let is_region = s.hole_mode == crate::core::mask::SHAPE_REGION;
    let round = s
        .hole_round
        .map(|(r, radius)| crate::core::mask::RoundFrame { rect: r, radius });
    let key = if is_region {
        crate::core::mask::mask_key_of_region(&s.hole_rects, round)
    } else {
        crate::core::mask::mask_key_of(s.hole, s.hole_mode, &s.hole_poly)
    };
    if !crate::core::mask::mask_needs_rebuild(s.mask_key.as_ref(), &key) {
        return;
    }
    s.mask_key = Some(key);
    let Some(h) = s.hole else {
        s.mask_rect = None;
        return;
    };
    // S1/D25：窗口在选区 bbox 外扩 4px——选区边框基础 3px、悬停加粗到 4px，距离场
    // 必须在形状外 3.5px 像素中心处仍可采样（CSDim 覆盖率在形状外恒 0，无副作用）。
    const MASK_PAD: i32 = 4;
    let x0 = (h.x - MASK_PAD).max(0);
    let y0 = (h.y - MASK_PAD).max(0);
    let x1 = (h.x + h.width + MASK_PAD).min(s.ctx.w as i32);
    let y1 = (h.y + h.height + MASK_PAD).min(s.ctx.h as i32);
    if x1 <= x0 || y1 <= y0 {
        s.mask_rect = None;
        return;
    }
    let win = Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    };
    let spec = if is_region {
        // D43：可见块区域 = 圆角矩形区域（按目标实际圆角）∩ 遮挡/屏幕裁剪。
        crate::core::mask::MaskSpec::region_with_round(h, s.hole_rects.clone(), round)
    } else {
        crate::core::mask::MaskSpec::new(s.hole_mode, h, s.hole_poly.clone())
    };
    // D26：一次重建同时得到覆盖率 / 距离 / 边框等弧长坐标（弧长与 SD 同几何）。
    let _t_rebuild = std::time::Instant::now();
    let _t_raster = std::time::Instant::now();
    let (raster, sd_raster, arc_raster) = if is_region {
        // region 不画选区边框/不参与命中/SD/弧长：只光栅化二值覆盖率
        (spec.rasterize(win), Vec::new(), Vec::new())
    } else {
        spec.rasterize_pair_arc(win, edge_hint::DASH_PERIOD_PX)
    };
    let _raster_elapsed = _t_raster.elapsed();
    if mask_log_on() {
        let max = raster.iter().fold(0.0f32, |m, v| m.max(v.to_f32()));
        let ones = raster.iter().filter(|v| v.to_f32() > 0.999).count();
        nlog!(
            "[hdr-layer][s2] 遮罩重建 shape={} hole=({},{}) {}x{} win=({},{}) {}x{} max={max:.3} ones={ones}",
            s.hole_mode,
            h.x,
            h.y,
            h.width,
            h.height,
            win.x,
            win.y,
            win.width,
            win.height
        );
    }
    let _t_upload = std::time::Instant::now();
    // D47：目标遮罩写入当前目标槽（0 = mask_tex / 1 = mask2_tex）；过渡期另一槽
    // 保留 from 遮罩不被覆盖。两张纹理同一格式/同一上传路径（同一 S2 遮罩体系）。
    let target_mask_tex = if s.mask_slot == 0 {
        s.ctx.mask_tex.clone()
    } else {
        s.ctx.mask2_tex.clone()
    };
    let up = upload_r16_mask(&s.ctx, &target_mask_tex, win, &raster)
        .and_then(|_| {
            if sd_raster.is_empty() {
                Ok(())
            } else {
                upload_r16_mask(&s.ctx, &s.ctx.mask_sd_tex, win, &sd_raster)
            }
        })
        .and_then(|_| {
            // D35：矩形不使用弧长纹理（shader 用轴坐标）→ rasterize_pair_arc 返回空表，
            // 不分配、不上传该 9MB 级 R32 子块。
            if arc_raster.is_empty() {
                Ok(())
            } else {
                upload_r32_mask(&s.ctx, &s.ctx.mask_arc_tex, win, &arc_raster)
            }
        });
    let _upload_elapsed = _t_upload.elapsed();
    if std::env::var("NLS_D41LOG").is_ok() {
        crate::nlog!(
            "[d41] mask 重建 shape={} rects={} win=({},{} {}x{}) raster={:?} upload={:?} (ms={})",
            s.hole_mode,
            s.hole_rects.len(),
            win.x,
            win.y,
            win.width,
            win.height,
            _raster_elapsed,
            _upload_elapsed,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
    }
    if drag_log_on() {
        let p = &mut s.drag;
        p.mask_rebuilt = true;
        p.mask_px = p.mask_px.wrapping_add(
            (win.width.max(0) as u64) * (win.height.max(0) as u64),
        );
        p.raster_us = p.raster_us.wrapping_add(_raster_elapsed.as_micros() as u64);
        p.upload_us = p.upload_us.wrapping_add(_upload_elapsed.as_micros() as u64);
    }
    s.anim_stats.mask_rebuilds = s.anim_stats.mask_rebuilds.wrapping_add(1);
    s.anim_stats.mask_us = s
        .anim_stats
        .mask_us
        .wrapping_add(_t_rebuild.elapsed().as_micros() as u64);
    match up {
        Ok(()) => s.mask_rect = Some(win),
        Err(e) => {
            crate::nlog_warn!("[hdr-layer] S2 遮罩上传失败（该帧按全屏压暗兜底）：{e:?}");
            s.mask_rect = None;
        }
    }
}

/// S2 遮罩探针开关（NLS_HDR_MASKLOG=1）：只打重建/采样摘要，默认关（拖拽期高频不刷屏）。
fn mask_log_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("NLS_HDR_MASKLOG").is_ok())
}

/// 把 bbox 尺寸的 R16_FLOAT 子块写入并集尺寸遮罩/距离纹理（box 限定区域）。
unsafe fn upload_r16_mask(
    g: &HdrCtx,
    tex: &ID3D11Texture2D,
    win: Rect,
    rows: &[half::f16],
) -> Result<()> {
    let w = win.width.max(0) as usize;
    let h = win.height.max(0) as usize;
    if w == 0 || h == 0 || rows.len() < w * h {
        return Ok(());
    }
    let res: ID3D11Resource = tex.cast()?;
    let box_ = D3D11_BOX {
        left: win.x as u32,
        top: win.y as u32,
        front: 0,
        right: (win.x + win.width) as u32,
        bottom: (win.y + win.height) as u32,
        back: 1,
    };
    g.ctx.UpdateSubresource(
        &res,
        0,
        Some(&box_),
        rows.as_ptr() as *const core::ffi::c_void,
        (w as u32) * 2,
        0,
    );
    Ok(())
}

/// D26：把 bbox 尺寸的 R32_FLOAT 子块写入并集尺寸弧长纹理（box 限定区域）。
unsafe fn upload_r32_mask(
    g: &HdrCtx,
    tex: &ID3D11Texture2D,
    win: Rect,
    rows: &[f32],
) -> Result<()> {
    let w = win.width.max(0) as usize;
    let h = win.height.max(0) as usize;
    if w == 0 || h == 0 || rows.len() < w * h {
        return Ok(());
    }
    let res: ID3D11Resource = tex.cast()?;
    let box_ = D3D11_BOX {
        left: win.x as u32,
        top: win.y as u32,
        front: 0,
        right: (win.x + win.width) as u32,
        bottom: (win.y + win.height) as u32,
        back: 1,
    };
    g.ctx.UpdateSubresource(
        &res,
        0,
        Some(&box_),
        rows.as_ptr() as *const core::ffi::c_void,
        (w as u32) * 4,
        0,
    );
    Ok(())
}

/// dim compute：A → B（遮罩外 ×外系数、遮罩内 ×1.0；None = 全屏压暗）。
/// 外系数 = `HdrCtx::dim_keep_{sdr,hdr}`（D16：唯一换算 `dim_keep_linear`），
/// `mix` 是唤起渐入进度（1.0 = 终值；0.0 = 未压暗），只由起动渐入驱动传 <1。
/// `mask`：S2 目标遮罩有效区（并集局部；None = 无目标遮罩）——形状几何已烘进
/// `mask_srv` 槽纹理，CSDim 只按坐标采样，不再带形状参数/逐帧解析形状。
/// D47 亮度过渡：`mask2` = from 遮罩有效区（`mask2_srv` 槽），`weight` = 目标遮罩
/// 覆盖率权重（0..1）——`cov = cov(mask_srv)*weight + cov(mask2_srv)*(1-weight)`；
/// 稳态传 `mask2=None, weight=1.0`，与 D47 前单遮罩公式逐位一致。
/// region：本次需重写区域（并集坐标；None = 全屏）——拖动期只重写旧∪新洞
/// bbox（见 render_frame Awake 增量注释），CS 内以 Origin 偏移换算全局坐标。
#[derive(Clone, Copy)]
struct DimMaskPass<'a> {
    mask: Option<Rect>,
    mask2: Option<Rect>,
    weight: f32,
    mask_srv: &'a ID3D11ShaderResourceView,
    mask2_srv: &'a ID3D11ShaderResourceView,
}

unsafe fn run_dim_cs(g: &HdrCtx, region: Option<Rect>, mix: f32, pass: DimMaskPass<'_>) {
    let DimMaskPass {
        mask,
        mask2,
        weight,
        mask_srv,
        mask2_srv,
    } = pass;
    let _dim_t0 = std::time::Instant::now();
    let _prof = std::env::var("NLS_HDR_PROF").is_ok();
    let _px = match region {
        Some(r) => (r.width.max(0) as i64) * (r.height.max(0) as i64),
        None => (g.w as i64) * (g.h as i64),
    };
    let (ox, oy, rw, rh) = match region {
        Some(r) => (
            r.x.max(0) as u32,
            r.y.max(0) as u32,
            r.width.max(0) as u32,
            r.height.max(0) as u32,
        ),
        None => (0, 0, g.w, g.h),
    };
    let mut cb = Cb {
        hole: [0.0; 4],
        // y = SDR 屏外系数、z = HDR 屏外系数（D16：同一个 dim_keep_linear 换算），
        // CSDim 逐像素按 SdrRects 取用。渐入期把两者一起从 1.0 线性推到终值。
        param: [
            0.0,
            1.0 - (1.0 - g.dim_keep_sdr) * mix,
            1.0 - (1.0 - g.dim_keep_hdr) * mix,
            weight.clamp(0.0, 1.0),
        ],
        result_rect: [0.0; 4],
        mask_rect: [0.0; 4],
        full_wh: [g.w as f32, g.h as f32, 0.0, 0.0],
        tex_wh: [0.0; 4],
        origin: [ox as f32, oy as f32, 0.0, 0.0],
        sdr_rects: g.sdr_rects, // dim cs 不读（结构完整性）
        mask2_rect: [0.0; 4],
        blur_mix: [0.0; 4],     // dim cs 不读（结构完整性）
        border: [0.0; 4],       // dim cs 不读（结构完整性）
        anno: [0.0; 4],         // dim cs 不读（结构完整性）
        hint: [0.0; 4],         // dim cs 不读（结构完整性）
        sel_bbox: [0.0; 4],     // dim cs 不读（结构完整性）
        hint_cfg: [0.0; 4],
        hover_rect: [0.0; 4],
        hover_title: [0.0; 4],
        hover_style: [0.0; 4],     // dim cs 不读（结构完整性）
        hover_title_style: [0.0; 4],
    };
    if let Some(r) = mask {
        // S2：启用遮罩 —— 有效区 xyxy 给 CSDim 做范围判定（区域外覆盖率 0，
        // 故 bbox 外的旧遮罩内容无需清除）；压暗/亮区由同一张遮罩纹理决定。
        cb.mask_rect = [
            r.x as f32,
            r.y as f32,
            (r.x + r.width) as f32,
            (r.y + r.height) as f32,
        ];
    }
    if let Some(r) = mask2 {
        cb.mask2_rect = [
            r.x as f32,
            r.y as f32,
            (r.x + r.width) as f32,
            (r.y + r.height) as f32,
        ];
    }
    // 有任一遮罩（含 Leave 的"目标无遮罩、from 遮罩淡出"）就走遮罩路径。
    if mask.is_some() || mask2.is_some() {
        cb.param[0] = 1.0;
    }
    if mask_log_on() {
        nlog!(
            "[hdr-layer][s2] CSDim enabled={} mask_rect={:?} mask2_rect={:?} weight={:.3} region={:?} dispatch={}x{}",
            cb.param[0] > 0.5,
            cb.mask_rect,
            cb.mask2_rect,
            cb.param[3],
            region.map(|r| (r.x, r.y, r.width, r.height)),
            rw,
            rh
        );
    }
    update_cb(g, &cb);
    g.ctx.CSSetShader(Some(&g.cs_dim), None);
    // b0 绑定（2026-09-06 本质修复）：此前只 update_cb 上传、从未 CSSetConstantBuffers，
    // shader 读 cbuffer 恒为 0 → Param.y 压暗系数 0 → dim 全黑 → 两屏黑屏。
    g.ctx.CSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));
    // t0=src（采样源）、t1=S2 目标遮罩、t2=S2 from 遮罩（禁用遮罩时 Param.x=0
    // 不读；恒绑满足 shader 声明，避免未绑定 SRV 告警）
    g.ctx.CSSetShaderResources(
        0,
        Some(&[
            Some(g.src_srv.clone()),
            Some(mask_srv.clone()),
            Some(mask2_srv.clone()),
        ]),
    );
    let uavs = [Some(g.dim_uav.clone())];
    g.ctx.CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
    g.ctx.Dispatch(rw.div_ceil(8), rh.div_ceil(8), 1);
    // 解绑 t0/t1/t2（避免与后续 pass 的 SRV 冲突）
    let none_srv: [Option<ID3D11ShaderResourceView>; 3] = [None, None, None];
    g.ctx.CSSetShaderResources(0, Some(&none_srv));
    let none: [Option<ID3D11UnorderedAccessView>; 1] = [None];
    g.ctx.CSSetUnorderedAccessViews(0, 1, Some(none.as_ptr()), None);
    if _prof {
        PROF_DIM_US.fetch_add(_dim_t0.elapsed().as_micros() as i64, Ordering::Relaxed);
        PROF_DIM_PX.fetch_add(_px, Ordering::Relaxed);
    }
}

/// 1/4 降采样（4×4 box 平均）：B → small0。
unsafe fn run_downsample(g: &HdrCtx) {
    run_downsample_from(g, &g.dim_srv.clone());
}

/// 同 run_downsample，但输入纹理可指定：完成态背景用 **src（未压暗）**，
/// 旧压暗/模糊链用 dim（已压暗）。两者共用同一 CSDown（4×4 box）。
unsafe fn run_downsample_from(g: &HdrCtx, src: &ID3D11ShaderResourceView) {
    g.ctx.CSSetShader(Some(&g.cs_down), None);
    // 降采样也必须绑按屏 clamp 参数（2026-11-29 修「跨屏模糊渗色」的最后一环）：
    // 此前只给 CSBlur 绑了 b0，CSDown 读到的是 dim 的 Cb（布局不同）→ 4×4 采样
    // 在接缝处直接混合隔壁屏，后续再 clamp 也救不回来。
    g.ctx
        .CSSetConstantBuffers(0, Some(&[Some(g.blur_cb.clone())]));
    g.ctx.CSSetShaderResources(0, Some(&[Some(src.clone())]));
    let uavs = [Some(g.small0_uav.clone())];
    g.ctx.CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
    let (sw, sh) = (g.w.div_ceil(4), g.h.div_ceil(4));
    g.ctx.Dispatch(sw.div_ceil(8), sh.div_ceil(8), 1);
    g.ctx.CSSetShaderResources(0, Some(&[None]));
    let none: [Option<ID3D11UnorderedAccessView>; 1] = [None];
    g.ctx.CSSetUnorderedAccessViews(0, 1, Some(none.as_ptr()), None);
}

/// 5×5 box blur 单趟：src → dst（调用方 ping-pong）。
unsafe fn run_blur(g: &HdrCtx, src: &ID3D11ShaderResourceView, dst: &ID3D11UnorderedAccessView) {
    g.ctx.CSSetShader(Some(&g.cs_blur), None);
    g.ctx
        .CSSetConstantBuffers(0, Some(&[Some(g.blur_cb.clone())]));
    g.ctx.CSSetShaderResources(0, Some(&[Some(src.clone())]));
    let uavs = [Some(dst.clone())];
    g.ctx.CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
    let (sw, sh) = (g.w.div_ceil(4), g.h.div_ceil(4));
    g.ctx.Dispatch(sw.div_ceil(8), sh.div_ceil(8), 1);
    g.ctx.CSSetShaderResources(0, Some(&[None]));
    let none: [Option<ID3D11UnorderedAccessView>; 1] = [None];
    g.ctx.CSSetUnorderedAccessViews(0, 1, Some(none.as_ptr()), None);
}

// ====================== D34 P-3：四层内容通路（WinRT） ======================

/// D34 P-3：WinRT 分层通路当前是否生效（false → 整帧 PSMain 单 surface 回退）。
fn split_active(s: &LayerState) -> bool {
    s.ctx.winrt.as_ref().map(|w| w.split).unwrap_or(false)
}

/// D34 P-3：运行期分层失败 → 降级整帧 PSMain 单 surface（P-1 行为，画面语义不变）。
/// 隐藏分层对象并释放结果层 surface；主内容 sprite（bg sharp 复用的原交换链）
/// 保留并恢复可见。只记一次 WARN（调用方随后立即 run_composite 上屏全帧）。
fn degrade_split(s: &mut LayerState, reason: &str) {
    if s.ctx.winrt.as_ref().map(|w| !w.split).unwrap_or(true) {
        return;
    }
    // D34 P-4：若合成器时间线在途，先停动画并把过渡交回旧逐拍路径（从当前时刻
    // 起重计，仍由同一曲线/终态收口）。
    let comp_anim = s.place_anim.as_ref().map(|a| a.compositor).unwrap_or(false);
    if comp_anim {
        stop_compositor_place_anims(s);
    }
    let Some(w) = s.ctx.winrt.as_mut() else { return };
    w.split = false;
    if let Some(b) = w.blur.as_ref() {
        let _ = b.sprite.SetIsVisible(false);
    }
    if let Some(rw) = w.reveal_window.as_ref() {
        unsafe {
            let _ = ShowWindow(rw.hwnd, SW_HIDE);
        }
    }
    if let Some(r) = w.result.as_mut() {
        let _ = r.sprite.SetIsVisible(false);
        let _ = r.sprite.SetBrush(None::<&CompositionBrush>);
        r.surf = None;
        r.visible = false;
    }
    if let Some(b) = w.border.as_ref() {
        let _ = b.visual.SetIsVisible(false);
    }
    let _ = w.content.SetIsVisible(true);
    crate::nlog_warn!(
        "[hdr-layer] ⚠ D34 P-3 分层内容通路降级：{reason} → 整帧 PSMain 单 surface（P-1 行为，画面语义不变）"
    );
    if comp_anim {
        let restore = if let Some(a) = s.place_anim.as_mut() {
            a.compositor = false;
            a.started = false;
            a.t0 = std::time::Instant::now();
            a.last_e = -1.0;
            Some((a.from, a.radius0))
        } else {
            None
        };
        if let Some((from, radius0)) = restore {
            // 回退旧逐拍路径：内容状态回到起点（刚烘好的终态几何由下一拍按曲线重算），
            // 避免降级当帧停在终态再跳回起点。
            s.recompose_pending = false;
            s.blur_mix = 0.0;
            if let Some(p) = s.result.as_mut() {
                p.rect = from;
                p.radius = radius0;
            }
            if let Some(p) = s.result_sdr.as_mut() {
                p.rect = from;
                p.radius = radius0;
            }
        }
    }
    s.mark_dirty();
}

/// D41/D43：hover chrome（圆角完整窗口框 + 标题纹理）cb 填充。仅 Awake、无结果、无选区
/// 边框时启用；返回是否启用。（状态机层已保证 hover 与选区/结果互斥，这里再做守卫。）
/// 姿态来自 `s.hover_pose`（静止=目标快照；动画期=逐拍插值）。
fn fill_hover_cb(s: &LayerState, cb: &mut Cb) -> bool {
    let Some(p) = &s.hover_pose else {
        return false;
    };
    if s.stage != Stage::Awake || s.result.is_some() || selection_border_active(s) {
        return false;
    }
    if p.border_alpha <= 0.0 && p.title_alpha <= 0.0 {
        return false;
    }
    let (ox, oy) = s.ctx.union_origin;
    let (oxf, oyf) = (ox as f32, oy as f32);
    cb.hover_rect = [p.x0 - oxf, p.y0 - oyf, p.x1 - oxf, p.y1 - oyf];
    let k = if p.scale.is_finite() && p.scale > 0.0 {
        p.scale
    } else {
        1.0
    };
    // 框线 2 逻辑 px × 该屏 k（保留旧 DOM 观感）；外阴影 1 逻辑 px × k；
    // w = 目标窗口物理圆角半径（D43；0 = 直角）。alpha 由过渡动画插值。
    cb.hover_style = [2.0 * k, p.border_alpha.clamp(0.0, 1.0), 1.0 * k, p.radius.max(0.0)];
    if let Some(tref) = &p.title {
        if p.title_alpha > 0.0 {
            if let Some(t) = s.hover_titles.iter().find(|t| t.key == tref.key) {
                // D43：标题随插值框位置移动；宽度=纹理自然宽（不按插值框宽二次压扁）。
                let (tx, ty, tw, th) = crate::hover::title_layout_at(
                    p.x0,
                    p.y0,
                    tref.scale,
                    tref.above,
                    t.tex.w as f32,
                    t.tex.h as f32,
                );
                cb.hover_title = [
                    (tx - ox) as f32,
                    (ty - oy) as f32,
                    (tx - ox + tw) as f32,
                    (ty - oy + th) as f32,
                ];
                cb.hover_title_style = [p.title_alpha.clamp(0.0, 1.0), 0.0, 0.0, 0.0];
            }
        }
    }
    let frame_local = Rect {
        x: (p.x0 - oxf).round() as i32,
        y: (p.y0 - oyf).round() as i32,
        width: (p.x1 - p.x0).round().max(1.0) as i32,
        height: (p.y1 - p.y0).round().max(1.0) as i32,
    };
    // D27 SDR 白锚定：与边框/标注同一口径（当前 hover 窗口所在屏）
    cb.hint_cfg = [
        edge_hint::HIT_BAND_PX,
        border_ui_anchor(s, frame_local),
        0.0,
        0.0,
    ];
    true
}

/// D34 P-3：背景层（sharp/blur）Cb。背景内容 = 纯背景（无成品图/无结果边框/无标注）；
/// sharp 层在仅选区且无成品图边框时仍由 PSMain 画选区虚线框/悬停（S3 语义不改，
/// 保持逐像素一致）；blur 层恒 blur_mix=1（cross-fade 交给 SpriteVisual.Opacity）。
fn make_bg_cb(s: &LayerState, blur: bool, plain: bool) -> (Cb, Option<ID3D11ShaderResourceView>) {
    let g = &s.ctx;
    let mut cb = Cb {
        hole: [0.0; 4],
        param: [
            if blur { 1.0 } else { 0.0 },
            0.0,
            0.0,
            if g.premult { 1.0 } else { 0.0 },
        ],
        result_rect: [0.0; 4],
        mask_rect: [0.0; 4],
        full_wh: [g.w as f32, g.h as f32, g.w as f32, g.h as f32],
        tex_wh: [1.0, 1.0, 1.0, 1.0],
        origin: [0.0; 4],
        sdr_rects: g.sdr_rects,
        mask2_rect: [0.0; 4],
        blur_mix: if blur {
            [1.0, 0.0, 0.0, 0.0]
        } else {
            [0.0; 4]
        },
        border: [0.0; 4],
        anno: [0.0; 4],
        hint: [0.0; 4],
        sel_bbox: [0.0; 4],
        hint_cfg: [0.0, 1.0, 0.0, 0.0],
        hover_rect: [0.0; 4],
        hover_title: [0.0; 4],
        hover_style: [0.0; 4],
        hover_title_style: [0.0; 4],
    };
    let mut t2_srv = None;
    // 选区边框（S3 虚线/悬停）仍由 PSMain 在 bg sharp 内容内绘制：不进 ShapeVisual，
    // 保持 S3 既有像素与 S3 验收不变；成品图在位后 selection_border_active=false。
    if !blur && !plain && selection_border_active(s) {
        if let Some(mr) = s.mask_rect {
            cb.mask_rect = [
                mr.x as f32,
                mr.y as f32,
                (mr.x + mr.width) as f32,
                (mr.y + mr.height) as f32,
            ];
            cb.border = [
                2.0,
                s.hole_mode as f32,
                edge_hint::BORDER_WIDTH_PX,
                edge_hint::BORDER_ALPHA,
            ];
            let hover_code = if s.hint.is_some() {
                s.hint.map(|h| h.zone.hover_code()).unwrap_or(0)
            } else {
                0
            };
            cb.hint = [
                hover_code as f32,
                edge_hint::HOVER_WIDTH_PX,
                edge_hint::DASH_ON_PX,
                edge_hint::DASH_PERIOD_PX,
            ];
            cb.sel_bbox = s
                .hole
                .map(|h| {
                    [
                        h.x as f32,
                        h.y as f32,
                        (h.x + h.width) as f32,
                        (h.y + h.height) as f32,
                    ]
                })
                .unwrap_or([0.0; 4]);
            let anchor = s.hole.map(|h| border_ui_anchor(s, h)).unwrap_or(1.0);
            cb.hint_cfg = [edge_hint::HIT_BAND_PX, anchor, 0.0, 0.0];
            t2_srv = Some(g.mask_sd_srv.clone());
        }
    }
    if !blur && !plain {
        let _ = fill_hover_cb(s, &mut cb);
    }
    (cb, t2_srv)
}

/// D34 P-3：把背景内容（PSMain）画进指定 composition swapchain 的 backbuffer
/// （不 Present，由 render_layers_inner 统一决定节拍层）。blur=false → bg sharp
/// （模式 0，sharp=dim_tex）；blur=true → bg blur（模式 1，blur_mix=1，读 small1）。
unsafe fn draw_bg_layer(
    s: &LayerState,
    swapchain: &IDXGISwapChain4,
    blur: bool,
    reveal: bool,
    plain: bool,
) -> Result<()> {
    let g = &s.ctx;
    let (cb, t2_srv) = make_bg_cb(s, blur, plain);
    update_cb(g, &cb);
    let backbuffer: ID3D11Texture2D = swapchain.GetBuffer(0)?;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    g.device.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))?;
    let rtv = rtv.unwrap();
    g.ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
    g.ctx.OMSetBlendState(None, None, u32::MAX);
    g.ctx.RSSetState(Some(&g.rs));
    g.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        Width: g.w as f32,
        Height: g.h as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    }]));
    g.ctx
        .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    g.ctx.IASetInputLayout(None);
    g.ctx.VSSetShader(Some(&g.vs), None);
    g.ctx.PSSetShader(Some(&g.ps), None);
    g.ctx.PSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));
    let has_sel = t2_srv.is_some();
    let bg_srv = if reveal {
        g.src_srv.clone()
    } else {
        g.dim_srv.clone()
    };
    g.ctx.PSSetShaderResources(0, Some(&[Some(bg_srv), None, t2_srv.clone()]));
    g.ctx.PSSetShaderResources(
        4,
        Some(&[if blur {
            Some(g.small1_srv.clone())
        } else {
            None
        }]),
    );
    g.ctx.PSSetShaderResources(5, Some(&[None]));
    g.ctx.PSSetShaderResources(6, Some(&[None]));
    g.ctx.PSSetShaderResources(8, Some(&[None]));
    // D41：t9 = hover 标题纹理（无标题/无 hover → None，PSMain 不采样）
    let title_srv = if cb.hover_title[2] > cb.hover_title[0]
        && cb.hover_title[3] > cb.hover_title[1]
    {
        s.hover_pose
            .as_ref()
            .and_then(|p| p.title.as_ref())
            .and_then(|tref| {
                s.hover_titles
                    .iter()
                    .find(|t| t.key == tref.key)
                    .map(|t| t.tex.srv.clone())
            })
    } else {
        None
    };
    g.ctx.PSSetShaderResources(9, Some(&[title_srv]));
    g.ctx.PSSetShaderResources(
        7,
        Some(&[if has_sel {
            Some(g.mask_arc_srv.clone())
        } else {
            None
        }]),
    );
    g.ctx.PSSetSamplers(0, Some(&[Some(g.sampler.clone())]));
    g.ctx.Draw(3, 0);
    g.ctx.OMSetRenderTargets(None, None);
    let none3: [Option<ID3D11ShaderResourceView>; 3] = [None, None, None];
    g.ctx.PSSetShaderResources(0, Some(&none3));
    g.ctx.PSSetShaderResources(4, Some(&[None]));
    g.ctx.PSSetShaderResources(5, Some(&[None]));
    g.ctx.PSSetShaderResources(6, Some(&[None]));
    g.ctx.PSSetShaderResources(8, Some(&[None]));
    g.ctx.PSSetShaderResources(9, Some(&[None]));
    g.ctx.PSSetShaderResources(7, Some(&[None]));
    g.ctx.PSSetSamplers(0, Some(&[None]));
    Ok(())
}

/// D34 P-3：把结果内容（compose Tex_Final；或 compose 未就位时的旧 v1 raw/mapped
/// [+标注靶] 真实内容源）画进结果尺寸 swapchain 的 backbuffer（不 Present）。
unsafe fn draw_result_content(s: &LayerState, swapchain: &IDXGISwapChain4) -> Result<()> {
    let g = &s.ctx;
    let Some(result) = s.result.as_ref() else {
        return Err(Error::from(E_FAIL));
    };
    if result.w <= 0 || result.h <= 0 {
        return Err(Error::from(E_FAIL));
    }
    // 内容源：2=compose Tex_Final / 1=旧 v1 + 标注靶 / 0=旧 v1 plain（与 PSMain 的
    // Anno.x 分派同条件）。
    let mode = if s.compose.is_some() {
        2.0
    } else if s.anno.is_some() {
        1.0
    } else {
        0.0
    };
    let (has_mapped, white) = display_gain_inputs_of_rect(s, result.rect);
    let gain = crate::core::display::display_gain(s.sdr_preview, has_mapped, white);
    let cb = Cb {
        hole: [result.radius, 0.0, 0.0, 0.0],
        param: [
            mode,
            if s.sdr_preview { 1.0 } else { 0.0 },
            0.0,
            1.0,
        ],
        result_rect: [
            result.rect.x as f32,
            result.rect.y as f32,
            (result.rect.x + result.rect.width) as f32,
            (result.rect.y + result.rect.height) as f32,
        ],
        mask_rect: [0.0; 4],
        full_wh: [g.w as f32, g.h as f32, g.w as f32, g.h as f32],
        tex_wh: [result.w as f32, result.h as f32, 1.0, 1.0],
        origin: [0.0; 4],
        sdr_rects: g.sdr_rects,
        mask2_rect: [0.0; 4],
        blur_mix: [0.0; 4],
        border: [0.0; 4],
        anno: [0.0, 0.0, s.mosaic_n as f32, gain],
        hint: [0.0; 4],
        sel_bbox: [0.0; 4],
        hint_cfg: [0.0; 4],
        hover_rect: [0.0; 4],
        hover_title: [0.0; 4],
        hover_style: [0.0; 4],
        hover_title_style: [0.0; 4],
    };
    update_cb(g, &cb);
    let raw = result.srv.clone();
    let mapped = s
        .result_sdr
        .as_ref()
        .map(|p| p.srv.clone())
        .unwrap_or_else(|| result.srv.clone());
    let anno_srv = if let Some(cp) = s.compose.as_ref() {
        Some(cp.ping_srv().clone())
    } else {
        s.anno.as_ref().map(|a| a.srv().clone())
    };
    let backbuffer: ID3D11Texture2D = swapchain.GetBuffer(0)?;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    g.device.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))?;
    let rtv = rtv.unwrap();
    g.ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
    g.ctx.OMSetBlendState(None, None, u32::MAX);
    g.ctx.RSSetState(Some(&g.rs));
    g.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        Width: result.w as f32,
        Height: result.h as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    }]));
    g.ctx
        .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    g.ctx.IASetInputLayout(None);
    g.ctx.VSSetShader(Some(&g.vs), None);
    g.ctx.PSSetShader(Some(&g.ps_result), None);
    g.ctx.PSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));
    g.ctx.PSSetShaderResources(
        0,
        Some(&[Some(raw), Some(mapped), anno_srv]),
    );
    g.ctx.PSSetShaderResources(3, Some(&[Some(g.mosaic_srv.clone())]));
    // D37-c：t4 = 映射后 UI 光晕层（compose 下恒在且无选中时已清透明；旧 v1 不采样）。
    match s.compose.as_ref() {
        Some(cp) => g
            .ctx
            .PSSetShaderResources(4, Some(&[Some(cp.halo_srv().clone())])),
        None => g.ctx.PSSetShaderResources(4, Some(&[None])),
    }
    g.ctx.PSSetSamplers(0, Some(&[Some(g.sampler.clone())]));
    g.ctx.Draw(3, 0);
    g.ctx.OMSetRenderTargets(None, None);
    let none3: [Option<ID3D11ShaderResourceView>; 3] = [None, None, None];
    g.ctx.PSSetShaderResources(0, Some(&none3));
    g.ctx.PSSetShaderResources(3, Some(&[None]));
    g.ctx.PSSetShaderResources(4, Some(&[None]));
    g.ctx.PSSetSamplers(0, Some(&[None]));
    Ok(())
}

/// D34 P-3：结果层 surface 就位（首次或尺寸变）：建 swapchain → 渲染内容并
/// Present(1) 一次（CreateCompositionSurfaceForSwapChain 绑定已呈现 swapchain，
/// 同 P-2 顺序）→ 建 surface/brush → 绑定到常驻 sprite 并设当前姿态/可见。
/// 返回 true = 本次新建了 surface。失败返回 Err → 调用方降级整帧。
unsafe fn ensure_result_surface(s: &mut LayerState) -> Result<bool> {
    let (rw, rh, rect) = match s.result.as_ref() {
        Some(p) if p.w > 0 && p.h > 0 => (p.w as u32, p.h as u32, p.rect),
        _ => return Ok(false),
    };
    let need_new = {
        let Some(rv) = s
            .ctx
            .winrt
            .as_ref()
            .and_then(|w| w.result.as_ref())
        else {
            return Err(Error::from(E_FAIL));
        };
        match rv.surf.as_ref() {
            Some(sf) => sf.w != rw || sf.h != rh,
            None => true,
        }
    };
    if !need_new {
        return Ok(false);
    }
    let sc = create_comp_swapchain(&s.ctx.device, rw, rh)?;
    draw_result_content(s, &sc)?;
    s.anim_stats.content_rebuilds = s.anim_stats.content_rebuilds.wrapping_add(1);
    sc.Present(1, DXGI_PRESENT(0)).ok()?;
    note_present(&s.ctx);
    let sc1: IDXGISwapChain1 = sc.cast()?;
    let compositor = s
        .ctx
        .winrt
        .as_ref()
        .ok_or(Error::from(E_FAIL))?
        .compositor
        .clone();
    let interop: ICompositorInterop = compositor.cast()?;
    let surface = interop.CreateCompositionSurfaceForSwapChain(&sc1)?;
    let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
    {
        let rv = s
            .ctx
            .winrt
            .as_mut()
            .and_then(|w| w.result.as_mut())
            .ok_or(Error::from(E_FAIL))?;
        rv.sprite.SetBrush(&brush)?;
        rv.sprite
            .SetSize(Vector2::new(rect.width as f32, rect.height as f32))?;
        rv.sprite
            .SetOffset(Vector3::new(rect.x as f32, rect.y as f32, 0.0))?;
        rv.sprite.SetIsVisible(true)?;
        rv.size = (rect.width as f32, rect.height as f32);
        rv.offset = (rect.x as f32, rect.y as f32);
        rv.visible = true;
        rv.surf = Some(ResultSurf {
            swapchain: sc,
            surface,
            brush,
            w: rw,
            h: rh,
        });
    }
    Ok(true)
}

/// D34 P-3：取结果层现有 surface 的 swapchain 句柄（内容重绘用）。
fn result_swapchain(s: &LayerState) -> Option<IDXGISwapChain4> {
    s.ctx
        .winrt
        .as_ref()
        .and_then(|w| w.result.as_ref())
        .and_then(|rv| rv.surf.as_ref())
        .map(|sf| sf.swapchain.clone())
}

/// D34 P-3：结果层/清空。结果不在位（Reset 等）→ 隐藏并释放表面（brush 解绑，
/// 避免 sprite 持有旧 surface/swapchain 引用）。
fn clear_result_view(s: &mut LayerState) -> Result<()> {
    let Some(rv) = s
        .ctx
        .winrt
        .as_mut()
        .and_then(|w| w.result.as_mut())
    else {
        return Ok(());
    };
    if rv.visible {
        rv.sprite.SetIsVisible(false)?;
        rv.visible = false;
    }
    if rv.surf.is_some() {
        rv.sprite.SetBrush(None::<&CompositionBrush>)?;
        rv.surf = None;
    }
    Ok(())
}

/// D34 P-3：每拍姿态参数更新（不重算内容）：blur opacity = 当前 blur_mix（Awake=0）、
/// 结果 SpriteVisual Offset/Size = 当前 result.rect（本步仍按现有逐拍方式；P-4 才
/// 换成合成器时间线）。
fn update_pose_visuals(s: &mut LayerState) -> Result<()> {
    let Some(wc) = s.ctx.winrt.as_mut() else {
        return Ok(());
    };
    if let Some(b) = wc.blur.as_mut() {
        let target = if s.stage == Stage::Annotate {
            s.blur_mix.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if (b.opacity - target).abs() > 1e-6 {
            b.sprite.SetOpacity(target)?;
            b.opacity = target;
        }
    }
    if let Some(rv) = wc.result.as_mut() {
        if let Some(r) = s.result.as_ref() {
            let off = (r.rect.x as f32, r.rect.y as f32);
            let size = (r.rect.width as f32, r.rect.height as f32);
            if rv.offset != off {
                rv.sprite.SetOffset(Vector3::new(off.0, off.1, 0.0))?;
                rv.offset = off;
            }
            if rv.size != size {
                rv.sprite.SetSize(Vector2::new(size.0, size.1))?;
                rv.size = size;
            }
        }
    }
    Ok(())
}

/// D34 P-3/P-4：把给定姿态矩形/圆角的边框几何写到 BorderView（rect=圆角矩形 /
/// ellipse=椭圆 / free=路径）。与外扩 1.5px 对齐旧 PSMain 外扩 3px 环；3px 恒定；
/// 颜色由 ColorBrush 自动锚定 SDR 白（勿 ×anchor）；z-order 在 result 之上（root
/// 插入序）。仅当形状/rect/圆角/结果代际变化时改几何；非 free 只更新几何参数不
/// 新建 COM 对象。P-4 动画起步 Pose 与终态均经此函数（同一几何口径）。
fn apply_border_geometry(
    b: &mut BorderView,
    shape: u8,
    rect: Rect,
    radius: f32,
    free_uv: Option<&[[f32; 2]]>,
    gen: u64,
) -> Result<()> {
    let sig = BorderSig {
        shape,
        x: rect.x,
        y: rect.y,
        w: rect.width,
        h: rect.height,
        radius_q: (radius * 1024.0).round() as i32,
        gen,
    };
    if b.visible && b.last_sig == Some(sig) {
        return Ok(());
    }
    let poly_screen: Option<Vec<[f32; 2]>> = if shape == 2 {
        let uv = free_uv.ok_or_else(|| Error::new(E_FAIL, "free border polygon missing"))?;
        Some(free_border_points(uv, rect)?)
    } else {
        None
    };
    match shape {
        0 => {
            let w = rect.width as f32 + 3.0;
            let h = rect.height as f32 + 3.0;
            let cr = (radius + 1.5).min(w * 0.5).min(h * 0.5).max(0.0);
            b.rect_geo.SetSize(Vector2::new(w, h))?;
            b.rect_geo.SetCornerRadius(Vector2::new(cr, cr))?;
            b.shape
                .SetOffset(Vector2::new(rect.x as f32 - 1.5, rect.y as f32 - 1.5))?;
            if b.kind != 1 {
                b.shape.SetGeometry(&b.rect_geo)?;
                b.kind = 1;
            }
        }
        1 => {
            let cx = rect.x as f32 + rect.width as f32 * 0.5;
            let cy = rect.y as f32 + rect.height as f32 * 0.5;
            b.ell_geo.SetCenter(Vector2::new(cx, cy))?;
            b.ell_geo.SetRadius(Vector2::new(
                rect.width as f32 * 0.5 + 1.5,
                rect.height as f32 * 0.5 + 1.5,
            ))?;
            b.shape.SetOffset(Vector2::new(0.0, 0.0))?;
            if b.kind != 2 {
                b.shape.SetGeometry(&b.ell_geo)?;
                b.kind = 2;
            }
        }
        _ => {
            let pts = poly_screen.unwrap_or_default();
            let (p, src) = unsafe { make_composition_path(&b.factory, &pts)? };
            b.path_geo.SetPath(&p)?;
            b.shape.SetOffset(Vector2::new(0.0, 0.0))?;
            if b.kind != 3 {
                b.shape.SetGeometry(&b.path_geo)?;
                b.kind = 3;
            }
            b.path_keep = Some((p, src));
        }
    }
    b.last_sig = Some(sig);
    if !b.visible {
        b.visual.SetIsVisible(true)?;
        b.visible = true;
    }
    Ok(())
}

/// D34 P-3/P-4：自由形边框多边形（归一化 uv → 屏幕物理坐标并外扩 1.5px）。
/// apply（静态几何）与 PathKeyFrameAnimation 终点路径共用同一几何口径。
fn free_border_points(uv: &[[f32; 2]], rect: Rect) -> Result<Vec<[f32; 2]>> {
    let mapped: Vec<[f32; 2]> = uv
        .iter()
        .map(|p| {
            [
                rect.x as f32 + p[0] * rect.width as f32,
                rect.y as f32 + p[1] * rect.height as f32,
            ]
        })
        .collect();
    let off = offset_closed_polygon(&mapped, 1.5);
    if off.len() < 3 {
        return Err(Error::new(E_FAIL, "free border polygon degenerate"));
    }
    Ok(off)
}

/// D34 P-3：成品图边框 ShapeVisual 更新（rect=圆角矩形 / ellipse=椭圆 / free=路径）。
/// 几何口径见 `apply_border_geometry`；此处按当前 result.rect/radius 更新。失败 →
/// Err（调用方降级整帧）。
fn update_border(s: &mut LayerState) -> Result<()> {
    let rb = s.result.as_ref().map(|p| (p.shape, p.rect, p.radius));
    let active = match rb {
        Some((sh, _, _)) => sh != 2 || s.result_sd.is_some(),
        None => false,
    };
    if !active {
        if let Some(b) = s
            .ctx
            .winrt
            .as_mut()
            .and_then(|w| w.border.as_mut())
        {
            if b.visible {
                b.visual.SetIsVisible(false)?;
                b.visible = false;
            }
        }
        return Ok(());
    }
    let (shape, rect, radius) = rb.unwrap();
    let gen = s.result_gen;
    let free_uv = s.result_free_uv.clone();
    let b = s
        .ctx
        .winrt
        .as_mut()
        .and_then(|w| w.border.as_mut())
        .ok_or(Error::from(E_FAIL))?;
    apply_border_geometry(b, shape, rect, radius, free_uv.as_deref(), gen)
}

// ====================== D34 P-4：合成器 380ms 时间线（姿态层） ======================

/// D34 P-4：停掉四层上的合成器姿态动画（位置/缩放/透明度/边框几何），并按需清
/// 自由形终点路径保活。收口、Reset、Dismiss、降级时调用——之后由静态终值/整帧
/// 路径接管，不留下动画覆盖（不崩溃）。
fn stop_compositor_place_anims(s: &mut LayerState) {
    let Some(w) = s.ctx.winrt.as_mut() else {
        return;
    };
    if let Some(b) = w.blur.as_ref() {
        let _ = b.sprite.StopAnimation(&HSTRING::from("Opacity"));
    }
    if let Some(rv) = w.result.as_ref() {
        let _ = rv.sprite.StopAnimation(&HSTRING::from("Offset"));
        let _ = rv.sprite.StopAnimation(&HSTRING::from("Scale"));
        let _ = rv.sprite.SetScale(Vector3::new(1.0, 1.0, 1.0));
    }
    if let Some(b) = w.border.as_mut() {
        let _ = b.shape.StopAnimation(&HSTRING::from("Offset"));
        let _ = b.rect_geo.StopAnimation(&HSTRING::from("Size"));
        let _ = b.rect_geo.StopAnimation(&HSTRING::from("CornerRadius"));
        let _ = b.ell_geo.StopAnimation(&HSTRING::from("Center"));
        let _ = b.ell_geo.StopAnimation(&HSTRING::from("Radius"));
        let _ = b.path_geo.StopAnimation(&HSTRING::from("Path"));
        b.anim_path_end = None;
        // D51：廉价边框过渡收口/中止 → 隐藏廉价层；清 last_sig 让随后的 update_border
        // 按当前 result 终态几何重建并显示现 ShapeVisual 边框（终态像素与改前一致）。
        b.last_sig = None;
    }
    if let Some(cb) = w.cheap.as_mut() {
        cheap_border_hide(cb);
    }
}

/// D34 P-4：时间线起步前把结果层/边框放到起点 Pose（=选区原位），blur 静态
/// opacity=0。内容 surface 已按终态几何渲染好，这里只改姿态属性（不内容重绘）。
fn apply_compositor_start_pose(s: &mut LayerState) -> Result<()> {
    let Some((from, to, radius0, bezier)) = s
        .place_anim
        .as_ref()
        .map(|a| (a.from, a.to, a.radius0, a.bezier))
    else {
        return Ok(());
    };
    let tl = place_pose_timeline(from, to, radius0, bezier);
    let Some(shape) = s.result.as_ref().map(|p| p.shape) else {
        return Ok(());
    };
    let free_uv = s.result_free_uv.clone();
    let gen = s.result_gen;
    let border_active = shape != 2 || s.result_sd.is_some();
    // D51/D53：缩放过渡（尺寸变化）的廉价边框计划——矩形 4 边+弧角；椭圆 128 段；
    // 自由形路径分段+顶点圆角连接点。1:1 平移/几何不可用 → None（回退现路径）。
    let cheap_plan = if border_active {
        cheap_frame_plan(shape, from, to, free_uv.as_deref())
    } else {
        None
    };
    let wc = s
        .ctx
        .winrt
        .as_mut()
        .ok_or_else(|| Error::from(E_FAIL))?;
    let cheap_on = cheap_plan.is_some() && wc.cheap.is_some();
    if let Some(b) = wc.blur.as_mut() {
        b.sprite.SetOpacity(0.0)?;
        b.opacity = 0.0;
    }
    if let Some(rv) = wc.result.as_mut() {
        let (sx, sy) = tl.start_scale;
        rv.sprite
            .SetSize(Vector2::new(tl.final_rect.width as f32, tl.final_rect.height as f32))?;
        rv.sprite
            .SetOffset(Vector3::new(tl.start_rect.x as f32, tl.start_rect.y as f32, 0.0))?;
        rv.sprite.SetScale(Vector3::new(sx, sy, 1.0))?;
        rv.sprite.SetIsVisible(true)?;
        rv.offset = (tl.start_rect.x as f32, tl.start_rect.y as f32);
        rv.size = (tl.final_rect.width as f32, tl.final_rect.height as f32);
        rv.visible = true;
    }
    if let Some(b) = wc.border.as_mut() {
        if border_active {
            if cheap_on {
                // 过渡期由廉价边框层绘制；现 ShapeVisual 边框隐藏，收口后恢复精确终态。
                if b.visible {
                    b.visual.SetIsVisible(false)?;
                    b.visible = false;
                }
                b.last_sig = None;
            } else {
                apply_border_geometry(
                    b,
                    shape,
                    tl.start_rect,
                    tl.start_radius,
                    free_uv.as_deref(),
                    gen,
                )?;
            }
        } else if b.visible {
            b.visual.SetIsVisible(false)?;
            b.visible = false;
        }
    }
    if let Some(plan) = cheap_plan.as_ref() {
        if wc.cheap.is_some() {
            let compositor = wc.compositor.clone();
            let root = wc.root.clone();
            if let Some(cb) = wc.cheap.as_mut() {
                match plan {
                    CheapFrame::Rect => {
                        // 固定弧角半径 = 终态圆角（D43 来源的最终物理半径）；弧角只平移、
                        // 只按此半径建一次几何；边条长度/位置按 e=0 起点设置。
                        unsafe { cheap_border_set_radius(cb, tl.final_radius)? };
                        let (e0, c0) = cheap_border_parts_at(from, to, tl.final_radius, 0.0);
                        cheap_border_set_pose(cb, &e0, &c0)?;
                    }
                    CheapFrame::Ring { .. } => {
                        cheap_border_set_ring_pose(cb, &compositor, &root, plan)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// D34 P-4：内容 surface 已提交后，在同一 380ms 时间线上发全部合成器动画
/// （blur Opacity 0→1 / result Offset+Scale / border 几何、shape Offset），然后
/// 立即泵一次 DispatcherQueue。之后动画在合成器线程演，应用 0 Present。
/// 任一 StartAnimation 失败 → Err（调用方降级整帧；旧逐拍路径接管）。
fn start_compositor_place_animation(s: &mut LayerState) -> Result<()> {
    let Some((from, to, radius0, bezier, dur_ms)) = s.place_anim.as_ref().and_then(|a| {
        (a.compositor && !a.started).then_some((a.from, a.to, a.radius0, a.bezier, a.dur_ms))
    }) else {
        return Ok(());
    };
    let shape = s.result.as_ref().map(|p| p.shape).unwrap_or(0);
    let free_uv = s.result_free_uv.clone();
    let gen = s.result_gen;
    let border_active = shape != 2 || s.result_sd.is_some();
    let tl = place_pose_timeline(from, to, radius0, bezier);
    // D51/D53：缩放过渡走廉价边框层（与 apply_compositor_start_pose 同一份计划）。
    let cheap_plan = if border_active {
        cheap_frame_plan(shape, from, to, free_uv.as_deref())
    } else {
        None
    };
    let cheap_on = cheap_plan.is_some()
        && s
            .ctx
            .winrt
            .as_ref()
            .map(|w| w.cheap.is_some())
            .unwrap_or(false);
    let dur = TimeSpan {
        Duration: dur_ms.max(1) as i64 * 10_000,
    };
    let compositor = s
        .ctx
        .winrt
        .as_ref()
        .ok_or_else(|| Error::from(E_FAIL))?
        .compositor
        .clone();
    let easing: CompositionEasingFunction = compositor
        .CreateCubicBezierEasingFunction(
            Vector2::new(bezier[0], bezier[1]),
            Vector2::new(bezier[2], bezier[3]),
        )?
        .cast()?;
    // D34 P-5：姿态更新计数 = 起步提交的姿态动画轨数（合成器逐帧推进应用不可计）。
    let mut pose_tracks: u32 = 0;
    {
        let wc = s
            .ctx
            .winrt
            .as_mut()
            .ok_or_else(|| Error::from(E_FAIL))?;
        // 1) bg blur：Opacity 0→1（与旧 blur_mix 同一条时间线）。
        if let Some(b) = wc.blur.as_ref() {
            let a = compositor.CreateScalarKeyFrameAnimation()?;
            a.InsertKeyFrameWithEasingFunction(1.0, tl.final_opacity, &easing)?;
            a.SetDuration(dur)?;
            b.sprite.StartAnimation(&HSTRING::from("Opacity"), &a)?;
            pose_tracks += 1;
        }
        // 2) result：Offset 起点→终点，Scale 起点→1（Size 恒为终态尺寸）。
        if let Some(rv) = wc.result.as_ref() {
            let off = compositor.CreateVector3KeyFrameAnimation()?;
            off.InsertKeyFrameWithEasingFunction(
                1.0,
                Vector3::new(tl.final_rect.x as f32, tl.final_rect.y as f32, 0.0),
                &easing,
            )?;
            off.SetDuration(dur)?;
            rv.sprite.StartAnimation(&HSTRING::from("Offset"), &off)?;
            pose_tracks += 1;
            let scl = compositor.CreateVector3KeyFrameAnimation()?;
            scl.InsertKeyFrameWithEasingFunction(
                1.0,
                Vector3::new(tl.final_scale.0, tl.final_scale.1, 1.0),
                &easing,
            )?;
            scl.SetDuration(dur)?;
            rv.sprite.StartAnimation(&HSTRING::from("Scale"), &scl)?;
            pose_tracks += 1;
        }
        // 3) border：按形状做几何/shape 级动画；线宽 3px（IsStrokeNonScaling）不变。
        if border_active {
            if cheap_on {
                // D51/D53：缩放过渡只用廉价层（矩形 4 边+弧角 / 椭圆段 / 自由形段+
                // 连接点，全部变换-only）；现 ShapeVisual 边框保持隐藏，不发几何动画。
                if let Some(cb) = wc.cheap.as_ref() {
                    match cheap_plan.as_ref() {
                        Some(CheapFrame::Rect) => {
                            let (e1, c1) = cheap_border_parts_at(from, to, tl.final_radius, 1.0);
                            pose_tracks +=
                                cheap_border_animate(cb, &compositor, &easing, dur, &e1, &c1)?;
                        }
                        Some(ring) => {
                            pose_tracks +=
                                cheap_border_animate_ring(cb, &compositor, &easing, dur, ring)?;
                        }
                        None => {}
                    }
                }
            } else {
            let b = wc.border.as_mut().ok_or_else(|| Error::from(E_FAIL))?;
            match shape {
                0 => {
                    // Rect = RoundedRectangleGeometry：Size + CornerRadius，shape Offset。
                    let w = to.width as f32 + 3.0;
                    let h = to.height as f32 + 3.0;
                    let cr = (tl.final_radius + 1.5).min(w * 0.5).min(h * 0.5).max(0.0);
                    let sz = compositor.CreateVector2KeyFrameAnimation()?;
                    sz.InsertKeyFrameWithEasingFunction(1.0, Vector2::new(w, h), &easing)?;
                    sz.SetDuration(dur)?;
                    b.rect_geo.StartAnimation(&HSTRING::from("Size"), &sz)?;
                    pose_tracks += 1;
                    let cr_anim = compositor.CreateVector2KeyFrameAnimation()?;
                    cr_anim.InsertKeyFrameWithEasingFunction(
                        1.0,
                        Vector2::new(cr, cr),
                        &easing,
                    )?;
                    cr_anim.SetDuration(dur)?;
                    b.rect_geo
                        .StartAnimation(&HSTRING::from("CornerRadius"), &cr_anim)?;
                    pose_tracks += 1;
                    let so = compositor.CreateVector2KeyFrameAnimation()?;
                    so.InsertKeyFrameWithEasingFunction(
                        1.0,
                        Vector2::new(to.x as f32 - 1.5, to.y as f32 - 1.5),
                        &easing,
                    )?;
                    so.SetDuration(dur)?;
                    b.shape.StartAnimation(&HSTRING::from("Offset"), &so)?;
                    pose_tracks += 1;
                }
                1 => {
                    // Ellipse = CompositionEllipseGeometry：Center + Radius。
                    let cx = to.x as f32 + to.width as f32 * 0.5;
                    let cy = to.y as f32 + to.height as f32 * 0.5;
                    let ce = compositor.CreateVector2KeyFrameAnimation()?;
                    ce.InsertKeyFrameWithEasingFunction(1.0, Vector2::new(cx, cy), &easing)?;
                    ce.SetDuration(dur)?;
                    b.ell_geo.StartAnimation(&HSTRING::from("Center"), &ce)?;
                    pose_tracks += 1;
                    let ra = compositor.CreateVector2KeyFrameAnimation()?;
                    ra.InsertKeyFrameWithEasingFunction(
                        1.0,
                        Vector2::new(
                            to.width as f32 * 0.5 + 1.5,
                            to.height as f32 * 0.5 + 1.5,
                        ),
                        &easing,
                    )?;
                    ra.SetDuration(dur)?;
                    b.ell_geo.StartAnimation(&HSTRING::from("Radius"), &ra)?;
                    pose_tracks += 1;
                }
                _ => {
                    // Free = CompositionPathGeometry：起点→终点路径关键帧（同一拓扑）。
                    let uv = free_uv
                        .as_deref()
                        .ok_or_else(|| Error::new(E_FAIL, "free border polygon missing"))?;
                    let start_path = b
                        .path_keep
                        .as_ref()
                        .map(|(p, _)| p.clone())
                        .ok_or_else(|| Error::new(E_FAIL, "free border start path missing"))?;
                    let end_pts = free_border_points(uv, to)?;
                    let (end_path, end_src) =
                        unsafe { make_composition_path(&b.factory, &end_pts)? };
                    let pa = compositor.CreatePathKeyFrameAnimation()?;
                    pa.InsertKeyFrame(0.0, &start_path)?;
                    pa.InsertKeyFrameWithEasingFunction(1.0, &end_path, &easing)?;
                    pa.SetDuration(dur)?;
                    b.path_geo.StartAnimation(&HSTRING::from("Path"), &pa)?;
                    pose_tracks += 1;
                    b.anim_path_end = Some((end_path, end_src));
                }
            }
            }
        }
    }
    // 同批 4 层 StartAnimation 已完成：立即泵一次 DQ 提交（spike 结论；之后不逐帧
    // 泵、不 Present）。t0 取发令时刻，收口计时与动画时钟同源。
    let t_start = std::time::Instant::now();
    unsafe { pump_winrt_batch(30) };
    let prep = s.anim_stats.delta(&s.anim_base_stats);
    s.anim_base_stats = s.anim_stats;
    s.anim_present_base = s.ctx.presented.get();
    // 动画窗口从起表时刻开始计：姿态轨在起步提交，计入本段动画窗口（内容准备不计）。
    s.anim_stats.pose_updates = s.anim_stats.pose_updates.wrapping_add(pose_tracks);
    s.anim_t0 = Some(t_start);
    if let Some(a) = s.place_anim.as_mut() {
        a.started = true;
        a.t0 = t_start;
        a.last_e = 0.0;
    }
    crate::nlog!(
        "[hdr-layer] ★ D34 P-4 合成器时间线起步（内容就绪后起表）：from=({},{} {}x{}) → to=({},{} {}x{}) {}ms 曲线=({:.2},{:.2},{:.2},{:.2}) shape={} gen={}；时间线前内容准备 recompose={}次 compose重建={} mask重建={} sd重建={} 内容重建={}次 姿态更新={}轨（起步提交）；四层动画：blur Opacity 0→1 / result Offset+Scale / border {}{}；已泵 DQ 一次，动画期应用 0 Present",
        from.x, from.y, from.width, from.height,
        to.x, to.y, to.width, to.height,
        dur_ms, bezier[0], bezier[1], bezier[2], bezier[3], shape, gen,
        prep.recompose_calls, prep.compose_builds, prep.mask_rebuilds, prep.sd_builds,
        prep.content_rebuilds, pose_tracks,
        match shape {
            0 if cheap_on => "Rect 廉价边框（4 边 sprite 1D Scale+Offset + 4 角固定半径弧角）",
            1 if cheap_on => "Ellipse 廉价边框（128 段 3px 精灵段 1D Scale+Offset）",
            2 if cheap_on => "Free 廉价边框（路径分段 3px 精灵 + 圆角连接点，变换-only）",
            0 => "Rect Size+CornerRadius+shape Offset",
            1 => "Ellipse Center+Radius",
            _ => "Free PathKeyFrame",
        },
        if border_active { "" } else { "（边框未激活）" }
    );
    Ok(())
}

/// D34 P-4：合成器时间线收口——停动画、按当前 result.rect 落静态终值（Scale=1、
/// blur Opacity=目标值），清 place_anim，返回 done 回调。置脏由调用方统一做。
fn finalize_compositor_place_animation(
    s: &mut LayerState,
) -> Option<std::sync::mpsc::Sender<bool>> {
    stop_compositor_place_anims(s);
    let target = if s.stage == Stage::Annotate {
        s.blur_mix.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if let Some(wc) = s.ctx.winrt.as_mut() {
        if let Some(b) = wc.blur.as_mut() {
            let _ = b.sprite.SetOpacity(target);
            b.opacity = target;
        }
    }
    s.place_anim.take().and_then(|a| a.done)
}

/// 矩形选区的合成器 Clip 根因修复（2026-12-31）：
/// Awake + 矩形选区 + 无窗口 hover + WinRT 分层可用时启用（不要求后端手势：
/// 新建、移动、缩放以及前端 `Cmd::Dim` 驱动的拖动都走这里）。
/// 激活期间压暗底静态（bg sharp=全压暗），全亮冻结帧烘在 blur surface；洞只是一个
/// 选区大小的小 SpriteVisual（采样该 surface 的对应子矩形）。洞变化只改小视觉的
/// Offset/Size/Brush.Offset + 四条虚线边；零 D3D 重绘、零 Present，且 DWM 的脏区
/// 只有选区旧/新位置（不再整窗跨适配器重合成）。
/// 边界变化一律只在合成器属性层提交，退出后沿用原 CSDim+PSMain 路径重绘一次。
fn selection_clip_eligible(s: &LayerState) -> bool {
    let Some(sel) = s.sel_hole.as_ref() else {
        return false;
    };
    s.overlay_visible
        && matches!(s.stage, Stage::Awake)
        && s.hole.is_some()
        // 0.1.17：三种选区形状（矩形/椭圆/自由形）统一走独立亮框快路径；自由形需有效点列。
        // region 只由 hover 产生、不会是选区（sel 源优先于 hover 源），这里再按形状白名单挡一层。
        && sel.mode <= crate::core::mask::SHAPE_FREE
        && (sel.mode != crate::core::mask::SHAPE_FREE || sel.poly.len() >= 3)
        // 只接管“纯选区编辑态”：成品图/过渡动画/压暗渐入/窗口 hover 过渡
        // 任一在场都继续走 PSMain（否则静态内容会冻住这些动画的中间值）。
        && s.result.is_none()
        && s.place_anim.is_none()
        && s.dim_fade.is_none()
        && s.hover.is_none()
        && s.hover_pose.is_none()
        && s.hover_anim.is_none()
        && s.hover_dim_w0.is_none()
        && s.ctx
            .winrt
            .as_ref()
            .map(|w| w.split && w.blur.is_some() && w.reveal_window.is_some())
            .unwrap_or(false)
}

unsafe fn apply_reveal_visuals(s: &mut LayerState) -> Result<()> {
    let hole = s.hole;
    let z = s.hint.map(|h| h.zone).unwrap_or(edge_hint::Zone::None);
    let (ox, oy) = s.ctx.union_origin;
    let d3d_ctx = s.ctx.ctx.clone();
    let Some(wc) = s.ctx.winrt.as_mut() else {
        return Ok(());
    };
    let Some(rw) = wc.reveal_window.as_mut() else {
        return Ok(());
    };
    let hide = |rw: &mut RevealWindow| {
        if rw.visible {
            let _ = ShowWindow(rw.hwnd, SW_HIDE);
            rw.visible = false;
        }
    };
    let Some(hl) = hole else {
        hide(rw);
        return Ok(());
    };
    let x = hl.x as f32;
    let y = hl.y as f32;
    let ww = hl.width as f32;
    let hh = hl.height as f32;
    if !(ww > 0.0 && hh > 0.0) {
        hide(rw);
        return Ok(());
    }
    use crate::core::edge_hint::{Zone, BORDER_WIDTH_PX, HOVER_WIDTH_PX};
    let margin = HOVER_WIDTH_PX;
    let mi = margin as i32;

    // ---- 0.1.16：原生尺寸标签（小 BGRA8 surface，D2D/DirectWrite 胶囊）----
    // 只在文本或所在屏缩放变化时重画；移动选区/仅悬停不重画。标签与亮框同属这个
    // 小 top-level 窗口，拖拽期间主窗口与全并集 WebView2 都不变 → DWM 只重合成小窗。
    let mons = crate::core::sys::monitors::enumerate();
    let sx0 = ox + hl.x; // 选区原点（屏幕物理 px）
    let sy0 = oy + hl.y;
    let cx = sx0 + hl.width / 2;
    let cy = sy0 + hl.height / 2;
    let mon = mons
        .iter()
        .find(|m| {
            cx >= m.rect.x
                && cx < m.rect.x + m.rect.width
                && cy >= m.rect.y
                && cy < m.rect.y + m.rect.height
        })
        .or_else(|| {
            mons.iter().find(|m| {
                sx0 >= m.rect.x
                    && sx0 < m.rect.x + m.rect.width
                    && sy0 >= m.rect.y
                    && sy0 < m.rect.y + m.rect.height
            })
        })
        .or_else(|| mons.first());
    let scale = mon.map(|m| m.scale).unwrap_or(1.0) as f32;
    let text = format!("{} × {} px", hl.width, hl.height);
    if rw.label_text != text || rw.label_h <= 0.0 {
        let mut ok = false;
        let mut err_note = String::new();
        let surf_res: Result<IDXGISurface> = rw.label_tex.cast();
        match surf_res {
            Ok(surface) => match rw.label_renderer.render_label_bgra(
                &surface,
                &text,
                scale as f64,
                LABEL_TEX_W,
                LABEL_TEX_H,
            ) {
                Ok((lw, lh)) => {
                    rw.label_w = lw as f32;
                    rw.label_h = lh as f32;
                    rw.label_text = text.clone();
                    let bb_res: Result<ID3D11Texture2D> = rw.label_swap.GetBuffer(0);
                    match bb_res {
                        Ok(bb) => {
                            d3d_ctx.CopyResource(&bb, &rw.label_tex);
                            let _ = rw.label_swap.Present(0, DXGI_PRESENT(0));
                            ok = true;
                        }
                        Err(e) => err_note = format!("GetBuffer {e:?}"),
                    }
                }
                Err(e) => err_note = format!("render {e:?}"),
            },
            Err(e) => err_note = format!("cast {e:?}"),
        }
        if !ok {
            static LABEL_WARN: std::sync::Once = std::sync::Once::new();
            LABEL_WARN.call_once(|| {
                crate::nlog_warn!("[hdr-layer] 选区尺寸标签渲染失败（仅隐藏标签，不影响调整）: {err_note}");
            });
            rw.label_w = 0.0;
            rw.label_h = 0.0;
            rw.label_text = text;
        }
    }

    // ---- 小窗口矩形 = 亮框（选区+4px 边环） ∪ 尺寸标签矩形 ----
    let hole_rect = (
        sx0 - mi,
        sy0 - mi,
        hl.width + 2 * mi,
        hl.height + 2 * mi,
    );
    let (mut wx, mut wy) = (hole_rect.0, hole_rect.1);
    let mut wx2 = hole_rect.0 + hole_rect.2;
    let mut wy2 = hole_rect.1 + hole_rect.3;
    let mut label_rect: Option<(i32, i32, i32, i32)> = None;
    if rw.label_w > 0.0 && rw.label_h > 0.0 {
        let lw = rw.label_w.ceil() as i32;
        let lh = rw.label_h.ceil() as i32;
        let (wa_x, wa_y, wa_w) = mon
            .map(|m| (m.work_rect.x, m.work_rect.y, m.work_rect.width))
            .unwrap_or((ox, oy, hl.width + 2 * mi));
        let gap_above = (8.0 * scale).round() as i32; // 旧 DOM：28 − 19.5 ≈ 8.5 逻辑 px
        let gap_below = (6.0 * scale).round() as i32;
        let lx = if lw < wa_w {
            sx0.clamp(wa_x, wa_x + wa_w - lw)
        } else {
            wa_x
        };
        let above_y = sy0 - lh - gap_above;
        let ly = if above_y >= wa_y {
            above_y
        } else {
            sy0 + gap_below
        };
        label_rect = Some((lx, ly, lw, lh));
        wx = wx.min(lx);
        wy = wy.min(ly);
        wx2 = wx2.max(lx + lw);
        wy2 = wy2.max(ly + lh);
    }
    let win_w = (wx2 - wx).max(1);
    let win_h = (wy2 - wy).max(1);

    if !rw.visible {
        let _ = ShowWindow(rw.hwnd, SW_SHOWNOACTIVATE);
        rw.visible = true;
    }
    SetWindowPos(
        rw.hwnd,
        None,
        wx,
        wy,
        win_w,
        win_h,
        SWP_NOZORDER | SWP_NOACTIVATE,
    )?;

    // ---- 窗口局部坐标：选区在窗口内的位置随标签是否在上方/左右钳制而变化 ----
    let hole_local_x = sx0 - wx;
    let hole_local_y = sy0 - wy;
    // 冻结帧 1:1：小视觉只覆盖选区，brush 平移使冻结帧的选区原点对到视觉左上角。
    rw.frame.SetIsVisible(true)?;
    rw.frame.SetOffset(Vector3::new(
        hole_local_x as f32,
        hole_local_y as f32,
        0.0,
    ))?;
    rw.frame.SetSize(Vector2::new(ww, hh))?;
    rw.frame_brush.SetOffset(Vector2::new(-x, -y))?;

    let hover = [
        matches!(z, Zone::Top | Zone::TopLeft | Zone::TopRight),
        matches!(z, Zone::Bottom | Zone::BottomLeft | Zone::BottomRight),
        matches!(z, Zone::Left | Zone::TopLeft | Zone::BottomLeft),
        matches!(z, Zone::Right | Zone::TopRight | Zone::BottomRight),
    ];
    // 角区命中时两条相邻边一起加粗/提亮（PSMain 只提亮角区局部像素，
    // 这里取整边近似——反馈方向一致，不引入额外细分 visual）。
    let th = [0, 1, 2, 3].map(|i| {
        if hover[i] {
            HOVER_WIDTH_PX
        } else {
            BORDER_WIDTH_PX
        }
    });
    // [上, 下, 左, 右] 环在选区外侧；窗口局部原点 = 窗口矩形左上。
    // 虚线相位：PSMain 水平边取 px-bb.x、垂直边取 py-bb.y；亮框可视化始终比选区
    // 外扩 margin（窗口局部 x = hole_local_x - margin 对应屏幕 sx0 - margin），
    // 渐变起点已偏移 margin，所以标签把窗口撑大也不改变虚线相位。
    let geo = [
        (
            (hole_local_x - mi) as f32,
            (hole_local_y as f32) - th[0],
            ww + 2.0 * margin,
            th[0],
        ),
        (
            (hole_local_x - mi) as f32,
            (hole_local_y as f32) + hh,
            ww + 2.0 * margin,
            th[1],
        ),
        (
            (hole_local_x as f32) - th[2],
            (hole_local_y - mi) as f32,
            th[2],
            hh + 2.0 * margin,
        ),
        (
            (hole_local_x as f32) + ww,
            (hole_local_y - mi) as f32,
            th[3],
            hh + 2.0 * margin,
        ),
    ];
    // 0.1.17：形状分派——矩形用四条渐变虚线边；椭圆/自由形用几何裁剪 + 轮廓虚线。
    // 三种形状共用同一个小亮框窗口、同一冻结帧源与原生尺寸标签；不再按形状分呈现路径。
    let sel_mode = s.sel_hole.as_ref().map(|h| h.mode).unwrap_or(0);
    let sel_poly = s.sel_hole.as_ref().map(|h| h.poly.clone()).unwrap_or_default();
    if sel_mode == 0 {
        // 矩形：清掉可能残留的形状裁剪，显示四条渐变虚线边。
        if rw.clip_kind != 0 {
            rw.frame.SetClip(None::<&CompositionClip>)?;
            rw.clip_kind = 0;
        }
        rw.shape_visual.SetIsVisible(false)?;
        rw.shape_sig = None;
        let rb = &mut rw.border;
        for (sp, (ex, ey, ew, eh)) in rb.edges.iter().zip(geo.iter()) {
            sp.SetIsVisible(true)?;
            sp.SetOffset(Vector3::new(*ex, *ey, 0.0))?;
            sp.SetSize(Vector2::new(*ew, *eh))?;
        }
        // 悬停提亮：PSMain 对命中区 `bc × 1.25`（线性域）。改实段两处 stop 的颜色；
        // 只在该边 hover 状态翻转时提交一次（非逐帧）。
        for (i, &hv) in hover.iter().enumerate() {
            if rb.hover[i] != hv {
                let k = if hv { 1.25 } else { 1.0 };
                let c = edge_hint::BORDER_COLOR_LINEAR;
                let col = Color {
                    A: 255,
                    R: linear_to_srgb_u8(c[0] * k),
                    G: linear_to_srgb_u8(c[1] * k),
                    B: linear_to_srgb_u8(c[2] * k),
                };
                let stops = rb.brushes[i].ColorStops()?;
                stops.GetAt(0)?.SetColor(col)?;
                stops.GetAt(1)?.SetColor(col)?;
                rb.hover[i] = hv;
            }
        }
    } else {
        // 椭圆 / 自由形：隐藏矩形边，frame 按形状裁剪（只显示形状内的原始亮帧），
        // 轮廓由 ShapeVisual 沿几何边界描虚线。轮廓几何在选区 bbox 局部坐标中建立，
        // 移动时只需改 shape_stroke 的 Offset（与 frame 同一局部原点）。
        for sp in rw.border.edges.iter() {
            sp.SetIsVisible(false)?;
        }
        // 只有边/角命中区才高亮（Inside/Outside 只是光标态，不应让轮廓常亮加粗）。
        let hover_any = !matches!(z, Zone::None | Zone::Inside | Zone::Outside);
        let sth = if hover_any {
            HOVER_WIDTH_PX
        } else {
            BORDER_WIDTH_PX
        };
        // free 点列（并集坐标）→ 选区 bbox 局部坐标；椭圆忽略点列。
        let local_poly: Vec<[f32; 2]> = if sel_mode == crate::core::mask::SHAPE_FREE {
            sel_poly
                .iter()
                .map(|p| [p[0] - hl.x as f32, p[1] - hl.y as f32])
                .collect()
        } else {
            Vec::new()
        };
        let sig = RevealShapeSig {
            mode: sel_mode,
            x: hl.x,
            y: hl.y,
            w: hl.width,
            h: hl.height,
            hover: hover_any,
            poly: local_poly.clone(),
        };
        if rw.shape_sig.as_ref() != Some(&sig) {
            // 仅几何/形状/hover 变化才重建（纯移动只改下面两处 Offset）。
            let k = if hover_any { 1.25 } else { 1.0 };
            let c = edge_hint::BORDER_COLOR_LINEAR;
            rw.shape_color.SetColor(Color {
                A: 255,
                R: linear_to_srgb_u8(c[0] * k),
                G: linear_to_srgb_u8(c[1] * k),
                B: linear_to_srgb_u8(c[2] * k),
            })?;
            rw.shape_stroke.SetStrokeThickness(sth)?;
            let dashes = rw.shape_stroke.StrokeDashArray()?;
            dashes.Clear()?;
            dashes.Append(edge_hint::DASH_ON_PX / sth)?;
            dashes.Append(
                (edge_hint::DASH_PERIOD_PX - edge_hint::DASH_ON_PX) / sth,
            )?;
            if sel_mode == crate::core::mask::SHAPE_ELLIPSE {
                let center = Vector2::new(ww * 0.5, hh * 0.5);
                rw.clip_ellipse.SetCenter(center)?;
                rw.clip_ellipse.SetRadius(Vector2::new(ww * 0.5, hh * 0.5))?;
                // 轮廓中心同椭圆；半径 + th/2 → 描边（宽 th）内侧贴住选区边界、向外扩。
                rw.shape_ellipse.SetCenter(center)?;
                rw.shape_ellipse
                    .SetRadius(Vector2::new(ww * 0.5 + sth * 0.5, hh * 0.5 + sth * 0.5))?;
                rw.shape_stroke.SetGeometry(&rw.shape_ellipse)?;
                if rw.clip_kind != 1 {
                    rw.shape_clip.SetGeometry(&rw.clip_ellipse)?;
                    rw.frame.SetClip(&rw.shape_clip)?;
                    rw.clip_kind = 1;
                }
            } else {
                let (raw, raw_src) = make_composition_path(&rw.shape_factory, &local_poly)?;
                rw.clip_path.SetPath(&raw)?;
                rw.clip_path_keep = Some((raw, raw_src));
                // 轮廓 = 外扩 th/2 的多边形（与椭圆同一“内贴边界、向外扩”口径）。
                let mut off = offset_closed_polygon(&local_poly, sth * 0.5);
                if off.len() < 3 {
                    off = local_poly.clone();
                }
                let (outline, outline_src) = make_composition_path(&rw.shape_factory, &off)?;
                rw.shape_path.SetPath(&outline)?;
                rw.shape_path_keep = Some((outline, outline_src));
                rw.shape_stroke.SetGeometry(&rw.shape_path)?;
                if rw.clip_kind != 2 {
                    rw.shape_clip.SetGeometry(&rw.clip_path)?;
                    rw.frame.SetClip(&rw.shape_clip)?;
                    rw.clip_kind = 2;
                }
            }
            rw.shape_sig = Some(sig);
        }
        rw.shape_stroke
            .SetOffset(Vector2::new(hole_local_x as f32, hole_local_y as f32))?;
        rw.shape_visual.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
        rw.shape_visual.SetSize(Vector2::new(win_w as f32, win_h as f32))?;
        rw.shape_visual.SetIsVisible(true)?;
    }
    // ---- 原生尺寸标签 sprite（停留在窗口局部坐标，随窗口移动）----
    match label_rect {
        Some((lx, ly, lw, lh)) => {
            rw.label_sprite.SetIsVisible(true)?;
            rw.label_sprite
                .SetOffset(Vector3::new((lx - wx) as f32, (ly - wy) as f32, 0.0))?;
            rw.label_sprite
                .SetSize(Vector2::new(lw as f32, lh as f32))?;
        }
        None => {
            rw.label_sprite.SetIsVisible(false)?;
        }
    }
    Ok(())
}

unsafe fn enter_reveal_selection(s: &mut LayerState) -> Result<()> {
    let (sc, blur_sc) = {
        let wc = s.ctx.winrt.as_ref().ok_or_else(|| Error::new(E_FAIL, "winrt absent"))?;
        let b = wc.blur.as_ref().ok_or_else(|| Error::new(E_FAIL, "blur absent"))?;
        (s.ctx.swapchain.clone(), b.swapchain.clone())
    };
    // bg sharp = 全压暗静态底（dim 已由 render_frame 全屏填成无洞压暗）
    draw_bg_layer(s, &sc, false, false, true)?;
    // blur surface 复用为亮框源：原始全亮内容（src_tex），不含边框/hover
    draw_bg_layer(s, &blur_sc, false, true, true)?;
    blur_sc.Present(0, DXGI_PRESENT(0)).ok()?;
    // 亮框由独立小窗口承载（主窗口 blur 层保持隐藏，专供 Annotate）
    apply_reveal_visuals(s)?;
    pump_winrt_batch(1);
    sc.Present(1, DXGI_PRESENT(0)).ok()?;
    note_present(&s.ctx);
    s.bg_sharp_dirty = false;
    s.bg_blur_dirty = false;
    s.result_dirty = false;
    s.dragging_clip_log();
    Ok(())
}

impl LayerState {
    fn dragging_clip_log(&self) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            crate::nlog!(
                "[hdr-layer] ★ 选区（矩形/椭圆/自由形）走独立亮框窗口：主窗口压暗底静态 Present 一次，拖动只移动/缩放选区大小的独立窗口（零 D3D 重绘、零 Present；DWM 只重合成小窗口新旧位置，主窗口与另一块屏不再被重合成）"
            );
        });
    }
}

unsafe fn exit_reveal_selection(s: &mut LayerState) -> Result<()> {
    if let Some(wc) = s.ctx.winrt.as_mut() {
        if let Some(rw) = wc.reveal_window.as_mut() {
            if rw.visible {
                let _ = ShowWindow(rw.hwnd, SW_HIDE);
                rw.visible = false;
            }
            rw.frame.SetIsVisible(false)?;
            rw.label_sprite.SetIsVisible(false)?;
            rw.shape_visual.SetIsVisible(false)?;
            rw.shape_sig = None;
            for sp in rw.border.edges.iter() {
                sp.SetIsVisible(false)?;
            }
        }
    }
    s.reveal_clip_on = false;
    s.dim_dirty = true;
    s.dim_inited = false;
    s.last_hole = None;
    s.bg_sharp_dirty = true;
    s.mark_dirty();
    Ok(())
}

/// D34 P-3/P-4：分层渲染帧。只重绘内容脏的层；姿态/几何参数每拍同步；Present 仅发生
/// 在内容重绘的层上（静止仅视觉属性变化时 0 Present）。P-4 起过渡动画在合成器
/// 时间线上跑：待起表时本帧先把内容按终态几何一次烘好并 Present，再起表；之后
/// 动画期间不重绘内容、不 Present（旧逐拍路径仅在回退时保留）。
unsafe fn render_layers_inner(s: &mut LayerState) -> Result<()> {
    // 合成器时间线运行期间不切换内容：内容脏标记保留到收口后（非本轮主场景），
    // 不重绘/不 Present/不推进姿态；收口置脏后按最新状态统一重绘。
    if s
        .place_anim
        .as_ref()
        .map(|a| a.compositor && a.started)
        .unwrap_or(false)
    {
        return Ok(());
    }
    // 矩形选区 Clip 根因修复：激活后洞变化只更新 WinRT Clip/边框，直接返回
    // （无 D3D 重绘、无 Present；首次进入时静态内容 Present 一次）。
    if selection_clip_eligible(s) {
        if !s.reveal_clip_on {
            enter_reveal_selection(s)?;
            s.reveal_clip_on = true;
        } else {
            apply_reveal_visuals(s)?;
        }
        return Ok(());
    }
    let d48_t0 = std::time::Instant::now();
    let ann = s.stage == Stage::Annotate;
    // D34 P-4：内容就绪才起表——Stage Annotate + result 就位时把内容按终态几何
    // （to 矩形/终态圆角/blur_mix=1）一次烘好，本帧先画/呈现内容，再起时间线。
    let mut start_timeline = false;
    if s.place_anim
        .as_ref()
        .map(|a| a.compositor && !a.started)
        .unwrap_or(false)
        && s.stage == Stage::Annotate
        && s.result.is_some()
    {
        let (from, to, radius0, bezier) = s
            .place_anim
            .as_ref()
            .map(|a| (a.from, a.to, a.radius0, a.bezier))
            .unwrap_or((
                Rect { x: 0, y: 0, width: 1, height: 1 },
                Rect { x: 0, y: 0, width: 1, height: 1 },
                0.0,
                [0.0; 4],
            ));
        let tl = place_pose_timeline(from, to, radius0, bezier);
        if let Some(p) = s.result.as_mut() {
            p.rect = to;
            p.radius = tl.final_radius;
        }
        if let Some(p) = s.result_sdr.as_mut() {
            p.rect = to;
            p.radius = tl.final_radius;
        }
        s.last_move_rect = Some(to);
        s.blur_mix = 1.0;
        // 内容（compose Mix 域判定/圆角 SDF）在终态 rect/圆角上只算一次。
        recompose(s);
        start_timeline = true;
    }
    let need_result = s.result.is_some() && s.result_dirty;
    let pacer: u8 = if need_result {
        2
    } else if ann && s.bg_blur_dirty {
        1
    } else if s.bg_sharp_dirty {
        0
    } else {
        255
    };
    let mut drew_sharp = false;
    let mut drew_blur = false;
    let mut blur_sc: Option<IDXGISwapChain4> = None;
    let mut result_sc: Option<IDXGISwapChain4> = None;
    // 1) 结果层：先确保 surface 就位（首次/尺寸变）；内容脏则重绘（不在此 Present）
    if s.result.is_some() && ensure_result_surface(s)? {
        s.result_dirty = false;
    }
    let d48_t_ensure = std::time::Instant::now();
    let mut d48_t = d48_t_ensure;
    let mut d48_sharp_ms = 0.0f64;
    let mut d48_blur_ms = 0.0f64;
    let mut d48_result_ms = 0.0f64;
    // 2) 背景层内容重绘（只在内容脏时；不 Present）
    if s.bg_sharp_dirty {
        let sc = s.ctx.swapchain.clone();
        let t_bg = std::time::Instant::now();
        draw_bg_layer(s, &sc, false, false, false)?;
        s.anim_stats.content_rebuilds = s.anim_stats.content_rebuilds.wrapping_add(1);
        if drag_log_on() {
            s.drag.bg_us = s.drag.bg_us.wrapping_add(t_bg.elapsed().as_micros() as u64);
            s.drag.bg_drawn = true;
        }
        s.bg_sharp_dirty = false;
        drew_sharp = true;
        d48_sharp_ms = t_bg.elapsed().as_secs_f64() * 1000.0;
        d48_t = std::time::Instant::now();
    }
    if ann && s.bg_blur_dirty {
        let sc = s
            .ctx
            .winrt
            .as_ref()
            .and_then(|w| w.blur.as_ref().map(|b| b.swapchain.clone()))
            .ok_or(Error::from(E_FAIL))?;
        draw_bg_layer(s, &sc, true, false, false)?;
        s.anim_stats.content_rebuilds = s.anim_stats.content_rebuilds.wrapping_add(1);
        s.bg_blur_dirty = false;
        drew_blur = true;
        blur_sc = Some(sc);
        d48_blur_ms = d48_t.elapsed().as_secs_f64() * 1000.0;
        d48_t = std::time::Instant::now();
    }
    // 3) 结果层内容重绘（同尺寸 surface：只画不 Present，与姿态/边框变更一起提交）
    if s.result.is_some() {
        if s.result_dirty {
            if let Some(sc) = result_swapchain(s) {
                draw_result_content(s, &sc)?;
                s.anim_stats.content_rebuilds =
                    s.anim_stats.content_rebuilds.wrapping_add(1);
                result_sc = Some(sc);
            }
            s.result_dirty = false;
            d48_result_ms = d48_t.elapsed().as_secs_f64() * 1000.0;
            d48_t = std::time::Instant::now();
        }
    } else if s.result_dirty {
        clear_result_view(s)?;
        s.result_dirty = false;
    }
    let d48_t_before_present = std::time::Instant::now();
    let d48_pre_pose_ms = d48_t_before_present.duration_since(d48_t).as_secs_f64() * 1000.0;
    // 4) 姿态/几何参数（不重算内容）：blur opacity、result Offset/Size、边框几何。
    // P-4 待起表时先落起点 Pose（内容已按终态几何画好），随后由动画接管。
    let t_pose = std::time::Instant::now();
    if start_timeline {
        apply_compositor_start_pose(s)?;
    } else {
        update_pose_visuals(s)?;
        update_border(s)?;
    }
    if drag_log_on() {
        s.drag.pose_us = s.drag.pose_us.wrapping_add(t_pose.elapsed().as_micros() as u64);
    }
    let d48_pose_ms = t_pose.elapsed().as_secs_f64() * 1000.0;
    // 5) 一次 DispatcherQueue 批次刷新：让本拍视觉属性变更与随后 Present 的
    // surface 内容在同一个合成帧落地（否则属性晚一帧 → 边框/成品图错位一拍）。
    let t_pump = std::time::Instant::now();
    pump_winrt_batch(1);
    if drag_log_on() {
        s.drag.pump_us = s.drag.pump_us.wrapping_add(t_pump.elapsed().as_micros() as u64);
    }
    // 6) Present：先非节拍层（Present(0)），最后节拍层 Present(1)（一次 vsync
    // 阻塞，保持本步"仍按现有逐拍方式"的动画节拍；P-4 换合成器时间线后不再有）。
    if drew_sharp && pacer != 0 {
        let t_p = std::time::Instant::now();
        s.ctx.swapchain.Present(0, DXGI_PRESENT(0)).ok()?;
        note_present(&s.ctx);
        if drag_log_on() {
            s.drag.present_us = s.drag.present_us.wrapping_add(t_p.elapsed().as_micros() as u64);
            s.drag.presents = s.drag.presents.wrapping_add(1);
        }
    }
    if drew_blur && pacer != 1 {
        if let Some(sc) = blur_sc.as_ref() {
            let t_p = std::time::Instant::now();
            sc.Present(0, DXGI_PRESENT(0)).ok()?;
            note_present(&s.ctx);
            if drag_log_on() {
                s.drag.present_us = s.drag.present_us.wrapping_add(t_p.elapsed().as_micros() as u64);
                s.drag.presents = s.drag.presents.wrapping_add(1);
            }
        }
    }
    if let Some(sc) = result_sc.as_ref() {
        let sync = if pacer == 2 { 1 } else { 0 };
        let t_p = std::time::Instant::now();
        sc.Present(sync, DXGI_PRESENT(0)).ok()?;
        note_present(&s.ctx);
        if drag_log_on() {
            s.drag.present_us = s.drag.present_us.wrapping_add(t_p.elapsed().as_micros() as u64);
            s.drag.presents = s.drag.presents.wrapping_add(1);
        }
    }
    if drew_sharp && pacer == 0 {
        let t_p = std::time::Instant::now();
        let d46_log = d46_on();
        let d46_qpc0 = if d46_log { d46_qpc() } else { 0 };
        let pr = s.ctx.swapchain.Present(1, DXGI_PRESENT(0));
        let d46_qpc1 = if d46_log { d46_qpc() } else { 0 };
        if d46_log {
            let p = s.hover_pose.as_ref();
            crate::nlog!(
                "[d46] Present 开始_qpc={} 结束_qpc={} 耗时_us={} x0={:.2} x1={:.2} 标题α={:.2}",
                d46_qpc0,
                d46_qpc1,
                t_p.elapsed().as_micros(),
                p.map(|p| p.x0).unwrap_or(0.0),
                p.map(|p| p.x1).unwrap_or(0.0),
                p.map(|p| p.title_alpha).unwrap_or(0.0)
            );
        }
        pr.ok()?;
        note_present(&s.ctx);
        if drag_log_on() {
            s.drag.present_us = s.drag.present_us.wrapping_add(t_p.elapsed().as_micros() as u64);
            s.drag.presents = s.drag.presents.wrapping_add(1);
        }
    }
    if drew_blur && pacer == 1 {
        if let Some(sc) = blur_sc.as_ref() {
            let t_p = std::time::Instant::now();
            sc.Present(1, DXGI_PRESENT(0)).ok()?;
            note_present(&s.ctx);
            if drag_log_on() {
                s.drag.present_us = s.drag.present_us.wrapping_add(t_p.elapsed().as_micros() as u64);
                s.drag.presents = s.drag.presents.wrapping_add(1);
            }
        }
    }
    // 7) D34 P-4：内容已 Present/提交后起合成器时间线（StartAnimation 同批 + 泵一次）。
    if start_timeline {
        start_compositor_place_animation(s)?;
    }
    if crate::d48_log_on() {
        let total = d48_t0.elapsed().as_secs_f64() * 1000.0;
        let pump_present_ms = (d48_t_before_present.elapsed().as_secs_f64() * 1000.0
            - (d48_pre_pose_ms + d48_pose_ms))
            .max(0.0);
        crate::nlog!(
            "[d48][frame] stage={} need_result={} start_timeline={} result_surface={:.1}ms bg_sharp={:.1}ms bg_blur={:.1}ms result={:.1}ms pose={:.1}ms pump+present={:.1}ms total={:.1}ms result={}x{}",
            if ann { "Annotate" } else { "Awake" },
            need_result,
            start_timeline,
            d48_t_ensure.duration_since(d48_t0).as_secs_f64() * 1000.0,
            d48_sharp_ms,
            d48_blur_ms,
            d48_result_ms,
            d48_pre_pose_ms + d48_pose_ms,
            pump_present_ms,
            total,
            s.result.as_ref().map(|p| p.w).unwrap_or(0),
            s.result.as_ref().map(|p| p.h).unwrap_or(0),
        );
    }
    Ok(())
}

/// D34 P-3：WinRT 四层渲染入口。任一分层操作失败 → 降级整帧 PSMain 单 surface
/// 并当帧立即上屏（不崩溃、不黑屏；日志说明）。
unsafe fn render_layers(s: &mut LayerState) -> Result<()> {
    match render_layers_inner(s) {
        Ok(()) => Ok(()),
        Err(e) => {
            let reason = format!("{e:?}");
            degrade_split(s, &reason);
            s.anim_stats.content_rebuilds = s.anim_stats.content_rebuilds.wrapping_add(1);
            run_composite(s)
        }
    }
}

/// 合成 pass：背景（Awake=dim 1:1 / Annotate=blur 放大）+
/// 成品图（result rect）→ backbuffer，
/// premultiplied alpha 输出（rgb ×= a）→ present。
unsafe fn run_composite(s: &mut LayerState) -> Result<()> {
    let g = &s.ctx;
    // ★ 诊断模式（NLS_HDR_DIAG=1）：换用无条件红色 PS（ps_diag），隔离 Draw/状态
    // 链与正常采样链（cbuffer/dim_srv/SRV 绑定）。红 = Draw/VS OK（问题在采样链）；
    // 黑 = Draw/状态有问题。
    static DIAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let diag = *DIAG.get_or_init(|| {
        let on = std::env::var("NLS_HDR_DIAG").is_ok();
        if on {
            nlog!("[hdr-layer] ★ DIAG 已启用：ps_diag 无条件红色输出，验证 Draw/状态链");
        }
        on
    });
    // ③ 背景纹理绑定重构：t0=BgTex 恒绑 dim 清晰底、t4=BlurTex 恒绑 small1 模糊底。
    // mode0 采 t0(清晰)；mode1 按 blur_mix 在 t0↔t4 间 cross-fade（mix=1≡旧全模糊）。
    // 旧实现按 stage 把 t0 在 dim/small1 间切换 → 无法同帧
    // 同时拿到清晰与模糊底，故改双纹理常驻绑定（会话级两纹理恒存在，零额外分配）。
    let mode: f32 = match s.stage {
        Stage::Awake => 0.0,
        Stage::Annotate => 1.0,
    };
    let bg_srv = Some(g.dim_srv.clone()); // t0：清晰压暗底（mode0 / mode1 sharp 端）
    let blur_srv = Some(g.small1_srv.clone()); // t4：模糊底（mode1 blur 端）
    // ★ 标注背景诊断（NLS_HDR_ANNOT_DIAG=1，仅 Annotate 生效）：背景染纯蓝
    // （前景成品图不受影响）。用途：判定 mode1 渲染链是否真实执行——蓝背景 =
    // cbuffer(mode)/PS 分支/SRV 绑定全通（问题在 small1 模糊内容或观感）；
    // 画面不变 = 渲染链断（深挖绑定/状态）；PS 专用不碰 run_dim_cs 的 Param.y。
    static ANNOT_DIAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let annot_diag = s.stage == Stage::Annotate
        && *ANNOT_DIAG.get_or_init(|| {
            let on = std::env::var("NLS_HDR_ANNOT_DIAG").is_ok();
            if on {
                nlog!("[hdr-layer] ★ ANNOT_DIAG 已启用：Annotate 背景染蓝（判定 mode1 渲染链）");
            }
            on
        });
    // S1：边框唯一画源 = PSMain（前端不再画任何选区/成品图装饰框）。按「有无
    // 成品图 / 选区」决定画哪一种边框，而不是按形状决定呈现路径：
    //  - 结果在位：成品图边框（D25：3px·alpha 1，与选区框同一组常量；D27 颜色
    //    #bfd2ac 并按所在屏 SDR 白锚定；
    //    圆角矩形/椭圆解析 SDF，自由形状采 result SD 距离纹理）；
    //  - 仅选区（Awake 洞、无结果）：3px 静态虚线选区框（S2 遮罩距离场，三形状同一路径）。
    let result_shape = s.result.as_ref().map(|p| p.shape);
    let result_border_on = result_shape
        .map(|sh| sh != 2 || s.result_sd.is_some())
        .unwrap_or(false);
    let selection_border_on = selection_border_active(s);
    let (border_cb, border_mask_rect, t2_srv) = if result_border_on {
        let shape = result_shape.unwrap_or(0);
        let srv = if shape == 2 {
            s.result_sd.as_ref().cloned()
        } else {
            None
        };
        (
            [
                1.0,
                shape as f32,
                edge_hint::BORDER_WIDTH_PX,
                edge_hint::BORDER_ALPHA,
            ],
            [0.0; 4],
            srv,
        )
    } else if selection_border_on {
        let mr = s.mask_rect.unwrap();
        (
            // y=shape 也进选区边框（S3：悬停区/虚线按形状分支）；z=基础线宽。
            [
                2.0,
                s.hole_mode as f32,
                edge_hint::BORDER_WIDTH_PX,
                edge_hint::BORDER_ALPHA,
            ],
            [
                mr.x as f32,
                mr.y as f32,
                (mr.x + mr.width) as f32,
                (mr.y + mr.height) as f32,
            ],
            Some(g.mask_sd_srv.clone()),
        )
    } else {
        ([0.0; 4], [0.0; 4], None)
    };
    // 显示增益（B3-b）：S1 起只有唯一合成路径，单点应用 PSMain×Anno.w；
    // 值来源唯一 = core::display::display_gain + display_gain_inputs_of_rect。
    let (anno_gain, result_ui_anchor) = match s.result.as_ref().map(|p| p.rect) {
        Some(r) => {
            let (has_mapped, white) = display_gain_inputs_of_rect(s, r);
            (
                crate::core::display::display_gain(s.sdr_preview, has_mapped, white),
                crate::core::display::sdr_gain(white),
            )
        }
        None => (1.0, 1.0),
    };
    // D27：边框 SDR 白锚定（与取色胶囊/标注同一规则）。当前框在哪个屏就按哪个
    // 屏的 SDR 白；预览/选区互斥，各按自身 rect 取（跨屏取相交 HDR 屏最大白点）。
    let border_anchor = if result_border_on {
        // 与成品图显示增益共用同一次白点查询（不重复枚举显示器）。
        result_ui_anchor
    } else if selection_border_on {
        s.hole.map(|h| border_ui_anchor(s, h)).unwrap_or(1.0)
    } else {
        1.0
    };
    // S3：悬停区/虚线参数与选区 bbox（仅选区边框模式有效；其余模式 shader 不读）。
    let hover_code = if selection_border_on {
        s.hint.map(|h| h.zone.hover_code()).unwrap_or(0)
    } else {
        0
    };
    let sel_bbox = if selection_border_on {
        s.hole
            .map(|h| {
                [
                    h.x as f32,
                    h.y as f32,
                    (h.x + h.width) as f32,
                    (h.y + h.height) as f32,
                ]
            })
            .unwrap_or([0.0; 4])
    } else {
        [0.0; 4]
    };
    let mut cb = Cb {
        // x=成品图圆角半径（px，≤0 禁用）；y/z/w 保留槽（恒 0，导航缩略已废）
        hole: [
            s.result.as_ref().map(|p| p.radius).unwrap_or(0.0),
            0.0,
            0.0,
            0.0,
        ],
        param: [
            mode,
            if annot_diag { 1.0 } else { 0.0 },
            0.0,
            // w=预乘输出标志（WinRT Composition 真透明路径生效；回退 ForHwnd IGNORE 恒 0
            // → PS 灰底+不透明输出，与现状逐字节一致零回归）
            if g.premult { 1.0 } else { 0.0 },
        ],
        // S1：成品图唯一载体 = PSMain 合成（唯一呈现路径，形状只作为遮罩/边框参数）。
        result_rect: s
            .result
            .as_ref()
            .map(|p| {
                [
                    p.rect.x as f32,
                    p.rect.y as f32,
                    (p.rect.x + p.rect.width) as f32,
                    (p.rect.y + p.rect.height) as f32,
                ]
            })
            .unwrap_or([0.0; 4]),
        // S1：选区边框几何（S2 遮罩有效区，已外扩 1px 边框带）；结果边框模式不用。
        mask_rect: border_mask_rect,
        // full_wh.xy = backbuffer 尺寸（= 并集，mode1 blur 放大
        // 采样 uv 基准，px 为 backbuffer 本地坐标）；zw 同值保留（cb 布局对齐）。
        full_wh: [g.w as f32, g.h as f32, g.w as f32, g.h as f32],
        tex_wh: [
            s.result.as_ref().map(|p| p.w as f32).unwrap_or(1.0),
            s.result.as_ref().map(|p| p.h as f32).unwrap_or(1.0),
            1.0,
            1.0,
        ],
        // origin 仅 dim cs 消费（区域偏移，其独立 cb 填充）；composite 恒 0。
        origin: [0.0; 4],
        sdr_rects: g.sdr_rects, // SDR 屏区域 tonemap（PSMain 逐像素判区）
        mask2_rect: [0.0; 4],
        // ③ 完成态背景 cross-fade 混合（mode1 用；随移动动画 0→1，1=全模糊≡旧行为）
        blur_mix: [s.blur_mix, 0.0, 0.0, 0.0],
        // S1 边框：x=mode（0 无 / 1 成品图边框 / 2 选区边框）、y=shape、z=线宽、w=alpha。
        border: border_cb,
        // 2.2：标注层（标注靶就位才启用·旧 NLS_HDR_ANNO 门控已退役）：x=enable。
        // 默认关=0=PSMain 不采样 t5=与现状逐字节一致零回归。
        // 2.2(e) compose（Slice 4）：x=2 → PSMain 采 slot5=Tex_Final（compose ping，
        // 已含成品图+标注+马赛克+UI·预乘域），替代 t1/t3/t6/t5 内联合成；x=1 =
        // 旧 v1 t5 标注层 over（compose 未就位兜底）。
        // Bug B（2026-10-17）：y=SDR 预览标志（复用 anno 空闲分量，不改 Cb 布局）——
        // 第二行用户切 SDR 预览时置 1，PSMain 成品图整片采 t3(result_sdr tonemap)。
        // compose 路径不读 y（base 已由 CPU 侧按 sdr_preview 选源拷入 ping）。
        anno: [
            if s.compose.is_some() {
                2.0
            } else if s.anno.is_some() {
                1.0
            } else {
                0.0
            },
            if s.sdr_preview { 1.0 } else { 0.0 },
            // 2.2(e)：z = 马赛克数量（PSMain 遍历 t6 块化；门控关恒 0=不量化=零回归）
            s.mosaic_n as f32,
            // w = 合成兜底/非矩形载体的显示增益（B3-b）：PSMain 在 HDR 屏区域
            // `×Anno.w` 把 t3 线性 0~1 对齐屏 SDR 白（与导出 PNG 码 255 WYSIWYG）。
            // 有 surface 时恒 1.0（见上方 anno_gain 的两道保证）；值只来自
            // `core::display::display_gain`，不另算。
            anno_gain,
        ],
        // S3：悬停区编码/悬停线宽/虚线实段/虚线周期。
        hint: [
            hover_code as f32,
            edge_hint::HOVER_WIDTH_PX,
            edge_hint::DASH_ON_PX,
            edge_hint::DASH_PERIOD_PX,
        ],
        // S3：选区外接框 xyxy（悬停区域与虚线参数化基准）。
        sel_bbox,
        // S3：命中带半宽（与 core::edge_hint::HIT_BAND_PX 同源）；
        // y = 边框 SDR 白锚定（D27，≥1；0 在 shader 中按 1 处理）。
        hint_cfg: [edge_hint::HIT_BAND_PX, border_anchor, 0.0, 0.0],
        hover_rect: [0.0; 4],
        hover_title: [0.0; 4],
        hover_style: [0.0; 4],
        hover_title_style: [0.0; 4],
    };
    // D41：hover chrome（完整框 + 标题纹理）——仅 Awake、无结果/选区边框时有效
    let _ = fill_hover_cb(s, &mut cb);
    update_cb(g, &cb);

    let backbuffer = g.swapchain.GetBuffer::<ID3D11Texture2D>(0)?;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    g.device.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))?;
    let rtv = rtv.unwrap();

    g.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
    // 关闭硬件混合：PS 已在 shader 内完成全程
    // 预乘合成并逐像素输出最终颜色，全屏三角形覆盖每个像素 → 直写 backbuffer。
    // 若挂 ONE/INV_SRC_ALPHA 混合且不清屏，透明输出 (0,0,0,0) 会保留上一帧
    // dst（残影层层叠加）；None = 默认关混合，PS 输出即终值。
    g.ctx.OMSetBlendState(None, None, u32::MAX);
    // 光栅化：CullMode=None（全屏三角形绕序不依赖平台判定；此前默认 Back 剔除
    // 可能把整个三角形判为背面 → Draw 空转 → 黑屏）
    g.ctx.RSSetState(Some(&g.rs));
    // ★ DIAG：先 Clear 绿色铺底再 Draw（ps_diag 红）。读回判读：红 = Draw 覆盖成功
    // （Draw 有效，问题在 CS pass 副作用）；绿 = Draw 未覆盖（Draw 状态/绕序/光栅化问题）。
    if diag {
        g.ctx.ClearRenderTargetView(&rtv, &[0.0, 1.0, 0.0, 1.0]);
    }
    g.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        // viewport = backbuffer 尺寸（= 全屏并集）
        Width: g.w as f32,
        Height: g.h as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    }]));
    g.ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    g.ctx.IASetInputLayout(None);
    g.ctx.VSSetShader(Some(&g.vs), None);
    if diag {
        g.ctx.PSSetShader(Some(&g.ps_diag), None);
    } else {
        g.ctx.PSSetShader(Some(&g.ps), None);
    }
    // b0 绑定（2026-09-06 本质修复）：此前只 update_cb 上传、从未 PSSetConstantBuffers，
    // PS 读 ResultRect/TexWH/FullWH 恒为 0 → 前景永不绘制 + 背景黑 → 两屏黑屏。
    g.ctx.PSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));
    g.ctx.PSSetShaderResources(0, Some(&[bg_srv, None, None]));
    // ③ t4 = 模糊底 small1（mode1 cross-fade blur 端）
    g.ctx.PSSetShaderResources(4, Some(&[blur_srv]));
    // S1：成品图纹理恒绑（唯一合成路径）。
    if let Some(r) = &s.result {
        g.ctx.PSSetShaderResources(1, Some(&[Some(r.srv.clone())]));
    } else {
        g.ctx.PSSetShaderResources(1, Some(&[None]));
    }
    // S1：t2 = 边框距离纹理（选区 = S2 遮罩 SD；成品图自由形 = 结果 alpha SD）。
    match t2_srv {
        Some(srv) => g.ctx.PSSetShaderResources(2, Some(&[Some(srv)])),
        None => g.ctx.PSSetShaderResources(2, Some(&[None])),
    }
    // A′：t3 = 成品图 SDR 域映射纹理（与导出同源）；缺省回退 raw（result）——
    // 保证 SDR 屏区域恒采到有效纹理（无 SDR 屏时 InSdrRegion 恒 false 不采样）。
    let t3_srv = s
        .result_sdr
        .as_ref()
        .map(|p| p.srv.clone())
        .or_else(|| s.result.as_ref().map(|p| p.srv.clone()));
    if let Some(t3) = t3_srv {
        g.ctx.PSSetShaderResources(3, Some(&[Some(t3)]));
    } else {
        g.ctx.PSSetShaderResources(3, Some(&[None]));
    }
    // 2.2：t5 = 标注层（D2D1 离屏 FP16 scRGB·预乘）；靶就位才绑，否则 None
    // （Anno.x=0 → PSMain 不采样 t5·零回归）。
    // 2.2(e) compose（Slice 4）：slot5 重绑 Tex_Final（compose ping·预乘域·已含
    // 成品图+标注+马赛克+UI）；compose 未就位时退旧 v1（anno 靶 srv）。
    let t5_srv = if let Some(cp) = &s.compose {
        Some(cp.ping_srv().clone())
    } else {
        s.anno.as_ref().map(|a| a.srv().clone())
    };
    if let Some(t5) = t5_srv {
        g.ctx.PSSetShaderResources(5, Some(&[Some(t5)]));
    } else {
        g.ctx.PSSetShaderResources(5, Some(&[None]));
    }
    // 2.2(e)：t6 = 马赛克块化数据纹理（会话级恒在·Anno.z=count 门控遍历；count=0
    // 时 PSMain 不 Load=零回归，与门控关逐字节一致）。
    g.ctx
        .PSSetShaderResources(6, Some(&[Some(g.mosaic_srv.clone())]));
    // D26：t7 = 边框等弧长坐标（选区边框椭圆/自由形虚线相位；矩形分支不读）。
    g.ctx
        .PSSetShaderResources(7, Some(&[Some(g.mask_arc_srv.clone())]));
    // D37-c：t8 = 映射后 UI 光晕层（compose 时恒在、无选中已清透明；旧 v1 不采样）。
    match s.compose.as_ref() {
        Some(cp) => g
            .ctx
            .PSSetShaderResources(8, Some(&[Some(cp.halo_srv().clone())])),
        None => g.ctx.PSSetShaderResources(8, Some(&[None])),
    }
    // D41/D43：t9 = hover 标题纹理（当前姿态标题键；仅标题框有效时绑定）
    let title_srv = if cb.hover_title[2] > cb.hover_title[0]
        && cb.hover_title[3] > cb.hover_title[1]
    {
        s.hover_pose
            .as_ref()
            .and_then(|p| p.title.as_ref())
            .and_then(|tref| {
                s.hover_titles
                    .iter()
                    .find(|t| t.key == tref.key)
                    .map(|t| t.tex.srv.clone())
            })
    } else {
        None
    };
    g.ctx.PSSetShaderResources(9, Some(&[title_srv]));
    g.ctx.PSSetSamplers(0, Some(&[Some(g.sampler.clone())]));
    let _pt_draw = std::time::Instant::now();
    g.ctx.Draw(3, 0);
    if std::env::var("NLS_HDR_PROF").is_ok() {
        PROF_DRAW_US.fetch_add(
            _pt_draw.elapsed().as_micros() as i64,
            Ordering::Relaxed,
        );
    }

    // ★ 诊断读回（DIAG + 首次）：1×1 staging 读回中心像素，验证 Draw 是否真的
    // 写入 backbuffer。FP16 红色 = 0x3c00/0/0/0x3c00。决定区分：读回红但显示黑 =
    // DWM/窗口合成问题；读回黑 = Draw 未写入（状态/VS/PS/viewport/OM 问题）。
    static READBACK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if diag {
        READBACK.get_or_init(|| {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 1,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st: Option<ID3D11Texture2D> = None;
            if g.device.CreateTexture2D(&desc, None, Some(&mut st)).is_ok() {
                if let Some(st) = st {
                    let bx = D3D11_BOX {
                        left: g.w / 2,
                        top: g.h / 2,
                        front: 0,
                        right: g.w / 2 + 1,
                        bottom: g.h / 2 + 1,
                        back: 1,
                    };
                    g.ctx.CopySubresourceRegion(
                        &st, 0, 0, 0, 0, &backbuffer, 0, Some(&bx as *const D3D11_BOX),
                    );
                    let res: ID3D11Resource = st.cast().unwrap();
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    if g
                        .ctx
                        .Map(&res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .is_ok()
                    {
                        let p = mapped.pData as *const u16;
                        let px = (p.read(), p.add(1).read(), p.add(2).read(), p.add(3).read());
                        nlog!(
                            "[hdr-layer] ★ DIAG 读回中心像素 FP16: R={:#06x} G={:#06x} B={:#06x} A={:#06x}（1.0=0x3c00）",
                            px.0, px.1, px.2, px.3
                        );
                        g.ctx.Unmap(&res, 0);
                    }
                }
            }
            true
        });
    }

    let sw: IDXGISwapChain = g.swapchain.cast()?;
    let _pt_present = std::time::Instant::now();
    note_present(g);
    sw.Present(1, DXGI_PRESENT(0)).ok()?;
    let _present_elapsed = _pt_present.elapsed();
    if std::env::var("NLS_HDR_PROF").is_ok() {
        PROF_PRESENT_US.fetch_add(
            _present_elapsed.as_micros() as i64,
            Ordering::Relaxed,
        );
        PROF_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    if drag_log_on() {
        s.drag.present_us = s.drag.present_us.wrapping_add(_present_elapsed.as_micros() as u64);
        s.drag.presents = s.drag.presents.wrapping_add(1);
    }
    Ok(())
}

/// 常量缓冲上传（字节数 = size_of::<Cb>()，每帧）。
unsafe fn update_cb(g: &HdrCtx, cb: &Cb) {
    let res: ID3D11Resource = g.cb.cast().unwrap();
    g.ctx.UpdateSubresource(
        &res,
        0,
        None,
        cb as *const Cb as *const _,
        std::mem::size_of::<Cb>() as u32,
        0,
    );
}

// ============================== HLSL ==============================

/// 诊断专用 PS：无条件输出红色（不读 cbuffer/纹理/采样器）。
/// 用途：与 SELFTEST（Clear 白）对照——若此 PS 显示红，Draw/VS/状态链 OK，
/// 问题在正常 PS 采样链（cbuffer/dim_srv/SRV 绑定）；若黑，Draw/状态有问题。
const PS_DIAG_SRC: &str = r#"
struct PSIn { float4 pos : SV_Position; };
float4 PSMain(PSIn i) : SV_Target {
    return float4(1.0, 0.0, 0.0, 1.0);
}
"#;

const PS_PICK_CAP_SRC: &str = r#"
#define SDR_RECT_MAX 4
cbuffer Cb : register(b0) {
    float4 Hole;
    float4 Param;
    float4 ResultRect;
    float4 MaskRect;
    float4 FullWH;
    float4 TexWH;
    float4 Origin;
    float4 SdrRects[SDR_RECT_MAX];
    float4 Mask2Rect;   // D47：S2 亮度过渡 from 遮罩有效区（未用）
    float4 BlurMix;
    float4 Border;
    float4 Anno;
};
struct PSIn { float4 pos : SV_Position; };
float Rsdf(float2 p, float2 halfs, float r) {
    r = min(r, min(halfs.x, halfs.y));
    float2 q = abs(p) - halfs + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
float4 PSPickCap(PSIn i) : SV_Target {
    float2 px = float2(i.pos.x, i.pos.y) - Origin.xy;
    float pad = Param.x;
    float2 sz = FullWH.xy - 2.0 * pad;
    float2 c = px - FullWH.xy * 0.5;
    float d = Rsdf(c, sz * 0.5, Hole.x);
    // 不做任何外投影（2026-12-06）：投影是唯一会按背景变化的像素——亮背景下可见、
    // 黑背景下不可见，视觉上会被读成「卡片一半被压暗」。UI 卡只保留 1px 内描边。
    // 胶囊底：近白冷调（sRGB #f6faf7 → 线性），**不透明**——半透明会让下层压暗
    // 背景透上来，整块卡看着像被压暗一层（UI 卡不该参与背景压暗）
    float3 fill = float3(0.905, 0.945, 0.915) * Param.y;
    float fa = saturate(0.5 - d);
    // 1px 内描边（sRGB #4d5a52 线性）
    float ring = saturate(1.0 - abs(d + 0.5));
    float3 edge = float3(0.075, 0.104, 0.086) * Param.y;
    float la = ring * Border.w;
    // 芯片：圆角 4*scale；颜色 = 采样 raw（可 >1，FP16 不截断）
    float scale = FullWH.y / 30.0;
    float2 cc = px - ResultRect.xy;
    float2 ch = (ResultRect.zw - ResultRect.xy) * 0.5;
    float cd = Rsdf(cc - ch, ch, 4.0 * scale);
    float ca = saturate(0.5 - cd);
    float cring = saturate(1.0 - abs(cd + 0.5)) * 0.35;
    // 预乘 over 合成（底 → 芯片 → 芯片描边）
    float3 rgb = 0.0;
    float a = 0.0;
    rgb = fill * fa + rgb * (1.0 - fa);
    a = fa + a * (1.0 - fa);
    rgb = edge * la + rgb * (1.0 - la);
    a = la + a * (1.0 - la);
    rgb = Anno.rgb * ca + rgb * (1.0 - ca);
    a = ca + a * (1.0 - ca);
    rgb = edge * cring + rgb * (1.0 - cring);
    a = cring + a * (1.0 - cring);
    return float4(max(rgb, 0.0), saturate(a));
}
"#;

/// D34 P-3：仅结果层合成 PS（把结果+标注从背景里拆出来，独立 surface 承载）。
/// 输入：t0=raw（旧 v1 通路）/ t2=compose Tex_Final 或旧 v1 标注靶 / t3=马赛克数据；
/// 输出：**预乘**结果层（alpha=结果层覆盖率，rgb=预乘色）。
/// 语义与 PSMain 成品图分支逐步对齐（同一 InSdrRegion/RoundBoxSdf/SDR 等比封顶/
/// SDR 预览增益/圆角 SDF/马赛克量化），并按 PSMain 的 `+0.5 dest px` uv 口径在
/// 内容像素中心采样（1:1 放置时与旧 PSMain 逐像素同源）。
/// Param.x：2=compose（Tex_Final·AnnoTex=t2）/ 1=旧 v1+标注层 / 0=旧 v1 plain；
/// Param.y：SDR 预览标志；Anno.z：马赛克数量；Anno.w：显示增益。
/// Hole.x：成品图圆角半径（px）；ResultRect：当前放置 rect（并集本地）；
/// TexWH：结果纹理尺寸；SdrRects：SDR 屏区域（并集本地）。
const PS_RESULT_SRC: &str = r#"
#define SDR_RECT_MAX 4

Texture2D<float4> RawTex : register(t0);
Texture2D<float4> MappedTex : register(t1);
Texture2D<float4> AnnoTex : register(t2);
Texture2D<float4> MosaicTex : register(t3);
Texture2D<float4> HaloTex : register(t4);   // D37-c：映射后 UI 光晕层（独立于内容映射链）
SamplerState Smp : register(s0);

cbuffer Cb : register(b0) {
    float4 Hole;
    float4 Param;
    float4 ResultRect;
    float4 MaskRect;
    float4 FullWH;
    float4 TexWH;
    float4 Origin;
    float4 SdrRects[SDR_RECT_MAX];
    float4 Mask2Rect;   // D47：S2 亮度过渡 from 遮罩有效区（PSResult 未用）
    float4 BlurMix;
    float4 Border;
    float4 Anno;
    float4 Hint;
    float4 SelBBox;
    float4 HintCfg;
};

struct PSIn { float4 pos : SV_Position; };

float RoundBoxSdf(float px, float py, float4 rc, float r) {
    float2 cen = float2((rc.x + rc.z) * 0.5, (rc.y + rc.w) * 0.5);
    float2 halfs = float2(rc.z - rc.x, rc.w - rc.y) * 0.5;
    float rr = min(min(r, halfs.x), halfs.y);
    float2 q = abs(float2(px, py) - cen) - halfs + rr;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - rr;
}

bool InSdrRegion(float px, float py) {
    [unroll]
    for (int i = 0; i < SDR_RECT_MAX; i++) {
        float4 r = SdrRects[i];
        if (px >= r.x && px < r.z && py >= r.y && py < r.w) return true;
    }
    return false;
}

float4 PSMain(PSIn i) : SV_Target {
    float2 c = i.pos.xy;                          // 内容 surface 像素中心
    float2 texwh = max(TexWH.xy, float2(1.0, 1.0));
    float2 uv = c / texwh;
    float2 rsz = max(ResultRect.zw - ResultRect.xy, float2(1.0, 1.0));
    // 复刻 PSMain 的 uv 口径（(dest_center - rect.x + 0.5)/rect 尺寸）：
    // 目的像素中心 = rect.xy + c * rsz / texwh，uv = (dest - rect.xy + 0.5)/rsz
    float2 suv = uv + 0.5 / rsz;
    float2 dst = ResultRect.xy + c * rsz / texwh;
    float px = dst.x;
    float py = dst.y;
    bool inSdr = InSdrRegion(px, py);
    bool preview = Param.y > 0.5;
    float sdf = (Hole.x > 0.5) ? saturate(0.5 - RoundBoxSdf(px, py, ResultRect, Hole.x)) : 1.0;

    if (Param.x > 1.5) {
        // compose：Tex_Final（成品图 raw/mapped + 标注 + 马赛克 + 非光晕 UI，预乘域）
        // D37-c：domain 映射（SDR 等比封顶 / SDR 预览增益）先作用于内容，随后把
        // 独立 UI 光晕层（HaloTex·墨色已按映射后本体色构造）原值 over 叠上去——
        // 光晕本身不参与封顶/增益，观感与 HDR 预览同一关系（body×anchor / halo ink）。
        float4 tf = AnnoTex.SampleLevel(Smp, suv, 0.0);
        if (inSdr || preview) {
            float mt = max(tf.r, max(tf.g, tf.b));
            if (mt > tf.a) tf = float4(tf.rgb * (tf.a / mt), tf.a);
        }
        if (preview && !inSdr) tf = float4(tf.rgb * Anno.w, tf.a);
        float4 hl = HaloTex.SampleLevel(Smp, suv, 0.0);
        tf = hl + tf * (1.0 - hl.a);
        return float4(tf.rgb * sdf, tf.a * sdf);
    }

    // 旧 v1 通路：raw/mapped 域选 + 马赛克量化 + 圆角 + 可选标注靶 over
    float2 muv = suv;
    int mn = (int)Anno.z;
    if (mn > 0) {
        float2 rp = muv * texwh;
        [loop]
        for (int mi = 0; mi < mn; mi++) {
            float4 mrc = MosaicTex.Load(int3(mi * 2, 0, 0));
            float mblk = MosaicTex.Load(int3(mi * 2 + 1, 0, 0)).x;
            if (mblk > 0.5 && rp.x >= mrc.x && rp.x < mrc.z && rp.y >= mrc.y && rp.y < mrc.w) {
                muv = saturate((floor(rp / mblk) * mblk + mblk * 0.5) / texwh);
                break;
            }
        }
    }
    float4 r = (inSdr || preview)
        ? MappedTex.SampleLevel(Smp, muv, 0.0)
        : RawTex.SampleLevel(Smp, muv, 0.0);
    if (preview && !inSdr) r = float4(r.rgb * Anno.w, r.a);
    float a = r.a * sdf;
    float3 out_rgb = r.rgb * a;   // 预乘结果层：straight 采样 × alpha（圆角后）
    float out_a = a;
    if (Param.x > 0.5) {
        // 旧 v1 标注靶（t2=AnnoTex）：标注不乘圆角（与 PSMain v1 分支同序）
        float4 an = AnnoTex.SampleLevel(Smp, suv, 0.0);
        if (inSdr || preview) {
            float ma = max(an.r, max(an.g, an.b));
            if (ma > an.a) an = float4(an.rgb * (an.a / ma), an.a);
        }
        if (preview && !inSdr) an = float4(an.rgb * Anno.w, an.a);
        out_rgb = an.rgb + out_rgb * (1.0 - an.a);
        out_a = an.a + out_a * (1.0 - an.a);
    }
    return float4(out_rgb, out_a);
}
"#;

/// 合成 PS：背景（mode 0=dim 1:1 / 1=blur 放大）+ 成品图；形状透明在 PS 内
/// alpha 合成。cb 布局与 Rust Cb 一致（MaskRect/TexWH.zw 保留槽；
/// Origin 为 dim cs 区域偏移专用）。
const PS_SRC: &str = r#"
#define SDR_RECT_MAX 4   // SDR 屏区域槽数（须与 Rust `gpu_util::SDR_RECT_MAX` 同值）

Texture2D<float4> BgTex : register(t0);
Texture2D<float4> ResultTex : register(t1);
Texture2D<float> ShapeSd : register(t2);        // S1：边框距离场（选区=S2 遮罩 SD / 自由成品图=结果 alpha SD）
Texture2D<float4> ResultSdrTex : register(t3);  // A′：成品图 SDR 域映射纹理（与导出同源），SDR 屏区域采此
Texture2D<float4> BlurTex : register(t4);       // ③：模糊底 small1（mode1 cross-fade blur 端）
Texture2D<float4> AnnoTex : register(t5);       // 2.2：D2D1 标注层（离屏 FP16 scRGB·预乘 alpha）
Texture2D<float4> MosaicTex : register(t6);     // 2.2(e)：马赛克块化数据纹理（每马赛克 2 texel：rect + block）
Texture2D<float> ShapeArc : register(t7);       // D26：选区边框等弧长坐标（椭圆/自由形；矩形分支不读）
Texture2D<float4> HaloTex : register(t8);       // D37-c：映射后 UI 光晕层（独立于内容映射链）
Texture2D<float4> TitleTex : register(t9);      // D41：hover 标题胶囊/文本（D2D1/DirectWrite 小纹理·预乘）
SamplerState Smp : register(s0);

cbuffer Cb : register(b0) {
    float4 Hole;
    float4 Param;
    float4 ResultRect;
    float4 MaskRect;   // S2：dim cs 读（遮罩有效区）；S1 ps：选区边框时=遮罩有效区 xyxy
    float4 FullWH;
    float4 TexWH;
    float4 Origin;        // dim cs 区域偏移专用（composite 恒 0）
    float4 SdrRects[SDR_RECT_MAX]; // SDR 屏区域 xyxy（并集本地坐标；未用槽零填充）
    float4 Mask2Rect;     // D47：S2 亮度过渡 from 遮罩有效区（CSDim 用；PSMain 未用）
    float4 BlurMix;       // ③：x=完成态背景模糊混合（0=清晰底 1=全模糊；mode1 cross-fade）
    float4 Border;        // S1 边框：x=mode(0 无/1 成品图/2 选区) y=shape z=线宽 w=alpha
    float4 Anno;          // 2.2：标注层（x=enable；无标注=0 不采样 t5）；y=SDR 预览(Bug B)
    float4 Hint;          // S3：x=hover zone 编码 y=悬停线宽 z=虚线实段 w=虚线周期（px）
    float4 SelBBox;       // S3：选区外接框 xyxy（并集局部物理像素）
    float4 HintCfg;       // S3：x=命中带半宽 px（与 core::edge_hint::HIT_BAND_PX 同源）
    float4 HoverRect;     // D41：hover 完整窗口框 xyxy（并集局部物理像素；x1<=x0 禁用）
    float4 HoverTitle;    // D41：hover 标题纹理绘制框 xyxy（x1<=x0 禁用）
    float4 HoverStyle;    // D41/D43：x=框线宽物理 px、y=框 alpha、z=外阴影宽物理 px、w=圆角半径物理 px
    float4 HoverTitleStyle; // D43：x=标题 alpha（过渡淡入淡出；yzw 保留）
};

struct PSIn { float4 pos : SV_Position; };

// 圆角矩形有符号距离（iq roundbox；内部负，边缘 1px 平滑由 saturate 承担）：
// rc = [x0,y0,x1,y1]，r = 圆角半径 px；半径自动不超半宽（小选区防错）。
float RoundBoxSdf(float px, float py, float4 rc, float r) {
    float2 cen = float2((rc.x + rc.z) * 0.5, (rc.y + rc.w) * 0.5);
    float2 halfs = float2(rc.z - rc.x, rc.w - rc.y) * 0.5;
    float rr = min(min(r, halfs.x), halfs.y);
    float2 q = abs(float2(px, py) - cen) - halfs + rr;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - rr;
}

// A′（2026-09-25 WYSIWYG 根治）：SDR 屏区域不再用 shader 软剪曲线（旧 KNEE
// Reinhard 与导出 INV 是两条不同曲线，破坏所见即所得）。改为 PS 直接采样
// ResultSdrTex —— 与导出 PNG **同一 tonemap_fp16_frame** 产出的线性 SDR 像素，
// 一致性由构造保证。InSdrRegion 仅用于选择采哪张纹理（HDR 区采 raw 真 HDR 直出）。
// 像素是否落在任一 SDR 屏区域（未用槽零填充 → px<x1(=0) 恒 false，无需 count）。
// 注：compose PS_COMPOSE_SRC 另有一个同名 `InSdrRegion`（分属两个 shader·语义同为
// SDR 屏区命中，但本层取像素坐标 float 对、只选底图纹理；compose 取 int3 坐标、还供标注选 anchor）。
bool InSdrRegion(float px, float py) {
    [unroll]
    for (int i = 0; i < SDR_RECT_MAX; i++) {
        float4 r = SdrRects[i];
        if (px >= r.x && px < r.z && py >= r.y && py < r.w) return true;
    }
    return false;
}

// S3：选区边框直觉提示（全后端）。Hint.x = 悬停区编码（0 无 / 1 左 / 2 右 / 3 上 /
// 4 下 / 5 左上 / 6 右上 / 7 左下 / 8 右下）；SelBBox = 选区 bbox xyxy；
// HintCfg.x = 命中带半宽（与 Rust core::edge_hint::HIT_BAND_PX 同源）。
// 矩形：四边近距（两边同近=角），与 Rust 命中函数同构；椭圆/自由形：bbox 中心
// 8 扇区（与最近边界点/最近路径点的扇区归属同序）。
bool S3RectZone(float px, float py, float4 bb, int z, float band) {
    float dl = abs(px - bb.x);
    float dr = abs(px - bb.z);
    float dt = abs(py - bb.y);
    float db = abs(py - bb.w);
    bool nl = dl <= band;
    bool nr = dr <= band;
    bool nt = dt <= band;
    bool nb = db <= band;
    if (z == 1) return nl && !nt && !nb;
    if (z == 2) return nr && !nt && !nb;
    if (z == 3) return nt && !nl && !nr;
    if (z == 4) return nb && !nl && !nr;
    if (z == 5) return nl && nt;
    if (z == 6) return nr && nt;
    if (z == 7) return nl && nb;
    if (z == 8) return nr && nb;
    return false;
}

int S3SectorZone(float px, float py, float4 bb) {
    float2 c = (bb.xy + bb.zw) * 0.5;
    float2 h = max((bb.zw - bb.xy) * 0.5, float2(0.5, 0.5));
    float a = atan2((py - c.y) / h.y, (px - c.x) / h.x);
    float oct = floor((a + 0.3926990817) / 0.7853981634); // π/8, π/4
    int o = ((int)oct % 8 + 8) % 8;
    // 0=右 1=右下 2=下 3=左下 4=左 5=左上 6=上 7=右上（y 向下）
    if (o == 0) return 2;
    if (o == 1) return 8;
    if (o == 2) return 4;
    if (o == 3) return 7;
    if (o == 4) return 1;
    if (o == 5) return 5;
    if (o == 6) return 3;
    return 6;
}

// D26：矩形静态虚线相位（px）：按所在边取轴向坐标（相位起点 = bbox 左上）；
// 无时间项 → 永不流动。椭圆/自由形改采 CPU 的沿轮廓真实弧长纹理 t7（等弧长）。
float S3DashCoordRect(float px, float py, float4 bb) {
    float dl = abs(px - bb.x);
    float dr = abs(px - bb.z);
    float dt = abs(py - bb.y);
    float db = abs(py - bb.w);
    if (min(dl, dr) <= min(dt, db)) return py - bb.y;
    return px - bb.x;
}

float4 PSMain(PSIn i) : SV_Target {
    // ★ 诊断模式（Param.z > 0.5）：强制输出红色，跳过所有纹理采样。
    // 用途：隔离"Draw/PS/cbuffer 路径"与"dim_srv 纹理内容"——红色 = 路径 OK
    // （问题在 dim_srv）；黑 = 路径有问题（Draw/PS/cbuffer/绑定）。
    if (Param.z > 0.5) return float4(1.0, 0.0, 0.0, 1.0);
    float px = i.pos.x;
    float py = i.pos.y;
    float4 c;
    if (Param.x < 0.5) {
        // 背景不透明：显式 a=1 转预乘域（捕获帧 alpha 不可信，WinRT 预乘
        // swapchain 下 a<1 会误透；Awake/Annotate 全屏覆盖零回归）
        c = float4(BgTex.Load(int3((int)px, (int)py, 0)).rgb, 1.0);
    } else {
        // ANNOT_DIAG（Param.y=1，见 Rust run_composite）：背景染纯蓝，隔离
        // "mode1 渲染链执行与否"与"small1 模糊内容/观感"——蓝 = 链通。
        if (Param.y > 0.5) {
            c = float4(0.0, 0.0, 1.0, 1.0);
        } else {
            // ③ cross-fade：清晰压暗底(t0 BgTex 1:1 Load) ↔ 模糊底(t4 BlurTex 放大采样)
            // 按 BlurMix.x 混合。mix=1 → 纯模糊（== 旧 mode1 一次性全模糊，逐字节一致）；
            // mix=0 → 清晰压暗（== Awake hole=None 画面）；移动动画期 0→1 = 逐渐模糊。
            float3 sharp = BgTex.Load(int3((int)px, (int)py, 0)).rgb;
            // 模糊底是 1/4 分辨率：用整数 Load 取最近纹素，**不做双线性插值**——
        // 否则接缝两侧的纹素会被插值混合，产生 ~2 texel（8px）跨屏渗色。
        // 模糊图本身已高度平滑，最近邻放大的 4px 块不可见（2026-11-29 根治）。
        int2 bp = min(int2((int)px >> 2, (int)py >> 2), int2((int)FullWH.x - 1, (int)FullWH.y - 1) >> 2);
        float3 blurred = BlurTex.Load(int3(bp, 0)).rgb;
            c = float4(lerp(sharp, blurred, saturate(BlurMix.x)), 1.0);
        }
    }
    // 前景 alpha 合成（2026-09-06 形状透明修复；2026-09-19 升级全程预乘域；
    // 2026-10-20 alpha 项修正）：成品图在 bbox 内采样后以 alpha（烘焙形状透明
    // × 可选圆角 SDF）Porter-Duff over：c' = (c.rgb×(1−a) + rgb×a, a + c.a×(1−a))
    // ——背景 c 已在预乘域（mode0/1 强制 a=1），
    // 输出保持预乘不变换。alpha 项必须 = over 结果（旧公式输出前景 a：预乘
    // PREMULTIPLIED 下形状外 a=0 但 rgb=背景 → 背景直加桌面透底）。纹理为 straight
    // （形状外 rgb 已清零 a=0）。Hole.x/y = 各层圆角半径。
    // dest-rect 语义（2026-09-17 终裁）：uv 按 **rect 尺寸**归一（整幅纹理缩放
    // 铺满放置 rect，缩放放置=前端 hdrPlaceRect 契约）。旧实现除以纹理尺寸 =
    // 1:1 绘制 + rect 仅裁剪：放大时 uv>1 被 CLAMP 边缘列拉成白横纹、缩小时裁
    // 出「可读窄条」（实机 176%/31% 两档异常实证）。
    if (px >= ResultRect.x && px < ResultRect.z && py >= ResultRect.y && py < ResultRect.w) {
        float2 uv = float2((px - ResultRect.x + 0.5) / (ResultRect.z - ResultRect.x), (py - ResultRect.y + 0.5) / (ResultRect.w - ResultRect.y));
        if (Anno.x > 1.5) {
            // 2.2(e) compose（Slice 4）：slot5 = Tex_Final（compose ping·预乘域·已含
            // 成品图+标注+马赛克+UI）——替代下方 t6 量化 + t1/t3 域选 + t5 over 的
            // 内联合成（严格 Z-order/光晕置顶/马赛克糊底已在 compose 内完成）。
            // 域钳制（多屏混合域·决策 #12）：SDR 域显示（SDR 屏区域 / Bug B SDR 预览
            // Anno.y）下越界像素**等比保色相封顶** rgb×a/max3(rgb)（最亮通道=SDR 白·
            // 比例不动；与 compose Over 分支 cap 同式·两处同步勿改其一）——旧逐通道
            // min(rgb,a) 钳令高亮暖色 R 先截顶变黄绿（2026-10-28 根治「越亮越绿」）；
            // HDR 屏区域保留 scRGB 全值（允许 >1.0）。compose 已在 SDR 域 cap 过，
            // 此处为防御性同口径兑线（旧 v1 兑底路径与本分支共用同一规则）。
            float4 tf = AnnoTex.SampleLevel(Smp, uv, 0.0);
            if (InSdrRegion(px, py) || Anno.y > 0.5) {
                float mt = max(tf.r, max(tf.g, tf.b));
                if (mt > tf.a) tf = float4(tf.rgb * (tf.a / mt), tf.a);
            }
            // SDR 预览在 HDR 屏上的显示增益（B3-b·载体②）：×Anno.w = 白点/80
            // （t3 线性 0~1 直出只有 80nits 封顶）；值由 CPU 侧 `display_gain` 给出，
            // 有 surface 时 Anno.w ≡ 1.0（载体互斥·不双乘）。SDR 屏区域不乘。
            if (Anno.y > 0.5 && !InSdrRegion(px, py)) tf = float4(tf.rgb * Anno.w, tf.a);
            // D37-c：映射后 UI 光晕层——在内容域映射（SDR 封顶 / 显示增益）之后原值
            // over 叠上；光晕墨色由映射后本体色构造，光晕本身不再被封顶/增益。
            float4 hl = HaloTex.SampleLevel(Smp, uv, 0.0);
            tf = hl + tf * (1.0 - hl.a);
            float sdf = (Hole.x > 0.5) ? saturate(0.5 - RoundBoxSdf(px, py, ResultRect, Hole.x)) : 1.0;
            float a = tf.a * sdf;
            c = c * (1.0 - a) + float4(tf.rgb * sdf, a + c.a * (1.0 - a));
        } else {
        // 旧路径（t6 量化 + t1/t3 域选 + 圆角 over）——门控关/旧 v1（Anno.x≤1）不运行；
        // alpha 项已随前景合成同口径修正（over 结果），其余逐字节不变
        // （= 底图重采样像素化，取代前端 Canvas 降采样+最近邻放大；同 rect/block 网格
        // 保证 WYSIWYG）。rect/block 均成品图本地像素（TexWH.xy 换算 uv）；Anno.z=数量，
        // t6 每马赛克 2 texel（[2i]=rect(x0,y0,x1,y1) [2i+1].x=block）。网格对齐本地原点
        // floor(rp/block)*block（同 render.ts nax），块中心 +block/2；CLAMP 采样免越界。
        int mn = (int)Anno.z;
        if (mn > 0) {
            float2 rp = uv * TexWH.xy;
            [loop]
            for (int mi = 0; mi < mn; mi++) {
                float4 mrc = MosaicTex.Load(int3(mi * 2, 0, 0));
                float mblk = MosaicTex.Load(int3(mi * 2 + 1, 0, 0)).x;
                if (mblk > 0.5 && rp.x >= mrc.x && rp.x < mrc.z && rp.y >= mrc.y && rp.y < mrc.w) {
                    uv = saturate((floor(rp / mblk) * mblk + mblk * 0.5) / TexWH.xy);
                    break;
                }
            }
        }
        // A′：SDR 屏区域采映射纹理（与导出同源），HDR 屏区域采 raw（真 HDR 直出）。
        // Bug B（2026-10-17）：Anno.y>0.5 = 第二行「HDR 内容×HDR 显示」用户切 SDR 预览
        // → 成品图整片强制采 ResultSdrTex（tonemap，与导出同源 WYSIWYG），标注层(t5)
        // 仍叠于其上；纯 HDR 拓扑 result_sdr 已由 place 链建（is_hdr 门控），t3 恒有效。
        float4 r = (InSdrRegion(px, py) || Anno.y > 0.5) ? ResultSdrTex.SampleLevel(Smp, uv, 0.0)
                                                         : ResultTex.SampleLevel(Smp, uv, 0.0);
        // SDR 预览在 HDR 屏上的显示增益（B3-b·载体②·同 compose 分支口径）：
        // ×Anno.w 把 t3 线性 0~1 对齐屏 SDR 白；有 surface 时本分支不执行且 Anno.w ≡ 1.0。
        if (Anno.y > 0.5 && !InSdrRegion(px, py)) r = float4(r.rgb * Anno.w, r.a);
        float a = r.a;
        if (Hole.x > 0.5) a *= saturate(0.5 - RoundBoxSdf(px, py, ResultRect, Hole.x));
        c = c * (1.0 - a) + float4(r.rgb * a, a + c.a * (1.0 - a));
        }
    }
    // S1 边框（唯一画源 = PSMain；前端不再画任何选区/成品图装饰框）：
    //  D25：两种边框共用同一颜色（__BORDER_RGB__ 由 edge_hint::BORDER_COLOR_LINEAR
    //       注入）、同一线宽/alpha（cb Border.z/w = edge_hint::BORDER_WIDTH_PX/ALPHA）。
    //  D27：颜色再乘 HintCfg.y（SDR 白/80 锚定，与 WebView SDR 工具栏同亮度基准）。
    //  x=1 成品图边框：矩形=圆角矩形 SDF（半径同圆角），椭圆=隐函数/梯度模 SDF，
    //      自由形=结果纹理 alpha 派生的距离场（按放置 rect 归一映射到纹理空间；
    //      纹理由 S2 形状透明裁切）；实线。
    //  x=2 选区边框：矩形/椭圆/自由统一采 S2 遮罩距离场（同一 MaskSpec 派生，形状
    //      不再决定边框可见性/呈现路径）；虚线段/间隔固定（6px 实 / 6px 空）、
    //      无流动动画；悬停区 3px→4px 提亮。
    if (Border.x > 0.5) {
        float hw = max(Border.z, 1.0);
        float d = 1e6;
        // D27：边框是软件 UI 色，按当前屏 SDR 白锚定（HintCfg.y = white/80，≥1；
        // 0/缺省按 1）——与 WebView SDR 工具栏同亮度基准（FP16 scRGB 1.0=80nit）。
        float3 bc = __BORDER_RGB__ * max(HintCfg.y, 1.0);
        if (Border.x > 1.5) {
            if (px >= MaskRect.x && px < MaskRect.z && py >= MaskRect.y && py < MaskRect.w) {
                d = ShapeSd.Load(int3((int)px, (int)py, 0));
            }
        } else {
            if (Border.y < 0.5) {
                d = RoundBoxSdf(px, py, ResultRect, Hole.x);   // 圆角矩形
            } else if (Border.y < 1.5) {
                float2 cen = float2(ResultRect.x + ResultRect.z, ResultRect.y + ResultRect.w) * 0.5;
                float2 rr = max(float2(ResultRect.z - ResultRect.x, ResultRect.w - ResultRect.y) * 0.5, float2(0.5, 0.5));
                float2 q = float2(px, py) - cen;
                float Ll = length(q / rr);
                float gm = max(length(q / (rr * rr)), 1e-4);
                d = (Ll - 1.0) / gm;                           // 椭圆：隐函数/梯度模≈像素距离
            } else {
                // 自由形：结果纹理 alpha → signed_distance_field（像素中心口径），
                // 放置 rect 归一后采样；rect 外按越界量补距离（形状贴 bbox 边仍可外扩）。
                float2 sz = max(ResultRect.zw - ResultRect.xy, float2(1e-4, 1e-4));
                if (px >= ResultRect.x - 4.0 && py >= ResultRect.y - 4.0
                    && px < ResultRect.z + 4.0 && py < ResultRect.w + 4.0) {
                    // 几何对齐 ResultRect（与矩形/椭圆解析 SDF 同边界口径）；
                    // 纹理像素坐标（纹素中心 i+0.5），与结果纹理的 uv 采样同一缩放。
                    float2 lp = (float2(px, py) - ResultRect.xy) * TexWH.xy / sz;
                    float2 clp = clamp(lp, float2(0.5, 0.5), TexWH.xy - 0.5);
                    float sd_tex = ShapeSd.SampleLevel(Smp, clp / TexWH.xy, 0.0);
                    float scl = 0.5 * (sz.x / max(TexWH.x, 1.0) + sz.y / max(TexWH.y, 1.0));
                    float2 extra = abs(lp - clp) * scl;
                    d = sd_tex * scl + length(extra);
                }
            }
        }
        float dash = 1.0;
        if (Border.x > 1.5) {
            // S3：静态虚线（无时间项/无流动动画）——仅选区边框。实段/周期来自 cb，
            // 非选区边框模式 Hint.z=0 → dash 恒 1（成品图边框保持实线）。
            // D26：矩形按边轴坐标；椭圆/自由形读 CPU 弧长纹理（沿轮廓真实等弧长，无拉伸）。
            float period = max(Hint.w, 1.0);
            float on = clamp(Hint.z, 0.0, period);
            if (on > 0.0) {
                float coord = 0.0;
                if (Border.y < 0.5) {
                    coord = S3DashCoordRect(px, py, SelBBox);
                } else if (px >= MaskRect.x && px < MaskRect.z
                    && py >= MaskRect.y && py < MaskRect.w) {
                    coord = ShapeArc.Load(int3((int)px, (int)py, 0));
                }
                dash = (frac(coord / period) * period < on) ? 1.0 : 0.0;
            }
            // S3：悬停区高亮（该边/角区 3px→4px + 提亮一档；离开 Hint.x=0 恢复默认）。
            // 仅矩形/椭圆：自由形（Border.y=2）不参与命中/悬停，只保留静态虚线。
            if (Hint.x > 0.5) {
                int hz = (int)(Hint.x + 0.5);
                bool hovered;
                if (Border.y < 0.5) {
                    hovered = S3RectZone(px, py, SelBBox, hz, HintCfg.x);
                } else if (Border.y < 1.5) {
                    hovered = (S3SectorZone(px, py, SelBBox) == hz);
                } else {
                    hovered = false;
                }
                if (hovered) {
                    hw = max(hw, Hint.y);
                    bc = bc * 1.25;
                }
            }
        }
        float ring = saturate(d + 0.5) * saturate(hw + 0.5 - d);  // 外环 d∈[0,hw)·两端 AA
        float ba = ring * dash * Border.w;
        // D12 修复保留：c 已是预乘域，over 必须整式一次到位（环外 ba=0 → alpha 严格=c.a）。
        c = float4(c.rgb * (1.0 - ba) + bc * ba, c.a * (1.0 - ba) + ba);
    }

    // D41：窗口模式 hover 原生 chrome（完整窗口框 + 标题胶囊/文本纹理）。
    // 仅 Awake + window hover 时 cb 非零（状态机保证与选区/成品图互斥；此处再守卫）。
    if (HoverRect.z > HoverRect.x && HoverRect.w > HoverRect.y) {
        float hw = max(HoverStyle.x, 1.0);
        // D43：圆角矩形框（半径 = 目标窗口物理圆角；0 = 直角，与旧 box SDF 等价）。
        float hd = RoundBoxSdf(px, py, HoverRect, max(HoverStyle.w, 0.0));
        float3 hbc = __BORDER_RGB__ * max(HintCfg.y, 1.0);
        // 外侧 1 逻辑 px 暗影（旧 DOM box-shadow 0 0 0 1px rgba(0,0,0,.25) 的等价环）
        float shw = max(HoverStyle.z, 0.0);
        float ha = clamp(HoverStyle.y, 0.0, 1.0);
        if (shw > 0.0) {
            float sh = saturate(hd - hw + 0.5) * saturate(hw + shw + 0.5 - hd);
            float sa = sh * 0.25 * ha;
            c = float4(c.rgb * (1.0 - sa), c.a * (1.0 - sa) + sa);
        }
        // 完整窗口实线框：与选区/成品图边框同一环公式/颜色/常量来源
        float ring = saturate(hd + 0.5) * saturate(hw + 0.5 - hd);
        float ba = ring * ha;
        c = float4(c.rgb * (1.0 - ba) + hbc * ba, c.a * (1.0 - ba) + ba);
        // 标题胶囊+文本（预乘；SDR 白锚定 HintCfg.y 与边框同口径）
        if (HoverTitle.z > HoverTitle.x && HoverTitle.w > HoverTitle.y
            && px >= HoverTitle.x && px < HoverTitle.z
            && py >= HoverTitle.y && py < HoverTitle.w) {
            float2 tuv = (float2(px, py) - HoverTitle.xy)
                / max(HoverTitle.zw - HoverTitle.xy, float2(1.0, 1.0));
            float4 tt = TitleTex.SampleLevel(Smp, tuv, 0.0)
                * clamp(HoverTitleStyle.x, 0.0, 1.0);
            tt.rgb *= max(HintCfg.y, 1.0);
            c = c * (1.0 - tt.a) + float4(tt.rgb, tt.a + c.a * (1.0 - tt.a));
        }
    }

    // 2.2 标注层（Anno.x>0.5 启用；无标注=0 不采样·零回归）：t5 = D2D1 离屏
    // FP16 scRGB 标注靶（预乘 alpha），与成品图同 uv 映射叠于 ResultRect 内。D2D1 输出
    // 预乘 → over：c = c×(1−a) + (anno.rgb, anno.a + c.a×(1−anno.a))（anno.rgb 已预乘·
    // alpha 项与前景合成同口径 over 结果·区别于成品图 straight alpha）。
    // 标注为 SDR 域 UI 色（线性 scRGB 1.0=80nits）；SDR 屏亮度消费留 2.4。
    // 2.2(e) compose：Anno.x=2 时此块不达（已走上方 Tex_Final 分支）——x<1.5 门控
    // 仅旧 v1 t5 路径生效。
    // SDR 域钳制（2026-10-19 设·2026-10-28 改等比）：SDR 显示（InSdrRegion / SDR 预览
    // Anno.y）下越界标注 rgb×a/max3(rgb) 等比保色相封顶（与 compose Over/Tex_Final
    // 分支同式·三处同步）——旧逐通道 min 钳致高亮暖色变黄绿；亮度(HDR 值>1)标注
    // 在 SDR 域不保持 HDR 状态，与 SDR 底图/导出 WYSIWYG 一致。
    if (Anno.x > 0.5 && Anno.x < 1.5 && px >= ResultRect.x && px < ResultRect.z && py >= ResultRect.y && py < ResultRect.w) {
        float2 auv = float2((px - ResultRect.x + 0.5) / (ResultRect.z - ResultRect.x), (py - ResultRect.y + 0.5) / (ResultRect.w - ResultRect.y));
        float4 an = AnnoTex.SampleLevel(Smp, auv, 0.0);
        if (InSdrRegion(px, py) || Anno.y > 0.5) {
            float ma = max(an.r, max(an.g, an.b));
            if (ma > an.a) an = float4(an.rgb * (an.a / ma), an.a);
        }
        // SDR 预览在 HDR 屏上的显示增益（B3-b·载体②·同 compose 分支口径）
        if (Anno.y > 0.5 && !InSdrRegion(px, py)) an = float4(an.rgb * Anno.w, an.a);
        c = c * (1.0 - an.a) + float4(an.rgb, an.a + c.a * (1.0 - an.a));
    }
    // A′：SDR 屏区域的 HDR→SDR 映射已在 ResultTex/ResultSdrTex 采样阶段按区域选纹理
    // 完成（与导出同源），此处不再对合成后 c 做整片软剪（旧 TonemapForSdr 已删）。
    // 输出：WinRT Composition 预乘 swapchain → 直出预乘 c（带真实 alpha）；
    // 回退 IGNORE → 恒不透明（形状透明已在 PS 内完成，与现状逐字节一致）。
    if (Param.w > 0.5) return c;
    return float4(c.rgb, 1.0);
}
"#;

/// PSMain 源码（D25/D27）：边框颜色由 `edge_hint::BORDER_COLOR_LINEAR` 单一来源注入，
/// 选区框与成品图框不再各写一份字面量（颜色/亮度同步）。宽度/alpha 走 cb 的同组
/// 常量，HLSL 这里只需补颜色。
fn ps_src() -> String {
    let c = edge_hint::BORDER_COLOR_LINEAR;
    PS_SRC.replace(
        "__BORDER_RGB__",
        &format!("float3({:.3}, {:.3}, {:.3})", c[0], c[1], c[2]),
    )
}

/// 压暗 compute（S2）：遮罩外压暗、遮罩内 ×1.0——**不再按形状解析重算**，
/// 直接采样掩膜纹理（S2 遮罩=压暗/亮区单一真源）：`f = lerp(外系数, 1.0, mask)`。
/// 外系数（D16）：SDR 屏区域 = `Param.y`、HDR 屏区域 = `Param.z`，两者都由
/// `core::display::dim_keep_linear` 从同一个显示域输入换算（禁用字面常量）。
/// 遮罩几何由 `core::mask` 一次性光栅化并缓存（形状/选区变化才重建；桌面内容变化
/// 不重建）；本 shader 只剩采样，矩形/椭圆/自由在 GPU 侧完全同一条路径。
/// MaskRect = 遮罩有效区 xyxy（并集局部像素；区域外覆盖率 0——无需清除旧内容）。
/// Origin = 本次 dispatch 区域原点（增量重写：dt 局部坐标 → 全局坐标采样/写入；
/// 全屏 dispatch 时 Origin=0，与旧语义完全一致）。
const CS_DIM_SRC: &str = r#"
#define SDR_RECT_MAX 4
Texture2D<float4> Src : register(t0);
Texture2D<float> MaskTex : register(t1);
Texture2D<float> Mask2Tex : register(t2); // D47：亮度过渡 from 遮罩（旧目标可见区域）
RWTexture2D<float4> Dst : register(u0);
cbuffer Cb : register(b0) {
    float4 Hole;
    float4 Param;
    float4 ResultRect;
    float4 MaskRect;
    float4 FullWH;
    float4 TexWH;
    float4 Origin;
    float4 SdrRects[SDR_RECT_MAX]; // D16：SDR 屏区域 xyxy（外系数按屏取 Param.y/Param.z）
    float4 Mask2Rect; // D47：from 遮罩有效区 xyxy（全 0 = 无 from 遮罩）
};

// 像素是否落在 SDR 屏区域（与 PSMain/compose 同名函数同语义，仅用于选压暗系数）。
bool InSdrRegion(float px, float py) {
    [unroll]
    for (int i = 0; i < SDR_RECT_MAX; i++) {
        float4 r = SdrRects[i];
        if (px >= r.x && px < r.z && py >= r.y && py < r.w) return true;
    }
    return false;
}

[numthreads(8, 8, 1)]
void CSDim(uint3 dt : SV_DispatchThreadID) {
    // 区域化 dispatch（2026-09-06 性能）：dt 为区域局部坐标，加 Origin 得全局
    // 坐标；越界（区域贴边余块/全屏尺寸非 8 倍数）直接剔除。
    uint gx = dt.x + (uint)Origin.x;
    uint gy = dt.y + (uint)Origin.y;
    if (gx >= (uint)FullWH.x || gy >= (uint)FullWH.y) return;
    float4 c = Src[uint2(gx, gy)];
    float2 p = float2((float)gx + 0.5, (float)gy + 0.5);
    // D16：外系数只由屏域决定（SDR 屏 / HDR 屏各一个换算值，来自
    // core::display::dim_keep_linear），与形状无关——矩形/椭圆/自由同一条数学。
    float outer = InSdrRegion(p.x, p.y) ? Param.y : Param.z;
    float f = outer;
    if (Param.x > 0.5) {
        // D47：S2 亮度过渡——t1 = 新目标遮罩（权重 Param.w）、t2 = from 遮罩
        // （权重 1-Param.w）。稳态 Param.w=1 / Mask2Rect 全 0 时退化为旧单遮罩公式
        // `lerp(outer, 1.0, saturate(MaskTex.Load))`（逐位一致）。
        float cov1 = 0.0;
        float cov2 = 0.0;
        if (p.x >= MaskRect.x && p.x < MaskRect.z && p.y >= MaskRect.y && p.y < MaskRect.w) {
            cov1 = saturate(MaskTex.Load(int3((int)gx, (int)gy, 0)));
        }
        if (p.x >= Mask2Rect.x && p.x < Mask2Rect.z && p.y >= Mask2Rect.y && p.y < Mask2Rect.w) {
            cov2 = saturate(Mask2Tex.Load(int3((int)gx, (int)gy, 0)));
        }
        float cov = saturate(cov1 * Param.w + cov2 * (1.0 - Param.w));
        // 遮罩内 *1.0、遮罩外 *outer（1px AA 已在遮罩里）
        f = lerp(outer, 1.0, cov);
    }
    Dst[uint2(gx, gy)] = float4(c.rgb * f, c.a);
}
"#;

/// 4×4 box 平均降采样（1/4 尺寸）。
const CS_DOWN_SRC: &str = r#"
Texture2D<float4> Src : register(t0);
RWTexture2D<float4> Dst : register(u0);
cbuffer BlurCb : register(b0) {
    float4 MonRects[4];
    float4 MonParams;   // x = 显示器数量
};
// 当前像素所在的显示器矩形（并集本地坐标 → 整数像素范围）；未命中返回全图。
int4 MonitorRectAt(float2 c) {
    int n = (int)MonParams.x;
    for (int i = 0; i < n; i++) {
        float4 r = MonRects[i];
        if (c.x >= r.x && c.x < r.x + r.z && c.y >= r.y && c.y < r.y + r.w)
            return int4((int)r.x, (int)r.y, (int)(r.x + r.z) - 1, (int)(r.y + r.w) - 1);
    }
    return int4(0, 0, 0x7fffffff, 0x7fffffff);
}
[numthreads(8, 8, 1)]
void CSDown(uint3 dt : SV_DispatchThreadID) {
    uint w, h;
    Dst.GetDimensions(w, h);
    if (dt.x >= w || dt.y >= h) return;
    int2 base = int2((int)dt.x, (int)dt.y) * 4;
    // 全分辨率坐标 → 找所在屏 → clamp 4×4 采样点（防止跨屏取像）
    int4 r = MonitorRectAt(float2(base) + 2.0);
    float4 acc = 0.0;
    [unroll]
    for (int dy = 0; dy < 4; dy++)
        [unroll]
        for (int dx = 0; dx < 4; dx++) {
            int2 p = base + int2(dx, dy);
            p = clamp(p, r.xy, r.zw);
            acc += Src[p];
        }
    Dst[dt.xy] = acc / 16.0;
}
"#;

const CS_BLUR_SRC: &str = r#"
Texture2D<float4> Src : register(t0);
RWTexture2D<float4> Dst : register(u0);
cbuffer BlurCb : register(b0) {
    float4 MonRects[4];
    float4 MonParams;   // x = 显示器数量
};
// 当前像素所在的显示器矩形（并集本地坐标 → 整数像素范围）；未命中返回全图。
int4 MonitorRectAt(float2 c) {
    int n = (int)MonParams.x;
    for (int i = 0; i < n; i++) {
        float4 r = MonRects[i];
        if (c.x >= r.x && c.x < r.x + r.z && c.y >= r.y && c.y < r.y + r.w)
            return int4((int)r.x, (int)r.y, (int)(r.x + r.z) - 1, (int)(r.y + r.w) - 1);
    }
    return int4(0, 0, 0x7fffffff, 0x7fffffff);
}
[numthreads(8, 8, 1)]
void CSBlur(uint3 dt : SV_DispatchThreadID) {
    uint w, h;
    Dst.GetDimensions(w, h);
    if (dt.x >= w || dt.y >= h) return;
    // 输出像素中心 → 并集全分辨率坐标定位所在屏；采样点 dt 是 **small 坐标**，
    // clamp 边界必须换算成 small 坐标（÷4），否则 0..2879 恒包含 0..1679 → 形同虚设。
    int4 r = MonitorRectAt((float2((int)dt.x, (int)dt.y) + 0.5) * 4.0);
    r = int4(r.x >> 2, r.y >> 2, r.z >> 2, r.w >> 2);
    float4 acc = 0.0;
    [unroll]
    for (int dy = -2; dy <= 2; dy++)
        [unroll]
        for (int dx = -2; dx <= 2; dx++) {
            int2 p = int2((int)dt.x + dx, (int)dt.y + dy);
            p = clamp(p, r.xy, r.zw);
            acc += Src[p];
        }
    Dst[dt.xy] = acc / 25.0;
}
"#;

// ============================== 窗口过程 ==============================

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // 全窗命中测试穿透（2026-09 穿透根治防御）：单独 WS_EX_TRANSPARENT 实锤
        // 不穿透（需 +WS_EX_LAYERED 但破坏 D3D flip swapchain 渲染）→ 改用
        // WM_NCHITTEST 返 HTTRANSPARENT（任务栏带同机制实证）——本层零交互拦截，
        // 鼠标/触摸/滚轮全穿透到下层页面（触摸板 PTP 手势须直达页面）。
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ============================== 测试 ==============================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu_util::compile_shader;
    use windows::core::s;

    /// ④-3 着色器语法护栏：headless 编译全部 HLSL（D3DCompile 纯 CPU 编译，无需
    /// GPU/显示/窗口）。cargo build 查不说着色器语法（运行时才 D3DCompile）——本测
    /// 捕获语法回归（PSMain/CSDim 改动）；失败时 compile_shader 已 nlog 打印 HLSL 错误行号，assert 附带定位。
    #[test]
    fn hlsl_shaders_compile() {
        unsafe {
            compile_shader(VS_SRC, s!("VSMain"), s!("vs_5_0")).expect("VS_SRC 编译失败");
            compile_shader(&ps_src(), s!("PSMain"), s!("ps_5_0")).expect("PS_SRC 编译失败");
            compile_shader(PS_DIAG_SRC, s!("PSMain"), s!("ps_5_0")).expect("PS_DIAG_SRC 编译失败");
            compile_shader(CS_DIM_SRC, s!("CSDim"), s!("cs_5_0")).expect("CS_DIM_SRC 编译失败");
            compile_shader(CS_DOWN_SRC, s!("CSDown"), s!("cs_5_0")).expect("CS_DOWN_SRC 编译失败");
            compile_shader(CS_BLUR_SRC, s!("CSBlur"), s!("cs_5_0")).expect("CS_BLUR_SRC 编译失败");
            // 成品图/取色胶囊 PS（2026-12-06 补）：此前漏在这条护栏之外——胶囊着色器
            // 曾因 HLSL 保留字 `line` 在运行时才暴露（会话一开始就 init 失败）。
            compile_shader(PS_PICK_CAP_SRC, s!("PSPickCap"), s!("ps_5_0"))
                .expect("PS_PICK_CAP_SRC 编译失败");
            // D34 P-3：结果层独立 PS（拆出成品图+标注的真实内容通路）
            compile_shader(PS_RESULT_SRC, s!("PSMain"), s!("ps_5_0"))
                .expect("PS_RESULT_SRC 编译失败");
        }
    }    /// S5 几何：屏矩形 → 成品图纹理空间裁剪
    /// 标注锚定不变量：SDR 域恒 1.0；HDR 域 = SDR 白 / 80。两条路径（compose /
    /// clip）都调同一个 `anno_anchor`，这条测试防的是"某条路径自己算一份"再次分叉。
    #[test]
    fn anno_anchor_is_single_source() {
        use crate::core::save::anno_anchor;
        assert_eq!(anno_anchor(true, 80.0), 1.0);
        assert_eq!(anno_anchor(true, 240.0), 1.0);
        assert!((anno_anchor(false, 240.0) - 3.0).abs() < 1e-6);
        assert!((anno_anchor(false, 80.0) - 1.0).abs() < 1e-6);
    }
    /// D37-c：标注/光晕域判定与底图选择同条件——SDR 预览 + 映射纹理在位时，
    /// 即使显示侧是 HDR 屏也归 SDR 域（修复 SDR 预览在 HDR 屏上标注过亮/失真）；
    /// HDR 预览 HDR 屏仍是 HDR/raw 域；SDR 屏恒 SDR 域。
    #[test]
    fn anno_domain_follows_base_mapping() {
        // HDR 屏：SDR 预览 + result_sdr → SDR 域；HDR 预览 → HDR/raw 域
        assert!(anno_is_sdr_domain(true, true, true));
        assert!(!anno_is_sdr_domain(true, false, true));
        // SDR 预览但无映射纹理（raw 回退）→ 仍按 HDR/raw 域（与 base=raw 同条件）
        assert!(!anno_is_sdr_domain(true, true, false));
        // SDR 屏：恒 SDR 域
        assert!(anno_is_sdr_domain(false, false, false));
        assert!(anno_is_sdr_domain(false, true, true));
    }
    /// B3-b：`display_gain` 的入参构造是**纯函数**、只有这一份——显示层
    /// 唯一呈现路径使用它，防"各算一份白点/域判"再次分叉。
    /// 语义：相交屏里**只有 HDR 屏**算映射目标；白点取相交 HDR 屏最大值；
    /// 没有相交 HDR 屏（全 SDR / 无交集 / 贴边）→ has_mapped=false + 基准 80。
    #[test]
    fn display_gain_inputs_cross_screen_max_white() {
        // 主屏在原点（HDR·240nits）、副屏负 x（HDR·160nits）、SDR 屏在右（白点 300
        // 也不参与——SDR 屏不是映射目标屏，且 sdr_gain 会因基准 80 回落 1.0）
        let screens: [ScreenSnap; 3] = [
            (0, 0, 2560, 1440, true, 240.0),
            (-1920, 0, 1920, 1080, true, 160.0),
            (2560, 0, 1920, 1080, false, 300.0),
        ];
        // 全在主屏 → 该屏白点
        assert_eq!(
            display_gain_inputs(&screens, 100, 100, 300, 200),
            (true, 240.0)
        );
        // 全在副屏（负原点）→ 该屏白点
        assert_eq!(
            display_gain_inputs(&screens, -1000, 100, 300, 200),
            (true, 160.0)
        );
        // 跨屏（副屏 ∩ 主屏）→ 取最大值（最亮屏口径，与旧域判一致）
        assert_eq!(
            display_gain_inputs(&screens, -100, 100, 400, 200),
            (true, 240.0)
        );
        // 只在 SDR 屏 → 不是映射目标（白点回落基准 80 → display_gain 得 1.0）
        assert_eq!(
            display_gain_inputs(&screens, 3000, 100, 100, 100),
            (false, 80.0)
        );
        // 无交集 / 贴边（x = 主屏右边界 → 半开区间不算相交）→ 不增益
        assert_eq!(
            display_gain_inputs(&screens, 10000, 100, 100, 100),
            (false, 80.0)
        );
        assert_eq!(
            display_gain_inputs(
                &[(0, 0, 2560, 1440, true, 240.0)],
                2560,
                100,
                100,
                100
            ),
            (false, 80.0)
        );
        // 退化矩形不参与（宽/高 ≤ 0 时不相交）
        assert_eq!(
            display_gain_inputs(&screens, 0, 0, 0, 100),
            (false, 80.0)
        );
    }

    // ---------- D10：过渡动画的纯函数（曲线 / 矩形插值 / 放置几何） ----------

    /// 缓动曲线端点与退化参数（直线 y=x 的贝塞尔 = 恒等）：
    /// 曲线令牌传错（非单调/越界）时也不得产生 NaN/越界值。
    #[test]
    fn cubic_bezier_ease_endpoints() {
        let linear = [0.0f32, 0.0, 1.0, 1.0];
        assert!(cubic_bezier_ease(linear, 0.0).abs() < 1e-4);
        assert!((cubic_bezier_ease(linear, 1.0) - 1.0).abs() < 1e-4);
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((cubic_bezier_ease(linear, x) - x).abs() < 2e-3);
        }
        // 越界输入被 clamp（不会给出 <0 / >1 的进度）；曲线取统一入场令牌
        let strong = crate::motion::EASE_ENTER;
        assert!(cubic_bezier_ease(strong, -5.0).abs() < 1e-4);
        assert!((cubic_bezier_ease(strong, 5.0) - 1.0).abs() < 1e-4);
    }

    /// 矩形插值：端点精确、宽高恒 ≥1（合成器不接受 0 尺度）、中间值夹在两端之间。
    #[test]
    fn lerp_rect_endpoints() {
        let from = Rect { x: 10, y: 20, width: 400, height: 300 };
        let to = Rect { x: 110, y: 220, width: 200, height: 150 };
        let a = lerp_rect(from, to, 0.0);
        assert_eq!((a.x, a.y, a.width, a.height), (10, 20, 400, 300));
        let b = lerp_rect(from, to, 1.0);
        assert_eq!((b.x, b.y, b.width, b.height), (110, 220, 200, 150));
        let m = lerp_rect(from, to, 0.5);
        assert_eq!((m.x, m.y, m.width, m.height), (60, 120, 300, 225));
        // 退化目标（0 尺寸）必须钳到 1，否则 Surface 尺度为 0 = 整张图消失
        let z = lerp_rect(from, Rect { x: 0, y: 0, width: 0, height: 0 }, 1.0);
        assert_eq!((z.width, z.height), (1, 1));
    }

    /// 圆角：椭圆/自由形（0）恒 0；矩形按宽度比缩放（与原前端逐拍口径一致）。
    #[test]
    fn lerp_radius_scales_with_width() {
        assert_eq!(lerp_radius(0.0, 400, 200), 0.0);
        // 起点 12px、宽度 400→200 → 终点 6px
        assert_eq!(lerp_radius(12.0, 400, 200), 6.0);
        assert_eq!(lerp_radius(12.0, 400, 400), 12.0);
        // 极小宽度比也不得归零（圆角像素下限 1，否则成品图四角是直角）
        assert_eq!(lerp_radius(12.0, 4000, 100), 1.0);
    }

    /// D13：逐拍几何——椭圆/自由（radius0=0）的 result.rect 必须真的
    /// 从选区原位移动到目标位（唯一合成路径）；端点精确、中间单调。
    #[test]
    fn place_anim_step_moves_composite_result_rect() {
        // 与实机日志同几何：ellipse 629x606 (274,234) → (1126,529)
        let from = Rect { x: 274, y: 234, width: 629, height: 606 };
        let to = Rect { x: 1126, y: 529, width: 629, height: 606 };
        let bez = [0.20f32, 0.70, 0.30, 1.00];
        let (r0, rad0, e0, done0) = place_anim_step(from, to, 0.0, 0.0, bez);
        assert_eq!(r0, from);
        assert_eq!(rad0, 0.0);
        assert!(e0.abs() < 1e-6 && !done0);
        let (r1, rad1, e1, done1) = place_anim_step(from, to, 0.0, 1.0, bez);
        assert_eq!(r1, to);
        assert_eq!(rad1, 0.0);
        assert!((e1 - 1.0).abs() < 1e-4 && done1);
        let (rm, _, em, done_m) = place_anim_step(from, to, 0.0, 0.5, bez);
        assert!(em > 0.0 && em < 1.0 && !done_m);
        assert!(rm.x > from.x && rm.x < to.x, "x={}", rm.x);
        assert!(rm.y > from.y && rm.y < to.y, "y={}", rm.y);
        assert_eq!((rm.width, rm.height), (629, 606));
        // free 几何（与实机日志同）：y 反向（190 → 155）也必须真的动
        let ff = Rect { x: 26, y: 190, width: 874, height: 1354 };
        let ft = Rect { x: 1003, y: 155, width: 874, height: 1354 };
        let (fm, _, _, _) = place_anim_step(ff, ft, 0.0, 0.5, bez);
        assert!(fm.x > ff.x && fm.x < ft.x, "x={}", fm.x);
        assert!(fm.y < ff.y && fm.y > ft.y, "y={}", fm.y);
    }

    /// D34 P-4：合成器时间线几何计划与逐拍 place_anim_step 同源同终态——
    /// 起点=选区原位（Scale 起点宽高比）、终点=放置目标位（Scale=1/Opacity=1），
    /// 终态圆角=逐拍 p=1 的圆角（同一 lerp_radius）。
    #[test]
    fn place_pose_timeline_endpoints_match_step_and_final_state() {
        let bez = [0.20f32, 0.70, 0.30, 1.00];
        // 矩形（带圆角）：大选区缩到目标位
        let from = Rect { x: 100, y: 200, width: 4140, height: 2280 };
        let to = Rect { x: 520, y: 260, width: 2528, height: 1392 };
        let radius0 = 12.0f32;
        let tl = place_pose_timeline(from, to, radius0, bez);
        let (r1, rad1, _, _) = place_anim_step(from, to, radius0, 1.0, bez);
        assert_eq!(tl.start_rect, from);
        assert_eq!(tl.final_rect, to);
        assert_eq!(tl.final_rect, r1);
        assert_eq!(tl.final_radius, rad1);
        assert_eq!(tl.start_radius, place_anim_step(from, to, radius0, 0.0, bez).1);
        // 起点 Scale = 选区/目标尺寸；终点 Scale = 1（与 place_anim_step 起止 rect 等价）
        assert!((tl.start_scale.0 - 4140.0 / 2528.0).abs() < 1e-6);
        assert!((tl.start_scale.1 - 2280.0 / 1392.0).abs() < 1e-6);
        assert_eq!(tl.final_scale, (1.0, 1.0));
        assert_eq!((tl.start_opacity, tl.final_opacity), (0.0, 1.0));
        // 起点 offset + 起点 scale × 终态尺寸 == 选区原位
        let sx = tl.start_scale.0 * to.width as f32;
        let sy = tl.start_scale.1 * to.height as f32;
        assert!((sx - from.width as f32).abs() < 1e-3);
        assert!((sy - from.height as f32).abs() < 1e-3);
        // 椭圆/自由（radius0=0）终态圆角恒 0
        let tl0 = place_pose_timeline(from, to, 0.0, bez);
        assert_eq!(tl0.start_radius, 0.0);
        assert_eq!(tl0.final_radius, 0.0);
    }

    /// D51：只有"矩形缩放过渡"才启用廉价边框层；窗口/普通区域 1:1 平移仍走既有
    /// ShapeVisual 路径（端点相同→无尺寸变化→本来无停顿、零回归）。
    #[test]
    fn cheap_border_only_for_scaling_transitions() {
        let full_from = Rect { x: 0, y: 0, width: 2880, height: 1800 };
        let full_to = Rect { x: 326, y: 136, width: 2227, height: 1392 };
        assert!(place_uses_cheap_border(full_from, full_to));
        // 窗口确认（实测 1068×682 原位→目标同位尺寸）：1:1 平移不启用
        let wf = Rect { x: 276, y: 242, width: 1068, height: 682 };
        let wt = Rect { x: 906, y: 491, width: 1068, height: 682 };
        assert!(!place_uses_cheap_border(wf, wt));
        // 大区域 contain 缩放
        let rf = Rect { x: 0, y: 100, width: 2880, height: 1586 };
        let rt = Rect { x: 176, y: 136, width: 2528, height: 1392 };
        assert!(place_uses_cheap_border(rf, rt));
    }

    /// D51：廉价边框部件——4 边厚度恒 3px（只变长度/位置）、4 角原点按固定半径 R
    /// 的圆角矩形排布，终态与现 ShapeVisual 终态环同口径（边+角无缝拼合）；端点/中点
    /// 线性（同一条缓动曲线）；四分之一圆环点列在本地 [0,R+3]² 内、到弧心距离 ∈[R,R+3]。
    #[test]
    fn cheap_border_parts_tile_ring_and_keep_3px_thickness() {
        let from = Rect { x: 0, y: 0, width: 2880, height: 1800 };
        let to = Rect { x: 326, y: 136, width: 2227, height: 1392 };
        let bez = [0.0f32, 0.0, 0.58, 1.0];
        let tl = place_pose_timeline(from, to, 12.0, bez);
        let r = tl.final_radius;
        assert_eq!(r, 9.0);
        let (e0, c0) = cheap_border_parts_at(from, to, r, 0.0);
        let (e1, c1) = cheap_border_parts_at(from, to, r, 1.0);
        let (em, cm) = cheap_border_parts_at(from, to, r, 0.5);
        for i in 0..4 {
            let h_axis = i < 2;
            assert_eq!(e0[i][if h_axis { 3 } else { 2 }], 3.0);
            assert_eq!(e1[i][if h_axis { 3 } else { 2 }], 3.0);
            for k in 0..4 {
                assert!((em[i][k] - (e0[i][k] + e1[i][k]) * 0.5).abs() < 1e-3);
            }
            assert!((cm[i][0] - (c0[i][0] + c1[i][0]) * 0.5).abs() < 1e-3);
            assert!((cm[i][1] - (c0[i][1] + c1[i][1]) * 0.5).abs() < 1e-3);
        }
        // 终态无缝拼合：上边左端 = 左上角 box 右边；上边右端 = 右上角 box 左边
        assert!((e1[0][0] - (to.x as f32 + r)).abs() < 1e-3);
        assert!((e1[0][2] - (to.width as f32 - 2.0 * r)).abs() < 1e-3);
        assert!((c1[0][0] + (r + 3.0) - e1[0][0]).abs() < 1e-3);
        assert!((c1[0][1] + (r + 3.0) - (to.y as f32 + r)).abs() < 1e-3);
        assert!((c1[1][0] - e1[0][0] - e1[0][2]).abs() < 1e-3);
        assert!((c1[2][0] + (r + 3.0) - (to.x as f32 + to.width as f32 + 3.0)).abs() < 1e-3);
        assert!((c1[2][1] + (r + 3.0) - (to.y as f32 + to.height as f32 + 3.0)).abs() < 1e-3);
        // 四分之一圆环点列
        for corner in 0..4 {
            let pts = quarter_ring_points(corner, r, 16);
            assert!(pts.len() > 8);
            let (cx, cy) = match corner {
                0 => (r + 3.0, r + 3.0),
                1 => (0.0, r + 3.0),
                2 => (0.0, 0.0),
                _ => (r + 3.0, 0.0),
            };
            for p in pts.iter() {
                assert!(p[0] >= -1e-3 && p[0] <= r + 3.0 + 1e-3);
                assert!(p[1] >= -1e-3 && p[1] <= r + 3.0 + 1e-3);
                let d = ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt();
                assert!(d >= r - 1e-3 && d <= r + 3.0 + 1e-3);
            }
        }
    }

    /// D53：椭圆缩放过渡的廉价边框计划——128 段精灵（弦长=环顶点距离）、
    /// 方向/法线由终态定、中点长度线性（与同一缓动的时间线线性插值一致）；
    /// 无连接点；1:1 平移不启用廉价层。
    #[test]
    fn cheap_border_ellipse_segments_follow_ring_and_scale() {
        let from = Rect { x: 0, y: 0, width: 2880, height: 1800 };
        let to = Rect { x: 326, y: 136, width: 2227, height: 1392 };
        let frame = cheap_frame_plan(1, from, to, None).expect("ellipse plan");
        let CheapFrame::Ring { shape, segs, dots0, dots1 } = &frame else {
            panic!("ellipse should be Ring");
        };
        assert_eq!(*shape, 1);
        assert_eq!(segs.len(), CHEAP_ELLIPSE_SEGS);
        assert!(dots0.is_empty() && dots1.is_empty());
        let r0 = cheap_ring_points(1, from, None, CHEAP_ELLIPSE_SEGS).unwrap();
        let r1 = cheap_ring_points(1, to, None, CHEAP_ELLIPSE_SEGS).unwrap();
        assert_eq!(r0.len(), CHEAP_ELLIPSE_SEGS);
        let n = segs.len();
        for i in 0..n {
            let a = segs[i].angle_deg.to_radians();
            let (ux, uy) = (a.cos(), a.sin());
            let (nx, ny) = (-uy, ux);
            // 起点中线 = Offset + 1.5·法线 = 环顶点
            let ax = segs[i].off0[0] + 1.5 * nx;
            let ay = segs[i].off0[1] + 1.5 * ny;
            assert!((ax - r0[i][0]).abs() < 0.05 && (ay - r0[i][1]).abs() < 0.05);
            let bx = segs[i].off1[0] + 1.5 * nx;
            let by = segs[i].off1[1] + 1.5 * ny;
            assert!((bx - r1[i][0]).abs() < 0.05 && (by - r1[i][1]).abs() < 0.05);
            // 长度 = 弦长（from/to）
            let j = (i + 1) % n;
            let d0 = ((r0[j][0] - r0[i][0]).powi(2) + (r0[j][1] - r0[i][1]).powi(2)).sqrt();
            let d1 = ((r1[j][0] - r1[i][0]).powi(2) + (r1[j][1] - r1[i][1]).powi(2)).sqrt();
            assert!((segs[i].len0 - d0).abs() < 0.05);
            assert!((segs[i].len1 - d1).abs() < 0.05);
            // 同方向（缩放保持宽高比）→ 方向角不随进度变化；中点长度 = 两端均值
            let mid = ((r0[j][0] + r1[j][0] - r0[i][0] - r1[i][0]) * 0.5).powi(2)
                + ((r0[j][1] + r1[j][1] - r0[i][1] - r1[i][1]) * 0.5).powi(2);
            assert!(((segs[i].len0 + segs[i].len1) * 0.5 - mid.sqrt()).abs() < 0.1);
        }
        // 尺寸不变（纯平移）→ 不启用廉价层
        let moved = Rect { x: 100, y: 80, width: from.width, height: from.height };
        assert!(cheap_frame_plan(1, from, moved, None).is_none());
    }

    /// D53：自由形缩放过渡的廉价边框计划——每边一段精灵 + 每顶点圆角连接点，
    /// 段起点/长度严格跟随偏移多边形（与现 ShapeVisual 边框同一 free_border_points），
    /// 连接点 = 顶点；1:1 平移/无点列 → 不启用（回退现路径）。
    #[test]
    fn cheap_border_free_segments_follow_offset_polygon_and_joins() {
        let from = Rect { x: 40, y: 40, width: 2800, height: 1720 };
        let to = Rect { x: 307, y: 136, width: 2266, height: 1392 };
        let uv = vec![[0.0f32, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.6]];
        let frame = cheap_frame_plan(2, from, to, Some(&uv)).expect("free plan");
        let CheapFrame::Ring { shape, segs, dots0, dots1 } = &frame else {
            panic!("free should be Ring");
        };
        assert_eq!(*shape, 2);
        let r0 = cheap_ring_points(2, from, Some(&uv), 0).unwrap();
        let r1 = cheap_ring_points(2, to, Some(&uv), 0).unwrap();
        let n = r0.len();
        assert_eq!(segs.len(), n);
        assert_eq!(dots0.len(), n);
        assert_eq!(dots1.len(), n);
        for i in 0..n {
            let j = (i + 1) % n;
            let a = segs[i].angle_deg.to_radians();
            let (nx, ny) = (-a.sin(), a.cos());
            let ax = segs[i].off0[0] + 1.5 * nx;
            let ay = segs[i].off0[1] + 1.5 * ny;
            let bx = segs[i].off1[0] + 1.5 * nx;
            let by = segs[i].off1[1] + 1.5 * ny;
            // 段起点 = 偏移多边形顶点（容差容纳 from/to 弦方向微小差异）
            assert!((ax - r0[i][0]).abs() < 0.1 && (ay - r0[i][1]).abs() < 0.1);
            assert!((bx - r1[i][0]).abs() < 0.1 && (by - r1[i][1]).abs() < 0.1);
            let d0 = ((r0[j][0] - r0[i][0]).powi(2) + (r0[j][1] - r0[i][1]).powi(2)).sqrt();
            let d1 = ((r1[j][0] - r1[i][0]).powi(2) + (r1[j][1] - r1[i][1]).powi(2)).sqrt();
            assert!((segs[i].len0 - d0).abs() < 0.05);
            assert!((segs[i].len1 - d1).abs() < 0.05);
            // 顶点圆角连接点 = 偏移多边形顶点
            assert!((dots0[i][0] - r0[i][0]).abs() < 1e-3 && (dots0[i][1] - r0[i][1]).abs() < 1e-3);
            assert!((dots1[i][0] - r1[i][0]).abs() < 1e-3 && (dots1[i][1] - r1[i][1]).abs() < 1e-3);
        }
        // 纯平移（窗口确认）不启用；缺少点列回退
        let moved = Rect { x: from.x + 100, y: from.y + 80, width: from.width, height: from.height };
        assert!(cheap_frame_plan(2, from, moved, Some(&uv)).is_none());
        assert!(cheap_frame_plan(2, from, to, None).is_none());
    }

    // ---------- D33：自由形结果距离场（EDT）预计算/复用判定 ----------

    /// D33：Result 距离场来源判定纯函数——free 且预计算载荷长度 = w×h 才复用
    /// （渲染线程只上传）；缺载荷/长度不符兜底现算；矩形/椭圆/非法尺寸不建。
    #[test]
    fn decide_result_sd_reuses_precomputed_payload_only_when_len_matches() {
        assert_eq!(
            decide_result_sd(2, 2250, 1026, Some(2250 * 1026)),
            SdSource::Precomputed
        );
        // 载荷缺失/长度不符（含多给）→ 渲染线程兜底现算（语义不变，正常不会走到）
        assert_eq!(decide_result_sd(2, 2250, 1026, None), SdSource::Recompute);
        assert_eq!(
            decide_result_sd(2, 2250, 1026, Some(2250 * 1026 - 1)),
            SdSource::Recompute
        );
        assert_eq!(
            decide_result_sd(2, 2250, 1026, Some(2250 * 1026 + 1)),
            SdSource::Recompute
        );
        // 矩形/椭圆走解析 SDF：即使带了载荷也不建距离纹理（零额外开销）
        assert_eq!(decide_result_sd(0, 10, 10, Some(100)), SdSource::None);
        assert_eq!(decide_result_sd(1, 10, 10, Some(100)), SdSource::None);
        // 非法尺寸不建（不 panic、不建半成品纹理）
        assert_eq!(decide_result_sd(2, 0, 10, Some(0)), SdSource::None);
        assert_eq!(decide_result_sd(2, -3, 10, Some(0)), SdSource::None);
        assert_eq!(decide_result_sd(2, 10, 0, Some(0)), SdSource::None);
    }

    /// D33：precompute 与旧渲染线程计算逐值一致（同一 signed_distance_field、
    /// 同一 f16 量化口径）——搬线程不改变距离场精度/边框画质。
    #[test]
    fn result_sd_from_alpha_matches_mask_sdf_after_f16_rounding() {
        let (w, h) = (4i32, 4i32);
        let mut bytes = vec![0u8; (w * h * 8) as usize];
        let mut inside = vec![false; (w * h) as usize];
        let on = half::f16::from_f32(1.0).to_bits().to_le_bytes();
        for y in 1..3 {
            for x in 1..3 {
                let i = (y * 4 + x) as usize;
                bytes[i * 8 + 6..i * 8 + 8].copy_from_slice(&on);
                inside[i] = true;
            }
        }
        let img = Fp16Img { bytes, w, h };
        let data = result_sd_from_alpha(&img).expect("free 结果距离场数据");
        assert_eq!(data.len(), 16);
        let expected = crate::core::mask::signed_distance_field(&inside, 4, 4);
        for (got, want) in data.iter().zip(expected.iter()) {
            assert_eq!(got.to_f32(), half::f16::from_f32(*want).to_f32());
        }
        // 非法尺寸/字节不足返回 None（不 panic；调用方按 decide_result_sd 兜底/降级）
        assert!(result_sd_from_alpha(&Fp16Img {
            bytes: Vec::new(),
            w: 4,
            h: 4
        })
        .is_none());
        assert!(result_sd_from_alpha(&Fp16Img {
            bytes: Vec::new(),
            w: 0,
            h: 0
        })
        .is_none());
    }

    // ---------- H6：显示状态代际（remap 与 place 竞态的唯一判据） ----------

    /// 过期代际必须被丢弃（迟到的 remap/move/settle 不得把已完成态回退），
    /// 同代际与新代际生效（新代际前移）；gen=0 为后端内部命令，恒放行。
    #[test]
    fn stale_generation_dropped_same_generation_applies() {
        let mut state_gen = 7u64;
        // 旧代际（上一轮 place/remap 的迟到异步命令）→ 丢弃，且不得回退 state_gen
        assert_eq!(decide_gen(&mut state_gen, 6), GenDecision::Stale);
        assert_eq!(state_gen, 7, "丢弃旧代际时不得改动 state_gen");
        assert_eq!(decide_gen(&mut state_gen, 1), GenDecision::Stale);
        assert_eq!(state_gen, 7);
        // 同代际 → 生效（不推进）：同一轮的 remap 与 place 都按同一号挂接
        assert_eq!(decide_gen(&mut state_gen, 7), GenDecision::Accept);
        assert_eq!(state_gen, 7);
        // 新代际（前端下一次逻辑切换）→ 生效并前移
        assert_eq!(decide_gen(&mut state_gen, 8), GenDecision::Accept);
        assert_eq!(state_gen, 8);
        // gen=0（手势自驱 Dim 等后端内部命令）→ 恒放行、不参与代际比较
        assert_eq!(decide_gen(&mut state_gen, 0), GenDecision::Accept);
        assert_eq!(state_gen, 8, "gen=0 不参与代际比较");
    }

    // ---------- D57：ResultMove 单调序号（同会话内旧位置不覆盖新位置） ----------
    #[test]
    fn stale_move_seq_dropped_newer_applies() {
        let mut last = 0u64;
        // 首次 move(seq=1) 生效并推进
        assert!(accept_move_seq(&mut last, 1));
        assert_eq!(last, 1);
        // 更新的 seq 生效并推进
        assert!(accept_move_seq(&mut last, 5));
        assert_eq!(last, 5);
        // 乱序/迟到的旧 seq → 丢弃，不推进
        assert!(!accept_move_seq(&mut last, 3));
        assert_eq!(last, 5, "丢弃旧 seq 时不得推进序号");
        // 同 seq 重放（幂等重发）允许
        assert!(accept_move_seq(&mut last, 5));
        assert_eq!(last, 5);
        // seq=0（未带序号/旧调用方）恒放行且不推进
        assert!(accept_move_seq(&mut last, 0));
        assert_eq!(last, 5);
    }

    // ---------- P1：按需呈现（dirty）判据 ----------
    //
    // 这组测试锁死"性能修复"的核心不变量：**没有视觉变化就不许 Present**。
    // 它是纯函数（无 GPU/线程/时钟），所以能在 cargo test 里直接跑——上一次
    // "无变化也推帧"回归（dwm 静止恒 27%）正是缺这条护栏。

    /// 空闲/静止（无脏、无自驱）→ Idle：零渲染、零 Present。
    #[test]
    fn frame_idle_never_presents() {
        let idle = FrameInput {
            overlay_visible: true,
            dirty: false,
            self_driven: false,
        };
        assert_eq!(decide_frame(idle), FrameAction::Idle);
        // 命令到达但无视觉变化（重复下发/旧代际/同态去重）与普通空闲同解：
        // 不允许"命令到了就推一帧"的隐式路径。
        assert_eq!(decide_frame(idle), FrameAction::Idle);
    }

    /// 有脏 → Present（命令帧即时呈现，不加人为延迟）。
    #[test]
    fn frame_dirty_presents() {
        assert_eq!(
            decide_frame(FrameInput {
                overlay_visible: true,
                dirty: true,
                self_driven: false,
            }),
            FrameAction::Present
        );
        // 自驱 + 脏（动画按拍推进/手势洞变化）同样要 Present。
        assert_eq!(
            decide_frame(FrameInput {
                overlay_visible: true,
                dirty: true,
                self_driven: true,
            }),
            FrameAction::Present
        );
    }

    /// 自驱但本拍无脏 → WaitTick：按拍轮询（等垂直同步），但**不推帧**。
    #[test]
    fn frame_self_driven_without_dirty_waits() {
        assert_eq!(
            decide_frame(FrameInput {
                overlay_visible: true,
                dirty: false,
                self_driven: true,
            }),
            FrameAction::WaitTick
        );
    }

    /// 覆盖层不可见 → 无论脏/自驱一律 Idle（Present 到不可见窗口只会让 DWM
    /// 白白合成整屏 surface）。
    #[test]
    fn frame_hidden_overlay_never_presents() {
        for (dirty, self_driven) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(
                decide_frame(FrameInput {
                    overlay_visible: false,
                    dirty,
                    self_driven,
                }),
                FrameAction::Idle,
                "覆盖层隐藏时不得 Present（dirty={dirty} self_driven={self_driven}）"
            );
        }
    }

    /// 动画生命周期：进行中按拍 Present → 收口那拍仍 Present 一次 → 随后无脏
    /// 且无自驱 → Idle（停逐拍，回到静止零 Present）。
    #[test]
    fn frame_animation_lifecycle_returns_to_idle() {
        let tick = FrameInput {
            overlay_visible: true,
            dirty: true,
            self_driven: true,
        };
        assert_eq!(decide_frame(tick), FrameAction::Present);
        // 同一拍内"取样了但进度未变"（e 相同）→ 不推帧
        assert_eq!(
            decide_frame(FrameInput {
                dirty: false,
                ..tick
            }),
            FrameAction::WaitTick
        );
        // 收口：最后一拍置脏推一帧
        assert_eq!(decide_frame(tick), FrameAction::Present);
        // 动画已清（place_anim=None）→ 无脏、不再自驱 → Idle（停逐拍）
        assert_eq!(
            decide_frame(FrameInput {
                overlay_visible: true,
                dirty: false,
                self_driven: false,
            }),
            FrameAction::Idle
        );
    }

    // ---------- D43：hover chrome 过渡时间线（纯函数）----------

    fn d43_pose(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        scale: f32,
        title: Option<&str>,
    ) -> HoverPose {
        HoverPose {
            x0,
            y0,
            x1,
            y1,
            radius,
            border_alpha: 1.0,
            scale,
            title: title.map(|t| TitleRef {
                key: (t.to_string(), (scale * 1000.0) as u32, (x1 - x0) as i32),
                monitor: Rect { x: -2000, y: -2000, width: 6000, height: 4000 },
                scale: scale as f64,
                above: true,
            }),
            title_alpha: 1.0,
        }
    }

    #[test]
    fn hover_pose_switch_endpoints_ease_and_title_crossfade() {
        let from = d43_pose(100.0, 100.0, 500.0, 400.0, 16.0, 2.0, Some("旧窗"));
        let to = d43_pose(700.0, 300.0, 1200.0, 800.0, 8.0, 1.0, Some("新窗"));
        // D44：进入/切换时长 = 统一令牌 slow（220ms，与 CHROME_WAKE 同源），
        // 离开 = exit（120ms）；不再自写 160/140/120 与 ease-out cubic。
        // D46：切换几何改用统一 standard（CA 默认）——位置变化语义，尾段短；
        // 进入/边框可见度/标题仍按 enter/exit 语义。
        assert_eq!(HOVER_SWITCH_MS, crate::motion::DURATION_SLOW_MS);
        assert_eq!(HOVER_ENTER_MS, crate::motion::DURATION_SLOW_MS);
        assert_eq!(HOVER_LEAVE_MS, crate::motion::DURATION_EXIT_MS);
        assert_eq!(HOVER_SWITCH_MS, 220);
        // 起点/终点：t=0 等于起姿态，t≥1 等于终姿态（终态稳定，无过冲）。
        let p0 = hover_pose_at(HoverAnimKind::Switch, 0.0, &from, Some(&to));
        assert_eq!(p0.x0, from.x0);
        assert_eq!(p0.radius, from.radius);
        assert_eq!(p0.title.as_ref().unwrap().key.0, "旧窗");
        assert_eq!(p0.title_alpha, 1.0);
        let p1 = hover_pose_at(HoverAnimKind::Switch, 1.0, &from, Some(&to));
        assert_eq!(p1, to);
        assert_eq!(hover_pose_at(HoverAnimKind::Switch, 2.0, &from, Some(&to)), to);
        // D46：切换几何 = 统一 standard（CA 默认）曲线求值；尾段进度明显大于 enter(Ease Out)，
        // 不会再"先冲后蹭"（t=0.75 时 standard≈0.955 vs enter≈0.914）。
        let e_std_25 = cubic_bezier_ease(crate::motion::EASE_STANDARD, 0.25);
        let q = hover_pose_at(HoverAnimKind::Switch, 0.25, &from, Some(&to));
        assert!((q.x0 - (100.0 + (700.0 - 100.0) * e_std_25)).abs() < 1e-3);
        assert!((q.radius - (16.0 + (8.0 - 16.0) * e_std_25)).abs() < 1e-4);
        // 切换边框 alpha 仍按 enter 语义（两端均为 1 → 恒 1）。
        assert!((q.border_alpha - 1.0).abs() < 1e-5);
        let e_std_75 = cubic_bezier_ease(crate::motion::EASE_STANDARD, 0.75);
        let e_enter_75 = cubic_bezier_ease(crate::motion::EASE_ENTER, 0.75);
        assert!(
            e_std_75 > e_enter_75,
            "standard 尾段应短于 enter：std={e_std_75} enter={e_enter_75}"
        );
        let q75 = hover_pose_at(HoverAnimKind::Switch, 0.75, &from, Some(&to));
        assert!((q75.x0 - (100.0 + (700.0 - 100.0) * e_std_75)).abs() < 1e-3);
        // 单调推进：左边界逐步趋向目标框，不回头。
        let mut prev = from.x0;
        for i in 1..=10 {
            let p = hover_pose_at(HoverAnimKind::Switch, i as f32 / 10.0, &from, Some(&to));
            assert!(p.x0 >= prev, "t={i}/10 左边界回退");
            prev = p.x0;
        }
        // 标题：不同键 → 前半程旧标题按退场曲线 EASE_EXIT 淡出、t=0.5 两者均为 0；
        // 后半程新标题按入场曲线 EASE_ENTER 淡入，末帧 1。
        let e_exit_50 = cubic_bezier_ease(crate::motion::EASE_EXIT, 0.5);
        let e_enter_50 = cubic_bezier_ease(crate::motion::EASE_ENTER, 0.5);
        let qa = hover_pose_at(HoverAnimKind::Switch, 0.25, &from, Some(&to));
        assert_eq!(qa.title.as_ref().unwrap().key.0, "旧窗");
        assert!((qa.title_alpha - (1.0 - e_exit_50)).abs() < 1e-5);
        let mid = hover_pose_at(HoverAnimKind::Switch, 0.5, &from, Some(&to));
        assert_eq!(mid.title_alpha, 0.0);
        let qb = hover_pose_at(HoverAnimKind::Switch, 0.75, &from, Some(&to));
        assert_eq!(qb.title.as_ref().unwrap().key.0, "新窗");
        assert!((qb.title_alpha - e_enter_50).abs() < 1e-5);
        // 同样的 T 姿态，Enter 仍走统一入场曲线（alpha 语义保持）。
        let target = d43_pose(700.0, 300.0, 1200.0, 800.0, 8.0, 1.0, Some("新窗"));
        let enter_from = HoverPose { border_alpha: 0.0, title_alpha: 0.0, ..target.clone() };
        let en = hover_pose_at(HoverAnimKind::Enter, 0.25, &enter_from, Some(&target));
        let e_enter_25 = cubic_bezier_ease(crate::motion::EASE_ENTER, 0.25);
        assert!((en.border_alpha - e_enter_25).abs() < 1e-5);
    }

    #[test]
    fn hover_pose_leave_fades_out_in_place() {
        let from = d43_pose(100.0, 100.0, 500.0, 400.0, 12.0, 1.0, Some("窗"));
        assert_eq!(HOVER_LEAVE_MS, crate::motion::DURATION_EXIT_MS);
        assert_eq!(HOVER_LEAVE_MS, 120);
        let p0 = hover_pose_at(HoverAnimKind::Leave, 0.0, &from, None);
        assert_eq!(p0.border_alpha, 1.0);
        assert_eq!((p0.x0, p0.y0, p0.x1, p0.y1, p0.radius), (100.0, 100.0, 500.0, 400.0, 12.0));
        let mid = hover_pose_at(HoverAnimKind::Leave, 0.5, &from, None);
        assert_eq!((mid.x0, mid.radius), (100.0, 12.0), "离开淡出不移动/不缩放");
        let e_exit_50 = cubic_bezier_ease(crate::motion::EASE_EXIT, 0.5);
        assert!((mid.border_alpha - (1.0 - e_exit_50)).abs() < 1e-5);
        let end = hover_pose_at(HoverAnimKind::Leave, 1.0, &from, None);
        assert_eq!(end.border_alpha, 0.0);
        assert_eq!(end.title_alpha, 0.0);
        // 超时钳制在终态（alpha 恒 0，不回弹）。
        assert_eq!(hover_pose_at(HoverAnimKind::Leave, 1.5, &from, None).border_alpha, 0.0);
    }

    #[test]
    fn hover_pose_enter_same_title_fades_in_and_durations() {
        let target = d43_pose(100.0, 100.0, 500.0, 400.0, 16.0, 2.0, Some("窗"));
        let from = HoverPose {
            border_alpha: 0.0,
            title_alpha: 0.0,
            ..target.clone()
        };
        assert_eq!(HOVER_ENTER_MS, crate::motion::DURATION_SLOW_MS);
        // 离开淡出（HOVER_LEAVE_MS=120）短于进入/切换（220ms）。
        // 同标题键：alpha 直接随统一入场曲线 EASE_ENTER 插值（整段淡入，不经过 0.5 交叉点）。
        let mid = hover_pose_at(HoverAnimKind::Enter, 0.5, &from, Some(&target));
        let e_enter_50 = cubic_bezier_ease(crate::motion::EASE_ENTER, 0.5);
        assert!((mid.border_alpha - e_enter_50).abs() < 1e-5);
        assert!((mid.title_alpha - e_enter_50).abs() < 1e-5);
        assert_eq!(mid.title.as_ref().unwrap().key.0, "窗");
        assert_eq!(hover_pose_at(HoverAnimKind::Enter, 1.0, &from, Some(&target)), target);
    }

    /// D47：亮度过渡权重与同一 hover 动画时间线/曲线同源（不新增曲线）：
    /// Switch = standard、Enter = enter、Leave = exit；w0 续起；t=1 恒为 1。
    #[test]
    fn hover_dim_weight_follows_unified_curves_and_w0() {
        use crate::motion::{EASE_ENTER, EASE_EXIT, EASE_STANDARD};
        for (kind, curve) in [
            (HoverAnimKind::Switch, EASE_STANDARD),
            (HoverAnimKind::Enter, EASE_ENTER),
            (HoverAnimKind::Leave, EASE_EXIT),
        ] {
            for t in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                let want = cubic_bezier_ease(curve, t);
                let got = hover_dim_weight(kind, t, 0.0);
                assert!(
                    (got - want).abs() < 1e-5,
                    "kind={kind:?} t={t}: 亮度权重 {got} != 曲线 {want}"
                );
            }
            // 中断续起：w0 为起点权重，t=1 到 1，全程单调不回退。
            let w0 = 0.3f32;
            assert!((hover_dim_weight(kind, 0.0, w0) - w0).abs() < 1e-6);
            assert!((hover_dim_weight(kind, 1.0, w0) - 1.0).abs() < 1e-6);
            let mut prev = w0;
            for i in 1..=10 {
                let w = hover_dim_weight(kind, i as f32 / 10.0, w0);
                assert!(w >= prev - 1e-6, "kind={kind:?} 权重回退");
                prev = w;
            }
            // 超时钳制在 1，不回弹。
            assert_eq!(hover_dim_weight(kind, 2.0, w0), 1.0);
        }
    }

    /// D47：亮度过渡每拍重写区域 = 新旧遮罩有效区并集（None 语义）。
    #[test]
    fn union_rect_covers_both_mask_rects() {
        let r = |x, y, w, h| Rect { x, y, width: w, height: h };
        assert_eq!(union_rect(None, None), None);
        assert_eq!(union_rect(Some(r(10, 20, 30, 40)), None), Some(r(10, 20, 30, 40)));
        assert_eq!(union_rect(None, Some(r(15, 25, 5, 5))), Some(r(15, 25, 5, 5)));
        let u = union_rect(Some(r(10, 20, 30, 40)), Some(r(60, 5, 20, 10))).unwrap();
        assert_eq!((u.x, u.y, u.x + u.width, u.y + u.height), (10, 5, 80, 60));
        // 并集必须完整包含两矩形（逐点）。
        for a in [r(10, 20, 30, 40), r(60, 5, 20, 10)] {
            assert!(a.x >= u.x && a.y >= u.y);
            assert!(a.x + a.width <= u.x + u.width && a.y + a.height <= u.y + u.height);
        }
    }

    // ---------- D3：切换 HDR/SDR 预览不闪旧帧（域+内容原子提交） ----------
    //
    // 锁死的不变量：SetSdrPreview 到达时**不得**改变生效域（否则用旧 result_sdr
    // 先呈现一帧「新域+旧画面」= 闪一下上一次热键唤醒时的画面）；生效域只能在
    // 本次重映射内容（Cmd::ResultSdr）到达时与内容一起提交；重复下发不丢待提交项；
    // 切回原域取消待提交；无待提交时内容到达不改域。
    #[test]
    fn sdr_preview_switch_waits_for_remapped_content() {
        // HDR 预览（生效域 false）用户切 SDR：仅登记待提交域，生效域不变。
        let current = false;
        let mut pending = sdr_preview_pending(current, true);
        assert_eq!(pending, Some(true));
        assert!(!current, "SetSdrPreview 不得单独改生效域（否则会先呈现旧内容）");

        // 前端双 sync / 重复下发同一目标（同值）——待提交项保持，不重置丢失。
        assert_eq!(
            sdr_preview_pending(current, true),
            Some(true),
            "重复下发同一目标必须保留待提交域"
        );
        // 期间仍用旧域渲染（pending 不改 current）——旧域+旧内容，画面一致。
        let (cur_before_commit, changed_before) = sdr_preview_resolve(current, None);
        assert!(!cur_before_commit && !changed_before);

        // Cmd::ResultSdr 到达：域与内容一次性提交。
        let (new_current, changed) = sdr_preview_resolve(current, pending.take());
        assert!(changed, "ResultSdr 到达须提交待切换域");
        assert!(new_current);
        pending = None;
        assert_eq!(pending, None);

        // 之后的内容更新（同域）：无待提交 → 不改域、不重复切换。
        let (again, changed_again) = sdr_preview_resolve(new_current, pending);
        assert!(again && !changed_again);

        // 切回 HDR：生效域 true，登记待提交 false；再切回 SDR（=当前生效域）
        // 取消待提交——不会产生一次多余的域切换。
        let back = sdr_preview_pending(true, false);
        assert_eq!(back, Some(false));
        assert_eq!(sdr_preview_pending(true, true), None, "切回当前生效域应取消待提交");
        // 用 pending 提交 false → 回到 HDR
        let (cur2, changed2) = sdr_preview_resolve(true, back);
        assert!(!cur2 && changed2);

        // 超时兜底走同一个 resolve（以当前内容提交），语义与 ResultSdr 一致。
        let (cur3, changed3) = sdr_preview_resolve(false, Some(true));
        assert!(cur3 && changed3);
        // 无待提交域（静止/重复同值）→ 零变化（P1 不置脏、不 Present）。
        assert_eq!(sdr_preview_resolve(false, None), (false, false));
        assert_eq!(sdr_preview_resolve(true, None), (true, false));
    }

    // ---------- S2 / D12：GPU smoke（需 GPU；#[ignore]，verify-all 的 gpu-smoke 步会跑） ----------

    /// D12：PSMain 绿框 alpha 预乘 over 修复验证（真实 `PS_SRC` 渲染 + 读回）。
    ///
    /// 场景：64×64 FP16 RT；背景 1×1 (0.2,0.2,0.2,a=1)；result 内容为 1×1 透明纹理
    /// （不改变背景）；ResultRect=[16,16,48,48]；绿框 Border=[enable=1, shape=0(rect),
    /// 线宽=2px, alpha=0.6（本测试固定参数，验证 over 公式本身）]；
    /// Param.w=1（预乘输出）。
    /// 断言：
    /// - 环外 (4,4)：**alpha = 1.0**（修复前 `c.a*(1-ba)` 双计 → 2.0）；
    /// - 环上 (15,32)（d=0.5 → ring=1 → ba=0.6）：**alpha = 1.0**（背景不透明 over
    ///   后恒 1；修复前 1.4）；
    /// - 环外 RGB = 背景 0.2（绿框不污染）；
    /// - 环上 RGB = BORDER_COLOR_LINEAR*0.6 + bg*0.4。
    #[test]
    #[ignore]
    fn green_border_alpha_not_doubled_smoke() {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut d3dctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut d3dctx),
            )
            .expect("D3D11CreateDevice 失败（无 GPU？）");
            let device = device.unwrap();
            let ctx = d3dctx.unwrap();
            let mk_tex = |w: u32, h: u32, bind: u32| -> ID3D11Texture2D {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t: Option<ID3D11Texture2D> = None;
                device.CreateTexture2D(&desc, None, Some(&mut t)).expect("CreateTexture2D");
                t.unwrap()
            };
            let mk_srv = |t: &ID3D11Texture2D| -> ID3D11ShaderResourceView {
                let mut v: Option<ID3D11ShaderResourceView> = None;
                device.CreateShaderResourceView(t, None, Some(&mut v)).unwrap();
                v.unwrap()
            };
            let rt = mk_tex(64, 64, D3D11_BIND_RENDER_TARGET.0 as u32);
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            device.CreateRenderTargetView(&rt, None, Some(&mut rtv)).unwrap();
            let rtv = rtv.unwrap();

            // 背景 64×64 深灰不透明（PSMain 用 BgTex.Load 绝对像素坐标，必须覆盖读回点）
            let bg = mk_tex(64, 64, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let mut bg_data = Vec::with_capacity(64 * 64 * 4);
            for _ in 0..(64 * 64) {
                bg_data.extend_from_slice(&[
                    half::f16::from_f32(0.2),
                    half::f16::from_f32(0.2),
                    half::f16::from_f32(0.2),
                    half::f16::ONE,
                ]);
            }
            let bg_res: ID3D11Resource = bg.cast().unwrap();
            ctx.UpdateSubresource(&bg_res, 0, None, bg_data.as_ptr() as *const _, 64 * 8, 0);
            let bg_srv = mk_srv(&bg);
            // result / 映射纹理：1×1 全透明（result 分支不改变背景）
            let tr = mk_tex(1, 1, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let tr_px = [half::f16::ZERO; 4];
            let tr_res: ID3D11Resource = tr.cast().unwrap();
            ctx.UpdateSubresource(&tr_res, 0, None, tr_px.as_ptr() as *const _, 8, 0);
            let tr_srv = mk_srv(&tr);

            let vs_blob = compile_shader(VS_SRC, s!("VSMain"), s!("vs_5_0")).unwrap();
            let ps_blob = compile_shader(&ps_src(), s!("PSMain"), s!("ps_5_0")).unwrap();
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            let mut vs: Option<ID3D11VertexShader> = None;
            let mut ps: Option<ID3D11PixelShader> = None;
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs)).unwrap();
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps)).unwrap();

            let cb = Cb {
                hole: [0.0; 4],
                param: [0.0, 0.0, 0.0, 1.0],
                result_rect: [16.0, 16.0, 48.0, 48.0],
                mask_rect: [0.0; 4],
                full_wh: [64.0, 64.0, 64.0, 64.0],
                tex_wh: [1.0, 1.0, 1.0, 1.0],
                origin: [0.0; 4],
                sdr_rects: [[0.0; 4]; SDR_RECT_MAX],
                mask2_rect: [0.0; 4],
                blur_mix: [0.0; 4],
                border: [1.0, 0.0, 2.0, 0.6],
                anno: [0.0; 4],
                hint: [0.0; 4],
                sel_bbox: [0.0; 4],
                hint_cfg: [0.0; 4],
                hover_rect: [0.0; 4],
                hover_title: [0.0; 4],
                hover_style: [0.0; 4],
                hover_title_style: [0.0; 4],
            };
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Cb>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cbuf: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf)).unwrap();
            let cbuf = cbuf.unwrap();
            let cb_res: ID3D11Resource = cbuf.cast().unwrap();
            ctx.UpdateSubresource(
                &cb_res,
                0,
                None,
                &cb as *const Cb as *const _,
                std::mem::size_of::<Cb>() as u32,
                0,
            );

            let rs_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: true.into(),
                ScissorEnable: false.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut rs: Option<ID3D11RasterizerState> = None;
            device.CreateRasterizerState(&rs_desc, Some(&mut rs)).unwrap();
            let smp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut smp: Option<ID3D11SamplerState> = None;
            device.CreateSamplerState(&smp_desc, Some(&mut smp)).unwrap();

            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.RSSetState(Some(&rs.unwrap()));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: 64.0,
                Height: 64.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(Some(&vs.unwrap()), None);
            ctx.PSSetShader(Some(&ps.unwrap()), None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(cbuf)]));
            let srvs: [Option<ID3D11ShaderResourceView>; 7] = [
                Some(bg_srv),
                Some(tr_srv.clone()),
                None,
                Some(tr_srv.clone()),
                None,
                None,
                None,
            ];
            ctx.PSSetShaderResources(0, Some(&srvs));
            ctx.PSSetSamplers(0, Some(&[Some(smp.unwrap())]));
            ctx.Draw(3, 0);

            let stg_desc = D3D11_TEXTURE2D_DESC {
                Width: 1,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut stg: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&stg_desc, None, Some(&mut stg)).unwrap();
            let stg = stg.unwrap();
            let read = |x: u32, y: u32| -> [f32; 4] {
                let bx = D3D11_BOX {
                    left: x,
                    top: y,
                    front: 0,
                    right: x + 1,
                    bottom: y + 1,
                    back: 1,
                };
                ctx.CopySubresourceRegion(&stg, 0, 0, 0, 0, &rt, 0, Some(&bx));
                let res: ID3D11Resource = stg.cast().unwrap();
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
                let p = mapped.pData as *const u16;
                let v = [
                    half::f16::from_bits(*p).to_f32(),
                    half::f16::from_bits(*p.add(1)).to_f32(),
                    half::f16::from_bits(*p.add(2)).to_f32(),
                    half::f16::from_bits(*p.add(3)).to_f32(),
                ];
                ctx.Unmap(&res, 0);
                v
            };
            let out = read(4, 4);
            assert!(
                (out[3] - 1.0).abs() < 1e-3,
                "D12：环外 alpha 必须 = 1.0（修复前双计 = 2.0），实际 {out:?}"
            );
            assert!(
                (out[0] - 0.2).abs() < 2e-3 && (out[1] - 0.2).abs() < 2e-3 && (out[2] - 0.2).abs() < 2e-3,
                "D12：环外 RGB 应保持背景 0.2，实际 {out:?}"
            );
            let ring = read(15, 32);
            assert!(
                (ring[3] - 1.0).abs() < 1e-3,
                "D12：环上（ba=0.6，背景不透明）alpha 应为 1.0（修复前 1.4），实际 {ring:?}"
            );
            // D25/D27：边框颜色改为与选区共用的 #bfd2ac 线性值；本测试固定 alpha=0.6
            // 只为验证 over 公式，颜色仍取自生产常量（避免第二份字面量漂移）。
            let c = edge_hint::BORDER_COLOR_LINEAR;
            let (er, eg, eb) = (c[0] * 0.6 + 0.2 * 0.4, c[1] * 0.6 + 0.2 * 0.4, c[2] * 0.6 + 0.2 * 0.4);
            assert!(
                (ring[0] - er).abs() < 2e-3 && (ring[1] - eg).abs() < 2e-3 && (ring[2] - eb).abs() < 2e-3,
                "D12：环上 RGB 应为 GREEN*0.6+bg*0.4=({er},{eg},{eb})，实际 {ring:?}"
            );
        }
    }

    /// S2：遮罩纹理 + CSDim 真实着色器 GPU smoke（需 GPU，#[ignore]）。
    ///
    /// 16×16 源纹理 (1.0,0.5,0.25,1.0)；16×16 R16_FLOAT 遮罩先全 0，再用
    /// `UpdateSubresource(box)` 只写 (8,8)-(12,12) 为 1.0（与 ensure_mask/upload_mask
    /// 完全同一条上传路径）；CS_DIM_SRC 全屏 dispatch；读回 dim 纹理：
    /// - 遮罩内 (9,9)、(11,11)：= 源（×1.0，亮区）；
    /// - 遮罩外 SDR 区 (2,2)、(2,9)：= 源 × `dim_keep_linear(false, 80)`；
    /// - 遮罩外 HDR 区 (14,14)、(9,2)：= 源 × `dim_keep_linear(true, 240)`；
    /// - 边界带外不污染（box 外的旧内容不被采样：mask_rect 限定）。
    ///
    /// D16「两路径同系数」GPU 断言：把遮罩改成另一形状（4×4 块的四个角清零，
    /// 覆盖率不再是矩形）再 dispatch 一次——**洞外四个像素必须与第一次逐位相等**
    /// （系数只由屏域换算决定，与形状无关）；同时洞内仍 = 源。
    #[test]
    #[ignore]
    fn mask_texture_dim_shader_smoke() {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut d3dctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut d3dctx),
            )
            .expect("D3D11CreateDevice 失败（无 GPU？）");
            let device = device.unwrap();
            let ctx = d3dctx.unwrap();
            let mk_tex = |w: u32, h: u32, fmt: DXGI_FORMAT, bind: u32| -> ID3D11Texture2D {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: fmt,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t: Option<ID3D11Texture2D> = None;
                device.CreateTexture2D(&desc, None, Some(&mut t)).expect("CreateTexture2D");
                t.unwrap()
            };
            // 源：16×16 RGBA16F 常量 (1.0,0.5,0.25,1.0)
            let src = mk_tex(16, 16, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let mut src_data = Vec::with_capacity(16 * 16 * 4);
            for _ in 0..(16 * 16) {
                src_data.extend_from_slice(&[
                    half::f16::ONE,
                    half::f16::from_f32(0.5),
                    half::f16::from_f32(0.25),
                    half::f16::ONE,
                ]);
            }
            let res: ID3D11Resource = src.cast().unwrap();
            ctx.UpdateSubresource(&res, 0, None, src_data.as_ptr() as *const _, 16 * 8, 0);
            let mut src_srv: Option<ID3D11ShaderResourceView> = None;
            device.CreateShaderResourceView(&src, None, Some(&mut src_srv)).unwrap();
            let src_srv = src_srv.unwrap();

            // 遮罩：全 0 后按 box 只写 (8,8)-(12,12) = 1.0
            let mask = mk_tex(16, 16, DXGI_FORMAT_R16_FLOAT, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let zeros = [half::f16::ZERO; 16 * 16];
            let res: ID3D11Resource = mask.cast().unwrap();
            ctx.UpdateSubresource(&res, 0, None, zeros.as_ptr() as *const _, 16 * 2, 0);
            let ones = [half::f16::ONE; 4 * 4];
            let bx = D3D11_BOX { left: 8, top: 8, front: 0, right: 12, bottom: 12, back: 1 };
            ctx.UpdateSubresource(&res, 0, Some(&bx), ones.as_ptr() as *const _, 4 * 2, 0);
            let mut mask_srv: Option<ID3D11ShaderResourceView> = None;
            device.CreateShaderResourceView(&mask, None, Some(&mut mask_srv)).unwrap();
            let mask_srv = mask_srv.unwrap();
            // D47：S2 第二遮罩槽（from 遮罩）——全 0 起步，后面写 (4,4)-(8,8)=1。
            let mask2 = mk_tex(16, 16, DXGI_FORMAT_R16_FLOAT, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let res2: ID3D11Resource = mask2.cast().unwrap();
            ctx.UpdateSubresource(&res2, 0, None, zeros.as_ptr() as *const _, 16 * 2, 0);
            let mut mask2_srv: Option<ID3D11ShaderResourceView> = None;
            device.CreateShaderResourceView(&mask2, None, Some(&mut mask2_srv)).unwrap();
            let mask2_srv = mask2_srv.unwrap();

            // 目标：16×16 RGBA16F UAV
            let dim = mk_tex(
                16,
                16,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_UNORDERED_ACCESS).0 as u32,
            );
            let mut dim_uav: Option<ID3D11UnorderedAccessView> = None;
            device.CreateUnorderedAccessView(&dim, None, Some(&mut dim_uav)).unwrap();
            let dim_uav = dim_uav.unwrap();

            let cs_blob = compile_shader(CS_DIM_SRC, s!("CSDim"), s!("cs_5_0")).unwrap();
            let cs_bytes = std::slice::from_raw_parts(
                cs_blob.GetBufferPointer() as *const u8,
                cs_blob.GetBufferSize(),
            );
            let mut cs: Option<ID3D11ComputeShader> = None;
            device.CreateComputeShader(cs_bytes, None, Some(&mut cs)).unwrap();

            use crate::core::display::dim_keep_linear;
            let f_sdr = dim_keep_linear(false, crate::core::display::SDR_WHITE_BASE);
            let f_hdr = dim_keep_linear(true, 240.0);
            let cb = Cb {
                hole: [0.0; 4],
                param: [1.0, f_sdr, f_hdr, 1.0], // D47：Param.w = 目标遮罩权重（稳态 1）
                result_rect: [0.0; 4],
                mask_rect: [8.0, 8.0, 12.0, 12.0],
                full_wh: [16.0, 16.0, 0.0, 0.0],
                tex_wh: [0.0; 4],
                origin: [0.0; 4],
                // 左半屏（x<8）当作 SDR 屏区域：验证 D14 的按屏系数选择
                mask2_rect: [0.0; 4],
                sdr_rects: [
                    [0.0, 0.0, 8.0, 16.0],
                    [0.0; 4],
                    [0.0; 4],
                    [0.0; 4],
                ],
                blur_mix: [0.0; 4],
                border: [0.0; 4],
                anno: [0.0; 4],
                hint: [0.0; 4],
                sel_bbox: [0.0; 4],
                hint_cfg: [0.0; 4],
                hover_rect: [0.0; 4],
                hover_title: [0.0; 4],
                hover_style: [0.0; 4],
                hover_title_style: [0.0; 4],
            };
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Cb>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cbuf: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf)).unwrap();
            let cbuf = cbuf.unwrap();
            let cb_res: ID3D11Resource = cbuf.cast().unwrap();
            ctx.UpdateSubresource(
                &cb_res,
                0,
                None,
                &cb as *const Cb as *const _,
                std::mem::size_of::<Cb>() as u32,
                0,
            );

            ctx.CSSetShader(Some(&cs.unwrap()), None);
            ctx.CSSetConstantBuffers(0, Some(&[Some(cbuf)]));
            let srvs: [Option<ID3D11ShaderResourceView>; 3] =
                [Some(src_srv), Some(mask_srv), Some(mask2_srv)];
            ctx.CSSetShaderResources(0, Some(&srvs));
            let uavs = [Some(dim_uav.clone())];
            ctx.CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
            ctx.Dispatch(2, 2, 1);

            let stg_desc = D3D11_TEXTURE2D_DESC {
                Width: 16,
                Height: 16,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut stg: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&stg_desc, None, Some(&mut stg)).unwrap();
            let stg = stg.unwrap();
            ctx.CopyResource(&stg, &dim);
            let stg_res: ID3D11Resource = stg.cast().unwrap();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&stg_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let pitch = (mapped.RowPitch / 8) as usize; // 每行像素数
            let pix = |x: usize, y: usize| -> [f32; 4] {
                let base = (y * pitch + x) * 4;
                let p = (mapped.pData as *const u16).add(base);
                [
                    half::f16::from_bits(*p).to_f32(),
                    half::f16::from_bits(*p.add(1)).to_f32(),
                    half::f16::from_bits(*p.add(2)).to_f32(),
                    half::f16::from_bits(*p.add(3)).to_f32(),
                ]
            };
            let inside = pix(9, 9);
            assert!(
                (inside[0] - 1.0).abs() < 1e-3 && (inside[1] - 0.5).abs() < 1e-3,
                "遮罩内应 = 源（亮区 ×1.0），实际 {inside:?}"
            );
            let mut outside = Vec::new();
            for (x, y) in [(2usize, 2usize), (2, 9)] {
                let out = pix(x, y);
                assert!(
                    (out[0] - f_sdr).abs() < 1e-2 && (out[1] - 0.5 * f_sdr).abs() < 1e-2,
                    "遮罩外 SDR ({x},{y}) 应 = 源 × {f_sdr}，实际 {out:?}"
                );
                outside.push(((x, y), out));
            }
            for (x, y) in [(14usize, 14usize), (9, 2)] {
                let out = pix(x, y);
                assert!(
                    (out[0] - f_hdr).abs() < 1e-2 && (out[1] - 0.5 * f_hdr).abs() < 1e-2,
                    "遮罩外 HDR ({x},{y}) 应 = 源 × {f_hdr}，实际 {out:?}"
                );
                outside.push(((x, y), out));
            }
            ctx.Unmap(&stg_res, 0);

            // ---- D16「两路径同系数」：换形状（矩形 → 椭圆感，角点清零）再 dispatch ----
            // 遮罩几何只影响洞内/边界，**洞外系数与形状无关**：逐位相等即证同系数。
            let zeros4 = [half::f16::ZERO; 4];
            let zbox = D3D11_BOX { left: 8, top: 8, front: 0, right: 9, bottom: 9, back: 1 };
            ctx.UpdateSubresource(&res, 0, Some(&zbox), zeros4.as_ptr() as *const _, 2, 0);
            let zbox2 = D3D11_BOX { left: 11, top: 8, front: 0, right: 12, bottom: 9, back: 1 };
            ctx.UpdateSubresource(&res, 0, Some(&zbox2), zeros4.as_ptr() as *const _, 2, 0);
            let zbox3 = D3D11_BOX { left: 8, top: 11, front: 0, right: 9, bottom: 12, back: 1 };
            ctx.UpdateSubresource(&res, 0, Some(&zbox3), zeros4.as_ptr() as *const _, 2, 0);
            let zbox4 = D3D11_BOX { left: 11, top: 11, front: 0, right: 12, bottom: 12, back: 1 };
            ctx.UpdateSubresource(&res, 0, Some(&zbox4), zeros4.as_ptr() as *const _, 2, 0);
            ctx.Dispatch(2, 2, 1);
            ctx.CopyResource(&stg, &dim);
            ctx.Map(&stg_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let pix2 = |x: usize, y: usize| -> [f32; 4] {
                let base = (y * pitch + x) * 4;
                let p = (mapped.pData as *const u16).add(base);
                [
                    half::f16::from_bits(*p).to_f32(),
                    half::f16::from_bits(*p.add(1)).to_f32(),
                    half::f16::from_bits(*p.add(2)).to_f32(),
                    half::f16::from_bits(*p.add(3)).to_f32(),
                ]
            };
            for ((x, y), before) in &outside {
                let after = pix2(*x, *y);
                assert!(
                    after[0] == before[0] && after[1] == before[1] && after[3] == before[3],
                    "D16 两形状洞外同像素必须同系数：({x},{y}) {before:?} → {after:?}"
                );
            }
            // 新形状的洞内（9,9）仍 = 源（×1.0）：形状变化只改亮区几何
            let inside2 = pix2(9, 9);
            assert!(
                (inside2[0] - 1.0).abs() < 1e-3,
                "换形状后洞内仍 = 源，实际 {inside2:?}"
            );
            ctx.Unmap(&stg_res, 0);

            // ---- D47：S2 亮度过渡（双遮罩权重混合）GPU 断言 ----
            // 目标遮罩 mask=(8,8)-(12,12)，from 遮罩 mask2=(4,4)-(8,8)（左半 SDR 区）。
            // weight∈[0,1]：cov = cov(mask)*w + cov(mask2)*(1-w) → 亮度系数 lerp(outer,1,cov)。
            let full_box = D3D11_BOX { left: 8, top: 8, front: 0, right: 12, bottom: 12, back: 1 };
            ctx.UpdateSubresource(&res, 0, Some(&full_box), ones.as_ptr() as *const _, 4 * 2, 0);
            let bx2 = D3D11_BOX { left: 4, top: 4, front: 0, right: 8, bottom: 8, back: 1 };
            ctx.UpdateSubresource(&res2, 0, Some(&bx2), ones.as_ptr() as *const _, 4 * 2, 0);
            let mk_cb = |w: f32, m2: [f32; 4]| -> Cb {
                Cb {
                    hole: [0.0; 4],
                    param: [1.0, f_sdr, f_hdr, w],
                    result_rect: [0.0; 4],
                    mask_rect: [8.0, 8.0, 12.0, 12.0],
                    full_wh: [16.0, 16.0, 0.0, 0.0],
                    tex_wh: [0.0; 4],
                    origin: [0.0; 4],
                    sdr_rects: [[0.0, 0.0, 8.0, 16.0], [0.0; 4], [0.0; 4], [0.0; 4]],
                    mask2_rect: m2,
                    blur_mix: [0.0; 4],
                    border: [0.0; 4],
                    anno: [0.0; 4],
                    hint: [0.0; 4],
                    sel_bbox: [0.0; 4],
                    hint_cfg: [0.0; 4],
                    hover_rect: [0.0; 4],
                    hover_title: [0.0; 4],
                    hover_style: [0.0; 4],
                    hover_title_style: [0.0; 4],
                }
            };
            let read_px = |map: &D3D11_MAPPED_SUBRESOURCE, x: usize, y: usize| -> [f32; 4] {
                let base = (y * pitch + x) * 4;
                let p = (map.pData as *const u16).add(base);
                [
                    half::f16::from_bits(*p).to_f32(),
                    half::f16::from_bits(*p.add(1)).to_f32(),
                    half::f16::from_bits(*p.add(2)).to_f32(),
                    half::f16::from_bits(*p.add(3)).to_f32(),
                ]
            };
            let upload_cb = |cb_new: &Cb| {
                ctx.UpdateSubresource(
                    &cb_res,
                    0,
                    None,
                    cb_new as *const Cb as *const _,
                    std::mem::size_of::<Cb>() as u32,
                    0,
                );
            };
            // w=0.5：两处各贡献一半覆盖率（0.5 权重混合），外侧无贡献保持 outer。
            upload_cb(&mk_cb(0.5, [4.0, 4.0, 8.0, 8.0]));
            ctx.Dispatch(2, 2, 1);
            ctx.CopyResource(&stg, &dim);
            ctx.Map(&stg_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let half_mid = read_px(&mapped, 9, 9);
            let half_sdr = read_px(&mapped, 6, 6);
            let half_out_hdr = read_px(&mapped, 14, 14);
            let half_out_sdr = read_px(&mapped, 2, 2);
            ctx.Unmap(&stg_res, 0);
            let f_hdr_half = 0.5 * (1.0 + f_hdr);
            let f_sdr_half = 0.5 * (1.0 + f_sdr);
            assert!(
                (half_mid[0] - f_hdr_half).abs() < 1e-2,
                "D47 w=0.5 目标遮罩内应 = lerp(f_hdr,1,0.5)，实际 {half_mid:?}"
            );
            assert!(
                (half_sdr[0] - f_sdr_half).abs() < 1e-2,
                "D47 w=0.5 from 遮罩内应 = lerp(f_sdr,1,0.5)，实际 {half_sdr:?}"
            );
            assert!(
                (half_out_hdr[0] - f_hdr).abs() < 1e-2 && (half_out_sdr[0] - f_sdr).abs() < 1e-2,
                "D47 过渡区外应保持 outer：hdr={half_out_hdr:?} sdr={half_out_sdr:?}"
            );
            // w=1（终态）：只采目标遮罩——与旧单遮罩公式一致（from 被忽略）。
            upload_cb(&mk_cb(1.0, [4.0, 4.0, 8.0, 8.0]));
            ctx.Dispatch(2, 2, 1);
            ctx.CopyResource(&stg, &dim);
            ctx.Map(&stg_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let one_mid = read_px(&mapped, 9, 9);
            let one_sdr = read_px(&mapped, 6, 6);
            ctx.Unmap(&stg_res, 0);
            assert!(
                (one_mid[0] - 1.0).abs() < 1e-3 && (one_sdr[0] - f_sdr).abs() < 1e-2,
                "D47 w=1 终态应只采目标遮罩：目标内={one_mid:?} from 内={one_sdr:?}"
            );
            // w=0（离开起点，目标无遮罩）：只采 from 遮罩 → from 内亮、目标内压暗。
            upload_cb(&mk_cb(0.0, [4.0, 4.0, 8.0, 8.0]));
            ctx.Dispatch(2, 2, 1);
            ctx.CopyResource(&stg, &dim);
            ctx.Map(&stg_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let zero_mid = read_px(&mapped, 9, 9);
            let zero_sdr = read_px(&mapped, 6, 6);
            ctx.Unmap(&stg_res, 0);
            assert!(
                (zero_mid[0] - f_hdr).abs() < 1e-2 && (zero_sdr[0] - 1.0).abs() < 1e-3,
                "D47 w=0 应只采 from 遮罩：目标内={zero_mid:?} from 内={zero_sdr:?}"
            );
        }
    }

    /// S1：选区装饰框三形状 GPU 读回——PSMain 模式 2（选区边框）对矩形/椭圆/自由
    /// 同一绘制路径。D25：线宽 3px（边界外 0.5/1.5/2.5px 为主色、3.5px 为背景），
    /// 颜色 = edge_hint::BORDER_COLOR_LINEAR；悬停 4px（3.5px 提亮）、自由形不悬停。
    /// D22：自由形 bbox 内、形状外的远点必须为背景（旧 ±2 SD 哨兵会整片点亮成放射线）。
    #[test]
    #[ignore]
    fn selection_border_three_shapes_smoke() {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut d3dctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut d3dctx),
            )
            .expect("D3D11CreateDevice 失败（无 GPU？）");
            let device = device.unwrap();
            let ctx = d3dctx.unwrap();
            let mk_tex = |w: u32, h: u32, bind: u32| -> ID3D11Texture2D {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t: Option<ID3D11Texture2D> = None;
                device.CreateTexture2D(&desc, None, Some(&mut t)).unwrap();
                t.unwrap()
            };
            let mk_srv = |t: &ID3D11Texture2D| -> ID3D11ShaderResourceView {
                let mut v: Option<ID3D11ShaderResourceView> = None;
                device.CreateShaderResourceView(t, None, Some(&mut v)).unwrap();
                v.unwrap()
            };
            let rt = mk_tex(64, 64, D3D11_BIND_RENDER_TARGET.0 as u32);
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            device.CreateRenderTargetView(&rt, None, Some(&mut rtv)).unwrap();
            let rtv = rtv.unwrap();
            let bg = mk_tex(64, 64, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let mut bg_data = Vec::with_capacity(64 * 64 * 4);
            for _ in 0..(64 * 64) {
                bg_data.extend_from_slice(&[
                    half::f16::from_f32(0.2),
                    half::f16::from_f32(0.2),
                    half::f16::from_f32(0.2),
                    half::f16::ONE,
                ]);
            }
            let bg_res: ID3D11Resource = bg.cast().unwrap();
            ctx.UpdateSubresource(&bg_res, 0, None, bg_data.as_ptr() as *const _, 64 * 8, 0);
            let bg_srv = mk_srv(&bg);
            let dummy = mk_tex(1, 1, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let zero = [half::f16::ZERO; 4];
            let dummy_res: ID3D11Resource = dummy.cast().unwrap();
            ctx.UpdateSubresource(&dummy_res, 0, None, zero.as_ptr() as *const _, 8, 0);
            let dummy_srv = mk_srv(&dummy);

            let vs_blob = compile_shader(VS_SRC, s!("VSMain"), s!("vs_5_0")).unwrap();
            let ps_blob = compile_shader(&ps_src(), s!("PSMain"), s!("ps_5_0")).unwrap();
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            let mut vs: Option<ID3D11VertexShader> = None;
            let mut ps: Option<ID3D11PixelShader> = None;
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs)).unwrap();
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps)).unwrap();
            let cb = Cb {
                hole: [0.0; 4],
                param: [0.0, 0.0, 0.0, 1.0],
                result_rect: [0.0; 4],
                mask_rect: [14.0, 14.0, 50.0, 50.0],
                full_wh: [64.0, 64.0, 64.0, 64.0],
                tex_wh: [1.0, 1.0, 1.0, 1.0],
                origin: [0.0; 4],
                sdr_rects: [[0.0; 4]; SDR_RECT_MAX],
                mask2_rect: [0.0; 4],
                blur_mix: [0.0; 4],
                // mode 2 = 选区边框；线宽/alpha 取生产常量（D25：3px / alpha 1）
                border: [
                    2.0,
                    0.0,
                    edge_hint::BORDER_WIDTH_PX,
                    edge_hint::BORDER_ALPHA,
                ],
                anno: [0.0; 4],
                // S3：本冒烟先以 hint=0 验证三形状边框几何（实线）；矩形分支在下方
                // 单独切到静态虚线/悬停参数验证 S3 提示。
                hint: [0.0; 4],
                sel_bbox: [16.0, 16.0, 48.0, 48.0],
                hint_cfg: [edge_hint::HIT_BAND_PX, 0.0, 0.0, 0.0],
                hover_rect: [0.0; 4],
                hover_title: [0.0; 4],
                hover_style: [0.0; 4],
                hover_title_style: [0.0; 4],
            };
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Cb>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cbuf: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf)).unwrap();
            let cbuf = cbuf.unwrap();
            let cb_res: ID3D11Resource = cbuf.cast().unwrap();
            ctx.UpdateSubresource(
                &cb_res,
                0,
                None,
                &cb as *const Cb as *const _,
                std::mem::size_of::<Cb>() as u32,
                0,
            );
            let rs_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: true.into(),
                ScissorEnable: false.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut rs: Option<ID3D11RasterizerState> = None;
            device.CreateRasterizerState(&rs_desc, Some(&mut rs)).unwrap();
            let smp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut smp: Option<ID3D11SamplerState> = None;
            device.CreateSamplerState(&smp_desc, Some(&mut smp)).unwrap();
            let stg_desc = D3D11_TEXTURE2D_DESC {
                Width: 1,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut stg: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&stg_desc, None, Some(&mut stg)).unwrap();
            let stg = stg.unwrap();
            let read = |x: u32, y: u32| -> [f32; 4] {
                let bx = D3D11_BOX {
                    left: x,
                    top: y,
                    front: 0,
                    right: x + 1,
                    bottom: y + 1,
                    back: 1,
                };
                ctx.CopySubresourceRegion(&stg, 0, 0, 0, 0, &rt, 0, Some(&bx));
                let res: ID3D11Resource = stg.cast().unwrap();
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
                let p = mapped.pData as *const u16;
                let v = [
                    half::f16::from_bits(*p).to_f32(),
                    half::f16::from_bits(*p.add(1)).to_f32(),
                    half::f16::from_bits(*p.add(2)).to_f32(),
                    half::f16::from_bits(*p.add(3)).to_f32(),
                ];
                ctx.Unmap(&res, 0);
                v
            };
            let bbox = Rect { x: 16, y: 16, width: 32, height: 32 };
            type ShapeCase = (u8, Vec<[f32; 2]>, (u32, u32), (u32, u32));
            let shapes: [ShapeCase; 3] = [
                (0, Vec::new(), (15, 32), (12, 32)), // rect：边界外 0.5px / 3.5px 外
                // ellipse：上边界外 0.5px / 斜上方远处（椭圆隐式 SDF 在正上方略
                // 小于真距，取 (20,12) 确保 d>3.5 严格在环外）
                (1, Vec::new(), (32, 15), (20, 12)),
                (
                    2,
                    // D22：V 形凹口多边形——bbox 与上面一致，但底中部凹进（形状外远点
                    // 用来验证旧 ±2 哨兵导致的"从中心放射的绿色直线"已消失）。
                    vec![
                        [16.0, 16.0],
                        [48.0, 16.0],
                        [48.0, 48.0],
                        [32.0, 32.0],
                        [16.0, 48.0],
                    ],
                    (15, 32),
                    (12, 32),
                ),
            ];
            let bc = edge_hint::BORDER_COLOR_LINEAR;
            // 与生产 MASK_PAD 同口径：bbox 16..48 外扩 4px → 12..52（D25 悬停 4px 需覆盖）
            let win = Rect { x: 12, y: 12, width: 40, height: 40 };
            for (shape, pts, on, off) in &shapes {
                let spec = crate::core::mask::MaskSpec::new(*shape, bbox, pts.clone());
                let (_, sd, arc) =
                    spec.rasterize_pair_arc(win, edge_hint::DASH_PERIOD_PX);
                let (sd_tex, sd_srv) = create_mask_tex(&device, 64, 64).unwrap();
                let res: ID3D11Resource = sd_tex.cast().unwrap();
                let box_ = D3D11_BOX {
                    left: win.x as u32,
                    top: win.y as u32,
                    front: 0,
                    right: (win.x + win.width) as u32,
                    bottom: (win.y + win.height) as u32,
                    back: 1,
                };
                ctx.UpdateSubresource(
                    &res,
                    0,
                    Some(&box_),
                    sd.as_ptr() as *const core::ffi::c_void,
                    (win.width as u32) * 2,
                    0,
                );
                // D26：弧长纹理（R32_FLOAT）与 SD 同窗口上传，绑定 t7。
                let (arc_tex, arc_srv) = create_mask_arc_tex(&device, 64, 64).unwrap();
                // D35：矩形不产出弧长表（shader 用轴坐标）→ 与生产同口径跳过上传。
                if !arc.is_empty() {
                    let arc_res: ID3D11Resource = arc_tex.cast().unwrap();
                    ctx.UpdateSubresource(
                        &arc_res,
                        0,
                        Some(&box_),
                        arc.as_ptr() as *const core::ffi::c_void,
                        (win.width as u32) * 4,
                        0,
                    );
                }
                let mut c2 = cb;
                // 与生产 border_cb 同口径：y=shape（悬停/虚线分支按形状选择；旧测试漏设，
                // 导致自由形也走进矩形悬停分支、被 D21 的 3px 悬停带放大暴露）。
                c2.border[1] = *shape as f32;
                c2.mask_rect = [
                    win.x as f32,
                    win.y as f32,
                    (win.x + win.width) as f32,
                    (win.y + win.height) as f32,
                ];
                ctx.UpdateSubresource(
                    &cb_res,
                    0,
                    None,
                    &c2 as *const Cb as *const _,
                    std::mem::size_of::<Cb>() as u32,
                    0,
                );
                ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                ctx.OMSetBlendState(None, None, u32::MAX);
                ctx.RSSetState(Some(&rs.clone().unwrap()));
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: 64.0,
                    Height: 64.0,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]));
                ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                ctx.IASetInputLayout(None);
                ctx.VSSetShader(Some(&vs.clone().unwrap()), None);
                ctx.PSSetShader(Some(&ps.clone().unwrap()), None);
                ctx.PSSetConstantBuffers(0, Some(&[Some(cbuf.clone())]));
                let srvs: [Option<ID3D11ShaderResourceView>; 8] = [
                    Some(bg_srv.clone()),
                    Some(dummy_srv.clone()),
                    Some(sd_srv),
                    Some(dummy_srv.clone()),
                    None,
                    None,
                    None,
                    Some(arc_srv),
                ];
                ctx.PSSetShaderResources(0, Some(&srvs));
                ctx.PSSetSamplers(0, Some(&[Some(smp.clone().unwrap())]));
                ctx.Draw(3, 0);
                let on_px = read(on.0, on.1);
                for c in 0..3 {
                    assert!(
                        (on_px[c] - bc[c]).abs() < 1e-2,
                        "shape={shape} 边界外 0.5px 应为边框主色 {:?}，实际 {on_px:?}",
                        bc
                    );
                }
                assert!(
                    (on_px[3] - edge_hint::BORDER_ALPHA).abs() < 1e-3,
                    "shape={shape} 边框 alpha 应={}，实际 {}",
                    edge_hint::BORDER_ALPHA,
                    on_px[3]
                );
                // D25：基础线宽 3px——边界外 2.5px（d=2.5 < hw=3）仍应为边框色
                let wide = if *shape == 1 { (32u32, 13u32) } else { (13u32, 32u32) };
                let wide_px = read(wide.0, wide.1);
                for c in 0..3 {
                    assert!(
                        (wide_px[c] - bc[c]).abs() < 1e-2,
                        "shape={shape} 边界外 2.5px 应为 3px 边框色 {:?}，实际 {wide_px:?}",
                        bc
                    );
                }
                let off_px = read(off.0, off.1);
                for c in 0..3 {
                    assert!(
                        (off_px[c] - 0.2).abs() < 1e-2,
                        "shape={shape} 3.5px 外应保持背景 0.2，实际 {off_px:?}"
                    );
                }
                if *shape == 0 {
                    // D27：边框 SDR 白锚定（HintCfg.y = 3，对应 240nit/80）——
                    // 输出应为 base*3（与 WebView SDR UI 同亮度基准）。
                    let mut c_anchor = c2;
                    c_anchor.hint_cfg[1] = 3.0;
                    ctx.UpdateSubresource(
                        &cb_res,
                        0,
                        None,
                        &c_anchor as *const Cb as *const _,
                        std::mem::size_of::<Cb>() as u32,
                        0,
                    );
                    ctx.Draw(3, 0);
                    let anchor_px = read(15, 32);
                    for c in 0..3 {
                        let want = bc[c] * 3.0;
                        assert!(
                            (anchor_px[c] - want).abs() < 2e-2,
                            "D27 边框应 ×SDR 白锚定 3：want {want}，实际 {anchor_px:?}"
                        );
                    }
                    // S3/D21：静态虚线 6px 实 / 6px 空（周期 12）——左边沿（x=15）：
                    // y=16 实（coord 0.5）、y=20 实（4.5 < 6）、y=24 空（8.5 ≥ 6）、
                    // y=28 实（12.5 mod 12 = 0.5）。
                    let mut c_dash = c2;
                    c_dash.hint = [
                        0.0,
                        edge_hint::HOVER_WIDTH_PX,
                        edge_hint::DASH_ON_PX,
                        edge_hint::DASH_PERIOD_PX,
                    ];
                    ctx.UpdateSubresource(
                        &cb_res,
                        0,
                        None,
                        &c_dash as *const Cb as *const _,
                        std::mem::size_of::<Cb>() as u32,
                        0,
                    );
                    ctx.Draw(3, 0);
                    let dash_on_a = read(15, 16);
                    let dash_on_long = read(15, 20);
                    let dash_off = read(15, 24);
                    let dash_on_b = read(15, 28);
                    for c in 0..3 {
                        assert!(
                            (dash_on_a[c] - bc[c]).abs() < 1e-2,
                            "虚线实段应为边框色 {bc:?}，实际 {dash_on_a:?}"
                        );
                        assert!(
                            (dash_on_long[c] - bc[c]).abs() < 1e-2,
                            "D21 实段 6px：coord 4.5 应仍为实段（旧 4px 此处为空），实际 {dash_on_long:?}"
                        );
                        assert!(
                            (dash_on_b[c] - bc[c]).abs() < 1e-2,
                            "同一周期第二段实段应为边框色 {bc:?}，实际 {dash_on_b:?}"
                        );
                        assert!(
                            (dash_off[c] - 0.2).abs() < 1e-2,
                            "虚线空段应为背景 0.2，实际 {dash_off:?}"
                        );
                    }
                    // S3/D25：悬停高亮（Left 区）——3px→4px 加粗 + 提亮一档；未悬停的
                    // 右边保持基础 3px（不加粗、不提亮）。
                    let mut c_hover = c_dash;
                    c_hover.hint[0] = 1.0;
                    ctx.UpdateSubresource(
                        &cb_res,
                        0,
                        None,
                        &c_hover as *const Cb as *const _,
                        std::mem::size_of::<Cb>() as u32,
                        0,
                    );
                    ctx.Draw(3, 0);
                    let hover_core = read(15, 32);
                    let hover_wide = read(14, 32);
                    let hover_wide2 = read(13, 32);
                    let hover_wide3 = read(12, 32);
                    let untouched = read(50, 32);
                    let untouched_out = read(51, 32);
                    for c in 0..3 {
                        let bright = bc[c] * 1.25;
                        assert!(
                            (hover_core[c] - bright).abs() < 1e-2,
                            "悬停边核心应提亮为 {bright}，实际 {hover_core:?}"
                        );
                        assert!(
                            (hover_wide[c] - bright).abs() < 1e-2,
                            "悬停边应从 3px 加粗到 4px（d=1.5 为高亮色），实际 {hover_wide:?}"
                        );
                        assert!(
                            (hover_wide2[c] - bright).abs() < 1e-2,
                            "D25 悬停 4px：d=2.5 应为高亮色，实际 {hover_wide2:?}"
                        );
                        assert!(
                            (hover_wide3[c] - bright).abs() < 1e-2,
                            "D25 悬停 4px：d=3.5 应为高亮色（基础 3px 时此处是背景），实际 {hover_wide3:?}"
                        );
                    }
                    for c in 0..3 {
                        assert!(
                            (untouched[c] - bc[c]).abs() < 1e-2,
                            "未悬停的右边仍为基础 3px 边框色 {bc:?}（d=2.5），实际 {untouched:?}"
                        );
                        assert!(
                            (untouched_out[c] - 0.2).abs() < 1e-2,
                            "未悬停的右边不应被加粗（d=3.5 仍为背景 0.2），实际 {untouched_out:?}"
                        );
                    }
                    // 复位到未悬停态供后续形状使用（c2 是副本，不会污染外层 cb）。
                    ctx.UpdateSubresource(
                        &cb_res,
                        0,
                        None,
                        &c2 as *const Cb as *const _,
                        std::mem::size_of::<Cb>() as u32,
                        0,
                    );
                    ctx.Draw(3, 0);
                } else if *shape == 2 {
                    // S3（范围调整）：自由形不参与命中/悬停/光标，但选区框仍显示静态
                    // 虚线——沿顶边（y=15）采样应同时出现实段与空段；把 Hint.x 置为
                    // Left 也不得触发悬停加粗/提亮（shader 对 shape=2 的 hover=false）。
                    // D22：此时仍是 hint=0（实线）渲染。bbox 内、V 形凹口远点（d≈9.9px）
                    // 必须严格为背景——旧 ±2 距离哨兵会让整片"选区→外接框"区域按角度
                    // 点亮成从中心向外放射的绿色直线。
                    let radial = read(32, 46);
                    for c in 0..3 {
                        assert!(
                            (radial[c] - 0.2).abs() < 1e-2,
                            "D22 自由形 bbox 内形状外远点必须为背景（不得有放射线），实际 {radial:?}"
                        );
                    }
                    let mut c_dash = c2;
                    c_dash.hint = [
                        0.0,
                        edge_hint::HOVER_WIDTH_PX,
                        edge_hint::DASH_ON_PX,
                        edge_hint::DASH_PERIOD_PX,
                    ];
                    ctx.UpdateSubresource(
                        &cb_res,
                        0,
                        None,
                        &c_dash as *const Cb as *const _,
                        std::mem::size_of::<Cb>() as u32,
                        0,
                    );
                    ctx.Draw(3, 0);
                    let mut on = 0usize;
                    let mut off = 0usize;
                    let mut on_x = 17u32;
                    for x in 17..=47u32 {
                        let p = read(x, 15);
                        if (p[0] - bc[0]).abs() < 1e-2
                            && (p[1] - bc[1]).abs() < 1e-2
                            && (p[2] - bc[2]).abs() < 1e-2
                        {
                            on += 1;
                            on_x = x;
                        } else if (p[0] - 0.2).abs() < 1e-2
                            && (p[1] - 0.2).abs() < 1e-2
                            && (p[2] - 0.2).abs() < 1e-2
                        {
                            off += 1;
                        }
                    }
                    assert!(
                        on > 0 && off > 0,
                        "自由形选区框应为静态虚线（顶边同时有实段/空段）：实 {on} 空 {off}"
                    );
                    // D26：顶边相位来自多边形的真实弧长（pts[0]=(16,16) 起，像素列 x
                    // 顶边最近点弧长≈x-15.5），不是 bbox 角度近似。周期 12/实段 6：
                    // 应实：17-21、28-33、40-45；应空：22-27、34-39、46-47。
                    for (x, expect_on) in
                        [(17u32, true), (22, false), (28, true), (34, false), (40, true), (46, false)]
                    {
                        let p = read(x, 15);
                        if expect_on {
                            for c in 0..3 {
                                assert!(
                                    (p[c] - bc[c]).abs() < 1e-2,
                                    "D26 自由形顶边 x={x} 按真实弧长应为实段，实际 {p:?}"
                                );
                            }
                        } else {
                            for c in 0..3 {
                                assert!(
                                    (p[c] - 0.2).abs() < 1e-2,
                                    "D26 自由形顶边 x={x} 按真实弧长应为空段，实际 {p:?}"
                                );
                            }
                        }
                    }
                    let mut c_hover = c_dash;
                    c_hover.hint[0] = 1.0; // Left
                    ctx.UpdateSubresource(
                        &cb_res,
                        0,
                        None,
                        &c_hover as *const Cb as *const _,
                        std::mem::size_of::<Cb>() as u32,
                        0,
                    );
                    ctx.Draw(3, 0);
                    let not_hovered = read(on_x, 15);
                    for c in 0..3 {
                        assert!(
                            (not_hovered[c] - bc[c]).abs() < 1e-2,
                            "自由形不应悬停提亮为 {bc:?}，实际 {not_hovered:?}"
                        );
                    }
                    // D25：基础 3px 后自由形仍不得悬停加粗到 4px——取 d=3.5 的像素
                    // ((12,32)) 断言仍为背景（自由形 SD 精确带只到 2.5px，带外哨兵 +32）。
                    let wide = read(12, 32);
                    for c in 0..3 {
                        assert!(
                            (wide[c] - 0.2).abs() < 1e-2,
                            "自由形不应因悬停加粗（d=3.5 仍为背景 0.2），实际 {wide:?}"
                        );
                    }
                    // 复位，后续成品图边框测试用外层 cb。
                    ctx.UpdateSubresource(
                        &cb_res,
                        0,
                        None,
                        &c2 as *const Cb as *const _,
                        std::mem::size_of::<Cb>() as u32,
                        0,
                    );
                    ctx.Draw(3, 0);
                }
            }

            // 成品图自由形边框（mode 1 + shape 2）：距离纹理来自结果 alpha（此处
            // 32x32 全不透明矩形），放置到 [16,16,48,48]；D25：3px/alpha 1、颜色与
            // 选区框同一常量（edge_hint::BORDER_*）。
            let inside = vec![true; 32 * 32];
            let field = crate::core::mask::signed_distance_field(&inside, 32, 32);
            let sd2: Vec<half::f16> = field.into_iter().map(half::f16::from_f32).collect();
            let (sd_tex, sd_srv) = create_mask_tex(&device, 32, 32).unwrap();
            let res: ID3D11Resource = sd_tex.cast().unwrap();
            let box_ = D3D11_BOX { left: 0, top: 0, front: 0, right: 32, bottom: 32, back: 1 };
            ctx.UpdateSubresource(
                &res,
                0,
                Some(&box_),
                sd2.as_ptr() as *const core::ffi::c_void,
                32 * 2,
                0,
            );
            let mut c3 = cb;
            c3.result_rect = [16.0, 16.0, 48.0, 48.0];
            c3.tex_wh = [32.0, 32.0, 1.0, 1.0];
            c3.border = [
                1.0,
                2.0,
                edge_hint::BORDER_WIDTH_PX,
                edge_hint::BORDER_ALPHA,
            ]; // mode 1 = 成品图边框，shape 2 = free
            c3.mask_rect = [0.0; 4];
            ctx.UpdateSubresource(
                &cb_res,
                0,
                None,
                &c3 as *const Cb as *const _,
                std::mem::size_of::<Cb>() as u32,
                0,
            );
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.RSSetState(Some(&rs.clone().unwrap()));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: 64.0,
                Height: 64.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(Some(&vs.clone().unwrap()), None);
            ctx.PSSetShader(Some(&ps.clone().unwrap()), None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(cbuf.clone())]));
            let srvs2: [Option<ID3D11ShaderResourceView>; 7] = [
                Some(bg_srv.clone()),
                Some(dummy_srv.clone()),
                Some(sd_srv),
                Some(dummy_srv.clone()),
                None,
                None,
                None,
            ];
            ctx.PSSetShaderResources(0, Some(&srvs2));
            ctx.PSSetSamplers(0, Some(&[Some(smp.clone().unwrap())]));
            ctx.Draw(3, 0);
            let border_px = read(15, 32);
            let expected: [f32; 3] = [
                bc[0] * edge_hint::BORDER_ALPHA + 0.2 * (1.0 - edge_hint::BORDER_ALPHA),
                bc[1] * edge_hint::BORDER_ALPHA + 0.2 * (1.0 - edge_hint::BORDER_ALPHA),
                bc[2] * edge_hint::BORDER_ALPHA + 0.2 * (1.0 - edge_hint::BORDER_ALPHA),
            ];
            for c in 0..3 {
                assert!(
                    (border_px[c] - expected[c]).abs() < 5e-3,
                    "free 成品图边框 0.5px 外应为 {expected:?}，实际 {border_px:?}"
                );
            }
            // D25：基础 3px——d=2.5 仍是成品图边框色
            let wide_px = read(13, 32);
            for c in 0..3 {
                assert!(
                    (wide_px[c] - expected[c]).abs() < 5e-3,
                    "free 成品图边框 2.5px 外应为 3px 边框色 {expected:?}，实际 {wide_px:?}"
                );
            }
            let outside_px = read(12, 32);
            for c in 0..3 {
                assert!(
                    (outside_px[c] - 0.2).abs() < 1e-2,
                    "free 成品图边框 3.5px 外应为背景，实际 {outside_px:?}"
                );
            }
            let inside_px = read(16, 32);
            for c in 0..3 {
                assert!(
                    (inside_px[c] - 0.2).abs() < 1e-2,
                    "free 成品图边框内 0.5px 不应描边，实际 {inside_px:?}"
                );
            }
        }
    }

    /// D34 P-3：边框颜色换算（线性 scRGB → ColorBrush 的 8-bit sRGB）与 spike
    /// round2/3 实测的 #9EC07C 一致（DWM 再按 SDR 白自动提升，勿 ×anchor）。
    #[test]
    fn border_linear_to_srgb_matches_spike_9ec07c() {
        let c = edge_hint::BORDER_COLOR_LINEAR;
        assert_eq!(linear_to_srgb_u8(c[0]), 158);
        assert_eq!(linear_to_srgb_u8(c[1]), 192);
        assert_eq!(linear_to_srgb_u8(c[2]), 124);
        assert_eq!(linear_to_srgb_u8(0.0), 0);
        assert_eq!(linear_to_srgb_u8(1.0), 255);
    }

    /// D34 P-3：自由形边框外扩 1.5px（对齐 PSMain 形状外 3px 环的居中描边语义）：
    /// 轴向矩形按各边法线均匀外扩、顶点不漂移、有向面积方向不变。
    #[test]
    fn offset_closed_polygon_expands_rect_by_1_5px() {
        let pts = [[10.0f32, 20.0], [110.0, 20.0], [110.0, 80.0], [10.0, 80.0]];
        let out = offset_closed_polygon(&pts, 1.5);
        assert_eq!(out.len(), 4);
        assert!((out[0][0] - 8.5).abs() < 1e-4 && (out[0][1] - 18.5).abs() < 1e-4);
        assert!((out[1][0] - 111.5).abs() < 1e-4 && (out[1][1] - 18.5).abs() < 1e-4);
        assert!((out[2][0] - 111.5).abs() < 1e-4 && (out[2][1] - 81.5).abs() < 1e-4);
        assert!((out[3][0] - 8.5).abs() < 1e-4 && (out[3][1] - 81.5).abs() < 1e-4);
        // 反向绕序（负面积）也必须向外扩，而不是向内缩
        let rev = [[10.0f32, 20.0], [10.0, 80.0], [110.0, 80.0], [110.0, 20.0]];
        let out2 = offset_closed_polygon(&rev, 1.5);
        assert!((out2[0][0] - 8.5).abs() < 1e-4 && (out2[0][1] - 18.5).abs() < 1e-4);
        // 退化输入不 panic
        assert!(offset_closed_polygon(&[[0.0, 0.0], [1.0, 1.0]], 1.5).is_empty());
    }

    /// D41：PSMain hover chrome GPU smoke（真实 TitleRenderer/DirectWrite 纹理 + 完整窗口框）：
    /// - 框线画在完整窗口矩形**外侧** 2 物理 px（与旧 DOM border content-box 外扩一致）；
    /// - 框内边缘不描边（背景不变）；
    /// - 标题纹理 t9 预乘 over 合成到胶囊位置，且 DirectWrite 文本确有笔画；
    /// - SDR 白锚定 HintCfg.y=1（TV/SDR）下颜色=共享 BORDER_COLOR_LINEAR。
    #[test]
    #[ignore]
    fn hover_chrome_shader_smoke() {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut d3dctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut d3dctx),
            )
            .expect("D3D11CreateDevice 失败（无 GPU？）");
            let device = device.unwrap();
            let ctx = d3dctx.unwrap();
            let (w, h) = (256u32, 64u32);
            let mk_tex = |tw: u32, th: u32, bind: u32| -> ID3D11Texture2D {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: tw,
                    Height: th,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t: Option<ID3D11Texture2D> = None;
                device.CreateTexture2D(&desc, None, Some(&mut t)).expect("CreateTexture2D");
                t.unwrap()
            };
            let mk_srv = |t: &ID3D11Texture2D| -> ID3D11ShaderResourceView {
                let mut v: Option<ID3D11ShaderResourceView> = None;
                device.CreateShaderResourceView(t, None, Some(&mut v)).unwrap();
                v.unwrap()
            };
            let rt = mk_tex(w, h, D3D11_BIND_RENDER_TARGET.0 as u32);
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            device.CreateRenderTargetView(&rt, None, Some(&mut rtv)).unwrap();
            let rtv = rtv.unwrap();

            // 背景 0.2 不透明
            let bg = mk_tex(w, h, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let mut bg_data = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                bg_data.extend_from_slice(&[
                    half::f16::from_f32(0.2),
                    half::f16::from_f32(0.2),
                    half::f16::from_f32(0.2),
                    half::f16::ONE,
                ]);
            }
            let bg_res: ID3D11Resource = bg.cast().unwrap();
            ctx.UpdateSubresource(&bg_res, 0, None, bg_data.as_ptr() as *const _, w * 8, 0);
            let bg_srv = mk_srv(&bg);
            let tr = mk_tex(1, 1, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let tr_px = [half::f16::ZERO; 4];
            let tr_res: ID3D11Resource = tr.cast().unwrap();
            ctx.UpdateSubresource(&tr_res, 0, None, tr_px.as_ptr() as *const _, 8, 0);
            let tr_srv = mk_srv(&tr);

            // 真实标题纹理（D2D1 + DirectWrite）
            let tr_title = crate::hdr_chrome::TitleRenderer::new(&device)
                .expect("TitleRenderer::new 失败");
            let title_tex = tr_title
                .render("测试标题", 1.0, 200)
                .expect("标题渲染失败");
            let tw = title_tex.w as f32;
            let th = title_tex.h as f32;
            // 完整窗口框 [16,16,200,56]；标题外框放在 (20,28)
            let title_rect = [20.0f32, 28.0, 20.0 + tw, 28.0 + th];

            let vs_blob = compile_shader(VS_SRC, s!("VSMain"), s!("vs_5_0")).unwrap();
            let ps_blob = compile_shader(&ps_src(), s!("PSMain"), s!("ps_5_0")).unwrap();
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            let mut vs: Option<ID3D11VertexShader> = None;
            let mut ps: Option<ID3D11PixelShader> = None;
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs)).unwrap();
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps)).unwrap();
            let cb = Cb {
                hole: [0.0; 4],
                param: [0.0, 0.0, 0.0, 1.0],
                result_rect: [0.0; 4],
                mask_rect: [0.0; 4],
                full_wh: [w as f32, h as f32, w as f32, h as f32],
                tex_wh: [1.0, 1.0, 1.0, 1.0],
                origin: [0.0; 4],
                sdr_rects: [[0.0; 4]; SDR_RECT_MAX],
                mask2_rect: [0.0; 4],
                blur_mix: [0.0; 4],
                border: [0.0; 4],
                anno: [0.0; 4],
                hint: [0.0; 4],
                sel_bbox: [0.0; 4],
                hint_cfg: [edge_hint::HIT_BAND_PX, 1.0, 0.0, 0.0],
                hover_rect: [16.0, 16.0, 200.0, 56.0],
                hover_title: title_rect,
                hover_style: [2.0, 1.0, 0.0, 0.0],
                hover_title_style: [1.0, 0.0, 0.0, 0.0],
            };
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Cb>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cbuf: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf)).unwrap();
            let cbuf = cbuf.unwrap();
            let cb_res: ID3D11Resource = cbuf.cast().unwrap();
            ctx.UpdateSubresource(
                &cb_res,
                0,
                None,
                &cb as *const Cb as *const _,
                std::mem::size_of::<Cb>() as u32,
                0,
            );
            let rs_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: true.into(),
                ScissorEnable: false.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut rs: Option<ID3D11RasterizerState> = None;
            device.CreateRasterizerState(&rs_desc, Some(&mut rs)).unwrap();
            let smp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut smp: Option<ID3D11SamplerState> = None;
            device.CreateSamplerState(&smp_desc, Some(&mut smp)).unwrap();

            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.RSSetState(Some(rs.as_ref().unwrap()));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(Some(vs.as_ref().unwrap()), None);
            ctx.PSSetShader(Some(ps.as_ref().unwrap()), None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(cbuf.clone())]));
            let srvs: [Option<ID3D11ShaderResourceView>; 10] = [
                Some(bg_srv),
                Some(tr_srv.clone()),
                None,
                Some(tr_srv.clone()),
                None,
                None,
                None,
                None,
                None,
                Some(title_tex.srv.clone()),
            ];
            ctx.PSSetShaderResources(0, Some(&srvs));
            ctx.PSSetSamplers(0, Some(&[Some(smp.as_ref().unwrap().clone())]));
            ctx.Draw(3, 0);

            let stg_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut stg: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&stg_desc, None, Some(&mut stg)).unwrap();
            let stg = stg.unwrap();
            ctx.CopyResource(&stg, &rt);
            let stg_res: ID3D11Resource = stg.cast().unwrap();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&stg_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let row_pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            let read = |x: u32, y: u32| -> [f32; 4] {
                let p = base.add(y as usize * row_pitch + x as usize * 8) as *const u16;
                [
                    half::f16::from_bits(p.read()).to_f32(),
                    half::f16::from_bits(p.add(1).read()).to_f32(),
                    half::f16::from_bits(p.add(2).read()).to_f32(),
                    half::f16::from_bits(p.add(3).read()).to_f32(),
                ]
            };
            // 1) 框线在窗口矩形外侧 2px：x=15（中心 15.5，距边 0.5）与 x=14（1.5）均为边框色
            for x in [14u32, 15] {
                let p = read(x, 36);
                for c in 0..3 {
                    assert!(
                        (p[c] - edge_hint::BORDER_COLOR_LINEAR[c]).abs() < 0.02,
                        "外侧边框 ({x},36)={p:?} 期望≈{:?}",
                        edge_hint::BORDER_COLOR_LINEAR
                    );
                }
                assert!((p[3] - 1.0).abs() < 1e-3, "外侧边框 alpha 应=1: {p:?}");
            }
            // 2) 框内边缘 (16,36) 不描边（背景 0.2）——与旧 DOM border 外扩一致
            let inner = read(16, 36);
            for c in 0..3 {
                assert!((inner[c] - 0.2).abs() < 0.01, "框内边缘不应描边: {inner:?}");
            }
            // 3) 更远处背景不变
            let far = read(2, 2);
            for c in 0..3 {
                assert!((far[c] - 0.2).abs() < 0.01, "远处背景被污染: {far:?}");
            }
            // 4) 标题胶囊：左内边距像素（文本区之外）应≈胶囊底色 over 背景
            let bg_lin = crate::anno_d2d::css_color_to_scrgb(crate::hdr_chrome::TITLE_BG_COLOR);
            let cap = read(23, 28 + (th as u32) / 2);
            let a = bg_lin.a;
            for c in 0..3 {
                let want = 0.2 * (1.0 - a)
                    + [bg_lin.r, bg_lin.g, bg_lin.b][c] * a;
                assert!(
                    (cap[c] - want).abs() < 0.03,
                    "标题胶囊底色 {cap:?} 期望≈{want}（锚定=1）"
                );
            }
            // 5) 标题文本确有笔画：标题框内存在明显亮于胶囊底色的像素
            let mut bright = 0;
            for y in 28..(28 + th as u32).min(h) {
                for x in 20..(20 + tw as u32).min(w) {
                    let p = read(x, y);
                    if p[0] > 0.45 {
                        bright += 1;
                    }
                }
            }
            assert!(bright > 10, "标题 DirectWrite 文本笔画像素过少: {bright}");
            // ---- D43：圆角 hover 边框（radius=8）+ 标题 alpha 淡入淡出 ----
            // 6) radius=0 时窗口外角 (15,15) 描边（对照组）。
            let sharp = read(15, 15);
            for c in 0..3 {
                assert!(
                    (sharp[c] - edge_hint::BORDER_COLOR_LINEAR[c]).abs() < 0.02,
                    "直角对照：外角应描边 {sharp:?}"
                );
            }
            ctx.Unmap(&stg_res, 0);
            // 换用 radius=8、标题 alpha=0.5 重画。
            let mut cb2 = cb;
            cb2.hover_style = [2.0, 1.0, 0.0, 8.0];
            cb2.hover_title_style = [0.5, 0.0, 0.0, 0.0];
            let cb_res: ID3D11Resource = cbuf.cast().unwrap();
            ctx.UpdateSubresource(
                &cb_res,
                0,
                None,
                &cb2 as *const Cb as *const _,
                std::mem::size_of::<Cb>() as u32,
                0,
            );
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.RSSetState(Some(rs.as_ref().unwrap()));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(Some(vs.as_ref().unwrap()), None);
            ctx.PSSetShader(Some(ps.as_ref().unwrap()), None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(cbuf.clone())]));
            ctx.PSSetShaderResources(0, Some(&srvs));
            ctx.PSSetSamplers(0, Some(&[Some(smp.as_ref().unwrap().clone())]));
            ctx.Draw(3, 0);
            ctx.CopyResource(&stg, &rt);
            let mut mapped2 = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&stg_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped2))
                .unwrap();
            let row_pitch2 = mapped2.RowPitch as usize;
            let base2 = mapped2.pData as *const u8;
            let read2 = |x: u32, y: u32| -> [f32; 4] {
                let p = base2.add(y as usize * row_pitch2 + x as usize * 8) as *const u16;
                [
                    half::f16::from_bits(p.read()).to_f32(),
                    half::f16::from_bits(p.add(1).read()).to_f32(),
                    half::f16::from_bits(p.add(2).read()).to_f32(),
                    half::f16::from_bits(p.add(3).read()).to_f32(),
                ]
            };
            // 7) 圆角外角不描边：直角对照的 (15,15) 在 radius=8 下回到背景。
            let corner = read2(15, 15);
            for c in 0..3 {
                assert!(
                    (corner[c] - 0.2).abs() < 0.01,
                    "圆角外角不应描边（背景应保持 0.2）: {corner:?}"
                );
            }
            // 8) 圆角弧线经过处 (17,17)（直角下是窗内背景）应描边。
            let arc = read2(17, 17);
            for c in 0..3 {
                assert!(
                    (arc[c] - edge_hint::BORDER_COLOR_LINEAR[c]).abs() < 0.02,
                    "圆角弧线应描边: {arc:?}"
                );
            }
            assert!((arc[3] - 1.0).abs() < 1e-3, "圆角弧线 alpha 应=1: {arc:?}");
            // 9) 直边中点仍描边（圆角不影响直边）。
            let edge = read2(200, 36);
            for c in 0..3 {
                assert!(
                    (edge[c] - edge_hint::BORDER_COLOR_LINEAR[c]).abs() < 0.02,
                    "圆角时直边仍应描边: {edge:?}"
                );
            }
            // 10) 标题 alpha=0.5：胶囊像素 ≈ 半透明胶囊 over 背景。
            let cap2 = read2(23, 28 + (th as u32) / 2);
            for c in 0..3 {
                let want = 0.2 * (1.0 - a * 0.5)
                    + [bg_lin.r, bg_lin.g, bg_lin.b][c] * a * 0.5;
                assert!(
                    (cap2[c] - want).abs() < 0.03,
                    "标题 alpha=0.5 胶囊底色 {cap2:?} 期望≈{want}"
                );
            }
            ctx.Unmap(&stg_res, 0);
        }
    }
}
