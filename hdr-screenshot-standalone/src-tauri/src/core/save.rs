//! 保存管线（阶段 C5）：成品图构建与落盘。
//! 契约（文档 v12.4 §3.1/§3.3 + 正式开发记录 + 批10 输出标签页两组改造）：
//! - SDR 导出：恒 PNG（16-bit 默认，8/16 可选；2026-10-07 裁定砍掉 SDR TIFF）
//! - HDR 保存（hdr_formats 多选，至少一项）：PNG（色调映射）/ JXR（原始 FP16
//!   不经色调映射）/ TIFF（scRGB IEEEFP 浮点线性存档，不嵌 ICC，位深随 tiff_depth）
//! - 文件名模板 `{日期}_{时间}_{模式}`（变量：日期/时间/模式/屏幕/序号），
//!   GetLocalTime 取本地时间（零 chrono 依赖）；同秒重名自动追加序号（不覆盖）
//! - 默认路径 `%USERPROFILE%\Pictures\Screenshots`（对应设置「图片/截图」，
//!   用户自定义路径阶段 E 接入，v0.1.0 前固定默认）
//! - 失败打日志（降级必须可观测）并返回 Err

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::Interface; // ID3D11Texture2D → ID3D11Resource cast（读回链）


use super::encode;
use super::snapshot::{
    crop_region_raw, region_tonemap_to_linear, window_frame_take, ScreenOverride,
};
use crate::core::config::{HdrFormats, Settings, TiffDepth};
use crate::core::display::{over_sdr, sdr_gain, FinalDomain, MapMode, SaveFormats, Target};
use crate::core::hdr::detect::hdr_peak_nits;
use crate::core::hdr::route;
use crate::core::hdr::tonemap::{FrameKind, ToneAdj};
use crate::core::sys::monitors::{enumerate, MonitorInfo};
use crate::core::types::CapturedFrame;

/// 多格式输出三元组（批10）：(png, jxr, tiff) 成品图字节（未生成/未勾选为空 Vec）。
type Outputs = (Vec<u8>, Vec<u8>, Vec<u8>);

/// 跨域显示亮度增益（2026-09-01 JXR 反馈 + 2026-09-06 hdr_layer 显示链路共用）：
/// SDR 屏内容的 SDR 白 = scRGB 1.0 = 80 nits，而 HDR 屏的系统 SDR 白点 =
/// sdr_white_nits（通常 >80）——SDR 屏内容放到 HDR 屏（或与 HDR 屏内容同存
/// 一张 JXR）时视觉暗 sdr_white/80 倍。按文档 n5 亮度口径反向归一：返回矩形
/// （屏幕物理坐标：JXR 传裁剪选区、显示链路传放置 rect）涉及的 HDR 屏最大
/// sdr_white/80——无 HDR 屏涉及或 ≤80 返回 1.0（不增益，单 SDR 屏语义不变）。
///
/// **R4**：倍率值唯一来自 `core::display::sdr_gain`（白点倍率的唯一算法），本函数
/// 只做「取哪个屏的倍率」的聚合（相交 HDR 屏取最大），不再本地重算公式。
pub fn cross_domain_gain(x: i32, y: i32, w: i32, h: i32) -> f32 {
    enumerate()
        .iter()
        .filter(|m| {
            m.hdr.is_hdr
                && x < m.rect.x + m.rect.width
                && x + w > m.rect.x
                && y < m.rect.y + m.rect.height
                && y + h > m.rect.y
        })
        .map(|m| sdr_gain(m.hdr.sdr_white_nits))
        .fold(1.0f32, f32::max)
}

/// 保存/复制只读的 `plan()` 结论（R4/D31）：**唯一决策源 = `core::display`**。
///
/// - `formats`（F）：命令层按 `06` 保存格式底层模型（设置优先 → 最终域）用
///   [`crate::core::display::plan_formats`] 算出，save.rs 只消费、不再自读设置
///   `hdr_formats` 做格式裁剪；
/// - `png_mapped` / `screens`：映射结论（M 取档），保存链只做机械消费。
///
/// `png_mapped = None` = 前端 plan 未带映射结论（旧调用/异常）→ 映射回退内容
/// 识别，**唯一保留的自判兜底**集中在 [`gate_from_plan_or_detect`]。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavePlan {
    /// 设置优先 → 最终域 → 容器结论（`{png,jxr,tiff}`）。由命令层算出并覆盖，
    /// 前端无需下发；缺省值仅用于反序列化兜底（不会进入保存链）。
    #[serde(default)]
    pub formats: SaveFormats,
    /// `DisplayPlan.pngMapped`：PNG 是否走映射（M 取档决定，与 L3 无关·`06 §1` 步骤 6）。
    #[serde(default)]
    pub png_mapped: Option<bool>,
    /// `DisplayPlan.screens[]`：选区覆盖屏的逐屏结论（按屏矩形原点键控）。
    #[serde(default)]
    pub screens: Vec<SaveScreenPlan>,
}

/// 单屏保存结论（`DisplayPlan.screens[]` 的只读投影）。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveScreenPlan {
    /// 屏矩形原点 x（= `ScreenPlan.rectUnionLocal[0]`，与 `ScreenOverride` 键同口径）。
    pub mon_x: i32,
    /// 屏矩形原点 y（= `ScreenPlan.rectUnionLocal[1]`）。
    pub mon_y: i32,
    /// `ScreenPlan.target`：该屏**显示**结论（随 L3 变；保存侧只留痕，不据此选映射）。
    pub target: Target,
    /// `ScreenPlan.mapping`：该屏 M 取档——PNG 导出映射的判据（SDR 内容在前端已置为 none）。
    pub mapping: MapMode,
    /// `ScreenPlan.mappingEffective`：M 是否生效（仅 HDR 内容以 SDR 看 / 落 SDR 屏）。
    /// 决定保存格式 F：HDR 预览（不映射）必须按全不映射的域判定规则保留 HDR 容器。
    /// 旧调用/缺字段时缺省 true，保持原有显式 M 行为。
    #[serde(default = "default_mapping_effective")]
    pub mapping_effective: bool,
}

fn default_mapping_effective() -> bool {
    true
}

impl SavePlan {
    /// 代入命令层算定的容器结论（保存链唯一消费的 F）。
    pub fn with_formats(mut self, formats: SaveFormats) -> Self {
        self.formats = formats;
        self
    }

    /// 图片级映射档 M（D32：格式绑定映射档）：
    /// 逐屏结论来自前端 plan（`screens[].mapping`，与保存 PNG 的逐屏覆盖同源）；
    /// 无逐屏结论（旧调用/前端 plan 缺失）时按 `png_mapped` 兜底（mapped→All，
    /// 其余→None）。聚合函数在 `core::display::mapping_tier_of`（唯一一处）。
    pub fn mapping_tier(&self) -> MapMode {
        if self.screens.is_empty() {
            return match self.png_mapped {
                Some(true) => MapMode::All,
                _ => MapMode::None,
            };
        }
        // F 只看生效的映射档：HDR 内容以 HDR 看（mappingEffective=false）时该屏按
        // 全不映射（None）计——否则 HDR 预览下保存会被误裁剪成仅 PNG。全不映射屏与
        // 未生效屏都为 None，聚合仍沿用同一 mapping_tier_of（Partial > None > All）。
        crate::core::display::mapping_tier_of(self.screens.iter().map(|s| {
            if s.mapping_effective {
                s.mapping
            } else {
                MapMode::None
            }
        }))
    }

    /// 像素链兜底 kind：PNG 走映射 → `Hdr`（映射）；不映射 → `PureSdr`（直通）。
    /// `None` = 没有映射结论，需回退内容识别。
    fn base_kind(&self) -> Option<FrameKind> {
        self.png_mapped.map(|mapped| {
            if mapped {
                FrameKind::Hdr
            } else {
                FrameKind::PureSdr
            }
        })
    }

    /// 逐屏结论 → 像素链逐屏覆盖（**唯一转换点**；保存层不再自判哪屏映射）。
    fn screen_overrides(&self) -> Vec<ScreenOverride> {
        self.screens
            .iter()
            .map(|s| ScreenOverride {
                mon_x: s.mon_x,
                mon_y: s.mon_y,
                // 档位 → 是否映射：全映射/部分映射都要映射，全不映射才直通。
                // 与 L3（显示）无关——`target` 保留给日志归因，不参与本判定。
                mapped: Some(s.mapping != MapMode::None),
                partial: s.mapping == MapMode::Partial,
            })
            .collect()
    }

    /// 域判定用的逐屏映射：只取**生效的映射档**（HDR 预览 / SDR 内容不映射 → None）。
    /// 与 [`Self::screen_overrides`]（PNG 导出链按 M 档做色调映射）分开：从 HDR 预览
    /// 保存时 PNG 仍应正常映射，但 F 的最终域必须按未映射的 raw 基图判定，否则亮部
    /// 已被压进 SDR 会把 HDR 内容误判为 SDR（只出 PNG）。
    fn effective_screen_overrides(&self) -> Vec<ScreenOverride> {
        self.screens
            .iter()
            .map(|s| {
                let m = if s.mapping_effective {
                    s.mapping
                } else {
                    MapMode::None
                };
                ScreenOverride {
                    mon_x: s.mon_x,
                    mon_y: s.mon_y,
                    mapped: Some(m != MapMode::None),
                    partial: m == MapMode::Partial,
                }
            })
            .collect()
    }

