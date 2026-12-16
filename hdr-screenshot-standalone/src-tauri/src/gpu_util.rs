//! GPU 着色器/纹理公共原语（hdr_layer 显示层与 compose 叠加层共用·单一真源）。
//!
//! 层级定位：本模块是**最底层的 GPU 工具层**，只依赖 windows crate 与本模块自身
//! 日志，不反向依赖任何业务模块（hdr_layer/compose/anno_d2d 皆可向上引用它）。
//! 抽出前这三样东西寄居在 hdr_layer 里，compose 为复用它们不得不 `use crate::hdr_layer`
//! ——而 hdr_layer 又 `use crate::compose`，形成模块级互相依赖；现两者统一向下
//! 依赖本模块，依赖方向恢复单向。

use windows::core::*;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCreateBlob};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::nlog;

/// SDR 屏 tonemap 区域槽数上限（并集内非 HDR 屏数；典型 ≤4，超出仅前 N 处生效并 warn）。
///
/// ⚠ 三处必须同值，改这里要同步改 HLSL（编译器不校验尺寸不匹配的数组）：
/// - Rust 侧 cbuffer 结构体字段 `[[f32; 4]; SDR_RECT_MAX]`（hdr_layer `Cb` /
///   compose `ComposeCb`，均引用本常量）；
/// - `hdr_layer` PS_SRC `cbuffer Cb` 的 `#define SDR_RECT_MAX`；
/// - `compose` PS_COMPOSE_SRC 的 `#define SDR_RECT_MAX`。
pub const SDR_RECT_MAX: usize = 4;

/// 全屏三角形 VS（SV_VertexID 生成，无输入布局）——hdr_layer 合成 PS 与 compose
/// 内容层 PS 共用同一顶点着色器。
pub const VS_SRC: &str = r#"
struct VSOut { float4 pos : SV_Position; };
VSOut VSMain(uint id : SV_VertexID) {
    VSOut o;
    float2 uv = float2((id & 1) << 1, id & 2);
    o.pos = float4(uv * 2.0 - 1.0, 0.0, 1.0);
    return o;
}
"#;

/// DEFAULT 纹理（R16G16B16A16_FLOAT）。
pub(crate) unsafe fn create_tex(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    bind: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w.max(1),
        Height: h.max(1),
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
    device.CreateTexture2D(&desc, None, Some(&mut t))?;
    Ok(t.unwrap())
}

/// HLSL 运行时编译（错误 blob 消息并入日志可归因）。日志前缀不写死调用方模块名
/// ——本函数被显示层与叠加层共用，调用方 `expect`/`map_err` 自带定位信息。
pub(crate) unsafe fn compile_shader(src: &str, entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    D3DCompile(
        src.as_ptr() as *const _,
        src.len(),
        PCSTR::null(),
        None,
        Option::<&ID3DInclude>::None,
        entry,
        target,
        0,
        0,
        &mut code,
        Some(&mut err),
    )
    .map_err(|e| {
        let msg = err
            .as_ref()
            .map(|b| {
                String::from_utf8_lossy(std::slice::from_raw_parts(
                    b.GetBufferPointer() as *const u8,
                    b.GetBufferSize(),
                ))
                .to_string()
            })
            .unwrap_or_else(|| format!("{e:?}"));
        nlog!("[gpu-util] HLSL 编译失败: {msg}");
        e
    })?;
    code.ok_or_else(|| {
        nlog!("[gpu-util] HLSL 编译未返回代码 blob");
        Error::from(E_FAIL)
    })
}

/// D48：HLSL 编译结果**进程级缓存**（按 key）。每次唤醒重建 hdr_layer 都要新建
/// D3D11 设备与全部着色器对象，但 D3DCompile 的字节码只取决于源码——实测单次
/// 唤醒 8 个着色器运行时编译占 build_context ≈200ms（全屏首帧延迟主因之一）。
/// 缓存原始字节码，命中后仅 D3DCreateBlob + memcpy（微秒级）返回新 blob，调用点
/// 无需改动（仍拿 ID3DBlob 走 Create*Shader）。失败不缓存（下次重新编译并把
/// 错误落日志，可观测性与原实现一致）。
pub(crate) unsafe fn compile_shader_cached(
    key: &'static str,
    src: &str,
    entry: PCSTR,
    target: PCSTR,
) -> Result<ID3DBlob> {
    type ShaderByteCache = Mutex<HashMap<&'static str, std::sync::Arc<[u8]>>>;
    static CACHE: OnceLock<ShaderByteCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let hit = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned();
    let bytes: std::sync::Arc<[u8]> = match hit {
        Some(b) => b,
        None => {
            let blob = compile_shader(src, entry, target)?;
            let slice = std::slice::from_raw_parts(
                blob.GetBufferPointer() as *const u8,
                blob.GetBufferSize(),
            );
            let b: std::sync::Arc<[u8]> = std::sync::Arc::from(slice);
            cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, b.clone());
            b
        }
    };
    let blob = D3DCreateBlob(bytes.len())?;
    std::ptr::copy_nonoverlapping(
        bytes.as_ptr(),
        blob.GetBufferPointer() as *mut u8,
        bytes.len(),
    );
    Ok(blob)
}
