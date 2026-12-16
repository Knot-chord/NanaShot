//! 编码层：快照背景 WIC JPEG（阶段 B）；成品图 PNG（png crate，实测选型）。
//!
//! 接口契约：
//! - `encode_png(&frame, depth) -> Vec<u8>`（8/16-bit，并行码值转换 + Sub/Fast）【阶段 C】
//! - `encode_jxr(&frame) -> Result<Vec<u8>>`（WIC 64bppRGBAHalf；失败回退必带日志标记）【阶段 C】
//! - `wic_jpeg_encode(&bgr, w, h)`（快照背景用，WIC 全分辨率；失败必带日志标记）
//! - `png_encode_bgra8(&bgra, w, h)`（成品图用，png crate Sub+Fast；实测选型）
//!
//! WIC JPEG 选型依据（POC 实证）：14.5MP 虚拟桌面 WIC 编码 ~345ms，
//! image crate 纯 Rust 同尺寸 ~1.4s——快照背景到达时间由 WIC 保障。
//! PNG 选型依据（2026-08-31 实测，release）：4K 全屏 WIC 580ms/49.8MB vs
//! png crate 104ms/33.2MB——快 5.6x 且体积小 33%（历史实测）；
//! dev profile 对 png/fdeflate 单独开 O3（Cargo.toml），否则未优化 deflate
//! 比 WIC 慢 6x。

use windows::core::Interface;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng,
    GUID_ContainerFormatWmp, GUID_WICPixelFormat128bppRGBAFloat,
    GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat64bppRGBAHalf, IWICFormatConverter,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};

use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};




/// PNG 成品图编码（png crate：Sub 滤波 + Fast 压缩 fdeflate），BGRA8 输入。
/// 选型依据（实测，release）：4K 全屏 WIC 580ms/49.8MB vs 本实现 104ms/33.2MB
/// ——快 5.6x 且体积小 33%（历史实测）；Chromium 已采用 image-png
/// 作默认 PNG 实现。纯 Rust 无 COM/系统依赖。
/// 失败打日志（降级必须可观测）并返回 Err，由调用方决定降级路径。
pub fn png_encode_bgra8(bgra: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let r = png_encode_bgra8_inner(bgra, w, h);
    r.map_err(|e| {
        crate::nlog!("[encode][png] {w}x{h} 编码失败: {e}");
        e
    })
}

fn png_encode_bgra8_inner(bgra: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    // PNG 规范无 BGRA 颜色类型：IHDR 声明 RGBA 时解码器一律按 RGBA 解释字节——
    // 直接写 BGRA 字节会让成品图 R/B 交换（2026-08-31 WIC 往返测试揪出，
    // 用户实机颜色错位的根因）。编码前重排为 RGBA。
    let mut rgba = vec![0u8; bgra.len()];
    swizzle_bgra_to_rgba(bgra, &mut rgba);
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_filter(png::Filter::Sub);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// BGRA → RGBA 通道重排（并行分块）：PNG 编码前置处理。
/// 输入输出均为 4 字节/像素，长度必为 4 的倍数（RGBA/BGRA 语义）。
fn swizzle_bgra_to_rgba(src: &[u8], dst: &mut [u8]) {
    let n = src.len();
    debug_assert_eq!(n, dst.len());
    if n == 0 {
        return;
    }
    let threads = (std::thread::available_parallelism()
        .map(|v| v.get())
        .unwrap_or(4))
    .clamp(1, 8);
    let per = n.div_ceil(threads).div_ceil(4) * 4; // 分块对齐像素（4 字节）
    std::thread::scope(|s| {
        let mut rest = dst;
        let mut start = 0usize;
        while start < n {
            let end = (start + per).min(n);
            // split_at_mut 逐块切出不重叠的 &mut（循环内重借会与已 spawn 的闭包冲突）
            let (part, tail) = rest.split_at_mut(end - start);
            rest = tail;
            let a = &src[start..end];
            s.spawn(move || {
                for (sx, dx) in a.chunks_exact(4).zip(part.chunks_exact_mut(4)) {
                    dx[0] = sx[2];
                    dx[1] = sx[1];
                    dx[2] = sx[0];
                    dx[3] = sx[3];
                }
            });
            start = end;
        }
    });
}

/// 解码 PNG → BGRA8（WIC 系统解码器 + FormatConverter 显式转换）：窗口模式
/// 复制路径用——与「用户查看图片」同解码器，语义一致；BGRA8 输出对齐 DIBV5
/// 剪贴板掩码（CopyPixels 不自动转换，解码器原生格式不定，必须显式转换）。
/// 返回 (bgra, w, h)。失败打日志（降级必须可观测）并返回 Err。
pub fn decode_png_to_bgra8(png_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let r = decode_png_to_bgra8_inner(png_bytes);
    r.map_err(|e| {
        crate::nlog!("[encode][png-decode] {} 字节解码失败: {e}", png_bytes.len());
        e
    })
}

fn decode_png_to_bgra8_inner(png_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance WIC: {e:?}"))?;
        let stream = factory
            .CreateStream()
            .map_err(|e| format!("CreateStream: {e:?}"))?;
        stream
            .InitializeFromMemory(png_bytes)
            .map_err(|e| format!("InitializeFromMemory: {e:?}"))?;
        let dec = factory
            .CreateDecoder(&GUID_ContainerFormatPng, std::ptr::null())
            .map_err(|e| format!("CreateDecoder PNG: {e:?}"))?;
        dec.Initialize(&stream, WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("decoder.Initialize: {e:?}"))?;
        let frame = dec.GetFrame(0).map_err(|e| format!("GetFrame: {e:?}"))?;
        // FormatConverter 显式转 BGRA8：WIC CopyPixels 按原生格式直拷不转换
        let conv: IWICFormatConverter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("CreateFormatConverter: {e:?}"))?;
        let src: windows::Win32::Graphics::Imaging::IWICBitmapSource =
            frame.cast().map_err(|e| format!("帧转源: {e:?}"))?;
        conv.Initialize(
            &src,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .map_err(|e| format!("FormatConverter.Initialize: {e:?}"))?;
        let mut w = 0u32;
        let mut h = 0u32;
        conv.GetSize(&mut w, &mut h)
            .map_err(|e| format!("GetSize: {e:?}"))?;
        let mut bgra = vec![0u8; w as usize * h as usize * 4];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut bgra)
            .map_err(|e| format!("CopyPixels: {e:?}"))?;
        Ok((bgra, w, h))
    }
}

/// 标注合成（D4，8-bit 路径）：解码标注透明 PNG（前端渲染的元素位图）→ 与
/// BGRA8 底图逐像素 alpha 混合。标注是**叠加层**语义：全透明像素不动底图、
/// 半透明按 alpha 混合——导出图无标注层残留伪影（D 阶段出口门槛：标注层不
/// 污染底层捕获像素）。尺寸必须与底图一致（前端按成品图物理尺寸渲染保证
/// 严格对齐）；底图形状外像素 alpha=0 且标注已按形状裁剪（前端渲染时 clip）
/// ——混合后形状外仍透明，合成天然尊重形状，无额外裁剪路径。
/// 用于：窗口模式 PNG 保存、复制（剪贴板 8-bit 语义）。
pub fn composite_annotation_bgra8(
    bgra: &mut [u8],
    w: u32,
    h: u32,
    annotation_png: &[u8],
) -> Result<(), String> {
    let (ann, aw, ah) = decode_png_to_bgra8(annotation_png)?;
    if aw != w || ah != h {
        return Err(format!(
            "标注尺寸 {aw}x{ah} 与底图 {w}x{h} 不一致（前端须按成品图物理尺寸渲染）"
        ));
    }
    for (d, a) in bgra.chunks_exact_mut(4).zip(ann.chunks_exact(4)) {
        let alpha = a[3] as u32;
        if alpha == 0 {
            continue;
        }
        if alpha == 255 {
            d[0..3].copy_from_slice(&a[0..3]);
            continue;
        }
        let ia = 255 - alpha;
        for k in 0..3 {
            d[k] = ((d[k] as u32 * ia + a[k] as u32 * alpha + 127) / 255) as u8;
        }
    }
    Ok(())
}

