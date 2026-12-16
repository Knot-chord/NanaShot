//! GDI 兜底后端：整屏 BitBlt（32bpp 顶序）→ sRGB 解码 → 线性 scRGB FP16。
//!
//! 语义边界：GDI 只有 SDR 合成结果（HDR 屏上为系统色调映射后的画面），
//! 仅保可用性，不保 HDR 保真——保真由 WGC FP16 承担。

use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};

use super::{bgra_to_linear_scrgb, CapturePolicy};
use crate::core::sys::monitors::MonitorInfo;
use crate::core::types::{CaptureBackend, CaptureError, CapturedFrame};

pub fn capture(
    monitor: &MonitorInfo,
    _policy: &CapturePolicy,
) -> Result<CapturedFrame, CaptureError> {
    let w = monitor.rect.width;
    let h = monitor.rect.height;
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(CaptureError::AllBackendsFailed);
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bitmap = CreateCompatibleBitmap(screen_dc, w, h);
        if mem_dc.is_invalid() || bitmap.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err(CaptureError::AllBackendsFailed);
        }
        let old = SelectObject(mem_dc, bitmap.into());
        let ok = BitBlt(
            mem_dc,
            0,
            0,
            w,
            h,
            Some(screen_dc),
            monitor.rect.x,
            monitor.rect.y,
            SRCCOPY,
        )
        .is_ok();

        let bgra = if ok {
            read_bgra32(mem_dc, bitmap, w, h)
        } else {
            None
        };

        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        let Some(pixels) = bgra else {
            return Err(CaptureError::AllBackendsFailed);
        };
        Ok(CapturedFrame {
            width: w as u32,
            height: h as u32,
            scale: monitor.scale,
            backend: CaptureBackend::Gdi,
            data: bgra_to_linear_scrgb(&pixels),
            // GDI 无 WGC SystemRelativeTime：抓帧瞬间单调时钟戳（同会话基准一致，引擎只用 Δt）
            ts_micros: super::monotonic_micros(),
        })
    }
}

/// GetDIBits 读 32bpp 顶序 BGRA（biHeight 负值 = TopDown，免翻行）。
fn read_bgra32(
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    w: i32,
    h: i32,
) -> Option<Vec<u8>> {
    unsafe {
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // 负值=顶序，与捕获管线行序一致
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            mem_dc,
            bitmap,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        (lines != 0).then_some(buf)
    }
}
