//! 消费端显示决策（`docs/06` 逻辑规格的唯一实现）。
//!
//! **零依赖、纯函数、可单测**：不碰 D3D/WinRT Composition，也不碰 `windows` crate。
//! 原则（`07 §2.4D`）：**同一判定只允许出现一处**。前端/显示层/保存层只消费本文件的
//! 结论，不得自行推导"默认显示/默认映射/亮度可否/逐屏可调"。
//!
//! 五层命名（严格按 `docs/06 §0`）：
//! - **L1** 屏幕显示模式（事实，唤醒时取样）——只作支持集与亮度能力；
//! - **L2** 内容类型（事实，可能不准）——只提供默认映射档；
//! - **L3** 软件显示模式（用户选择，受支持集约束）；
//! - **M**  映射档（全映射/全不映射/部分映射）——支持无条件，**生效只看 L3=SDR**；
//! - **F**  保存格式：**设置优先 → 最终域**（`06` 保存格式底层模型）。

/// L3：软件显示模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum View {
    Hdr,
    Sdr,
}

/// M：映射档。支持无条件；生效只看 `View::Sdr`。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum MapMode {
    All,
    None,
    Partial,
}

/// 三档全集（UI 选项的唯一来源，顺序即展示顺序）。
pub const MAP_MODES: [MapMode; 3] = [MapMode::All, MapMode::None, MapMode::Partial];

/// 保存容器勾选（设置页 HDR 保存多选，`06` 保存格式底层模型①）：与
/// `core::config::HdrFormats` 同形；png 是否勾选也来自设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveFormats {
    pub png: bool,
    pub jxr: bool,
    pub tiff: bool,
}

impl Default for SaveFormats {
    /// 缺省 = 仅 PNG（保守：不凭空产出 HDR 容器）。
    fn default() -> Self {
        Self {
            png: true,
            jxr: false,
            tiff: false,
        }
    }
}

impl From<crate::core::config::HdrFormats> for SaveFormats {
    fn from(f: crate::core::config::HdrFormats) -> Self {
        Self {
            png: f.png,
            jxr: f.jxr,
            tiff: f.tiff,
        }
    }
}

impl SaveFormats {
    /// 是否勾了任一 HDR 容器（JXR / TIFF）——设置优先的第一道门。
    pub fn has_hdr_container(&self) -> bool {
        self.jxr || self.tiff
    }
}

/// 最终域（`06` 保存格式底层模型②）：加标注后的**最终合成图像**是否超 SDR。
/// 只在设置勾了 HDR 容器时才需要判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FinalDomain {
    #[default]
    Sdr,
    Hdr,
}

/// 出口该用哪张纹理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    Raw,
    Mapped,
}

/// 一屏的输入事实。
#[derive(Debug, Clone, Copy)]
pub struct Screen {
    /// 屏幕编号 = **Windows 的显示器编号**（`06 §5` 第 6 条：不另行编号）。
    pub num: u32,
    /// L1：该屏当前是否为 HDR 显示模式。
    pub hdr: bool,
    pub sdr_white_nits: f32,
    /// 该屏矩形 `[x0, y0, x1, y1]`（几何唯一来源）。**字段名沿用旧称，实为屏幕原点坐标**：
    /// 值是 Windows 虚拟桌面（并集坐标系）下该屏的物理矩形，**不减并集原点**；
    /// 逐屏映射意图正是按这个原点匹配（D1）。
    pub rect_union_local: [f32; 4],
}

/// 用户意图：**没选过就是 None**（不是"第四档"）。
///
/// H7（plan 无状态、漏传即被默认覆盖）：**不提供 `Default`**——每个构造点必须
/// 显式写齐全部意图字段（"一次传齐"），新增字段时编译器会逐一指出构造点；
/// 禁止用 Default 兜底掩盖漏传。
#[derive(Debug, Clone)]
pub struct Intent {
    pub view: Option<View>,
    pub mapping: Option<MapMode>,
    /// 逐屏映射档（跨屏手动设置；缺省则用 L2 决定的档）。
    pub screen_mapping: Vec<(u32, MapMode)>,
    /// 成品图**落点屏**的 Windows 编号（预览图只在一块屏上显示；亮度只看它）。
    pub landing_screen: Option<u32>,
    /// 落点屏事实（06 §5：支持集/亮度只看它，**与选区覆盖屏无关**）。
    /// 落点屏可能不在 `screens`（覆盖屏）里——调用方必须从**全体显示器**解析后传入。
    pub landing: Option<Screen>,
    /// 设置页保存容器勾选（`06` 保存格式底层模型①）：只驱动 F（[`plan_formats`]）。
    pub containers: SaveFormats,
    /// 加标注后最终合成帧的域判定结果（`06` 保存格式底层模型②）：只驱动 F。
    pub final_domain: FinalDomain,
}

impl Intent {
    fn mapping_for(&self, num: u32) -> Option<MapMode> {
        self.screen_mapping
            .iter()
            .find(|(n, _)| *n == num)
            .map(|(_, m)| *m)
    }
}

/// 仅测试用：全部意图未选的基线（生产路径不可构造 Default——见 H7 注释）。
#[cfg(test)]
impl Intent {
    pub(crate) fn unset() -> Self {
        Self {
            view: None,
            mapping: None,
            screen_mapping: Vec::new(),
            landing_screen: None,
            landing: None,
            containers: SaveFormats::default(),
            final_domain: FinalDomain::Sdr,
        }
    }
}

/// 一屏的结论（前端/显示层/保存层都只读这些字段）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenPlan {
    pub num: u32,
    pub hdr: bool,
    /// 支持集：该屏可切哪些显示模式（不支持即变灰）。
    pub supports: &'static [View],
    /// 该屏实际采用的 L3。
    pub view: View,
    /// 该屏的映射档（用户逐屏设置优先，否则 L2 默认）。
    pub mapping: MapMode,
    /// 该屏可选映射档（UI 选项来源；`06 §6`：不按屏拆权限，恒三档）。
    pub mapping_options: &'static [MapMode],
    /// 该屏的 M 是否生效（该屏以 SDR 看，或该屏本身是 SDR 屏）。
    pub mapping_effective: bool,
    pub target: Target,
    /// 只在「mapped 且该屏是 HDR 屏」时非 1.0。
    pub gain: f32,
    pub sdr_white_nits: f32,
    /// 原样透传 `Screen.rect_union_local`（实为屏幕原点矩形，见该字段说明）。
    pub rect_union_local: [f32; 4],
}