/// 标注合成（D4，16-bit 保存路径）：线性 SDR FP16 底图 + 标注（sRGB 码值经
/// EOTF LUT 转线性后混合）——PNG 保持 16-bit 编码，标注不降级色深（8-bit
/// 码值 → 线性 → OETF 编码往返无损）。与 composite_annotation_bgra8 同语义
/// （全透明不动底图 / 不透明替换 / 半透明混合）。
#[cfg(test)]
pub fn composite_annotation_linear(
    linear: &mut [half::f16],
    w: u32,
    h: u32,
    annotation_png: &[u8],
) -> Result<(), String> {
    let (ann, aw, ah) = decode_png_to_bgra8(annotation_png)?;
    if aw != w || ah != h {
        return Err(format!(
            "标注尺寸 {aw}x{ah} 与底图 {w}x{h} 不一致（前端须按成品图物理尺寸渲染）"
        ));
    }
    // sRGB EOTF 查表（码值 → 线性 0~1）：256 项全量 LUT，无逐像素 powf
    let mut eotf = [0f32; 256];
    for (i, v) in eotf.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        *v = if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        };
    }
    // 标注 PNG 解码为 BGRA 内存序（a[0]=B a[1]=G a[2]=R）；底图 linear 为
    // R/G/B/A f16 内存序——通道映射 ann_idx = 2 - k（R↔R、G↔G、B↔B）。
    // 曾按同序直混：R 通道混入标注 B → 红标注 16-bit 保存变蓝（测试
    // composite_annotation_linear_16bit_path 抓住——D4 出口门槛守护）
    for (d, a) in linear.chunks_exact_mut(4).zip(ann.chunks_exact(4)) {
        let alpha = a[3] as f32 / 255.0;
        if alpha <= 0.0 {
            continue;
        }
        for k in 0..3 {
            let ann_lin = eotf[a[2 - k] as usize];
            let src = d[k].to_f32();
            d[k] = half::f16::from_f32(src * (1.0 - alpha) + ann_lin * alpha);
        }
    }
    Ok(())
}

/// 成品图 PNG 编码（保存管线，C4）：线性 SDR 0~1 FP16（region_tonemap_to_linear
/// 输出）→ sRGB OETF → 码值 → PNG 字节。
/// depth：8（RGBA8）/ 16（RGBA16，PNG 规范大端字节序）。16-bit 默认（用户
/// 裁定「16-bit PNG 默认 + 两者都存」：8bit 高光渐变有条带，16bit 平滑）。
/// 行块并行码值转换（与快照转换同口径）；透明像素（形状外）alpha 0 且 RGB
/// 已由裁剪层清零——Sub 滤波差分小，压缩更快（snapshot.rs 实测口径）。
/// 失败打日志（降级必须可观测）并返回 Err。
pub fn encode_png(data: &[half::f16], w: u32, h: u32, depth: u8) -> Result<Vec<u8>, String> {
    let r = encode_png_inner(data, w, h, depth);
    r.map_err(|e| {
        crate::nlog!("[encode][png] {w}x{h} {depth}-bit 编码失败: {e}");
        e
    })
}

fn encode_png_inner(data: &[half::f16], w: u32, h: u32, depth: u8) -> Result<Vec<u8>, String> {
    let (pw, ph) = (w as usize, h as usize);
    if data.len() != pw * ph * 4 {
        return Err(format!("输入数据长度 {} 与 {pw}x{ph} 不匹配", data.len()));
    }
    let bytes = match depth {
        8 => {
            let lut = oetf_lut_u8_cached();
            let mut px = vec![0u8; pw * ph * 4];
            convert_to_png8(data, lut, &mut px, pw, ph);
            px
        }
        16 => {
            let lut = oetf_lut_u16_cached();
            let mut px = vec![0u8; pw * ph * 8];
            convert_to_png16(data, lut, &mut px, pw, ph);
            px
        }
        _ => return Err("仅支持 8/16-bit PNG".into()),
    };
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(if depth == 16 {
            png::BitDepth::Sixteen
        } else {
            png::BitDepth::Eight
        });
        enc.set_filter(png::Filter::Sub);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&bytes).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// sRGB OETF 码值 LUT（f16 位模式直接索引，65536 项穷举全部位模式）：
/// 负数/NaN/Inf 钳 0/1（与 snapshot.rs 8bit 版同语义；16bit 版量化到 65535）。
/// 缓存版：LUT 内容恒定，连拍每帧重建 65536 项是纯浪费，进程级缓存
///（与 snapshot.rs `srgb_oetf_lut_cached` 同先例）。
fn oetf_lut_u8_cached() -> &'static [u8] {
    static LUT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = vec![0u8; 65536];
        for bits in 0..65536u32 {
            lut[bits as usize] = oetf_code(half::f16::from_bits(bits as u16).to_f32(), 255.0) as u8;
        }
        lut
    })
}

fn oetf_lut_u16_cached() -> &'static [u16] {
    static LUT: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = vec![0u16; 65536];
        for bits in 0..65536u32 {
            lut[bits as usize] = oetf_code(half::f16::from_bits(bits as u16).to_f32(), 65535.0) as u16;
        }
        lut
    })
}

/// sRGB OETF 单值版：线性 0~1 → 码值 0~1 归一（NaN → 0、±Inf → 0/1，与快照
/// LUT 钳制同语义）。1.5 取色 mapped 与显示链共用**同一实现**——oetf_code
/// （8/16bit 码值）与 srgb_oetf_lut（快照查表）均同此公式，防双端漂移。
pub fn oetf_srgb(lin: f32) -> f32 {
    let lin = if lin.is_finite() {
        lin.clamp(0.0, 1.0)
    } else if lin > 0.0 {
        1.0
    } else {
        0.0
    };
    if lin <= 0.0031308 {
        lin * 12.92
    } else {
        1.055 * lin.powf(1.0 / 2.4) - 0.055
    }
}

/// sRGB EOTF 单值版：码值 0~1 → 线性 0~1。`oetf_srgb` 的严格反函数
/// （NaN → 0、±Inf 按符号钳 0/1，与 OETF 侧同一钳制口径）。
///
/// 这是「显示域 → 线性域」的唯一单值换算点：标注合成 LUT
/// （`composite_annotation_linear`）/ 保存链 8bit 解码（`bgra8_to_linear_f16`）/
/// 捕获 SDR 帧（`capture::srgb_to_linear`）都是本公式的 LUT/逐像素实现；
/// **压暗系数**（`core::display::dim_keep_linear`）也直接调用本函数，
/// 不复制公式（防双端漂移）。
pub fn eotf_srgb(code: f32) -> f32 {
    let code = if code.is_finite() {
        code.clamp(0.0, 1.0)
    } else if code > 0.0 {
        1.0
    } else {
        0.0
    };
    if code <= 0.04045 {
        code / 12.92
    } else {
        ((code + 0.055) / 1.055).powf(2.4)
    }
}

/// snapshot 8bit 版）；peak 为码值上限（255 或 65535）。与 oetf_srgb 同一实现。
fn oetf_code(lin: f32, peak: f32) -> u32 {
    (oetf_srgb(lin) * peak).round() as u32
}

/// 线性 SDR FP16 → RGBA8 码值（行块并行；alpha 经 f16 量化四舍五入 0/255）。
fn convert_to_png8(src: &[half::f16], lut: &[u8], dst: &mut [u8], w: usize, h: usize) {
    let threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4))
    .clamp(1, 8);
    let chunk = h.div_ceil(threads);
    std::thread::scope(|s| {
        for (row_block, dst_part) in (0..h).step_by(chunk).zip(dst.chunks_mut(chunk * w * 4)) {
            s.spawn(move || {
                for (i, row) in (row_block..(row_block + chunk).min(h)).enumerate() {
                    let s = row * w * 4;
                    let d = i * w * 4;
                    for col in 0..w {
                        let p = s + col * 4;
                        let q = d + col * 4;
                        dst_part[q] = lut[src[p].to_bits() as usize]; // R
                        dst_part[q + 1] = lut[src[p + 1].to_bits() as usize]; // G
                        dst_part[q + 2] = lut[src[p + 2].to_bits() as usize]; // B
                        dst_part[q + 3] =
                            (src[p + 3].to_f32().clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
            });
        }
    });
}

/// 线性 SDR FP16 → RGBA16 码值（行块并行；PNG 16-bit 大端字节序，每通道 2 字节）。
fn convert_to_png16(src: &[half::f16], lut: &[u16], dst: &mut [u8], w: usize, h: usize) {
    let threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4))
    .clamp(1, 8);
    let chunk = h.div_ceil(threads);
    std::thread::scope(|s| {
        for (row_block, dst_part) in (0..h).step_by(chunk).zip(dst.chunks_mut(chunk * w * 8)) {
            s.spawn(move || {
                for (i, row) in (row_block..(row_block + chunk).min(h)).enumerate() {
                    let s = row * w * 4;
                    let d = i * w * 8;
                    for col in 0..w {
                        let p = s + col * 4;
                        let q = d + col * 8;
                        // 源通道 k=0,1,2（R/G/B）→ 目标 qk=q/q+2/q+4（PNG 大端 2 字节/通道）
                        for (k, qk) in [0usize, 1, 2].into_iter().zip([q, q + 2, q + 4]) {
                            dst_part[qk..qk + 2]
                                .copy_from_slice(&lut[src[p + k].to_bits() as usize].to_be_bytes());
                        }
                        let a = (src[p + 3].to_f32().clamp(0.0, 1.0) * 65535.0).round() as u16;
                        dst_part[q + 6..q + 8].copy_from_slice(&a.to_be_bytes());
                    }
                }
            });
        }
    });
}

