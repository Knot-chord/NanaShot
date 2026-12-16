//! 2.2 图形标注 D2D1 渲染器（主线 B 阶段2·定稿落地统一执行计划 §三 2.2 / §七.7 查证门②）。
//!
//! ## 职责
//! 把前端 `AnnoEl` 几何（成品图物理像素）经 D2D1 矢量路径绘入一张**离屏 FP16 scRGB
//! 纹理**，供 hdr_layer `PSMain` 作为新合成层（t5）与成品图/背景统一 Present。取代
//! 前端 Canvas 2D 标注层（2.5 退役为纯透明交互层）。
//!
//! ## 路线（§七.7 查证门②·2026-10-16/17 MSDN + 本地 windows-0.62.2 registry 核对）
//! `ID3D11Device`→`cast IDXGIDevice`→`D2D1CreateFactory<ID2D1Factory1>`→`CreateDevice`
//! →`CreateDeviceContext(NONE)`→`ID2D1DeviceContext`（deref→`ID2D1RenderTarget`）。
//! 离屏靶 = `R16G16B16A16_FLOAT` D3D11 纹理（RENDER_TARGET|SHADER_RESOURCE）经
//! `CreateBitmapFromDxgiSurface`（PREMULTIPLIED + scRGB color context + TARGET 选项）
//! 包成 `ID2D1Bitmap1` → `SetTarget`。几何 = `ID2D1PathGeometry`（sink 描路径）/
//! `CreateRectangleGeometry`/`CreateEllipseGeometry` → `DrawGeometry`/`FillGeometry`
//! （scRGB `ID2D1SolidColorBrush`）。弃纯 HLSL SDF（无法处理折线/free 填充/字形）。
//! 文字（2.3）= DirectWrite：`DWriteCreateFactory` → `CreateTextFormat`（字体栈
//! HarmonyOS Sans SC + IDWriteTextFormat1::SetFontFallback 回退链复现 ANNO_FONT_STACK）
//! → `CreateTextLayout`（CENTER/CENTER + NO_WRAP = Canvas textAlign center +
//! textBaseline middle + 单行 fillText）→ `DrawTextLayout`。
//!
//! ## FP16 精度（关键·查证修正）
//! windows-0.62.2 **未绑定** `SetBufferPrecision`。D2D1 未显式设置时按 render target
//! 格式派生中间缓冲精度——`R16G16B16A16_FLOAT` 靶即 16BPC_FLOAT 全 float16，无需
//! `ID2D1DeviceContext3+`。`IsBufferPrecisionSupported(16BPC_FLOAT)` 运行时校验。
//!
//! ## 色彩
//! 标注色为 SDR 域 UI 色：CSS 串（#RRGGBB / rgba()）→ sRGB 反 gamma → **线性 scRGB**
//! （1.0 = SDR 白 80nits），与 PSMain `NAHIDA_LIN`（#8fa36b→(0.275,0.366,0.147)）同源。
//! `brightness`（2.4）在 scRGB 域乘法消费，本阶段恒 1.0。alpha 语义 = PREMULTIPLIED
//! （D2D1 输出预乘），PSMain t5 按预乘 over 合成（区别于成品图 t1 straight）。
//!
//! ## 门控
//! 标注恒由本模块渲染（旧 `NLS_HDR_ANNO` 门控已退役；Canvas 2D 路径已删）。2.2-b 接入
//! hdr_layer 后由前端门控查询决定下发路径。
//!
//! ## 安全契约（统一·故 `missing_safety_doc` 模块级 allow）
//! 本模块所有 `unsafe fn` 均须在**持有有效 D3D11/D2D1 COM 状态的窗口渲染线程**内、
//! 于 `begin()`/`end()` 配对之间调用绘制方法；传入的裸指针/切片须在调用期存活。
//! COM 对象跨线程使用非法（hdr_layer 单窗口线程模型已保证）。

// 2.2-a 骨架未接入 hdr_layer（2.2-b 接线后收窄移除）：模块级 allow 抑制未用告警。

#![allow(clippy::missing_safety_doc)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;

use windows::core::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_numerics::Vector2;

use serde::Deserialize;

use crate::gpu_util::SDR_RECT_MAX;
use crate::nlog;

// ============================== 色彩转换 ==============================

/// sRGB 单通道（0~1）→ 线性 scRGB（IEC 61966-2-1 反 gamma）。
/// 与 PSMain 既有 `NAHIDA_LIN` 常量同源：srgb_to_linear(143/255)≈0.275。
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// 8-bit sRGB 通道 → 线性 scRGB 分量。
fn chan_to_linear(u: f32) -> f32 {
    srgb_to_linear((u.clamp(0.0, 255.0)) / 255.0)
}

/// CSS 颜色串 → 线性 scRGB `D2D1_COLOR_F`（alpha 原样保留，不做 gamma）。
/// 支持 `#RGB` / `#RRGGBB` / `rgb(r,g,b)` / `rgba(r,g,b,a)`；非法输入回退**可观测
/// 洋红**（项目降级哲学：不隐身，肉眼即见异常）。
pub fn css_color_to_scrgb(css: &str) -> D2D1_COLOR_F {
    let s = css.trim();
    if let Some(hex) = s.strip_prefix('#') {
        let (r, g, b) = match hex.len() {
            6 => match u32::from_str_radix(hex, 16) {
                Ok(n) => (((n >> 16) & 0xFF) as f32, ((n >> 8) & 0xFF) as f32, (n & 0xFF) as f32),
                Err(_) => (255.0, 0.0, 255.0),
            },
            3 => match u32::from_str_radix(hex, 16) {
                Ok(n) => (
                    (((n >> 8) & 0xF) * 17) as f32,
                    (((n >> 4) & 0xF) * 17) as f32,
                    ((n & 0xF) * 17) as f32,
                ),
                Err(_) => (255.0, 0.0, 255.0),
            },
            _ => (255.0, 0.0, 255.0),
        };
        return D2D1_COLOR_F {
            r: chan_to_linear(r),
            g: chan_to_linear(g),
            b: chan_to_linear(b),
            a: 1.0,
        };
    }
    if s.starts_with("rgb") {
        if let (Some(lp), Some(rp)) = (s.find('('), s.rfind(')')) {
            let parts: Vec<f32> = s[lp + 1..rp]
                .split(',')
                .filter_map(|p| p.trim().trim_end_matches('%').parse::<f32>().ok())
                .collect();
            if parts.len() >= 3 {
                let a = if parts.len() >= 4 {
                    parts[3].clamp(0.0, 1.0)
                } else {
                    1.0
                };
                return D2D1_COLOR_F {
                    r: chan_to_linear(parts[0]),
                    g: chan_to_linear(parts[1]),
                    b: chan_to_linear(parts[2]),
                    a,
                };
            }
        }
    }
    // 可降级洋红（sRGB 1,0,1 → 线性）
    D2D1_COLOR_F {
        r: 1.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    }
}

/// 光晕色（render.ts `hexA` 语义·2.2-d）：仅 6 位 hex（`#RRGGBB` / `RRGGBB`）用本色
/// RGB→线性 scRGB，其余（含 highlight 的 `rgba()` 合成色、`#RGB` 三位、非法串）一律
/// 回退草木绿 `#8FA36B`（hexA 正则 `/^#?([0-9a-f]{6})$/i` 只认六位 hex）。alpha 恒为
/// 传入光晕强度（选中 0.45 / 悬停 0.3）——**不受 el.opacity 影响**（同 Canvas：光晕
/// 用固定强度而非元素透明度）。
fn halo_color(css: &str, alpha: f32) -> D2D1_COLOR_F {
    let s = css.trim();
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        if let Ok(n) = u32::from_str_radix(hex, 16) {
            return D2D1_COLOR_F {
                r: chan_to_linear(((n >> 16) & 0xFF) as f32),
                g: chan_to_linear(((n >> 8) & 0xFF) as f32),
                b: chan_to_linear((n & 0xFF) as f32),
                a: alpha,
            };
        }
    }
    // 回退草木绿 #8FA36B = sRGB(143,163,107)（与 NAHIDA_LIN 同源）
    D2D1_COLOR_F {
        r: chan_to_linear(143.0),
        g: chan_to_linear(163.0),
        b: chan_to_linear(107.0),
        a: alpha,
    }
}

/// D37-c 纯函数：SDR 归一域的 straight 墨色等比保色相封顶（最亮通道 = SDR 白 1.0）。
/// 与 compose Over / PSMain / PS_RESULT 的 SDR 封顶同式（`rgb × a/max3(rgb)`，光晕
/// 墨色 straight 故 a=1）：只压最亮通道回 1、各通道比例不动（不向白混合、不截断
/// 单通道）；未越界原样返回。用于把「映射后的本体颜色」作为光晕墨色。
fn sdr_cap_straight_ink(c: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let m = c.r.max(c.g).max(c.b);
    if m > 1.0 {
        D2D1_COLOR_F {
            r: c.r / m,
            g: c.g / m,
            b: c.b / m,
            a: c.a,
        }
    } else {
        c
    }
}

/// D37-c：UI 光晕的域策略（compose 在映射后 UI 光晕层下发；判据与标注 anchor /
/// 底图域选择同一来源 `AnnoAnchorState`，不另立条件）。光晕绘制在独立 UI 纹理、
/// 由显示 PS 在域映射（SDR 封顶 / 显示增益）**之后**叠加，因此光晕本身不再参与
/// 内容映射链（不被封顶归一、不被增益）。
/// - `Legacy`：HDR/raw 域——墨色 = body 原色 × 亮度（hexA 语义·未锚定），与 HDR
///   预览既有观感逐值一致；
/// - `Mapped`：SDR 归一域——墨色 = **映射后的本体颜色**：body 原色 × 亮度后按
///   `sdr_cap_straight_ink` 等比封顶（与本体在 compose/显示 PS 的 SDR 封顶结果
///   相同），即「由映射后的颜色决定高亮」；alpha 仍为选中 0.45 / 悬停 0.3；
/// - `Regions { sdr_rects }`：逐区域混合拓扑（regions=true）——`sdr_rects` 是由
///   同帧 `sdr_rects` + `result_offset` 换算到**成品图纹理像素坐标**的 SDR 屏区域
///   （与 compose Over/Mix 的 `InSdrRegion` 逐像素同判定）；SDR 区用 `Mapped`
///   墨色、其余 HDR/raw 区用 `Legacy` 墨色（不做全帧一刀切）。
#[derive(Clone, Copy, Debug)]
pub enum HaloDomain {
    Legacy,
    Mapped,
    Regions { sdr_rects: [[f32; 4]; SDR_RECT_MAX] },
}

/// D37-b 纯函数：把光晕绘制包围盒按整数像素 SDR 矩形切成不相交的
/// `(SDR 区裁剪矩形列表, HDR 区裁剪矩形列表)`（二者并集 = bounds）。SDR 矩形已是
/// 纹理像素整数坐标（compose 按 `InSdrRegion` 的整数像素判定换算），故裁剪后 D2D
/// 的像素域选择与 shader 逐像素一致；列表最多 4 个 SDR 矩形 + bounds 网格剩余单元。
fn halo_region_clips(
    bounds: [f32; 4],
    sdr_rects: &[[f32; 4]; SDR_RECT_MAX],
) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
    let [bx0, by0, bx1, by1] = bounds;
    if bx1 <= bx0 || by1 <= by0 {
        return (Vec::new(), Vec::new());
    }
    // SDR 区：与 bounds 相交的 SDR 矩形；同时收集用于 HDR 补集划分的边界。
    let mut sdr_clips: Vec<[f32; 4]> = Vec::new();
    let mut inside: Vec<[f32; 4]> = Vec::new();
    for r in sdr_rects {
        let x0 = r[0].max(bx0);
        let y0 = r[1].max(by0);
        let x1 = r[2].min(bx1);
        let y1 = r[3].min(by1);
        if x1 > x0 && y1 > y0 {
            sdr_clips.push([x0, y0, x1, y1]);
            inside.push([x0, y0, x1, y1]);
        }
    }
    if inside.is_empty() {
        return (Vec::new(), vec![bounds]);
    }
    // HDR 区：以 bounds + SDR 矩形边为网格线切分，中心不在任一 SDR 矩形内的单元。
    let mut xs = vec![bx0, bx1];
    let mut ys = vec![by0, by1];
    for r in &inside {
        xs.push(r[0]);
        xs.push(r[2]);
        ys.push(r[1]);
        ys.push(r[3]);
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    xs.dedup();
    ys.sort_by(|a, b| a.total_cmp(b));
    ys.dedup();
    let mut hdr_clips: Vec<[f32; 4]> = Vec::new();
    for i in 0..xs.len().saturating_sub(1) {
        for j in 0..ys.len().saturating_sub(1) {
            let (x0, x1, y0, y1) = (xs[i], xs[i + 1], ys[j], ys[j + 1]);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let (mx, my) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
            let in_sdr = inside
                .iter()
                .any(|r| mx >= r[0] && mx < r[2] && my >= r[1] && my < r[3]);
            if !in_sdr {
                hdr_clips.push([x0, y0, x1, y1]);
            }
        }
    }
    (sdr_clips, hdr_clips)
}

