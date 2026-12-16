//! 2.2(e) compose 统一管线（主线 B 阶段2.2e · 决策 #12 · 定稿落地统一执行计划 §七.7 五）。
//!
//! ## 职责
//! `compose(base, els, selected, hover) -> Tex_Final` = 显示 + 导出唯一渲染管线。
//! 指令流切片（Command Stream Slicing）多 Pass：内容层严格 Z-order（图形/文字段
//! D2D1 画入 Tex_Anno → PS Over 叠加；马赛克节点 → PS Mosaic uv 量化块化）+ Ping-Pong
//! FP16 交替；末步 UI 覆盖 Pass（D2D1 直绘 Tex_Final·永久置顶·不参与内容 Z-order）。
//!
//! ## 路线（§七.7 查证门③ · 2026-10-18 查证通过 + GPU smoke 实测）
//! Ping-Pong = FP16 `R16G16B16A16_FLOAT` + `RENDER_TARGET|SHADER_RESOURCE` + `USAGE_DEFAULT`
//! （D3D11.1 保证组合）；写 Pong(RTV) 读 Ping(SRV)·每 Pass 后交换；PS_Compose Over/Mosaic
//! 双模式（cb 切·Slice 2 加 Mosaic）；D2D1↔PS 交替同 immediate context 有序·无需 Flush；
//! UI 覆盖 Pass 反向直绘已由 anno_d2d `compose_reverse_overlay_smoke` 实测通过。
//!
//! ## Slice 进度
//! Slice 1 ✅：ping-pong 基建 + Over pass + GPU smoke。Slice 2 ✅：Mosaic 模式
//! （cb 切）+ els 切片循环 compose + Z-order smoke。Slice 3 ✅：UI 覆盖 Pass
//! 末步置顶（D2D1 直绘 Tex_Final·光晕 + text/mosaic 虚线框）+ 置顶 smoke。
//! Slice 4（当前）：Tex_Final 整合 hdr_layer run_composite（slot5 重绑 compose
//! ping·cb.anno.x=2 compose 分支·替代 t5/t6 内联合成（恒开）
//! = 零回归）。接入生产后模块级 `allow(dead_code)` 收窄移除。

// Slice 4 接入 hdr_layer run_composite 后：ComposePipeline/ping_srv 等生产在用；
// read_pixel 仍仅 smoke 用。模块级 allow 保留至 smoke/读回收口。

#![allow(clippy::missing_safety_doc)]

use windows::core::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::anno_d2d::{AnnoEl, AnnoTarget, CaretRect, EraserRing, HaloDomain};
use crate::gpu_util::{compile_shader_cached, create_tex, SDR_RECT_MAX, VS_SRC};
use crate::nlog;

// ============================== HLSL ==============================

/// compose 内容层 PS：三模式（cb `Mode.x` 切·0=Over / 1=Mosaic / 2=Mix 域选择）。
/// Over：Ping/Pong/Tex_Anno 同尺寸（成品图物理像素）→ `Load`（整数像素坐标·无过滤·
/// 1:1 对应）。预乘域 Porter-Duff：`out = anno + ping×(1−anno.a)`（anno 为 D2D1
/// PREMULTIPLIED 输出·ping 为累积底）——与 hdr_layer PSMain t5-over 成品图同一预乘
/// over 数学（查证门③ 已证）。
/// **标注锚定（域内 SDR 白 WYSIWYG·「问题二」仍有效的不变量）**：Over 分支对 anno 恒做
/// `anno.rgb × anchor`（保预乘·保 Over/alpha）——标注是合成进 scRGB 单表面的
/// SDR/UI 记号，按微软官方须 × (SDR 白/80) 方能与底图 SDR 白一致。anchor 由渲染域
/// 决定（单一真源 `core::save::anno_anchor`）：归一 SDR 域（SDR 预览 result_sdr /
/// PNG）=1.0；HDR/raw scRGB 域（HDR 预览 / TIFF·JXR）= white_scale=sdr_white/80。
/// **不再**对标注套 INV LUT/×k/cs/sh/mask/mode 分支——那些仅服务底图 tonemap
/// （底图不动）。
/// **越界处理分域（2026-10-28 根治「亮橙标注变黄绿·越亮越绿」）**：HDR/raw 域
/// 完全不钳（anchor>1 白标注须达 white_scale，钳回 1 即 80nits = 过暗根因）；
/// 归一 SDR 域（>1 无意义）对越界标注做**等比保色相封顶** `rgb × a/max3(rgb)`
/// （最亮通道=SDR 白·各通道比例不动）。旧口径逐通道 min 钳（本 Shader 外
/// 下游 PS `min(rgb,a)` 与 PNG 编码器截顶）会令 R 先截顶、G 继续涨 → 橙→黄→
/// 黄绿；改为等比封顶后下游钳制天然不达（底图同域走 Y 域等比 INV·两侧保色相
/// 口径对称）。
/// **逐区域 anchor（2026-10-28·A′ Mix 配套·推翻旧「整帧恒用单一 anchor」）**：
/// `AnnoAnchor.z > 0.5` 时，Over 分支调 `InSdrRegion`（与 Mix 分支**同一函数**·单一真源）
/// 逐像素在 x（HDR 域值）/ y（SDR 域值）间选 anchor——底图经 Mix 已逐区域双域（SDR 屏区
/// 采 result_sdr 归一 0~1、其余采 raw scRGB），单标量 anchor 必与其中一域错位（混合
/// 拓扑下 SDR 屏区标注过曝 / 纯 SDR 屏 + HDR 显示器全帧过曝）。`z=0` 时恒用 x（整帧
/// 单域：导出链、SDR 预览、纯 raw 无映射纹理·零回归）。
/// Mosaic：rect 内像素把采样 uv 吸附块网格中心（网格对齐本地原点
/// `floor(rp/block)*block`、块中心 +block/2、`SampleLevel` 免 mip、CLAMP 免越界）——
/// 与 hdr_layer PSMain t6 量化逐字同数学（2026-10-19 查证 L2757-2765）。
/// Mix（2026-10-28·A′ 口径）：SDR 屏区域取 MapTex(t4=CPU 映射纹理·与导出同源)、
/// 其余取 raw(t0)——Shader 零曲线数学（严禁在 Shader 重算 tonemap·A′ 纪律）。
const PS_COMPOSE_SRC: &str = r#"
#define SDR_RECT_MAX 4   // SDR 屏区域槽数（须与 Rust `gpu_util::SDR_RECT_MAX` 同值）

Texture2D<float4> PingTex : register(t0);
Texture2D<float4> AnnoTex : register(t1);
Texture2D<float4> MapTex : register(t4);     // Mix 域选择：SDR 屏区域取 CPU 映射纹理
SamplerState Smp : register(s0);

cbuffer ComposeCb : register(b0) {
    float4 Mode;        // x=0 Over / x=1 Mosaic / x=2 Mix（域选择·2026-10-28 A′口径）
    float4 MosaicRect;  // rect x0,y0,x1,y1（成品图本地像素）
    float4 BlockTexWh;  // x=block、y=纹理宽、z=纹理高
    float4 AnnoAnchor;  // 标注锚定（域内 SDR 白 WYSIWYG + A′ 逐区域）：x=HDR 域 anchor、
                        // y=SDR 域 anchor、z=逐区域启用（>0.5=按 SdrRects 逐像素在 x/y 间
                        // 选，0=恒用 x）、w=归一 SDR 域越界等比封顶启用（仅 z=0 时有义；
                        // z=1 时 SDR 区像素随判定自动封顶）。Over 分支恒 anno.rgb×anchor 后封顶
    float4 SdrRects[SDR_RECT_MAX]; // SDR 屏区域 xyxy（并集本地坐标·未用槽零填充）——
                        // 由 InSdrRegion 统一判定：Mix 据此选底图域（SDR 区取 MapTex·
                        // CPU 映射·与导出同源·Shader 零曲线数学·A′方案，其余取 raw
                        // PingTex 槽）；Over 在 AnnoAnchor.z>0.5 时以同一判定选标注 anchor
    float4 ResultOffset;// x,y = 成品图放置 rect 原点（并集本地坐标）；z,w = rect 尺寸/纹理尺寸
                        // 缩放比（滚轮缩放/动画期 rect≠纹理）——InSdrRegion 把成品图纹理
                        // 像素映射回并集坐标判屏：g = origin + p × scale
}

struct PSIn { float4 pos : SV_Position; };

// SDR 屏区域命中判定（单一真源：Mix 底图域选择与 Over 标注逐区域 anchor 共用本函数，
// 严禁各自复制判据——两者必须同帧同步，否则域边界错位）。
bool InSdrRegion(int3 p) {
    float2 g = ResultOffset.xy + float2((float)p.x, (float)p.y) * ResultOffset.zw;
    [unroll]
    for (int ri = 0; ri < SDR_RECT_MAX; ri++) {
        float4 r = SdrRects[ri];
        if (g.x >= r.x && g.x < r.z && g.y >= r.y && g.y < r.w) return true;
    }
    return false;
}

float4 PSMain(PSIn i) : SV_Target {
    int3 p = int3((int)i.pos.x, (int)i.pos.y, 0);
    if (Mode.x > 1.5) {
        // Mix 域选择（2026-10-28·A′ 口径·「SDR 屏上 HDR 预览变灰」根治）：SDR 屏
        // 区域取 MapTex（t4=result_sdr·CPU 映射纹理·与导出同源·Shader 零曲线数学），
        // 其余取 raw（t0 槽此刻绑 raw）。判定坐标 = 纹理像素 p × scale + origin
        // （scale=rect/纹理·滚轮缩放期 rect≠纹理；origin=放置 rect 原点·并集本地
        // 坐标·与 hdr_layer sdr_rects 同域）。⚠ 烘焙性：Mix 结果烘焙进 ping，放置 rect
        // 变更（Result/ResultMove）后必须重跑 recompose 重烘焙，否则域边界过时错位。
        if (InSdrRegion(p)) return MapTex.Load(p);
        return PingTex.Load(p); // t0 = raw（mix_pass 绑定）
    }
    float4 ping = PingTex.Load(p);
    if (Mode.x > 0.5) {
        // Mosaic：rect 内像素把采样 uv 吸附块网格中心（hdr_layer t6 量化同数学）
        float2 rp = float2(p.x, p.y);
        if (rp.x >= MosaicRect.x && rp.x < MosaicRect.z &&
            rp.y >= MosaicRect.y && rp.y < MosaicRect.w) {
            float2 uv = saturate((floor(rp / BlockTexWh.x) * BlockTexWh.x +
                BlockTexWh.x * 0.5) / BlockTexWh.yz);
            return PingTex.SampleLevel(Smp, uv, 0.0);
        }
        return ping;
    }
    // Over：预乘域 Porter-Duff（anno 叠于 ping 之上）·标注锚定 anno.rgb × anchor
    // （域内 SDR 白 WYSIWYG）。逐区域（z>0.5·A′ Mix 配套）：SDR 屏区取 y 且启用
    // 封顶、其余取 x 不钳；整帧单域（z=0）由 w 给封顶启用与否（HDR/raw 恒 false·
    // 白标注须达 white_scale；归一 SDR 域 true）。封顶=等比保色相：`rgb × a/max3(rgb)`
    // 把最亮通道拉到 SDR 白、比例不动——旧逐通道 min 钳令高亮暖色 R 先截顶变黄绿
    // （2026-10-28 根治；同式另见 hdr_layer PS 两处·三处同步勿改其一）。
    float4 anno = AnnoTex.Load(p);
    float anchor = AnnoAnchor.x;
    float cap = AnnoAnchor.w;
    if (AnnoAnchor.z > 0.5 && InSdrRegion(p)) { anchor = AnnoAnchor.y; cap = 1.0; }
    anno.rgb = anno.rgb * anchor;
    if (cap > 0.5) {
        float m = max(anno.r, max(anno.g, anno.b));
        if (m > anno.a) anno.rgb *= anno.a / m;
    }
    // 2026-12-02：标注有效区跟随选区形状——用底图 alpha 裁剪标注。
  // 椭圆/自由形状外底图 alpha=0，若直接 Over 会把标注画回外接矩形。
  anno *= saturate(ping.a);
  return anno + ping * (1.0 - anno.a);
}
"#;

// ============================== compose cbuffer ==============================

/// compose PS 常量缓冲（9 float4 = 144 字节·16 字节对齐·HLSL `cbuffer ComposeCb`
/// 声明需与之一致）。Slice 2 加：Mosaic 需 cb 切 Over/Mosaic + rect/block/纹理尺寸；
/// Over 分支亦读 Mode.x → over_pass/mosaic_pass 恒绑 cb（107ffb72：cbuffer 只上传
/// 未绑定 = 「管线健康 + 全黑」最高频遗漏）。2026-10-28 加 SdrRects/ResultOffset
/// （Mix 域选择·A′ 口径）。问题二：AnnoAnchor（标注只乘一个锚定系数）替代旧 AnnoMap/
/// CsParam/ShParam 三组映射参数——标注不再套 INV/cs/sh·仅 Over 分支 × anchor。
#[repr(C)]
#[derive(Clone, Copy)]
struct ComposeCb {
    /// x=模式（0=Over / 1=Mosaic / 2=Mix 域选择）
    mode: [f32; 4],
    /// mosaic rect x0,y0,x1,y1（成品图本地像素）
    mosaic_rect: [f32; 4],
    /// x=block、y=纹理宽、z=纹理高
    block_texwh: [f32; 4],
    /// 标注锚定（域内 SDR 白 WYSIWYG + A′ 逐区域）：`x=HDR 域 anchor、y=SDR 域 anchor、
    /// z=逐区域启用`（>0.5 时 Over 分支以 SdrRects/ResultOffset 逐像素在 x/y 间选，
    /// =0 恒用 x）、`w=归一 SDR 域越界等比封顶`（z=0 时生效；z=1 时 SDR 区像素随判定
    /// 自动封顶）——Over 分支 `anno.rgb × 所选值` 后按封顶域钳至 straight ≤1。
    /// 由 `set_anno_anchor`（整帧单域）或 `set_anno_anchor_regions`（A′ 逐区域·与
    /// mix_pass 同判据）写入。
    anno_anchor: [f32; 4],
    /// SDR 屏区域 xyxy（并集本地坐标·最多 SDR_RECT_MAX 个·未用槽零填充）——Mix 域选择
    /// （2026-10-28 A′ 口径）：SDR 屏区域取 CPU 映射纹理（与导出同源），其余 raw；
    /// Over 分支在 `AnnoAnchor.z>0.5` 时以**同一判定**（Shader `InSdrRegion`）逐像素选
    /// 标注 anchor（须与同帧 mix_pass 传值同源）；Mosaic 不读（填零）。
    sdr_rects: [[f32; 4]; SDR_RECT_MAX],
    /// 判定偏移：x,y = 成品图放置 rect 原点（并集本地坐标）——Mix/逐区域 Over 把
    /// 成品图本地像素映射回并集坐标判屏；其余分支不读。
    result_offset: [f32; 4],
}

