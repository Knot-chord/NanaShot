//! HDR 显示器检测（C1）：DXGI_OUTPUT_DESC1 亮度参数 + DisplayConfig SDR 白点。
//!
//! 移植自 POC（poc/scripts/src/monitors.rs + detect.rs 的 print_display_config 段）：
//! - HDR 判定口径：ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020（POC 实证）
//! - SDR 白点：DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL（微软文档口径：
//!   原始值是「80 nits 的乘数 × 1000」，如 1000 = 80 nits）
//! - 失败降级：任何一环查不到都返回默认值（SDR 白点 240 = Win11 系统默认），
//!   不阻断捕获链路（降级必须可观测：打日志）
//!
//! 匹配策略：IDXGIOutput::GetDesc 自带 Monitor 字段（HMONITOR），与入参直接相等
//! 判定（最可靠，免坐标中心反查）；SDR 白点按 DisplayConfig 路径的 source mode
//! 坐标（虚拟桌面左上角）与 DXGI DesktopCoordinates 左上角匹配（同一系统数据源，
//! 跨 DPI/多屏稳定）。

use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIOutput6};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO, MONITORINFOEXW};

/// 一屏一查的 HDR 能力快照（查询失败时上层按默认 SDR 处理）。
#[derive(Debug, Clone, Copy)]
pub struct HdrInfo {
    /// 当前是否 HDR 模式（G2084_NONE_P2020 色彩空间）
    pub is_hdr: bool,
    /// 峰值亮度 nits（MaxLuminance）
    pub peak_nits: f32,
    /// 全帧峰值亮度 nits（MaxFullFrameLuminance，为 0 时回退 peak_nits）
    pub full_frame_peak_nits: f32,
    /// 最低亮度 nits（MinLuminance）
    /// SDR 白点 nits（DisplayConfig 查询；失败默认 240 = Win11 系统默认）
    pub sdr_white_nits: f32,
}

impl Default for HdrInfo {
    fn default() -> Self {
        Self {
            is_hdr: false,
            peak_nits: 0.0,
            full_frame_peak_nits: 0.0,
            sdr_white_nits: 240.0,
        }
    }
}

/// 色调映射用的峰值亮度（POC 回退规则：MaxLuminance 优先，为 0 取全帧峰值，再为 0 默认 1000）。
pub fn hdr_peak_nits(info: &HdrInfo) -> f32 {
    if info.peak_nits > 0.0 {
        info.peak_nits
    } else if info.full_frame_peak_nits > 0.0 {
        info.full_frame_peak_nits
    } else {
        1000.0
    }
}

/// 查询显示器 HDR 状态与亮度参数（每次枚举显示器时调用一次，毫秒级；失败返回默认 SDR）。
///
/// **判据合成（2026-10-27 全屏幕/全缩放组合底层兼容）**：
/// DisplayConfig 是 Windows「显示设置」的权威真源（HDR 开关 / 主副屏调换 / 缩放
/// 变化后 DWM 重配即刻生效）；DXGI 输出描述则可能瞬时失败或缓存陈旧——历史上
/// 「主屏换成扩展屏后笔记本屏 HDR 识别不出来」即 DXGI 匹配失败后静默降级 SDR。
/// 合成规则：
/// - DXGI 命中 → 以 DXGI ColorSpace 为准（唯一能区分 HDR / WCG-SDR 的判据，
///   DisplayConfig advancedColorEnabled 对 WCG-SDR 亦为 true）
/// - DXGI 失败 → 回退 DisplayConfig advancedColorEnabled（比默认 SDR 更接近真相）
/// - 两者都失败 → 默认 SDR（可观测，不阻断捕获链路）
pub fn query_display_hdr(hmon: HMONITOR) -> HdrInfo {
    let mut info = HdrInfo::default();
    let disp = query_display_config(hmon);
    let desc1 = find_output_desc1(hmon);
    match (desc1.as_ref(), disp.as_ref()) {
        (Some(d), Some(c)) => {
            info.is_hdr = d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
            info.peak_nits = d.MaxLuminance;
            info.full_frame_peak_nits = d.MaxFullFrameLuminance;
            if info.is_hdr != c.advanced_color_enabled {
                crate::nlog!(
                    "[hdr] 判据交叉校验不一致 {hmon:?}：DXGI_PQ={} DisplayConfig高级色彩={}（以 DXGI 为准；后者为 true 也可能只是 WCG-SDR）",
                    info.is_hdr,
                    c.advanced_color_enabled
                );
            }
        }
        (Some(d), None) => {
            info.is_hdr = d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
            info.peak_nits = d.MaxLuminance;
            info.full_frame_peak_nits = d.MaxFullFrameLuminance;
        }
        (None, Some(c)) => {
            info.is_hdr = c.advanced_color_enabled;
            crate::nlog!(
                "[hdr] DXGI 输出未匹配 {hmon:?} → 回退 DisplayConfig 高级色彩={}（支持={}，BPC={}）",
                c.advanced_color_enabled,
                c.advanced_color_supported,
                c.bits_per_channel
            );
        }
        (None, None) => {
            crate::nlog!(
                "[hdr] 显示器 {hmon:?} 未在 DXGI 输出中匹配到且 DisplayConfig 查询失败（按 SDR 处理）"
            );
            return info;
        }
    }
    // SDR 白点：DisplayConfig target 级（按 GDI 设备名精确匹配——主副屏调换 /
    // 缩放变化 / 负坐标布局均稳）优先；回退 DXGI 桌面坐标匹配（旧口径）；
    // 再回退默认 240（Win11 系统默认）且可观测。
    info.sdr_white_nits = disp
        .and_then(|c| c.sdr_white_nits)
        .or_else(|| desc1.as_ref().and_then(query_sdr_white))
        .unwrap_or_else(|| {
            if info.is_hdr {
                crate::nlog!("[hdr] 显示器 {hmon:?} SDR 白点查询失败，默认 240 nits");
            }
            240.0
        });
    info
}