    /// 保存侧结论留痕（四层日志的 plan 层：存组/映射/逐屏结论都可归因）。
    fn log(&self, stage: &str) {
        crate::nlog!(
            "[save] plan（{stage}）：formats(png={} jxr={} tiff={}) PNG映射={:?} 逐屏=[{}]",
            self.formats.png,
            self.formats.jxr,
            self.formats.tiff,
            self.png_mapped,
            self.screens
                .iter()
                .map(|s| format!(
                    "屏({},{}):target={:?}/mapping={:?}",
                    s.mon_x, s.mon_y, s.target, s.mapping
                ))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
}

/// 映射/像素链结论（R4/D31/D32）：**plan 的映射结论优先**；缺映射结论才回退
/// 内容识别（唯一自判兜底，仅用于默认 M 档 → 像素链 kind，不直接决定格式 F）。
/// 返回 (像素链 base kind, 归因, 逐屏覆盖——空 = 无覆盖，退 base kind)。
#[allow(clippy::too_many_arguments)] // 与裁剪家族 1:1 透传签名（见 build_gated）
fn mapping_kind_and_overrides(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    exes: &[String],
    settings: Option<&Settings>,
    plan: &SavePlan,
    partial: bool,
) -> (FrameKind, &'static str, Vec<ScreenOverride>) {
    match plan.base_kind() {
        Some(kind) => (kind, "plan", plan.screen_overrides()),
        None => {
            let (kind, path) = gated_kind_core(&raw.data, x, y, w, h, exes, settings, partial);
            (kind, path, plan.screen_overrides())
        }
    }
}

/// 门控结论（R4/D31/D32）：**plan 的映射结论优先**；缺映射结论才回退内容识别。
/// 格式 F 由 `plan.formats` 唯一决定，本函数不再看任何设置/内容识别结果。
#[allow(clippy::too_many_arguments)] // 与裁剪家族 1:1 透传签名（见 build_gated）
fn gate_from_plan_or_detect(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    exes: &[String],
    settings: Option<&Settings>,
    plan: &SavePlan,
    partial: bool,
) -> (FrameKind, &'static str, Vec<ScreenOverride>) {
    plan.log("gating");
    mapping_kind_and_overrides(raw, x, y, w, h, exes, settings, plan, partial)
}

/// 标注锚定标量（不变量：标注只 ×anchor·不套底图映射参数；显示链 recompose + 导出链
/// compose_export 共用单一真源）：标注 = 显示引用 UI/SDR 记号，其在**当前渲染域**的
/// 正确表示 = 该域的 SDR 白。合成公式恒为 `anno.rgb × anchor`（保色相·保预乘 rgb ≤ a×anchor·保
/// Over/alpha 语义），anchor 由渲染域决定：
/// - 归一化 SDR 域（SDR 预览 result_sdr / PNG 导出）：`is_sdr_domain=true` → **1.0**
///   ——base 已 tonemap 归一到 SDR 白（1.0），sRGB 记号 1.0 即 SDR 白，无需再乘
///   （旧实现套 INV/cs/sh/×k 多重处理 = SDR 侧过爆根因）。
/// - HDR / raw scRGB 域（HDR 预览 / TIFF·JXR 导出）：`is_sdr_domain=false` →
///   **sdr_white/80**（微软《将 DirectX 与高级颜色配合使用》：SDR 内容合成进 FP16
///   scRGB 单表面必须 × SdrWhiteLevelInNits/80，否则 SDR 记号过暗 = HDR 预览过低根因）。
///
/// 用户标注亮度 ×N（AnnoEl.brightness）在 render_el 阶段与此正交，不在此处。
///
/// 定位（2026-10-28 A′ 配套修订）：本函数是「域 → anchor」的**映射原语**，不约束
/// 一帧内只允许一个域值——导出链 base 恒单域（PNG 全帧归一 SDR / TIFF·JXR 先过
/// `boost_sdr_blocks` 再配同值 anchor）故各调一次；显示链 HDR 预览 + 混合拓扑时底图
/// 经 compose `mix_pass` **逐区域双域**，故对两域各调一次（`false`/`true`）并把两个
/// 值一起下发，由 Shader 按屏区逐像素选值（compose `set_anno_anchor_regions`）。
pub fn anno_anchor(is_sdr_domain: bool, sdr_white_nits: f32) -> f32 {
    if is_sdr_domain {
        return 1.0;
    }
    let ws = sdr_white_nits / crate::core::hdr::tonemap::SCRGB_NITS_PER_UNIT;
    if ws.is_finite() && ws > 0.0 {
        ws
    } else {
        1.0 // sdr_white 未知/异常 → 中性不增益
    }
}

/// SDR 屏块亮度提升（公共）：data 为矩形 (x,y,w,h) 屏幕物理坐标内的像素
/// （RGBA f16，尺寸 w×h——JXR 为整帧裁剪、显示链路为选区内容），对其中属于
/// SDR 屏的块 ×gain（HDR 屏块不动——其内容已在绝对亮度域）；alpha 不动。
pub fn boost_sdr_blocks(
    data: &mut [half::f16],
    w: usize,
    h: usize,
    x: i32,
    y: i32,
    gain: f32,
) {
    if gain <= 1.0 {
        return;
    }
    for m in &enumerate() {
        if m.hdr.is_hdr {
            continue;
        }
        let ix0 = x.max(m.rect.x);
        let iy0 = y.max(m.rect.y);
        let ix1 = (x + w as i32).min(m.rect.x + m.rect.width);
        let iy1 = (y + h as i32).min(m.rect.y + m.rect.height);
        if ix1 <= ix0 || iy1 <= iy0 {
            continue;
        }
        let (bx, by) = ((ix0 - x) as usize, (iy0 - y) as usize);
        let (bw, bh) = ((ix1 - ix0) as usize, (iy1 - iy0) as usize);
        for row in 0..bh {
            for col in 0..bw {
                let p = ((by + row) * w + bx + col) * 4;
                data[p] = half::f16::from_f32(data[p].to_f32() * gain);
                data[p + 1] = half::f16::from_f32(data[p + 1].to_f32() * gain);
                data[p + 2] = half::f16::from_f32(data[p + 2].to_f32() * gain);
            }
        }
    }
}

/// JXR 跨屏亮度平衡（2026-09-01 用户反馈「跨屏 JXR 里 SDR 屏亮度太低」）：
/// 选区涉及 HDR 屏时 SDR 屏块 ×增益（见 cross_domain_gain）。仅 JXR 路径
/// （PNG 走 INV/OETF 映射、PQ 走自身 nits 缩放，均不受影响）。
fn jxr_sdr_balance(data: &mut [half::f16], w: usize, h: usize, x: i32, y: i32) {
    boost_sdr_blocks(
        data,
        w,
        h,
        x,
        y,
        cross_domain_gain(x, y, w as i32, h as i32),
    );
}

/// 构建 PNG 成品图：裁剪核心（线性 scRGB 原始域 + 形状透明）→ 逐屏分派映射为
/// 线性 SDR 0~1（HDR 屏块 INV/PureSdr，SDR 屏块直拷）→ sRGB OETF 码值 → PNG。
/// depth：8/16。16 默认（8bit 高光渐变有条带，16bit 平滑——用户裁定）。
/// 不含标注合成（窗口回退路径用；标注入口见 build_gated）。
#[allow(clippy::too_many_arguments)] // 裁剪家族签名一致（与 crop_region_raw 对齐）
pub fn build_png(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    depth: u8,
    adj: &ToneAdj,
) -> Result<Vec<u8>, String> {
    let raw = crop_region_raw(x, y, w, h, shape, free_pts)?;
    png_from_raw(&raw, x, y, w, h, depth, None, adj, None, None)
}

/// 构建 JXR 成品图：原始 FP16 线性 scRGB 直接编码（不经色调映射——HDR 底片
/// 语义：保存原始数据，管线参数更新后仍可重映射）+ 标注 compose（2.6 合流·
/// raw 域恒等映射·标注全值）。
pub fn build_jxr(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    els: &[crate::anno_d2d::AnnoEl],
) -> Result<Vec<u8>, String> {
    let raw = crop_region_raw(x, y, w, h, shape, free_pts)?;
    jxr_from_raw(&raw, x, y, w, h, els)
}

/// 用选区 alpha 裁剪合成结果：椭圆/自由形状外 alpha=0（crop 已置），
/// 标注 compose 后必须再次套回，否则标注会把外接矩形重新填满。
fn apply_selection_alpha(out: &mut [half::f16], raw: &CapturedFrame) {
    let n = (raw.width as usize * raw.height as usize).min(out.len() / 4);
    for i in 0..n {
        let a = raw.data[i * 4 + 3].to_f32();
        if a <= 0.0 {
            for c in 0..4 {
                out[i * 4 + c] = half::f16::from_f32(0.0);
            }
        } else {
            out[i * 4 + 3] = half::f16::from_f32(a);
        }
    }
}

/// 从选区原始帧构建 PNG（裁剪之后的公共尾段）：逐屏分派映射为线性 SDR 0~1
/// → 标注 compose（2.6 显示导出合流）→ sRGB OETF 码值 → PNG。
/// `base_kind` = 门控决议 kind（像素链兜底，不是用户单值覆盖；D6 后逐屏覆盖只走
/// `ScreenOverride` 列表）。
#[allow(clippy::too_many_arguments)] // 裁剪家族签名一致（与 crop_region_raw 对齐）
fn png_from_raw(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    depth: u8,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    adj: &ToneAdj,
    base_kind: Option<FrameKind>,
    override_screens: Option<&[ScreenOverride]>,
) -> Result<Vec<u8>, String> {
    png_from_raw_masked(raw, x, y, w, h, depth, anno_els, adj, base_kind, override_screens, None)
}
/// **已处理图像（单一事实源）**：原始帧 → 内容门控 → 色调映射（含 `Custom` 帧级
/// filmic）→ 标注合成 → 选区 alpha 之后得到的**线性 SDR 图**。
///
/// 保存与复制只编码这同一个对象：保存按配置编码 PNG（8/16bit），复制编码 8bit
/// PNG/DIBV5。任何"第二条处理链"都不允许存在——这是 2026-12-06 R3 的收口。
pub struct PreparedSdr {
    pub w: u32,
    pub h: u32,
    pub linear: Vec<half::f16>,
}

/// 处理链本体（不做编码）。保存/复制共用，保证像素完全同源。
#[allow(clippy::too_many_arguments)]
pub fn prepare_sdr(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    adj: &ToneAdj,
    base_kind: Option<FrameKind>,
    override_screens: Option<&[ScreenOverride]>,
    mask: Option<&[u8]>,
) -> Result<PreparedSdr, String> {
    // 底图 CPU 映射：mask 有值按区域混合渲染 / None 全图映射。
    // 部分映射有效区 = 实际选区形状：mask 与选区 alpha 相交。
    let clipped_mask: Option<Vec<u8>> = mask.map(|m| {
        let mut v = m.to_vec();
        for (i, px) in v.iter_mut().enumerate() {
            let a = raw.data.get(i * 4 + 3).map(|a| a.to_f32()).unwrap_or(0.0);
            if a <= 0.0 {
                *px = 0;
            }
        }
        v
    });
    let mask = clipped_mask.as_deref();
    let linear = match mask {
        Some(m) if m.iter().any(|v| *v != 0) => {
            crate::nlog!("[save] 部分映射渲染：mask 内映射 / mask 外 SDR 直通（{}×{}）", w, h);
            tonemap_partial_masked(raw, x, y, w, h, m, adj, base_kind, override_screens)
        }
        _ => region_tonemap_to_linear(raw, x, y, adj, base_kind, override_screens),
    };
    // 标注 compose：映射后合成（els 空短路免离屏设备）。PNG base 已归一到 SDR 0~1，
    // 属归一 SDR 域 → anchor=1.0。
    let els = anno_els.unwrap_or(&[]);
    let mut out = if els.is_empty() {
        linear
    } else {
        compose_export(&linear, w as u32, h as u32, els, anno_anchor(true, 80.0), true)?
    };
    apply_selection_alpha(&mut out, raw);
    Ok(PreparedSdr {
        w: w as u32,
        h: h as u32,
        linear: out,
    })
}

/// 门控 + 处理一步到位（保存与复制共用的入口）：**plan 结论在命令层算定**，这里
/// 只消费（存组/映射不自判）；plan 缺失才回退内容识别（唯一兜底）。
/// 结果吸收为**已处理图像**。
#[allow(clippy::too_many_arguments)]
pub fn prepare_gated(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    adj: &ToneAdj,
    exes: &[String],
    settings: Option<&Settings>,
    plan: &SavePlan,
    mask: Option<&[u8]>,
    window: bool,
) -> Result<PreparedSdr, String> {
    let raw_owned = raw_frame_for_save(x, y, w, h, shape, free_pts, window)?;
    let raw = raw_owned.as_ref();
    // 窗口模式不支持部分映射（前端 B2 禁用；这里是后端防御：无条件忽略 mask）。
    let mask = if window { None } else { mask };
    let (w, h) = (raw.width as i32, raw.height as i32);
    let (kind, _path, overrides) =
        gate_from_plan_or_detect(raw, x, y, w, h, exes, settings, plan, mask.is_some());
    prepare_sdr(
        raw,
        x,
        y,
        w,
        h,
        anno_els,
        adj,
        Some(kind),
        if overrides.is_empty() {
            None
        } else {
            Some(overrides.as_slice())
        },
        mask,
    )
}

/// 已处理图像 → PNG（唯一编码入口）。保存用配置位深，复制用 8。
pub fn encode_prepared_png(p: &PreparedSdr, depth: u8) -> Result<Vec<u8>, String> {
    encode::encode_png(&p.linear, p.w, p.h, depth)
}

/// 兼容包装：原始帧 → 线性 SDR + 标注 → PNG（= prepare_sdr + encode_prepared_png）。
#[allow(clippy::too_many_arguments)]
fn png_from_raw_masked(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    depth: u8,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    adj: &ToneAdj,
    base_kind: Option<FrameKind>,
    override_screens: Option<&[ScreenOverride]>,
    mask: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let t_enc = std::time::Instant::now();
    let p = prepare_sdr(
        raw,
        x,
        y,
        w,
        h,
        anno_els,
        adj,
        base_kind,
        override_screens,
        mask,
    )?;
    let r = encode_prepared_png(&p, depth);
    crate::nlog_debug!(
        "[save][probe] PNG 分段：处理+编码 {}ms（{w}×{h}·{depth}bit）",
        t_enc.elapsed().as_millis()
    );
    r
}


/// 从选区原始帧构建 JXR（裁剪之后的公共尾段）：底片副本 + 跨屏亮度平衡
/// （原始 FP16 不经色调映射，HDR 存档语义）→ 标注 compose（2.6 合流：raw 域
/// 恒等映射·标注全值）。els 空时 compose_export 短路零开销。
fn jxr_from_raw(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    els: &[crate::anno_d2d::AnnoEl],
) -> Result<Vec<u8>, String> {
    let mut d = raw.data.clone();
    jxr_sdr_balance(&mut d, w as usize, h as usize, x, y);
    // raw scRGB 域（JXR）→ anchor=white_scale（=cross_domain_gain·与 jxr_sdr_balance
    // 底图 SDR 块提亮同口径·标注与底图 SDR 白一致 WYSIWYG·=anno_anchor(false,·)）。
    let mut composed = compose_export(&d, w as u32, h as u32, els, cross_domain_gain(x, y, w, h), false)?;
    apply_selection_alpha(&mut composed, raw);
    encode::encode_jxr(&composed, w as u32, h as u32)
}

/// 从选区原始帧构建 HDR TIFF（裁剪之后的公共尾段，批10）：底片副本 + 跨屏
/// 亮度平衡（与 JXR 同源——scRGB IEEEFP 原始 FP16 不经色调映射，HDR 交换/
/// 编辑语义）→ 标注 compose（2.6 合流·raw 域恒等）。位深随 tiff_depth
/// （f32 默认 / f16 半体积）。
fn tiff_from_raw(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    els: &[crate::anno_d2d::AnnoEl],
    tiff_depth: TiffDepth,
) -> Result<Vec<u8>, String> {
    let mut d = raw.data.clone();
    jxr_sdr_balance(&mut d, w as usize, h as usize, x, y);
    // raw scRGB 域（TIFF）→ anchor=white_scale（同 jxr_from_raw·WYSIWYG）。
    let mut composed = compose_export(&d, w as u32, h as u32, els, cross_domain_gain(x, y, w, h), false)?;
    apply_selection_alpha(&mut composed, raw);
    encode::encode_tiff_hdr(&composed, w as u32, h as u32, tiff_depth)
}

/// 域判定底图的单屏事实（纯数据、便于单测）：口径与 `selection_blocks` 一致。
#[derive(Debug, Clone, Copy)]
struct DomainScreenFact {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hdr: bool,
    /// HDR 屏 SDR 白（scRGB 值，`sdr_gain`）；SDR 屏恒 1.0。
    sdr_gain: f32,
    /// `Some((mapped, partial))` = plan.screens 的逐屏 M 结论；
    /// `None` = 无逐屏结论（走 base_kind 默认档兜底）。
    mapping: Option<(bool, bool)>,
}

/// 把与保存 PNG 同源的 mapped 底图按 **M 档**改写成**域判定底图**（统一 SDR 白=1 归一）：
/// - 映射区（M=All / 部分映射 mask 内）保留 `map_blocks_to_linear` 的 mapped 结果；
/// - 未映射区（M=None / 部分映射 mask 外）换成 `raw / sdr_gain(screen)`（**不钳 1**，
///   保留超 SDR 像素供 `over_sdr` 判定）；
/// - SDR 屏在 PNG 链恒直拷（raw 本身就是 SDR 白=1 归一域）→ 不覆盖。
///
/// 逐屏/逐区结论只来自 `screens`（生产由 `plan.png_mapped` / `plan.screens` 派生，
/// 与 PNG 的 base_kind/overrides/mask 同源），不在此另判内容或 M。
#[allow(clippy::too_many_arguments)]
fn merge_domain_base(
    mapped: &mut [half::f16],
    raw: &[half::f16],
    width: usize,
    height: usize,
    x: i32,
    y: i32,
    base_kind: Option<FrameKind>,
    screens: &[DomainScreenFact],
    mask: Option<&[u8]>,
) {
    for s in screens {
        let ix0 = x.max(s.x);
        let iy0 = y.max(s.y);
        let ix1 = (x + width as i32).min(s.x + s.w);
        let iy1 = (y + height as i32).min(s.y + s.h);
        if ix1 <= ix0 || iy1 <= iy0 {
            continue;
        }
        let (mapped_screen, partial) = if s.hdr {
            match s.mapping {
                Some((m, p)) => (m, p),
                // 与 selection_blocks 的 fallback_kind 同口径：HDR 内容默认全映射，
                // SDR 内容默认全不映射（L2 只经此默认 M 档间接影响）。
                None => (matches!(base_kind, Some(FrameKind::Hdr)), false),
            }
        } else {
            // SDR 屏 PNG 恒直拷，mapped 结果与 raw 归一同值 → 不需覆盖。
            (true, false)
        };
        if mapped_screen && (!partial || mask.is_none()) {
            continue;
        }
        for row in iy0..iy1 {
            let rr = (row - y) as usize;
            for col in ix0..ix1 {
                let cc = (col - x) as usize;
                let idx = rr * width + cc;
                if idx >= width * height {
                    continue;
                }
                let use_raw = if !s.hdr || !mapped_screen {
                    true
                } else {
                    // 部分映射：mask 内映射 / mask 外 raw（与保存 PNG 的 carve 同口径）。
                    mask.map(|m| m.get(idx).copied().unwrap_or(0) == 0)
                        .unwrap_or(false)
                };
                if !use_raw {
                    continue;
                }
                let p = idx * 4;
                for c in 0..3 {
                    if let (Some(o), Some(r)) = (mapped.get_mut(p + c), raw.get(p + c)) {
                        *o = half::f16::from_f32(r.to_f32() / s.sdr_gain);
                    }
                }
                if let (Some(o), Some(r)) = (mapped.get_mut(p + 3), raw.get(p + 3)) {
                    *o = *r;
                }
            }
        }
    }
}

/// 构造域判定底图（归一 SDR 白=1 线性域）：
/// 1) `map_blocks_to_linear` 按 plan 的 base_kind/overrides 产出与保存 PNG 同源的
///    mapped 底图（HDR 内容映射/SDR 屏直拷/逐屏 M 档）；
/// 2) `merge_domain_base` 把未映射区换回 raw 归一（不钳 1）。
fn domain_base(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    adj: &ToneAdj,
    base_kind: Option<FrameKind>,
    overrides: Option<&[ScreenOverride]>,
    mask: Option<&[u8]>,
) -> Vec<half::f16> {
    let mut out = crate::core::snapshot::map_blocks_to_linear(
        &raw.data,
        raw.width,
        raw.height,
        x,
        y,
        adj,
        base_kind,
        overrides,
    );
    let facts: Vec<DomainScreenFact> = enumerate()
        .iter()
        .map(|m| DomainScreenFact {
            x: m.rect.x,
            y: m.rect.y,
            w: m.rect.width,
            h: m.rect.height,
            hdr: m.hdr.is_hdr,
            sdr_gain: if m.hdr.is_hdr {
                sdr_gain(m.hdr.sdr_white_nits)
            } else {
                1.0
            },
            mapping: if m.hdr.is_hdr {
                overrides
                    .and_then(|ov| ov.iter().find(|o| o.mon_x == m.rect.x && o.mon_y == m.rect.y))
                    .map(|o| (o.mapped.unwrap_or(false), o.partial))
            } else {
                None
            },
        })
        .collect();
    merge_domain_base(
        &mut out,
        &raw.data,
        raw.width as usize,
        raw.height as usize,
        x,
        y,
        base_kind,
        &facts,
        mask,
    );
    out
}

/// 全不映射域的判定底图：逐屏显式 `mapped=false`（不靠 base_kind 的默认档兜底）。
/// 连拍/快速截屏没有用户 M 档，统一按全不映射 + 最终域判定；若像旧实现那样传
/// overrides=None，`merge_domain_base` 会按 `base_kind=Hdr` 的默认档重新映射成
/// SDR，HDR 画面就会被误判 SDR → 永远只出 PNG（2026-12-17 用户反馈）。
fn domain_base_no_map(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    adj: &ToneAdj,
    base_kind: FrameKind,
) -> Vec<half::f16> {
    let mut out = crate::core::snapshot::map_blocks_to_linear(
        &raw.data,
        raw.width,
        raw.height,
        x,
        y,
        adj,
        Some(base_kind),
        None,
    );
    let facts: Vec<DomainScreenFact> = enumerate()
        .iter()
        .map(|m| DomainScreenFact {
            x: m.rect.x,
            y: m.rect.y,
            w: m.rect.width,
            h: m.rect.height,
            hdr: m.hdr.is_hdr,
            sdr_gain: if m.hdr.is_hdr {
                sdr_gain(m.hdr.sdr_white_nits)
            } else {
                1.0
            },
            // 显式全不映射：merge_domain_base 把 raw/sdr_gain 写回底图（不钳 1）。
            mapping: Some((false, false)),
        })
        .collect();
    merge_domain_base(
        &mut out,
        &raw.data,
        raw.width as usize,
        raw.height as usize,
        x,
        y,
        Some(base_kind),
        &facts,
        None,
    );
    out
}

/// 归一域底图（SDR 白=1）+ 标注合成 + 选区 alpha → 逐像素 over_sdr 判定。
/// 标注按 UI SDR 记号 anchor=1.0 合成，`cap=false`：标注自身亮度/色域可超 SDR；
/// 不透明 SDR 标注覆盖的 HDR 像素按合成结果自然不计，半透明看 α 混合后的像素。
fn domain_verdict(
    base: Vec<half::f16>,
    w: u32,
    h: u32,
    els: &[crate::anno_d2d::AnnoEl],
    alpha_from: Option<&CapturedFrame>,
) -> Result<FinalDomain, String> {
    let mut composed = if els.is_empty() {
        base
    } else {
        compose_export(&base, w, h, els, 1.0, false)?
    };
    if let Some(raw) = alpha_from {
        apply_selection_alpha(&mut composed, raw);
    }
    Ok(if composed_over_sdr(&composed, w, h) {
        FinalDomain::Hdr
    } else {
        FinalDomain::Sdr
    })
}

/// 逐像素扫描**最终合成帧**是否超 SDR（`06` 保存格式定稿）：
/// 输入已归一到 SDR 白=1（mapped 区由 PNG 映射链输出 0~1；raw 区已除以该屏
/// SDR 白；窗口取实际成品 PNG 解码）。任一通道 >1 或 <0（出 sRGB 色域）即 HDR
/// （阈值容差见 [`crate::core::display::over_sdr`]）。只统计 alpha > 0 的像素。
fn composed_over_sdr(composed: &[half::f16], w: u32, h: u32) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let fw = w as usize;
    for row in 0..h as usize {
        for col in 0..fw {
            let p = (row * fw + col) * 4;
            if p + 3 >= composed.len() {
                return false;
            }
            if composed[p + 3].to_f32() <= 0.0 {
                continue;
            }
            if over_sdr(
                [
                    composed[p].to_f32(),
                    composed[p + 1].to_f32(),
                    composed[p + 2].to_f32(),
                ],
                1.0,
            ) {
                return true;
            }
        }
    }
    false
}

/// 保存/复制统一原始帧源（B1）：
/// - 窗口模式：确认时重抓的 `WINDOW_FRAME_TAKE` 线性 f16 帧（与预览同帧同区域；
///   帧内是 raw scRGB、内缩/圆角 alpha 已烘焙），`x/y` 仍传帧在并集的**原点**
///   （供逐屏映射按屏块定位）。**不再**读取确认时暂存的 mapped 8-bit PNG——
///   窗口 PNG 的映射档必须由 plan 决定（D32），与普通选区同一条链；
/// - 其余（或窗口暂存缺失的异常降级）：`LATEST_FRAMES` 按选区几何裁剪。
fn raw_frame_for_save(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    window: bool,
) -> Result<std::sync::Arc<CapturedFrame>, String> {
    if window {
        if let Some((frame, _fw, _fh)) = window_frame_take() {
            return Ok(frame);
        }
        crate::nlog!("[save] 窗口模式无重抓暂存，回退原始帧裁剪（PNG 可能 2px 级差异）");
    }
    Ok(std::sync::Arc::new(crop_region_raw(x, y, w, h, shape, free_pts)?))
}

/// **最终合成帧的域判定入口**（`06` 保存格式定稿；D31/D32）：
/// 底图 = 按 M 档（plan.png_mapped / plan.screens）得到的最终图像底图——
/// 全映射 → mapped（SDR）图像；全不映射 → raw（按屏 SDR 白归一、不钳）；
/// 部分映射 → 逐屏/逐区按档（与保存 PNG 的覆盖/掩膜同源）——
/// 再合成标注（含不透明度混合）与选区 alpha，然后逐像素 over_sdr。
/// `window=true` 同样走这条链：帧源换成 `WINDOW_FRAME_TAKE` raw f16（见
/// [`raw_frame_for_save`]），底图/标注/域判定语义与普通选区完全一致。
///
/// F 不直接读 L2：映射结论来自 plan；仅 plan 缺映射结论时由同一门控兜底
/// （L2 → 默认 M 档 → base_kind），不额外看内容识别结果。
#[allow(clippy::too_many_arguments)]
pub fn final_domain(
    plan: &SavePlan,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    adj: &ToneAdj,
    exes: &[String],
    settings: Option<&Settings>,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    mask: Option<&[u8]>,
    window: bool,
) -> Result<FinalDomain, String> {
    let els = anno_els.unwrap_or(&[]);
    let raw_owned = raw_frame_for_save(x, y, w, h, shape, free_pts, window)?;
    let raw = raw_owned.as_ref();
    // 窗口模式不支持部分映射（前端 B2 禁用；后端防御性忽略 mask）。
    let mask = if window { None } else { mask };
    let (w, h) = (raw.width as i32, raw.height as i32);
    let (kind, _path, _mapped_overrides) =
        mapping_kind_and_overrides(raw, x, y, w, h, exes, settings, plan, mask.is_some());
    // F 的域判定只看**生效映射**：HDR 预览下 M=All 不参与（raw 底图，亮部超 SDR 白 →
    // Hdr → 出 HDR 容器）；PNG 导出仍按原 screen_overrides 做色调映射。
    let overrides = plan.effective_screen_overrides();
    let overrides_opt = if overrides.is_empty() {
        None
    } else {
        Some(overrides.as_slice())
    };
    let base = domain_base(raw, x, y, adj, Some(kind), overrides_opt, mask);
    domain_verdict(base, raw.width, raw.height, els, Some(raw))
}

/// 整帧原始数据（连拍：无形状/无标注）的最终域判定：按**全不映射**构造 raw 底图
/// （与 `burst::build_and_write` 的格式档位一致；不按 base_kind 默认全映射），
/// 再走与保存相同的标注合成 + 选区 alpha + over_sdr。
pub fn final_domain_from_frame(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    adj: &ToneAdj,
    base_kind: FrameKind,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
) -> Result<FinalDomain, String> {
    let els = anno_els.unwrap_or(&[]);
    let base = domain_base_no_map(raw, x, y, adj, base_kind);
    domain_verdict(base, raw.width, raw.height, els, Some(raw))
}


/// 选区内容判定（导出门控 2026-09 计划 §8.1 + 新方案 7.x 设置层接入）：选区
/// 中心屏 SDR → PureSdr（帧域 0~1，检测语义不适用；屏幕物理属性优先，设置层
/// 不介入）；HDR 屏 → 设置层查询链 route::resolve_kind（四态：黑名单直通 /
/// 白名单细分强制 / 白名单强制 HDR + 第二层判 / 未命中走判定层，scRGB 绝对
/// 亮度域语义）。跨屏选区以中心屏为准——SDR 屏块 0~1 域在检测中只会稀释
/// 占比，不影响 HDR 内容判定。
/// 覆盖仅本次会话有效（不落配置，前端会话状态承载）。
/// partial（定稿 10.3 手动覆盖语义，2026-10-13 决议单轨化）：true = 部分映射
/// 用户框选——设置层名单只决定初始状态，不介入部分映射，跳过四态直接走判定层
/// （区域映射类型 = 判定层结果；黑名单不再劫持用户框选区域）。
/// **D6（2026-12-13）**：单值用户覆盖参数已删除——覆盖只以逐屏列表
/// （`ScreenOverride`）进入像素链，gating 回归 `06 §1` 的 L2 口径。
/// 返回 (kind, 路由说明)（路由说明供日志归因）。
#[allow(clippy::too_many_arguments)] // 与命令层 1:1 透传签名（见 build_gated）
pub(crate) fn gated_kind_core(
    data: &[half::f16],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    exes: &[String],
    settings: Option<&Settings>,
    partial: bool,
) -> (FrameKind, &'static str) {
    let mons = enumerate();
    let (cx, cy) = (x + w / 2, y + h / 2);
    // content-HDR（2026-10-25 跨屏逐屏映射 §C·用户裁定根治隐患）：跨屏选区只要
    // intersect 到任一 HDR 屏即按 HDR 内容决议——旧实现只取中心屏，跨 HDR/SDR 选区
    // 中心落 SDR 段时误判 PureSdr → HDR 内容被强制直通压暗 + 丢 HDR 存档格式。
    // 优先中心屏（若 HDR）保单屏/中心-HDR 跨屏逐字节零回归；否则任一相交 HDR 屏；
    // 全不相交 HDR → 全区 SDR。与前端可见性矩阵 contentHdr（useSessionFlow
    // 2026-10-24）同口径。detect 输入由 screen_block_resolve 收窄到本 HDR 屏交块
    // （问题③块级统计隔离）。
    let hdr_src = mons
        .iter()
        .find(|m| {
            m.hdr.is_hdr
                && cx >= m.rect.x
                && cx < m.rect.x + m.rect.width
                && cy >= m.rect.y
                && cy < m.rect.y + m.rect.height
        })
        .or_else(|| {
            mons.iter().find(|m| {
                m.hdr.is_hdr
                    && x < m.rect.x + m.rect.width
                    && x + w > m.rect.x
                    && y < m.rect.y + m.rect.height
                    && y + h > m.rect.y
            })
        });
    let (kind, path) = match hdr_src {
        Some(m) => screen_block_resolve(data, x, y, w, h, m, exes, settings, partial),
        None => (FrameKind::PureSdr, "全区SDR"),
    };
    (kind, path)
}

/// 单屏交块内容决议（问题③块级统计隔离·content-HDR 逐屏·2026-10-25）：detect
/// 输入收窄到「选区 ∩ 该屏」交块子矩形（覆盖全选区时零拷贝直通，单屏零回归）
/// ——跨屏拼接帧的 SDR 归一域内容/短帧黑填充会污染 white_ref p99/peak/kind
/// （问题③终裁根因）。gated_kind_core 的 HDR 决议与 region_resolve 逐屏列表
/// 共用（严禁各算一套）。partial=true 走部分映射判定（跳过设置层名单）。
#[allow(clippy::too_many_arguments)] // 与 gated_kind_core 同族透传签名
fn screen_block_resolve(
    data: &[half::f16],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    m: &MonitorInfo,
    exes: &[String],
    settings: Option<&Settings>,
    partial: bool,
) -> (FrameKind, &'static str) {
    let bx0 = x.max(m.rect.x);
    let by0 = y.max(m.rect.y);
    let bx1 = (x + w).min(m.rect.x + m.rect.width);
    let by1 = (y + h).min(m.rect.y + m.rect.height);
    let (rx, ry) = ((bx0 - x) as usize, (by0 - y) as usize);
    let (rw, rh) = ((bx1 - bx0) as usize, (by1 - by0) as usize);
    let block = if rx == 0 && ry == 0 && rw == w as usize && rh == h as usize {
        None
    } else {
        crate::core::snapshot::extract_block_f16(data, w as usize, rx, ry, rw, rh)
    };
    let stat: &[half::f16] = block.as_deref().unwrap_or(data);
    let (mut kind, path) = if partial {
        route::resolve_kind_partial(stat, m.hdr.sdr_white_nits, hdr_peak_nits(&m.hdr))
    } else {
        route::resolve_kind(
            exes,
            settings,
            stat,
            m.hdr.sdr_white_nits,
            hdr_peak_nits(&m.hdr),
        )
    };
    // 【实验开关 2026-10-09】识别断开（用户实机取样）：判定推导路径分类恒 HDR；
    // 用户显式覆盖（不映射直通/映射强制）不受开关约束（名单语义优先）。
    if crate::core::hdr::tonemap::HDR_SCREEN_FORCE_HDR
        && matches!(
            path,
            "判定层" | "标记层:部分映射（区域类型=判定层）"
        )
        && kind != FrameKind::Hdr
    {
        crate::nlog!(
            "[save] 导出门控内容识别断开：{}（{}）→ 强制按 HDR 处理",
            kind.desc(),
            path
        );
        kind = FrameKind::Hdr;
    }
    (kind, path)
}

/// 逐屏初始决议结果（region_resolve 跨屏列表元素·2026-10-25 §C part1）：
/// 供前端初始化每屏 mappingChoice（HDR 内容→map-all、pureSdr→no-map）与置灰
/// （hdr=false 屏恒置灰）。num = **Windows 显示器编号**（`MonitorInfo::display_num`，
/// `06 §5` 第 6 条；不做阅读序重排，与 `display::plan` 的 `ScreenPlan.num` 同源）；
/// mon_x/mon_y = 屏矩形原点（ScreenOverride 键控回传用）。
pub(crate) struct ScreenKind {
    pub num: i32,
    pub mon_x: i32,
    pub mon_y: i32,
    pub hdr: bool,
    pub kind: FrameKind,
    pub path: &'static str,
}

/// 选区逐屏内容决议（§C part1）：返回选区 intersect 的各屏（按 **Windows 显示器
/// 编号** `display_num` 升序）的块级内容 kind。SDR 屏内容恒直通（PureSdr·映射语义
/// 不适用）；HDR 屏走块级统计隔离 detect（screen_block_resolve·与 gated_kind_core
/// 同源）。单屏→单元素。num 取全量枚举屏的 `display_num`——编号来自 Windows
/// 设备名而非选区子集重排，与 plan/overlay 监视器列表同源（同一物理屏同一编号）。
pub(crate) fn resolve_per_screen(
    data: &[half::f16],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    exes: &[String],
    settings: Option<&Settings>,
) -> Vec<ScreenKind> {
    let all = enumerate();
    let mut mons: Vec<&MonitorInfo> = all
        .iter()
        .filter(|m| {
            x < m.rect.x + m.rect.width
                && x + w > m.rect.x
                && y < m.rect.y + m.rect.height
            && y + h > m.rect.y
        })
        .collect();
    mons.sort_by_key(|m| m.display_num().max(1));
    mons.iter()
        .map(|m| {
            let hdr = m.hdr.is_hdr;
            let (kind, path) = if hdr {
                screen_block_resolve(data, x, y, w, h, m, exes, settings, false)
            } else {
                (FrameKind::PureSdr, "SDR屏直通")
            };
            ScreenKind {
                num: m.display_num().max(1),
                mon_x: m.rect.x,
                mon_y: m.rect.y,
                hdr,
                kind,
                path,
            }
        })
        .collect()
}

/// 逐屏覆盖 `mapped` 三态 ↔ FrameKind（只服务逐屏列表；D6 起不再有整帧单值入口）：
/// Some(true)=该 HDR 屏整片映射（INV 主链路）/ Some(false)=整片直通（PureSdr）/
/// None=该屏不覆盖（走判定层兜底）。旧字符串协议（"pureSdr"/"autoHdr"/"nativeHdr"）
/// 随 AHDR/THDR 细分连根删除。
pub(crate) fn mapped_to_kind(mapped: Option<bool>) -> Option<FrameKind> {
    mapped.map(|m| {
        if m {
            FrameKind::Hdr
        } else {
            FrameKind::PureSdr
        }
    })
}

/// FrameKind → 前端 key（region_resolve 初始状态返回口径·二值）。
pub(crate) fn kind_key(kind: FrameKind) -> &'static str {
    match kind {
        FrameKind::Hdr => "hdr",
        FrameKind::PureSdr => "pureSdr",
    }
}