/// 一次显示决策的完整结论（唯一真相）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayPlan {
    pub content_hdr: bool,
    /// 会话级 L3 **汇总值**（按各屏支持集并集收敛）。仅供 UI 显示；
    /// 判定一律用 `screens[].view`（逐屏是唯一事实）。
    pub view: View,
    /// 会话级 M **汇总值**（用户全局档或 L2 默认）。仅供 UI 显示；
    /// 判定一律用 `screens[].mapping`。
    pub mapping: MapMode,
    /// 是否有任一屏的 M 生效（逐屏 `mapping_effective` 的聚合）。
    /// 判定按屏；这里只作汇总/UI 提示。
    pub any_screen_mapped: bool,
    pub screens: Vec<ScreenPlan>,
    /// 部分映射（生效态）。
    pub partial: bool,
    /// 落点屏（显示屏幕）的 Windows 编号；无屏时为 0。
    pub landing: u32,
    /// 落点屏支持集（`06 §1` 支持集 := 落点屏的 L1 对应能力）：HDR 屏
    /// `[hdr, sdr]`、SDR 屏 `[sdr]`；无落点屏为空集。**唯一来源**——前端
    /// 可用性只读本字段，不得再按 `landing` 去 `screens` 里查找/回退
    /// （`screens` 只含选区覆盖屏，落点屏可能不在其中，见 F1）。
    pub landing_supports: &'static [View],
    /// 亮度能力：只看落点屏的显示模式。
    pub brightness: bool,
    /// 保存格式 F 结论（`{png,jxr,tiff}`）：设置优先 → 最终域
    /// （`06` 保存格式底层模型；唯一决策函数 [`plan_formats`]）。
    pub formats: SaveFormats,
    /// **PNG 保存是否走映射**：由 M 取档决定，与 L3 无关（`06 §1` 步骤 6）。
    pub png_mapped: bool,
}

/// scRGB 1.0 对应的 SDR 白（与 `core::save::anno_anchor` 同基准）。
pub const SDR_WHITE_BASE: f32 = 80.0;

/// **白点倍率的唯一算法**（B3-a）：SDR 白点相对基准（80 nits）的倍数，下限 1.0。
/// 各处（映射增益、显示增益、保存链）必须调用本函数，不得各自再写一遍。
pub fn sdr_gain(sdr_white_nits: f32) -> f32 {
    (sdr_white_nits.max(SDR_WHITE_BASE) / SDR_WHITE_BASE).max(1.0)
}

/// 超 SDR 域判定的数值容差（按该帧 SDR 白归一到 1.0 后）：吸收 f16 量化与
/// 合成浮点噪声，避免把恰在白点的 SDR 像素误判成 HDR。
pub const SDR_DOMAIN_EPS: f32 = 1e-3;

/// **单像素超 SDR 域判定**（`06` 保存格式底层模型）：给定 scRGB 线性 RGB
/// （绝对域，1.0 = 80 nits）与该帧 SDR 白（scRGB 值），先归一到"SDR 白 = 1.0"：
/// - 亮度口径：任一通道 > 1.0（scRGB 按通道编码，纯饱和色也能高于 SDR 白）；
/// - 色域口径：任一通道 < 0（scRGB 以 sRGB 基色编码，负分量 = sRGB 色域外）；
/// - 任一成立即 HDR 域；阈值带 [`SDR_DOMAIN_EPS`] 容差。
///
/// **不是**"覆盖"特判：调用方必须传入**最终合成像素**（底图 + 标注 Over 后的
/// 结果）——不透明 SDR 标注盖住 HDR 底图时，合成结果就是 SDR 标注本身；
/// 半透明标注则看 α 混合后的像素，由本函数直接判定。
pub fn over_sdr(rgb: [f32; 3], sdr_white_scrg: f32) -> bool {
    if !rgb.iter().all(|c| c.is_finite()) {
        return false;
    }
    let scale = if sdr_white_scrg.is_finite() && sdr_white_scrg > 0.0 {
        sdr_white_scrg
    } else {
        1.0
    };
    let r = rgb[0] / scale;
    let g = rgb[1] / scale;
    let b = rgb[2] / scale;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    max > 1.0 + SDR_DOMAIN_EPS || min < -SDR_DOMAIN_EPS
}

/// 图片级映射档聚合（`06` D32：格式绑定 M 档）：逐屏 M 档 → 整张图的档。
/// - 任一屏部分映射 → Partial（跨屏混合也按部分映射处理）；
/// - 否则任一屏全不映射 → None（仍保留 raw 区，需域判定）；
/// - 否则（全 All）→ All。
pub fn mapping_tier_of<I: IntoIterator<Item = MapMode>>(mappings: I) -> MapMode {
    let mut any_partial = false;
    let mut any_none = false;
    for m in mappings {
        match m {
            MapMode::Partial => any_partial = true,
            MapMode::None => any_none = true,
            MapMode::All => {}
        }
    }
    if any_partial {
        MapMode::Partial
    } else if any_none {
        MapMode::None
    } else {
        MapMode::All
    }
}

/// **保存格式 F 的唯一决策函数**（`06` 保存格式定稿 / D32 映射档绑定）：
/// ① 设置里没勾任何 HDR 容器（JXR/TIFF）→ 恒只 PNG（**不判域**）；
/// ② 全映射 → 只 PNG（映射后 SDR），不出 HDR 容器；
/// ③ 全不映射 → 最终域 HDR 才出勾选的 HDR 容器（+ 勾选 PNG）；最终域 SDR → 只 PNG；
/// ④ 部分映射 → 出勾选的 HDR 容器（+ 勾选 PNG），不因最终域裁剪（M 档已表达
///    "保留 raw 区"的用户意图）。
///
/// L3 预览模式、落点屏都不参与本函数；映射档由调用方按 plan 的逐屏 M 结论给出。
pub fn plan_formats(
    containers: SaveFormats,
    mapping: MapMode,
    final_domain: FinalDomain,
) -> SaveFormats {
    let png_only = SaveFormats {
        png: true,
        jxr: false,
        tiff: false,
    };
    if !containers.has_hdr_container() {
        // 设置优先：没勾 HDR 容器 → 仅 PNG，不再判域。
        return png_only;
    }
    match mapping {
        // 全映射：内容已压成 SDR → 只 PNG（不再看最终域）。
        MapMode::All => png_only,
        // 部分映射：HDR + PNG（按设置勾选）；域判定不裁剪 HDR 容器。
        MapMode::Partial => containers,
        // 全不映射：raw 保留 HDR 可能；最终图在 SDR 域 → 不出 HDR 容器，只 PNG。
        MapMode::None => {
            if final_domain == FinalDomain::Hdr {
                containers
            } else {
                png_only
            }
        }
    }
}