/// find_output_desc1 瞬时失败重试次数：DXGI 工厂/适配器/输出创建可偶发失败，
/// 单次失败即静默降级默认 SDR → 同屏 HDR 判定在不同调用点抖动（会话级权威
/// 快照不一致根因之一）；短间隔重试兜住瞬时失败，仍失败才降级（可观测）。
const FIND_DESC1_RETRY: u32 = 3;

/// 在 DXGI 适配器/输出链中找 Monitor 字段等于入参的输出（瞬时失败短间隔重试）。
fn find_output_desc1(hmon: HMONITOR) -> Option<windows::Win32::Graphics::Dxgi::DXGI_OUTPUT_DESC1> {
    for attempt in 0..FIND_DESC1_RETRY {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if let Some(desc1) = find_output_desc1_once(hmon) {
            // 重试命中（3.7d 可观测）：瞬时失败被重试兜住——DEBUG 落痕
            // （原静默重试，同屏 HDR 判定抖动排查无从归因）
            if attempt > 0 {
                crate::nlog_debug!("[hdr] find_output_desc1 重试第 {attempt} 次命中（{hmon:?}）");
            }
            return Some(desc1);
        }
    }
    None
}

/// 单次 DXGI 输出匹配（find_output_desc1 的重试体）。
fn find_output_desc1_once(
    hmon: HMONITOR,
) -> Option<windows::Win32::Graphics::Dxgi::DXGI_OUTPUT_DESC1> {
    use windows::core::Interface;
    unsafe {
        let factory: windows::Win32::Graphics::Dxgi::IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut adapter_index = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            let mut output_index = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                // 逐个输出容错（2026-10-27 全屏幕兼容）：旧实现用 `?` 早退——任一
                // 输出的 GetDesc 瞬时失败即让整个查询返回 None → 该屏被静默判为 SDR。
                // 多屏/主副屏调换/HDR 屏非主屏时该路径更易命中，是本类「HDR 识别
                // 不出来」的放大器；改为跳过该输出继续枚举（含 cast 失败）。
                let Ok(desc) = output.GetDesc() else {
                    output_index += 1;
                    continue;
                };
                if desc.Monitor == hmon {
                    if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                        return output6.GetDesc1().ok();
                    }
                }
                output_index += 1;
            }
            adapter_index += 1;
        }
    }
    None
}

/// DisplayConfig 权威显示配置快照（Windows「显示设置」真源）。
#[derive(Debug, Clone, Copy, Default)]
struct DispCfg {
    /// 目标是否支持高级色彩（HDR 或 WCG）
    advanced_color_supported: bool,
    /// 高级色彩当前是否启用（HDR **或** WCG-SDR 均为 true，故不能单独定 HDR）
    advanced_color_enabled: bool,
    /// 每通道位深（10bpc 是 HDR/WCG 的典型值）
    bits_per_channel: u32,
    /// SDR 白点 nits（target 级；查询失败 None）
    sdr_white_nits: Option<f32>,
}

/// HMONITOR → GDI 设备名（`\\.\DISPLAYn`）：连接 Win32 显示器句柄与 DisplayConfig
/// 活动路径的官方桥梁（与 DISPLAYCONFIG_SOURCE_DEVICE_NAME.viewGdiDeviceName 同源）。
fn gdi_device_name(hmon: HMONITOR) -> Option<String> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if !unsafe { GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) }
        .as_bool()
    {
        return None;
    }
    let len = mi
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(mi.szDevice.len());
    Some(String::from_utf16_lossy(&mi.szDevice[..len]))
}

/// 活动显示路径 + 模式（QDC_ONLY_ACTIVE_PATHS）：统一查询入口，杜绝两份 buffer
/// 尺寸/重试逻辑分叉。
fn active_paths() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    let (mut pc, mut mc) = (0u32, 0u32);
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut pc, &mut mc) }.0 != 0
        || pc == 0
    {
        return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); pc as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mc as usize];
    if unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut pc,
            paths.as_mut_ptr(),
            &mut mc,
            modes.as_mut_ptr(),
            None,
        )
    }
    .0
        != 0
    {
        return None;
    }
    paths.truncate(pc as usize);
    modes.truncate(mc as usize);
    Some((paths, modes))
}