// ============================== Ping-Pong FP16 RT|SRV ==============================

/// 标注锚定状态（域内 SDR 白 WYSIWYG + 2026-10-28 A′ 逐区域）：Over 分支上传 cb 的全量
/// 输入。`regions=false` 时整帧恒用 `hdr`（`sdr` 填同值·rects/offset 全零 = 区域判定
/// 恒不命中），与旧单标量行为逐字节一致（导出链 / SDR 预览 / 纯 raw 零回归）；
/// `regions=true` 时 Shader 按 `sdr_rects` + `result_offset` 逐像素在 `hdr`/`sdr` 间选，
/// 判定与 Mix 分支底图域选择同调 `InSdrRegion`（消除「底图双域 vs 标注单值」错位）。
#[derive(Clone, Copy)]
struct AnnoAnchorState {
    /// HDR/raw scRGB 域 anchor（=sdr_white/80）·cb `AnnoAnchor.x`
    hdr: f32,
    /// 归一 SDR 域 anchor（恒 1.0）·cb `AnnoAnchor.y`
    sdr: f32,
    /// 逐区域启用·cb `AnnoAnchor.z`（true=1.0）
    regions: bool,
    /// 归一 SDR 域越界等比封顶启用·cb `AnnoAnchor.w`（仅 regions=false 时有义；
    /// regions=true 时 SDR 区像素随 Shader 判定自动封顶）——true=域内 >1 无意义
    /// （result_sdr 归一 0~1 / PNG），越界标注 rgb×a/max3(rgb) 等比保色相封顶；
    /// false=HDR/raw scRGB 绝对亮度域（TIFF·JXR/mix 失败回退），不钳。
    cap: bool,
    /// SDR 屏区域 xyxy（并集本地坐标·未用槽零填充）·cb `SdrRects`
    sdr_rects: [[f32; 4]; SDR_RECT_MAX],
    /// 纹理像素→并集坐标映射 [x, y, sx, sy]·cb `ResultOffset`
    result_offset: [f32; 4],
}

impl AnnoAnchorState {
    /// 整帧单域（regions 关）：`hdr`/`sdr` 同值、rects/offset 全零；`cap`=归一 SDR 域
    /// （调用方与 `core::save::anno_anchor` 的 `is_sdr_domain` 同一判定给值）。
    fn uniform(anchor: f32, cap: bool) -> Self {
        Self {
            hdr: anchor,
            sdr: anchor,
            regions: false,
            cap,
            sdr_rects: [[0.0; 4]; SDR_RECT_MAX],
            result_offset: [0.0; 4],
        }
    }
}

/// FP16 RT|SRV 纹理三件套（ping-pong 单元）：纹理（持有防释放）+ RTV（写）+ SRV（读）。
struct RtTex {
    tex: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    srv: ID3D11ShaderResourceView,
}

/// 建一张 FP16 RT|SRV 纹理三件套（`RENDER_TARGET|SHADER_RESOURCE` + `USAGE_DEFAULT`
/// = D3D11.1 保证组合·复用 gpu_util `create_tex`·SRV/RTV 按纹理格式派生 FP16）。
unsafe fn create_rt_tex(device: &ID3D11Device, w: u32, h: u32) -> Result<RtTex> {
    let bind = (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32;
    let tex = create_tex(device, w, h, bind)?;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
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
    Ok(RtTex {
        tex,
        rtv: rtv.unwrap(),
        srv: srv.unwrap(),
    })
}

// ============================== compose 管线 ==============================

/// compose 多 Pass 管线：持 D3D11 设备链 + 全屏三角形 VS + PS_Compose + 光栅化状态 +
/// Ping-Pong FP16 RT|SRV（成品图物理尺寸）。会话内按成品图尺寸惰性建/尺寸变重建
/// （同 anno_d2d `AnnoTarget` 归属系）。Slice 1 提供 Over pass；Mosaic/UI 覆盖后续 Slice。
pub struct ComposePipeline {
    /// 持有设备引用（read_pixel 测试读回；生产不读，保留以保活 COM 引用）
    #[allow(dead_code)]
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    /// 光栅化：CullMode=None（全屏三角形免绕序依赖·同 hdr_layer）
    rs: ID3D11RasterizerState,
    /// 常量缓冲（ComposeCb·每 pass UpdateSubresource 后绑 b0）
    cb: ID3D11Buffer,
    /// 线性采样器（Mosaic 量化 uv 采样 ping·CLAMP·同 hdr_layer）
    sampler: ID3D11SamplerState,
    ping: RtTex,
    pong: RtTex,
    /// 标注锚定（不变量：标注只 ×anchor·不套底图映射参数；+ A′ 逐区域·见
    /// `set_anno_anchor` / `set_anno_anchor_regions`）：Over 分支恒做 `anno.rgb × 所选
    /// anchor`；缺省整帧中性 1.0（归一 SDR 域·逐区域关）。
    anno_anchor: AnnoAnchorState,
    /// D37-c：UI 光晕是否处于「整帧 SDR 归一显示域」（SDR 屏显示 / SDR 预览）。
    /// 仅由显示链按当前显示域（与标注 anchor/cap 同判定）下发；true 时光晕墨色取
    /// **映射后的本体颜色**（等比封顶）、false 为 HDR/raw 旧墨色。导出链无光晕。
    halo_sdr: bool,
    w: u32,
    h: u32,
}

impl ComposePipeline {
    /// 构建管线（w×h = 成品图物理像素）。`device`/`ctx` = hdr_layer 既有 D3D11 设备链
    /// （同一 immediate context·D2D1↔PS 交替有序）。
    pub unsafe fn new(
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        w: u32,
        h: u32,
    ) -> Result<Self> {
        let w = w.max(1);
        let h = h.max(1);

        // 着色器：复用 gpu_util 全屏三角 VS + 本模块 PS_Compose（D48：进程级字节码
        // 缓存；首次会话编译、后续/预热命中直接建对象——语义与 compile_shader 相同）
        let vs_blob = compile_shader_cached("nana_compose_vs", VS_SRC, s!("VSMain"), s!("vs_5_0"))?;
        let ps_blob = compile_shader_cached("nana_compose_ps", PS_COMPOSE_SRC, s!("PSMain"), s!("ps_5_0"))?;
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
        device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;
        device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;

        // 光栅化状态：不剔除背面（全屏三角形免绕序判定·同 hdr_layer）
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

        // 线性采样器（Mosaic 量化 uv 采样 ping；CLAMP 边缘·同 hdr_layer L1782）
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

        // 常量缓冲（ComposeCb·每 pass UpdateSubresource 全量填·同 hdr_layer L1822）
        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<ComposeCb>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cb: Option<ID3D11Buffer> = None;
        device.CreateBuffer(&cb_desc, None, Some(&mut cb))?;

        let ping = create_rt_tex(device, w, h)?;
        let pong = create_rt_tex(device, w, h)?;
        // D37-c：光晕层初值透明（首次 compose 前若显示 PS 采样不残留未初始化内存）。
        ctx.OMSetRenderTargets(Some(&[Some(pong.rtv.clone())]), None);
        ctx.ClearRenderTargetView(&pong.rtv, &[0.0, 0.0, 0.0, 0.0]);
        ctx.OMSetRenderTargets(None, None);
        nlog!("[compose] 管线建成：{w}×{h}·ping-pong FP16 RT|SRV·PS_Compose Over/Mosaic（Slice 2）");

        Ok(Self {
            device: device.clone(),
            ctx: ctx.clone(),
            vs: vs.unwrap(),
            ps: ps.unwrap(),
            rs: rs.unwrap(),
            cb: cb.unwrap(),
            sampler: sampler.unwrap(),
            ping,
            pong,
            anno_anchor: AnnoAnchorState::uniform(1.0, true), // 缺省中性（归一 SDR 域·含封顶）·按域覆盖
            halo_sdr: false,
            w,
            h,
        })
    }

    /// 靶尺寸（成品图物理像素）。
    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    /// 标注锚定·**整帧单域**（域内 SDR 白 WYSIWYG）：`anchor` = 当前渲染域的 SDR 白
    /// 表示——归一 SDR 域（SDR 预览 result_sdr / PNG）传 1.0；HDR/raw
    /// scRGB 域（HDR 预览 / TIFF·JXR）传 white_scale=sdr_white/80（微软官方：SDR
    /// 内容合成进 FP16 scRGB 须 × SdrWhite/80）。`cap` = 同一域的越界等比封顶启用
    /// （归一 SDR 域 true：>1 无意义，封顶保色相；HDR/raw 域 false：绝对亮度不钳），
    /// 调用方与 `anno_anchor` 的 `is_sdr_domain` 同判定。逐区域关（regions=false）。
    /// 由 `core::save::anno_anchor` 单一真源计算后下发（导出链 compose_export 与
    /// 显示链非混合场景共用·infallible·非 unsafe·无纹理上传）。
    pub fn set_anno_anchor(&mut self, anchor: f32, cap: bool) {
        self.anno_anchor = AnnoAnchorState::uniform(anchor, cap);
    }

    /// D37-c：标记当前显示是否为「整帧 SDR 归一域」（SDR 屏显示或 SDR 预览·regions=false）
    /// ——UI 光晕层在该域下墨色取映射后本体色（`HaloDomain::Mapped`）。仅 regions=false
    /// 时使用：逐区域拓扑（regions=true）的域由 `sdr_rects`/`result_offset` 按区域
    /// 逐像素判定（SDR 区 Mapped / HDR 区 Legacy），不读本标志。导出链
    /// （selected/hover=None）本就不绘光晕。默认 false = HDR/raw 观感逐值不变。
    pub fn set_halo_sdr_domain(&mut self, on: bool) {
        self.halo_sdr = on;
    }

    /// 标注锚定·**A′ 逐区域**（2026-10-28·推翻旧「整帧恒用单一 anchor」）：底图经
    /// `mix_pass` 已逐区域双域（SDR 屏区采 result_sdr 归一 0~1、
    /// 其余采 raw scRGB），标注 anchor 必须**同判定逐像素选值**，否则必与其中一域
    /// 错位（混合拓扑下 SDR 屏区标注过曝 / 纯 SDR 屏 + HDR 显示器全帧过曝）。
    /// `hdr`/`sdr` = 两域各自 anchor（由 `core::save::anno_anchor` 算）；
    /// `sdr_rects`/`result_offset` **必须与同帧 `mix_pass` 传入的同源值逐字节一致**
    /// （否则标注域边界与底图域边界错位）；故本方法只在 mix 成功后调用，mix 失败回退
    /// raw 拷贝时调用方须改走 `set_anno_anchor`（整帧 HDR 域）。
    pub fn set_anno_anchor_regions(
        &mut self,
        hdr: f32,
        sdr: f32,
        sdr_rects: &[[f32; 4]; SDR_RECT_MAX],
        result_offset: [f32; 4],
    ) {
        self.anno_anchor = AnnoAnchorState {
            hdr,
            sdr,
            regions: true,
            // 逐区域模式：SDR 区像素封顶由 Shader 随 InSdrRegion 判定自动启用，
            // cb.w 不参与（填 false）。
            cap: false,
            sdr_rects: *sdr_rects,
            result_offset,
        };
    }

    /// 当前累积结果纹理（Tex_Final：UI 覆盖 Pass 的 D2D1 直绘靶）。切片循环后
    /// 成品恒在 ping（每 pass 末尾交换语义）。
    pub fn ping_tex(&self) -> &ID3D11Texture2D {
        &self.ping.tex
    }

    /// Tex_Final 的 SRV（run_composite 绑 slot5 供全屏 PSMain 采样·Slice 4）。
    pub fn ping_srv(&self) -> &ID3D11ShaderResourceView {
        &self.ping.srv
    }

    /// D37-c：映射后 UI 光晕层纹理（在 compose 末步绘入 pong，清透明后若有
    /// selected/hover 则只绘光晕）——显示 PS 在域映射之后采样叠加（不参与封顶/增益）。
    pub fn halo_tex(&self) -> &ID3D11Texture2D {
        &self.pong.tex
    }

    /// D37-c：光晕层的 SRV（显示 PS 绑独立纹理槽；无光晕时恒为透明全 0）。
    pub fn halo_srv(&self) -> &ID3D11ShaderResourceView {
        &self.pong.srv
    }

    /// D37-c：清光晕层为全透明（每帧 compose 末步先清·无选中/悬停时残留清零）。
    pub unsafe fn clear_halo(&self) {
        self.ctx
            .OMSetRenderTargets(Some(&[Some(self.pong.rtv.clone())]), None);
        self.ctx
            .ClearRenderTargetView(&self.pong.rtv, &[0.0, 0.0, 0.0, 0.0]);
        self.ctx.OMSetRenderTargets(None, None);
    }

    /// 清 ping 为已知色（smoke 铺 base / 生产拷入成品图前的初值）。
    pub unsafe fn clear_ping(&self, rgba: [f32; 4]) {
        self.ctx
            .OMSetRenderTargets(Some(&[Some(self.ping.rtv.clone())]), None);
        self.ctx.ClearRenderTargetView(&self.ping.rtv, &rgba);
        self.ctx.OMSetRenderTargets(None, None); // 解绑让位后续 pass
    }

    /// 上传 cb（每 pass 前全量 UpdateSubresource·同 hdr_layer run_composite L2597 范式）。
    unsafe fn upload_cb(&self, cb: &ComposeCb) {
        let res: ID3D11Resource = self.cb.clone().cast().unwrap();
        self.ctx.UpdateSubresource(
            &res,
            0,
            None,
            cb as *const ComposeCb as *const _,
            std::mem::size_of::<ComposeCb>() as u32,
            0,
        );
    }

    /// 一个 Mix 域选择 pass（2026-10-28·A′ 口径·「SDR 屏上 HDR 预览变灰」根治）：
    /// 读 raw(t0) + 映射纹理(t4=result_sdr·CPU 映射·与导出同源) → SDR 屏区域取
    /// 映射像素、其余取 raw → 写 pong → 交换。Shader 零曲线数学（只做域选择，
    /// 严禁在 Shader 重算 tonemap——A′ 方案纪律）。
    /// 坐标映射（2026-10-28 修订·根治隐含 scale=1 缺陷）：`result_offset` =
    /// [x, y, sx, sy]——x,y = 成品图放置 rect 原点（并集本地坐标）；sx,sy = rect
    /// 尺寸 / 纹理尺寸。滚轮缩放/收缩动画期 rect≠纹理，成品图纹理像素 p 须经
    /// g = origin + p × scale 映射回并集坐标才能正确判屏（缺 scale 则缩放后域边界
    /// 错位 → HDR 屏区域误采 mapped 变灰）。`sdr_rects` = 并集本地 SDR 屏区域
    /// （未用槽零填充·恒不命中）。返回后成品（混合 base）落在 `self.ping`
    /// （与 over_pass 同 swap 语义）。
    pub unsafe fn mix_pass(
        &mut self,
        raw_srv: &ID3D11ShaderResourceView,
        mapped_srv: &ID3D11ShaderResourceView,
        sdr_rects: &[[f32; 4]; SDR_RECT_MAX],
        result_offset: [f32; 4],
    ) -> Result<()> {
        self.upload_cb(&ComposeCb {
            mode: [2.0, 0.0, 0.0, 0.0],
            mosaic_rect: [0.0; 4],
            block_texwh: [0.0; 4],
            anno_anchor: [0.0; 4], // Mix 分支不读 AnnoAnchor（纯域选择）
            sdr_rects: *sdr_rects,
            result_offset,
        });
        self.ctx
            .OMSetRenderTargets(Some(&[Some(self.pong.rtv.clone())]), None);
        self.ctx.OMSetBlendState(None, None, u32::MAX);
        self.ctx.RSSetState(Some(&self.rs));
        self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.w as f32,
            Height: self.h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]));
        self.ctx
            .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.ctx.IASetInputLayout(None);
        self.ctx.VSSetShader(Some(&self.vs), None);
        self.ctx.PSSetShader(Some(&self.ps), None);
        self.ctx
            .PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
        self.ctx
            .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        // t0=raw（Mix 分支 PingTex.Load 实读此）·t4=mapped（SDR 屏区域取此）；
        // t1/t2/t3 不读。读写异张（写 pong）无同绑冲突。
        self.ctx.PSSetShaderResources(
            0,
            Some(&[Some(raw_srv.clone()), None, None, None]),
        );
        self.ctx.PSSetShaderResources(4, Some(&[Some(mapped_srv.clone())]));
        self.ctx.Draw(3, 0);
        // 解绑 RTV + SRV（防下一 pass 残留：交换后旧 ping 变 RTV）
        self.ctx.OMSetRenderTargets(None, None);
        self.ctx.PSSetShaderResources(0, Some(&[None, None, None, None]));
        self.ctx.PSSetShaderResources(4, Some(&[None]));
        self.ctx.PSSetSamplers(0, Some(&[None]));
        std::mem::swap(&mut self.ping, &mut self.pong);
        Ok(())
    }

    /// 一个 Over pass：读 ping(SRV t0) + anno(SRV t1) → 写 pong(RTV) → 交换 ping↔pong。
    /// ping≠pong → 读写异张·无 RTV/SRV 同绑冲突（1affd04c 纪律）；pass 后显式解绑
    /// RTV + SRV 槽·防下一 pass（交换后旧 ping 变 RTV）残留 SRV 绑定触发静默置空。
    /// 返回后成品落在 `self.ping`（swap 语义·末尾 ping = 累积结果）。
    pub unsafe fn over_pass(&mut self, anno_srv: &ID3D11ShaderResourceView) -> Result<()> {
        // 恒绑 cb（Over 分支读 Mode.x·107ffb72：只上传未绑定 = 「管线健康 + 全黑」）；
        // 标注锚定全量取自 anno_anchor 状态（x=HDR 域 / y=SDR 域 / z=逐区域启用·
        // regions=false 时 rects/offset 已存为全零 = 区域判定恒不命中，行为等价旧单标量）
        let an = self.anno_anchor;
        self.upload_cb(&ComposeCb {
            mode: [0.0, 0.0, 0.0, 0.0],
            mosaic_rect: [0.0; 4],
            block_texwh: [0.0; 4],
            anno_anchor: [an.hdr, an.sdr, if an.regions { 1.0 } else { 0.0 }, if an.cap { 1.0 } else { 0.0 }],
            sdr_rects: an.sdr_rects,     // 与 mix_pass 同源（regions 关时全零）
            result_offset: an.result_offset, // 同上
        });
        self.ctx
            .OMSetRenderTargets(Some(&[Some(self.pong.rtv.clone())]), None);
        // PS 输出即终值（预乘 over 已在 shader 内完成）→ 关硬件混合直写 pong
        self.ctx.OMSetBlendState(None, None, u32::MAX);
        self.ctx.RSSetState(Some(&self.rs));
        self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.w as f32,
            Height: self.h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]));
        self.ctx
            .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.ctx.IASetInputLayout(None);
        self.ctx.VSSetShader(Some(&self.vs), None);
        self.ctx.PSSetShader(Some(&self.ps), None);
        self.ctx
            .PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
        self.ctx
            .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        // t0=ping（底）·t1=anno（叠）——Over 分支 Load 免采样（sampler 恒绑防遗漏）。
        // 标注锚定纯 cb 标量（AnnoAnchor.x）·不再绑 LUT/mask 纹理（问题二去碎片化）。
        self.ctx.PSSetShaderResources(
            0,
            Some(&[Some(self.ping.srv.clone()), Some(anno_srv.clone())]),
        );
        self.ctx.Draw(3, 0);
        // 解绑 RTV + SRV + sampler（交换后旧 ping 将成为 RTV·其 SRV 槽须空·否则运行时静默置空）
        self.ctx.OMSetRenderTargets(None, None);
        self.ctx.PSSetShaderResources(0, Some(&[None, None]));
        self.ctx.PSSetSamplers(0, Some(&[None]));
        // 交换：末尾 ping = 本次 over 结果
        std::mem::swap(&mut self.ping, &mut self.pong);
        Ok(())
    }

    /// 一个 Mosaic pass：rect 内像素 uv 量化采样 ping 块中心（糊其下方内容）→ 写
    /// pong → 交换。数学与 hdr_layer PSMain t6 量化逐字一致（`floor(rp/block)*block+
    /// block/2`·`SampleLevel` 免 mip·CLAMP 免越界·rect 判定 `>= xy && < zw`）。
    pub unsafe fn mosaic_pass(&mut self, rect: [f32; 4], block: f32) -> Result<()> {
        self.upload_cb(&ComposeCb {
            mode: [1.0, 0.0, 0.0, 0.0],
            mosaic_rect: rect,
            block_texwh: [block, self.w as f32, self.h as f32, 0.0],
            anno_anchor: [0.0; 4],    // Mosaic 分支不读 AnnoAnchor（只量化 ping）
            sdr_rects: [[0.0; 4]; SDR_RECT_MAX], // Mosaic 不读（Mix/逐区域专用）
            result_offset: [0.0; 4],  // Mosaic 分支不读（Mix 专用）
        });
        self.ctx
            .OMSetRenderTargets(Some(&[Some(self.pong.rtv.clone())]), None);
        self.ctx.OMSetBlendState(None, None, u32::MAX);
        self.ctx.RSSetState(Some(&self.rs));
        self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.w as f32,
            Height: self.h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]));
        self.ctx
            .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.ctx.IASetInputLayout(None);
        self.ctx.VSSetShader(Some(&self.vs), None);
        self.ctx.PSSetShader(Some(&self.ps), None);
        self.ctx
            .PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
        self.ctx
            .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        // t0=ping（量化采样源）·t1 不读（Mosaic 分支）
        self.ctx.PSSetShaderResources(
            0,
            Some(&[Some(self.ping.srv.clone()), None]),
        );
        self.ctx.Draw(3, 0);
        self.ctx.OMSetRenderTargets(None, None);
        self.ctx.PSSetShaderResources(0, Some(&[None, None]));
        self.ctx.PSSetSamplers(0, Some(&[None]));
        std::mem::swap(&mut self.ping, &mut self.pong);
        Ok(())
    }

    /// 读回指定缓冲 (x,y) 像素 FP16 → f32 线性 scRGB (r,g,b,a)（**仅测试**·
    /// 1×1 staging CopySubresourceRegion + Map·同 anno_d2d `read_pixel` 范式）。
    /// `pong=true` 读 pong·否则读 ping（over_pass 后成品在 ping）。
    #[cfg(test)]
    pub unsafe fn read_pixel(
        &self,
        pong: bool,
        x: u32,
        y: u32,
    ) -> Option<(f32, f32, f32, f32)> {
        let src = if pong { &self.pong.tex } else { &self.ping.tex };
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
        self.ctx.CopySubresourceRegion(
            &st,
            0,
            0,
            0,
            0,
            src,
            0,
            Some(&bx as *const D3D11_BOX),
        );
        let res: ID3D11Resource = st.cast().ok()?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(&res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .ok()?;
        let p = mapped.pData as *const u16;
        let bits = (p.read(), p.add(1).read(), p.add(2).read(), p.add(3).read());
        self.ctx.Unmap(&res, 0);
        let f = |b: u16| half::f16::from_bits(b).to_f32();
        Some((f(bits.0), f(bits.1), f(bits.2), f(bits.3)))
    }
}

