//! DXGI Desktop Duplication 后端（二级降级）。
//!
//! - SDR 桌面：帧纹理 B8G8R8A8 → sRGB 解码 → 线性 scRGB FP16（与 GDI 共用转换路径）
//! - HDR 桌面：帧纹理原生 R16G16B16A16_FLOAT（DWM 合成空间 CCCS = scRGB 线性），
//!   与帧域一致**零转换**直接交付——这是 GDI 给不了的超 1.0 高光
//! - RDP/混合 GPU 冲突/会话锁定：DuplicateOutput1 或 Acquire 失败 → Err → 调度器降级 GDI
//!
//! windows-rs 未暴露 GetFrameSurface，按官方推荐路径：
//! AcquireNextFrame → IDXGIResource → cast ID3D11Texture2D → staging 拷贝 → Map 读取。

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput, IDXGIOutput5, IDXGIResource,
};

use super::{bgra_to_linear_scrgb, sample_peak_mean, CapturePolicy};
use crate::core::sys::monitors::MonitorInfo;
use crate::core::types::{CaptureBackend, CaptureError, CapturedFrame};

/// 首帧等待上限（ms）：新建的 duplicate 首次 Acquire 应立即返回当前桌面，
/// 超时说明桌面长时间无更新（锁屏等），不值得继续等待，交给调度器降级。
const ACQUIRE_TIMEOUT_MS: u32 = 500;

/// 空帧自旋上限：新建 duplication 的首帧可能是"空帧"（桌面自创建后无新 present，
/// 纹理全零——实机实证）。对策：释放空帧继续等待，直到拿到真实桌面帧或预算耗尽。
const EMPTY_FRAME_SPIN_MAX: u32 = 6;

/// Desktop Duplication 捕获一屏。失败统一报 `AllBackendsFailed`
/// （"本级后端不可用"语义），由调度器继续降级并打日志。
pub fn capture(
    monitor: &MonitorInfo,
    _policy: &CapturePolicy,
) -> Result<CapturedFrame, CaptureError> {
    // 输出坐标恒为物理像素：枚举侧必须同感知级别（幂等，重复调用无副作用）
    crate::core::sys::monitors::ensure_dpi_awareness();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return Err(CaptureError::AllBackendsFailed);
        };
        // 遍历全部适配器的全部输出，按并集坐标左上角匹配目标显示器（混合 GPU 兼容）
        let mut adapter_i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_i) {
            adapter_i += 1;
            let mut output_i = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_i) {
                output_i += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                let r = desc.DesktopCoordinates;
                // 全矩形匹配：部分驱动会为同一物理屏暴露多个 DXGI 输出，
                // 仅比左上角会命中错误的虚拟输出（实机实证：尺寸翻倍/全黑）
                if r.left != monitor.rect.x
                    || r.top != monitor.rect.y
                    || (r.right - r.left) != monitor.rect.width
                    || (r.bottom - r.top) != monitor.rect.height
                {
                    continue;
                }
                if let Some(frame) = duplicate_capture(&adapter, &output, monitor) {
                    return Ok(frame);
                }
                // 失败原因已由 duplicate_capture 内部分步打日志，继续尝试下一路径
            }
        }
        Err(CaptureError::AllBackendsFailed)
    }
}

/// 单输出捕获：建绑卡设备 → 创建 duplication → 取帧 → 读回。任一步失败返回 None。
unsafe fn duplicate_capture(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
    output: &IDXGIOutput,
    monitor: &MonitorInfo,
) -> Option<CapturedFrame> {
    // D3D11 设备必须绑定输出所在适配器（混合 GPU 场景的关键）
    let mut device: Option<ID3D11Device> = None;
    let mut ctx: Option<ID3D11DeviceContext> = None;
    D3D11CreateDevice(
        adapter,
        D3D_DRIVER_TYPE_UNKNOWN,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_FLAG(0),
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut ctx),
    )
    .ok()?;
    let (device, ctx) = (device?, ctx?);

    let output5 = output.cast::<IDXGIOutput5>().ok()?;
    // RDP 会话/已被其他进程独占/驱动不支持，都在此失败（输出矩形供归因日志）。
    // DuplicateOutput1（非 plain DuplicateOutput）+ SupportedFormats：官方口径
    // plain DuplicateOutput 帧恒 BGRA8（HDR 桌面被 DWM tonemap 成 SDR 域，与 WGC
    // FP16 不一致）；显式列 FP16 优先 → HDR 桌面拿原生 scRGB 线性 FP16（零转换
    // 分支），SDR 桌面回落 BGRA8。flags=0（官方：currently unused）。
    let dupl = output5
        .DuplicateOutput1(
            &device,
            0,
            &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM],
        )
        .map_err(|e| crate::nlog!("[capture][dxgi] DuplicateOutput1 失败: {e:?}"))
        .ok()?;

    // 自旋取帧：跳过"空帧"（LastPresentTime=0 且无累积帧，纹理全零）
    let mut resource: Option<IDXGIResource> = None;
    for _spin in 0..EMPTY_FRAME_SPIN_MAX {
        let mut info =
            std::mem::zeroed::<windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_FRAME_INFO>();
        resource = None;
        if let Err(e) = dupl.AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut info, &mut resource) {
            crate::nlog!("[capture][dxgi] AcquireNextFrame 失败: {e:?}");
            return None;
        }
        if info.LastPresentTime != 0 || info.AccumulatedFrames != 0 {
            break;
        }
        // 空帧：归还后继续等真实帧（桌面静默时最终会超时退出）
        let _ = dupl.ReleaseFrame();
    }
    let tex = resource?.cast::<ID3D11Texture2D>().ok()?;
    // 注意：帧锁必须保持到 CopyResource 完成——提前 ReleaseFrame 会令桌面纹理内容失效（全黑帧，实机实证）
    read_texture(&device, &ctx, &tex, &dupl, monitor)
}

