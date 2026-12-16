//! 样本解码（v9.0 P4 样本预览）：JXR / TIFF → RGBA f16 字节流（8 字节/像素，
//! 行连续无 padding）。JXR 走 WIC（CreateDecoderFromStream 自动容器识别，
//! FormatConverter 显式转 64bppRGBAHalf）；TIFF 走 tiff crate（F32/F16 采样，
//! RGB 三通道扩张 A=1——保存链路 encode_tiff_hdr 同款 RGB 结构）。
//!
//! 输出域与保存链路同源：f16 值 = 绝对 scRGB 线性域，1.0 ≈ 80 nits，
//! 大于 1 为 HDR 高光，与 encode_tiff_hdr 的 compose_export 同口径。
//! 预览窗原图模式的 nits 标定与处理后映射共用此域。

use std::sync::Arc;

/// 解码后的样本图（RGBA f16 字节流·8 字节/像素·行连续）
pub struct SampleImage {
    pub w: u32,
    pub h: u32,
    pub bytes: Arc<Vec<u8>>,
}

/// 按扩展名分派解码：.jxr（含 .wdp/.hdp）走 WIC；.tif/.tiff 走 tiff crate。
pub fn decode_sample(path: &str) -> Result<SampleImage, String> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "jxr" | "wdp" | "hdp" => decode_wic(path),
        "tif" | "tiff" => decode_tiff(path),
        _ => Err(format!("仅支持 JXR / TIFF 样本（{ext}）")),
    }
}

/// WIC 解码 JXR → 64bppRGBAHalf（JXR 为 WIC 内置解码器，Windows 8+ 可用）。
fn decode_wic(path: &str) -> Result<SampleImage, String> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat64bppRGBAHalf, IWICBitmapDecoder,
        IWICBitmapSource, IWICFormatConverter, IWICImagingFactory, WICBitmapDitherTypeNone,
        WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
    };
    use windows::core::Interface;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};

    unsafe {
        // 合成/解码线程独立 COM 上下文（encode.rs decode_png 同款）
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance WIC: {e:?}"))?;
        // 整文件读入内存 → CreateDecoderFromStream 自动容器识别（免 FileSystem
        // feature 的 CreateDecoderFromFilename 路径）
        let file_bytes = std::fs::read(path).map_err(|e| format!("读取样本文件: {e}"))?;
        let stream = factory.CreateStream().map_err(|e| format!("CreateStream: {e:?}"))?;
        stream
            .InitializeFromMemory(&file_bytes)
            .map_err(|e| format!("InitializeFromMemory: {e:?}"))?;
        let dec: IWICBitmapDecoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("CreateDecoderFromStream（JXR）: {e:?}"))?;
        let frame = dec.GetFrame(0).map_err(|e| format!("GetFrame: {e:?}"))?;
        let src: IWICBitmapSource = frame.cast().map_err(|e| format!("帧转源: {e:?}"))?;
        let conv: IWICFormatConverter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("CreateFormatConverter: {e:?}"))?;
        conv.Initialize(
            &src,
            &GUID_WICPixelFormat64bppRGBAHalf,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .map_err(|e| format!("FormatConverter→f16: {e:?}"))?;
        let (mut w, mut h) = (0u32, 0u32);
        conv.GetSize(&mut w, &mut h).map_err(|e| format!("GetSize: {e:?}"))?;
        if w == 0 || h == 0 {
            return Err("样本尺寸为 0".into());
        }
        let mut bytes = vec![0u8; w as usize * h as usize * 8];
        conv.CopyPixels(std::ptr::null(), w * 8, &mut bytes)
            .map_err(|e| format!("CopyPixels: {e:?}"))?;
        Ok(SampleImage {
            w,
            h,
            bytes: Arc::new(bytes),
        })
    }
}

/// tiff crate 解码 TIFF（F32/F16 采样 → 统一 f16 RGB → RGBA 扩张）。
fn decode_tiff(path: &str) -> Result<SampleImage, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("打开 TIFF: {e}"))?;
    let mut dec = tiff::decoder::Decoder::new(file).map_err(|e| format!("TIFF 解码器: {e}"))?;
    let (w, h) = dec.dimensions().map_err(|e| format!("TIFF 尺寸: {e}"))?;
    if w == 0 || h == 0 {
        return Err("样本尺寸为 0".into());
    }
    let n = w as usize * h as usize;
    let mut bytes = vec![0u8; n * 8];
    match dec
        .read_image()
        .map_err(|e| format!("TIFF read_image: {e}"))?
    {
        tiff::decoder::DecodingResult::F16(v) => fill_rgba_f16(&v, &mut bytes, n)?,
        tiff::decoder::DecodingResult::F32(v) => {
            let f16v: Vec<half::f16> = v.iter().map(|&f| half::f16::from_f32(f)).collect();
            fill_rgba_f16(&f16v, &mut bytes, n)?;
        }
        other => return Err(format!("TIFF 采样类型不支持（{other:?}）")),
    }
    Ok(SampleImage {
        w,
        h,
        bytes: Arc::new(bytes),
    })
}

/// RGB f16 三通道 → RGBA f16 字节流（A 恒 1.0）。
fn fill_rgba_f16(rgb: &[half::f16], out: &mut [u8], n: usize) -> Result<(), String> {
    if rgb.len() < n * 3 {
        return Err(format!(
            "TIFF 像素数据不足（期望 {} 通道，实得 {}）",
            n * 3,
            rgb.len()
        ));
    }
    for i in 0..n {
        let dst = &mut out[i * 8..i * 8 + 8];
        dst[0..2].copy_from_slice(&rgb[i * 3].to_bits().to_le_bytes());
        dst[2..4].copy_from_slice(&rgb[i * 3 + 1].to_bits().to_le_bytes());
        dst[4..6].copy_from_slice(&rgb[i * 3 + 2].to_bits().to_le_bytes());
        dst[6..8].copy_from_slice(&half::f16::ONE.to_bits().to_le_bytes());
    }
    Ok(())
}