/// D37-b/D37-c：把并集本地坐标的 SDR 屏区域换算为成品图**纹理像素**裁剪矩形，供 UI
/// 光晕逐区域判定（SDR 区用映射后本体色 / 其余旧墨色）。**判据与 `PS_COMPOSE_SRC`
/// 的 `InSdrRegion` 同源**：Over/Mix 以 `g = ResultOffset.xy + p * ResultOffset.zw`
/// （p 为整数纹理像素索引）判 `SdrRects[i]`；整数 p 满足 `r0 ≤ ox + p·sx < r1`
/// 的充要区间为 `[ceil((r0−ox)/sx), ceil((r1−ox)/sx))`，故本函数返回的矩形与
/// shader 判定的像素集逐像素一致（零填充槽 → 空矩形不命中）。缩放为 0 的异常
/// 时序：g 恒为 origin，命中任一区域即整帧 SDR，否则全 HDR（同 shader 语义）。
fn sdr_rects_in_texture_space(
    sdr_rects: &[[f32; 4]; SDR_RECT_MAX],
    result_offset: [f32; 4],
    w: u32,
    h: u32,
) -> [[f32; 4]; SDR_RECT_MAX] {
    let mut out = [[0.0f32; 4]; SDR_RECT_MAX];
    let [ox, oy, sx, sy] = result_offset;
    let (wf, hf) = (w as f32, h as f32);
    if sx.is_nan() || sx <= 0.0 || sy.is_nan() || sy <= 0.0 {
        let hit = sdr_rects
            .iter()
            .any(|r| ox >= r[0] && ox < r[2] && oy >= r[1] && oy < r[3]);
        if hit {
            out[0] = [0.0, 0.0, wf, hf];
        }
        return out;
    }
    for (i, r) in sdr_rects.iter().enumerate() {
        let x0 = ((r[0] - ox) / sx).ceil().clamp(0.0, wf);
        let y0 = ((r[1] - oy) / sy).ceil().clamp(0.0, hf);
        let x1 = ((r[2] - ox) / sx).ceil().clamp(0.0, wf);
        let y1 = ((r[3] - oy) / sy).ceil().clamp(0.0, hf);
        if x1 > x0 && y1 > y0 {
            out[i] = [x0, y0, x1, y1];
        }
    }
    out
}

// ============================== 切片循环 ==============================

/// D48：预热 compose 的进程级着色器字节码缓存（启动后台线程调用）。
pub(crate) fn warm_shader_cache() {
    unsafe {
        let _ = compile_shader_cached("nana_compose_vs", VS_SRC, s!("VSMain"), s!("vs_5_0"));
        let _ = compile_shader_cached(
            "nana_compose_ps",
            PS_COMPOSE_SRC,
            s!("PSMain"),
            s!("ps_5_0"),
        );
    }
}