/// 部分映射区域形状（定稿 10.3 手动区域化标定）：前端口径，坐标 = 选区
/// 物理像素（相对选区原点，与标注/裁剪同空间）。op = add（映射区）/
/// sub（从映射区挖除）；kind = rect（矩形）/ ellipse（椭圆）/ poly（任意形状
/// 点序列）。rect/ellipse 用包围盒 (x,y,w,h)；poly 用 pts（相对选区原点）。
#[derive(serde::Deserialize, Clone)]
pub struct MaskShape {
    pub op: String,
    pub kind: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(default)]
    pub pts: Vec<(i32, i32)>,
}

/// 光栅化部分映射区域列表 → 选区尺寸 u8 掩码（1 = 映射区，0 = 默认底
/// 不映射）。按列表顺序应用 add/sub（add 写 1 / sub 清 0，后序覆盖前序——
/// 与子工具栏增加/减去语义一致）。rect/ellipse 逐包围盒扫描；poly 逐行
/// even-odd 扫描线填充。越界点安全钳制。
pub(crate) fn rasterize_mask(w: u32, h: u32, shapes: &[MaskShape]) -> Vec<u8> {
    let mut mask = vec![0u8; (w as usize) * (h as usize)];
    for s in shapes {
        let add = s.op == "add";
        let x0 = s.x.max(0).min(w as i32);
        let y0 = s.y.max(0).min(h as i32);
        let x1 = (s.x + s.w).max(0).min(w as i32);
        let y1 = (s.y + s.h).max(0).min(h as i32);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let set = |mask: &mut Vec<u8>, px: usize, py: usize, v: u8| {
            if px < w as usize && py < h as usize {
                mask[py * w as usize + px] = v;
            }
        };
        match s.kind.as_str() {
            "rect" => {
                for py in y0..y1 {
                    for px in x0..x1 {
                        set(&mut mask, px as usize, py as usize, if add { 1 } else { 0 });
                    }
                }
            }
            "ellipse" => {
                let cx = (s.x + s.w) as f32 * 0.5;
                let cy = (s.y + s.h) as f32 * 0.5;
                let a = (s.w as f32 * 0.5).max(1.0);
                let b = (s.h as f32 * 0.5).max(1.0);
                for py in y0..y1 {
                    let dy = (py as f32 + 0.5 - cy) / b;
                    for px in x0..x1 {
                        let dx = (px as f32 + 0.5 - cx) / a;
                        if dx * dx + dy * dy <= 1.0 {
                            set(&mut mask, px as usize, py as usize, if add { 1 } else { 0 });
                        }
                    }
                }
            }
            _ => {
                // poly：逐行 even-odd 扫描线（像素中心 yc = py + 0.5 与各边求交）
                if s.pts.len() < 3 {
                    continue;
                }
                let pts: Vec<(f32, f32)> = s
                    .pts
                    .iter()
                    .map(|(px, py)| (*px as f32, *py as f32))
                    .collect();
                for py in y0..y1 {
                    let yc = py as f32 + 0.5;
                    let mut xs: Vec<f32> = Vec::new();
                    for i in 0..pts.len() {
                        let (ax, ay) = pts[i];
                        let (bx, by) = pts[(i + 1) % pts.len()];
                        if (ay <= yc && yc < by) || (by <= yc && yc < ay) {
                            let t = (yc - ay) / (by - ay);
                            xs.push(ax + t * (bx - ax));
                        }
                    }
                    xs.sort_by(|p, q| p.total_cmp(q));
                    for pair in xs.chunks_exact(2) {
                        let lo = pair[0].floor().max(x0 as f32);
                        let hi = pair[1].ceil().min(x1 as f32);
                        for px in lo as i32..hi as i32 {
                            set(&mut mask, px as usize, py as usize, if add { 1 } else { 0 });
                        }
                    }
                }
            }
        }
    }
    mask
}