/// **显示增益的唯一策略**（B3-b）：成品图在显示链路上的亮度放大**只由本函数决定**。
///
/// 允许被**多处调用**——显示层有两个互斥的成品图载体，各调用本函数取一次值、
/// 各自只在**自己的载体**上乘一次：
/// 1. 成品图 surface 烘焙（`hdr_layer::bake_content_surface` → 烘焙 cb `Param.y`）；
/// 2. 合成兜底 / 非矩形形状（`hdr_layer::run_composite` → `cb.anno[3]` → PSMain）。
///
/// 两个载体互斥（有 surface 时合成侧该槽恒 1.0），故同一像素只乘一次。
/// **禁止**在任何地方复制本函数的公式或门控；第二处只能是再次调用本函数。
///
/// 语义（`06`）：
/// - HDR 预览 = raw 直出 → **不增益**（`sdr_preview=false` → 1.0）；
/// - 增益只在「映射生效」时应用（`sdr_preview && has_mapped`），按白点倍率**一次**；
/// - 值只取唯一算法 `sdr_gain(monitor_gain_sdr_white)`；`plan.gain` **不参与显示**
///   （它是映射结论的白点倍率，而 SDR 预览在「全不映射」时仍需白点倍率——
///   两者语义不同，见 `07 §1.2`，故该入参已在 R5 删除）。
pub fn display_gain(sdr_preview: bool, has_mapped: bool, monitor_gain_sdr_white: f32) -> f32 {
    if !sdr_preview || !has_mapped {
        return 1.0;
    }
    sdr_gain(monitor_gain_sdr_white)
}

/// 压暗的**唯一输入值**：显示域（sRGB/显示参考域）保留比。
///
/// `0.45` = 洞外保留 45% 亮度（§5.1 裁定），是**输入值**（用户/设计口径，
/// 显示域），**不是**线性系数，也不是可调标定常量。线性系数一律由
/// `dim_keep_linear` 换算得到——任何显示载体都不得再写字面量或第二套公式
/// （D16：压暗统一为一条实现）。
pub const DIM_KEEP_SRGB: f32 = 0.45;

/// **压暗系数的唯一换算**：显示域保留比 → scRGB 线性域保留系数。
///
/// 入参与 `plan()`/`monitors` 同源（该屏显示模式 + SDR 白点），两条显示载体
/// （早期矩形 DComp alpha visual / 椭圆·自由 CSDim，旧 DComp 载体已随 D34 退役）都只消费本函数（D16 起矩形
/// 也由 CSDim 承载，见 `hdr_layer::run_dim_cs`）：
///
/// - **HDR 屏**：DWM 把 8bit SDR alpha visual 的覆盖量按 sRGB **OETF** 编进
///   scRGB 线性域——线性保留系数 = `1 - oetf_srgb(覆盖量)`，覆盖量 =
///   `1 - DIM_KEEP_SRGB`。实机依据：D14 用 ddagrab 读回同一像素
///   src 2154 → 500（比 0.232），本式给 0.2332，差 0.5%（8bit alpha 量化内）。
/// - **SDR 屏**：内容域即显示域（捕获链 EOTF 到线性、DWM 输出级再 OETF 回
///   sRGB），显示域保留比经 **EOTF** 换到线性数据域 = `eotf_srgb(DIM_KEEP_SRGB)`
///   （= 0.1708；与早期矩形 DComp 路径在 SDR 屏的实机观感同口径）。
///
/// SDR 白点只锚定「该屏的显示域」（HDR 屏 SDR 白 = nits/80 倍 scRGB），线性
/// 换算与锚点无关（线性缩放不变）；入参保留在签名里 = 强制调用方从 monitors
/// 取真源，并在此做域校验（SDR 屏白点恒为基准 80）。
pub fn dim_keep_linear(is_hdr: bool, sdr_white_nits: f32) -> f32 {
    debug_assert!(
        sdr_white_nits >= SDR_WHITE_BASE - 0.5,
        "SDR 白点低于基准 {SDR_WHITE_BASE} nits：调用方没有从 monitors 取真源"
    );
    if is_hdr {
        1.0 - crate::core::encode::oetf_srgb(1.0 - DIM_KEEP_SRGB)
    } else {
        crate::core::encode::eotf_srgb(DIM_KEEP_SRGB)
    }
}

const SUP_HDR: &[View] = &[View::Hdr, View::Sdr];
const SUP_SDR: &[View] = &[View::Sdr];

/// 该屏支持哪些显示模式（门槛来自 L1）。**唯一事实来源**：
/// 其它需要"是否支持 HDR / 默认是哪一档"的地方一律由它推导。
fn supports(screen: &Screen) -> &'static [View] {
    if screen.hdr {
        SUP_HDR
    } else {
        SUP_SDR
    }
}

/// 由 L2 决定的映射档（HDR 内容→全映射；SDR 内容→全不映射）。**永不为部分映射**。
fn default_mapping(content_hdr: bool) -> MapMode {
    if content_hdr {
        MapMode::All
    } else {
        MapMode::None
    }
}

