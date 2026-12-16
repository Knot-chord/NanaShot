//! 剪贴板复制（阶段 C5）：CF_DIBV5 主格式 + CF_PNG 副格式双放送。
//! - CF_DIBV5：BITMAPV5HEADER（124 字节，负 bV5Height 顶向下，BI_BITFIELDS +
//!   BGRA 掩码 + bV5CSType=LCS_sRGB + alpha 掩码 0xFF000000）——Office/画图/
//!   聊天窗口通用位图语义，Photoshop 等经 alpha 掩码保留透明度
//! - CF_PNG（RegisterClipboardFormatW("PNG")）：支持 PNG 的现代应用（浏览器/
//!   新版资源管理器/微信等）直接拿无损 PNG（含 alpha），避免 DIB 二次编码损失
//!
//! 剪贴板 = SDR 图像（8-bit BGRA，与显示语义一致；JXR 仅存文件不复制——文档 §4.3）。
//! 失败打日志（降级必须可观测）并返回 Err；OpenClipboard 成功后任何分支都必须
//! CloseClipboard（锁泄漏会阻塞全系统剪贴板操作）。

use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_DIBV5;
use windows::Win32::UI::ColorSystem::LCS_sRGB;

/// 复制 BGRA8 成品图到剪贴板。png：Some 时追加 CF_PNG 格式（无损含 alpha），
/// None 时仅 DIBV5（纯位图语义路径）。
pub fn copy_bgra8(bgra: &[u8], w: u32, h: u32, png: Option<&[u8]>) -> Result<(), String> {
    unsafe {
        if OpenClipboard(None).is_err() {
            let e = std::io::Error::last_os_error();
            crate::nlog!("[clipboard] OpenClipboard 失败（剪贴板被其他程序占用）: {e}");
            return Err(format!("剪贴板被其他程序占用: {e}"));
        }
        // OpenClipboard 成功后必须 CloseClipboard：任何分支都走到（try/finally 语义）
        let r = copy_inner(bgra, w, h, png);
        if CloseClipboard().is_err() {
            crate::nlog!("[clipboard] CloseClipboard 失败");
        }
        r
    }
}

unsafe fn copy_inner(bgra: &[u8], w: u32, h: u32, png: Option<&[u8]>) -> Result<(), String> {
    EmptyClipboard().map_err(|e| format!("EmptyClipboard 失败: {e:?}"))?;
    // ① CF_DIBV5：124 字节头 + BGRA 像素。负 bV5Height = 顶向下行序（与帧行序
    // 一致，零转换直拷）；BI_BITFIELDS 掩码对齐 BGRA 内存布局
    let header = BITMAPV5HEADER {
        bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: w as i32,
        bV5Height: -(h as i32),
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: bgra.len() as u32,
        bV5CSType: LCS_sRGB.0 as u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        ..Default::default()
    };
    let hdr_len = std::mem::size_of::<BITMAPV5HEADER>();
    let hmem = GlobalAlloc(GMEM_MOVEABLE, hdr_len + bgra.len())
        .map_err(|e| format!("GlobalAlloc(DIBV5) 失败: {e:?}"))?;
    // 0.62：GlobalLock 返回裸指针（非 Result），null 即失败
    let p = GlobalLock(hmem);
    if p.is_null() {
        let _ = GlobalFree(Some(hmem));
        return Err(format!(
            "GlobalLock(DIBV5) 失败: {}",
            std::io::Error::last_os_error()
        ));
    }
    let p = p as *mut u8;
    std::ptr::copy_nonoverlapping(&header as *const _ as *const u8, p, hdr_len);
    std::ptr::copy_nonoverlapping(bgra.as_ptr(), p.add(hdr_len), bgra.len());
    let _ = GlobalUnlock(hmem);
    if SetClipboardData(CF_DIBV5.0 as u32, Some(HANDLE(hmem.0))).is_err() {
        // 放送失败：剪贴板未接管内存，手动释放防泄漏
        let _ = GlobalFree(Some(hmem));
        return Err("SetClipboardData(CF_DIBV5) 失败".into());
    }
    // ② CF_PNG：注册格式（首次注册返回新格式号，重复调用幂等同值）
    if let Some(png_bytes) = png {
        let fmt = RegisterClipboardFormatW(windows::core::w!("PNG"));
        if fmt == 0 {
            crate::nlog!("[clipboard] RegisterClipboardFormatW(PNG) 返回 0（跳过 CF_PNG，仅 DIBV5）");
            return Ok(());
        }
        let h2 = GlobalAlloc(GMEM_MOVEABLE, png_bytes.len())
            .map_err(|e| format!("GlobalAlloc(CF_PNG) 失败: {e:?}"))?;
        let p2 = GlobalLock(h2);
        if p2.is_null() {
            let _ = GlobalFree(Some(h2));
            return Err(format!(
                "GlobalLock(CF_PNG) 失败: {}",
                std::io::Error::last_os_error()
            ));
        }
        let p2 = p2 as *mut u8;
        std::ptr::copy_nonoverlapping(png_bytes.as_ptr(), p2, png_bytes.len());
        let _ = GlobalUnlock(h2);
        if SetClipboardData(fmt, Some(HANDLE(h2.0))).is_err() {
            let _ = GlobalFree(Some(h2));
            return Err("SetClipboardData(CF_PNG) 失败".into());
        }
    }
    Ok(())
}