/// 2.2(e) 统一管线：内容层切片循环（严格 Z-order）+ UI 覆盖 Pass 末步置顶（决策
/// #12·Slice 3）。内容层：连续非马赛克段 D2D1 画入 anno 靶后一次 Over 叠加；马赛克
/// 节点单独 Mosaic pass（对当前累积底 uv 量化·糊其下方标记）；后绘段自然覆盖先绘段。
/// UI 覆盖：selected/hover 有值 → D2D1 直绘 `cp.ping`（Tex_Final）光晕 + 虚线框·
/// 永久置顶不被糊；None/None（导出）整段跳过。切片后成品在 `cp.ping`（每 pass 末尾
/// 交换语义）。base 由调用方先拷入/铺入 ping（生产 GPU CopyResource·smoke clear_ping）。
/// mosaic 的 rect/block 公式同 hdr_layer Cmd::Anno 收集（L1471-1472）：rect=[x,y,
/// x+w,y+h]、block=stroke_width.floor().max(4.0)。`disp_scale` = 前端 dispScale
/// （画布显示比例·UI 覆盖线宽反补偿·生产前端下发·smoke 传 1.0）。`caret` = 2.3
/// 文字输入光标（UI 覆盖层闪烁竖线·Some 即需 UI 覆盖 Pass 即使无 selected/hover）。
/// `eraser` = 2.5 橡皮擦指示器（UI 覆盖层空心圆环·同 caret 触发语义）。
#[allow(clippy::too_many_arguments)] // 统一管线单入口参数族（与 hdr_layer recompose 1:1 透传）
pub unsafe fn compose(
    cp: &mut ComposePipeline,
    anno: &AnnoTarget,
    els: &[AnnoEl],
    selected: Option<i64>,
    hover: Option<i64>,
    disp_scale: f32,
    caret: Option<CaretRect>,
    eraser: Option<EraserRing>,
) -> Result<()> {
    let mut i = 0;
    while i < els.len() {
        if els[i].kind == "mosaic" {
            let e = &els[i];
            let block = e.stroke_width.floor().max(4.0);
            cp.mosaic_pass([e.x, e.y, e.x + e.w, e.y + e.h], block)?;
            i += 1;
        } else {
            // 连续非马赛克段（图形 + 2.3 文字 DirectWrite·eraser 由 render_els 静默跳过）
            let mut j = i;
            while j < els.len() && els[j].kind != "mosaic" {
                j += 1;
            }
            anno.render_els(&els[i..j], None, None)?;
            cp.over_pass(anno.srv())?;
            i = j;
        }
    }
    // D37-c：图形 selected/hover 光晕移出内容映射链——绘入独立 UI 纹理（cp.pong，
    // 先清全透明），由显示 PS 在内容域映射（SDR 封顶 / 显示增益）之后叠加。墨色
    // 由映射后的本体颜色决定（Mapped / 逐区域按像素选），HDR/raw 区保持旧墨色。
    // 无选中/悬停也必须清透明，防上一帧光晕残留。
    cp.clear_halo();
    if selected.is_some() || hover.is_some() {
        let an = cp.anno_anchor;
        let halo = if an.regions {
            HaloDomain::Regions {
                sdr_rects: sdr_rects_in_texture_space(&an.sdr_rects, an.result_offset, cp.w, cp.h),
            }
        } else if cp.halo_sdr {
            HaloDomain::Mapped
        } else {
            HaloDomain::Legacy
        };
        anno.begin_ui_overlay(cp.halo_tex())?;
        let r = anno.render_halo_overlay(els, selected, hover, halo);
        let e = anno.end_ui_overlay();
        r?;
        e?;
    }
    // UI 覆盖 Pass（决策 #12·末步·永久置顶·不参与内容 Z-order）：虚线框/光标/
    // 橡皮擦仍 D2D1 直绘 Tex_Final（cp.ping）；None/None/None/None（导出）跳过。
    if selected.is_some() || hover.is_some() || caret.is_some() || eraser.is_some() {
        anno.begin_ui_overlay(cp.ping_tex())?;
        let r = anno.render_ui_overlay(els, selected, disp_scale, caret, eraser);
        let e = anno.end_ui_overlay();
        r?;
        e?;
    }
    Ok(())
}