/// 单像素 mask 判定（1.5 取色 mapped 部分映射态）：与 rasterize_mask 同语义
/// （列表顺序 add/sub 后序覆盖前序；rect/ellipse 包围盒 + 像素中心判定、poly
/// half-open 边 even-odd——全图光栅化对单次取色不必要）。px/py = 选区物理
/// 像素（相对选区原点，与 MaskShape 同空间）。
pub(crate) fn mask_at(shapes: &[MaskShape], px: i32, py: i32) -> bool {
    let mut inside = false;
    for s in shapes {
        if s.w <= 0 || s.h <= 0 {
            continue;
        }
        let hit = match s.kind.as_str() {
            "rect" => px >= s.x && px < s.x + s.w && py >= s.y && py < s.y + s.h,
            "ellipse" => {
                let cx = (s.x + s.w) as f32 * 0.5;
                let cy = (s.y + s.h) as f32 * 0.5;
                let a = (s.w as f32 * 0.5).max(1.0);
                let b = (s.h as f32 * 0.5).max(1.0);
                let dx = (px as f32 + 0.5 - cx) / a;
                let dy = (py as f32 + 0.5 - cy) / b;
                dx * dx + dy * dy <= 1.0
            }
            _ => {
                if s.pts.len() < 3 {
                    false
                } else {
                    let xc = px as f32 + 0.5;
                    let yc = py as f32 + 0.5;
                    let mut cross = 0;
                    for i in 0..s.pts.len() {
                        let (ax, ay) = (s.pts[i].0 as f32, s.pts[i].1 as f32);
                        let (bx, by) = (s.pts[(i + 1) % s.pts.len()].0 as f32, s.pts[(i + 1) % s.pts.len()].1 as f32);
                        if (ay <= yc && yc < by) || (by <= yc && yc < ay) {
                            let t = (yc - ay) / (by - ay);
                            if ax + t * (bx - ax) < xc {
                                cross += 1;
                            }
                        }
                    }
                    cross % 2 == 1
                }
            }
        };
        if hit {
            inside = s.op == "add";
        }
    }
    inside
}

/// carve 门控纯函数（可测，跨屏逐屏部分映射合并 2026-11-07）：给定逐屏覆盖
/// `override_screens`，判断左上角为 `(mon_x, mon_y)` 的 HDR 屏是否参与掩膜 carve
/// （mask 外覆写直通）。
/// - `None` = 旧整图语义，所有 HDR 屏均 carve（返回 true，单屏零回归）；
/// - `Some(scr)` = 仅带 `partial` 标志且物理矩形匹配的屏 carve（全映射/全不映射屏
///   整片结果已由 base 逐块产出，不得再 carve）。
fn screen_carves_partial(
    override_screens: Option<&[ScreenOverride]>,
    mon_x: i32,
    mon_y: i32,
) -> bool {
    match override_screens {
        None => true,
        Some(scr) => scr
            .iter()
            .any(|o| o.mon_x == mon_x && o.mon_y == mon_y && o.partial),
    }
}

/// 部分映射混合渲染（定稿 10.3）：mask 内 = 映射（region_tonemap_to_linear
/// 逐屏分派：HDR 屏块 INV/PureSdr、SDR 屏块直拷）；mask 外 = SDR 直通
/// （HDR 屏块按所在屏 sdr_white 缩放钳 1.0，与全不映射语义一致；SDR 屏块
/// 原域直拷即 mapped 原值）。输出线性 SDR 0~1 f16（与 png_from_raw 同域）。
/// base_kind（D6）：门控决议 kind，仅作逐屏列表未命中时的兜底；用户覆盖只走
/// `override_screens`（逐屏，单屏即长度 1）。
/// override_screens（跨屏逐屏部分映射合并 2026-11-07）：逐屏三态——全映射屏整片
/// 映射、全不映射屏整片直通、**仅 partial 屏**参与掩膜 carve（mask 外覆写直通）。
/// None = 旧整图部分映射语义（所有 HDR 屏均 carve），与单屏路径逐字节零回归。
#[allow(clippy::too_many_arguments)] // 与 build_gated/region_tonemap 同签名家族
pub(crate) fn tonemap_partial_masked(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    mask: &[u8],
    adj: &ToneAdj,
    base_kind: Option<FrameKind>,
    override_screens: Option<&[ScreenOverride]>,
) -> Vec<half::f16> {
    // 底图先按逐屏覆盖整片映射（partial 屏 mapped=true → 整片 HDR INV，下方再 carve 掩膜外；
    // 全不映射屏 mapped=false → 整片直通；override_screens=None → 回退整帧 base_kind）。
    let mut out = region_tonemap_to_linear(raw, x, y, adj, base_kind, override_screens);
    let fw = raw.width as usize;
    // mask 外像素在 HDR 屏块上覆写为 PureSdr 直通（k = 80/sdr_white 纯白点
    // 缩放钳 1——2026-10-22 用户裁定：自定义调整属 HDR→SDR 映射管线，不需要
    // 映射的 mask 外区不用任何调整，EV 不套）；SDR 屏块 mapped 已是原域直拷，
    // 无需处理。
    for m in &enumerate() {
        if !m.hdr.is_hdr {
            continue;
        }
        // 逐屏 carve 门控：override_screens=Some 时仅对 partial 标记屏 carve（其余 HDR 屏
        // 整片映射/直通已由 base 逐块产出，不得再 carve）；None 时全部 HDR 屏 carve（旧语义）。
        if !screen_carves_partial(override_screens, m.rect.x, m.rect.y) {
            continue;
        }
        let ix0 = x.max(m.rect.x);
        let iy0 = y.max(m.rect.y);
        let ix1 = (x + w).min(m.rect.x + m.rect.width);
        let iy1 = (y + h).min(m.rect.y + m.rect.height);
        if ix1 <= ix0 || iy1 <= iy0 {
            continue;
        }
        // 白点倍率的**唯一算法**在 `core::display::sdr_gain`（下限 1.0）——这里取
        // 其逆做「绝对域 → 归一 SDR」的纯白点缩放，不得在本文件重写公式（R4）。
        let k = 1.0 / sdr_gain(m.hdr.sdr_white_nits);
        for row in iy0..iy1 {
            for col in ix0..ix1 {
                let i = ((row - y) as usize) * fw + (col - x) as usize;
                if mask.get(i).copied().unwrap_or(0) != 0 {
                    continue;
                }
                let p = i * 4;
                for c in 0..3 {
                    out[p + c] = half::f16::from_f32(
                        (raw.data[p + c].to_f32().max(0.0) * k).clamp(0.0, 1.0),
                    );
                }
            }
        }
    }
    out
}

/// HDR 存档副本（JXR/TIFF）编码失败降级（定稿 15.1 WARN=降级）：记 WARN +
/// 空 Vec（落盘侧 is_empty 天然跳过），不拖垮 PNG 主输出保存成功。PNG 失败
/// 仍走 `?` 传播（主输出失效 = ERROR）——窗口/选区统一导出（build_gated）
/// 共用此降级口径。
fn degrade_archive(r: Result<Option<Vec<u8>>, String>, label: &str) -> Vec<u8> {
    match r {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => {
            crate::nlog_warn!("[save] {label} 编码失败，降级跳过（PNG 主输出不受影响）：{e}");
            Vec::new()
        }
    }
}

/// 导出门控多输出（save_capture **唯一**输出链，2026-09 计划 §8.1 + 批10）：
/// 帧源统一由 [`raw_frame_for_save`] 给出（选区裁剪 / 窗口重抓 f16 帧，B1）→
/// **读取 plan 结论**（D31：F=plan.formats，映射=plan.png_mapped/
/// 逐屏 screens；均不自判）→ 按 formats 逐项（png/jxr/tiff 各为独立开关）。
/// 旧 `gate_outputs(存组, hdr_formats)` 自读设置裁剪格式已删除：最终域 SDR 时
/// HDR 容器已在 `display::plan_formats` 中清零，这里只机械消费。
/// mask（部分映射，定稿 10.3）：映射 PNG 按区域混合渲染（mask 内映射 / mask 外
/// 直通），JXR/TIFF 仍为原始底片（HDR 存档语义）。
/// `plan`：唯一决策源——`formats` / `png_mapped` / 逐屏 `mapping` 由命令层与
/// `core::display` 给出；`png_mapped` 缺省才回退内容识别（仅映射兜底）。
/// `window`：窗口模式帧源 = `WINDOW_FRAME_TAKE` raw f16（与选区共用本函数与
/// 全部后续链；窗口不再有独立的 PNG/JXR/TIFF 构建路径，也不再直返暂存 PNG）。
/// 返回 (png, jxr, tiff)（未勾选为空 Vec）。
#[allow(clippy::too_many_arguments)]
pub fn build_gated(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shape: &str,
    free_pts: &[(i32, i32)],
    depth: u8,
    anno_els: Option<&[crate::anno_d2d::AnnoEl]>,
    adj: &ToneAdj,
    tiff_depth: TiffDepth,
    exes: &[String],
    settings: Option<&Settings>,
    plan: &SavePlan,
    mask: Option<&[u8]>,
    window: bool,
) -> Result<Outputs, String> {
    let raw_owned = raw_frame_for_save(x, y, w, h, shape, free_pts, window)?;
    let raw = raw_owned.as_ref();
    // 窗口模式不支持部分映射（前端 B2 禁用；后端防御性忽略 mask）。
    let mask = if window { None } else { mask };
    // 帧尺寸以实际帧为准（窗口帧 = 内缩后的重抓帧；选区 = w×h）。
    let (w, h) = (raw.width as i32, raw.height as i32);
    // 标注列表（2.6 契约：anno_els 后端渲染；空 = 无标注走纯底图路径）
    let els: &[crate::anno_d2d::AnnoEl] = anno_els.unwrap_or(&[]);
    // 决议与像素链同源（手动处理决议单轨化 2026-10-13）：决议 kind 恒以
    // base_kind 贯通像素链（png_from_raw_masked → region_tonemap_to_linear →
    // build_inv_map），像素链不再内部自判——消除门控轨与像素轨同帧矛盾
    // （21:19 会话「原生HDR」vs「纯SDR」双轨实锤）。
    // **R4/D31**：kind 来自 plan（缺映射结论才回退内容识别）；F 只来自 plan.formats。
    let (kind, path, overrides) =
        gate_from_plan_or_detect(raw, x, y, w, h, exes, settings, plan, mask.is_some());
    let overrides = if overrides.is_empty() {
        None
    } else {
        Some(overrides.as_slice())
    };
    let (want_png, want_jxr, want_tiff) = (plan.formats.png, plan.formats.jxr, plan.formats.tiff);
    if !want_jxr && !want_tiff {
        crate::nlog!(
            "[save] 导出门控：F 仅 PNG（png={} jxr={} tiff={} 来源={}）",
            want_png,
            want_jxr,
            want_tiff,
            path
        );
        let png = if want_png {
            // mask 贯通（定稿 10.3）：PureSdr 决议 + 部分映射 mask（防御场景）仍走
            // 区域混合渲染，不退化为全图统一处理
            png_from_raw_masked(
                raw, x, y, w, h, depth, anno_els, adj, Some(kind), overrides, mask,
            )?
        } else {
            Vec::new()
        };
        return Ok((png, Vec::new(), Vec::new()));
    }
    crate::nlog!(
        "[save] 导出门控：plan.formats 逐项（png={} jxr={} tiff={} 来源={} mask={}）",
        want_png,
        want_jxr,
        want_tiff,
        path,
        mask.is_some(),
    );
    // 逐项并行（C7 同口径）：未勾选项不启动编码线程
    let (png, jxr, tiff) = std::thread::scope(|s| {
        let jxr = want_jxr.then(|| s.spawn(|| jxr_from_raw(raw, x, y, w, h, els)));
        let tiff = want_tiff.then(|| s.spawn(|| tiff_from_raw(raw, x, y, w, h, els, tiff_depth)));
        let png = want_png.then(|| {
            png_from_raw_masked(raw, x, y, w, h, depth, anno_els, adj, Some(kind), overrides, mask)
        });
        (
            png.transpose(),
            jxr.map(|h| {
                h.join()
                    .map_err(|_| "JXR 编码线程异常".to_string())
                    .and_then(|r| r)
            })
            .transpose(),
            tiff.map(|h| {
                h.join()
                    .map_err(|_| "TIFF 编码线程异常".to_string())
                    .and_then(|r| r)
            })
            .transpose(),
        )
    });
    // PNG 主输出失败 = 保存失效（ERROR，? 传播）；JXR/TIFF 存档副本失败 = 降级
    // （定稿 15.1 WARN=降级：degrade_archive 记 WARN + 空 Vec，落盘 is_empty 跳过）
    Ok((
        png?.unwrap_or_default(),
        degrade_archive(jxr, "JXR"),
        degrade_archive(tiff, "TIFF"),
    ))
}

/// 连拍专用导出门控（连拍计划 §1：worker 复用管线逻辑，**不复制**）：与
/// `build_gated` 同口径（plan.format 逐项并行编码），差异仅在**帧源**——
/// 连拍帧来自 `core/burst.rs` 内存池槽（主动 pull 的焦点屏整屏），非会话 `LATEST_FRAMES`，
/// 故绕开 `crop_region_raw` 的会话就绪门/裁剪，直接以调用方构造好的整屏 `CapturedFrame`
/// 作 raw（x/y = 焦点屏矩形原点，w/h = 屏物理尺寸，raw.data len = w*h*4）。
/// 连拍语义无标注 / 无标记层覆盖 / 无部分映射（用户裁定④剔除第5层手动覆盖）——
/// `anno_els=None`、`mask=None`。
/// 名单层照常走（`exes`/`settings` 进 `gated_kind_core` → route 四态→判定层兜底）。
/// **D31**：`formats` 是调用方（burst）按 `display::plan_formats`（设置优先 →
/// 最终域）算定的容器结论；本函数不再读 `hdr_formats` 裁剪格式。
/// 返回 (png, jxr, tiff)（未勾选为空 Vec）；任一 Err 由调用方落兜底路径。
#[allow(clippy::too_many_arguments)] // 与 build_gated 同签名家族（透传口径）
pub(crate) fn build_gated_from_raw(
    raw: &CapturedFrame,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    depth: u8,
    adj: &ToneAdj,
    formats: SaveFormats,
    tiff_depth: TiffDepth,
    exes: &[String],
    settings: Option<&Settings>,
) -> Result<Outputs, String> {
    let (kind, path) = gated_kind_core(&raw.data, x, y, w, h, exes, settings, false);
    let (want_png, want_jxr, want_tiff) = (formats.png, formats.jxr, formats.tiff);
    if !want_jxr && !want_tiff {
        crate::nlog!(
            "[burst-worker] 导出门控：F 仅 PNG（png={} 来源={} {}）",
            want_png,
            kind.desc(),
            path
        );
        let png = if want_png {
            png_from_raw_masked(raw, x, y, w, h, depth, None, adj, Some(kind), None, None)?
        } else {
            Vec::new()
        };
        return Ok((png, Vec::new(), Vec::new()));
    }
    crate::nlog!(
        "[burst-worker] 导出门控：{}（{}）→ plan.formats 逐项（png={} jxr={} tiff={}）",
            kind.desc(),
        path,
        want_png,
        want_jxr,
        want_tiff,
    );
    let t_scope = std::time::Instant::now();
    let (png, jxr, tiff) = std::thread::scope(|s| {
        let jxr = want_jxr.then(|| s.spawn(|| jxr_from_raw(raw, x, y, w, h, &[])));
        let tiff = want_tiff.then(|| s.spawn(|| tiff_from_raw(raw, x, y, w, h, &[], tiff_depth)));
        let png = want_png
            .then(|| png_from_raw_masked(raw, x, y, w, h, depth, None, adj, Some(kind), None, None));
        (
            png.transpose(),
            jxr.map(|h| {
                h.join()
                    .map_err(|_| "JXR 编码线程异常".to_string())
                    .and_then(|r| r)
            })
            .transpose(),
            tiff.map(|h| {
                h.join()
                    .map_err(|_| "TIFF 编码线程异常".to_string())
                    .and_then(|r| r)
            })
            .transpose(),
        )
    });
    // 分段打点（性能裁决门）：三格式 scope 总段（PNG 内部分段另见 png_from_raw_masked，
    // JXR/TIFF 为整体）——与 burst 停手汇总的构建/写盘三段均值互补。
    crate::nlog_debug!(
        "[save][probe] 三格式构建总段 {}ms（png={} jxr={} tiff={}）",
        t_scope.elapsed().as_millis(),
        want_png,
        want_jxr,
        want_tiff
    );
    Ok((
        png?.unwrap_or_default(),
        degrade_archive(jxr, "JXR"),
        degrade_archive(tiff, "TIFF"),
    ))
}