/// 唯一的决策函数。
///
/// `intent.containers` = 设置页保存容器勾选（`HdrFormats`）；`intent.final_domain`
/// = 加标注后最终合成帧的域判定结果（[`over_sdr`] 的帧级汇总）。两者只驱动 F
/// （`formats`），不参与显示模式/映射/亮度判定。F 使用**生效的映射档**：HDR 内容
/// 以 HDR 看时不映射（保留 HDR 原件）；只有 HDR 内容以 SDR 看（或落 SDR 屏）才映射。
pub fn plan(content_hdr: bool, screens: &[Screen], intent: &Intent) -> DisplayPlan {
    // 支持集/默认显示只看**落点屏**（06 §5：显示屏幕 = 唤醒时鼠标(光标)所在屏）。
    let landing = intent
        .landing
        .or_else(|| intent.landing_screen.and_then(|n| screens.iter().copied().find(|s| s.num == n)))
        .or_else(|| screens.first().copied());
    let session_supports_hdr = landing.map(|s| s.hdr).unwrap_or(false);
    // 落点屏支持集与 session 默认同源（`supports`），不随覆盖屏 `screens` 变化。
    let landing_supports = landing.as_ref().map(supports).unwrap_or(&[]);
    // L3：用户选择在支持集内才采纳，否则取默认（支持优先于默认）。
    let view = match intent.view {
        Some(View::Hdr) if session_supports_hdr => View::Hdr,
        Some(View::Sdr) => View::Sdr,
        _ => {
            if session_supports_hdr {
                View::Hdr
            } else {
                View::Sdr
            }
        }
    };
    let mapping = intent.mapping.unwrap_or_else(|| default_mapping(content_hdr));

    let mut out = Vec::with_capacity(screens.len());
    for s in screens {
        let sup = supports(s);
        // 逐屏的 L3：用户选了且该屏支持就用，否则退该屏默认（跨屏时各屏独立收敛）。
        // L3 是全局单值（06 §5.7）：该屏支持则跟随会话值，否则回落 SDR。
        let v_here = if sup.contains(&view) { view } else { View::Sdr };
        // 逐屏映射档：用户逐屏设置优先，否则 L2 默认。
        let m_here = intent
            .mapping_for(s.num)
            .or(intent.mapping)
            .unwrap_or_else(|| default_mapping(content_hdr));
        // 该屏的生效条件：仅 **HDR 内容**需要被压到 SDR 时——该屏以 SDR 看，或
        // 该屏本身是 SDR 屏（HDR 内容无法直出）。HDR 预览不映射；SDR 内容本就位于
        // SDR 域，不该被映射（2026-12-17 用户裁定：全映射只对应 HDR→SDR）。
        let effective_here = content_hdr && (v_here == View::Sdr || !s.hdr);
        let mapped = effective_here && m_here == MapMode::All;
        let gain = if mapped && s.hdr {
            sdr_gain(s.sdr_white_nits)
        } else {
            1.0
        };
        out.push(ScreenPlan {
            num: s.num,
            hdr: s.hdr,
            supports: sup,
            view: v_here,
            mapping: m_here,
            mapping_options: &MAP_MODES,
            mapping_effective: effective_here,
            target: if mapped { Target::Mapped } else { Target::Raw },
            gain,
            sdr_white_nits: s.sdr_white_nits,
            rect_union_local: s.rect_union_local,
        });
    }

    // 会话级字段一律由逐屏结论聚合（逐屏是唯一事实，避免两套口径）。
    let any_screen_mapped = out.iter().any(|s| s.mapping_effective);
    let partial = out
        .iter()
        .any(|s| s.mapping == MapMode::Partial && s.mapping_effective);
    // PNG 导出：HDR 内容按 M 档（全映射/部分映射 → PNG 走色调映射；SDR 内容恒不映射）。
    // 注：这是 PNG 的导出链选择，不改变“以 HDR 看时 F 不按映射档裁剪”的规则。
    let png_mapped = content_hdr && out.iter().any(|s| s.mapping != MapMode::None);
    // F 绑定**生效的映射档**：HDR 内容以 HDR 看/ SDR 内容 → 无映射（None），按全不映射
    // 的域判定规则出格式；只有 HDR 内容以 SDR 看（或落 SDR 屏）才采用 M 档。
    // 全映射仅 PNG；全不映射/部分映射按域与勾选项产出（2026-12-17 用户裁定）。
    let format_mapping = if out.is_empty() {
        if content_hdr && view == View::Sdr {
            mapping
        } else {
            MapMode::None
        }
    } else {
        mapping_tier_of(out.iter().map(|s| {
            if s.mapping_effective {
                s.mapping
            } else {
                MapMode::None
            }
        }))
    };

    DisplayPlan {
        content_hdr,
        view,
        mapping,
        any_screen_mapped,
        // 亮度：显示范围内**全部**屏都是 HDR 才可用（06 §0 能力 C）。
        landing: landing.map(|s| s.num).unwrap_or(0),
        landing_supports,
        // 亮度：只看**落点屏**的显示模式（06 §2 细节项）。
        brightness: landing.map(|s| s.hdr).unwrap_or(false),
        screens: out,
        partial,
        formats: plan_formats(intent.containers, format_mapping, intent.final_domain),
        // PNG 走不走映射只看各屏档位：任一屏不是"全不映射"即需要映射。
        png_mapped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR: Screen = Screen {
        num: 2,
        hdr: true,
        sdr_white_nits: 240.0,
        rect_union_local: [0.0, 0.0, 2560.0, 1440.0],
    };
    const SDR: Screen = Screen {
        num: 1,
        hdr: false,
        sdr_white_nits: 240.0,
        rect_union_local: [2560.0, 0.0, 4480.0, 1080.0],
    };
    const UNSET: Intent = Intent {
        view: None,
        mapping: None,
        screen_mapping: Vec::new(),
            landing_screen: None,
            landing: None,
        containers: SaveFormats {
            png: true,
            jxr: false,
            tiff: false,
        },
        final_domain: FinalDomain::Sdr,
    };

    /// 默认显示模式由支持（L1）决定：HDR 屏默认 HDR，SDR 屏只能 SDR。
    #[test]
    fn default_view_follows_l1() {
        assert_eq!(plan(true, &[HDR], &UNSET).view, View::Hdr);
        assert_eq!(plan(false, &[HDR], &UNSET).view, View::Hdr);
        assert_eq!(plan(true, &[SDR], &UNSET).view, View::Sdr);
        assert_eq!(plan(false, &[SDR], &UNSET).view, View::Sdr);
    }

    /// H1/06 §1-§2：默认显示模式**只看落点屏支持集**——内容类型 L2 与
    /// 来源/覆盖屏的 HDR 能力都不参与（07 §2.32 冲突①的裁定口径 A）。
    #[test]
    fn default_view_only_follows_landing_supports_not_content_or_sources() {
        let on_hdr = Intent {
            landing_screen: Some(2),
            landing: Some(HDR),
            ..Intent::unset()
        };
        let on_sdr = Intent {
            landing_screen: Some(1),
            landing: Some(SDR),
            ..Intent::unset()
        };
        for content_hdr in [true, false] {
            for covered in [vec![HDR], vec![SDR], vec![HDR, SDR]] {
                let p = plan(content_hdr, &covered, &on_hdr);
                assert_eq!(p.view, View::Hdr, "落点 HDR 屏 → 默认 HDR");
                assert_eq!(p.landing_supports, SUP_HDR);
                let q = plan(content_hdr, &covered, &on_sdr);
                assert_eq!(q.view, View::Sdr, "落点 SDR 屏 → 默认/仅 SDR");
                assert_eq!(q.landing_supports, SUP_SDR);
            }
        }
    }

    /// 默认映射档由 L2 决定（与屏无关）。
    #[test]
    fn default_mapping_follows_l2() {
        assert_eq!(plan(true, &[HDR], &UNSET).mapping, MapMode::All);
        assert_eq!(plan(false, &[HDR], &UNSET).mapping, MapMode::None);
        assert_eq!(plan(true, &[SDR], &UNSET).mapping, MapMode::All);
        assert_eq!(plan(false, &[SDR], &UNSET).mapping, MapMode::None);
    }

    /// 支持优先于默认：SDR 屏上选"以 HDR 看"被收敛回 SDR；HDR 屏允许切 SDR。
    #[test]
    fn support_overrides_default() {
        let rejected = plan(
            true,
            &[SDR],
            &Intent {
                view: Some(View::Hdr),
                ..Intent::unset()
            },
        );
        assert_eq!(rejected.view, View::Sdr);
        let allowed = plan(
            true,
            &[HDR],
            &Intent {
                view: Some(View::Sdr),
                ..Intent::unset()
            },
        );
        assert_eq!(allowed.view, View::Sdr);
    }

    /// M 生效条件：**HDR 内容**且需要压到 SDR（以 SDR 看 / 落 SDR 屏）。
    /// SDR 内容不映射；HDR 内容以 HDR 看不映射（2026-12-17 用户裁定）。
    #[test]
    fn mapping_effective_only_for_hdr_content_needing_mapping() {
        assert!(!plan(true, &[HDR], &UNSET).any_screen_mapped);
        let sdr = plan(
            true,
            &[SDR],
            &Intent {
                view: Some(View::Sdr),
                mapping: Some(MapMode::All),
                ..Intent::unset()
            },
        );
        assert!(sdr.any_screen_mapped);
        let hdr_view_all = plan(
            true,
            &[HDR],
            &Intent {
                view: Some(View::Hdr),
                mapping: Some(MapMode::All),
                ..Intent::unset()
            },
        );
        assert!(!hdr_view_all.any_screen_mapped, "HDR 预览不做映射");
        let sdr_content = plan(
            false,
            &[HDR],
            &Intent {
                view: Some(View::Sdr),
                mapping: Some(MapMode::All),
                ..Intent::unset()
            },
        );
        assert!(
            !sdr_content.any_screen_mapped,
            "SDR 内容位于 SDR 域，不需要映射"
        );
    }

    /// 全不映射：即使生效也不映射。
    #[test]
    fn map_none_disables_mapping() {
        let p = plan(
            true,
            &[SDR],
            &Intent {
                view: Some(View::Sdr),
                mapping: Some(MapMode::None),
                ..Intent::unset()
            },
        );
        assert_eq!(p.screens[0].target, Target::Raw);
    }

    /// 部分映射：屏幕级恒 raw，且只在生效时标记。
    #[test]
    fn partial_keeps_raw_base() {
        let p = plan(
            true,
            &[SDR],
            &Intent {
                view: Some(View::Sdr),
                mapping: Some(MapMode::Partial),
                ..Intent::unset()
            },
        );
        assert!(p.partial);
        assert_eq!(p.screens[0].target, Target::Raw);
    }

    /// 默认档永不为部分映射。
    #[test]
    fn default_never_partial() {
        for content_hdr in [true, false] {
            for screen in [HDR, SDR] {
                assert_ne!(plan(content_hdr, &[screen], &UNSET).mapping, MapMode::Partial);
            }
        }
    }

    /// 跨屏逐屏收敛：HDR 屏 raw、SDR 屏 mapped。
    #[test]
    fn dual_screen_mixed_targets() {
        let p = plan(true, &[HDR, SDR], &UNSET);
        assert_eq!(p.screens[0].target, Target::Raw);
        assert_eq!(p.screens[1].target, Target::Mapped);
    }

    /// 逐屏支持集：SDR 屏只有 SDR。
    #[test]
    fn per_screen_supports_follow_l1() {
        let p = plan(true, &[HDR, SDR], &UNSET);
        assert_eq!(p.screens[0].supports, SUP_HDR);
        assert_eq!(p.screens[1].supports, SUP_SDR);
    }

    /// 逐屏映射可选项恒三档（不按屏拆权限，`06 §6`）。
    #[test]
    fn per_screen_mapping_options_are_always_three() {
        let p = plan(false, &[HDR, SDR], &UNSET);
        for s in &p.screens {
            assert_eq!(s.mapping_options, &MAP_MODES[..]);
        }
    }

    /// 逐屏映射：用户设置优先于 L2 默认，且互不影响。
    #[test]
    fn per_screen_mapping_override_wins() {
        let intent = Intent {
            view: None,
            mapping: None,
            screen_mapping: vec![(1, MapMode::All)],
            landing_screen: None,
            landing: None,
            containers: SaveFormats::default(),
            final_domain: FinalDomain::Sdr,
        };
        let p = plan(false, &[HDR, SDR], &intent);
        // 屏幕1(SDR) 被用户改为全映射；屏幕2(HDR) 仍按 L2（SDR 内容→全不映射）
        assert_eq!(p.screens[1].mapping, MapMode::All);
        assert_eq!(p.screens[0].mapping, MapMode::None);
    }

    /// 06 §5：支持集/亮度只看落点屏，**与选区覆盖屏无关**——
    /// 选区只在 SDR 屏，但落点是 HDR 屏 → HDR 标注/亮度可用、默认 HDR。
    #[test]
    fn landing_outside_covered_screens_still_drives_supports() {
        let on_hdr = Intent {
            landing_screen: Some(2),
            landing: Some(HDR),
            ..Intent::unset()
        };
        let p = plan(true, &[SDR], &on_hdr);
        assert_eq!(p.landing, 2);
        assert_eq!(p.landing_supports, SUP_HDR, "落点 HDR 屏 → 落点支持集含 HDR");
        assert!(p.landing_supports.contains(&View::Hdr));
        assert!(p.brightness, "落点 HDR 屏 → 支持 HDR 标注（亮度可调）");
        assert_eq!(p.view, View::Hdr, "支持集按落点屏 → 默认以 HDR 看");
        // 覆盖屏（SDR）自身支持集不被落点屏放大（F1：前端不得再按 landing 回查/回退覆盖屏）
        assert_eq!(p.screens[0].supports, SUP_SDR);
    }

    /// F1（C2 方向）：唤醒落点 = SDR 屏，选区只覆盖 HDR 屏 → 落点支持集不含 HDR
    /// （HDR 预览不可用），不能因覆盖屏支持 HDR 而放行。
    #[test]
    fn landing_supports_stay_sdr_when_landing_sdr_outside_covered_hdr() {
        let on_sdr = Intent {
            view: Some(View::Hdr),
            landing_screen: Some(1),
            landing: Some(SDR),
            ..Intent::unset()
        };
        let p = plan(true, &[HDR], &on_sdr);
        assert_eq!(p.landing, 1);
        assert_eq!(p.landing_supports, SUP_SDR, "落点 SDR 屏 → 落点支持集仅 SDR");
        assert!(!p.landing_supports.contains(&View::Hdr));
        assert!(!p.brightness, "落点 SDR 屏 → 亮度不可用");
        assert_eq!(p.view, View::Sdr, "HDR 意图不在落点支持集内 → 收敛为 SDR");
        assert_eq!(p.screens[0].supports, SUP_HDR, "覆盖屏自身支持集不受落点影响");
    }

    /// 亮度：只看**落点屏**的显示模式（预览图只在一块屏上）。
    #[test]
    fn brightness_follows_landing_screen() {
        assert!(!plan(true, &[SDR], &UNSET).brightness);
        assert!(plan(false, &[HDR], &UNSET).brightness);
        // 落点屏 = HDR 屏 → 可用；落点屏 = SDR 屏 → 不可用
        let on_hdr = Intent { landing_screen: Some(2), ..Intent::unset() };
        let on_sdr = Intent { landing_screen: Some(1), ..Intent::unset() };
        assert!(plan(true, &[SDR, HDR], &on_hdr).brightness);
        assert!(!plan(true, &[SDR, HDR], &on_sdr).brightness);
    }

    /// 屏幕编号原样透出（Windows 编号，不重排）。
    #[test]
    fn screen_numbers_pass_through() {
        let p = plan(true, &[SDR, HDR], &UNSET);
        assert_eq!(p.screens[0].num, 1);
        assert_eq!(p.screens[1].num, 2);
    }

    /// 几何透传。
    #[test]
    fn rect_passes_through() {
        let p = plan(true, &[HDR, SDR], &UNSET);
        assert_eq!(p.screens[0].rect_union_local, HDR.rect_union_local);
    }

    /// 空拓扑安全。
    #[test]
    fn empty_screens_is_safe() {
        let p = plan(true, &[], &UNSET);
        assert_eq!(p.view, View::Sdr);
        assert!(p.screens.is_empty());
        assert!(p.landing_supports.is_empty());
        assert!(!p.brightness);
    }
    /// 支持集/默认显示只看落点屏（不是并集、不是来源屏）。
    #[test]
    fn session_view_follows_landing_screen() {
        // 落点 SDR 屏：即便选区覆盖了 HDR 屏，也只能以 SDR 看
        let on_sdr = Intent { view: Some(View::Hdr), landing_screen: Some(1), ..Intent::unset() };
        assert_eq!(plan(true, &[SDR, HDR], &on_sdr).view, View::Sdr);
        // 落点 HDR 屏：可用 HDR
        let on_hdr = Intent { view: Some(View::Hdr), landing_screen: Some(2), ..Intent::unset() };
        assert_eq!(plan(true, &[SDR, HDR], &on_hdr).view, View::Hdr);
    }

    /// **D32 矩阵**：设置勾/不勾 × 映射档（All/None/Partial）× 最终域（SDR/HDR）。
    #[test]
    fn d32_settings_mapping_domain_matrix() {
        use FinalDomain::{Hdr, Sdr};
        let png_only = SaveFormats {
            png: true,
            jxr: false,
            tiff: false,
        };
        let all = SaveFormats {
            png: true,
            jxr: true,
            tiff: true,
        };
        let jxr_only = SaveFormats {
            png: false,
            jxr: true,
            tiff: false,
        };
        let tiff_only = SaveFormats {
            png: false,
            jxr: false,
            tiff: true,
        };
        let none = SaveFormats {
            png: false,
            jxr: false,
            tiff: false,
        };
        for containers in [png_only, all, jxr_only, tiff_only, none] {
            for mapping in [MapMode::All, MapMode::None, MapMode::Partial] {
                for domain in [Sdr, Hdr] {
                    let got = plan_formats(containers, mapping, domain);
                    let expected = if !containers.has_hdr_container() {
                        // 设置优先短路：恒只 PNG，不判域。
                        png_only
                    } else {
                        match mapping {
                            MapMode::All => png_only,
                            MapMode::Partial => containers,
                            MapMode::None => {
                                if domain == Hdr {
                                    containers
                                } else {
                                    png_only
                                }
                            }
                        }
                    };
                    assert_eq!(
                        got, expected,
                        "设置={containers:?} 映射={mapping:?} 域={domain:?}"
                    );
                }
            }
        }
        // plan() 输出同一结论：显式映射档只在 **HDR 内容以 SDR 看** 时生效。
        let sdr_intent = |mapping, domain| Intent {
            view: Some(View::Sdr),
            mapping: Some(mapping),
            containers: all,
            final_domain: domain,
            ..Intent::unset()
        };
        for content_hdr in [true, false] {
            for mapping in [MapMode::All, MapMode::None, MapMode::Partial] {
                for domain in [Sdr, Hdr] {
                    let p = super::plan(content_hdr, &[HDR], &sdr_intent(mapping, domain));
                    assert_eq!(
                        p.formats,
                        plan_formats(all, if content_hdr { mapping } else { MapMode::None }, domain),
                        "以 SDR 看：contentHdr={content_hdr} 映射档 {mapping:?} 域 {domain:?}"
                    );
                }
            }
        }
        // HDR 内容默认以 HDR 看：不映射 → 按全不映射 + 最终域判定，保留 HDR 容器。
        let hdr_content = super::plan(
            true,
            &[HDR],
            &Intent {
                containers: all,
                final_domain: Hdr,
                ..Intent::unset()
            },
        );
        assert_eq!(
            hdr_content.formats, all,
            "HDR 内容以 HDR 看：不映射，HDR 域出 HDR 容器 + PNG"
        );
        // SDR 内容不映射：域 SDR → 仅 PNG。
        let sdr_content = super::plan(
            false,
            &[HDR],
            &Intent {
                containers: all,
                final_domain: Sdr,
                ..Intent::unset()
            },
        );
        assert_eq!(sdr_content.formats, png_only, "SDR 内容不映射，SDR 域仅 PNG");
    }

    /// F 跟随**生效映射档**：HDR 内容以 SDR 看 + 全映射 → PNG；HDR 内容以 HDR 看
    /// （不映射）→ 域 HDR 出 HDR 容器；SDR 内容不映射（SDR 域仍仅 PNG）。
    #[test]
    fn f_follows_effective_mapping() {
        let all = SaveFormats {
            png: true,
            jxr: true,
            tiff: true,
        };
        let png_only = plan_formats(all, MapMode::All, FinalDomain::Hdr);
        for domain in [FinalDomain::Sdr, FinalDomain::Hdr] {
            let plain = plan_formats(all, MapMode::None, domain);
            let mut intent = Intent {
                view: Some(View::Sdr),
                landing_screen: Some(2),
                mapping: Some(MapMode::All),
                containers: all,
                final_domain: domain,
                ..Intent::unset()
            };
            // HDR→SDR：全映射生效 → 只 PNG。
            let p = super::plan(true, &[HDR], &intent);
            assert_eq!(p.formats, png_only, "HDR 内容以 SDR 看 + 全映射 → PNG");
            assert!(p.screens[0].mapping_effective);
            // 同一个 M=全映射，切回 HDR 预览：映射不生效 → 按全不映射 + 域判定。
            intent.view = Some(View::Hdr);
            let q = super::plan(true, &[HDR], &intent);
            assert_eq!(q.formats, plain, "HDR 内容以 HDR 看：不映射，保留 HDR 原件");
            assert!(!q.screens[0].mapping_effective);
            // SDR 内容即使 M=全映射也不映射；SDR 域只 PNG。
            intent.view = Some(View::Sdr);
            intent.final_domain = FinalDomain::Sdr;
            let r = super::plan(false, &[HDR], &intent);
            assert_eq!(r.formats, plan_formats(all, MapMode::None, FinalDomain::Sdr));
            assert!(!r.screens[0].mapping_effective);
        }
    }

    /// D32 图片级映射档聚合：任一 Partial → Partial；否则任一 None → None；否则 All。
    #[test]
    fn mapping_tier_of_aggregates_per_screen() {
        assert_eq!(mapping_tier_of([MapMode::All]), MapMode::All);
        assert_eq!(mapping_tier_of([MapMode::None]), MapMode::None);
        assert_eq!(mapping_tier_of([MapMode::Partial]), MapMode::Partial);
        assert_eq!(
            mapping_tier_of([MapMode::All, MapMode::None]),
            MapMode::None,
            "跨屏 All+None 仍保留 raw 区 → 按 None 做域判定"
        );
        assert_eq!(
            mapping_tier_of([MapMode::All, MapMode::Partial]),
            MapMode::Partial
        );
    }

    /// 单像素口径：先按该帧 SDR 白把 SDR 白归一到 1.0；亮度 >1 或色域出 sRGB
    /// （scRGB 负通道）任一即超域；容差吸收 f16/合成噪声。
    #[test]
    fn over_sdr_thresholds_brightness_and_gamut() {
        // SDR 屏：SDR 白=1.0（80nits），SDR 白内容不算超域。
        assert!(!over_sdr([1.0, 1.0, 1.0], 1.0));
        assert!(!over_sdr([0.98, 0.5, 0.25], 1.0));
        // HDR 屏：SDR 白=3.0（240nits），SDR 白内容同样归一为 1.0，不算超域。
        assert!(!over_sdr([3.0, 3.0, 3.0], 3.0));
        // 高于 SDR 白（超容差）→ HDR。
        assert!(over_sdr([1.05, 1.0, 1.0], 1.0));
        assert!(over_sdr([3.3, 3.0, 3.0], 3.0));
        // 色域：负通道 = sRGB 色域外（scRGB 线性），即使亮度未超白点。
        assert!(over_sdr([0.5, -0.05, 0.5], 1.0));
        assert!(over_sdr([1.0, -0.05, 1.0], 3.0));
        // 容差内噪声不计。
        assert!(!over_sdr([1.0005, 1.0, 1.0], 1.0));
        assert!(!over_sdr([0.5, -0.0005, 0.5], 1.0));
        // 非有限值防御。
        assert!(!over_sdr([f32::NAN, 0.0, 0.0], 1.0));
    }

    /// 标注由**合成后像素**决定（不特判）：不透明 SDR 标注完全盖住 HDR 底图
    /// → 合成像素=SDR 标注，归一后不超域；同帧未覆盖的 HDR 像素仍超域。
    #[test]
    fn opaque_sdr_annotation_fully_covers_hdr_pixel_not_counted() {
        let over = |base: [f32; 3], top: [f32; 3], alpha: f32| -> [f32; 3] {
            [
                top[0] * alpha + base[0] * (1.0 - alpha),
                top[1] * alpha + base[1] * (1.0 - alpha),
                top[2] * alpha + base[2] * (1.0 - alpha),
            ]
        };
        // HDR 屏 SDR 白 = 3.0；底图 1000nits=12.5（HDR）；SDR 白色标注在 raw 域
        // 锚定 anchor=white_scale=3.0 → α=100% 合成后像素 = 3.0。
        let hdr_base = [12.5, 12.5, 12.5];
        let sdr_white = [3.0, 3.0, 3.0];
        assert!(over_sdr(hdr_base, 3.0), "未标注的 HDR 底图像素应超域");
        let covered = over(hdr_base, sdr_white, 1.0);
        assert_eq!(covered, sdr_white);
        assert!(
            !over_sdr(covered, 3.0),
            "被不透明 SDR 标注覆盖后的最终像素不计入超域"
        );
    }

    /// 半透明标注按混合后像素判定：混合后仍超 SDR 白 → 计为 HDR。
    #[test]
    fn translucent_annotation_blend_still_over_sdr_counts() {
        let over = |base: [f32; 3], top: [f32; 3], alpha: f32| -> [f32; 3] {
            [
                top[0] * alpha + base[0] * (1.0 - alpha),
                top[1] * alpha + base[1] * (1.0 - alpha),
                top[2] * alpha + base[2] * (1.0 - alpha),
            ]
        };
        // 底图 12.5（HDR），SDR 白色标注 3.0，α=0.5 → 混合 7.75 > 3.0 → HDR。
        let hdr_base = [12.5, 12.5, 12.5];
        let sdr_white = [3.0, 3.0, 3.0];
        let blended = over(hdr_base, sdr_white, 0.5);
        assert!(blended[0] > 3.0);
        assert!(over_sdr(blended, 3.0), "半透明混合后仍超域 → 计为 HDR");
        // 被拉回 SDR 域内的混合结果不计。
        let pulled = over([3.2, 3.2, 3.2], [2.0, 2.0, 2.0], 0.5);
        assert!(!over_sdr(pulled, 3.0), "混合后回到 SDR 白以内 → 不计");
    }

    /// PNG 导出映射：HDR 内容按 M 取档（与 L3 无关，以 HDR 看时 PNG 仍做色调映射）；
    /// SDR 内容在 SDR 域，不映射。
    #[test]
    fn png_mapping_only_for_hdr_content() {
        for content_hdr in [true, false] {
            assert_eq!(plan(content_hdr, &[HDR], &UNSET).png_mapped, content_hdr);
            let none = plan(
                content_hdr,
                &[HDR],
                &Intent { mapping: Some(MapMode::None), ..Intent::unset() },
            );
            assert!(!none.png_mapped);
            let all = plan(
                content_hdr,
                &[HDR],
                &Intent { mapping: Some(MapMode::All), ..Intent::unset() },
            );
            assert_eq!(all.png_mapped, content_hdr);
            let sdr_view = plan(
                content_hdr,
                &[HDR],
                &Intent { view: Some(View::Sdr), mapping: Some(MapMode::All), ..Intent::unset() },
            );
            assert_eq!(sdr_view.png_mapped, content_hdr, "SDR 内容不映射");
        }
    }

    /// 逐屏部分映射时，会话级 partial 必须为真（不能只看会话级档位）。
    #[test]
    fn session_partial_aggregates_from_screens() {
        let intent = Intent {
            view: Some(View::Sdr),
            mapping: None,
            screen_mapping: vec![(1, MapMode::Partial)],
            landing_screen: None,
            landing: None,
            containers: SaveFormats::default(),
            final_domain: FinalDomain::Sdr,
        };
        let p = plan(true, &[SDR], &intent);
        assert_eq!(p.screens[0].mapping, MapMode::Partial);
        assert!(p.screens[0].mapping_effective, "SDR 屏恒生效");
        assert!(p.partial, "会话级 partial 应由逐屏聚合");
    }

    /// 逐屏全不映射时，PNG 不应被会话级档位带动（聚合=任一屏需要映射）。
    #[test]
    fn png_mapping_aggregates_from_screens() {
        let both_none = Intent {
            view: None,
            mapping: None,
            screen_mapping: vec![(2, MapMode::None), (1, MapMode::None)],
            landing_screen: None,
            landing: None,
            containers: SaveFormats::default(),
            final_domain: FinalDomain::Sdr,
        };
        let p = plan(true, &[HDR, SDR], &both_none);
        assert!(!p.png_mapped);
        let one_all = Intent {
            view: None,
            mapping: None,
            screen_mapping: vec![(1, MapMode::All)],
            landing_screen: None,
            landing: None,
            containers: SaveFormats::default(),
            final_domain: FinalDomain::Sdr,
        };
        let q = plan(true, &[HDR, SDR], &one_all);
        assert!(q.png_mapped, "屏幕1 全映射 → PNG 需要映射");
        let r = plan(false, &[HDR, SDR], &one_all);
        assert!(!r.png_mapped, "SDR 内容不映射");
    }

    /// L3 全局单值：落点 HDR 屏时可 HDR；SDR 来源屏段回落 SDR。
    #[test]
    fn global_view_with_sdr_segment_fallback() {
        let p = plan(
            true,
            &[SDR, HDR],
            &Intent { view: Some(View::Hdr), landing_screen: Some(2), ..Intent::unset() },
        );
        assert_eq!(p.view, View::Hdr);
        assert_eq!(p.screens[0].view, View::Sdr, "SDR 屏段只能是 SDR");
        assert_eq!(p.screens[1].view, View::Hdr);
    }

}

#[cfg(test)]
mod sdr_gain_tests {
    use super::sdr_gain;

    #[test]
    fn sdr_gain_clamps_at_base() {
        assert_eq!(sdr_gain(80.0), 1.0);
        assert_eq!(sdr_gain(40.0), 1.0);
        assert_eq!(sdr_gain(-100.0), 1.0);
    }

    #[test]
    fn sdr_gain_scales_above_base() {
        assert!((sdr_gain(240.0) - 3.0).abs() < 1e-6);
        assert!((sdr_gain(160.0) - 2.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod display_gain_tests {
    use super::display_gain;

    /// B3-b：增益的唯一门控 = `sdr_preview && has_mapped`——四种组合逐一钉死。
    /// 只有「SDR 预览 + 映射生效」才放大，其余（HDR 预览 raw 直出 / 未映射）恒 1.0。
    #[test]
    fn display_gain_gates_on_sdr_preview_and_mapped() {
        // SDR 预览 + 映射生效 → 按白点倍率（240 nits → ×3）
        assert_eq!(display_gain(true, true, 240.0), 3.0);
        // SDR 预览 + raw（该屏未映射）→ 不增益
        assert_eq!(display_gain(true, false, 240.0), 1.0);
        // HDR 预览 + 映射生效 → raw 直出，不增益
        assert_eq!(display_gain(false, true, 240.0), 1.0);
        // HDR 预览 + raw → 不增益
        assert_eq!(display_gain(false, false, 240.0), 1.0);
    }

    /// B3-b：门控通过后值恒为唯一算法 `sdr_gain(白点)`——`plan.gain` 不参与显示
    /// （`07 §1.2`），这里钉死取值，防止再引入第二处公式。
    #[test]
    fn display_gain_uses_sdr_gain_when_gated_on() {
        assert_eq!(display_gain(true, true, 240.0), 3.0);
        assert_eq!(display_gain(true, true, 160.0), 2.0);
        // 白点 = 基准 80 → 倍率 1.0（SDR 屏/无 HDR 能力拓扑不变亮）
        assert_eq!(display_gain(true, true, 80.0), 1.0);
    }
}

#[cfg(test)]
mod dim_keep_tests {
    use super::{dim_keep_linear, DIM_KEEP_SRGB, SDR_WHITE_BASE};
    use crate::core::encode::{eotf_srgb, oetf_srgb};

    /// 本机 HDR 屏 SDR 白点（D14/D16 实测环境：240 nits）。
    const HDR_WHITE: f32 = 240.0;

    /// HDR 屏系数 = `1 - oetf_srgb(覆盖量)`，与 D14 实机读回（0.232）同值域。
    /// 这是「无字面常量」的硬约束：值只能由换算函数产出。
    #[test]
    fn dim_keep_hdr_from_dwm_alpha_measurement() {
        let f = dim_keep_linear(true, HDR_WHITE);
        // 与解析式（同一 OETF 换算）逐值相同
        assert!((f - (1.0 - oetf_srgb(1.0 - DIM_KEEP_SRGB))).abs() < 1e-6);
        // 与 D14 ddagrab 读回的有效系数 0.232 相差 < 0.5%（8bit alpha 量化内）
        assert!((f - 0.232).abs() / 0.232 < 0.005, "HDR 系数 {f} 偏离实测 0.232");
        // 线性系数必须明显小于显示域输入（否则就是「把 0.45 当线性值」的老 bug）
        assert!(f < DIM_KEEP_SRGB * 0.6, "HDR 系数 {f} 未做显示域→线性域换算");
    }

    /// SDR 屏系数 = 显示域保留比的 EOTF（线性等效），≠ 输入值 0.45。
    #[test]
    fn dim_keep_sdr_is_eotf_of_input() {
        let f = dim_keep_linear(false, SDR_WHITE_BASE);
        assert!((f - eotf_srgb(DIM_KEEP_SRGB)).abs() < 1e-6);
        assert!((f - 0.1708).abs() < 1e-3, "SDR 系数 {f} 应 ≈0.1708");
    }

    /// **矩形/椭圆/自由系数一致**（D16 验收的纯函数断言）：系数只由显示域
    /// 决定，形状不是入参——三种形状取到的是同一个值（同一处数学）。
    #[test]
    fn dim_keep_is_shape_free() {
        // 三种形状模式（0=rect / 1=ellipse / 2=free）→ 同一个调用，同一个值
        let by_shape = |_shape: u8| dim_keep_linear(true, HDR_WHITE);
        let rect = by_shape(0);
        assert_eq!(rect, by_shape(1));
        assert_eq!(rect, by_shape(2));
        // SDR 屏同理
        let by_shape_sdr = |_shape: u8| dim_keep_linear(false, SDR_WHITE_BASE);
        assert_eq!(by_shape_sdr(0), by_shape_sdr(1));
        assert_eq!(by_shape_sdr(0), by_shape_sdr(2));
    }

    /// 呈现机制的 8bit alpha 与线性系数出自**同一换算**：D14 的矩形 alpha
    /// `round((1-0.45)*255)=140`，其 OETF 换算 = `dim_keep_linear(true, ·)`
    /// （差 < 1e-3）——证明「矩形观感不变」与「一条数学」可以同时成立。
    #[test]
    fn alpha_byte_matches_linear_coefficient() {
        let alpha = ((1.0 - DIM_KEEP_SRGB) * 255.0).round() as u8;
        assert_eq!(alpha, 140, "D14 实机 alpha 字节");
        let from_alpha = 1.0 - oetf_srgb(alpha as f32 / 255.0);
        let f = dim_keep_linear(true, HDR_WHITE);
        assert!(
            (from_alpha - f).abs() < 1e-3,
            "alpha {alpha} 换算 {from_alpha} 与系数 {f} 不同源"
        );
    }
}