// ============================== 标注元素契约 ==============================

/// 标注轨迹点（pen / free 高亮·成品图物理像素）。
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub struct AnnoPt {
    pub x: f32,
    pub y: f32,
}

/// 2.3 文字输入光标（成品图物理像素·前端 measureText 定位·w 已反补偿）：
/// UI 覆盖 Pass 画闪烁竖线（非 DOM 光标——零亮度跳变收口的另一半：文字草稿
/// 与光标同为 HDR 层渲染，输入→确认零视觉跳变）。color = 样式面板文字色（与
/// 标注同语言·缺省回退草绿）；alpha = 闪烁相位（0..1 平滑波形·前端 30ms tick
/// 驱动重绘）。PartialEq = Cmd::Anno 状态全同去重用（alpha 变化 = 闪烁重绘驱动）。
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CaretRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// 光标颜色（css 六位 hex·样式面板文字色；缺字段回退草绿 #8FA36B）
    #[serde(default = "caret_default_color")]
    pub color: String,
    /// 闪烁相位 alpha（0..1·前端平滑波形；缺字段默认 1.0 = 恒亮）
    #[serde(default = "caret_default_alpha")]
    pub alpha: f32,
    /// 亮度（2.4·与当前文字元素同乘·相对 SDR 白倍数；缺字段默认 1.0）
    #[serde(default = "caret_default_alpha")]
    pub brightness: f32,
}

fn caret_default_color() -> String {
    "#8FA36B".to_string()
}
fn caret_default_alpha() -> f32 {
    1.0
}

/// 2.5 橡皮擦指示器（成品图物理像素·前端下发）：UI 覆盖 Pass 画空心圆环
/// （白描边 + 暗影近似——Canvas renderEraserCursor 迁入）。x/y = 指针位置；
/// radius = 物理半径（=(eraserSize/2)/dispScale·前端算好下发·屏幕观感恒定——
/// 橡皮擦绝对大小不随视图缩放·用户裁定）。PartialEq = Cmd::Anno 状态全同去重
/// 用（指针移动 = 重绘驱动）。
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct EraserRing {
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub radius: f32,
}

/// 标注元素（前端 `model.ts` `AnnoEl` 镜像·成品图物理像素坐标）：`Cmd::Anno`
/// 下发·2.2-c 逐类转 D2D1 几何渲染。`rename_all = camelCase` 映射前端字段名
/// （strokeWidth/hlShape/fontSize/textBg）；可选/数值字段 `#[serde(default)]` 容错
/// 旧数据/缺字段（坏数据不拖垮标注·与前端 loadAnnoStyles 逐字段回退同哲学）。
/// text/font_size/text_bg 为 2.3 文字消费·brightness 为 2.4 亮度消费（本阶段存而不读）。
/// PartialEq = Cmd::Anno 状态全同去重用（2026-10-19 静止零重绘·防虚线框重绘蠕动）。
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AnnoEl {
    pub id: i64,
    /// 工具类别：rectangle/ellipse/arrow/line/pen/eraser/text/highlight/mosaic
    pub kind: String,
    /// 外接矩形（左上 + 宽高·w/h 恒正）
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
    /// 直线/箭头两端点（存在时渲染优先用两点·外接矩形由两点推导）
    #[serde(default)]
    pub sx: Option<f32>,
    #[serde(default)]
    pub sy: Option<f32>,
    #[serde(default)]
    pub ex: Option<f32>,
    #[serde(default)]
    pub ey: Option<f32>,
    /// pen 轨迹 / free 高亮点列
    #[serde(default)]
    pub pts: Vec<AnnoPt>,
    /// 主色（CSS 串·缺省草木绿）
    #[serde(default = "default_anno_color")]
    pub color: String,
    /// 描边宽（物理像素）
    #[serde(default)]
    pub stroke_width: f32,
    /// 整体透明度 0~1
    #[serde(default = "default_anno_one")]
    pub opacity: f32,
    /// 虚线标记（形状组·双击切换）
    #[serde(default)]
    pub dashed: bool,
    /// 箭头双头标记
    #[serde(default)]
    pub double: bool,
    /// 高亮子形状：rect/ellipse/free
    #[serde(default)]
    pub hl_shape: Option<String>,
    /// 文字内容（2.3 消费）
    #[serde(default)]
    pub text: Option<String>,
    /// 字号（物理像素·2.3 消费）
    #[serde(default)]
    pub font_size: Option<f32>,
    /// 文字背景填充（废弃 r12·仅兼容历史数据）
    #[serde(default)]
    pub text_bg: bool,
    /// 标注亮度（2.4 消费·相对 SDR 白倍数·缺省 1.0）
    #[serde(default = "default_anno_one")]
    pub brightness: f32,
}

/// AnnoEl.color 缺省（草木绿·与前端 DEFAULT_STYLE.color 同值）。
fn default_anno_color() -> String {
    "#8FA36B".to_string()
}

/// AnnoEl 标量缺省 1.0（opacity / brightness）。
fn default_anno_one() -> f32 {
    1.0
}

/// 直线/箭头两端点（sx,sy→ex,ey；无两点字段回退外接矩形对角·同 render.ts elEndpoints）。
fn el_endpoints(el: &AnnoEl) -> (f32, f32, f32, f32) {
    (
        el.sx.unwrap_or(el.x),
        el.sy.unwrap_or(el.y),
        el.ex.unwrap_or(el.x + el.w),
        el.ey.unwrap_or(el.y + el.h),
    )
}

// ============================== 离屏 FP16 scRGB 靶 ==============================

/// D2D1 标注渲染靶：持 D2D1 设备链、离屏 FP16 纹理（RENDER_TARGET|SHADER_RESOURCE）、
/// 其 `ID2D1Bitmap1` 目标与 SRV（供 hdr_layer PSMain t5 绑定）。会话级构建一次，逐帧
/// `begin`/绘制/`end` 重绘；纹理尺寸 = 成品图物理尺寸（与 t1 同系，PSMain 同 uv 映射叠加）。
pub struct AnnoTarget {
    /// D2D1 工厂基类（持引用防释放；几何/描边样式创建源——基类方法返回基础类型）
    factory: ID2D1Factory,
    #[allow(dead_code)]
    d2d_device: ID2D1Device,
    /// D2D1 设备上下文（deref→ID2D1RenderTarget：BeginDraw/Clear/DrawGeometry/…）
    ctx: ID2D1DeviceContext,
    /// D3D11 设备 + 立即上下文（read_pixel 测试读回；生产不读，保留以保活 COM 引用）
    #[allow(dead_code)]
    device: ID3D11Device,
    #[allow(dead_code)]
    d3d_ctx: ID3D11DeviceContext,
    /// 离屏 FP16 纹理（D2D1 渲染目标 + PSMain t5 采样源，同一 DXGI surface）
    #[allow(dead_code)]
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    /// D2D1 目标位图（包 tex 的 DXGI surface；SetTarget 后所有绘制落此）
    #[allow(dead_code)]
    target: ID2D1Bitmap1,
    /// UI 覆盖 Pass 临时外部靶（begin_ui_overlay 包外部纹理·end_ui_overlay 释放并恢复）
    ui_target: RefCell<Option<ID2D1Bitmap1>>,
    /// 圆头圆角实线描边样式（复用；虚线按元素 dash 图案即时建）
    solid_stroke: ID2D1StrokeStyle,
    /// DWrite 工厂（2.3 文字：CreateTextFormat/CreateTextLayout；CreateFontFallbackBuilder
    /// 在 Factory2 上·registry 实证——deref 链 Factory2→1→Factory 含基类方法）
    dw: IDWriteFactory2,
    /// 字体回退链（2.3·复现前端 ANNO_FONT_STACK：HarmonyOS Sans SC → Microsoft YaHei
    /// → Segoe UI·一次构建全体字号共用）
    font_fallback: IDWriteFontFallback,
    /// 文字格式缓存（键 = 物理字号·同字号元素复用免重建；字号种类有限·无驱逐）
    font_cache: RefCell<HashMap<u32, IDWriteTextFormat>>,
    /// 文字排版缓存（2.3 性能·2026-10-19 用户反馈缩放卡顿）：键 = (文本, 字号,
    /// 布局盒 w, h)——resize/视图缩放帧全量重绘时**未变化文字命中缓存免重复排版**
    /// （DWrite 排版含回退链成型·是每帧最重 CPU 项）；被 resize 文字 w/h/fs 每帧
    /// 变 → miss 重建（仅它一个）。上限 64 条（标注场景文字有限）·超出全清重来。
    layout_cache: RefCell<HashMap<(String, u32, u32, u32), IDWriteTextLayout>>,
    w: u32,
    h: u32,
}