/// 2.6 显示导出合流（决策 #12·2026-10-19）：导出 = compose 的另一种结果去向——
/// 在导出线程（spawn_blocking）内创建独立离屏 D3D11/D2D1 设备（查证门④：线程级
/// COM MTA + 不共享主设备免跨线程 immediate context 串行同步）→ base 上传 ping →
/// `compose(els, None, None, 1.0, None, None)`（selected/hover/caret/eraser 全 None
/// → UI 覆盖 Pass 整段跳过·导出无光晕/虚线框/光标）→ CopyResource→Staging→Map
/// 逐行读回（RowPitch 用 Map 返回值·driver 可能 padding·严禁「宽×8B」推算）。
///
/// 域：base 随输出格式（TIFF/JXR = raw HDR 全值；PNG = tonemap SDR 0~1）；标注
/// 在 compose 内按元素 brightness 渲染（D2D1 FP16 全值·可 >1.0，探针
/// anno_brightness_scrgb_gt1_smoke 实证无截顶）；越界处理由 `cap` 分域：归一 SDR 域
/// （PNG）在 compose Over 内**等比保色相封顶** rgb×a/max3(rgb)（2026-10-28 根治旧
/// 逐通道截顶致亮橙变黄绿；下游编码器 OETF LUT clamp 仅兑非法值，不再参与色相）；
/// raw 域（TIFF/JXR）不钳达绝对亮度。
///
/// 尺寸防御：w/h ≤ 16384（D3D11 2D 纹理上限）。els 空直接返回 base（免离屏设备开销）。
///
/// `anchor`：标注锚定标量（不变量：标注只 ×anchor·见 `anno_anchor`）——compose Over pass
/// 对标注恒做 `anno.rgb × anchor`（保预乘·保 Over/alpha）。按输出域给值：
/// PNG（base 已 tonemap 归一 SDR 0~1）→ 1.0；TIFF/JXR（base raw scRGB 全值）→
/// white_scale=sdr_white/80（与 jxr_sdr_balance 底图提亮同口径·WYSIWYG）。
/// `cap`：越界等比封顶启用，与 anchor 的 `is_sdr_domain` 同判定（PNG=true / TIFF·JXR
/// =false）：归一 SDR 域 >1 无意义，封顶保色相；raw 域绝对亮度不钳。
/// 导出链 base 恒**单域**（JXR/TIFF 的 SDR 屏块已由 `boost_sdr_blocks` 提到与 HDR
/// 屏同的绝对亮度域）→ 整帧一个 anchor 即正确；显示链混合拓扑的底图是逐区域双域，
/// 走 compose `set_anno_anchor_regions` 逐像素选值，不经本函数。
pub fn compose_export(
    base: &[half::f16],
    w: u32,
    h: u32,
    els: &[crate::anno_d2d::AnnoEl],
    anchor: f32,
    cap: bool,
) -> Result<Vec<half::f16>, String> {
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err(format!(
            "compose_export 尺寸越界 {w}x{h}（D3D11 纹理上限 16384）"
        ));
    }
    let want = (w as usize) * (h as usize) * 4;
    if base.len() < want {
        return Err(format!("compose_export base 长度 {} < {want}（w×h×4）", base.len()));
    }
    // 无标注：直接返回 base（常见场景·免离屏设备）
    if els.is_empty() {
        return Ok(base[..want].to_vec());
    }
    unsafe {
        // 查证门④：线程 COM MTA（D2D1CreateFactory 前置；已初始化/已 STA 返回
        // S_FALSE / RPC_E_CHANGED_MODE 不致命——本函数恒由 spawn_blocking 承载）。
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // 独立离屏设备（不共享 hdr_layer 主设备——隔离免同步）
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
        .map_err(|e| format!("compose_export 离屏设备创建失败: {e}"))?;
        let device = device.ok_or_else(|| "compose_export 设备未创建".to_string())?;
        let d3dctx = d3dctx.ok_or_else(|| "compose_export 上下文未创建".to_string())?;
        let mut cp = crate::compose::ComposePipeline::new(&device, &d3dctx, w, h)
            .map_err(|e| format!("compose_export ComposePipeline 失败: {e}"))?;
        let at = crate::anno_d2d::AnnoTarget::new(&device, &d3dctx, w, h)
            .map_err(|e| format!("compose_export AnnoTarget 失败: {e}"))?;
        // 标注锚定（不变量：标注只 ×anchor）：anno.rgb × anchor（保 Over/alpha）；
        // 越界按 cap 分域等比封顶（归一 SDR 域 true）/不钳（raw 域 false）。
        // anchor/cap 由调用方按输出域给：PNG=1.0+true / TIFF·JXR=white_scale+false。
        cp.set_anno_anchor(anchor, cap);
        // base 上传 ping（DEFAULT 纹理 UpdateSubresource·f16 RGBA 紧凑行距 w×8）
        let res: windows::Win32::Graphics::Direct3D11::ID3D11Resource = cp
            .ping_tex()
            .clone()
            .cast()
            .map_err(|e| format!("compose_export ping cast 失败: {e}"))?;
        d3dctx.UpdateSubresource(
            &res,
            0,
            None,
            base.as_ptr() as *const _,
            w * 8, // SrcRowPitch：w 像素 × 8B
            0,
        );
        // compose：全 None → UI 覆盖 Pass 整段跳过（导出无 UI）
        crate::compose::compose(&mut cp, &at, els, None, None, 1.0, None, None)
            .map_err(|e| format!("compose_export compose 失败: {e}"))?;
        // 整幅读回：CopyResource → staging → Map → RowPitch 逐行
        let desc = D3D11_TEXTURE2D_DESC {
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
        let mut st: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut st))
            .map_err(|e| format!("compose_export staging 纹理失败: {e}"))?;
        let st = st.ok_or_else(|| "compose_export staging 未创建".to_string())?;
        let dst: windows::Win32::Graphics::Direct3D11::ID3D11Resource =
            st.cast().map_err(|e| format!("compose_export dst cast 失败: {e}"))?;
        let src: windows::Win32::Graphics::Direct3D11::ID3D11Resource = cp
            .ping_tex()
            .clone()
            .cast()
            .map_err(|e| format!("compose_export src cast 失败: {e}"))?;
        d3dctx.CopyResource(&dst, &src);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        d3dctx
            .Map(&dst, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| format!("compose_export Map 读回失败: {e}"))?;
        let row_pitch = mapped.RowPitch as usize;
        let mut out = vec![half::f16::from_f32(0.0); want];
        // 逐行拷贝用 Map 返回的 RowPitch（driver 可能 padding）
        for row in 0..h as usize {
            let src_row = mapped.pData.add(row * row_pitch) as *const u16;
            for col in 0..(w as usize) * 4 {
                out[row * (w as usize) * 4 + col] =
                    half::f16::from_bits(src_row.add(col).read());
            }
        }
        d3dctx.Unmap(&dst, 0);
        Ok(out)
    }
}

/// 文件系统非法字符清洗：\ / : * ? " < > | 与控制符 → _（Windows 文件名限制）。
fn sanitize_name_part(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn mode_cn(mode: &str) -> &'static str {
    match mode {
        "window" => "窗口",
        "fullscreen" => "全屏",
        "burst_fallback" => "连拍兜底",
        _ => "区域",
    }
}

/// 原始模板渲染（不做空模板兜底）：内置键。
/// **模板语法**：单个 `{键}` 只在键已知时展开（未知键原样保留）；`{{` / `}}`
/// 是转义，输出字面量 `{` / `}`。胶囊编辑器把手动输入的 `{`/`}` 序列化为
/// `{{`/`}}`——因此手动输入的 `{日期}` 不会被当作变量（加变量只能点变量胶囊）。
fn render_name_template(template: &str, mode: &str, app: &str, title: &str, mon: &str) -> String {
    let st = unsafe { GetLocalTime() };
    let mode_cn = mode_cn(mode);
    let mon_cn = sanitize_name_part(mon);
    let mut vars: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let reps: [(&str, String); 14] = [
        ("{日期}", format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay)),
        ("{时间}", format!("{:02}{:02}{:02}", st.wHour, st.wMinute, st.wSecond)),
        ("{年}", format!("{:04}", st.wYear)),
        ("{月}", format!("{:02}", st.wMonth)),
        ("{日}", format!("{:02}", st.wDay)),
        ("{时}", format!("{:02}", st.wHour)),
        ("{分}", format!("{:02}", st.wMinute)),
        ("{秒}", format!("{:02}", st.wSecond)),
        ("{应用名}", sanitize_name_part(app)),
        ("{窗口标题}", sanitize_name_part(title)),
        ("{显示器名}", mon_cn.clone()),
        ("{屏幕}", mon_cn),
        ("{序号}", String::new()),
        ("{模式}", mode_cn.to_string()),
    ];
    for (k, v) in reps {
        vars.insert(k.trim_matches(['{', '}']).to_string(), v);
    }
    // 扫描模板：{{ / }} 是转义字面花括号；{key} 只有 key 在 vars 中才替换。
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
                out.push('{');
                continue;
            }
            let mut key = String::new();
            let mut closed = false;
            while let Some(&ch) = chars.peek() {
                if ch == '}' {
                    chars.next();
                    closed = true;
                    break;
                }
                if ch == '{' || ch.is_whitespace() {
                    break;
                }
                key.push(ch);
                chars.next();
            }
            if closed {
                if let Some(v) = vars.get(&key) {
                    out.push_str(v);
                } else {
                    out.push('{');
                    out.push_str(&key);
                    out.push('}');
                }
            } else {
                out.push('{');
                out.push_str(&key);
            }
            continue;
        }
        if c == '}' {
            if chars.peek() == Some(&'}') {
                chars.next();
            }
            out.push('}');
            continue;
        }
        out.push(c);
    }
    out
}

/// 文件名模板渲染（不含扩展名）。未知 {xxx} 原样保留；替换后为空回退默认
/// `屏幕截图_YYYY-MM-DD_HHMMSS`（不包含截图模式；模式仍可作为 {模式} 变量使用）。
pub fn build_filename(template: &str, mode: &str, app: &str, title: &str, mon: &str) -> String {
    let st = unsafe { GetLocalTime() };
    let out = render_name_template(template, mode, app, title, mon);
    let out = out.trim().to_string();
    if out.is_empty() {
        format!(
            "屏幕截图_{:04}-{:02}-{:02}_{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    } else {
        out
    }
}

/// 设置页文件命名预览（示例上下文，与真实保存同一套渲染核心）：
/// 示例窗口标题 `哔哩哔哩 - 某个视频 - Google Chrome`、应用名 `chrome`、模式「区域」。
/// 预览不读写文件、不依赖当前前台窗口（设置页打开时前台就是设置窗）。
pub fn preview_filename(template: &str) -> String {
    const SAMPLE_APP: &str = "chrome";
    const SAMPLE_TITLE: &str = "哔哩哔哩 - 某个视频 - Google Chrome";
    build_filename(template, "region", SAMPLE_APP, SAMPLE_TITLE, "主屏")
}

/// 保存子目录模板：空 = 平铺；与文件名共用内置变量（14 键）。可含 `/` 分层；
/// 每段清洗非法字符、丢弃空段与 `.`/`..`、去首尾空格与尾点，防路径穿越。
pub fn grouping_dir(
    root: &Path,
    template: &str,
    mode: &str,
    app: &str,
    title: &str,
    mon: &str,
) -> Result<PathBuf, String> {
    if template.trim().is_empty() {
        return Ok(root.to_path_buf());
    }
    // 与文件名同一渲染核心（内置键同名同义）。
    let rendered = render_name_template(template, mode, app, title, mon);
    let mut dir = root.to_path_buf();
    for seg in rendered.split(['/', '\\']) {
        let seg = sanitize_name_part(seg);
        let seg = seg.trim().trim_end_matches([' ', '.']);
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        dir.push(seg);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建保存子目录失败：{e}"))?;
    Ok(dir)
}

/// 保存目录：设置自定义目录优先（配置 save_dir，2026-09-02 设置重写），
/// 空回退默认 `%USERPROFILE%\Pictures\Screenshots`（对应设置「图片/截图」）。
/// 不存在自动创建（创建失败如实报错——目录不可写时保存必须可观测失败）。
pub fn ensure_save_dir(custom: &str) -> Result<PathBuf, String> {
    let dir = if custom.trim().is_empty() {
        let home = std::env::var("USERPROFILE")
            .map_err(|_| "USERPROFILE 环境变量缺失，无法确定保存目录".to_string())?;
        PathBuf::from(home).join("Pictures").join("Screenshots")
    } else {
        PathBuf::from(custom)
    };
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("创建保存目录 {} 失败: {e}", dir.display()))?;
    Ok(dir)
}

// ── 落盘健壮性（问题一根治）：原子写单一真源 + 盘满识别 + 一次性熔断 ──────────
// 背景：C 盘满触发 ERROR_DISK_FULL(112)，旧 write_file 用 std::fs::write 失败留
// 0 字节废片、逐帧刷数十条相同 ERROR 无熔断。以下以「同目录 tmp + sync + rename」
// 原子落盘（任一步失败删 tmp，杜绝残缺），并用 raw_os_error 精确识别盘满（不用
// ErrorKind::StorageFull——io_error_more 未稳定特性），命中即置进程级熔断 +
// 一次性告警；热键重按做轻量余量预检，已腾空间则自动复位（不后台轮询磁盘）。

/// 盘满熔断标志（进程级）：命中盘满置真 → 连拍停止入队、后续帧直接跳过。
static DISK_FULL_BREAKER: AtomicBool = AtomicBool::new(false);
/// 一次性日志告警位（避免逐帧刷屏）：熔断期间只记一条 ERROR，复位时清。
static DISK_FULL_ALERTED: AtomicBool = AtomicBool::new(false);
/// 一次性「用户可见告警」待消费位：熔断首触发置真，UI 层 take 后弹一次提示。
static DISK_FULL_UI_PENDING: AtomicBool = AtomicBool::new(false);
/// 原子写 tmp 名序号（进程级）：并发写同目录时保证 tmp 名唯一（杜绝 tmp 互撞）。
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 盘满错误判定：ERROR_DISK_FULL(112) / ERROR_HANDLE_DISK_FULL(39)。
/// ⚠ 不用 `ErrorKind::StorageFull`（仍是 `io_error_more` 未稳定特性，版本陷阱）。
pub fn is_disk_full(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(112) | Some(39))
}

/// 保存失败原因分类（Part A 单一真源·纯函数可测）：把裸 `io::Error` 归类为一句用户
/// 可读短原因。全通道共用——主保存 toast（write_file 原因前置）+ 连拍原生 toast
/// （burst.rs `Outcome::Rejected(reason)` 携带）。以 Windows `raw_os_error` 码为准
/// （延续 is_disk_full「不用未稳定 ErrorKind::StorageFull」纪律）；未归类兜底「写盘失败」。
/// ⚠ 仅用于**裸 io::Error**：ensure_space 已自带友好原因串，直接原样传播不套此函数
/// （防「磁盘空间不足（…）（…）」重复括号）。
pub fn classify_fail_reason(e: &std::io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(112) | Some(39) => "磁盘空间已满", // ERROR_DISK_FULL / ERROR_HANDLE_DISK_FULL
        Some(5) => "无写入权限",                 // ERROR_ACCESS_DENIED
        Some(32) => "文件被占用",                // ERROR_SHARING_VIOLATION
        Some(2) | Some(3) => "保存路径无效",     // ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND
        _ => "写盘失败",
    }
}

/// 目录所在卷的可用字节（当前用户配额口径，GetDiskFreeSpaceExW）。
/// None = 查询失败（目录不存在/权限等）——上层按「未知」降级，不阻断落盘。
pub fn volume_available_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free: u64 = 0;
    // 安全包装（windows 0.62）：BOOL 返回 → Result<()>；[out,optional] 出参 → Option<*mut u64>。
    let ok = unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) };
    ok.ok().map(|()| free)
}

/// 单帧无压缩估算字节（w×h×8 = RGBA FP16）：连拍会话启动前余量预检用。
pub fn frame_estimate_bytes(w: u32, h: u32) -> u64 {
    (w as u64).saturating_mul(h as u64).saturating_mul(8)
}

/// 盘满熔断是否已触发（连拍入队/编码短路读此，零延迟）。
pub fn disk_full_tripped() -> bool {
    DISK_FULL_BREAKER.load(Ordering::Acquire)
}