/// JXR 编码（保存管线 HDR 底片，C4）：线性 scRGB FP16（crop_region_raw 输出，
/// 原始域无损语义）→ WIC WMP 容器编码为**内存字节**（命令层决定文件路径）。
/// 像素格式策略（POC jxr.rs 实证）：首选 64bppRGBAHalf（与捕获数据同格式），
/// 编码器拒绝时回退 128bppRGBAFloat（f16→f32 提升）。
pub fn encode_jxr(data: &[half::f16], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let r = encode_jxr_inner(data, w, h);
    r.map_err(|e| {
        crate::nlog!("[encode][jxr] {w}x{h} 编码失败: {e}");
        e
    })
}

fn encode_jxr_inner(data: &[half::f16], w: u32, h: u32) -> Result<Vec<u8>, String> {
    // f16 为 u16 的透明包装，可直接按字节视图写出（小端平台；POC 同手法）
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    match jxr_encode_once(
        w,
        h,
        bytes,
        w as usize * 8,
        GUID_WICPixelFormat64bppRGBAHalf,
    ) {
        Ok(v) => Ok(v),
        Err(e) => {
            // 回退必须可观测（编码层契约）：f16 → f32 提升后整链路重试
            crate::nlog!("[encode][jxr] 64bppRGBAHalf 编码失败（{e}），回退 128bppRGBAFloat");
            let f32s: Vec<f32> = data.iter().map(|v| v.to_f32()).collect();
            let bytes: &[u8] =
                unsafe { std::slice::from_raw_parts(f32s.as_ptr() as *const u8, f32s.len() * 4) };
            jxr_encode_once(
                w,
                h,
                bytes,
                w as usize * 16,
                GUID_WICPixelFormat128bppRGBAFloat,
            )
        }
    }
}

/// WIC JXR 编码单次尝试（内存流版；POC encode_wic_jxr 为文件流，保存管线需字节）。
/// SetPixelFormat 后校验格式：编码器拒绝会改写 GUID，此时整链路重建重试（POC 同
/// 语义——编码器状态已不可复用）。
fn jxr_encode_once(
    w: u32,
    h: u32,
    bytes: &[u8],
    stride: usize,
    mut format: windows::core::GUID,
) -> Result<Vec<u8>, String> {
    unsafe {
        // 可能在未初始化 COM 的工作线程调用（tauri 线程池）；已初始化返回
        // ALREADY_INITIALIZED/CHANGED_MODE，均忽略（wic_jpeg 同口径）。
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance WIC: {e:?}"))?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatWmp, std::ptr::null())
            .map_err(|e| format!("CreateEncoder WMP(JXR): {e:?}"))?;
        // 缓冲预留：JXR 无损编码输出通常小于原始数据，按 2 倍预留 + 64KB 余量
        // 足够不越界（WIC 内存流不自动扩容，越界 = 编码失败）
        let buf = vec![0u8; bytes.len().saturating_mul(2).max(65536) + 65536];
        let stream = factory
            .CreateStream()
            .map_err(|e| format!("CreateStream: {e:?}"))?;
        stream
            .InitializeFromMemory(&buf)
            .map_err(|e| format!("InitializeFromMemory: {e:?}"))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| format!("encoder.Initialize: {e:?}"))?;
        let mut frame = None;
        let mut opts = None;
        encoder
            .CreateNewFrame(&mut frame, &mut opts)
            .map_err(|e| format!("CreateNewFrame: {e:?}"))?;
        let frame = frame.ok_or_else(|| "WIC CreateNewFrame 未返回帧".to_string())?;
        frame
            .Initialize(opts.as_ref())
            .map_err(|e| format!("frame.Initialize: {e:?}"))?;
        frame.SetSize(w, h).map_err(|e| format!("SetSize: {e:?}"))?;
        frame
            .SetPixelFormat(&mut format)
            .map_err(|e| format!("SetPixelFormat: {e:?}"))?;
        if format != GUID_WICPixelFormat64bppRGBAHalf
            && format != GUID_WICPixelFormat128bppRGBAFloat
        {
            return Err(format!("JXR 编码器拒绝目标像素格式（改为 {format:?}）"));
        }
        frame
            .WritePixels(h, stride as u32, bytes)
            .map_err(|e| format!("WritePixels: {e:?}"))?;
        frame.Commit().map_err(|e| format!("frame.Commit: {e:?}"))?;
        encoder
            .Commit()
            .map_err(|e| format!("encoder.Commit: {e:?}"))?;
        // 从流中取回编码结果（Stat 取长度 → 回卷 → 一次读出；wic_jpeg 同口径）
        let mut stat = STATSTG::default();
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .map_err(|e| format!("stream.Stat: {e:?}"))?;
        let len = stat.cbSize as usize;
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(|e| format!("stream.Seek: {e:?}"))?;
        let mut out = vec![0u8; len];
        let mut nread = 0u32;
        stream
            .Read(
                out.as_mut_ptr() as *mut core::ffi::c_void,
                len as u32,
                Some(&mut nread),
            )
            .ok()
            .map_err(|e| format!("IStream::Read: {e:?}"))?;
        out.truncate(nread as usize);
        Ok(out)
    }
}


// ==================== TIFF 编码（批10，2026-10-07） ====================
// TIFF 仅 HDR 存档（tiff crate 0.11，image-rs 系纯 Rust；default-features 只留
// deflate=flate2→miniz_oxide，零 C 依赖树）：scRGB IEEEFP（f32=RGB32Float 内置 /
// f16=自定义 RGB16Float——crate 无 f16 浮点 colortype，经开放 trait
// ColorType+TiffValue 自行实现，真实 16-bit IEEEFP 样本）；跨平台 HDR 交换/编辑
// （Photoshop/Affinity/DaVinci/Krita）。压缩 Deflate Balanced（速度/体积折中）；
// Predictor 恒 None（浮点不支持 Horizontal）。
// **不嵌 ICC**（2026-10-07 裁定）：scene-referred 线性数据（1.0=SDR 白，>1.0 高光
// 合法）嵌 display-referred ICC（语义域 0~1）会触发查看器 ICC 转换路径
// （relative colorimetric + BPC 把 >1.0 高光裁到色域边界）→ 色彩爆炸。与 JXR/EXR
// 同语义：纯 scene-linear scRGB 数值直存，查看器线性直读 + 自身视图转换 = HDR
// 原生色彩（浮点 TIFF 默认 scRGB 是跨软件行业共识）。另写 ImageDescription tag
// 人读语义标注（无 ICC 时部分软件提示「缺少配置文件」——EXR 同款，可接受）。
// SDR 导出不走 TIFF（PNG 16-bit 已覆盖调色需求，2026-10-07 裁定砍掉 SDR TIFF）。

/// 补丁：tiff crate 的 [u8] TiffValue 字段类型为 BYTE(1)，而 ImageDescription
/// tag（270）按 TIFF 6.0 规范要求 ASCII(2)——编码完成后把 IFD 目录项中该 tag
/// 的 type 字段改写（仅 2 字节，不动值区/偏移，无副作用）。
fn patch_tiff_tag_type(out: &mut [u8], tag: u16, ty: u8) {
    if out.len() < 8 {
        return;
    }
    let ifd = u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize;
    if ifd + 2 > out.len() {
        return;
    }
    let n = u16::from_le_bytes(out[ifd..ifd + 2].try_into().unwrap()) as usize;
    for i in 0..n {
        let o = ifd + 2 + i * 12;
        if o + 4 > out.len() {
            return;
        }
        if u16::from_le_bytes(out[o..o + 2].try_into().unwrap()) == tag {
            out[o + 2] = ty;
            out[o + 3] = 0;
            return;
        }
    }
}

/// 自定义 TIFF colortype：IEEEFP 16-bit（half 半精度浮点）三通道。tiff crate
/// 内置 colortype 无 f16 浮点变体（RGB32Float/RGB64Float 为 f32/f64）；f16 经
/// 开放 trait 自行实现——Inner 用 u16（f16 位模式的字节视图：half 为 u16 透明
/// 包装、2 字节无填充，零拷贝 cast，[u16] 已内置 TiffValue，无孤儿规则问题），
/// SampleFormat=IEEEFP + BitsPerSample=16 使样本被查看器按半精度浮点读取——
/// 文件字节与真实 IEEEFP16 完全一致（同一 2 字节位模式、同一小端序）。
struct Rgb16FloatColortype;