impl AnnoTarget {
    /// 构建 D2D1 设备链 + 离屏 FP16 scRGB 靶（w×h 物理像素）。
    /// `device`/`d3d_ctx` = hdr_layer 既有 D3D11 设备（须含 BGRA_SUPPORT）。
    pub unsafe fn new(
        device: &ID3D11Device,
        d3d_ctx: &ID3D11DeviceContext,
        w: u32,
        h: u32,
    ) -> Result<Self> {
        let w = w.max(1);
        let h = h.max(1);

        // 1) D2D1 工厂（单线程：hdr_layer 窗口线程独占）——factory1 仅用于建 D2D1
        // 设备，随后 cast 基类 ID2D1Factory 存字段：几何/描边样式须走基类方法
        // （Factory1 固有 CreatePathGeometry/CreateStrokeStyle 返回 "1" 变体，会遮蔽
        // 基类基础类型方法，与字段声明/下游类型不匹配）。
        let factory1: ID2D1Factory1 =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let factory: ID2D1Factory = factory1.cast()?;

        // 2) D3D11 设备 → DXGI 设备 → D2D1 设备 → 设备上下文
        let dxgi_device: IDXGIDevice = device.cast()?;
        let d2d_device = factory1.CreateDevice(&dxgi_device)?;
        let ctx = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        // 1 DIP = 1 物理像素（AnnoEl 坐标为成品图物理像素，须 1:1 无 DPI 缩放）
        ctx.SetDpi(96.0, 96.0);

        // 3) 离屏 FP16 纹理（RENDER_TARGET：D2D1 靶；SHADER_RESOURCE：PSMain t5）
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        device.CreateTexture2D(&tex_desc, None, Some(&mut tex))?;
        let tex = tex.unwrap();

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
        device.CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv))?;
        let srv = srv.unwrap();

        // 4) scRGB 色彩上下文 + D2D1 目标位图（PREMULTIPLIED·FP16 派生 16BPC_FLOAT）
        let color_ctx = ctx.CreateColorContext(D2D1_COLOR_SPACE_SCRGB, None)?;
        let dxgi_surface: IDXGISurface = tex.cast()?;
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(Some(color_ctx)),
        };
        let target = ctx.CreateBitmapFromDxgiSurface(&dxgi_surface, Some(&bmp_props))?;
        ctx.SetTarget(&target);

        // 5) 圆头圆角实线描边样式（Canvas lineCap/lineJoin=round 语义）
        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let solid_stroke = factory.CreateStrokeStyle(&stroke_props, None)?;

        // 6) DWrite 工厂 + 字体回退链（2.3 文字·查证门①）：回退链复现前端
        // ANNO_FONT_STACK（HarmonyOS Sans SC → Microsoft YaHei → Segoe UI）——
        // CreateTextFormat 首选 HarmonyOS Sans SC，链尾两家族全 unicode 范围映射；
        // 链后系统默认回退兜底（同 Canvas 最后 sans-serif 浏览器兜底）。
        // CreateFontFallbackBuilder 在 IDWriteFactory2（Win8.1+·Win11 满足）。
        let dw: IDWriteFactory2 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let fb_builder = dw.CreateFontFallbackBuilder()?;
        let full_range = DWRITE_UNICODE_RANGE {
            first: 0,
            last: 0x10FFFF,
        };
        let yahei: Vec<u16> = "Microsoft YaHei\0".encode_utf16().collect();
        let segoe: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let chain: [*const u16; 2] = [yahei.as_ptr(), segoe.as_ptr()];
        fb_builder.AddMapping(&[full_range], &chain, None, None, None, 1.0)?;
        let font_fallback = fb_builder.CreateFontFallback()?;

        // FP16 中间精度能力校验（不阻断：靶本身即 FP16，派生精度已足；仅可观测）
        let fp16_ok = ctx
            .IsBufferPrecisionSupported(D2D1_BUFFER_PRECISION_16BPC_FLOAT)
            .as_bool();
        nlog!(
            "[anno-d2d] 离屏 FP16 scRGB 靶建成：{w}×{h}·16BPC_FLOAT 支持={fp16_ok}·PREMULTIPLIED·scRGB"
        );

        Ok(Self {
            factory,
            d2d_device,
            ctx,
            device: device.clone(),
            d3d_ctx: d3d_ctx.clone(),
            tex,
            srv,
            target,
            ui_target: RefCell::new(None),
            solid_stroke,
            dw,
            font_fallback,
            font_cache: RefCell::new(HashMap::new()),
            layout_cache: RefCell::new(HashMap::new()),
            w,
            h,
        })
    }

    /// 文字格式（2.3）：按物理字号惰性建 + 缓存。首选 HarmonyOS Sans SC（前端
    /// ANNO_FONT_STACK 首项），`SetFontFallback` 挂回退链（YaHei → Segoe UI →
    /// 系统默认兜底）——保证确认前后字形一致（三端同栈约定）。
    /// locale = 空串 `LOCALE_NAME_USER_DEFAULT`（系统默认·同 Canvas 无 locale
    /// 概念）——⚠ 实证：windows-0.62.2 下 localename=None（NULL）触 DWrite
    /// E_INVALIDARG（0x80070057·GPU smoke 实锤），必须显式传。
    unsafe fn text_format(&self, fs: u32) -> Result<IDWriteTextFormat> {
        if let Some(tf) = self.font_cache.borrow().get(&fs) {
            return Ok(tf.clone());
        }
        let family: Vec<u16> = "HarmonyOS Sans SC\0".encode_utf16().collect();
        let user_default: Vec<u16> = "\0".encode_utf16().collect();
        let tf = self.dw.CreateTextFormat(
            PCWSTR(family.as_ptr()),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            fs as f32,
            PCWSTR(user_default.as_ptr()),
        )?;
        // SetFontFallback 在 IDWriteTextFormat1（registry 实证·非 TextFormat2）
        let tf1: IDWriteTextFormat1 = tf.cast()?;
        tf1.SetFontFallback(&self.font_fallback)?;
        self.font_cache.borrow_mut().insert(fs, tf.clone());
        Ok(tf)
    }

    /// PSMain t5 采样源（标注层 SRV）。
    pub fn srv(&self) -> &ID3D11ShaderResourceView {
        &self.srv
    }

    /// 靶尺寸（成品图物理像素）。
    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    /// 帧开始（BeginDraw）。绘制方法须在 begin/end 之间调用。
    pub unsafe fn begin(&self) {
        self.ctx.BeginDraw();
    }

    /// 清屏为全透明（预乘 0,0,0,0）——每帧重绘前清，无标注处 alpha=0 供 PSMain over。
    pub unsafe fn clear_transparent(&self) {
        let zero = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        self.ctx.Clear(Some(&zero as *const D2D1_COLOR_F));
    }

    /// 帧结束（EndDraw）——提交 D2D1 绘制到靶纹理。
    pub unsafe fn end(&self) -> Result<()> {
        self.ctx.EndDraw(None, None)
    }

    /// scRGB 纯色画笔（每次新建·D2D1 画笔轻量·颜色随元素变）。
    pub unsafe fn brush(&self, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        self.ctx.CreateSolidColorBrush(&c as *const D2D1_COLOR_F, None)
    }

    /// 填充几何（FillGeometry·无 opacity brush）。`geom` 由 rect/ellipse/path 构造器产出。
    pub unsafe fn fill(&self, geom: &ID2D1Geometry, c: D2D1_COLOR_F) -> Result<()> {
        let brush = self.brush(c)?;
        self.ctx.FillGeometry(geom, &brush, None);
        Ok(())
    }

    /// 描边几何（DrawGeometry·圆头圆角）。`dashes`=Some 时按图案即时建虚线样式
    /// （Canvas `setLineDash([sw×2.5, sw×1.8])` 语义），None=实线复用 solid_stroke。
    pub unsafe fn stroke(
        &self,
        geom: &ID2D1Geometry,
        c: D2D1_COLOR_F,
        width: f32,
        dashes: Option<&[f32]>,
    ) -> Result<()> {
        let brush = self.brush(c)?;
        // 虚线：自定义 dash 数组**必须**配 D2D1_DASH_STYLE_CUSTOM——预定义样式
        // （DASH/DOT…）要求 dashes 为空，二者混用 CreateStrokeStyle 返回
        // E_INVALIDARG（0x80070057）→ 虚线图形绘制失败、begin 后已 clear_transparent
        // → 元素消失（用户反馈「虚线矩形有概率消失」根因）。且 CUSTOM 才对齐 Canvas
        // setLineDash([sw×2.5, sw×1.8]) 语义（预定义 DASH 图案不符）。dash 值须全
        // >0 且有限（sw=0 会产 [0,0]、CUSTOM 同样拒绝；空数组触 D1178）→ 不满足退化实线。
        let custom_dash =
            dashes.filter(|d| !d.is_empty() && d.iter().all(|v| v.is_finite() && *v > 0.0));
        match custom_dash {
            Some(d) => {
                let props = D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_CUSTOM,
                    dashOffset: 0.0,
                };
                let style = self.factory.CreateStrokeStyle(&props, Some(d))?;
                self.ctx.DrawGeometry(geom, &brush, width, &style);
            }
            None => {
                self.ctx
                    .DrawGeometry(geom, &brush, width, &self.solid_stroke);
            }
        }
        Ok(())
    }

    /// 矩形几何（left/top/right/bottom·成品图物理像素）。
    pub unsafe fn rect_geom(
        &self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
    ) -> Result<ID2D1RectangleGeometry> {
        let rc = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        self.factory.CreateRectangleGeometry(&rc as *const D2D_RECT_F)
    }

    /// 椭圆几何（中心 + 半轴）。
    pub unsafe fn ellipse_geom(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
    ) -> Result<ID2D1EllipseGeometry> {
        let e = D2D1_ELLIPSE {
            point: Vector2::new(cx, cy),
            radiusX: rx.max(0.0),
            radiusY: ry.max(0.0),
        };
        self.factory.CreateEllipseGeometry(&e as *const D2D1_ELLIPSE)
    }

    /// 折线路径几何（pen 轨迹 / line / arrow 主线 / highlight-free 闭合）。
    /// `closed`=true 末点直连起点闭合（highlight-free 填充语义）。填充模式设为
    /// **WINDING**（非零环绕）——对齐 Canvas 2D `fill()` 默认规则（D2D1 默认
    /// ALTERNATE 偶奇会漏填自交多边形）。
    pub unsafe fn path_geom(&self, pts: &[Vector2], closed: bool) -> Result<ID2D1PathGeometry> {
        let geom = self.factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        if !pts.is_empty() {
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
            if pts.len() > 1 {
                sink.AddLines(&pts[1..]);
            }
            sink.EndFigure(if closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            });
        }
        sink.Close()?;
        Ok(geom)
    }

    /// 逐元素渲染（2.2-c/d）：清透明后按 Canvas 2D `renderAll` 同语义绘 6 图形工具
    /// （rectangle/ellipse/line/arrow/pen/highlight）——**选中/悬停光晕先于本体绘**
    /// （z 序垫底·同 Canvas 先 renderShapeHalo 后 renderAnnoEl）。text 留 2.3、mosaic
    /// 留 2.2-e、eraser 无持久元素（交互删除）。坐标 = 成品图物理像素（靶 1 DIP = 1 px）。
    /// `selected`/`hover` = 选中/悬停候选元素 id（2.2-d 前端下发·None 表示无）。
    /// 单元素失败不中断整批（降级可观测·坏元素不拖垮全层）。
    pub unsafe fn render_els(
        &self,
        els: &[AnnoEl],
        selected: Option<i64>,
        hover: Option<i64>,
    ) -> Result<()> {
        self.begin();
        self.clear_transparent();
        for el in els {
            // 2.2-d：选中光晕（0.45）/ 悬停候选光晕（0.3）垫底，本体之前绘。
            // 仅 6 图形工具有效（render_halo 对 text/mosaic/eraser no-op·留 Canvas）。
            let halo_alpha = if Some(el.id) == selected {
                Some(0.45)
            } else if Some(el.id) == hover {
                Some(0.3)
            } else {
                None
            };
            if let Some(a) = halo_alpha {
                if let Err(e) = self.render_halo(el, a, HaloDomain::Legacy) {
                    crate::nlog_warn!(
                        "[anno-d2d] ⚠ 光晕渲染失败 kind={} id={}：{e:?}",
                        el.kind,
                        el.id
                    );
                }
            }
            if let Err(e) = self.render_el(el) {
                crate::nlog_warn!(
                    "[anno-d2d] ⚠ 元素渲染失败 kind={} id={}：{e:?}",
                    el.kind,
                    el.id
                );
            }
        }
        self.end()
    }

    /// 单元素渲染（kind 分派·与 render.ts renderAnnoEl 逐类视觉对齐）。
    /// 公共样式：globalAlpha=highlight?1:opacity、lineCap/lineJoin=round（solid_stroke）、
    /// dashed→[sw×2.5, sw×1.8]（pen/highlight 恒实线）。
    unsafe fn render_el(&self, el: &AnnoEl) -> Result<()> {
        // 有效色（CSS → 线性 scRGB）：highlight 色内已含 alpha 且 opacity 恒 1（双
        // 重透明防护·同 Canvas），其余乘整体 opacity（对齐 globalAlpha）。
        let mut c = css_color_to_scrgb(&el.color);
        // 2.4 亮度：scRGB 域 rgb×brightness（相对 SDR 白倍数 0.1~4.0·FP16 靶允许
        // >1.0 = HDR 亮度·alpha 不乘）。选中/悬停光晕同样随元素亮度（④
        // 2026-11-08 用户裁定，见 render_halo）。
        let b = el.brightness.clamp(0.1, 4.0);
        c.r *= b;
        c.g *= b;
        c.b *= b;
        let is_hl = el.kind == "highlight";
        if !is_hl {
            c.a *= el.opacity.clamp(0.0, 1.0);
        }
        let sw = el.stroke_width.max(0.0);
        // 虚线图案（Canvas setLineDash([sw×2.5, sw×1.8])）；pen/highlight 恒实线。
        let dash_pat = [sw * 2.5, sw * 1.8];
        let dashes: Option<&[f32]> = if el.dashed && !is_hl && el.kind != "pen" {
            Some(&dash_pat)
        } else {
            None
        };
        match el.kind.as_str() {
            "rectangle" => {
                // 封闭图形粗细极限（r14）：sw ≥ 短边 → 纯填充（几何不放大），否则描边。
                let side = el.w.min(el.h);
                let g = self.rect_geom(el.x, el.y, el.x + el.w, el.y + el.h)?;
                if side > 0.0 && sw >= side {
                    self.fill(&g, c)?;
                } else {
                    self.stroke(&g, c, sw, dashes)?;
                }
            }
            "ellipse" => {
                let side = el.w.min(el.h);
                let g = self.ellipse_geom(
                    el.x + el.w / 2.0,
                    el.y + el.h / 2.0,
                    (el.w / 2.0).max(0.0),
                    (el.h / 2.0).max(0.0),
                )?;
                if side > 0.0 && sw >= side {
                    self.fill(&g, c)?;
                } else {
                    self.stroke(&g, c, sw, dashes)?;
                }
            }
            "line" => {
                let (sx, sy, ex, ey) = el_endpoints(el);
                let pts = [Vector2::new(sx, sy), Vector2::new(ex, ey)];
                let g = self.path_geom(&pts, false)?;
                self.stroke(&g, c, sw, dashes)?;
            }
            "arrow" => {
                let (sx, sy, ex, ey) = el_endpoints(el);
                let main = [Vector2::new(sx, sy), Vector2::new(ex, ey)];
                let g = self.path_geom(&main, false)?;
                self.stroke(&g, c, sw, dashes)?;
                // 箭头头部：沿方向向量 ±150° 两短线（len 由 sw 派生·同 Canvas head）。
                self.arrow_head(ex, ey, (ey - sy).atan2(ex - sx), c, sw, dashes)?;
                if el.double {
                    self.arrow_head(sx, sy, (sy - ey).atan2(sx - ex), c, sw, dashes)?;
                }
            }
            "pen" => {
                let pts: Vec<Vector2> = el.pts.iter().map(|p| Vector2::new(p.x, p.y)).collect();
                if pts.len() < 2 {
                    return Ok(());
                }
                // 单点降级圆点（两点距 <1.5·点击即松开的笔迹可见）
                if pts.len() == 2 && (pts[1].X - pts[0].X).hypot(pts[1].Y - pts[0].Y) < 1.5 {
                    let r = sw / 2.0;
                    let g = self.ellipse_geom(pts[0].X, pts[0].Y, r, r)?;
                    self.fill(&g, c)?;
                    return Ok(());
                }
                let g = self.path_geom(&pts, false)?;
                self.stroke(&g, c, sw, None)?; // pen 恒实线
            }
            "highlight" => match el.hl_shape.as_deref() {
                Some("ellipse") => {
                    let g = self.ellipse_geom(
                        el.x + el.w / 2.0,
                        el.y + el.h / 2.0,
                        (el.w / 2.0).max(0.0),
                        (el.h / 2.0).max(0.0),
                    )?;
                    self.fill(&g, c)?;
                }
                Some("free") => {
                    let pts: Vec<Vector2> =
                        el.pts.iter().map(|p| Vector2::new(p.x, p.y)).collect();
                    if pts.len() < 2 {
                        return Ok(());
                    }
                    if pts.len() == 2 && (pts[1].X - pts[0].X).hypot(pts[1].Y - pts[0].Y) < 1.5 {
                        let r = sw * 2.0;
                        let g = self.ellipse_geom(pts[0].X, pts[0].Y, r, r)?;
                        self.fill(&g, c)?;
                        return Ok(());
                    }
                    // 闭合多边形填充（未闭合自动末点连起点·WINDING 对齐 Canvas nonzero）
                    let g = self.path_geom(&pts, true)?;
                    self.fill(&g, c)?;
                }
                _ => {
                    // rect（默认子形状）
                    let g = self.rect_geom(el.x, el.y, el.x + el.w, el.y + el.h)?;
                    self.fill(&g, c)?;
                }
            },
            "text" => {
                // 2.3 DirectWrite 文字：复现 Canvas fillText（textAlign center +
                // textBaseline middle + 单行不换行 + 纯色无底无阴影）。布局盒 =
                // 元素外接矩形（前端 recomputeTextRect 已测量），CENTER/CENTER 使
                // 文字中心 = 矩形中心；NO_WRAP 不裁剪溢出（同 Canvas 超宽画出界）。
                // 颜色/opacity 已由公共样式处理（text 乘 opacity·同 Canvas globalAlpha）。
                if let Some(t) = &el.text {
                    if !t.is_empty() {
                        let fs = el.font_size.unwrap_or(36.0).max(1.0);
                        let tf = self.text_format(fs.round().max(1.0) as u32)?;
                        // 排版缓存（见 layout_cache 字段注释）：未变化文字免重复排版；
                        // 键含 w/h/fs——被 resize 文字每帧 miss 重建（唯一成本点）。
                        // ⚠ cloned() 先落地再 borrow_mut：match scrutinee 的 borrow()
                        // 临时生命周期延伸到 match 结束·None 分支 borrow_mut 会 panic。
                        let key = (
                            t.clone(),
                            fs.round().max(1.0) as u32,
                            el.w.max(1.0) as u32,
                            el.h.max(1.0) as u32,
                        );
                        let cached = self.layout_cache.borrow().get(&key).cloned();
                        let layout = match cached {
                            Some(l) => l,
                            None => {
                                let wide: Vec<u16> = t.encode_utf16().collect();
                                let l = self
                                    .dw
                                    .CreateTextLayout(&wide, &tf, el.w.max(1.0), el.h.max(1.0))?;
                                l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                                l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                                l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                                // 上限驱逐：超出全清重来（退化 = 无缓存·仍正确）
                                let mut cache = self.layout_cache.borrow_mut();
                                if cache.len() >= 64 {
                                    cache.clear();
                                }
                                cache.insert(key, l.clone());
                                l
                            }
                        };
                        let brush = self.ctx.CreateSolidColorBrush(&c, None)?;
                        self.ctx.DrawTextLayout(
                            Vector2::new(el.x, el.y),
                            &layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                    }
                }
            }
            // mosaic（2.2-e 块化·compose Mosaic pass）/ eraser（无持久元素）：本阶段不绘
            _ => {}
        }
        Ok(())
    }

    /// 箭头头部（Canvas head() 同构）：从 (tx,ty) 沿 ang±150° 画两短线。
    /// 头长 len 恒由描边宽派生（max(12,sw×5)·与 render.ts arrow 同源），无需外传。
    unsafe fn arrow_head(
        &self,
        tx: f32,
        ty: f32,
        ang: f32,
        c: D2D1_COLOR_F,
        sw: f32,
        dashes: Option<&[f32]>,
    ) -> Result<()> {
        let len = (sw * 5.0).max(12.0);
        for off in [-1.0, 1.0] {
            let a = ang + off * (std::f32::consts::PI * 5.0 / 6.0);
            let pts = [
                Vector2::new(tx, ty),
                Vector2::new(tx + len * a.cos(), ty + len * a.sin()),
            ];
            let g = self.path_geom(&pts, false)?;
            self.stroke(&g, c, sw, dashes)?;
        }
        Ok(())
    }

    /// 选中/悬停高亮光晕（2.2-d·render.ts `renderShapeHalo` 的 6 图形工具子集）：
    /// 本色半透明沿轮廓外扩（rectangle/ellipse/line/arrow/pen = `sw+7`·highlight 固定
    /// `7`px），圆头圆角**实线**（光晕恒实线·不随 dashed），绘于本体下方垫底。颜色经
    /// `halo_color`（hexA 语义：仅 #RRGGBB 用本色·其余含 highlight 的 rgba() 回退草木绿·
    /// alpha = 传入强度），再乘元素亮度（④ 2026-11-08 用户裁定：亮度>1 时光晕若按
    /// 1 倍盖层相对更亮的本体成「高暗」失去提示效果；SDR 屏/SDR 预览域由既有
    /// compose Over·Tex_Final·PSMain 等比封顶自动钳回，仅 HDR 域生效，显示域分叉
    /// 不在此判）。单点降级：pen 圆点半径 `(sw+7)/2`、free 高亮 `(sw×4+7)/2`（同
    /// Canvas）。**text/mosaic 光晕留 Canvas**（本体未迁·须与其本体同层保 z 序），本方法
    /// 对其 no-op；renderSelection 选中框（仅 text/mosaic·依赖 dispScale 屏幕反补偿）不在
    /// 此迁移，随 text(2.3)/mosaic(2.2-e) 本体一并迁。
    unsafe fn render_halo(
        &self,
        el: &AnnoEl,
        alpha: f32,
        domain: HaloDomain,
    ) -> Result<()> {
        let mut legacy = halo_color(&el.color, alpha);
        // ④ 光晕随元素亮度（与本体 render_el 同 clamp 口径 0.1~4.0·alpha 不乘，
        // 光晕强度 0.45/0.3 语义不变）：HDR/raw 域（Legacy）允许 >1.0 跟得上
        // 更亮的本体（保持 HDR 预览原观感）。
        let b = el.brightness.clamp(0.1, 4.0);
        legacy.r *= b;
        legacy.g *= b;
        legacy.b *= b;
        // D37-c：SDR 归一域的墨色 = **映射后的本体颜色**——与 render_el 本体同源
        // （CSS 色 → 线性 scRGB × brightness），再套与 compose/显示 PS 相同的
        // SDR 等比保色相封顶；alpha 只作光晕强度（不从本体取 opacity/颜色 alpha）。
        // 光晕层在显示 PS 的域映射（封顶/增益）之后叠加，故不再需要封顶前放大。
        let mut mapped = css_color_to_scrgb(&el.color);
        mapped.r *= b;
        mapped.g *= b;
        mapped.b *= b;
        mapped = sdr_cap_straight_ink(mapped);
        mapped.a = alpha;
        let sw = el.stroke_width.max(0.0);
        // highlight 固定 7px（无描边概念）；其余沿轮廓外扩 sw+7（同 Canvas lineWidth）
        let lw = if el.kind == "highlight" { 7.0 } else { sw + 7.0 };
        // D54：光晕只画「本体之外的一圈」——先构建外扩后的光晕填充几何，再排除本体
        // 覆盖几何（描边本体 = Widen(sw)/填充本体 = 本体几何本身），得到环带几何。
        // 原实现直接把宽描边盖在本体上：选中/悬停时本体被光晕色叠涂——HDR 预览本体
        // 被压暗（opaque ×0.70）、半透明本体被整体拉向未混合墨色（发灰偏暗），且违背
        // 「光晕沿轮廓外扩一圈、垫于本体下方」的原始语义（Canvas renderShapeHalo）。
        // 环带颜色/域策略（D37-c：Legacy 墨色 / 映射后本体色 / 逐区域）保持不变。
        // 几何构建（同原分派；single=true 仅单点 pen/free 降级圆）。
        let (halo_fill, body_fill): (ID2D1Geometry, Option<ID2D1Geometry>) =
            match el.kind.as_str() {
                "rectangle" => {
                    let g: ID2D1Geometry =
                        self.rect_geom(el.x, el.y, el.x + el.w, el.y + el.h)?.cast()?;
                    let side = el.w.min(el.h);
                    let body = if side > 0.0 && sw >= side {
                        Some(g.clone()) // 粗细极限：本体为矩形填充
                    } else if sw > 0.0 {
                        Some(self.widen_fill(&g, sw)?.cast()?)
                    } else {
                        None
                    };
                    (self.widen_fill(&g, lw)?.cast()?, body)
                }
                "ellipse" => {
                    let g: ID2D1Geometry = self
                        .ellipse_geom(
                            el.x + el.w / 2.0,
                            el.y + el.h / 2.0,
                            (el.w / 2.0).max(0.0),
                            (el.h / 2.0).max(0.0),
                        )?
                        .cast()?;
                    let side = el.w.min(el.h);
                    let body = if side > 0.0 && sw >= side {
                        Some(g.clone())
                    } else if sw > 0.0 {
                        Some(self.widen_fill(&g, sw)?.cast()?)
                    } else {
                        None
                    };
                    (self.widen_fill(&g, lw)?.cast()?, body)
                }
                "line" | "arrow" => {
                    // 光晕只描主线（无箭头头部·同 Canvas renderShapeHalo line/arrow 分支）
                    let (sx, sy, ex, ey) = el_endpoints(el);
                    let pts = [Vector2::new(sx, sy), Vector2::new(ex, ey)];
                    let g: ID2D1Geometry = self.path_geom(&pts, false)?.cast()?;
                    let body = if sw > 0.0 {
                        Some(self.widen_fill(&g, sw)?.cast()?)
                    } else {
                        None
                    };
                    (self.widen_fill(&g, lw)?.cast()?, body)
                }
                "pen" => {
                    let pts: Vec<Vector2> =
                        el.pts.iter().map(|p| Vector2::new(p.x, p.y)).collect();
                    if pts.len() < 2 {
                        return Ok(());
                    }
                    if pts.len() == 2 && (pts[1].X - pts[0].X).hypot(pts[1].Y - pts[0].Y) < 1.5 {
                        // 单点降级：光晕 = 外圆环（半径 (sw+7)/2 减去本体圆 sw/2）
                        let r_halo = (sw + 7.0) / 2.0;
                        let halo: ID2D1Geometry =
                            self.ellipse_geom(pts[0].X, pts[0].Y, r_halo, r_halo)?.cast()?;
                        let body = if sw > 0.0 {
                            let r_body = sw / 2.0;
                            Some(
                                self.ellipse_geom(pts[0].X, pts[0].Y, r_body, r_body)?
                                    .cast()?,
                            )
                        } else {
                            None
                        };
                        (halo, body)
                    } else {
                        let g: ID2D1Geometry = self.path_geom(&pts, false)?.cast()?;
                        let body = if sw > 0.0 {
                            Some(self.widen_fill(&g, sw)?.cast()?)
                        } else {
                            None
                        };
                        (self.widen_fill(&g, lw)?.cast()?, body)
                    }
                }
                "highlight" => match el.hl_shape.as_deref() {
                    Some("ellipse") => {
                        let g: ID2D1Geometry = self
                            .ellipse_geom(
                                el.x + el.w / 2.0,
                                el.y + el.h / 2.0,
                                (el.w / 2.0).max(0.0),
                                (el.h / 2.0).max(0.0),
                            )?
                            .cast()?;
                        (self.widen_fill(&g, 7.0)?.cast()?, Some(g))
                    }
                    Some("free") => {
                        let pts: Vec<Vector2> =
                            el.pts.iter().map(|p| Vector2::new(p.x, p.y)).collect();
                        if pts.len() < 2 {
                            return Ok(());
                        }
                        if pts.len() == 2
                            && (pts[1].X - pts[0].X).hypot(pts[1].Y - pts[0].Y) < 1.5
                        {
                            let r_halo = (sw * 4.0 + 7.0) / 2.0;
                            let halo: ID2D1Geometry = self
                                .ellipse_geom(pts[0].X, pts[0].Y, r_halo, r_halo)?
                                .cast()?;
                            let r_body = sw * 2.0;
                            let body = if r_body > 0.0 {
                                Some(
                                    self.ellipse_geom(pts[0].X, pts[0].Y, r_body, r_body)?
                                        .cast()?,
                                )
                            } else {
                                None
                            };
                            (halo, body)
                        } else {
                            // 闭合轮廓描边（与本体自动闭合填充语义一致·Canvas closePath+stroke）
                            let g: ID2D1Geometry = self.path_geom(&pts, true)?.cast()?;
                            (self.widen_fill(&g, 7.0)?.cast()?, Some(g))
                        }
                    }
                    _ => {
                        let g: ID2D1Geometry =
                            self.rect_geom(el.x, el.y, el.x + el.w, el.y + el.h)?.cast()?;
                        (self.widen_fill(&g, 7.0)?.cast()?, Some(g))
                    }
                },
                // text/mosaic 无本体光晕（r11 裁定：框+光晕叠加杂乱·选中反馈=虚线框·
                // 前端 haloKind 排除二者——render_ui_overlay 对 text/mosaic selected 已画
                // 虚线框）；eraser 无持久元素
                _ => return Ok(()),
            };
        // 环带 = 光晕外扩几何 − 本体几何（本体不被选中/悬停态改变；半透明本体保持原透明度）
        let ring: ID2D1Geometry = match &body_fill {
            Some(b) => self.exclude_fill(&halo_fill, b)?.cast()?,
            None => halo_fill.clone(),
        };
        match domain {
            HaloDomain::Legacy => self.fill(&ring, legacy),
            HaloDomain::Mapped => self.fill(&ring, mapped),
            HaloDomain::Regions { sdr_rects } => {
                // 包围盒 = 外扩光晕几何 bounds（已含描边半宽）外扩 1px AA，
                // 钳在 Tex_Final 纹理内——裁剪只在光晕实际覆盖区生效。
                let gb = halo_fill.GetBounds(None)?;
                let pad = 1.0;
                let bounds = [
                    (gb.left - pad).max(0.0),
                    (gb.top - pad).max(0.0),
                    (gb.right + pad).min(self.w as f32),
                    (gb.bottom + pad).min(self.h as f32),
                ];
                let (sdr_clips, hdr_clips) = halo_region_clips(bounds, &sdr_rects);
                // HDR/raw 区 Legacy 墨色 + SDR 区映射后本体色，各按整数像素裁剪互不重叠。
                for (clips, color) in [(hdr_clips, legacy), (sdr_clips, mapped)] {
                    for r in clips {
                        let rect = D2D_RECT_F {
                            left: r[0],
                            top: r[1],
                            right: r[2],
                            bottom: r[3],
                        };
                        self.ctx
                            .PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_ALIASED);
                        let res = self.fill(&ring, color);
                        self.ctx.PopAxisAlignedClip();
                        res?;
                    }
                }
                Ok(())
            }
        }
    }

    /// D54：把几何按给定宽度「拓宽」成填充几何（Widen）——描边本体/光晕环带的
    /// 共同构造基元（圆头圆角走 solid_stroke，与 DrawGeometry 同参数）。
    unsafe fn widen_fill(&self, geom: &ID2D1Geometry, width: f32) -> Result<ID2D1PathGeometry> {
        let out = self.factory.CreatePathGeometry()?;
        let sink = out.Open()?;
        let simplified: ID2D1SimplifiedGeometrySink = sink.cast()?;
        geom.Widen(width.max(0.01), &self.solid_stroke, None, 0.25, &simplified)?;
        sink.Close()?;
        Ok(out)
    }

    /// D54：几何差集（a − b）→ 路径几何（光晕外扩带排除本体覆盖区）。
    unsafe fn exclude_fill(
        &self,
        halo: &ID2D1Geometry,
        body: &ID2D1Geometry,
    ) -> Result<ID2D1PathGeometry> {
        let out = self.factory.CreatePathGeometry()?;
        let sink = out.Open()?;
        let simplified: ID2D1SimplifiedGeometrySink = sink.cast()?;
        halo.CombineWithGeometry(
            body,
            D2D1_COMBINE_MODE_EXCLUDE,
            None,
            0.25,
            &simplified,
        )?;
        sink.Close()?;
        Ok(out)
    }

    // ============================== UI 覆盖 Pass（决策 #12 · Slice 3） ==============================

    /// UI 覆盖 Pass 靶切换：对外部 FP16 RT|SRV 纹理（compose Tex_Final）包 D2D1
    /// bitmap 并 SetTarget + BeginDraw——直绘叠在内容层之上（永久置顶）。构建范式
    /// 与 new() 同（scRGB color context + TARGET 选项·见构造段）。配对的
    /// `end_ui_overlay` 必须随后调用（恢复自有靶 + 释放临时 bitmap·防下帧 render_els
    /// 画错靶）。**不清靶**（清即擦内容层·查证门③ compose_reverse_overlay_smoke 已证
    /// D3D11 输出→D2D1 不 clear 叠绘两层都在）。
    pub unsafe fn begin_ui_overlay(&self, tex: &ID3D11Texture2D) -> Result<()> {
        let color_ctx = self.ctx.CreateColorContext(D2D1_COLOR_SPACE_SCRGB, None)?;
        let dxgi_surface: IDXGISurface = tex.cast()?;
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(Some(color_ctx)),
        };
        let bitmap = self
            .ctx
            .CreateBitmapFromDxgiSurface(&dxgi_surface, Some(&bmp_props))?;
        *self.ui_target.borrow_mut() = Some(bitmap);
        {
            let guard = self.ui_target.borrow();
            self.ctx.SetTarget(guard.as_ref().unwrap());
        }
        self.ctx.BeginDraw();
        Ok(())
    }

    /// UI 覆盖 Pass 收尾：EndDraw 提交 → SetTarget 回自有靶（防靶状态残留致下帧
    /// render_els 画错位）→ 释放临时外部 bitmap。
    pub unsafe fn end_ui_overlay(&self) -> Result<()> {
        let r = self.ctx.EndDraw(None, None);
        self.ctx.SetTarget(&self.target);
        *self.ui_target.borrow_mut() = None;
        r
    }

    /// D37-c：UI 光晕层渲染（**独立 UI 纹理**，由显示 PS 在内容映射之后叠加）——
    /// 在 begin_ui_overlay/end_ui_overlay 之间调用（靶 = compose 的 halo 纹理）。
    /// 仅绘图形 selected 光晕（0.45）/ hover 淡光晕（0.3），复用 `render_halo`
    /// 的几何与域策略（text/mosaic no-op·同前端 haloKind 排除）；光晕不进入
    /// Tex_Final，故不参与 SDR 封顶 / 显示增益。
    pub unsafe fn render_halo_overlay(
        &self,
        els: &[AnnoEl],
        selected: Option<i64>,
        hover: Option<i64>,
        halo: HaloDomain,
    ) -> Result<()> {
        for el in els {
            let halo_alpha = if Some(el.id) == selected {
                Some(0.45)
            } else if Some(el.id) == hover {
                Some(0.3)
            } else {
                None
            };
            if let Some(a) = halo_alpha {
                if let Err(e) = self.render_halo(el, a, halo) {
                    crate::nlog_warn!(
                        "[anno-d2d] ⚠ UI 光晕渲染失败 kind={} id={}：{e:?}",
                        el.kind,
                        el.id
                    );
                }
            }
        }
        Ok(())
    }

    /// UI 覆盖层渲染（决策 #12·compose 末步直绘 Tex_Final·永久置顶·不参与内容
    /// Z-order）：在 begin_ui_overlay/end_ui_overlay 之间调用。内容：① text/mosaic
    /// selected 草绿虚线框（renderSelection r12·无控制点·整条虚线即 resize 热区）；
    /// ② 2.3 文字输入光标（caret·闪烁竖线 #8FA36B——前端 500ms toggle 下发驱动）；
    /// ③ 2.5 橡皮擦指示器（空心圆环·Canvas renderEraserCursor 迁入）。图形
    /// selected/hover 光晕已由 `render_halo_overlay` 移出（D37-c·独立映射后 UI 层）。
    /// `disp_scale` = 前端 dispScale（画布显示宽/物理宽·内含 zoom/dpr/自适应缩放合成
    /// 效果）——线宽/虚线/pad 全按 renderSelection 同公式「基础 / disp_scale」
    /// 反补偿·缩放时屏幕观感恒定。单元素失败不中断整批（降级可观测·同 render_els）。
    pub unsafe fn render_ui_overlay(
        &self,
        els: &[AnnoEl],
        selected: Option<i64>,
        disp_scale: f32,
        caret: Option<CaretRect>,
        eraser: Option<EraserRing>,
    ) -> Result<()> {
        for el in els {
            // ① 虚线框（renderSelection r12：仅 text/mosaic selected·无控制点）
            if Some(el.id) == selected && (el.kind == "text" || el.kind == "mosaic") {
                if let Err(e) = self.render_selection_frame(el, disp_scale) {
                    crate::nlog_warn!(
                        "[anno-d2d] ⚠ UI 虚线框渲染失败 kind={} id={}：{e:?}",
                        el.kind,
                        el.id
                    );
                }
            }
        }
        // ② 2.3 文字输入光标：颜色跟样式面板文字色（caret.color·缺省草绿）+ 闪烁
        // 相位 alpha（平滑波形·前端 30ms tick 驱动）。UI 靶 PREMULTIPLIED——rgb 须
        // 预乘 alpha（半透明闪烁光标正确合成；alpha=1 时乘 1 无影响）。
        if let Some(c) = caret {
            let mut col = css_color_to_scrgb(&c.color);
            // 2.4 亮度：光标与当前文字同乘（跟文字色同亮度·WYSIWYG）；再乘闪烁
            // 相位 alpha（UI 靶 PREMULTIPLIED——rgb 须预乘 alpha·半透明闪烁光标
            // 正确合成；alpha=1 时乘 1 无影响）。
            let b = c.brightness.clamp(0.1, 4.0);
            col.r *= b;
            col.g *= b;
            col.b *= b;
            let a = c.alpha.clamp(0.0, 1.0);
            col.r *= a;
            col.g *= a;
            col.b *= a;
            col.a = a;
            let g = self.rect_geom(c.x, c.y, c.x + c.w.max(0.5), c.y + c.h.max(1.0))?;
            self.fill(&g, col)?;
        }
        // ③ 2.5 橡皮擦指示器（Canvas renderEraserCursor 迁入·2026-10-19）：白环
        // 0.95 宽 2/s + 暗影两层同心描边（dark1 宽 8/s α0.30、dark2 宽 4.5/s
        // α0.45·外虚内实衰减）——Canvas shadowColor rgba(0,0,0,0.6) shadowBlur
        // 4/s 的纯描边近似（非逐像素一致·交互指示器非内容·导出 None 跳过）。
        // s=disp_scale 反补偿：指示器屏幕尺寸恒定（橡皮擦绝对大小不随视图缩放）。
        // UI 靶 PREMULTIPLIED——白 rgb 须预乘 alpha（同 caret）。
        if let Some(e) = eraser {
            let s = disp_scale.max(0.05);
            let r = e.radius.max(1.0);
            let g = self.ellipse_geom(e.x, e.y, r, r)?;
            let dark1 = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.30,
            };
            self.stroke(&g, dark1, 8.0 / s, None)?;
            let dark2 = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.45,
            };
            self.stroke(&g, dark2, 4.5 / s, None)?;
            let white = D2D1_COLOR_F {
                r: 0.95,
                g: 0.95,
                b: 0.95,
                a: 0.95,
            };
            self.stroke(&g, white, 2.0 / s, None)?;
        }
        Ok(())
    }

    /// 选中虚线框（render.ts renderSelection r12 逐字迁移·仅 text/mosaic）：外扩
    /// `pad=2/s` 后两层描边——先暗色包边 `rgba(0,0,0,0.25)` 实线 `3/s`、再草绿
    /// `#8FA36B` 虚线 `[6/s,4/s]` 宽 `2/s`（s=disp_scale·反补偿同 Canvas）。r12
    /// 用户裁定：无控制点圆点——整条虚线边框带即 resize 热区（hitShapeEdge）。
    unsafe fn render_selection_frame(&self, el: &AnnoEl, s: f32) -> Result<()> {
        let s = s.max(0.05); // 同前端 dispScale 下限（useAnnoCore annoCanvasDispScale）
        // 0.25px 网格量化（2026-10-19）：disp_scale 尾位微抖 → dash/线宽每帧微变 →
        // 虚线沿路径相位累积漂移——量化后同帧参数完全一致·AA 采样相位锁定。
        let q = |v: f32| (v * 4.0).round() / 4.0;
        let pad = q(2.0 / s);
        let l = el.x - pad;
        let t = el.y - pad;
        let r = el.x + el.w + pad;
        let b = el.y + el.h + pad;
        // 暗色包边（Canvas rgba(0,0,0,0.25) 非预乘 → PREMULTIPLIED 域黑色分量不变；
        // 实线·整框一笔·无 dash 相位概念）
        let g = self.rect_geom(l, t, r, b)?;
        let dark = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.25,
        };
        self.stroke(&g, dark, q(3.0 / s), None)?;
        // 草绿虚线（dash 值全 >0 有限·stroke() 内兜底校验退化实线）。
        // 2026-10-19 用户反馈「resize 调整时虚线抽搐」：整框几何的 dash 沿周长
        // 连续排——resize 时 w/h 每帧变 → 非起点边相位每帧漂移（起点侧稳定、
        // 远侧蠕动）；改 4 边各自独立几何描边，dash 从各边固定角排——拖动中
        // 锚点边相位恒定、仅末端随长度截断，虚线静态跟手（前端 renderSelection
        // 同构 4 次独立 stroke·两端逐像素一致）。
        let green = css_color_to_scrgb("#8FA36B");
        let w_q = q(2.0 / s);
        // dash [4/s, 3/s]（2026-10-19 密度收口：由 [6,4] 加密——用户反馈「绿色
        // 框再稍微密一些」·与前端 renderSelection 同参·两端逐像素一致）
        let dash: [f32; 2] = [q(4.0 / s), q(3.0 / s)];
        for (x1, y1, x2, y2) in [(l, t, r, t), (l, b, r, b), (l, t, l, b), (r, t, r, b)] {
            let e = self.path_geom(&[Vector2::new(x1, y1), Vector2::new(x2, y2)], false)?;
            self.stroke(&e, green, w_q, Some(&dash))?;
        }
        Ok(())
    }

    /// 调试读回：靶纹理 (x,y) 像素 FP16 → f32 线性 scRGB (r,g,b,a)。
    /// 供 smoke test 与实机诊断（1×1 staging 拷贝 + Map，与 run_composite DIAG 同法）。
    #[cfg(test)]
    pub unsafe fn read_pixel(&self, x: u32, y: u32) -> Option<(f32, f32, f32, f32)> {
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
        self.device
            .CreateTexture2D(&desc, None, Some(&mut st))
            .ok()?;
        let st = st?;
        let bx = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + 1,
            bottom: y + 1,
            back: 1,
        };
        self.d3d_ctx.CopySubresourceRegion(
            &st,
            0,
            0,
            0,
            0,
            &self.tex,
            0,
            Some(&bx as *const D3D11_BOX),
        );
        let res: ID3D11Resource = st.cast().ok()?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.d3d_ctx
            .Map(&res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .ok()?;
        let p = mapped.pData as *const u16;
        let bits = (p.read(), p.add(1).read(), p.add(2).read(), p.add(3).read());
        self.d3d_ctx.Unmap(&res, 0);
        let f = |b: u16| half::f16::from_bits(b).to_f32();
        Some((f(bits.0), f(bits.1), f(bits.2), f(bits.3)))
    }
}