/// staging 拷贝 + Map 读回，按帧格式分流：
/// - R16G16B16A16_FLOAT（HDR 桌面）：即帧域，逐行按 RowPitch 直拷
/// - B8G8R8A8_UNORM（SDR 桌面）：转存后走共用 sRGB 解码
unsafe fn read_texture(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    dupl: &windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    monitor: &MonitorInfo,
) -> Option<CapturedFrame> {
    let mut tdesc = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
    tex.GetDesc(&mut tdesc);
    let (w, h) = (tdesc.Width, tdesc.Height);
    if w == 0 || h == 0 {
        return None;
    }

    // staging：同尺寸同格式、CPU 只读（GPU 纹理不可直接 Map，必须过一道拷贝）
    let sdesc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: tdesc.Format,
        SampleDesc: tdesc.SampleDesc,
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    if device
        .CreateTexture2D(&sdesc, None, Some(&mut staging))
        .is_err()
    {
        let _ = dupl.ReleaseFrame();
        return None;
    }
    let staging = staging?;
    ctx.CopyResource(&staging, tex);
    // 拷贝入队后才可释放帧锁；随后 Flush 等命令完成（不 Flush 就 Map 可能读到未完成拷贝）
    let _ = dupl.ReleaseFrame();
    ctx.Flush();

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        .ok()?;
    let base = mapped.pData as *const u8;
    let pitch = mapped.RowPitch as usize; // 可能大于 width*bpp，必须逐行跳

    let data = if tdesc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        // HDR 桌面：CCCS 原生 scRGB 线性 FP16 RGBA，与帧域完全一致——零转换
        // 行级 bitwise 拷贝（f16::from_bits 是恒等映射；与 wgc 同法，避免逐像素 push）
        let mut out: Vec<half::f16> = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let row = base.add(y * pitch) as *const half::f16;
            let s = std::slice::from_raw_parts(row, (w * 4) as usize);
            out.extend_from_slice(s);
        }
        out
    } else if tdesc.Format == DXGI_FORMAT_B8G8R8A8_UNORM {
        // SDR 桌面：BGRA8 转存 → 共用 sRGB 解码路径
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            std::ptr::copy_nonoverlapping(
                base.add(y * pitch),
                bgra.as_mut_ptr().add(y * w as usize * 4),
                w as usize * 4,
            );
        }
        bgra_to_linear_scrgb(&bgra)
    } else {
        // 意外格式（10bit 打包等）：本后端不处理，交给调度器降级（帧锁仍须归还）
        let _ = dupl.ReleaseFrame();
        ctx.Unmap(&staging, 0);
        return None;
    };

    ctx.Unmap(&staging, 0);
    // 帧域取证（问题① 2026-10-24）：DuplicateOutput1 指定 FP16 后，HDR 桌面应命中
    // R16G16B16A16_FLOAT 零转换分支（peak≫1）；若仍 BGRA8 则内容为 DWM tonemap 的
    // SDR 域（peak≤1）。peak/mean 内联采样，不经 finalize 域指纹的 2s 节流——wake
    // 降级帧此前无指纹，「亮度爆炸」帧 peak/mean 缺失无从定域（capture 端 peak≤1
    // 却炸=域混淆；peak≫1=帧域正常，问题在显示/合成端）。
    let (peak, mean) = sample_peak_mean(&data, (w as usize) * (h as usize));
    crate::nlog!(
        "[capture][dxgi] 帧格式={:?}（{}x{}）peak={:.3} mean={:.4}",
        tdesc.Format,
        w,
        h,
        peak,
        mean
    );
    Some(CapturedFrame {
        width: w,
        height: h,
        scale: monitor.scale,
        backend: CaptureBackend::Dxgi,
        data,
        // DXGI 无 WGC SystemRelativeTime：抓帧瞬间单调时钟戳（同会话基准一致，引擎只用 Δt）
        ts_micros: super::monotonic_micros(),
    })
}