// ============================== 测试 ==============================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anno_d2d::{css_color_to_scrgb, AnnoTarget};
    use crate::gpu_util::compile_shader;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;

    /// PS_Compose 语法护栏（纯 CPU·D3DCompile headless·进常规套件·同 hdr_layer
    /// `hlsl_shaders_compile`）。cargo build 查不着 HLSL 语法（运行时才编译）→ 本测试
    /// 捕获 Over/Mosaic PS 语法回归。
    #[test]
    fn compose_hlsl_compiles() {
        unsafe {
            compile_shader(PS_COMPOSE_SRC, s!("PSMain"), s!("ps_5_0"))
                .expect("PS_COMPOSE_SRC 编译失败");
        }
    }

    /// D37-b 纯 CPU 护栏：`sdr_rects_in_texture_space` 的整数像素裁剪矩形与
    /// `PS_COMPOSE_SRC::InSdrRegion` 逐像素同判（含缩放/小数偏移/零填充槽/零缩放）。
    #[test]
    fn sdr_rects_in_texture_space_matches_shader() {
        fn shader_in_sdr(
            p: (i32, i32),
            rects: &[[f32; 4]; SDR_RECT_MAX],
            off: [f32; 4],
        ) -> bool {
            let gx = off[0] + p.0 as f32 * off[2];
            let gy = off[1] + p.1 as f32 * off[3];
            rects
                .iter()
                .any(|r| gx >= r[0] && gx < r[2] && gy >= r[1] && gy < r[3])
        }
        fn check(
            rects: &[[f32; 4]; SDR_RECT_MAX],
            off: [f32; 4],
            w: u32,
            h: u32,
        ) {
            let tex = sdr_rects_in_texture_space(rects, off, w, h);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let via_clip = tex
                        .iter()
                        .any(|r| (x as f32) >= r[0] && (x as f32) < r[2]
                            && (y as f32) >= r[1] && (y as f32) < r[3]);
                    assert_eq!(
                        via_clip,
                        shader_in_sdr((x, y), rects, off),
                        "像素({x},{y}) 裁剪判定与 InSdrRegion 不一致：off={off:?} rects={rects:?}"
                    );
                }
            }
        }
        // 恒等映射 + 两个区域 + 零填充槽
        let mut rects = [[0.0f32; 4]; SDR_RECT_MAX];
        rects[0] = [20.0, 10.0, 60.0, 40.0];
        rects[1] = [70.0, 0.0, 90.0, 30.0];
        check(&rects, [0.0, 0.0, 1.0, 1.0], 100, 50);
        // 缩放 + 小数偏移（ceil 对齐整数像素判定）
        let mut frac = [[0.0f32; 4]; SDR_RECT_MAX];
        frac[0] = [0.5, 0.5, 33.3, 27.7];
        frac[2] = [40.0, -5.0, 55.0, 12.0];
        check(&frac, [-3.2, 4.1, 1.7, 0.9], 40, 40);
        // 负偏移/部分越界裁剪到纹理
        check(&rects, [30.0, -20.0, 2.0, 2.0], 48, 32);
        // 缩放 0（异常时序）：g 恒为 origin → 命中则整帧、否则空
        let mut at_origin = [[0.0f32; 4]; SDR_RECT_MAX];
        at_origin[0] = [-1.0, -1.0, 1.0, 1.0];
        check(&at_origin, [0.0, 0.0, 0.0, 0.0], 8, 8);
        check(&rects, [0.0, 0.0, 0.0, 0.0], 8, 8);
    }

    /// compose **Over pass** GPU smoke（**需 GPU·手动跑**：
    /// `cargo test -- --ignored compose_over_pass_smoke`）。验证 Slice 1 ping-pong 基建：
    /// ping 铺已知红（base）→ over_pass(anno=绿矩形 16..48) → 结果（swap 后在 ping）
    /// 矩形外须红（底保留）·矩形内须绿（anno 预乘 over 覆盖）→ PS_Compose Over 数学 +
    /// FP16 RT|SRV ping-pong（写 pong 读 ping + 交换）正确。#[ignore] 防无 GPU 环境红套件。
    #[test]
    #[ignore]
    fn compose_over_pass_smoke() {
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

            // compose 管线 64×64 + anno 靶（绿矩形 16..48·线性 scRGB #8FA36B）
            let mut cp =
                ComposePipeline::new(&device, &d3dctx, 64, 64).expect("ComposePipeline::new 失败");
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");
            at.begin();
            at.clear_transparent();
            let g = at.rect_geom(16.0, 16.0, 48.0, 48.0).expect("rect_geom");
            let green = D2D1_COLOR_F {
                r: 0.275,
                g: 0.366,
                b: 0.147,
                a: 1.0,
            };
            at.fill(&g, green).expect("fill");
            at.end().expect("EndDraw");

            // ping 铺已知红（base）→ Over pass（anno over ping）→ swap 后成品在 ping
            cp.clear_ping([0.9, 0.15, 0.15, 1.0]);
            cp.over_pass(at.srv()).expect("over_pass 失败");

            // 矩形外 (4,4)：anno.a=0 → out=ping=红（底保留·Over 未误清）
            let bg = cp.read_pixel(false, 4, 4).expect("read_pixel(4,4)");
            assert!(
                (bg.0 - 0.9).abs() < 0.05 && bg.1 < 0.35 && bg.2 < 0.35,
                "Over 矩形外 R/G/B=({},{},{}) 期望≈红 (0.9,0.15,0.15)——底未保留？",
                bg.0,
                bg.1,
                bg.2
            );
            // 矩形内 (32,32)：anno.a=1 预乘绿 → out=绿（覆盖底·Over 数学正确）
            let fg = cp.read_pixel(false, 32, 32).expect("read_pixel(32,32)");
            assert!(
                (fg.0 - 0.275).abs() < 0.03
                    && (fg.1 - 0.366).abs() < 0.03
                    && (fg.2 - 0.147).abs() < 0.03,
                "Over 矩形内 R/G/B=({},{},{}) 期望≈线性绿 (0.275,0.366,0.147)——anno over 未覆盖？",
                fg.0,
                fg.1,
                fg.2
            );
        }
    }

    /// compose **标注逐区域 anchor（A′ Mix 配套）** GPU smoke（**需 GPU·手动跑**：
    /// `cargo test -- --ignored compose_anno_anchor_regions_smoke`）。验 2026-10-28
    /// 推翻「整帧单一 anchor」后的 Over 分支区域选值：anno 靶全图铺不透明中性灰
    /// (0.2,0.2,0.2,a=1)（a=1 → out 与 base 无关·读数即 anno×anchor），ping 铺黑底，
    /// `set_anno_anchor_regions(hdr=2.0, sdr=1.0, rects=[左半 0..32], offset=恒等)`：
    /// ① 区内 (8,32) 须 0.2×1.0（SDR 域值）；② 区外 (48,32) 须 0.4=0.2×2.0（HDR 域值）
    /// ——同一次 Over 内两域各取其值（旧整帧单标量不可能同时满足）；③ 改走
    /// `set_anno_anchor(2.0, false)`（regions 关）后两点须齐回 0.4（零回归护栏）。
    #[test]
    #[ignore]
    fn compose_anno_anchor_regions_smoke() {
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

            let mut cp =
                ComposePipeline::new(&device, &d3dctx, 64, 64).expect("ComposePipeline::new 失败");
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");
            // anno 全图不透明中性灰：out = anno.rgb × anchor（ping 项乘 (1−a)=0 归零）
            at.begin();
            at.clear_transparent();
            let full = at.rect_geom(0.0, 0.0, 64.0, 64.0).expect("rect_geom");
            let gray = D2D1_COLOR_F {
                r: 0.2,
                g: 0.2,
                b: 0.2,
                a: 1.0,
            };
            at.fill(&full, gray).expect("fill");
            at.end().expect("EndDraw");

            // 逐区域：左半（并集本地 x∈[0,32)）= SDR 域 → anchor.y；其余 = HDR 域 →
            // anchor.x。offset 恒等（smoke 无缩放/位移·纹理像素即并集坐标）。
            cp.set_anno_anchor_regions(
                2.0,
                1.0,
                &[[0.0, 0.0, 32.0, 64.0], [0.0; 4], [0.0; 4], [0.0; 4]],
                [0.0, 0.0, 1.0, 1.0],
            );
            cp.clear_ping([0.0, 0.0, 0.0, 1.0]);
            cp.over_pass(at.srv()).expect("逐区域 over_pass 失败");

            let in_sdr = cp.read_pixel(false, 8, 32).expect("read_pixel(8,32)");
            assert!(
                (in_sdr.0 - 0.2).abs() < 0.01,
                "SDR 区内 R={} 期望 0.2×1.0=0.2——逐区域选值未生效？",
                in_sdr.0
            );
            let in_hdr = cp.read_pixel(false, 48, 32).expect("read_pixel(48,32)");
            assert!(
                (in_hdr.0 - 0.4).abs() < 0.01,
                "SDR 区外 R={} 期望 0.2×2.0=0.4——HDR 域值未落地？",
                in_hdr.0
            );

            // regions 关（整帧单域）：两点须齐回 ×2.0（旧单标量行为零回归）。
            cp.set_anno_anchor(2.0, false);
            cp.clear_ping([0.0, 0.0, 0.0, 1.0]);
            cp.over_pass(at.srv()).expect("单域 over_pass 失败");
            for (x, tag) in [(8usize, "原 SDR 区"), (48, "原 HDR 区")] {
                let p = cp.read_pixel(false, x as u32, 32).expect("read_pixel");
                assert!(
                    (p.0 - 0.4).abs() < 0.01,
                    "{tag} R={} 期望 0.4（regions 关应全帧恒用 x）？",
                    p.0
                );
            }
        }
    }

    /// compose **Mosaic 切片循环 Z-order** GPU smoke（**需 GPU·手动跑**：
    /// `cargo test -- --ignored compose_mosaic_zorder_smoke`）。验 Slice 2：
    /// ① `compose` 切片循环（非 mosaic 段 → anno Over·mosaic 节点 → Mosaic pass 按
    /// 序执行）；② Mosaic uv 量化（rect 内采样块中心·糊其下方标记）；③ 严格 Z-order
    /// （马赛克后的标记盖上不被糊）。els 序列：蓝矩形左半 → 绿矩形 → mosaic 全图
    /// block=32 → 黄矩形（右下角·避开绿矩形断言区）。断言：mosaic 后 (24,24)=蓝块中心
    /// （下方绿被糊）、(40,40)=红块中心（右半底）；末段 over 后 (56,56)=黄（上方标记
    /// 后绘盖上·不被糊）。
    #[test]
    #[ignore]
    fn compose_mosaic_zorder_smoke() {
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

            let mut cp = ComposePipeline::new(&device, &d3dctx, 64, 64)
                .expect("ComposePipeline::new 失败");
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // els：蓝矩形(左半·strokeWidth≥短边=fill) → 绿矩形 → mosaic(全图 block=32
            // 走 stroke_width 字段·同 hdr_layer L1471) → 黄矩形(右下角·避开绿断言区)。
            let el =
                |json: &str| serde_json::from_str::<AnnoEl>(json).expect("AnnoEl 反序列化");
            let els = vec![
                el(r##"{"id":1,"kind":"rectangle","x":0,"y":0,"w":32,"h":64,"color":"#0000ff","strokeWidth":64,"opacity":1}"##),
                el(r##"{"id":2,"kind":"rectangle","x":24,"y":24,"w":16,"h":16,"color":"#8FA36B","strokeWidth":16,"opacity":1}"##),
                el(r##"{"id":3,"kind":"mosaic","x":0,"y":0,"w":64,"h":64,"strokeWidth":32}"##),
                el(r##"{"id":4,"kind":"rectangle","x":48,"y":48,"w":16,"h":16,"color":"#e6bf26","strokeWidth":16,"opacity":1}"##),
            ];

            // 红底 → compose 切片循环（Over(蓝+绿) → Mosaic → Over(黄)）→ 成品在 cp.ping
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None).expect("compose 切片循环失败");

            // ① (8,8)：块 0 中心 (16,16) = 蓝矩形 fill 区 → 蓝（左半底 + 量化正确）
            let p = cp.read_pixel(false, 8, 8).expect("read_pixel(8,8)");
            assert!(
                p.0 < 0.05 && p.1 < 0.05 && (p.2 - 1.0).abs() < 0.05,
                "(8,8) R/G/B=({},{},{}) 期望≈蓝——块 0 中心应为蓝矩形区",
                p.0, p.1, p.2
            );
            // ② (24,24)：mosaic 糊其下方绿标记 → 块 0 中心 (16,16)=蓝（Z-order 核心）
            let p = cp.read_pixel(false, 24, 24).expect("read_pixel(24,24)");
            assert!(
                p.0 < 0.05 && p.1 < 0.05 && (p.2 - 1.0).abs() < 0.05,
                "(24,24) R/G/B=({},{},{}) 期望≈蓝——下方绿标记应被马赛克糊成块中心色",
                p.0, p.1, p.2
            );
            // ③ (40,40)：块 1 中心 (48,48) = 红（右半底）→ 红（下方绿被糊）
            let p = cp.read_pixel(false, 40, 40).expect("read_pixel(40,40)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(40,40) R/G/B=({},{},{}) 期望≈红——块 1 中心应为右半红底",
                p.0, p.1, p.2
            );
            // ④ (56,56)：马赛克之后的黄标记盖上（否则 = 块 1 中心红·Z-order 核心）
            let yellow = css_color_to_scrgb("#e6bf26");
            let p = cp.read_pixel(false, 56, 56).expect("read_pixel(56,56)");
            assert!(
                (p.0 - yellow.r).abs() < 0.03
                    && (p.1 - yellow.g).abs() < 0.03
                    && (p.2 - yellow.b).abs() < 0.03,
                "(56,56) R/G/B=({},{},{}) 期望≈黄——马赛克之后的标记应后绘盖上",
                p.0, p.1, p.2
            );
        }
    }

    /// **残影根治护栏**（2026-10-19 实机缺陷）：compose 全量重绘语义——base 每帧
    /// 重拷（生产 CopyResource·smoke clear_ping 重置 ping）后重画 els，旧帧位置
    /// 元素必须消失。旧 compose_dirty 门控让 ping 保留上一帧合成结果（含旧位置
    /// 元素），新元素 Over 叠上 = 残影。帧 1：红底+绿矩形 A(16..48) → 帧 2 不重拷
    /// +蓝矩形 B(24..40)（A 区仍绿 = 复现旧缺陷行为·文档锚）→ 帧 3 重拷+B
    /// （A 区回红 = 修复语义·B 就位）。
    #[test]
    #[ignore]
    fn compose_base_reset_smoke() {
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

            let mut cp = ComposePipeline::new(&device, &d3dctx, 64, 64)
                .expect("ComposePipeline::new 失败");
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // 绿矩形 A（strokeWidth=短边 → fill 填满 16..48）；蓝矩形 B（fill 24..40）
            let el =
                |json: &str| serde_json::from_str::<AnnoEl>(json).expect("AnnoEl 反序列化");
            let a = el(r##"{"id":1,"kind":"rectangle","x":16,"y":16,"w":32,"h":32,"color":"#8FA36B","strokeWidth":32,"opacity":1}"##);
            let b = el(r##"{"id":2,"kind":"rectangle","x":24,"y":24,"w":16,"h":16,"color":"#0000ff","strokeWidth":16,"opacity":1}"##);

            // 帧 1：base 红底 + 绿矩形 A（新元素就位）
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            compose(&mut cp, &at, std::slice::from_ref(&a), None, None, 1.0, None, None).expect("帧 1 compose 失败");
            let p = cp.read_pixel(false, 20, 20).expect("read_pixel(20,20)");
            assert!(
                (p.1 - 0.366).abs() < 0.05,
                "帧 1 (20,20) R/G/B=({},{},{}) 期望≈绿——A 未就位",
                p.0, p.1, p.2
            );

            // 帧 2：不重拷 base（旧缺陷行为）→ B Over 叠在 A 上 → (20,20) 仍绿
            compose(&mut cp, &at, std::slice::from_ref(&b), None, None, 1.0, None, None).expect("帧 2 compose 失败");
            let p = cp.read_pixel(false, 20, 20).expect("read_pixel(20,20)");
            assert!(
                (p.1 - 0.366).abs() < 0.05,
                "帧 2 (20,20) R/G/B=({},{},{}) 期望仍≈绿——旧元素残留行为复现",
                p.0, p.1, p.2
            );

            // 帧 3：重拷 base 红底（修复后每帧约定）→ B 就位、(20,20) 回红
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            compose(&mut cp, &at, &[b], None, None, 1.0, None, None).expect("帧 3 compose 失败");
            let p = cp.read_pixel(false, 20, 20).expect("read_pixel(20,20)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05,
                "帧 3 (20,20) R/G/B=({},{},{}) 期望回红底——重拷 base 后旧元素必须消失",
                p.0, p.1, p.2
            );
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel(32,32)");
            assert!(
                p.0 < 0.05 && p.1 < 0.05 && (p.2 - 1.0).abs() < 0.05,
                "帧 3 (32,32) R/G/B=({},{},{}) 期望≈蓝——B 未就位",
                p.0, p.1, p.2
            );
        }
    }

    /// compose **UI 覆盖 Pass 置顶** GPU smoke（**需 GPU·手动跑**：
    /// `cargo test -- --ignored compose_ui_overlay_top_smoke`）。验 Slice 3（决策 #12）：
    /// ① 图形 selected 光晕（α0.45·实线）直绘 Tex_Final 置顶——mosaic 糊其下方内容
    /// 后光晕仍在（预乘 over 红底 = (0.55,0,0.45)）；② text/mosaic selected 虚线框
    /// 置顶（虚线 on 段草绿 / off 段暗色包边压暗红·框内不填充）；③ selected/hover=None
    /// （导出路径）UI 覆盖 Pass 整段跳过（无光晕残留）；④ 2.3 caret 竖线置顶（无
    /// selected/hover 时跳过条件含 caret）；⑤ 2.4 亮度（brightness=2 红矩形 scRGB
    /// (2,0,0)·黑底隔离）；⑥ 2.5 橡皮擦指示器（白环 + 暗影描边·无 selected/hover/
    /// caret 时跳过条件含 eraser·空 els 隔离）。els：蓝描边矩形 (8,8,16,16)
    /// → mosaic (16,16,32,32) block=32（内容层 (26,16) 被糊成块中心 (16,16)=红底）。
    #[test]
    #[ignore]
    fn compose_ui_overlay_top_smoke() {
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

            let mut cp = ComposePipeline::new(&device, &d3dctx, 64, 64)
                .expect("ComposePipeline::new 失败");
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");

            // els：蓝描边矩形（sw=4 < 短边 → 描边非填充·光晕 lw=sw+7=11 沿轮廓外扩）
            // + mosaic (16,16,32,32) block=32（糊其下全部内容成块中心红底）。
            let el =
                |json: &str| serde_json::from_str::<AnnoEl>(json).expect("AnnoEl 反序列化");
            let els = vec![
                el(r##"{"id":1,"kind":"rectangle","x":8,"y":8,"w":16,"h":16,"color":"#0000ff","strokeWidth":4,"opacity":1}"##),
                el(r##"{"id":2,"kind":"mosaic","x":16,"y":16,"w":32,"h":32,"strokeWidth":32}"##),
            ];

            // ① 图形 selected：光晕置于独立 UI 层（mosaic 糊底之上·不被糊；D37-c 起
            // 光晕不进 Tex_Final，由显示 PS 在映射后叠加）。
            // (26,16) 内容层 = 块 0 中心 (16,16) = 红底；UI 光晕 = 蓝 α0.45 实线描边
            // 沿矩形轮廓（lw=11 中心 x=24）→ pong 墨色 (0,0,0.45,0.45)·显示合成
            // over 红底 = (0.55, 0, 0.45)。
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            compose(&mut cp, &at, &els, Some(1), None, 1.0, None, None).expect("compose UI 覆盖失败");
            let ping_p = cp.read_pixel(false, 26, 16).expect("read_pixel(26,16)");
            let halo_p = cp.read_pixel(true, 26, 16).expect("read_halo(26,16)");
            assert!(
                ping_p.0 > 0.95 && halo_p.2 > 0.4 && halo_p.3 > 0.4,
                "(26,16) 内容层应仍红底、光晕层应蓝α0.45（不再画进 Tex_Final）：ping={ping_p:?} halo={halo_p:?}"
            );
            let p = d37c_display(ping_p, halo_p, true, 1.0);
            assert!(
                (p.0 - 0.55).abs() < 0.06 && p.1 < 0.05 && (p.2 - 0.45).abs() < 0.06,
                "(26,16) R/G/B=({},{},{}) 期望≈(0.55,0,0.45)——光晕层显示合成 over 红底·被糊或未画？",
                p.0, p.1, p.2
            );
            // 光晕只沿轮廓外扩（lw=11 → 外扩 5.5px）：远处 (0,0) 仍红（距矩形角
            // (8,8) ≈11.3px > 光晕带外缘·UI 未涂全屏）
            let p = cp.read_pixel(false, 0, 0).expect("read_pixel(0,0)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(0,0) R/G/B=({},{},{}) 期望≈红——UI 覆盖仅轮廓光晕·未涂全屏",
                p.0, p.1, p.2
            );

            // ② mosaic selected：虚线框置顶（外扩 pad=2 → 框线中心 x=14）。虚线 on/off
            // 相位随 D2D1 矩形描边起点方向不定 → 绿（on）或暗色包边压暗红（off）皆可。
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            compose(&mut cp, &at, &els, Some(2), None, 1.0, None, None).expect("compose UI 覆盖失败");
            let p = cp.read_pixel(false, 14, 32).expect("read_pixel(14,32)");
            let green_hit = p.0 < 0.4 && p.1 > 0.3;
            let dark_hit = (p.0 - 0.75).abs() < 0.06 && p.1 < 0.1;
            assert!(
                green_hit || dark_hit,
                "(14,32) R/G/B=({},{},{}) 期望草绿虚线 or 暗色包边压暗红——虚线框未置顶？",
                p.0, p.1, p.2
            );
            // 框只描边不填充：mosaic 内部中心 (32,32) 仍为糊后块中心红
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel(32,32)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(32,32) R/G/B=({},{},{}) 期望≈红——虚线框误填充内部？",
                p.0, p.1, p.2
            );

            // ③ 导出路径（selected/hover=None）：UI 覆盖 Pass 整段跳过（无光晕残留）。
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None).expect("compose 导出路径失败");
            let p = cp.read_pixel(false, 26, 16).expect("read_pixel(26,16)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(26,16) R/G/B=({},{},{}) 期望≈红——导出应跳过 UI 覆盖 Pass",
                p.0, p.1, p.2
            );

            // ④ 2.3 光标（caret Some 且无 selected/hover）：UI 覆盖 Pass 仍跑（跳过条件
            // 含 caret）→ 竖线 #8FA36B 预乘实心；caret 落 mosaic 区内（内容层已糊成块红）
            // → 光标置顶覆盖其上。注意 css_color_to_scrgb 做 sRGB→linear：8FA36B
            // (143,163,107) 线性 ≈(0.275,0.366,0.147)——不是 sRGB 数值 (0.561,0.639,0.420)。
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            let caret = CaretRect {
                x: 20.0,
                y: 20.0,
                w: 2.0,
                h: 10.0,
                color: "#8FA36B".to_string(),
                alpha: 1.0,
                brightness: 1.0,
            };
            compose(&mut cp, &at, &els, None, None, 1.0, Some(caret), None).expect("caret compose 失败");
            let p = cp.read_pixel(false, 21, 25).expect("read_pixel(21,25)");
            assert!(
                (p.0 - 0.275).abs() < 0.06 && (p.1 - 0.366).abs() < 0.06 && (p.2 - 0.147).abs() < 0.06,
                "(21,25) R/G/B=({},{},{}) 期望≈线性#8FA36B(0.275,0.366,0.147)——光标未画（无 selected/hover 时跳过条件漏 caret）？",
                p.0, p.1, p.2
            );
            // 光标外不涂（相邻像素仍为 mosaic 糊后块红）
            let p = cp.read_pixel(false, 18, 25).expect("read_pixel(18,25)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(18,25) R/G/B=({},{},{}) 期望≈红——光标误涂全屏？",
                p.0, p.1, p.2
            );

            // ⑤ 2.4 亮度：brightness=2.0 红填充矩形（sw=16=短边 → 纯填充）→
            // scRGB rgb×2 = (2,0,0)·FP16 靶允许 >1.0 = HDR 亮度。颜色 #ff0000
            // 线性 = (1,0,0)；黑底区分亮度乘法（非底色污染）；无 selected/hover =
            // 导出路径（仅内容层·UI 覆盖跳过）→ 亮度消费在 render_el 本体。
            // cap=false（HDR/raw 域口径）：本段验的是 >1 全值保留，归一 SDR 域
            // 等比封顶由 compose_anno_anchor_smoke 专测，此处须显式关（默认 true）。
            cp.set_anno_anchor(1.0, false);
            cp.clear_ping([0.0, 0.0, 0.0, 1.0]);
            let els_b = vec![el(
                r##"{"id":9,"kind":"rectangle","x":8,"y":8,"w":16,"h":16,"color":"#ff0000","strokeWidth":16,"opacity":1,"brightness":2}"##,
            )];
            compose(&mut cp, &at, &els_b, None, None, 1.0, None, None).expect("compose 亮度失败");
            let p = cp.read_pixel(false, 16, 16).expect("read_pixel(16,16)");
            assert!(
                (p.0 - 2.0).abs() < 0.12 && p.1 < 0.05 && p.2 < 0.05,
                "(16,16) R/G/B=({},{},{}) 期望≈(2,0,0)——brightness=2 未乘画刷（2.4 亮度消费）？",
                p.0, p.1, p.2
            );
            // 亮度不泄漏到元素外（相邻像素仍黑底）
            let p = cp.read_pixel(false, 4, 16).expect("read_pixel(4,16)");
            assert!(
                p.0 < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(4,16) R/G/B=({},{},{}) 期望≈黑——亮度乘法误涂元素外？",
                p.0, p.1, p.2
            );

            // ⑥ 2.5 橡皮擦指示器（eraser Some 且 selected/hover/caret 全 None）：
            // UI 覆盖 Pass 仍跑（跳过条件含 eraser）→ 空心圆环描边三层：白环宽 2
            // α0.95（中心线半径 12）+ 暗影两层（dark1 宽 8 α0.30、dark2 宽 4.5
            // α0.45·近似 Canvas shadowBlur 4）。空 els 隔离指示器本体。坐标 = 像素
            // 中心（D2D1 口径同本 smoke 其他段）：(44,32) 距环心 (32,32) 恰 12 =
            // 白环中心线 → 白 α0.95 预乘 over 暗影压暗红 (0.385,0,0) ≈
            // (0.92,0.90,0.90)；环心 (32,32) 仍红（仅描边不填充）；(41,32) 距心 9
            // ∈ dark1 带 (8..16) 且 < dark2 内缘 9.75 → 仅 dark1 α0.30 over 红 =
            // (0.7,0,0)；(26,32) 距心 6 在所有带外 → 纯红。
            cp.clear_ping([1.0, 0.0, 0.0, 1.0]);
            let eraser = EraserRing { x: 32.0, y: 32.0, radius: 12.0 };
            compose(&mut cp, &at, &[], None, None, 1.0, None, Some(eraser))
                .expect("eraser compose 失败");
            let p = cp.read_pixel(false, 44, 32).expect("read_pixel(44,32)");
            assert!(
                p.0 > 0.85 && p.1 > 0.85 && p.2 > 0.85,
                "(44,32) R/G/B=({},{},{}) 期望≈白环 (0.92,0.90,0.90)——橡皮擦指示器未画（跳过条件漏 eraser）？",
                p.0, p.1, p.2
            );
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel(32,32)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(32,32) R/G/B=({},{},{}) 期望≈红——指示器误填充环内？",
                p.0, p.1, p.2
            );
            let p = cp.read_pixel(false, 41, 32).expect("read_pixel(41,32)");
            assert!(
                (p.0 - 0.7).abs() < 0.08 && p.1 < 0.05 && p.2 < 0.05,
                "(41,32) R/G/B=({},{},{}) 期望≈(0.7,0,0)——暗影层未画或带宽错？",
                p.0, p.1, p.2
            );
            let p = cp.read_pixel(false, 26, 32).expect("read_pixel(26,32)");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && p.1 < 0.05 && p.2 < 0.05,
                "(26,32) R/G/B=({},{},{}) 期望≈红——指示器误涂环内远处？",
                p.0, p.1, p.2
            );
        }
    }

    /// compose **标注锚定** GPU smoke（**需 GPU·手动跑**：
    /// `cargo test -- --ignored compose_anno_anchor_smoke`）。验标注锚定不变量与
    /// 越界分域处理（2026-10-28 等比封顶口径）：
    /// 亮度 2 红矩形（scRGB (2,0,0) 预乘 a=1）：① anchor=1.0+cap（归一 SDR 域）
    /// → (1,0,0) 封顶到白（单通道红等比封顶即截到 1）；② anchor=2.0+不钳（HDR/raw
    /// 域）→ (4,0,0) 达绝对亮度；③ anchor=0.5+cap → (1,0,0)。
    /// 亮度 4 橙 #FFA500（线性 (4,1.505,0)）：④ SDR cap → **等比保色相**封顶
    /// (1,0.376,0)——旧逐通道钳会成 (1,1,0) 黄（变绿回归拦截）；⑤ HDR 不钳
    /// anchor=2.0 → (8,3.01,0)，G/R 比例恒 0.376。
    #[test]
    #[ignore]
    fn compose_anno_anchor_smoke() {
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

            let mut cp = ComposePipeline::new(&device, &d3dctx, 64, 64)
                .expect("ComposePipeline::new 失败");
            let at = AnnoTarget::new(&device, &d3dctx, 64, 64)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");
            let el =
                |json: &str| serde_json::from_str::<AnnoEl>(json).expect("AnnoEl 反序列化");
            // 亮度 2 红填充矩形（sw=32=短边 → fill 16..48）
            let els = vec![el(
                r##"{"id":1,"kind":"rectangle","x":16,"y":16,"w":32,"h":32,"color":"#ff0000","strokeWidth":32,"opacity":1,"brightness":2}"##,
            )];

            // ① anchor=1.0 + cap（归一 SDR 域）：亮度 2 红越界→等比封顶到 (1,0,0)
            cp.set_anno_anchor(1.0, true);
            cp.clear_ping([0.9, 0.15, 0.15, 1.0]);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("anchor=1 compose 失败");
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel(32,32)");
            assert!(
                (p.0 - 1.0).abs() < 0.08 && p.1 < 0.05 && p.2 < 0.05,
                "anchor=1+cap (32,32) R/G/B=({},{},{}) 期望≈(1,0,0)——归一 SDR 域越界未等比封顶？",
                p.0, p.1, p.2
            );

            // ② anchor=2.0（HDR/raw 域·white_scale 类·不钳）：(4,0,0) 达绝对亮度
            cp.set_anno_anchor(2.0, false);
            cp.clear_ping([0.9, 0.15, 0.15, 1.0]);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("anchor=2 compose 失败");
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel(32,32)");
            assert!(
                (p.0 - 4.0).abs() < 0.2 && p.1 < 0.05 && p.2 < 0.05,
                "anchor=2 (32,32) R/G/B=({},{},{}) 期望≈(4,0,0)——HDR 域锚定未生效/误钳？",
                p.0, p.1, p.2
            );

            // ③ anchor=0.5 + cap：(1,0,0)（未越界，封顶不达）
            cp.set_anno_anchor(0.5, true);
            cp.clear_ping([0.9, 0.15, 0.15, 1.0]);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("anchor=0.5 compose 失败");
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel(32,32)");
            assert!(
                (p.0 - 1.0).abs() < 0.08 && p.1 < 0.05 && p.2 < 0.05,
                "anchor=0.5 (32,32) R/G/B=({},{},{}) 期望≈(1,0,0)——anchor 缩放未生效？",
                p.0, p.1, p.2
            );

            // ④⑤ 双通道橙（亮度 4 #FFA500 → 线性 (4,1.505,0)）：保色相是硬判据。
            // SDR cap：等比封顶至最亮通道=1 → (1,0.376,0)，旧逐通道钳会成 (1,1,0)
            // 黄（用户报「越亮越绿」根因拦截）；HDR 不钳 anchor=2.0 → (8,3.01,0)，
            // 两域 G/R 比例恒 0.376。
            let els_orange = vec![el(
                r##"{"id":2,"kind":"rectangle","x":16,"y":16,"w":32,"h":32,"color":"#FFA500","strokeWidth":32,"opacity":1,"brightness":4}"##,
            )];
            cp.set_anno_anchor(1.0, true);
            cp.clear_ping([0.9, 0.15, 0.15, 1.0]);
            compose(&mut cp, &at, &els_orange, None, None, 1.0, None, None)
                .expect("橙 cap compose 失败");
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel 橙 cap");
            assert!(
                (p.0 - 1.0).abs() < 0.05 && (p.1 - 0.376).abs() < 0.06 && p.2 < 0.05,
                "橙 SDR cap (32,32) R/G/B=({},{},{}) 期望≈(1,0.376,0) 等比封顶——G≈1 即逐通道钳回归（橙变黄绿）",
                p.0, p.1, p.2
            );
            cp.set_anno_anchor(2.0, false);
            cp.clear_ping([0.9, 0.15, 0.15, 1.0]);
            compose(&mut cp, &at, &els_orange, None, None, 1.0, None, None)
                .expect("橙 HDR compose 失败");
            let p = cp.read_pixel(false, 32, 32).expect("read_pixel 橙 HDR");
            assert!(
                (p.0 - 8.0).abs() < 0.3 && (p.1 - 3.01).abs() < 0.3 && p.2 < 0.05,
                "橙 HDR 不钳 (32,32) R/G/B=({},{},{}) 期望≈(8,3.01,0)——绝对亮度域被误封顶？",
                p.0, p.1, p.2
            );
        }
    }

    /// D37-c 显示公式仿真（compose 产物 + 独立光晕层 → 显示 PS 域映射后叠加）：
    /// 内容先按 SDR 域等比封顶（`sdr_cap`）与显示增益（`gain`），光晕层不参与二者，
    /// 最后以预乘 over 叠在内容之上（对应 PSMain/PS_RESULT 的 D37-c 分支）。
    fn d37c_display(
        ping: (f32, f32, f32, f32),
        halo: (f32, f32, f32, f32),
        sdr_cap: bool,
        gain: f32,
    ) -> (f32, f32, f32, f32) {
        let (mut r, mut g, mut b, a) = ping;
        if sdr_cap {
            let m = r.max(g).max(b);
            if m > a && a > 0.0 {
                r *= a / m;
                g *= a / m;
                b *= a / m;
            }
        }
        let (r, g, b) = (r * gain, g * gain, b * gain);
        let ha = halo.3;
        (
            halo.0 + r * (1.0 - ha),
            halo.1 + g * (1.0 - ha),
            halo.2 + b * (1.0 - ha),
            ha + a * (1.0 - ha),
        )
    }

    fn d37c_close(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32), tol: f32) -> bool {
        (a.0 - b.0).abs() < tol
            && (a.1 - b.1).abs() < tol
            && (a.2 - b.2).abs() < tol
            && (a.3 - b.3).abs() < tol
    }

    /// D37-c：**高亮移出内容映射链、墨色由映射后的本体颜色决定**（**需 GPU·手动跑**：
    /// `cargo test -- --ignored compose_sdr_halo_mapped_ink_smoke`）。
    /// - SDR 归一域：本体 #FFA500×4 封顶 (1,0.376,0)；光晕层 pong 墨色 = 映射后本体色
    ///   × 强度（选中 0.45 / 悬停 0.3），不向白混合、不按本体量级预放大；显示 PS 在
    ///   cap/gain **之后**叠加 → 光晕带 = α·本体色 + (1−α)·映射后底图，覆盖本体处保持不变
    ///   （与 HDR 预览的 α-over 关系一致，仅把未封顶本体色换成映射后本体色）。
    /// - HDR/raw legacy：本体/光晕/叠加读回与 D37-b 前逐值一致（HDR 预览观感不变；
    ///   光晕不随 anchor 缩放：anchor=3 与 anchor=1 的 pong 光晕相同，本体 3×）。
    /// - SDR 预览在 HDR 屏：内容按 SDR 归一（anchor=1 cap=true）后显示 cap+gain=3；
    ///   光晕层不乘 gain（保持与 HDR 预览同一相对关系：覆盖本体处 = (1−α)+α/W）；
    ///   中灰 #808080 标注显示 ≈0.648（修复前 anchor=3 时 =1.942，约 3× 过亮）。
    /// - 导出/无选中：光晕层全透明、Tex_Final 无光晕残留。
    #[test]
    #[ignore]
    fn compose_sdr_halo_mapped_ink_smoke() {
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
            let mut cp =
                ComposePipeline::new(&device, &d3dctx, 96, 96).expect("ComposePipeline::new 失败");
            let at =
                AnnoTarget::new(&device, &d3dctx, 96, 96).expect("AnnoTarget::new 失败（D2D1 FP16 链）");
            let el: AnnoEl = serde_json::from_str(
                r##"{"id":7,"kind":"rectangle","x":24,"y":24,"w":48,"h":48,"color":"#FFA500","strokeWidth":4,"opacity":1,"dashed":false,"brightness":4.0}"##,
            )
            .expect("rect 反序列化失败");
            let gray: AnnoEl = serde_json::from_str(
                r##"{"id":8,"kind":"rectangle","x":24,"y":24,"w":48,"h":48,"color":"#808080","strokeWidth":4,"opacity":1,"dashed":false,"brightness":1.0}"##,
            )
            .expect("gray rect 反序列化失败");
            let els = vec![el];
            let grays = vec![gray];
            // 像素口径：本体描边 y∈[22,26]；光晕 lw=11 → y∈[18.5,29.5]。
            //   (48,24)=本体（光晕覆盖）·(48,20)=纯光晕带·(48,10)=光晕外底图。
            let base = [0.2f32, 0.2, 0.2, 1.0];

            // ============ 1. SDR 归一域（SDR 屏 / SDR 预览·anchor=1 cap=true） ============
            cp.set_anno_anchor(1.0, true);
            cp.set_halo_sdr_domain(true);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("SDR 本体 compose 失败");
            let body_only = cp.read_pixel(false, 48, 24).expect("read body_only");
            let bg_only = cp.read_pixel(false, 48, 20).expect("read bg_only");
            let no_halo = cp.read_pixel(true, 48, 20).expect("read no_halo");
            assert!(
                d37c_close(body_only, (1.0, 0.376, 0.0, 1.0), 0.02),
                "SDR 本体应封顶 (1,0.376,0)：{body_only:?}"
            );
            assert!(
                d37c_close(bg_only, (0.2, 0.2, 0.2, 1.0), 0.01),
                "无选中时光晕带应为底图：{bg_only:?}"
            );
            assert!(
                d37c_close(no_halo, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "无选中时光晕层应全透明：{no_halo:?}"
            );

            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(7), None, 1.0, None, None)
                .expect("SDR 选中 compose 失败");
            let sel_ping_band = cp.read_pixel(false, 48, 20).expect("read sel_ping_band");
            let sel_ping_body = cp.read_pixel(false, 48, 24).expect("read sel_ping_body");
            let sel_halo_band = cp.read_pixel(true, 48, 20).expect("read sel_halo_band");
            let sel_halo_body = cp.read_pixel(true, 48, 24).expect("read sel_halo_body");
            assert!(
                d37c_close(sel_ping_band, (0.2, 0.2, 0.2, 1.0), 0.01),
                "光晕不应再画进 Tex_Final（映射链）：{sel_ping_band:?}"
            );
            assert!(
                d37c_close(sel_halo_band, (0.45, 0.1692, 0.0, 0.45), 0.01),
                "选中光晕墨色应为映射后本体色×0.45（不向白混合）：{sel_halo_band:?}"
            );
            assert!(
                sel_halo_band.2.abs() < 1e-1 && (sel_halo_band.1 / sel_halo_band.0 - 0.376).abs() < 0.02,
                "光晕应保持映射后本体色相（B=0·G/R=0.376）：{sel_halo_band:?}"
            );
            assert!(
                d37c_close(sel_halo_body, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "D54：光晕只外扩、不得覆盖本体（本体处光晕层应透明）：body={sel_halo_body:?}"
            );
            let sel_band = d37c_display(sel_ping_band, sel_halo_band, true, 1.0);
            let sel_body = d37c_display(sel_ping_body, sel_halo_body, true, 1.0);
            assert!(
                d37c_close(sel_band, (0.56, 0.2792, 0.11, 1.0), 0.02),
                "SDR 选中光晕带应=α·映射本体色+(1−α)·底图 (0.56,0.279,0.11)：{sel_band:?}"
            );
            assert!(
                d37c_close(sel_body, (1.0, 0.376, 0.0, 1.0), 0.02),
                "同色光晕覆盖本体处应保持不变（不再被映射挤成粗条）：{sel_body:?}"
            );

            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, Some(7), 1.0, None, None)
                .expect("SDR 悬停 compose 失败");
            let hov_ping_band = cp.read_pixel(false, 48, 20).expect("read hov_ping_band");
            let hov_halo_band = cp.read_pixel(true, 48, 20).expect("read hov_halo_band");
            assert!(
                d37c_close(hov_halo_band, (0.3, 0.1128, 0.0, 0.3), 0.01),
                "悬停光晕墨色应为映射后本体色×0.3：{hov_halo_band:?}"
            );
            let hov_band = d37c_display(hov_ping_band, hov_halo_band, true, 1.0);
            assert!(
                d37c_close(hov_band, (0.44, 0.2528, 0.14, 1.0), 0.02),
                "SDR 悬停光晕带应=0.3·映射本体色+0.7·底图：{hov_band:?}"
            );
            assert!(
                sel_band.0 > hov_band.0 + 0.05 && sel_band.1 > hov_band.1 + 0.01,
                "选中光晕应强于悬停：sel={sel_band:?} hov={hov_band:?}"
            );
            assert!(
                sel_body.0 > 0.95,
                "选中本体不应被光晕改暗/提亮：{sel_body:?}"
            );

            // ============ 2. HDR/raw 域 legacy 逐值保持（HDR 预览观感不变） ============
            cp.set_halo_sdr_domain(false);
            cp.set_anno_anchor(1.0, false);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(7), None, 1.0, None, None)
                .expect("HDR legacy 选中 compose 失败");
            let hdr_halo = cp.read_pixel(true, 48, 20).expect("read hdr_halo");
            let hdr_body = cp.read_pixel(false, 48, 24).expect("read hdr_body");
            let hdr_ping_band = cp.read_pixel(false, 48, 20).expect("read hdr_ping_band");
            assert!(
                d37c_close(hdr_halo, (1.8, 0.6768, 0.0, 0.45), 0.03),
                "HDR/raw 光晕层应保持旧墨色 (1.8,0.677,0)：{hdr_halo:?}"
            );
            assert!(
                d37c_close(hdr_body, (4.0, 1.504, 0.0, 1.0), 0.05),
                "HDR/raw 本体应保持 (4,1.504,0)：{hdr_body:?}"
            );
            let hdr_band = d37c_display(hdr_ping_band, hdr_halo, false, 1.0);
            assert!(
                d37c_close(hdr_band, (1.91, 0.7868, 0.11, 1.0), 0.03),
                "HDR/raw 光晕带应保持旧值≈(1.91,0.787,0.11)：{hdr_band:?}"
            );
            // 真实 HDR 预览（HDR 屏·anchor=3·cap=false）：光晕不乘 anchor，本体 ×3。
            cp.set_anno_anchor(3.0, false);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(7), None, 1.0, None, None)
                .expect("HDR anchor3 选中 compose 失败");
            let hdr3_halo = cp.read_pixel(true, 48, 20).expect("read hdr3_halo");
            let hdr3_halo_body = cp.read_pixel(true, 48, 24).expect("read hdr3_halo_body");
            let hdr3_body = cp.read_pixel(false, 48, 24).expect("read hdr3_body");
            assert!(
                d37c_close(hdr3_halo, hdr_halo, 0.01),
                "HDR 光晕不随 anchor 缩放：anchor1={hdr_halo:?} anchor3={hdr3_halo:?}"
            );
            assert!(
                d37c_close(hdr3_body, (12.0, 4.512, 0.0, 1.0), 0.1),
                "HDR 本体应 anchor×3=(12,4.512,0)：{hdr3_body:?}"
            );
            assert!(
                d37c_close(hdr3_halo_body, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "D54：HDR 预览下光晕也不得覆盖本体：{hdr3_halo_body:?}"
            );
            let hdr3_over_body = d37c_display(hdr3_body, hdr3_halo_body, false, 1.0);
            assert!(
                d37c_close(hdr3_over_body, hdr3_body, 0.05),
                "D54：选中态本体不应被光晕压暗（原 0.70 关系作废）：{hdr3_over_body:?} body={hdr3_body:?}"
            );

            // ============ 3. SDR 预览在 HDR 屏（显示 gain=3；光晕不乘 gain） ============
            cp.set_anno_anchor(1.0, true);
            cp.set_halo_sdr_domain(true);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(7), None, 1.0, None, None)
                .expect("SDR 预览 HDR 屏选中 compose 失败");
            let pv_ping_body = cp.read_pixel(false, 48, 24).expect("read pv_ping_body");
            let pv_ping_band = cp.read_pixel(false, 48, 20).expect("read pv_ping_band");
            let pv_halo = cp.read_pixel(true, 48, 20).expect("read pv_halo");
            let pv_halo_body = cp.read_pixel(true, 48, 24).expect("read pv_halo_body");
            assert!(
                d37c_close(pv_ping_body, (1.0, 0.376, 0.0, 1.0), 0.02),
                "SDR 预览标注基准应为 SDR 归一（anchor=1 cap=true）而非 HDR anchor：{pv_ping_body:?}"
            );
            assert!(
                d37c_close(pv_halo, sel_halo_band, 0.01),
                "光晕层应与 SDR 归一域同墨色（不乘显示 gain）：pv={pv_halo:?} sdr={sel_halo_band:?}"
            );
            let pv_body_disp = d37c_display(pv_ping_body, (0.0, 0.0, 0.0, 0.0), true, 3.0);
            let pv_band_disp = d37c_display(pv_ping_band, pv_halo, true, 3.0);
            let pv_body_halo_disp = d37c_display(pv_ping_body, pv_halo_body, true, 3.0);
            assert!(
                d37c_close(pv_body_disp, (3.0, 1.128, 0.0, 1.0), 0.05),
                "SDR 预览 HDR 屏本体显示应=映射色×gain3 (3,1.128,0)：{pv_body_disp:?}"
            );
            assert!(
                d37c_close(pv_band_disp, (0.78, 0.4992, 0.33, 1.0), 0.04),
                "SDR 预览光晕带应=α·映射墨色+(1−α)·(底图×gain)：{pv_band_disp:?}"
            );
            assert!(
                d37c_close(pv_halo_body, (0.0, 0.0, 0.0, 0.0), 1e-4)
                    && d37c_close(pv_body_halo_disp, pv_body_disp, 0.05),
                "D54：SDR 预览下选中也不得改变本体：halo={pv_halo_body:?} body_disp={pv_body_halo_disp:?} 无光晕={pv_body_disp:?}"
            );
            // 标注映射失真回归：中灰 #808080×1 在 SDR 预览 HDR 屏应显示 0.2158×3≈0.648，
            // 旧实现 anchor=3 时显示 0.2158×3×3≈1.942（约 3× 过亮/发白）。
            cp.clear_ping(base);
            compose(&mut cp, &at, &grays, None, None, 1.0, None, None)
                .expect("gray compose 失败");
            let gray_ping = cp.read_pixel(false, 48, 24).expect("read gray");
            let gray_disp = d37c_display(gray_ping, (0.0, 0.0, 0.0, 0.0), true, 3.0);
            assert!(
                d37c_close(gray_ping, (0.2158, 0.2158, 0.2158, 1.0), 0.01),
                "灰色本体 SDR 归一键应≈0.2158：{gray_ping:?}"
            );
            assert!(
                (gray_disp.0 - 0.6475).abs() < 0.03,
                "SDR 预览 HDR 屏灰色标注显示应≈0.648（不得为旧 1.942）：{gray_disp:?}"
            );

            // ============ 4. 导出/无选中：光晕层透明、Tex_Final 无残留 ============
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("导出路径 compose 失败");
            let export_ping = cp.read_pixel(false, 48, 20).expect("read export_ping");
            let export_halo = cp.read_pixel(true, 48, 20).expect("read export_halo");
            assert!(
                d37c_close(export_ping, (0.2, 0.2, 0.2, 1.0), 0.01),
                "导出/无选中 Tex_Final 出现光晕残留：{export_ping:?}"
            );
            assert!(
                d37c_close(export_halo, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "导出/无选中光晕层出现残留：{export_halo:?}"
            );
        }
    }

    /// D37-c：**regions=true 逐区域拓扑下，SDR 区光晕用映射后本体色、HDR 区保持 legacy
    /// 墨色**（**需 GPU·手动跑**：`cargo test -- --ignored compose_sdr_halo_regions_smoke`）。
    /// 双屏混合拓扑：sdr_rects 覆盖左半（SDR 屏段），右半为 HDR/raw 屏段。
    /// 验证：① SDR 区元素选中/悬停光晕层 = cap(本体色)×α（选中>悬停），显示域 cap 后
    /// 叠加，覆盖本体处不变；② HDR 区元素光晕层 = 未封顶本体色×α、显示带/本体逐值
    /// 保持旧值；③ 跨区域边界元素按整数像素裁剪——SDR 侧用映射后墨色、HDR 侧用旧墨色；
    /// ④ 与整帧同域逐值等价；⑤ 导出无光晕。
    #[test]
    #[ignore]
    fn compose_sdr_halo_regions_smoke() {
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
            let mut cp =
                ComposePipeline::new(&device, &d3dctx, 128, 96).expect("ComposePipeline::new 失败");
            let at = AnnoTarget::new(&device, &d3dctx, 128, 96)
                .expect("AnnoTarget::new 失败（D2D1 FP16 链）");
            let base = [0.2f32, 0.2, 0.2, 1.0];
            let el_sdr: AnnoEl = serde_json::from_str(
                r##"{"id":1,"kind":"rectangle","x":16,"y":24,"w":32,"h":32,"color":"#FFA500","strokeWidth":4,"opacity":1,"dashed":false,"brightness":4.0}"##,
            )
            .expect("SDR rect 反序列化失败");
            let el_hdr: AnnoEl = serde_json::from_str(
                r##"{"id":2,"kind":"rectangle","x":80,"y":24,"w":32,"h":32,"color":"#FFA500","strokeWidth":4,"opacity":1,"dashed":false,"brightness":4.0}"##,
            )
            .expect("HDR rect 反序列化失败");
            let els = vec![el_sdr, el_hdr];
            // 逐区域拓扑：左半 x<64 为 SDR 屏段，右半为 HDR/raw 屏段；hdr anchor=2.0。
            let mut rects = [[0.0f32; 4]; SDR_RECT_MAX];
            rects[0] = [0.0, 0.0, 64.0, 96.0];
            cp.set_anno_anchor_regions(2.0, 1.0, &rects, [0.0, 0.0, 1.0, 1.0]);
            cp.set_halo_sdr_domain(false); // hdr_layer regions 分支下发值

            // —— 1. 无选中基准：本体逐区域 anchor 语义（SDR 封顶 / HDR 不封顶）——
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("regions 无选中 compose 失败");
            let body_sdr = cp.read_pixel(false, 32, 24).expect("read body_sdr");
            let body_hdr = cp.read_pixel(false, 96, 24).expect("read body_hdr");
            let halo_none = cp.read_pixel(true, 32, 20).expect("read halo_none");
            assert!(
                d37c_close(body_sdr, (1.0, 0.376, 0.0, 1.0), 0.03),
                "SDR 区本体应封顶 (1,0.376,0)：{body_sdr:?}"
            );
            assert!(
                d37c_close(body_hdr, (8.0, 3.008, 0.0, 1.0), 0.08),
                "HDR 区本体应 anchor=2 不封顶 (8,3.008,0)：{body_hdr:?}"
            );
            assert!(
                d37c_close(halo_none, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "无选中时光晕层应全透明：{halo_none:?}"
            );

            // —— 2. SDR 区元素选中/悬停：光晕层=映射后本体色×α，选中>悬停 ——
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(1), None, 1.0, None, None)
                .expect("regions SDR 选中 compose 失败");
            let sdr_sel_halo = cp.read_pixel(true, 32, 20).expect("read sdr_sel_halo");
            let sdr_sel_halo_body = cp.read_pixel(true, 32, 24).expect("read sdr_sel_halo_body");
            let sdr_sel_ping = cp.read_pixel(false, 32, 24).expect("read sdr_sel_ping");
            let sdr_sel_bg = cp.read_pixel(false, 32, 20).expect("read sdr_sel_bg");
            let hdr_untouched = cp.read_pixel(true, 96, 20).expect("read hdr_untouched");
            assert!(
                d37c_close(sdr_sel_halo, (0.45, 0.1692, 0.0, 0.45), 0.01),
                "regions SDR 区选中光晕层应=映射后本体色×0.45：{sdr_sel_halo:?}"
            );
            assert!(
                sdr_sel_halo.2.abs() < 1e-1 && (sdr_sel_halo.1 / sdr_sel_halo.0 - 0.376).abs() < 0.02,
                "regions SDR 区光晕应保持映射后本体色相：{sdr_sel_halo:?}"
            );
            assert!(
                d37c_close(sdr_sel_bg, (0.2, 0.2, 0.2, 1.0), 0.01),
                "光晕不应画进 Tex_Final：{sdr_sel_bg:?}"
            );
            assert!(
                d37c_close(sdr_sel_halo_body, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "D54：regions SDR 区光晕不得覆盖本体：{sdr_sel_halo_body:?}"
            );
            let sdr_sel_band = d37c_display(sdr_sel_bg, sdr_sel_halo, true, 1.0);
            let sdr_sel_body = d37c_display(sdr_sel_ping, sdr_sel_halo_body, true, 1.0);
            assert!(
                d37c_close(sdr_sel_band, (0.56, 0.2792, 0.11, 1.0), 0.02),
                "regions SDR 区选中光晕带应=α·映射本体色+(1−α)·底图：{sdr_sel_band:?}"
            );
            assert!(
                d37c_close(sdr_sel_body, (1.0, 0.376, 0.0, 1.0), 0.02),
                "regions SDR 区覆盖本体处应保持不变：{sdr_sel_body:?}"
            );
            assert!(
                d37c_close(hdr_untouched, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "未选中 HDR 区元素不应有光晕：{hdr_untouched:?}"
            );

            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, Some(1), 1.0, None, None)
                .expect("regions SDR 悬停 compose 失败");
            let sdr_hov_halo = cp.read_pixel(true, 32, 20).expect("read sdr_hov_halo");
            let sdr_hov_bg = cp.read_pixel(false, 32, 20).expect("read sdr_hov_bg");
            assert!(
                d37c_close(sdr_hov_halo, (0.3, 0.1128, 0.0, 0.3), 0.01),
                "regions SDR 区悬停光晕层应=映射后本体色×0.3：{sdr_hov_halo:?}"
            );
            let sdr_hov_band = d37c_display(sdr_hov_bg, sdr_hov_halo, true, 1.0);
            assert!(
                d37c_close(sdr_hov_band, (0.44, 0.2528, 0.14, 1.0), 0.02),
                "regions SDR 区悬停光晕带应=0.3·映射本体色+0.7·底图：{sdr_hov_band:?}"
            );
            assert!(
                sdr_sel_band.0 > sdr_hov_band.0 + 0.05 && sdr_sel_band.1 > sdr_hov_band.1 + 0.01,
                "regions SDR 区选中应强于悬停：sel={sdr_sel_band:?} hov={sdr_hov_band:?}"
            );

            // —— 3. HDR 区元素选中：旧墨色/本体逐值保持，SDR 区无光晕 ——
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(2), None, 1.0, None, None)
                .expect("regions HDR 选中 compose 失败");
            let hdr_sel_halo = cp.read_pixel(true, 96, 20).expect("read hdr_sel_halo");
            let hdr_sel_body = cp.read_pixel(false, 96, 24).expect("read hdr_sel_body");
            let hdr_band_ping = cp.read_pixel(false, 96, 20).expect("read hdr_band_ping");
            let sdr_unselected_halo = cp.read_pixel(true, 32, 20).expect("read sdr_unselected_halo");
            let sdr_unselected_bg = cp.read_pixel(false, 32, 20).expect("read sdr_unselected_bg");
            assert!(
                d37c_close(hdr_sel_halo, (1.8, 0.6768, 0.0, 0.45), 0.03),
                "HDR 区光晕层应保持旧墨色 (1.8,0.677,0)：{hdr_sel_halo:?}"
            );
            assert!(
                d37c_close(hdr_sel_body, (8.0, 3.008, 0.0, 1.0), 0.08),
                "HDR 区本体+光晕覆盖处（光晕层在显示后叠）不应进入 Tex_Final：{hdr_sel_body:?}"
            );
            let hdr_sel_band = d37c_display(hdr_band_ping, hdr_sel_halo, false, 1.0);
            assert!(
                d37c_close(hdr_sel_band, (1.91, 0.7868, 0.11, 1.0), 0.03),
                "HDR 区光晕带应保持旧值≈(1.91,0.787,0.11)：{hdr_sel_band:?}"
            );
            let hdr_sel_over_body = d37c_display(hdr_sel_body, cp.read_pixel(true, 96, 24).expect("read hdr halo body"), false, 1.0);
            assert!(
                d37c_close(hdr_sel_over_body, hdr_sel_body, 0.05),
                "D54：regions HDR 区选中不得压暗本体（不再 0.70）：{hdr_sel_over_body:?} body={hdr_sel_body:?}"
            );
            assert!(
                d37c_close(sdr_unselected_halo, (0.0, 0.0, 0.0, 0.0), 1e-4)
                    && d37c_close(sdr_unselected_bg, (0.2, 0.2, 0.2, 1.0), 0.01),
                "未选中的 SDR 区不应被加光晕：halo={sdr_unselected_halo:?} bg={sdr_unselected_bg:?}"
            );

            // —— 4. 等价性：regions SDR 区 ≡ 整帧 Mapped；HDR 区 ≡ 整帧 Legacy ——
            cp.set_anno_anchor(1.0, true);
            cp.set_halo_sdr_domain(true);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(1), None, 1.0, None, None)
                .expect("uniform SDR 选中 compose 失败");
            let uni_sdr_halo = cp.read_pixel(true, 32, 20).expect("read uni_sdr_halo");
            assert!(
                d37c_close(uni_sdr_halo, sdr_sel_halo, 2e-3),
                "regions SDR 区光晕应与整帧 Mapped 逐值等价：uni={uni_sdr_halo:?} regions={sdr_sel_halo:?}"
            );
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, Some(1), 1.0, None, None)
                .expect("uniform SDR 悬停 compose 失败");
            let uni_sdr_hov = cp.read_pixel(true, 32, 20).expect("read uni_sdr_hov");
            assert!(
                d37c_close(uni_sdr_hov, sdr_hov_halo, 2e-3),
                "regions SDR 区悬停应与整帧 Mapped 逐值等价：uni={uni_sdr_hov:?} regions={sdr_hov_halo:?}"
            );
            cp.set_anno_anchor(2.0, false);
            cp.set_halo_sdr_domain(false);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(2), None, 1.0, None, None)
                .expect("uniform HDR legacy compose 失败");
            let uni_hdr_halo = cp.read_pixel(true, 96, 20).expect("read uni_hdr_halo");
            assert!(
                d37c_close(uni_hdr_halo, hdr_sel_halo, 2e-3),
                "regions HDR 区光晕应与整帧 Legacy 逐值等价：uni={uni_hdr_halo:?} regions={hdr_sel_halo:?}"
            );

            // —— 5. 跨区域边界元素：halo 层按整数像素裁剪，SDR 侧映射色 / HDR 侧旧墨色 ——
            let el_cross: AnnoEl = serde_json::from_str(
                r##"{"id":3,"kind":"rectangle","x":24,"y":24,"w":48,"h":48,"color":"#FFA500","strokeWidth":4,"opacity":1,"dashed":false,"brightness":4.0}"##,
            )
            .expect("cross rect 反序列化失败");
            let cross = vec![el_cross];
            let mut split = [[0.0f32; 4]; SDR_RECT_MAX];
            split[0] = [0.0, 0.0, 48.0, 96.0]; // 边界 x=48 穿过光晕带（光晕 x∈[18.5,53.5]）
            cp.set_anno_anchor_regions(2.0, 1.0, &split, [0.0, 0.0, 1.0, 1.0]);
            cp.set_halo_sdr_domain(false);
            cp.clear_ping(base);
            compose(&mut cp, &at, &cross, Some(3), None, 1.0, None, None)
                .expect("跨边界选中 compose 失败");
            let left_halo = cp.read_pixel(true, 40, 20).expect("read cross left halo");
            let right_halo = cp.read_pixel(true, 50, 20).expect("read cross right halo");
            let left_bg = cp.read_pixel(false, 40, 20).expect("read cross left bg");
            let right_bg = cp.read_pixel(false, 50, 20).expect("read cross right bg");
            let left_band = d37c_display(left_bg, left_halo, true, 1.0);
            let right_band = d37c_display(right_bg, right_halo, false, 1.0);
            assert!(
                d37c_close(left_halo, (0.45, 0.1692, 0.0, 0.45), 0.01)
                    && d37c_close(right_halo, (1.8, 0.6768, 0.0, 0.45), 0.03),
                "跨边界光晕应按整数像素裁剪：left(SDR)={left_halo:?} right(HDR)={right_halo:?}"
            );
            assert!(
                d37c_close(left_band, (0.56, 0.2792, 0.11, 1.0), 0.02)
                    && d37c_close(right_band, (1.91, 0.7868, 0.11, 1.0), 0.03),
                "跨边界显示带：left(SDR)={left_band:?} right(HDR)={right_band:?}"
            );

            // —— 6. 导出路径（selected/hover=None）无光晕残留 ——
            cp.set_anno_anchor_regions(2.0, 1.0, &rects, [0.0, 0.0, 1.0, 1.0]);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("导出路径 compose 失败");
            let export_band = cp.read_pixel(false, 32, 20).expect("read export_band");
            let export_halo = cp.read_pixel(true, 32, 20).expect("read export_halo");
            assert!(
                d37c_close(export_band, (0.2, 0.2, 0.2, 1.0), 0.01)
                    && d37c_close(export_halo, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "导出/无选中路径出现光晕残留：ping={export_band:?} halo={export_halo:?}"
            );
            // 跨区域缩放映射等价性由纯 CPU 测试 sdr_rects_in_texture_space_matches_shader 护栏。
        }
    }

    /// D54：**选中/悬停光晕只外扩、不得覆盖标注本体**——半透明标注（opacity<1）
    /// 曾被光晕层整体叠涂：HDR 预览本体被压暗（opaque ×0.70）、半透明本体被拉向
    /// 未混合墨色（发灰偏暗），且光晕还会把本体有效不透明度抬高。本 smoke 验证：
    /// ① 同帧无选中 vs 选中，本体像素逐值相同（HDR/raw anchor=3 与 SDR anchor=1 两域）；
    /// ② 本体像素处光晕层保持透明；③ 外扩环带仍是 D37-c 墨色（选中 0.45）。
    #[test]
    #[ignore]
    fn compose_semi_transparent_halo_body_smoke() {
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
            let mut cp =
                ComposePipeline::new(&device, &d3dctx, 64, 64).expect("ComposePipeline::new 失败");
            let at =
                AnnoTarget::new(&device, &d3dctx, 64, 64).expect("AnnoTarget::new 失败（D2D1 FP16 链）");
            // #FF9F43×1 opacity=0.5：矩形 x16..48 y16..48 sw=4 → 本体 y∈[14,18]；
            // 光晕 lw=sw+7=11 → 环带 y∈[10.5,14)。(32,16)=本体；(32,12)=外扩环带。
            let el: AnnoEl = serde_json::from_str(
                r##"{"id":7,"kind":"rectangle","x":16,"y":16,"w":32,"h":32,"color":"#FF9F43","strokeWidth":4,"opacity":0.5,"dashed":false,"brightness":1.0}"##,
            )
            .expect("rect 反序列化失败");
            let els = vec![el];
            let base = [0.2f32, 0.2, 0.2, 1.0];
            // #FF9F43 线性 = (1, 0.3465, 0.0561)；光晕环带墨色 = ink×0.45（选中）。
            let ink = (1.0f32, 0.3465, 0.0561);
            let halo_sel = (0.45 * ink.0, 0.45 * ink.1, 0.45 * ink.2, 0.45);

            // ============ 1. HDR/raw 域（HDR 预览·anchor=3 cap=false legacy） ============
            cp.set_anno_anchor(3.0, false);
            cp.set_halo_sdr_domain(false);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("HDR 无选中 compose 失败");
            let hdr_body = cp.read_pixel(false, 32, 16).expect("read hdr body");
            let hdr_band_none = cp.read_pixel(true, 32, 12).expect("read hdr band none");
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(7), None, 1.0, None, None)
                .expect("HDR 选中 compose 失败");
            let hdr_sel_body = cp.read_pixel(false, 32, 16).expect("read hdr sel body");
            let hdr_sel_halo_body = cp.read_pixel(true, 32, 16).expect("read hdr sel halo body");
            let hdr_sel_band = cp.read_pixel(true, 32, 12).expect("read hdr sel band");
            assert!(
                d37c_close(hdr_sel_body, hdr_body, 0.02),
                "D54：HDR 预览选中后本体不得变化（旧实现 0.70×）：unselected={hdr_body:?} selected={hdr_sel_body:?}"
            );
            assert!(
                d37c_close(hdr_sel_halo_body, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "D54：HDR 预览本体处光晕层应为透明：{hdr_sel_halo_body:?}"
            );
            assert!(
                d37c_close(hdr_sel_band, halo_sel, 0.02),
                "D54：HDR 外扩环带墨色应保持 legacy ink×0.45：{hdr_sel_band:?}"
            );
            assert!(
                d37c_close(hdr_band_none, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "无选中时光晕层应透明：{hdr_band_none:?}"
            );
            // 半透明本体显示 = 0.5×(ink×anchor3) + 0.5×base（逐值核验未被光晕叠加）
            let hdr_expected_body = (
                0.5 * 3.0 * ink.0 + 0.5 * base[0],
                0.5 * 3.0 * ink.1 + 0.5 * base[1],
                0.5 * 3.0 * ink.2 + 0.5 * base[2],
                1.0,
            );
            assert!(
                d37c_close(hdr_body, hdr_expected_body, 0.03),
                "半透明本体应=α·ink·anchor+(1−α)·底图：{hdr_body:?} expected={hdr_expected_body:?}"
            );

            // ============ 2. SDR 归一域（anchor=1 cap=true · 映射后本体色墨色） ============
            cp.set_anno_anchor(1.0, true);
            cp.set_halo_sdr_domain(true);
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, None, None, 1.0, None, None)
                .expect("SDR 无选中 compose 失败");
            let sdr_body = cp.read_pixel(false, 32, 16).expect("read sdr body");
            cp.clear_ping(base);
            compose(&mut cp, &at, &els, Some(7), None, 1.0, None, None)
                .expect("SDR 选中 compose 失败");
            let sdr_sel_body = cp.read_pixel(false, 32, 16).expect("read sdr sel body");
            let sdr_sel_halo_body = cp.read_pixel(true, 32, 16).expect("read sdr sel halo body");
            let sdr_sel_band = cp.read_pixel(true, 32, 12).expect("read sdr sel band");
            assert!(
                d37c_close(sdr_sel_body, sdr_body, 0.02),
                "D54：SDR 选中后本体不得变化（半透明有效不透明度不得被抬到 0.725）：unselected={sdr_body:?} selected={sdr_sel_body:?}"
            );
            assert!(
                d37c_close(sdr_sel_halo_body, (0.0, 0.0, 0.0, 0.0), 1e-4),
                "D54：SDR 本体处光晕层应为透明：{sdr_sel_halo_body:?}"
            );
            assert!(
                d37c_close(sdr_sel_band, halo_sel, 0.02),
                "D54：SDR 外扩环带墨色应保持映射后本体色×0.45：{sdr_sel_band:?}"
            );
            let sdr_expected_body = (
                0.5 * ink.0 + 0.5 * base[0],
                0.5 * ink.1 + 0.5 * base[1],
                0.5 * ink.2 + 0.5 * base[2],
                1.0,
            );
            assert!(
                d37c_close(sdr_body, sdr_expected_body, 0.03),
                "SDR 半透明本体应=α·cap(ink)+(1−α)·底图：{sdr_body:?} expected={sdr_expected_body:?}"
            );
        }
    }
}