// ============================== 测试 ==============================

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HMODULE;

    /// sRGB→线性 scRGB 转换护栏：#8FA36B 须与 PSMain NAHIDA_LIN 常量逐分对齐
    /// （纯 CPU·无 GPU 依赖·进常规套件）。
    #[test]
    fn css_color_scrgb_matches_nahida_lin() {
        let c = css_color_to_scrgb("#8FA36B");
        assert!((c.r - 0.275).abs() < 0.01, "R={} 期望≈0.275", c.r);
        assert!((c.g - 0.366).abs() < 0.01, "G={} 期望≈0.366", c.g);
        assert!((c.b - 0.147).abs() < 0.01, "B={} 期望≈0.147", c.b);
        assert!((c.a - 1.0).abs() < 1e-6, "A={} 期望 1.0", c.a);
        // rgba() 带 alpha：alpha 原样、RGB 走 gamma
        let h = css_color_to_scrgb("rgba(255, 210, 77, 0.32)");
        assert!((h.a - 0.32).abs() < 1e-6, "alpha={} 期望 0.32", h.a);
        assert!(h.r > 0.99, "R={} 期望≈1.0（255 线性）", h.r);
        // 非法 → 可观测洋红
        let bad = css_color_to_scrgb("not-a-color");
        assert!((bad.r - 1.0).abs() < 1e-6 && bad.g < 1e-6 && (bad.b - 1.0).abs() < 1e-6);
    }

    /// D2D1 FP16 scRGB 设备链端到端护栏（**需 GPU·手动跑**：
    /// `cargo test -- --ignored d2d_fp16_chain_smoke`）。验证：设备链构建 → SetTarget
    /// FP16 靶 → FillGeometry 矩形 → 读回中心像素 = 线性 scRGB 绿（证明 FP16 靶真
    /// 承接 D2D1 绘制且色彩空间正确·2.2 全线地基）。#[ignore] 防无 GPU 环境红套件。
    #[test]
    #[ignore]
    fn d2d_fp16_chain_smoke() {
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
            let d3dctx = d3dctx.unwrap();

            let at =
                AnnoTarget::new(&device, &d3dctx, 64, 64).expect("AnnoTarget::new 失败（D2D1 FP16 链）");
            assert!(
                at.ctx
                    .IsBufferPrecisionSupported(D2D1_BUFFER_PRECISION_16BPC_FLOAT)
                    .as_bool(),
                "16BPC_FLOAT 不受支持"
            );

            at.begin();
            at.clear_transparent();
            let g = at.rect_geom(16.0, 16.0, 48.0, 48.0).expect("rect_geom");
            at.fill(&g, css_color_to_scrgb("#8FA36B")).expect("fill");
            at.end().expect("EndDraw");

            // 中心像素 = 线性 scRGB 绿（预乘 alpha=1）；矩形外应透明
            let px = at.read_pixel(32, 32).expect("read_pixel(32,32)");
            assert!((px.0 - 0.275).abs() < 0.02, "R={} 期望≈0.275", px.0);
            assert!((px.1 - 0.366).abs() < 0.02, "G={} 期望≈0.366", px.1);
            assert!((px.2 - 0.147).abs() < 0.02, "B={} 期望≈0.147", px.2);
            assert!((px.3 - 1.0).abs() < 0.02, "A={} 期望≈1.0", px.3);
            let out = at.read_pixel(4, 4).expect("read_pixel(4,4)");
            assert!(out.3.abs() < 0.02, "矩形外 alpha={} 期望≈0", out.3);
        }
    }

    /// D2D1 **stroke（DrawGeometry）** 路径护栏（**需 GPU·手动跑**：
    /// `cargo test -- --ignored d2d_stroke_chain_smoke`）。fill 已由
    /// `d2d_fp16_chain_smoke` 覆盖；stroke 是 rectangle/ellipse/line/arrow/pen
    /// 五工具本体的唯一渲染路径，也是 2.2-c「6 工具消失」回归的关键未覆盖面。
    /// 验证：矩形轮廓描边（sw=3·同 DEFAULT_STYLE）真把边缘像素写入 FP16 靶，
    /// 且内部（仅描边无填充）保持透明。#[ignore] 防无 GPU 环境红套件。
    #[test]
    #[ignore]
    fn d2d_stroke_chain_smoke() {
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
            let d3dctx = d3dctx.unwrap();
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            at.begin();
            at.clear_transparent();
            // 矩形轮廓描边（sw=3）：居中描边落 left=16 边界 ±1.5px
            let g = at.rect_geom(16.0, 16.0, 48.0, 48.0).expect("rect_geom");
            at.stroke(&g, css_color_to_scrgb("#8FA36B"), 3.0, None)
                .expect("stroke");
            at.end().expect("EndDraw");

            // 左边缘中点 (16,32)：描边本体，须有色（alpha≈1·G≈0.366 线性绿）
            let edge = at.read_pixel(16, 32).expect("read_pixel(16,32)");
            assert!(
                edge.3 > 0.5,
                "描边边缘 alpha={} 期望 >0.5（stroke 未写入靶=DrawGeometry 失效？）",
                edge.3
            );
            assert!(
                (edge.1 - 0.366).abs() < 0.06,
                "描边边缘 G={} 期望≈0.366",
                edge.1
            );
            // 矩形中心 (32,32)：仅描边无填充，须透明
            let center = at.read_pixel(32, 32).expect("read_pixel(32,32)");
            assert!(
                center.3 < 0.05,
                "矩形中心 alpha={} 期望≈0（描边不应填充内部）",
                center.3
            );
        }
    }

    /// AnnoEl serde 契约护栏（纯 CPU·进常规套件）：前端 emit 的 JSON
    /// （camelCase·newEl 结构·含缺省字段）须正确映射到 Rust snake_case 字段。
    /// 2.2-c「6 工具消失」若因字段名错配，stroke_width 等会落 default(0)→
    /// DrawGeometry 宽 0 = 什么都不画，此测试即拦截（rect/highlight/pen 三类）。
    #[test]
    fn anno_el_deserializes_frontend_json() {
        // rectangle draft（newEl 结构：仅 common 字段，无 sx/pts/text/hlShape）
        let rect: AnnoEl = serde_json::from_str(
            r##"{"id":7,"kind":"rectangle","x":100,"y":80,"w":200,"h":150,"color":"#8FA36B","strokeWidth":3,"opacity":1,"dashed":false}"##,
        )
        .expect("rect 反序列化失败");
        assert_eq!(rect.kind, "rectangle");
        assert!(
            (rect.stroke_width - 3.0).abs() < 1e-6,
            "strokeWidth→stroke_width 映射错：{}",
            rect.stroke_width
        );
        assert!((rect.w - 200.0).abs() < 1e-6 && (rect.h - 150.0).abs() < 1e-6);
        assert!(
            rect.sx.is_none() && rect.pts.is_empty(),
            "缺省 Option/Vec 字段应为 None/空"
        );
        assert!((rect.opacity - 1.0).abs() < 1e-6);
        assert!((rect.brightness - 1.0).abs() < 1e-6, "brightness 缺省应 1.0");
        // highlight（hlShape→hl_shape·color 带 alpha）
        let hl: AnnoEl = serde_json::from_str(
            r##"{"id":8,"kind":"highlight","x":10,"y":10,"w":50,"h":40,"color":"rgba(255,210,77,0.32)","strokeWidth":3,"opacity":1,"hlShape":"rect"}"##,
        )
        .expect("highlight 反序列化失败");
        assert_eq!(
            hl.hl_shape.as_deref(),
            Some("rect"),
            "hlShape→hl_shape 映射错"
        );
        // pen（pts 数组 + 两点）
        let pen: AnnoEl = serde_json::from_str(
            r##"{"id":9,"kind":"pen","x":0,"y":0,"w":20,"h":20,"color":"#8FA36B","strokeWidth":3,"opacity":1,"pts":[{"x":1,"y":2},{"x":3,"y":4}]}"##,
        )
        .expect("pen 反序列化失败");
        assert_eq!(pen.pts.len(), 2, "pts 数组映射错");
        assert!((pen.pts[1].x - 3.0).abs() < 1e-6 && (pen.pts[1].y - 4.0).abs() < 1e-6);
        // line（sx/sy/ex/ey 两端点）
        let line: AnnoEl = serde_json::from_str(
            r##"{"id":10,"kind":"line","x":0,"y":0,"w":30,"h":40,"color":"#8FA36B","strokeWidth":3,"opacity":1,"sx":0,"sy":0,"ex":30,"ey":40}"##,
        )
        .expect("line 反序列化失败");
        assert_eq!(line.ex, Some(30.0), "ex 两端点映射错");
    }

    /// render_els **端到端生产路径**护栏（**需 GPU·手动跑**：
    /// `cargo test -- --ignored anno_render_els_from_frontend_json`）。前述测试分别
    /// 覆盖原语（stroke/fill）与 serde，但**没有一个走真实生产入口**
    /// render_els(&[反序列化 AnnoEl])——即 handle_cmd(Cmd::Anno) 唯一调用点。本测试
    /// 闭合「前端 JSON → serde → render_el 分派 → stroke → 靶内容」胶水链：2.2-c
    /// 「6 工具消失」若因 render_el 分派/字段消费有 bug（原语与 serde 各自正确但
    /// 组合失效），此测试即拦截。矩形顶边须有色、中心须透明。
    #[test]
    #[ignore]
    fn anno_render_els_from_frontend_json() {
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
            let d3dctx = d3dctx.unwrap();
            let at = AnnoTarget::new(&device, &d3dctx, 256, 256)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // 前端 emit 的矩形 JSON（newEl 结构·camelCase·strokeWidth=3）→ 反序列化
            let rect: AnnoEl = serde_json::from_str(
                r##"{"id":7,"kind":"rectangle","x":40,"y":40,"w":120,"h":90,"color":"#8FA36B","strokeWidth":3,"opacity":1,"dashed":false}"##,
            )
            .expect("rect 反序列化失败");

            // 真实生产入口：handle_cmd(Cmd::Anno) 唯一调用 render_els（内部 begin→清→draw→end）
            at.render_els(&[rect], None, None).expect("render_els 失败");

            // 顶边中点 (100,40)：描边本体（居中 ±1.5px），须有色（alpha≈1·G≈0.366 线性绿）
            let top = at.read_pixel(100, 40).expect("read_pixel(100,40)");
            assert!(
                top.3 > 0.5,
                "render_els 后矩形顶边 alpha={} 期望 >0.5（render_el 分派/stroke 消费字段失效？）",
                top.3
            );
            assert!(
                (top.1 - 0.366).abs() < 0.06,
                "render_els 后矩形顶边 G={} 期望≈0.366",
                top.1
            );
            // 矩形中心 (100,85)：仅描边无填充，须透明
            let center = at.read_pixel(100, 85).expect("read_pixel(100,85)");
            assert!(
                center.3 < 0.05,
                "render_els 后矩形中心 alpha={} 期望≈0（描边不应填充内部）",
                center.3
            );
        }
    }

    /// render_els **虚线路径**护栏（**需 GPU·手动跑**：
    /// `cargo test -- --ignored anno_dashed_rect_stroke_style_smoke`）。既有 GPU 测试
    /// 全部 `dashed:false`（走 solid_stroke），**从未覆盖自定义 dash 数组 →
    /// CreateStrokeStyle 路径**——正是「虚线矩形有概率消失」漏网根因：dash 数组配
    /// 预定义 `D2D1_DASH_STYLE_DASH`（而非 `CUSTOM`）→ CreateStrokeStyle 返回
    /// E_INVALIDARG(0x80070057) → render_el 失败被 render_els 吞成 warn（不返回 Err）
    /// → begin 后已 clear_transparent → 矩形消失。本测试用 `dashed:true` 矩形走真实
    /// 生产入口，验顶边**既有有色像素**（描边成功·未消失）**又有透明间隙**（确为虚线·
    /// CUSTOM 生效未退化实线）。stroke() 若回退预定义 dashStyle、或 custom_dash 过滤
    /// 误杀合法 dash，此测试即拦截。
    #[test]
    #[ignore]
    fn anno_dashed_rect_stroke_style_smoke() {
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
            let d3dctx = d3dctx.unwrap();
            let at = AnnoTarget::new(&device, &d3dctx, 256, 256)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // dashed:true 矩形（余字段同 anno_render_els_from_frontend_json）——唯一走
            // 自定义 dash → CreateStrokeStyle(CUSTOM) 的生产路径。
            let rect: AnnoEl = serde_json::from_str(
                r##"{"id":7,"kind":"rectangle","x":40,"y":40,"w":120,"h":90,"color":"#8FA36B","strokeWidth":3,"opacity":1,"dashed":true}"##,
            )
            .expect("rect 反序列化失败");
            assert!(rect.dashed, "dashed 字段应反序列化为 true");

            // render_els 对单元素失败吞成 warn（不返回 Err）→ 不能靠 expect 捕获
            // E_INVALIDARG，必须验靶内容：修复前 body 描边失败、clear 后顶边全透明。
            at.render_els(&[rect], None, None).expect("render_els 失败");

            // 沿顶边（y=40·描边居中 ±1.5px）以 2px 步长采样：dash=[7.5,5.4]、圆头
            // dashCap 使视觉 on≈10.5 / gap≈2.4（周期 12.9）；2px 步长 < 2.4px 间隙 →
            // 采样窗内每个间隙必命中至少一点，故 on / gap 两类像素都必然出现。
            let (mut on, mut samples) = (0u32, 0u32);
            let mut first_on_g: Option<f32> = None;
            let mut x = 44u32;
            while x <= 100 {
                let p = at.read_pixel(x, 40).expect("read_pixel 顶边");
                samples += 1;
                if p.3 > 0.5 {
                    on += 1;
                    if first_on_g.is_none() {
                        first_on_g = Some(p.1);
                    }
                }
                x += 2;
            }
            assert!(
                on >= 1,
                "虚线矩形顶边 {} 采样全透明（on=0）——dashed 描边失败：CreateStrokeStyle \
                 回退预定义 dashStyle 配自定义数组触发 E_INVALIDARG（矩形消失回归）",
                samples
            );
            assert!(
                on < samples,
                "虚线矩形顶边 {} 采样全有色（on={}）——无虚线间隙，dashed 退化为实线\
                 （custom_dash 过滤误杀 / 未走 CUSTOM 分支）",
                samples,
                on
            );
            // 有色像素须为本色草木绿（线性 G≈0.366·同 solid 测试）——确认画的是本体。
            if let Some(g) = first_on_g {
                assert!(
                    (g - 0.366).abs() < 0.06,
                    "虚线矩形顶边 G={} 期望≈0.366（草木绿本色）",
                    g
                );
            }
        }
    }

    /// **2.4 亮度 >1 scRGB 值保留探针**（需 GPU·手动跑：
    /// `cargo test -- --ignored anno_brightness_scrgb_gt1_smoke`）：用户报「高亮度橙色
    /// 标注变黄绿·越亮越绿」——嫌疑链最上游一环：D2D1 在 scRGB FP16 预乘靶上画
    /// straight >1.0 的 HDR 色（brightness=4.0 橙 #FFA500 → 线性 (4, 1.5, 0)）时，
    /// 是否逐通道硬钳 [0,1]（钳色相必转：R 先截顶、G 继续涨 → 橙→黄绿）。
    /// 本测试读回顶边中点真值：R≈4.0 = D2D 保留 HDR 值（变色根因在下游 SDR 域
    /// min(rgb,a) 逐通道钳或 PNG 编码截顶）；R≈1.0 = D2D 即钳（brightness 根本不该
    /// 在 D2D 域乘，须挪到 compose anchor 阶段）。打印实测四通道供判读。
    #[test]
    #[ignore]
    fn anno_brightness_scrgb_gt1_smoke() {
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
            let d3dctx = d3dctx.unwrap();
            let at = AnnoTarget::new(&device, &d3dctx, 256, 256)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // 橙 #FFA500 = 线性 scRGB (1.0, 0.376, 0.0)；brightness 4.0 → (4.0, 1.5, 0)
            let rect: AnnoEl = serde_json::from_str(
                r##"{"id":9,"kind":"rectangle","x":40,"y":40,"w":120,"h":90,"color":"#FFA500","strokeWidth":4,"opacity":1,"dashed":false,"brightness":4.0}"##,
            )
            .expect("rect 反序列化失败");
            assert!(
                (rect.brightness - 4.0).abs() < 1e-6,
                "brightness 字段未消费（={}）",
                rect.brightness
            );
            at.render_els(&[rect], None, None).expect("render_els 失败");

            // 顶边中点 (100,40)：strokeWidth=4 居中 ±2px，中心 alpha≈1，直读存储值
            let p = at.read_pixel(100, 40).expect("read_pixel(100,40)");
            println!(
                "[brightness-probe] 存储 (R,G,B,A)=({:.4},{:.4},{:.4},{:.4}) · 期望保留域 (4.0,1.50,0.0,1.0)",
                p.0, p.1, p.2, p.3
            );
            assert!(p.3 > 0.9, "顶边 alpha={} 期望≈1（实心描边中心）", p.3);
            assert!(
                p.0 > 3.5,
                "R={}——D2D1 对 scRGB >1 值截顶（brightness HDR 域在 D2D 即失效·变绿上游根因）",
                p.0
            );
            assert!(
                (p.1 - 1.505).abs() < 0.15,
                "G={} 期望≈1.505（0.376×4·等比保色相）",
                p.1
            );
            assert!(p.2 < 0.05, "B={} 期望≈0（橙无蓝）", p.2);
        }
    }

    /// halo_color **hexA 语义**护栏（纯 CPU·进常规套件）：2.2-d 光晕迁移的颜色根据。
    /// 验证：#RRGGBB 用本色 + 传入 alpha；highlight 的 rgba() 合成色不匹配六位 hex →
    /// 回退草木绿（而非洋红/本色）；alpha 恒为传入强度而非颜色内 alpha。
    #[test]
    fn halo_color_hexa_semantics() {
        // #RRGGBB → 本色（红）+ 传入 alpha（非 1.0）
        let red = halo_color("#FF0000", 0.45);
        assert!(
            red.r > 0.99 && red.g < 1e-6 && red.b < 1e-6,
            "#FF0000 光晕应用本色红 R={} G={} B={}",
            red.r,
            red.g,
            red.b
        );
        assert!((red.a - 0.45).abs() < 1e-6, "alpha={} 期望 0.45", red.a);
        // rgba() → hexA 不匹配六位 hex → 回退草木绿（highlight 光晕恒绿）
        let hl = halo_color("rgba(255,210,77,0.32)", 0.3);
        assert!(
            (hl.r - 0.275).abs() < 0.01 && (hl.g - 0.366).abs() < 0.01 && (hl.b - 0.147).abs() < 0.01,
            "rgba 光晕应回退草木绿 R={} G={} B={}",
            hl.r,
            hl.g,
            hl.b
        );
        assert!(
            (hl.a - 0.3).abs() < 1e-6,
            "alpha 应为传入强度 0.3 而非颜色内 0.32：{}",
            hl.a
        );
        // 无 # 的六位 hex 也认（hexA 可选 #）
        let bare = halo_color("00FF00", 0.45);
        assert!(
            bare.g > 0.99 && bare.r < 1e-6,
            "裸六位 hex 应用本色绿 G={} R={}",
            bare.g,
            bare.r
        );
    }

    /// D37-c 纯函数：SDR 归一域光晕墨色 = 映射后的本体颜色（等比保色相封顶，不向白
    /// 混合、不按强度提亮）；与 compose/显示 PS 的 SDR 封顶 `rgb×a/max3` 同式同值。
    #[test]
    fn sdr_capped_ink_matches_mapped_body() {
        // #FFA500 线性 (1.0, 0.376, 0.0)；brightness=4 → (4,1.504,0)
        let raw = D2D1_COLOR_F {
            r: 4.0,
            g: 1.504,
            b: 0.0,
            a: 1.0,
        };
        let mapped = sdr_cap_straight_ink(raw);
        assert!(
            (mapped.r - 1.0).abs() < 1e-3
                && (mapped.g - 0.376).abs() < 1e-2
                && mapped.b.abs() < 1e-6,
            "封顶后应=本体封顶色 (1,0.376,0)（不得向白混合/加蓝）：{mapped:?}"
        );
        // 色相比例与本体未封顶一致（R/G=2.66），亮度不高于本体（无「随便更亮」）。
        assert!(
            (mapped.g / mapped.r - 0.376).abs() < 1e-2,
            "色相比例应保持：G/R={}",
            mapped.g / mapped.r
        );
        // 等比封顶与 compose Over 的 SDR 封顶逐式一致（straight = premult / a）。
        let a = 1.0f32;
        assert!(
            (mapped.r * a / 1.0 - 1.0).abs() < 1e-6
                && (mapped.g * a / 1.0 - 0.376).abs() < 1e-2,
            "与 Over 封顶 rgb×a/max3 不一致"
        );
        // 未越界（brightness=0.5 → (0.5,0.188,0)）原样返回。
        let dim = D2D1_COLOR_F {
            r: 0.5,
            g: 0.188,
            b: 0.0,
            a: 1.0,
        };
        let dim2 = sdr_cap_straight_ink(dim);
        assert!(
            (dim2.r - 0.5).abs() < 1e-6
                && (dim2.g - 0.188).abs() < 1e-6
                && dim2.b.abs() < 1e-6,
            "未越界不应改动：{dim2:?}"
        );
        // 等通道灰色越界等比封顶到 1（不改变灰阶比例）。
        let gray = D2D1_COLOR_F {
            r: 3.0,
            g: 3.0,
            b: 3.0,
            a: 1.0,
        };
        let g2 = sdr_cap_straight_ink(gray);
        assert!(
            (g2.r - 1.0).abs() < 1e-6 && (g2.g - 1.0).abs() < 1e-6 && (g2.b - 1.0).abs() < 1e-6,
            "灰阶封顶应到 1：{g2:?}"
        );
    }

    /// D37-b 纯函数：逐区域光晕裁剪划分——SDR 矩形内归 SDR 裁剪列表、其余归 HDR
    /// 列表，两者互不重叠且并集恰为光晕包围盒（纹理像素整数坐标）。
    #[test]
    fn halo_region_clips_partitions_bounds() {
        let mut rects = [[0.0f32; 4]; SDR_RECT_MAX];
        rects[0] = [20.0, 0.0, 60.0, 100.0]; // 左侧/中间 SDR 区，槽 1.. 零填充=不命中
        let bounds = [0.0, 0.0, 100.0, 100.0];
        let (sdr, hdr) = halo_region_clips(bounds, &rects);
        assert_eq!(sdr, vec![[20.0, 0.0, 60.0, 100.0]]);
        assert_eq!(
            hdr,
            vec![[0.0, 0.0, 20.0, 100.0], [60.0, 0.0, 100.0, 100.0]]
        );
        // 互不重叠 + 面积并集 = bounds（100×100）
        let area = |r: &[f32; 4]| (r[2] - r[0]) * (r[3] - r[1]);
        let mut all= Vec::new();
        all.extend(sdr.iter());
        all.extend(hdr.iter());
        let total: f32 = all.iter().map(area).sum();
        assert!((total - 10000.0).abs() < 1e-3, "裁剪并集面积={total} 期望 10000");
        for (i, a) in all.iter().enumerate() {
            for b in all.iter().skip(i + 1) {
                let ox = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
                let oy = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
                assert!(ox * oy <= 1e-6, "裁剪矩形重叠：{a:?} vs {b:?}");
            }
        }
        // 全 HDR（无 SDR 命中）：单个裁剪矩形 = bounds（旧光晕一次绘完）
        let zero = [[0.0f32; 4]; SDR_RECT_MAX];
        let (sdr0, hdr0) = halo_region_clips(bounds, &zero);
        assert!(sdr0.is_empty());
        assert_eq!(hdr0, vec![bounds]);
        // 全 SDR 覆盖：仅 SDR 裁剪，无 HDR
        let mut full = [[0.0f32; 4]; SDR_RECT_MAX];
        full[0] = bounds;
        let (sdr1, hdr1) = halo_region_clips(bounds, &full);
        assert_eq!(sdr1, vec![bounds]);
        assert!(hdr1.is_empty());
        // 空包围盒：两边皆空（不绘制）
        let (sdr2, hdr2) = halo_region_clips([10.0, 10.0, 10.0, 20.0], &full);
        assert!(sdr2.is_empty() && hdr2.is_empty());
    }

    /// render_halo **垫底与外扩**护栏（**需 GPU·手动跑**：
    /// `cargo test -- --ignored anno_halo_under_body_smoke`）。验证 2.2-d 选中光晕：
    /// 矩形本体描边居中于 x=40±1.5px，光晕 lw=sw+7=10 居中于 x=40±5px——故 x=36
    /// （本体不覆、光晕覆）须有半透明绿；矩形中心仍透明（光晕不填内部）。
    #[test]
    #[ignore]
    fn anno_halo_under_body_smoke() {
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
            let d3dctx = d3dctx.unwrap();
            let at = AnnoTarget::new(&device, &d3dctx, 256, 256)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            let rect: AnnoEl = serde_json::from_str(
                r##"{"id":7,"kind":"rectangle","x":40,"y":40,"w":120,"h":90,"color":"#8FA36B","strokeWidth":3,"opacity":1,"dashed":false}"##,
            )
            .expect("rect 反序列化失败");

            // selected=Some(7) → 先垫光晕（0.45）再绘本体
            at.render_els(&[rect], Some(7), None).expect("render_els 失败");

            // x=36（左边外侧 4px）：本体描边 38.5~41.5 不覆、光晕 35~45 覆 → 须有半透明绿
            let halo = at.read_pixel(36, 85).expect("read_pixel(36,85)");
            // 靶为 PREMULTIPLIED：光晕 alpha=0.45 → 存储 G = 本色绿 0.366×0.45 ≈ 0.165
            assert!(
                halo.3 > 0.3 && halo.3 <= 0.5,
                "光晕 alpha={} 期望≈0.45（选中强度·render_halo 未绘/强度错？）",
                halo.3
            );
            // 反预乘验证本色：G/A ≈ 0.366（草木绿）
            let g_unpre = halo.1 / halo.3.max(1e-6);
            assert!(
                (g_unpre - 0.366).abs() < 0.05,
                "光晕反预乘 G/A={} 期望≈0.366（草木绿）",
                g_unpre
            );
            // 矩形中心 (100,85)：光晕与本体均不填内部 → 仍透明
            let center = at.read_pixel(100, 85).expect("read_pixel(100,85)");
            assert!(
                center.3 < 0.05,
                "矩形中心 alpha={} 期望≈0（光晕不应填内部）",
                center.3
            );
        }
    }

    /// compose **UI 覆盖 Pass 反向直绘**护栏（查证门③ 唯一残留实证项·**需 GPU·手动跑**：
    /// `cargo test -- --ignored compose_reverse_overlay_smoke`）。验证 2.2e compose 末步
    /// 的反方向时序（anno 单向 D2D1→PSMain 的逆向·生产未验）：D3D11 先写内容层入离屏
    /// FP16 RT|SRV 靶 → D2D1 SetTarget 同一靶叠绘 UI 覆盖层 → 两层都在且正确（无 D2D1
    /// 缓存旧面/无擦除）。D3D11 写用 ClearRenderTargetView——RTV 写入与 PSMain Draw 同为
    /// immediate context 有序 GPU 命令（run_composite 已证 Draw→FP16 RTV·backbuffer 本身
    /// 即 FP16）·此处只需验 D2D1 反向叠绘能看到 D3D11 刚写入的同一面。
    ///
    /// 断言：绿填充矩形外 (4,4) 须保留 D3D11 红——BeginDraw 未擦除=D2D1 尊重既有面；
    /// 矩形内 (32,32) 须为 D2D1 绿——overlay 真落到 D3D11 写过的同一靶·非陈旧/他面。
    /// 若 (4,4) 非红（陈旧）→ 兜底 = D3D11 写后 / D2D1 BeginDraw 前插 Flush 或重 SetTarget。
    #[test]
    #[ignore]
    fn compose_reverse_overlay_smoke() {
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
            let d3dctx = d3dctx.unwrap();
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // ① D3D11 写内容层：ClearRenderTargetView 铺已知红入离屏 FP16 RT|SRV 靶
            //    （对齐 run_composite L2452-2469 RTV 惯用法·写后解绑 RTV 让位 D2D1）。
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            at.device
                .CreateRenderTargetView(&at.tex, None, Some(&mut rtv))
                .expect("CreateRenderTargetView（离屏 FP16 RT|SRV 靶）");
            let rtv = rtv.unwrap();
            at.d3d_ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            at.d3d_ctx.ClearRenderTargetView(&rtv, &[0.9, 0.15, 0.15, 1.0]);
            at.d3d_ctx.OMSetRenderTargets(None, None); // 解绑：D2D1 将用同一纹理作靶

            // ② D2D1 反向叠绘 UI 覆盖层：重 SetTarget（生产 compose UI Pass 亦在 PSMain
            //    写后重设靶）→ BeginDraw（不 clear·保留 D3D11 红）→ 填充已知绿矩形 → EndDraw。
            at.ctx.SetTarget(&at.target);
            at.begin();
            let g = at.rect_geom(16.0, 16.0, 48.0, 48.0).expect("rect_geom");
            at.fill(&g, css_color_to_scrgb("#8FA36B")).expect("fill");
            at.end().expect("EndDraw");

            // ③ Map 读回验两层：绿矩形外须保留 D3D11 红（未被 D2D1 擦除/陈旧）。
            let bg = at.read_pixel(4, 4).expect("read_pixel(4,4)");
            assert!(
                (bg.0 - 0.9).abs() < 0.05 && bg.1 < 0.35 && bg.2 < 0.35,
                "矩形外 R/G/B=({},{},{}) 期望≈红 (0.9,0.15,0.15)——D3D11 内容层未保留（D2D1 擦除/缓存旧面？）",
                bg.0, bg.1, bg.2
            );
            // 绿矩形内须为 D2D1 绿（overlay 真落到 D3D11 写过的同一靶）。
            let fg = at.read_pixel(32, 32).expect("read_pixel(32,32)");
            assert!(
                (fg.0 - 0.275).abs() < 0.03 && (fg.1 - 0.366).abs() < 0.03 && (fg.2 - 0.147).abs() < 0.03,
                "矩形内 R/G/B=({},{},{}) 期望≈线性绿 (0.275,0.366,0.147)——D2D1 反向叠绘未落到同一靶？",
                fg.0, fg.1, fg.2
            );
        }
    }

    /// **2.3 文字 DirectWrite 渲染护栏**（需 GPU·手动跑：
    /// `cargo test -- --ignored anno_text_smoke`）：render_el "text" 分支的
    /// 生产入口验证——前端 JSON（camelCase fontSize）反序列化 → render_els
    /// → 布局盒 (16,16,192,72) 内画红色 "测一测"（fs=48）。断言四层：
    /// ① 笔画存在（扫描布局盒内非透明像素数>60——text 分支失效则全透明）；
    /// ② 颜色正确（存在线性红笔画像素·scRGB 域）；③ 居中（笔画 bbox 中心 ≈
    /// 布局盒中心——锁定 CENTER/CENTER 复现 Canvas textAlign center +
    /// textBaseline middle）；④ 无全屏污染（远处透明）。中文经字体回退链渲染
    /// （HarmonyOS 未装 → YaHei）——若回退链/工厂构建失败则无笔画。
    #[test]
    #[ignore]
    fn anno_text_smoke() {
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
            let d3dctx = d3dctx.unwrap();
            let at = AnnoTarget::new(&device, &d3dctx, 256, 256)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // 前端 emit 的文字 JSON（newEl 结构·camelCase fontSize·纯红·opacity 1）
            let el: AnnoEl = serde_json::from_str(
                r##"{"id":1,"kind":"text","x":16,"y":16,"w":192,"h":72,"text":"测一测","fontSize":48,"color":"#ff0000","opacity":1}"##,
            )
            .expect("text 反序列化失败");

            at.render_els(&[el], None, None).expect("render_els 失败");

            // 扫描布局盒 (16..208, 16..88)·4px 步长（read_pixel 每次 1×1 staging
            // 拷贝·步长折中调用数与命中率：fs=48 笔画核心/边缘宽均 ≥3px）。
            let (mut strokes, mut red, mut min_x, mut min_y, mut max_x, mut max_y) =
                (0u32, false, 0u32, 0u32, 0u32, 0u32);
            for y in (16..88).step_by(4) {
                for x in (16..208).step_by(4) {
                    let p = at.read_pixel(x, y).expect("read_pixel 扫描");
                    if p.3 > 0.5 {
                        strokes += 1;
                        if p.0 > 0.45 && p.1 < 0.35 && p.2 < 0.35 {
                            red = true;
                        }
                        min_x = if strokes == 1 { x } else { min_x.min(x) };
                        max_x = max_x.max(x);
                        min_y = if strokes == 1 { y } else { min_y.min(y) };
                        max_y = max_y.max(y);
                    }
                }
            }
            assert!(
                strokes > 60,
                "文字笔画像素数={strokes} 期望>60——text 分支失效（全透明）或回退链/工厂构建失败？"
            );
            assert!(red, "未见线性红笔画像素——文字颜色错误（scRGB 转换未消费？）");
            // 居中：笔画 bbox 中心 ≈ 布局盒中心 (112, 52)（CENTER/CENTER；4px 步长
            // 量化误差 ±2px·留 12px 容差锁定语义——左上对齐会偏出 30px+）
            let cx = ((min_x + max_x) / 2) as i32 - 112;
            let cy = ((min_y + max_y) / 2) as i32 - 52;
            assert!(
                cx.abs() <= 12 && cy.abs() <= 12,
                "笔画 bbox 中心偏移 ({cx},{cy}) 期望 |·|≤12——CENTER/CENTER 未生效？"
            );
            // 无全屏污染：布局盒外远处透明
            let far = at.read_pixel(240, 240).expect("read_pixel(240,240)");
            assert!(far.3 < 0.05, "远处 alpha={} 期望≈0（文字污染全屏？）", far.3);
        }
    }
}