impl tiff::encoder::colortype::ColorType for Rgb16FloatColortype {
    type Inner = u16;
    const TIFF_VALUE: tiff::tags::PhotometricInterpretation =
        tiff::tags::PhotometricInterpretation::RGB;
    const BITS_PER_SAMPLE: &'static [u16] = &[16, 16, 16];
    const SAMPLE_FORMAT: &'static [tiff::tags::SampleFormat] =
        &[tiff::tags::SampleFormat::IEEEFP; 3];

    fn horizontal_predict(_: &[Self::Inner], _: &mut Vec<Self::Inner>) {
        unreachable!("浮点样本禁用 Horizontal 预测（Predictor 恒 None）")
    }
}

/// TIFF 写入公共尾段：任意 colortype 样本 → Deflate 压缩 TIFF 内存字节。
/// desc：可选 ImageDescription 人读语义标注（tag 270，类型补丁为 ASCII）。
/// 不嵌 ICC（2026-10-07 裁定，见模块注释）——scene-linear 数值直存。
fn encode_tiff_write<C: tiff::encoder::colortype::ColorType>(
    data: &[C::Inner],
    w: u32,
    h: u32,
    desc: Option<&str>,
) -> Result<Vec<u8>, String>
where
    [C::Inner]: tiff::encoder::TiffValue,
{
    let mut out = Vec::new();
    {
        let mut enc = tiff::encoder::TiffEncoder::new(std::io::Cursor::new(&mut out))
            .map_err(|e| e.to_string())?;
        // Balanced→Fast（2026-10-29 分段打点裁决）：连拍 HDR 帧 31MB f16 样本的
        // 单线程 Balanced deflate 实测 ~660ms，是构建段唯一长杆（PNG 路径仅 ~250ms，
        // 写盘 33ms）。Fast（level 1）与 PNG 侧 Compression::Fast 同口径——体积小幅
        // 上涨换吞吐，全 TIFF 出口（普通/连拍）统一单口径不分叉。
        enc = enc.with_compression(tiff::encoder::Compression::Deflate(
            tiff::encoder::compression::DeflateLevel::Fast,
        ));
        let mut img = enc.new_image::<C>(w, h).map_err(|e| e.to_string())?;
        if let Some(desc) = desc {
            // TIFF 6.0：ASCII 值须以 \0 结尾、count 含终止符（严格合规；
            // 此前写 desc.as_bytes() 无尾零，多数查看器容忍但不规范）。
            let mut bytes = desc.as_bytes().to_vec();
            bytes.push(0);
            img.encoder()
                .write_tag(tiff::tags::Tag::ImageDescription, &bytes[..])
                .map_err(|e| e.to_string())?;
        }
        img.write_data(data).map_err(|e| e.to_string())?;
    }
    if desc.is_some() {
        patch_tiff_tag_type(&mut out, 270, 2);
    }
    Ok(out)
}


/// HDR TIFF 编码（批10）：输入 RGBA 4 通道 FP16 线性 scRGB 底片（与 JXR
/// 同源，不经色调映射；提取 RGB 后编码）→ IEEEFP 浮点 TIFF（f32 默认 /
/// f16 半体积）。**不嵌 ICC**（2026-10-07 裁定，见模块注释）：scene-linear
/// scRGB 数值直存，查看器线性直读 + 自身视图转换 = HDR 原生色彩。
/// 失败必带日志。
pub fn encode_tiff_hdr(
    data: &[half::f16],
    w: u32,
    h: u32,
    depth: crate::core::config::TiffDepth,
) -> Result<Vec<u8>, String> {
    let r = (|| {
        let (pw, ph) = (w as usize, h as usize);
        if data.len() != pw * ph * 4 {
            return Err(format!(
                "输入数据长度 {} 与 {pw}x{ph} 不匹配（RGBA）",
                data.len()
            ));
        }
        // 人读语义标注（无 ICC 时供查看器/用户识别色彩空间与线性语义）；
        // 位深按实编码值标注（2026-10-09 题注 32-bit 修正：f16 文件此前
        // 误写 f32 语义，Lightroom 打开正常但元数据误导）
        let desc = match depth {
            crate::core::config::TiffDepth::F32 => {
                "scRGB linear scene-referred float (sRGB primaries, D65); open in 32-bit/linear light"
            }
            crate::core::config::TiffDepth::F16 => {
                "scRGB linear scene-referred half float (sRGB primaries, D65); open in 16-bit float/linear light"
            }
        };
        match depth {
            crate::core::config::TiffDepth::F32 => {
                // RGBA → RGB 提取 + f16 → f32 提升（RGB32Float 内置 colortype）
                let f32data: Vec<f32> = data
                    .chunks_exact(4)
                    .flat_map(|p| [p[0].to_f32(), p[1].to_f32(), p[2].to_f32()])
                    .collect();
                encode_tiff_write::<tiff::encoder::colortype::RGB32Float>(
                    &f32data, w, h, Some(desc),
                )
            }
            crate::core::config::TiffDepth::F16 => {
                // RGBA → RGB 提取后零拷贝 cast：half 为 u16 透明包装，位模式
                // 字节视图（小端）
                let rgb: Vec<half::f16> =
                    data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
                let bits: &[u16] = unsafe {
                    std::slice::from_raw_parts(rgb.as_ptr() as *const u16, rgb.len())
                };
                encode_tiff_write::<Rgb16FloatColortype>(bits, w, h, Some(desc))
            }
        }
    })();
    r.map_err(|e| {
        crate::nlog!("[encode][tiff] HDR {w}x{h} IEEEFP 编码失败: {e}");
        e
    })
}