/// 命中盘满：置熔断 + 一次性告警（日志一条、UI 提示待发一次）。幂等——熔断
/// 期间反复调用不重复告警。
pub fn note_disk_full(dir: &Path) {
    DISK_FULL_BREAKER.store(true, Ordering::Release);
    if !DISK_FULL_ALERTED.swap(true, Ordering::AcqRel) {
        DISK_FULL_UI_PENDING.store(true, Ordering::Release);
        let mb = volume_available_bytes(dir).map(|b| b / (1024 * 1024)).unwrap_or(u64::MAX);
        crate::nlog_err!(
            "[save][盘满熔断] 写盘失败 ERROR_DISK_FULL —— 已熔断（连拍暂停入队，不再逐帧刷错）；卷剩余约 {mb} MB，清理磁盘后重按连拍热键自动恢复"
        );
    }
}

/// 取「用户可见盘满告警」待消费位（UI 层调用）：返回 true 恰好一次/每轮熔断，
/// 消费后复位——避免用户每次重按都弹窗。
pub fn take_disk_full_ui_alert() -> bool {
    DISK_FULL_UI_PENDING.swap(false, Ordering::AcqRel)
}

/// 熔断复位（热键重按预检）：卷余量 ≥ need 才复位（清熔断/告警/UI 位）。
/// 返回 true = 本次完成复位（已腾出空间，恢复落盘）。
pub fn reset_disk_full_if_space(dir: &Path, need_bytes: u64) -> bool {
    if !DISK_FULL_BREAKER.load(Ordering::Acquire) {
        return false;
    }
    match volume_available_bytes(dir) {
        Some(avail) if avail >= need_bytes => {
            DISK_FULL_BREAKER.store(false, Ordering::Release);
            DISK_FULL_ALERTED.store(false, Ordering::Release);
            DISK_FULL_UI_PENDING.store(false, Ordering::Release);
            crate::nlog!(
                "[save][盘满熔断] 已腾出空间（{} MB ≥ 需求 {} MB）→ 复位熔断，恢复落盘",
                avail / (1024 * 1024),
                need_bytes / (1024 * 1024)
            );
            true
        }
        _ => false,
    }
}

/// 落盘前余量预检（早失败，不产废片）：可用 < need 则置熔断 + Err；查询失败
/// （None）不阻断（降级——真满时 atomic_write_with 仍会兜底熔断）。
pub fn ensure_space(dir: &Path, need_bytes: u64) -> Result<(), String> {
    if let Some(avail) = volume_available_bytes(dir) {
        if avail < need_bytes {
            note_disk_full(dir);
            return Err(format!(
                "磁盘空间不足：需约 {} MB，卷仅剩 {} MB",
                need_bytes / (1024 * 1024),
                avail / (1024 * 1024)
            ));
        }
    }
    Ok(())
}

/// 解析保存目录路径（**不创建**——供热键回调微秒级余量预检；建目录留给落盘时
/// ensure_save_dir）。仅 USERPROFILE 缺失且用默认目录时返回 None。
pub fn resolve_save_dir(custom: &str) -> Option<PathBuf> {
    if custom.trim().is_empty() {
        std::env::var("USERPROFILE")
            .ok()
            .map(|home| PathBuf::from(home).join("Pictures").join("Screenshots"))
    } else {
        Some(PathBuf::from(custom))
    }
}

/// 原子落盘单一真源：同目录 `{path}.{seq}.tmp` → `write_fn` → flush + sync_all →
/// rename 到终名；**任一步失败即删 tmp**（杜绝 0 字节/残缺废片），命中盘满置熔断。
/// ⚠ tmp 与终名**同目录（同卷）**——跨卷 rename 会退化为拷贝、失去原子性。
/// `write_fn` 只需写内容（flush/sync/rename/清理由本函数统一负责）。
pub fn atomic_write_with<F>(path: &Path, write_fn: F) -> std::io::Result<()>
where
    F: FnOnce(&mut std::fs::File) -> std::io::Result<()>,
{
    use std::io::Write;
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = {
        let mut s = path.as_os_str().to_os_string();
        s.push(format!(".{seq}.tmp"));
        PathBuf::from(s)
    };
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        write_fn(&mut f)?;
        f.flush()?;
        f.sync_all()
    })();
    match written.and_then(|()| std::fs::rename(&tmp, path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp); // 失败必清 tmp（不留残缺）
            if is_disk_full(&e) {
                if let Some(dir) = path.parent() {
                    note_disk_full(dir);
                }
            }
            Err(e)
        }
    }
}

/// 落盘：目录 + 基础名 + 扩展名。基础名已存在（同秒重名）自动追加序号
/// （_2/_3/...）——不覆盖既有文件（用户裁定）。经 atomic_write_with 原子落盘
/// （同目录 tmp + sync + rename，失败删 tmp 不留废片）；落盘前按精确字节数
/// 做余量预检（早失败）。
pub fn write_file(dir: &Path, base: &str, ext: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    ensure_space(dir, bytes.len() as u64)?;
    // create_new 原子占名：连拍多 worker 同秒同名时，只有一个能创建成功，其余自动
    // 换 _2/_3…；旧实现 exists()→rename 的 TOCTOU 会让后写覆盖前写（实测 8 帧丢成 3 帧）。
    use std::io::Write;
    let mut n = 1u32;
    loop {
        let path = if n == 1 {
            dir.join(format!("{base}.{ext}"))
        } else {
            dir.join(format!("{base}_{n}.{ext}"))
        };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let written = file
                    .write_all(bytes)
                    .and_then(|()| file.flush())
                    .and_then(|()| file.sync_all());
                drop(file);
                if let Err(e) = written {
                    let _ = std::fs::remove_file(&path);
                    if is_disk_full(&e) {
                        note_disk_full(dir);
                    }
                    crate::nlog_err!("[save] 写文件 {} 失败: {e}", path.display());
                    return Err(format!("{}（{}）", classify_fail_reason(&e), path.display()));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                n += 1;
                continue;
            }
            Err(e) => {
                if is_disk_full(&e) {
                    note_disk_full(dir);
                }
                crate::nlog_err!("[save] 创建文件 {} 失败: {e}", path.display());
                return Err(format!("{}（{}）", classify_fail_reason(&e), path.display()));
            }
        }
    }
}


/// 连拍格式子目录名（Part B 命名单一真源·纯函数可测）：png/jxr/tiff → 大写格式名；
/// fallback/未知 → 保底（用户开关 organize_by_format 开启时，兜底 TIFF 单独一夹、与格式夹同级）。
pub fn burst_folder_name(bucket: &str) -> &'static str {
    match bucket {
        "png" => "PNG",
        "jxr" => "JXR",
        "tiff" => "TIFF",
        _ => "保底",
    }
}

/// 连拍会话启动统一预建格式子目录（Part B 性能：避免每帧 create_dir_all 系统调用）：
/// organize=false 无操作（平铺）；按 PNG(PureSdr 恒出)+保底(兜底恒需)+JXR/TIFF(按
/// hdr_formats) 预建，未选格式不建空目录。仅 burst.rs 会话启动调用一次。
pub fn precreate_burst_dirs(root: &Path, hdr: HdrFormats, organize: bool) -> Result<(), String> {
    if !organize {
        return Ok(());
    }
    let mut buckets = vec!["png", "fallback"];
    if hdr.jxr {
        buckets.push("jxr");
    }
    if hdr.tiff {
        buckets.push("tiff");
    }
    for b in buckets {
        let dir = root.join(burst_folder_name(b));
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("创建连拍分类目录 {} 失败: {e}", dir.display()))?;
    }
    Ok(())
}