/// 按 GDI 设备名在活动路径里定位 target（adapterId, id）：**不依赖桌面坐标**——
/// 主副屏调换 / 负坐标 / 缩放变化后桌面矩形全变，而设备名恒定。
fn target_of_device(dev: &str) -> Option<(LUID, u32)> {
    let (paths, _modes) = active_paths()?;
    for path in &paths {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } != 0 {
            continue;
        }
        let len = src
            .viewGdiDeviceName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(src.viewGdiDeviceName.len());
        let name = String::from_utf16_lossy(&src.viewGdiDeviceName[..len]);
        if name.eq_ignore_ascii_case(dev) {
            return Some((path.targetInfo.adapterId, path.targetInfo.id));
        }
    }
    None
}

/// 取 DisplayConfig 权威快照（高级色彩状态 + SDR 白点）。失败 None（上层降级）。
fn query_display_config(hmon: HMONITOR) -> Option<DispCfg> {
    let dev = gdi_device_name(hmon)?;
    let (adapter_id, target_id) = target_of_device(&dev)?;
    let mut cfg = DispCfg::default();
    let mut ac = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
            size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
            adapterId: adapter_id,
            id: target_id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut ac.header) } != 0 {
        return None;
    }
    // 位域（微软文档）：bit0 = advancedColorSupported，bit1 = advancedColorEnabled，
    // bit2 = wideColorEnforced。直接读 union value，免 bitfield 访问器差异。
    let v = unsafe { ac.Anonymous.value };
    cfg.advanced_color_supported = v & 0x1 != 0;
    cfg.advanced_color_enabled = v & 0x2 != 0;
    cfg.bits_per_channel = ac.bitsPerColorChannel;
    let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            adapterId: adapter_id,
            id: target_id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 {
        cfg.sdr_white_nits = Some(white.SDRWhiteLevel as f32 / 1000.0 * 80.0);
    }
    Some(cfg)
}

/// SDR 白点（nits）：遍历 DisplayConfig 活动路径，匹配 source mode 坐标与输出
/// 桌面矩形左上角相同的路径，查询其 SDR 白点。
/// 降级保留（device 名匹配失败时兜底）；主链路口径见 query_display_config。
fn query_sdr_white(desc1: &windows::Win32::Graphics::Dxgi::DXGI_OUTPUT_DESC1) -> Option<f32> {
    let (lx, ly) = (desc1.DesktopCoordinates.left, desc1.DesktopCoordinates.top);
    let (mut path_count, mut mode_count) = (0u32, 0u32);
    // windows-0.61：DisplayConfig 系列返回 WIN32_ERROR（非 Result），ERROR_SUCCESS = 0
    if unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    }
    .0 != 0
    {
        return None;
    }
    if path_count == 0 {
        return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    if unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    }
    .0 != 0
    {
        return None;
    }
    for path in &paths[..path_count as usize] {
        // modeInfoIdx：路径 source 信息 union 字段（windows-0.61 命名；union 访问需 unsafe）
        let Some(mode) = modes.get(unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize)
        else {
            continue;
        };
        if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
            continue;
        }
        // union 字段：仅 SOURCE 类型时读 sourceMode（安全由 infoType 门控；
        // windows-0.61 直接展开 union 成员，无中间 Anonymous 层）
        let pos = unsafe { mode.Anonymous.sourceMode.position };
        if pos.x != lx || pos.y != ly {
            continue;
        }
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 {
            return Some(white.SDRWhiteLevel as f32 / 1000.0 * 80.0);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SDR 白点换算口径（微软文档）：原始值 1000 = 80 nits，240 nits = 3000
    #[test]
    fn sdr_white_conversion() {
        let nits = |raw: u32| raw as f32 / 1000.0 * 80.0;
        assert_eq!(nits(1000), 80.0);
        assert_eq!(nits(3000), 240.0);
        assert_eq!(nits(1250), 100.0);
    }

    /// 默认值：非 HDR、SDR 白点 240（Win11 默认）
    #[test]
    fn default_is_sdr_240() {
        let d = HdrInfo::default();
        assert!(!d.is_hdr);
        assert_eq!(d.sdr_white_nits, 240.0);
    }

    /// 峰值回退链：MaxLuminance 优先 → 全帧峰值 → 1000
    #[test]
    fn peak_fallback_chain() {
        let a = HdrInfo {
            peak_nits: 1629.6,
            ..Default::default()
        };
        assert_eq!(hdr_peak_nits(&a), 1629.6);
        let b = HdrInfo {
            full_frame_peak_nits: 800.0,
            ..Default::default()
        };
        assert_eq!(hdr_peak_nits(&b), 800.0);
        assert_eq!(hdr_peak_nits(&HdrInfo::default()), 1000.0);
    }
}