/// 绝对兜底（连拍 §2）：**流式无压缩浮点 TIFF** 写入——全案唯一编码层兜底新代码，
/// 独立于 tiff crate（正常 `encode_tiff_hdr` 在内存压力下 build 整帧 Vec 崩溃时仍
/// 可存活：只单行缓冲临时分配，零整帧额外分配）。schema 对照 `encode_tiff_hdr`
/// (F16 路径 Rgb16FloatColortype)：TIFF6 小端单 strip，`BitsPerSample=16 :
/// SampleFormat=3(IEEEFP) : Compression=1(无压缩) : PhotometricInterpretation=RGB
/// (chunky 三通道)`，**不嵌 ICC**（scRGB 线性直存，2026-10-07 裁定）。
/// 输入 RGBA FP16（连拍池槽内存，len=w*h*4）→ 逐行丢 alpha 出 RGB，`write_all`
/// 分段落盘（dst 泛型：File / Vec<u8> 均可）。ImageDescription 与 encode_tiff_hdr
/// f16 题注同文案（查看器识别 scene-linear 语义）。
/// 兜底文件**无视 gate_outputs 恒写目标目录**（调用方职责）；已知局限入日志：
/// 兜底帧若为全黑瞬态帧（授权竞态），保底的是原始数据而非画面正确性。
pub fn write_tiff_uncompressed_streaming(
    rgba: &[half::f16],
    w: u32,
    h: u32,
    dst: &mut impl std::io::Write,
) -> Result<(), String> {
    let npix = (w as usize) * (h as usize);
    if npix == 0 {
        return Err("TIFF 兜底：图像尺寸非法（0 面积）".to_string());
    }
    if rgba.len() != npix * 4 {
        return Err(format!(
            "TIFF 兜底：输入长度 {} 与 {w}x{h} RGBA 不匹配",
            rgba.len()
        ));
    }
    // 题注与 encode_tiff_hdr f16 路径同文案（无 ICC 时供查看器/用户识别线性语义）
    const DESC: &str = "scRGB linear scene-referred half float (sRGB primaries, D65); open in 16-bit float/linear light";
    let mut desc_bytes = DESC.as_bytes().to_vec();
    desc_bytes.push(0); // TIFF 6.0：ASCII 值以 \0 结尾、count 含终止符
    let desc_len = desc_bytes.len() as u32;

    // 布局偏移全部提前算死（无压缩单 strip，尺寸确定）：header 后紧接 IFD，
    // IFD 后依序 BitsPerSample[3]/SampleFormat[3]/ImageDescription，再无缝接 strip 像素。
    const N_ENTRIES: usize = 12;
    const IFD_START: u32 = 8;
    const IFD_BYTES: u32 = 2 + (N_ENTRIES as u32) * 12 + 4; // count(2)+目录项+next_ifd(4)=150
    let off_bits = IFD_START + IFD_BYTES; // BitsPerSample 数组 [16,16,16]（6 字节）
    let off_fmt = off_bits + 6; // SampleFormat 数组 [3,3,3]（6 字节）
    let off_desc = off_fmt + 6; // ImageDescription ASCII
    let data_start = off_desc + desc_len; // strip 像素数据（行尾直落，零间隙）
    let strip_bytes = (npix * 3 * 2) as u32; // RGB，每样本 2 字节

    let mut head: Vec<u8> = Vec::with_capacity(data_start as usize);
    // 头：II + 42 + IFD 偏移（全小端）
    head.extend_from_slice(b"II");
    head.extend_from_slice(&42u16.to_le_bytes());
    head.extend_from_slice(&IFD_START.to_le_bytes());
    head.extend_from_slice(&(N_ENTRIES as u16).to_le_bytes());
    // 目录项 (tag, type, count, value_or_offset)——type：2=ASCII 3=SHORT 4=LONG；tag 严格升序
    let entries: [(u16, u16, u32, u32); N_ENTRIES] = [
        (256, 4, 1, w),               // ImageWidth LONG
        (257, 4, 1, h),               // ImageLength LONG
        (258, 3, 3, off_bits),        // BitsPerSample SHORT[3] → 外联
        (259, 3, 1, 1),               // Compression=1（无压缩）
        (262, 3, 1, 2),               // PhotometricInterpretation=RGB
        (270, 2, desc_len, off_desc), // ImageDescription ASCII → 外联
        (273, 4, 1, data_start),      // StripOffsets
        (277, 3, 1, 3),               // SamplesPerPixel=3
        (278, 4, 1, h),               // RowsPerStrip（LONG，整图单 strip）
        (279, 4, 1, strip_bytes),     // StripByteCounts
        (284, 3, 1, 1),               // PlanarConfiguration=Chunky
        (339, 3, 3, off_fmt),         // SampleFormat SHORT[3]=IEEEFP(3) → 外联
    ];
    for (tag, ty, count, val) in entries {
        head.extend_from_slice(&tag.to_le_bytes());
        head.extend_from_slice(&ty.to_le_bytes());
        head.extend_from_slice(&count.to_le_bytes());
        head.extend_from_slice(&val.to_le_bytes());
    }
    head.extend_from_slice(&0u32.to_le_bytes()); // next IFD=0（单 IFD）
    // 外联值区（写入顺序严格对齐提前算死的偏移）
    debug_assert_eq!(head.len() as u32, off_bits);
    for _ in 0..3 {
        head.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample
    }
    debug_assert_eq!(head.len() as u32, off_fmt);
    for _ in 0..3 {
        head.extend_from_slice(&3u16.to_le_bytes()); // SampleFormat=IEEEFP
    }
    debug_assert_eq!(head.len() as u32, off_desc);
    head.extend_from_slice(&desc_bytes);
    debug_assert_eq!(head.len() as u32, data_start);

    dst.write_all(&head).map_err(|e| format!("TIFF 兜底写头失败: {e}"))?;
    // 逐行流式落盘：RGBA → 丢 alpha → RGB（单行缓冲复用，零整帧额外分配）
    let ww = w as usize;
    let mut row_buf = vec![0u8; ww * 3 * 2];
    for y in 0..h as usize {
        let base = y * ww * 4;
        for x in 0..ww {
            let p = base + x * 4;
            let o = x * 6;
            row_buf[o..o + 2].copy_from_slice(&rgba[p].to_bits().to_le_bytes());
            row_buf[o + 2..o + 4].copy_from_slice(&rgba[p + 1].to_bits().to_le_bytes());
            row_buf[o + 4..o + 6].copy_from_slice(&rgba[p + 2].to_bits().to_le_bytes());
        }
        dst.write_all(&row_buf)
            .map_err(|e| format!("TIFF 兜底写第 {y} 行失败: {e}"))?;
    }
    dst.flush().map_err(|e| format!("TIFF 兜底 flush 失败: {e}"))?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    /// TIFF HDR 不嵌 ICC（scene-linear 语义）；ImageDescription 走 ASCII 类型。
    #[test]
    fn jxr_hdr_f16_magic_and_payload() {
        // JXR 导出冒烟：合成 64×64 FP16 scRGB（含 >1 高光与负值），验证文件魔数与体积。
        let (w, h) = (64usize, 64usize);
        let mut data = vec![half::f16::from_f32(0.5); w * h * 4];
        for i in 0..(w * h) {
            data[i * 4] = half::f16::from_f32(2.5);
            data[i * 4 + 1] = half::f16::from_f32(0.0);
            data[i * 4 + 2] = half::f16::from_f32(-0.25);
            data[i * 4 + 3] = half::f16::from_f32(1.0);
        }
        let out = encode_jxr(&data, w as u32, h as u32).expect("JXR 编码失败");
        assert!(out.len() > 64, "JXR 过小: {}", out.len());
        assert_eq!(&out[0..4], b"II\xBC\x01", "JXR 魔数不符: {:02X?}", &out[0..4]);
    }

    #[test]
    fn tiff_hdr_no_icc_tag_and_desc_ascii() {
        let data = vec![half::f16::from_f32(0.5); 4 * 4 * 4];
        let out =
            encode_tiff_hdr(&data, 4, 4, crate::core::config::TiffDepth::F32).unwrap();
        // 小端 TIFF：扫描 IFD 目录项——不得出现 tag 34675（ICCProfile）；
        // tag 270（ImageDescription）type 须为 ASCII(2)
        let ifd = u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(out[ifd..ifd + 2].try_into().unwrap()) as usize;
        let mut icc = None;
        let mut desc_type = None;
        for i in 0..n {
            let o = ifd + 2 + i * 12;
            let tag = u16::from_le_bytes(out[o..o + 2].try_into().unwrap());
            let ty = u16::from_le_bytes(out[o + 2..o + 4].try_into().unwrap());
            if tag == 34675 {
                icc = Some(ty);
            }
            if tag == 270 {
                desc_type = Some(ty);
            }
        }
        assert_eq!(icc, None, "HDR TIFF 不得嵌入 ICC profile（tag 34675）");
        assert_eq!(desc_type, Some(2), "ImageDescription（tag 270）type 须为 ASCII(2)");
    }

    /// f16 题注位深标注（2026-10-09 修正）：f16 文件 ImageDescription 须写
    /// 16-bit float 语义，不得残留 f32 的 32-bit 文案（题注误导用户/查看器）。
    #[test]
    fn tiff_hdr_f16_desc_bits_label() {
        let data = vec![half::f16::from_f32(0.5); 4 * 4 * 4];
        let out = encode_tiff_hdr(&data, 4, 4, crate::core::config::TiffDepth::F16).unwrap();
        let hay = String::from_utf8_lossy(&out);
        assert!(hay.contains("16-bit float"), "f16 题注应标 16-bit float");
        assert!(!hay.contains("32-bit"), "f16 题注不得残留 32-bit");
    }

    /// HDR TIFF f32 往返：已知渐变色板 → 编码 → tiff crate 解码 → 像素级比对
    /// （防条带切片/偏移/压缩布局错误；「重复/斑点」类缺陷在此暴露）。
    #[test]
    fn tiff_hdr_f32_pixel_roundtrip() {
        let (w, h) = (64usize, 64usize);
        let mut data = vec![half::f16::ONE; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                data[px * 4] = half::f16::from_f32(x as f32 / (w - 1) as f32);
                data[px * 4 + 1] = half::f16::from_f32(y as f32 / (h - 1) as f32);
                data[px * 4 + 2] = half::f16::from_f32(0.5);
            }
        }
        let out = encode_tiff_hdr(
            &data, w as u32, h as u32, crate::core::config::TiffDepth::F32,
        )
        .unwrap();
        let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(&out)).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (64, 64));
        let tiff::decoder::DecodingResult::F32(v) = dec.read_image().unwrap() else {
            panic!("解码类型应为 F32");
        };
        assert_eq!(v.len(), w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                assert!(
                    (v[px * 3] - x as f32 / 63.0).abs() < 1e-3,
                    "({x},{y}) R 期望 {} 实得 {}",
                    x as f32 / 63.0,
                    v[px * 3]
                );
                assert!((v[px * 3 + 1] - y as f32 / 63.0).abs() < 1e-3);
                assert!((v[px * 3 + 2] - 0.5).abs() < 1e-3);
            }
        }
    }

    /// HDR TIFF f16 往返：同 f32 用例（半精度容差放宽到 1e-2，f16 精度 ~1/2048）。
    #[test]
    fn tiff_hdr_f16_pixel_roundtrip() {
        let (w, h) = (64usize, 64usize);
        let mut data = vec![half::f16::ONE; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                data[px * 4] = half::f16::from_f32(x as f32 / (w - 1) as f32);
                data[px * 4 + 1] = half::f16::from_f32(y as f32 / (h - 1) as f32);
                data[px * 4 + 2] = half::f16::from_f32(0.5);
            }
        }
        let out = encode_tiff_hdr(
            &data, w as u32, h as u32, crate::core::config::TiffDepth::F16,
        )
        .unwrap();
        let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(&out)).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (64, 64));
        let tiff::decoder::DecodingResult::F16(v) = dec.read_image().unwrap() else {
            panic!("解码类型应为 F16");
        };
        assert_eq!(v.len(), w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                assert!((v[px * 3].to_f32() - x as f32 / 63.0).abs() < 1e-2);
                assert!((v[px * 3 + 1].to_f32() - y as f32 / 63.0).abs() < 1e-2);
                assert!((v[px * 3 + 2].to_f32() - 0.5).abs() < 1e-2);
            }
        }
    }

    /// 流式无压缩兜底 TIFF：① IFD schema 手解断言（BitsPerSample=16/SampleFormat=3/
    /// Compression=1/PhotometricInterpretation=RGB/SamplesPerPixel=3/PlanarConfiguration=1/
    /// StripByteCounts，且无 ICC tag 34675——与 encode_tiff_hdr 同 schema）；② tiff
    /// crate 解码互读（F16）逐像素比对（丢 alpha 正确、行主序无错位）。
    #[test]
    fn tiff_streaming_fallback_schema_and_decoder_roundtrip() {
        let (w, h) = (3usize, 2usize);
        // 已知 RGBA 图：像素 (x,y) → R=(x+1)/10, G=(y+2)/10, B=0.5, A=1（alpha 应被丢）
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                rgba.push(half::f16::from_f32((x as f32 + 1.0) / 10.0));
                rgba.push(half::f16::from_f32((y as f32 + 2.0) / 10.0));
                rgba.push(half::f16::from_f32(0.5));
                rgba.push(half::f16::from_f32(1.0));
            }
        }
        let mut out = Vec::new();
        write_tiff_uncompressed_streaming(&rgba, w as u32, h as u32, &mut out).unwrap();

        // ① TIFF6 小端头 + IFD 手解
        assert_eq!(&out[0..2], b"II");
        assert_eq!(u16::from_le_bytes(out[2..4].try_into().unwrap()), 42);
        let ifd = u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize;
        assert_eq!(ifd, 8);
        let n = u16::from_le_bytes(out[ifd..ifd + 2].try_into().unwrap()) as usize;
        let find = |tag: u16| -> Option<(u16, u32, u32)> {
            for i in 0..n {
                let o = ifd + 2 + i * 12;
                if u16::from_le_bytes(out[o..o + 2].try_into().unwrap()) == tag {
                    let ty = u16::from_le_bytes(out[o + 2..o + 4].try_into().unwrap());
                    let cnt = u32::from_le_bytes(out[o + 4..o + 8].try_into().unwrap());
                    let val = u32::from_le_bytes(out[o + 8..o + 12].try_into().unwrap());
                    return Some((ty, cnt, val));
                }
            }
            None
        };
        assert_eq!(find(256).unwrap().2, w as u32, "ImageWidth");
        assert_eq!(find(257).unwrap().2, h as u32, "ImageLength");
        assert_eq!(find(259).unwrap().2, 1, "Compression=无压缩");
        assert_eq!(find(262).unwrap().2, 2, "PhotometricInterpretation=RGB");
        assert_eq!(find(277).unwrap().2, 3, "SamplesPerPixel=3");
        assert_eq!(find(284).unwrap().2, 1, "PlanarConfiguration=Chunky");
        assert_eq!(find(279).unwrap().2, (w * h * 3 * 2) as u32, "StripByteCounts");
        assert!(find(34675).is_none(), "兜底 TIFF 不得嵌 ICC（tag 34675）");
        // BitsPerSample/SampleFormat 外联数组值
        let off_bits = find(258).unwrap().2 as usize;
        for i in 0..3 {
            assert_eq!(u16::from_le_bytes(out[off_bits + i * 2..][..2].try_into().unwrap()), 16);
        }
        let off_fmt = find(339).unwrap().2 as usize;
        for i in 0..3 {
            assert_eq!(u16::from_le_bytes(out[off_fmt + i * 2..][..2].try_into().unwrap()), 3);
        }

        // ② tiff crate 解码互读（与 encode_tiff_hdr 输出同 IEEEFP16 语义）
        let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(&out)).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (w as u32, h as u32));
        let tiff::decoder::DecodingResult::F16(v) = dec.read_image().unwrap() else {
            panic!("兜底 TIFF 解码类型应为 F16");
        };
        assert_eq!(v.len(), w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let p = y * w + x;
                assert!((v[p * 3].to_f32() - (x as f32 + 1.0) / 10.0).abs() < 1e-3, "R({x},{y})");
                assert!((v[p * 3 + 1].to_f32() - (y as f32 + 2.0) / 10.0).abs() < 1e-3, "G({x},{y})");
                assert!((v[p * 3 + 2].to_f32() - 0.5).abs() < 1e-3, "B({x},{y})");
            }
        }
    }

    /// 多 strip 往返：高度迫使 crate 按 1MB/strip 分条（用户文件 16 strips），
    /// 验证 StripOffsets/StripByteCounts 数组与各条带数据布局。
    #[test]
    fn tiff_hdr_multi_strip_roundtrip() {
        let (w, h) = (128usize, 3000usize);
        let mut data = vec![half::f16::from_f32(0.5); w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                data[px * 4] = half::f16::from_f32((x % 64) as f32 / 63.0);
                data[px * 4 + 1] = half::f16::from_f32((y % 64) as f32 / 63.0);
                data[px * 4 + 2] = half::f16::from_f32(0.25);
            }
        }
        let out = encode_tiff_hdr(
            &data, w as u32, h as u32, crate::core::config::TiffDepth::F32,
        )
        .unwrap();
        // 条带数断言：rows_per_strip = ceil(1MB / 行字节)，多 strip 必须 > 1
        let ifd = u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(out[ifd..ifd + 2].try_into().unwrap()) as usize;
        let mut rps = None;
        for i in 0..n {
            let o = ifd + 2 + i * 12;
            if u16::from_le_bytes(out[o..o + 2].try_into().unwrap()) == 278 {
                rps = Some(u32::from_le_bytes(out[o + 8..o + 12].try_into().unwrap()));
            }
        }
        let rps = rps.unwrap() as usize;
        assert!(rps < h, "RowsPerStrip={rps} 未分多条");
        let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(&out)).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (128, 3000));
        let tiff::decoder::DecodingResult::F32(v) = dec.read_image().unwrap() else {
            panic!("解码类型应为 F32");
        };
        assert_eq!(v.len(), w * h * 3);
        // 首行/条带边界行/末行抽检（边界 = 条带切换处，错位在此最易暴露）
        for y in [0, rps - 1, rps, h - 1] {
            let x = y % 37;
            let px = y * w + x;
            assert!(
                (v[px * 3] - (x % 64) as f32 / 63.0).abs() < 1e-3,
                "({x},{y}) R 期望 {} 实得 {}",
                (x % 64) as f32 / 63.0,
                v[px * 3]
            );
            assert!((v[px * 3 + 1] - (y % 64) as f32 / 63.0).abs() < 1e-3);
            assert!((v[px * 3 + 2] - 0.25).abs() < 1e-3);
        }
    }


    /// HDR 高光往返（>1.0 与负通道）：scRGB 线性底片亮部 >1.0、饱和亮色
    /// 通道可为负——此前 f32/f16 往返仅覆盖 0~1，此用例从字节层证明高光
    /// 数据编码正确（与查看器无关：PS-Windows 不支持 HDR 显示会偏紫，属 PS
    /// 产品限制）。样本均取 f16 可精确表示值 → f16→f32 提升无损，容差 1e-4。
    #[test]
    fn tiff_hdr_f32_highlight_over_one_and_negative_roundtrip() {
        const S: [f32; 8] = [0.0, 1.0, 1.5, 4.0, 8.0, 14.5, -0.25, -1.5];
        let (w, h) = (8usize, 2usize);
        let mut data = vec![half::f16::ZERO; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                let i = (x + y) % S.len();
                data[px * 4] = half::f16::from_f32(S[i]);
                data[px * 4 + 1] = half::f16::from_f32(S[(i + 1) % S.len()]);
                data[px * 4 + 2] = half::f16::from_f32(S[(i + 2) % S.len()]);
                data[px * 4 + 3] = half::f16::ONE; // alpha，提取时丢弃
            }
        }
        let out = encode_tiff_hdr(
            &data, w as u32, h as u32, crate::core::config::TiffDepth::F32,
        )
        .unwrap();
        let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(&out)).unwrap();
        let tiff::decoder::DecodingResult::F32(v) = dec.read_image().unwrap() else {
            panic!("解码类型应为 F32");
        };
        assert_eq!(v.len(), w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                let i = (x + y) % S.len();
                for (c, exp) in [
                    (0usize, S[i]),
                    (1, S[(i + 1) % S.len()]),
                    (2, S[(i + 2) % S.len()]),
                ] {
                    assert!(
                        (v[px * 3 + c] - exp).abs() < 1e-4,
                        "({x},{y}) ch{c} 期望 {exp} 实得 {}",
                        v[px * 3 + c]
                    );
                }
            }
        }
    }

    /// 同上用例的 f16 路径：样本均为 f16 精确值，零拷贝 cast 后应逐位还原。
    #[test]
    fn tiff_hdr_f16_highlight_over_one_and_negative_roundtrip() {
        const S: [f32; 8] = [0.0, 1.0, 1.5, 4.0, 8.0, 14.5, -0.25, -1.5];
        let (w, h) = (8usize, 2usize);
        let mut data = vec![half::f16::ZERO; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                let i = (x + y) % S.len();
                data[px * 4] = half::f16::from_f32(S[i]);
                data[px * 4 + 1] = half::f16::from_f32(S[(i + 1) % S.len()]);
                data[px * 4 + 2] = half::f16::from_f32(S[(i + 2) % S.len()]);
                data[px * 4 + 3] = half::f16::ONE;
            }
        }
        let out = encode_tiff_hdr(
            &data, w as u32, h as u32, crate::core::config::TiffDepth::F16,
        )
        .unwrap();
        let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(&out)).unwrap();
        let tiff::decoder::DecodingResult::F16(v) = dec.read_image().unwrap() else {
            panic!("解码类型应为 F16");
        };
        assert_eq!(v.len(), w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let px = y * w + x;
                let i = (x + y) % S.len();
                for (c, exp) in [
                    (0usize, S[i]),
                    (1, S[(i + 1) % S.len()]),
                    (2, S[(i + 2) % S.len()]),
                ] {
                    assert!(
                        (v[px * 3 + c].to_f32() - exp).abs() < 1e-3,
                        "({x},{y}) ch{c} 期望 {exp} 实得 {}",
                        v[px * 3 + c].to_f32()
                    );
                }
            }
        }
    }

    /// 标注合成（8-bit 路径）：半透明混合/全透明不动/不透明替换三分支 + 通道序
    #[test]
    fn composite_annotation_bgra8_blends_alpha() {
        let mut bgra = vec![0u8; 16];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 255, 255]); // BGRA 纯红底图
        }
        // 像素0 半透明红 / 像素1 全透明绿 / 像素2 不透明绿 / 像素3 半透明蓝
        let mut ann_bgra = vec![0u8; 16];
        ann_bgra[0..4].copy_from_slice(&[0, 0, 255, 128]);
        ann_bgra[4..8].copy_from_slice(&[0, 255, 0, 0]);
        ann_bgra[8..12].copy_from_slice(&[0, 255, 0, 255]);
        ann_bgra[12..16].copy_from_slice(&[255, 0, 0, 64]);
        let ann_png = png_encode_bgra8(&ann_bgra, 2, 2).unwrap();
        composite_annotation_bgra8(&mut bgra, 2, 2, &ann_png).unwrap();
        let px = |i: usize| &bgra[i * 4..i * 4 + 4];
        // 半透明红：底(0,0,255)×0.5 + 标注(0,0,255)×0.5 = (0,0,255)
        assert_eq!(px(0), &[0, 0, 255, 255]);
        // 全透明：底图不变
        assert_eq!(px(1), &[0, 0, 255, 255]);
        // 不透明：整体替换
        assert_eq!(px(2), &[0, 255, 0, 255]);
        // 半透明蓝：B=(0×191+255×64+127)/255=64；R=(255×191+0×64+127)/255=191
        assert_eq!(px(3), &[64, 0, 191, 255]);
    }

    /// 标注合成（16-bit 路径）：EOTF 转换 + 半透明混合与 8-bit 路径语义一致
    #[test]
    fn composite_annotation_linear_16bit_path() {
        let mut lin = vec![half::f16::from_f32(0.5); 4];
        let mut ann = vec![0u8; 4];
        ann.copy_from_slice(&[0, 0, 255, 255]); // 不透明纯红
        let png = png_encode_bgra8(&ann, 1, 1).unwrap();
        composite_annotation_linear(&mut lin, 1, 1, &png).unwrap();
        assert!(
            (lin[0].to_f32() - 1.0).abs() < 1e-3,
            "R 替换为标注红，实际 {}",
            lin[0]
        );
        assert!(lin[1].to_f32().abs() < 1e-3, "G 替换为标注 0");
        assert!(lin[2].to_f32().abs() < 1e-3, "B 替换为标注 0");
        assert!((lin[3].to_f32() - 0.5).abs() < 1e-3, "alpha 通道不参与混合");
        // 半透明灰（码值 128）：0.5×(1-128/255) + EOTF(128/255)×(128/255)
        let mut ann2 = vec![0u8; 4];
        ann2.copy_from_slice(&[128, 128, 128, 128]);
        let png2 = png_encode_bgra8(&ann2, 1, 1).unwrap();
        let mut lin2 = vec![half::f16::from_f32(0.5); 4];
        composite_annotation_linear(&mut lin2, 1, 1, &png2).unwrap();
        let eotf = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let expect = 0.5 * (1.0 - 128.0 / 255.0) + eotf(128.0 / 255.0) * (128.0 / 255.0);
        assert!(
            (lin2[0].to_f32() - expect).abs() < 0.005,
            "半透明灰混合，实际 {}",
            lin2[0]
        );
    }

    /// PNG 编码性能回归（dev profile O3 生效验证）：fdeflate 未优化构建比 WIC
    /// 慢 6x（实测 3.56s vs 0.58s），Cargo.toml 对 png/fdeflate 单独开 O3——
    /// 实测 dev O3 下 4K 编码 ~940ms（codegen-units=256 等 dev 固有劣化，
    /// 独立工程 dev 同 938ms 验证 O3 生效，历史实测）；release 104ms
    /// 才是产品路径，本测试仅防 dev 配置回退（未优化时 3.56s）。手动跑：
    /// `cargo test --lib png_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn png_bench_wic_vs_png() {
        let (w, h) = (3840u32, 2160u32);
        let mut bgra = vec![0u8; w as usize * h as usize * 4];
        let mut seed = 0x9E37_79B9u32;
        for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
            let x = i as u32 % w;
            let y = i as u32 / w;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = (seed >> 24) as u8;
            px[0] = (x as u8).wrapping_add(n); // B
            px[1] = (y as u8).wrapping_add(n); // G
            px[2] = 128u8.wrapping_add(n); // R
            px[3] = 255; // A
        }
        let t = std::time::Instant::now();
        let png = png_encode_bgra8(&bgra, w, h).unwrap();
        let t_png = t.elapsed();
        println!("png crate (dev O3): {t_png:?} ({} bytes)", png.len());
        println!(
            "参考: dev O3 ~940ms（codegen-units 256 固有劣化）；release 104ms；WIC 对照 580ms"
        );
    }

    /// BGRA8 编码 → WIC 独立解码往返：颜色必须逐像素一致（R/B 不得交换）。
    /// WIC 是用户查看图片的系统级解码器（浏览器/照片应用同源），独立于
    /// png crate——首次运行时揪出 BGRA 字节 + Rgba 声明导致的 R/B 交换。
    #[test]
    fn png_bgra8_wic_roundtrip_keeps_colors() {
        let bgra: Vec<u8> = vec![
            0, 0, 255, 255, // 纯红
            0, 255, 0, 255, // 纯绿
            255, 0, 0, 255, // 纯蓝
            255, 255, 255, 255, // 白
            10, 20, 30, 128, // 半透明混合色（B/G/R 各不同，逐字节校验）
        ];
        let png = png_encode_bgra8(&bgra, 5, 1).expect("BGRA8 编码失败");
        let (got, w, h) = decode_png_to_bgra8(&png).expect("WIC 解码失败");
        assert_eq!((w, h), (5, 1));
        assert_eq!(
            got, bgra,
            "WIC 解码像素必须与原始 BGRA 一致（R/B 交换即编码字节序错误）"
        );
    }

    /// 合成线性 SDR FP16 帧（RGBA，灰度 + 彩色渐变 + 末尾 2 个透明像素：形状外语义）
    fn test_frame(w: usize, h: usize) -> Vec<half::f16> {
        let mut px = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            for col in 0..w {
                if row == h - 1 && col >= w - 2 {
                    // 透明像素：alpha 0 且 RGB 0（裁剪层语义）
                    px.extend_from_slice(&[half::f16::ZERO; 4]);
                } else {
                    let v = col as f32 / w as f32;
                    px.push(half::f16::from_f32(v)); // R
                    px.push(half::f16::from_f32(v * 0.5)); // G
                    px.push(half::f16::from_f32(v * 0.25)); // B
                    px.push(half::f16::from_f32(1.0)); // A
                }
            }
        }
        px
    }

    /// OETF 16-bit 码值已知点：黑 0 / 线性段边界 / 半灰 / 白 65535（sRGB 解析期望）
    #[test]
    fn oetf_lut_16_known_values() {
        let lut = oetf_lut_u16_cached();
        let at = |v: f32| lut[half::f16::from_f32(v).to_bits() as usize];
        assert_eq!(at(0.0), 0);
        assert_eq!(at(1.0), 65535);
        assert_eq!(at(-1.0), 0); // 负分量钳 0
        assert_eq!(at(4.0), 65535); // 超白钳 1
                                    // 线性段边界：f16 量化后的实际线性值 × 12.92 × 65535（解析期望，含量化）
        let lin = half::f16::from_f32(0.0031308).to_f32();
        assert_eq!(at(0.0031308), (lin * 12.92 * 65535.0).round() as u16);
        // 半灰：sRGB OETF(0.5) ≈ 0.73536 → 0.73536×65535 ≈ 48192
        let want = (oetf_code(0.5, 65535.0)) as u16;
        assert_eq!(at(0.5), want);
        assert!((want as f32 / 65535.0 - 0.73536).abs() < 1e-3);
    }

    /// EOTF 已知点（与 OETF 同一公式族）：黑 0 / 白 1 / 线性段边界 / 中灰
    /// 0.5 码值 → 线性 0.21404（sRGB 规范值）。
    #[test]
    fn eotf_srgb_known_values() {
        assert_eq!(eotf_srgb(0.0), 0.0);
        assert_eq!(eotf_srgb(1.0), 1.0);
        assert_eq!(eotf_srgb(-0.5), 0.0); // 负码值钳 0
        assert_eq!(eotf_srgb(2.0), 1.0); // 超白码值钳 1
        assert!((eotf_srgb(0.5) - 0.21404114).abs() < 1e-5);
        // 线性段边界：0.04045/12.92 ≈ 0.0031308（与 OETF 侧 same 边界）
        assert!((eotf_srgb(0.04045) - 0.0031308).abs() < 1e-6);
    }

    /// OETF↔EOTF 互为反函数（12 个采样点，含两端与线性段）：往返误差 < 1e-5。
    /// 压暗系数换算（display::dim_keep_linear）依赖这对函数严格互逆。
    #[test]
    fn srgb_oetf_eotf_roundtrip() {
        for i in 0..=12 {
            let lin = i as f32 / 12.0;
            let code = oetf_srgb(lin);
            let back = eotf_srgb(code);
            assert!(
                (back - lin).abs() < 1e-5,
                "线性 {lin} → 码值 {code} → 线性 {back} 往返失真"
            );
        }
    }

    /// 8-bit PNG 往返：编码 → png crate 解码 → 码值逐像素一致（含透明像素）
    #[test]
    fn encode_png_8bit_roundtrip() {
        let (w, h) = (7u32, 5u32);
        let data = test_frame(w as usize, h as usize);
        let png = encode_png(&data, w, h, 8).expect("8-bit PNG 编码失败");
        let dec = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = dec.read_info().expect("PNG 解码失败");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("PNG 输出缓冲尺寸未知")];
        let info = reader.next_frame(&mut buf).expect("PNG 帧读取失败");
        assert_eq!((info.width, info.height), (w, h));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        let n = w as usize * h as usize;
        for i in 0..n - 2 {
            let s = i * 4;
            let want_r = oetf_code(data[s].to_f32(), 255.0) as u8;
            let want_g = oetf_code(data[s + 1].to_f32(), 255.0) as u8;
            let want_b = oetf_code(data[s + 2].to_f32(), 255.0) as u8;
            assert_eq!(buf[s], want_r, "像素 {i} R");
            assert_eq!(buf[s + 1], want_g, "像素 {i} G");
            assert_eq!(buf[s + 2], want_b, "像素 {i} B");
            assert_eq!(buf[s + 3], 255, "像素 {i} A");
        }
        // 末尾 2 个透明像素：alpha 0 且 RGB 清零
        for i in n - 2..n {
            assert_eq!(&buf[i * 4..i * 4 + 4], &[0, 0, 0, 0], "透明像素 {i}");
        }
    }

    /// 16-bit PNG 往返：编码 → png crate 解码（大端）→ 码值一致
    #[test]
    fn encode_png_16bit_roundtrip() {
        let (w, h) = (7u32, 5u32);
        let data = test_frame(w as usize, h as usize);
        let png = encode_png(&data, w, h, 16).expect("16-bit PNG 编码失败");
        let dec = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = dec.read_info().expect("PNG 解码失败");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("PNG 输出缓冲尺寸未知")];
        let info = reader.next_frame(&mut buf).expect("PNG 帧读取失败");
        assert_eq!((info.width, info.height), (w, h));
        assert_eq!(info.bit_depth, png::BitDepth::Sixteen);
        let n = w as usize * h as usize;
        for i in 0..n {
            let s = i * 4;
            for (k, ch) in [0usize, 1, 2].into_iter().enumerate() {
                let want = oetf_code(data[s + k].to_f32(), 65535.0) as u16;
                let got = u16::from_be_bytes([buf[i * 8 + ch * 2], buf[i * 8 + ch * 2 + 1]]);
                assert_eq!(got, want, "像素 {i} 通道 {ch}");
            }
        }
    }

    /// JXR 往返：编码 → WIC 内存解码 → f16 值一致（无损语义；64bppRGBAHalf 路径）
    #[test]
    fn encode_jxr_roundtrip() {
        let (w, h) = (9u32, 6u32);
        let data = test_frame(w as usize, h as usize);
        let jxr = encode_jxr(&data, w, h).expect("JXR 编码失败");
        assert!(!jxr.is_empty());
        // WIC 内存解码（POC decode_frame 的字节流版）
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .expect("WIC factory");
            // 0.62 移除 CreateDecoderFromMemory：CreateDecoder + 内存流同语义
            // （流持有 buffer 借用，解码器 Initialize 后读流）
            let stream = factory.CreateStream().expect("CreateStream");
            stream
                .InitializeFromMemory(&jxr)
                .expect("InitializeFromMemory");
            let dec = factory
                .CreateDecoder(&GUID_ContainerFormatWmp, std::ptr::null())
                .expect("CreateDecoder");
            dec.Initialize(
                &stream,
                windows::Win32::Graphics::Imaging::WICDecodeMetadataCacheOnLoad,
            )
            .expect("decoder.Initialize");
            let frame = dec.GetFrame(0).expect("GetFrame");
            let mut dw = 0u32;
            let mut dh = 0u32;
            frame.GetSize(&mut dw, &mut dh).expect("GetSize");
            assert_eq!((dw, dh), (w, h));
            let fmt = frame.GetPixelFormat().expect("GetPixelFormat");
            // 两种格式都按 f16 语义校验：Half 直读位模式；Float 转 f16（编码回退）
            if fmt == GUID_WICPixelFormat64bppRGBAHalf {
                let mut bytes = vec![0u8; w as usize * h as usize * 8];
                frame
                    .CopyPixels(std::ptr::null(), w * 8, &mut bytes)
                    .expect("CopyPixels");
                let got: Vec<half::f16> = bytes
                    .chunks_exact(2)
                    .map(|c| half::f16::from_bits(u16::from_le_bytes([c[0], c[1]])))
                    .collect();
                for (i, (a, b)) in data.iter().zip(got.iter()).enumerate() {
                    assert!(
                        (a.to_f32() - b.to_f32()).abs() < 1e-2,
                        "JXR 往返像素 {i} 期望 {} 实得 {}",
                        a,
                        b
                    );
                }
            } else {
                let mut bytes = vec![0u8; w as usize * h as usize * 16];
                frame
                    .CopyPixels(std::ptr::null(), w * 16, &mut bytes)
                    .expect("CopyPixels");
                let got: Vec<half::f16> = bytes
                    .chunks_exact(4)
                    .map(|c| half::f16::from_f32(f32::from_le_bytes([c[0], c[1], c[2], c[3]])))
                    .collect();
                for (i, (a, b)) in data.iter().zip(got.iter()).enumerate() {
                    assert!(
                        (a.to_f32() - b.to_f32()).abs() < 1e-2,
                        "JXR 往返像素 {i} 期望 {} 实得 {}",
                        a,
                        b
                    );
                }
            }
        }
    }
}