/// 连拍写盘瞬间纯路径拼接（Part B·无 IO·子目录已由 precreate_burst_dirs 会话启动预建）：
/// organize=false → root 平铺（现状）；true → root/{格式子目录}。仅 burst.rs 读取此开关。
pub fn burst_out_dir(root: &Path, bucket: &str, organize: bool) -> PathBuf {
    if organize {
        root.join(burst_folder_name(bucket))
    } else {
        root.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::display::plan_formats;

    #[test]
    fn write_file_concurrent_same_base_never_overwrites() {
        let dir = std::env::temp_dir().join(format!(
            "nahida_write_race_{}_{}",
            std::process::id(),
            crate::core::capture::monotonic_micros()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut hs = Vec::new();
        for i in 0..8u8 {
            let d = dir.clone();
            hs.push(std::thread::spawn(move || {
                write_file(&d, "same", "bin", &[i; 16]).unwrap()
            }));
        }
        let paths: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        let mut uniq: Vec<_> = paths.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), 8, "并发同名写必须产生 8 个不同文件: {paths:?}");
        for p in &paths {
            assert!(p.exists());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn screen_carves_partial_gating() {
        // 逐屏 carve 门控：A=(-1920,0) partial、B=(0,0) 全映射(mapped=true,partial=false)、
        // C=(0,0) 全不映射（由不同覆盖表达），未列屏 D 不参与。
        let scr = [
            ScreenOverride { mon_x: -1920, mon_y: 0, mapped: Some(true), partial: true },
            ScreenOverride { mon_x: 0, mon_y: 0, mapped: Some(true), partial: false },
        ];
        // None = 旧整图语义：所有 HDR 屏均 carve。
        assert!(screen_carves_partial(None, -1920, 0));
        assert!(screen_carves_partial(None, 0, 0));
        assert!(screen_carves_partial(None, 3840, 0));
        // Some：仅 partial 标记且矩形匹配的屏 carve。
        assert!(screen_carves_partial(Some(&scr), -1920, 0), "A=partial 应 carve");
        assert!(!screen_carves_partial(Some(&scr), 0, 0), "B=全映射不应 carve");
        assert!(!screen_carves_partial(Some(&scr), 3840, 0), "未列屏不应 carve");
        // 同位置不同 y 不匹配（按物理矩形左上角全等）。
        assert!(!screen_carves_partial(Some(&scr), -1920, 100), "y 不匹配不应 carve");
        // 空覆盖：任何屏都不 carve。
        assert!(!screen_carves_partial(Some(&[]), -1920, 0));
    }

    #[test]
    fn filename_template_empty_falls_back_to_screenshot_timestamp_without_mode() {
        // 时间来自系统时钟无法固定断言数值；只验证默认形状，且不带截图模式
        let name = build_filename("", "region", "", "", "");
        assert!(name.starts_with("屏幕截图_"), "实际: {name}");
        assert_eq!(name.chars().count(), 22, "屏幕截图_YYYY-MM-DD_HHMMSS 长度，实际: {name}");
        for m in ["window", "fullscreen", "burst_fallback"] {
            let other = build_filename("", m, "", "", "");
            assert!(other.starts_with("屏幕截图_"), "实际: {other}");
            assert!(!other.contains("区域") && !other.contains("窗口") && !other.contains("全屏"));
        }
    }

    #[test]
    fn filename_template_variables_and_sanitize() {
        // 模板变量替换 + 非法字符清洗：窗口标题中的 : 应被替换为 _
        let name = build_filename("截图_{应用名}_{窗口标题}", "region", "chrome", "a:b*c", "");
        assert_eq!(name, "截图_chrome_a_b_c");
        // 未知变量原样保留（用户自定义字面量）
        let name2 = build_filename("{未知}_{模式}", "window", "", "", "");
        assert_eq!(name2, "{未知}_窗口");
    }

    /// 手动输入的英文花括号必须按普通文字处理：胶囊编辑器把手动 `{`/`}` 转义为
    /// `{{`/`}}`；只有单个 `{键}` 且键是已知变量（点胶囊插入）才展开。
    #[test]
    fn literal_braces_survive_unless_inserted_as_token() {
        assert_eq!(build_filename("{{日期}}", "region", "", "", ""), "{日期}");
        assert_eq!(build_filename("A{未知}B", "region", "", "", ""), "A{未知}B");
        assert_eq!(
            build_filename("{{模式}}_{模式}", "region", "chrome", "", "主屏"),
            "{模式}_区域"
        );
        // 分类目录同样支持转义字面花括号。
        let dir = temp_subdir("literal-braces");
        let grouped = grouping_dir(&dir, "{{日期}}", "region", "", "", "").unwrap();
        assert!(grouped.ends_with("{日期}"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 命名与分类共用内置变量，模拟一次真实落盘（分类目录 + 文件名）。
    #[test]
    fn filename_and_folder_share_builtin_variables() {
        let title = "哔哩哔哩 - 某个视频 - Google Chrome";
        let dir = temp_subdir("template-parity");
        let grouped = grouping_dir(&dir, "{应用名}/{模式}", "region", "chrome", title, "主屏").unwrap();
        assert!(grouped.parent().unwrap().ends_with("chrome"));
        assert!(grouped.ends_with("区域"));
        assert!(grouped.is_dir());
        let name = build_filename("{应用名}_{模式}", "region", "chrome", title, "主屏");
        assert_eq!(name, "chrome_区域");
        let saved = write_file(&grouped, &name, "png", b"x").unwrap();
        assert_eq!(saved.file_name().unwrap().to_str().unwrap(), "chrome_区域.png");
        assert!(saved.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 设置页实时预览：示例上下文（chrome / 示例标题 / 区域）与真实保存同一渲染核心。
    #[test]
    fn preview_filename_uses_sample_context_and_same_renderer() {
        assert_eq!(preview_filename("{应用名}_{模式}"), "chrome_区域");
        assert_eq!(preview_filename("{{日期}}_x"), "{日期}_x");
        // 空模板回退默认示例名（屏幕截图_日期_时间，不含模式）。
        assert!(preview_filename("").starts_with("屏幕截图_"));
    }

    #[test]
    fn write_file_appends_sequence_on_collision() {
        let dir = std::env::temp_dir().join(format!(
            "nahida-save-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let base = "2026-08-31_143025_区域";
        let p1 = write_file(&dir, base, "png", b"a").unwrap();
        let p2 = write_file(&dir, base, "png", b"b").unwrap();
        let p3 = write_file(&dir, base, "png", b"c").unwrap();
        assert_eq!(
            p1.file_name().unwrap().to_str().unwrap(),
            "2026-08-31_143025_区域.png"
        );
        assert_eq!(
            p2.file_name().unwrap().to_str().unwrap(),
            "2026-08-31_143025_区域_2.png"
        );
        assert_eq!(
            p3.file_name().unwrap().to_str().unwrap(),
            "2026-08-31_143025_区域_3.png"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── 问题一（落盘健壮性）纯函数 + 原子写用例 ──────────────────────────────
    // 注：不触碰全局盘满熔断位（note_disk_full/ensure_space 不足分支），保证与其他
    // 并行用例隔离；失败清理用例用非盘满错误（不置熔断）。

    fn temp_subdir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nahida-save-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn count_tmp(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count()
    }

    #[test]
    fn is_disk_full_matches_112_and_39_only() {
        // 问题一：盘满判定用 raw_os_error（不用未稳定的 ErrorKind::StorageFull）
        assert!(is_disk_full(&std::io::Error::from_raw_os_error(112))); // ERROR_DISK_FULL
        assert!(is_disk_full(&std::io::Error::from_raw_os_error(39))); // ERROR_HANDLE_DISK_FULL
        assert!(!is_disk_full(&std::io::Error::from_raw_os_error(5))); // 访问拒绝，非盘满
        assert!(!is_disk_full(&std::io::Error::from_raw_os_error(3))); // 路径不存在，非盘满
        assert!(!is_disk_full(&std::io::Error::other("x"))); // 无 os 码
    }

    #[test]
    fn frame_estimate_bytes_is_w_h_times_8() {
        // 单帧无压缩估算 = w×h×8（RGBA FP16）；饱和乘法不溢出
        assert_eq!(frame_estimate_bytes(2880, 1800), 2880 * 1800 * 8);
        assert_eq!(frame_estimate_bytes(0, 100), 0);
        assert_eq!(frame_estimate_bytes(u32::MAX, u32::MAX), u64::MAX);
    }

    #[test]
    fn atomic_write_with_roundtrip_and_no_tmp_residue() {
        let dir = temp_subdir("atomic-ok");
        let path = dir.join("frame.tiff");
        atomic_write_with(&path, |f| {
            use std::io::Write;
            f.write_all(b"hello hdr")
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello hdr");
        assert_eq!(count_tmp(&dir), 0, "成功后不应残留 tmp");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "仅终名文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_with_failure_leaves_no_residue() {
        let dir = temp_subdir("atomic-fail");
        let path = dir.join("frame.tiff");
        // 写闭包中途失败（非盘满）→ 终名不生成、tmp 必删（杜绝残缺废片）
        let r = atomic_write_with(&path, |_f| {
            Err(std::io::Error::other("模拟流式写失败"))
        });
        assert!(r.is_err());
        assert!(!path.exists(), "失败不得留终名文件");
        assert_eq!(count_tmp(&dir), 0, "失败必删 tmp");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "目录应空");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_file_atomic_leaves_no_tmp_residue() {
        let dir = temp_subdir("wf-atomic");
        let p = write_file(&dir, "2026-10-28_120000_区域", "png", b"data").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"data");
        assert_eq!(count_tmp(&dir), 0, "write_file 不应残留 tmp");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// D31：保存链只消费 plan.formats（旧 gate_outputs(存组, hdr_formats) 自读
    /// 设置裁剪格式已删除）；`with_formats` 是命令层写入唯一容器结论的入口。
    #[test]
    fn d31_save_plan_formats_drive_outputs() {
        let p = SavePlan {
            formats: SaveFormats {
                png: true,
                jxr: true,
                tiff: true,
            },
            png_mapped: Some(true),
            screens: Vec::new(),
        }
        .with_formats(SaveFormats {
            png: true,
            jxr: false,
            tiff: false,
        });
        assert_eq!(
            (p.formats.png, p.formats.jxr, p.formats.tiff),
            (true, false, false)
        );
        let d = SavePlan::default();
        assert_eq!(d.formats, SaveFormats::default());
        assert_eq!(d.png_mapped, None);
    }

    /// D32 解耦修正：域判定底图按 **M 档**从与 PNG 同源的 mapped 底图派生——
    /// 全映射 → mapped（SDR 内容，最终域 SDR → 只 PNG）；
    /// 全不映射 → raw 归一（保留超 SDR → HDR → JXR/TIFF）；部分映射逐区混合。
    #[test]
    fn d32_domain_base_follows_mapping_tier_and_drives_formats() {
        let rgba = |vals: &[[f32; 3]]| -> Vec<half::f16> {
            let mut v = Vec::with_capacity(vals.len() * 4);
            for c in vals {
                for ch in c {
                    v.push(half::f16::from_f32(*ch));
                }
                v.push(half::f16::from_f32(1.0));
            }
            v
        };
        let all = SaveFormats {
            png: true,
            jxr: true,
            tiff: true,
        };
        let png_only = SaveFormats {
            png: true,
            jxr: false,
            tiff: false,
        };
        // 单屏 HDR：SDR 白=3.0；raw 像素 12.5 为超 SDR 内容；mapped 像素 0.8 为映射后 SDR。
        let raw = rgba(&[[12.5, 12.5, 12.5], [12.5, 12.5, 12.5]]);
        let mapped = rgba(&[[0.8, 0.7, 0.6], [0.8, 0.7, 0.6]]);
        let screen = |mapping| DomainScreenFact {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            hdr: true,
            sdr_gain: 3.0,
            mapping,
        };

        // ① 全映射：mapped 底图保留 → 归一后 ≤1 → 最终域 SDR → 只 PNG。
        let mut full = mapped.clone();
        merge_domain_base(
            &mut full,
            &raw,
            2,
            1,
            0,
            0,
            Some(FrameKind::Hdr),
            &[screen(Some((true, false)))],
            None,
        );
        assert!(!composed_over_sdr(&full, 2, 1), "全映射后最终图像不超 SDR");
        assert_eq!(
            plan_formats(all, MapMode::All, FinalDomain::Sdr),
            png_only,
            "全映射（域 SDR）→ 只出 PNG"
        );
        assert_eq!(
            plan_formats(all, MapMode::All, FinalDomain::Hdr),
            png_only,
            "全映射即使域 HDR 也不出 HDR 容器"
        );

        // ② 全不映射：raw/3 = 4.17 保留超域 → 最终域 HDR → 出 JXR/TIFF；域 SDR → 只 PNG。
        let mut none = mapped.clone();
        merge_domain_base(
            &mut none,
            &raw,
            2,
            1,
            0,
            0,
            Some(FrameKind::PureSdr),
            &[screen(Some((false, false)))],
            None,
        );
        assert!((none[0].to_f32() - 12.5 / 3.0).abs() < 1e-2);
        assert!(composed_over_sdr(&none, 2, 1), "全不映射保留 HDR 像素");
        assert_eq!(
            plan_formats(all, MapMode::None, FinalDomain::Hdr),
            all,
            "全不映射 HDR 内容 → PNG+JXR+TIFF"
        );
        assert_eq!(
            plan_formats(all, MapMode::None, FinalDomain::Sdr),
            png_only,
            "全不映射最终域 SDR → 只 PNG"
        );

        // ③ 部分映射：mask 内映射 / mask 外 raw（与 PNG mask carve 同口径）。
        let mut partial = mapped.clone();
        let mask = [1u8, 0u8];
        merge_domain_base(
            &mut partial,
            &raw,
            2,
            1,
            0,
            0,
            Some(FrameKind::Hdr),
            &[screen(Some((true, true)))],
            Some(&mask),
        );
        assert!(!composed_over_sdr(&partial[..4], 1, 1), "mask 内映射区为 SDR");
        assert!(composed_over_sdr(&partial[4..], 1, 1), "mask 外 raw 区仍超 SDR");
        assert!(composed_over_sdr(&partial, 2, 1), "部分映射混合 → HDR");
        // 部分映射输出绑定 HDR+PNG（不受最终域裁剪；mask 外无超域像素时域可为 SDR）。
        let mut partial_in = mapped.clone();
        merge_domain_base(
            &mut partial_in,
            &rgba(&[[1.5, 1.5, 1.5], [1.5, 1.5, 1.5]]),
            2,
            1,
            0,
            0,
            Some(FrameKind::Hdr),
            &[screen(Some((true, true)))],
            Some(&[0u8, 0u8]),
        );
        assert!(!composed_over_sdr(&partial_in, 2, 1));
        assert_eq!(
            plan_formats(all, MapMode::Partial, FinalDomain::Sdr),
            all,
            "部分映射域 SDR 仍出 HDR+PNG（D32 绑定）"
        );
        assert_eq!(
            plan_formats(all, MapMode::Partial, FinalDomain::Hdr),
            all
        );

        // ④ 无逐屏结论时走 base_kind 默认 M 档兜底（L2 仅经默认 M 间接影响）。
        let mut fallback_mapped = mapped.clone();
        merge_domain_base(
            &mut fallback_mapped,
            &raw,
            2,
            1,
            0,
            0,
            Some(FrameKind::Hdr),
            &[screen(None)],
            None,
        );
        assert!(!composed_over_sdr(&fallback_mapped, 2, 1));
        let mut fallback_raw = mapped.clone();
        merge_domain_base(
            &mut fallback_raw,
            &raw,
            2,
            1,
            0,
            0,
            Some(FrameKind::PureSdr),
            &[screen(None)],
            None,
        );
        assert!(composed_over_sdr(&fallback_raw, 2, 1));

        // ⑤ 设置优先短路保持：没勾 HDR 容器时不管映射/域都只 PNG。
        let no_hdr = SaveFormats {
            png: true,
            jxr: false,
            tiff: false,
        };
        for mapping in [MapMode::All, MapMode::None, MapMode::Partial] {
            for domain in [FinalDomain::Sdr, FinalDomain::Hdr] {
                assert_eq!(plan_formats(no_hdr, mapping, domain), png_only);
            }
        }
    }

    /// R4：逐屏结论 → 像素链覆盖——`mapped` 由 **M 取档**给出（`06 §1` 步骤 6：
    /// 与 L3/`target` 无关），部分映射屏带 `partial`（掩膜 carve 门控）。
    #[test]
    fn r4_plan_screen_overrides_follow_mapping_tier() {
        let screen = |mapping, target| SaveScreenPlan {
            mon_x: 0,
            mon_y: 0,
            target,
            mapping,
            mapping_effective: true,
        };
        let plan = SavePlan {
            formats: SaveFormats::default(),
            png_mapped: Some(true),
            screens: vec![
                // 以 HDR 看（target=raw）但 M=全映射 → 保存仍走映射
                screen(MapMode::All, Target::Raw),
                // 全不映射 → 保存直通（即便显示 target=mapped）
                screen(MapMode::None, Target::Mapped),
                // 部分映射 → 底图整片映射 + 掩膜 carve
                screen(MapMode::Partial, Target::Raw),
            ],
        };
        let ov = plan.screen_overrides();
        assert_eq!(ov.len(), 3);
        assert_eq!(ov[0].mapped, Some(true), "保存映射只看 M 档，不看 L3/target");
        assert!(!ov[0].partial);
        assert_eq!(ov[1].mapped, Some(false));
        assert_eq!(ov[2].mapped, Some(true));
        assert!(ov[2].partial, "部分映射屏必须标记 partial（掩膜 carve）");
    }

    /// F 的映射档必须取**生效映射**：HDR 内容以 HDR 看（mappingEffective=false）时，
    /// 即使 M 取档=All 也不得把保存裁剪为仅 PNG（应走全不映射 + 最终域判定）。
    #[test]
    fn save_plan_mapping_tier_uses_effective_mapping() {
        let screen = |mapping_effective| SaveScreenPlan {
            mon_x: 0,
            mon_y: 0,
            target: Target::Raw,
            mapping: MapMode::All,
            mapping_effective,
        };
        let plan = |mapping_effective| SavePlan {
            formats: SaveFormats::default(),
            png_mapped: Some(true),
            screens: vec![screen(mapping_effective)],
        };
        assert_eq!(plan(true).mapping_tier(), MapMode::All, "HDR→SDR 全映射生效");
        assert_eq!(
            plan(false).mapping_tier(),
            MapMode::None,
            "HDR 预览无映射：F 应按全不映射的域判定规则"
        );
        // 旧调用缺 mappingEffective → 缺省 true，保持原行为。
        let old: SavePlan = serde_json::from_str(
            r#"{"pngMapped":true,"screens":[{"monX":0,"monY":0,"target":"raw","mapping":"all"}]}"#,
        )
        .expect("旧调用反序列化失败");
        assert!(old.screens[0].mapping_effective);
    }

    /// 域判定底图也须用**生效映射**：HDR 预览（mapping_effective=false）即使 PNG 导出
    /// 仍按 M=All 做色调映射，F 的最终域判定必须走 raw（不映射），否则亮部 HDR 会被
    /// 压成 SDR → 只有 PNG（0.1.2 之后用户反馈的“只针对亮场面”根因）。
    #[test]
    fn final_domain_overrides_use_effective_mapping_not_png_mapping() {
        let screen = SaveScreenPlan {
            mon_x: 0,
            mon_y: 0,
            target: Target::Raw,
            mapping: MapMode::All,
            mapping_effective: false,
        };
        let plan = SavePlan {
            formats: SaveFormats::default(),
            png_mapped: Some(true),
            screens: vec![screen],
        };
        // PNG 导出链仍按 M=All 映射（正常 SDR 输出）。
        assert_eq!(plan.screen_overrides()[0].mapped, Some(true));
        // F 的域判定用生效映射（未生效 → 不映射）。
        let effective = plan.effective_screen_overrides();
        assert_eq!(effective[0].mapped, Some(false));
        assert!(!effective[0].partial);
    }

    /// 全不映射的域判定底图必须把 raw/sdr_gain 写回：即使 PNG/基准 base 是映射后的
    /// SDR，全不映射区也保留 >1 的 HDR 像素供 over_sdr 判域（连拍/快速截屏修复核心）。
    #[test]
    fn no_map_domain_base_restores_raw_over_sdr() {
        let mut mapped: Vec<half::f16> = vec![half::f16::from_f32(0.5); 16];
        let raw: Vec<half::f16> = vec![half::f16::from_f32(6.0); 16];
        let screens = vec![DomainScreenFact {
            x: 0,
            y: 0,
            w: 2,
            h: 2,
            hdr: true,
            sdr_gain: 3.0,
            mapping: Some((false, false)),
        }];
        merge_domain_base(
            &mut mapped,
            &raw,
            2,
            2,
            0,
            0,
            Some(FrameKind::Hdr),
            &screens,
            None,
        );
        let v = mapped[0].to_f32();
        assert!((v - 2.0).abs() < 0.01, "raw 6.0 / 白点 3.0 = 2.0，得到 {v}");
        assert!(over_sdr([v, v, v], 1.0), "全不映射底图保留 >SDR 白 → 判 HDR");
    }

    /// R4：像素链 base kind 只由 plan.png_mapped 决定（保存层不再跑内容识别）；
    /// 缺映射结论（窗口模式/旧调用）才回退内容识别。
    #[test]
    fn r4_plan_base_kind_follows_png_mapped() {
        let plan = |png_mapped: Option<bool>| SavePlan {
            formats: SaveFormats::default(),
            png_mapped,
            screens: Vec::new(),
        };
        assert_eq!(plan(Some(true)).base_kind(), Some(FrameKind::Hdr));
        assert_eq!(plan(Some(false)).base_kind(), Some(FrameKind::PureSdr));
        assert_eq!(plan(None).base_kind(), None);
    }

    /// R4/D31 契约：前端下发的 plan JSON 形状可反序列化（camelCase：pngMapped /
    /// 逐屏 monX·monY·target·mapping；`formats` 由命令层算定，前端可不传）。
    #[test]
    fn r4_save_plan_deserializes_frontend_contract() {
        let p: SavePlan = serde_json::from_str(
            r#"{"pngMapped":false,
                "screens":[{"monX":0,"monY":0,"target":"raw","mapping":"none"}]}"#,
        )
        .expect("plan 契约反序列化失败");
        assert_eq!(p.formats, SaveFormats::default());
        assert_eq!(p.png_mapped, Some(false));
        assert_eq!(p.screens.len(), 1);
        assert_eq!(p.screens[0].mon_x, 0);
        assert_eq!(p.screens[0].target, Target::Raw);
        assert_eq!(p.screens[0].mapping, MapMode::None);
        // 容器结论 JSON 同为 camelCase；映射枚举值与 DisplayPlan 同名。
        let h: SavePlan = serde_json::from_str(
            r#"{"formats":{"png":true,"jxr":true,"tiff":false},"pngMapped":true,
                "screens":[{"monX":1,"monY":2,"target":"mapped","mapping":"partial"}]}"#,
        )
        .expect("plan 契约反序列化失败");
        assert_eq!(
            (h.formats.png, h.formats.jxr, h.formats.tiff),
            (true, true, false)
        );
        assert_eq!(h.screens[0].target, Target::Mapped);
        assert_eq!(h.screens[0].mapping, MapMode::Partial);
    }

    /// 2.6 Slice 1 GPU 护栏：离屏 compose_export 往返一致性——base 纯红 64×64 +
    /// 绿填充矩形（16..48）→ 读回：矩形内绿、矩形外红（base 保留）、尺寸正确。
    /// 覆盖：独立设备创建 + base 上传 ping + compose Over + staging Map 读回
    /// （RowPitch 逐行）。#[ignore] 防无 GPU 环境红套件。
    #[test]
    #[ignore]
    fn compose_export_roundtrip_smoke() {
        let (w, h) = (64u32, 64u32);
        // base：纯红（线性 0.5,0,0,1）
        let base: Vec<half::f16> = std::iter::repeat_with(|| {
            [
                half::f16::from_f32(0.5),
                half::f16::from_f32(0.0),
                half::f16::from_f32(0.0),
                half::f16::from_f32(1.0),
            ]
        })
        .take((w * h) as usize)
        .flatten()
        .collect();
        // els：绿填充矩形（sw=32=短边 → D2D1 路径 fill 填满 16..48·同 compose smoke 锚点）
        let el: crate::anno_d2d::AnnoEl = serde_json::from_str(
            r##"{"id":1,"kind":"rectangle","x":16,"y":16,"w":32,"h":32,"color":"#8FA36B","strokeWidth":32,"opacity":1,"dashed":false}"##,
        )
        .expect("AnnoEl 反序列化");
        let out = compose_export(&base, w, h, &[el], 1.0, true).expect("compose_export 失败（无 GPU？）");
        assert_eq!(out.len(), (w * h * 4) as usize, "读回尺寸");
        let px = |x: u32, y: u32| -> (f32, f32, f32, f32) {
            let p = ((y * w + x) * 4) as usize;
            (
                out[p].to_f32(),
                out[p + 1].to_f32(),
                out[p + 2].to_f32(),
                out[p + 3].to_f32(),
            )
        };
        // 矩形外：base 红保留
        let outside = px(8, 8);
        assert!(
            (outside.0 - 0.5).abs() < 0.01 && outside.1 < 0.01 && outside.2 < 0.01,
            "矩形外应保留 base 红，实际 {outside:?}"
        );
        // 矩形内：绿（#8FA36B sRGB→线性 = (0.275,0.366,0.147)·同 compose_over_pass_smoke 锚）
        let inside = px(32, 32);
        assert!(
            (inside.0 - 0.275).abs() < 0.02
                && (inside.1 - 0.366).abs() < 0.02
                && (inside.2 - 0.147).abs() < 0.02,
            "矩形内应绿，实际 {inside:?}"
        );
    }

    /// compose_export 无标注短路：els 空 → 返回 base 自身（免离屏设备）
    #[test]
    fn compose_export_empty_els_returns_base() {
        let base = vec![half::f16::from_f32(0.25); 2 * 2 * 4];
        let out = compose_export(&base, 2, 2, &[], 1.0, true).expect("空标注不应失败");
        assert_eq!(out, base);
    }

    /// compose_export 尺寸防御：超 D3D11 纹理上限返回 Err
    #[test]
    fn compose_export_oversize_errors() {
        let base = vec![half::f16::from_f32(0.0); 4];
        assert!(compose_export(&base, 16385, 2, &[], 1.0, true).is_err());
        assert!(compose_export(&base, 2, 16385, &[], 1.0, true).is_err());
        assert!(compose_export(&base, 0, 2, &[], 1.0, true).is_err());
    }

    /// 标注锚定不变量：anno_anchor 纯函数——归一 SDR 域恒 1.0（与 sdr_white 无关）。
    #[test]
    fn anno_anchor_sdr_domain_is_identity() {
        assert_eq!(anno_anchor(true, 80.0), 1.0);
        assert_eq!(anno_anchor(true, 172.0), 1.0);
    }

    /// HDR/raw scRGB 域 = sdr_white/80（微软官方 SDR 内容合成进 FP16 scRGB 的白级调整）。
    #[test]
    fn anno_anchor_hdr_domain_is_sdr_white_over_80() {
        assert!((anno_anchor(false, 80.0) - 1.0).abs() < 1e-6); // 默认 SDR 白 80nits
        assert!((anno_anchor(false, 172.0) - 2.15).abs() < 1e-6); // 用户滑杆 172nits
    }

    /// HDR 域异常 sdr_white（0/NaN/负）回落中性 1.0（不误黑标注）。
    #[test]
    fn anno_anchor_hdr_domain_guards_bad_sdr_white() {
        assert_eq!(anno_anchor(false, 0.0), 1.0);
        assert_eq!(anno_anchor(false, f32::NAN), 1.0);
        assert_eq!(anno_anchor(false, -80.0), 1.0);
    }

    // ── Part A/B 纯函数用例（失败原因分类 + 连拍分文件夹命名/拼接）──────────────

    /// Part A：失败原因分类——裸 io::Error 的 os 码归类为用户可读短原因。
    #[test]
    fn classify_fail_reason_maps_os_codes() {
        assert_eq!(
            classify_fail_reason(&std::io::Error::from_raw_os_error(112)),
            "磁盘空间已满"
        );
        assert_eq!(
            classify_fail_reason(&std::io::Error::from_raw_os_error(39)),
            "磁盘空间已满"
        );
        assert_eq!(
            classify_fail_reason(&std::io::Error::from_raw_os_error(5)),
            "无写入权限"
        );
        assert_eq!(
            classify_fail_reason(&std::io::Error::from_raw_os_error(32)),
            "文件被占用"
        );
        assert_eq!(
            classify_fail_reason(&std::io::Error::from_raw_os_error(2)),
            "保存路径无效"
        );
        assert_eq!(
            classify_fail_reason(&std::io::Error::from_raw_os_error(3)),
            "保存路径无效"
        );
        assert_eq!(
            classify_fail_reason(&std::io::Error::other("x")),
            "写盘失败"
        );
    }

    /// Part B：连拍格式子目录命名单一真源——png/jxr/tiff 大写、fallback/未知归保底。
    #[test]
    fn burst_folder_name_maps_buckets() {
        assert_eq!(burst_folder_name("png"), "PNG");
        assert_eq!(burst_folder_name("jxr"), "JXR");
        assert_eq!(burst_folder_name("tiff"), "TIFF");
        assert_eq!(burst_folder_name("fallback"), "保底");
        assert_eq!(burst_folder_name("未知"), "保底");
    }

    /// Part B：写盘目录纯拼接——organize=false 平铺回 root；true 拼格式子目录（无 IO）。
    #[test]
    fn burst_out_dir_toggles_flat_vs_subfolder() {
        let root = Path::new("D:\\shots");
        assert_eq!(burst_out_dir(root, "png", false), root.to_path_buf());
        assert_eq!(burst_out_dir(root, "png", true), root.join("PNG"));
        assert_eq!(burst_out_dir(root, "fallback", true), root.join("保底"));
    }

    /// R3 系列测试都写进程级 LATEST_FRAMES：并行会互相覆盖，串行执行。
    static R3_FRAMES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// R3：同一条构建链在 depth=16 与 depth=8 下，解码到 8bit 必须一致（≤1）。
    /// 剪贴板用 8bit 直出、保存用配置位深——若两者映射/编码口径分叉，这里会失败。
    #[test]
    fn r3_depth16_and_depth8_decode_identically() {
        let _g = R3_FRAMES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use crate::core::types::{CaptureBackend, CapturedFrame, Rect};
        let (w, h) = (48u32, 24u32);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let fx = (x as f32 + 1.0) / (w as f32);
                let fy = (y as f32 + 1.0) / (h as f32);
                data.push(half::f16::from_f32(0.01 + 3.0 * fx * fx));
                data.push(half::f16::from_f32(0.01 + 3.0 * fy * fy));
                data.push(half::f16::from_f32(0.01 + 1.0 * fx * fy));
                data.push(half::f16::from_f32(1.0));
            }
        }
        crate::core::snapshot::store_latest_frames(vec![(
            Rect {
                x: 0,
                y: 0,
                width: w as i32,
                height: h as i32,
            },
            CapturedFrame {
                width: w,
                height: h,
                scale: 1.0,
                backend: CaptureBackend::Wgc,
                data,
                ts_micros: 0,
            },
        )]);
        let adj = crate::core::hdr::tonemap::ToneAdj {
            mode: crate::core::config::ToneMapping::Custom,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 0.0,
            highlights: 0.0,
        };
        let plan = SavePlan {
            formats: SaveFormats {
                png: true,
                jxr: false,
                tiff: false,
            },
            png_mapped: None,
            screens: Vec::new(),
        };
        let build = |depth: u8| -> Vec<u8> {
            let (png, _, _) = build_gated(
                0,
                0,
                w as i32,
                h as i32,
                "rect",
                &[],
                depth,
                None,
                &adj,
                crate::core::config::TiffDepth::F16,
                &[],
                None,
                &plan,
                None,
                false,
            )
            .expect("构建失败");
            crate::core::encode::decode_png_to_bgra8(&png)
                .expect("解码失败")
                .0
        };
        let a = build(16);
        let b = build(8);
        let mut over = 0usize;
        let mut worst = 0i32;
        for (&x, &y) in a.iter().zip(b.iter()) {
            let d = (x as i32 - y as i32).abs();
            if d > worst {
                worst = d;
            }
            if d > 1 {
                over += 1;
            }
        }
        crate::core::snapshot::clear_latest_frames();
        assert_eq!(over, 0, "depth16 vs depth8 有 {over} 字节差 >1（最大 {worst}）");
    }


    /// R3：`prepare_gated`（保存与复制共用的唯一处理入口）必须确定性——同一输入
    /// 连续两次得到的已处理图像，编码出的 PNG 必须逐字节相同。若不成立，说明处理链
    /// 里还有隐藏状态/并行归约，复制与保存就永远对不齐。
    #[test]
    fn r3_prepare_gated_is_deterministic() {
        let _g = R3_FRAMES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use crate::core::types::{CaptureBackend, CapturedFrame, Rect};
        let (w, h) = (64u32, 32u32);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let fx = (x as f32 + 1.0) / (w as f32);
                let fy = (y as f32 + 1.0) / (h as f32);
                data.push(half::f16::from_f32(0.005 + 3.5 * fx * fx));
                data.push(half::f16::from_f32(0.005 + 3.5 * fy * fy));
                data.push(half::f16::from_f32(0.005 + 1.2 * fx * fy));
                data.push(half::f16::from_f32(1.0));
            }
        }
        crate::core::snapshot::store_latest_frames(vec![(
            Rect {
                x: 0,
                y: 0,
                width: w as i32,
                height: h as i32,
            },
            CapturedFrame {
                width: w,
                height: h,
                scale: 1.0,
                backend: CaptureBackend::Wgc,
                data,
                ts_micros: 0,
            },
        )]);
        let adj = crate::core::hdr::tonemap::ToneAdj {
            mode: crate::core::config::ToneMapping::Custom,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 0.0,
            highlights: 0.0,
        };
        let run = || -> Vec<u8> {
            let p = prepare_gated(
                0,
                0,
                w as i32,
                h as i32,
                "rect",
                &[],
                None,
                &adj,
                &[],
                None,
                &SavePlan::default(),
                None,
                false,
            )
            .expect("prepare_gated 失败");
            encode_prepared_png(&p, 8).expect("编码失败")
        };
        let a = run();
        let b = run();
        crate::core::snapshot::clear_latest_frames();
        assert_eq!(a, b, "prepare_gated 两次输出不一致（处理链不确定）");
    }

    // ===== 特征化测试（characterization）：先钉住"现状行为"，重构前后必须一致 =====

    /// 覆盖解析：逐屏 `mapped` → `FrameKind`。显示/保存两条链共用，重构中禁止漂移。
    #[test]
    fn charac_mapped_to_kind_pins_behavior() {
        use crate::core::hdr::tonemap::FrameKind;
        assert_eq!(mapped_to_kind(None), None, "None = 该屏不覆盖，交判定");
        assert_eq!(mapped_to_kind(Some(true)), Some(FrameKind::Hdr));
        assert_eq!(mapped_to_kind(Some(false)), Some(FrameKind::PureSdr));
    }

    /// 标注锚定：SDR 域恒 1.0；HDR 域按 `sdr_white/80`，且下限 1.0。
    #[test]
    fn charac_anno_anchor_pins_behavior() {
        // sdr=true 表示"以 SDR 呈现" → 不需要跨域增益
        assert!((anno_anchor(true, 240.0) - 1.0).abs() < 1e-6);
        assert!((anno_anchor(true, 80.0) - 1.0).abs() < 1e-6);
        // HDR 域：240/80 = 3.0；80nits 时中性 1.0（不放大）
        assert!((anno_anchor(false, 240.0) - 3.0).abs() < 1e-6);
        assert!((anno_anchor(false, 80.0) - 1.0).abs() < 1e-6);
        // 现状：白点低于 80nits 时 anchor < 1（会压暗标注）——特征化钉住；
        // 若将来判定"应钳到 1.0"，那是逻辑变更，需另开规格条目，不在重构里偷改。
        assert!((anno_anchor(false, 40.0) - 0.5).abs() < 1e-6);
    }

    // ===== B1 回归：窗口模式保存/复制按 plan 映射档走 raw f16 帧，不再直返暂存 PNG =====

    /// 窗口暂存是进程级静态：B1 用例串行（并占 R3 帧锁，避免 LATEST_FRAMES 串场）。
    static B1_WINDOW_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn b1_frame(w: u32, h: u32, rgb: f32) -> crate::core::types::CapturedFrame {
        use crate::core::types::{CaptureBackend, CapturedFrame};
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            for _ in 0..3 {
                data.push(half::f16::from_f32(rgb));
            }
            data.push(half::f16::from_f32(1.0));
        }
        CapturedFrame {
            width: w,
            height: h,
            scale: 1.0,
            backend: CaptureBackend::Wgc,
            data,
            ts_micros: 0,
        }
    }

    fn b1_black_png(w: u32, h: u32) -> Vec<u8> {
        let linear = vec![half::f16::ZERO; (w * h * 4) as usize];
        encode::encode_png(&linear, w, h, 8).expect("黑 PNG 编码失败")
    }

    fn b1_adj() -> crate::core::hdr::tonemap::ToneAdj {
        crate::core::hdr::tonemap::ToneAdj {
            mode: crate::core::config::ToneMapping::Custom,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 0.0,
            highlights: 0.0,
        }
    }

    /// 全不映射（png_mapped=false / 该屏 mapping=None）的 plan。
    fn b1_none_plan(hdr: &MonitorInfo, formats: SaveFormats) -> SavePlan {
        SavePlan {
            formats,
            png_mapped: Some(false),
            screens: vec![SaveScreenPlan {
                mon_x: hdr.rect.x,
                mon_y: hdr.rect.y,
                target: Target::Raw,
                mapping: MapMode::None,
                mapping_effective: true,
            }],
        }
    }

    /// 需要真实 HDR 屏提供超 SDR 判定环境（无 HDR 屏的机器跳过）。
    fn b1_hdr_monitor() -> Option<MonitorInfo> {
        enumerate().into_iter().find(|m| m.hdr.is_hdr)
    }

    /// B1：全不映射窗口的最终域必须用 raw f16（>SDR 白 → Hdr），而非暂存 mapped PNG。
    #[test]
    fn b1_window_final_domain_uses_raw_frame_not_mapped_png() {
        let _r3 = R3_FRAMES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g = B1_WINDOW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(hdr) = b1_hdr_monitor() else { return };
        let (w, h) = (4u32, 4u32);
        // 确认时暂存一份全黑 mapped PNG；旧实现会解码它 → 恒 Sdr。
        crate::core::snapshot::store_window_take(
            b1_black_png(w, h),
            std::sync::Arc::new(b1_frame(w, h, 6.0)),
            w,
            h,
            crate::core::snapshot::MapMode::Sdr,
        );
        let plan = b1_none_plan(
            &hdr,
            SaveFormats {
                png: true,
                jxr: true,
                tiff: true,
            },
        );
        let got = final_domain(
            &plan,
            hdr.rect.x,
            hdr.rect.y,
            w as i32,
            h as i32,
            "rect",
            &[],
            &b1_adj(),
            &[],
            None,
            None,
            None,
            true,
        );
        crate::core::snapshot::clear_window_take();
        assert_eq!(
            got.expect("final_domain 失败"),
            FinalDomain::Hdr,
            "窗口全不映射 raw f16 超 SDR 必须判 Hdr（不得用暂存 mapped PNG 判 Sdr）"
        );
    }

    /// B1：窗口保存必须按 plan.formats 产出 HDR 容器，且 PNG 从 raw 重算（非暂存黑 PNG）。
    #[test]
    fn b1_window_save_rebuilds_png_and_outputs_hdr_containers() {
        let _r3 = R3_FRAMES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g = B1_WINDOW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(hdr) = b1_hdr_monitor() else { return };
        let (w, h) = (4u32, 4u32);
        crate::core::snapshot::store_window_take(
            b1_black_png(w, h),
            std::sync::Arc::new(b1_frame(w, h, 6.0)),
            w,
            h,
            crate::core::snapshot::MapMode::Sdr,
        );
        let plan = b1_none_plan(
            &hdr,
            SaveFormats {
                png: true,
                jxr: true,
                tiff: true,
            },
        );
        let (png, jxr, tiff) = build_gated(
            hdr.rect.x,
            hdr.rect.y,
            w as i32,
            h as i32,
            "rect",
            &[],
            8,
            None,
            &b1_adj(),
            TiffDepth::F32,
            &[],
            None,
            &plan,
            None,
            true,
        )
        .expect("窗口 build_gated 失败");
        crate::core::snapshot::clear_window_take();
        assert!(!jxr.is_empty(), "全不映射 HDR 窗口必须产出 JXR");
        assert!(!tiff.is_empty(), "全不映射 HDR 窗口必须产出 TIFF");
        let (bgra, pw, ph) = encode::decode_png_to_bgra8(&png).expect("PNG 解码失败");
        assert_eq!((pw, ph), (w, h));
        let maxc = bgra.chunks_exact(4).flat_map(|p| p[..3].iter().copied()).max().unwrap_or(0);
        assert!(
            maxc > 128,
            "窗口 PNG 必须从 raw f16 按 plan 映射重算（旧捷径直返黑色暂存 PNG），实际最大 {maxc}"
        );
    }

    /// B1：窗口复制走 prepare_gated 的 window 帧源（不依赖 LATEST_FRAMES 裁剪）。
    #[test]
    fn b1_window_prepare_gated_uses_raw_window_frame() {
        let _r3 = R3_FRAMES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _g = B1_WINDOW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(hdr) = b1_hdr_monitor() else { return };
        let (w, h) = (4u32, 4u32);
        crate::core::snapshot::clear_latest_frames();
        crate::core::snapshot::store_window_take(
            b1_black_png(w, h),
            std::sync::Arc::new(b1_frame(w, h, 6.0)),
            w,
            h,
            crate::core::snapshot::MapMode::Sdr,
        );
        let plan = b1_none_plan(
            &hdr,
            SaveFormats {
                png: true,
                jxr: true,
                tiff: true,
            },
        );
        let p = prepare_gated(
            hdr.rect.x,
            hdr.rect.y,
            w as i32,
            h as i32,
            "rect",
            &[],
            None,
            &b1_adj(),
            &[],
            None,
            &plan,
            None,
            true,
        );
        crate::core::snapshot::clear_window_take();
        let p = p.expect("窗口 prepare_gated 必须使用 WINDOW_FRAME_TAKE（不应回退 LATEST_FRAMES）");
        let png = encode_prepared_png(&p, 8).expect("编码失败");
        let (bgra, _, _) = encode::decode_png_to_bgra8(&png).expect("PNG 解码失败");
        let maxc = bgra.chunks_exact(4).flat_map(|q| q[..3].iter().copied()).max().unwrap_or(0);
        assert!(maxc > 128, "窗口复制 PNG 来自 raw 窗口帧，实际最大 {maxc}");
    }

}
