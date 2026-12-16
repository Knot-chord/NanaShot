//! 色调映射主链路（C2/C3/C7）：内容识别 + INV 逆变换 + PureSdr 直通 + G3 自然档。
//!
//! 移植自 POC（poc/scripts/src/tonemap.rs #38/#73/#75 定稿）：
//! - `detect_frame_kind`：信号结构特征分类（Auto HDR 白峰带 / UI 白 / 原生高光）
//! - `tonemap_mode_inv`：145 点对数域 LUT 还原 Auto HDR 逆变换，每像素 s = LUT(Y)/Y
//!   RGB 等比乘（保色相，与 Auto HDR 色相不变性质一致）
//! - `tonemap_mode_pure_sdr`：纯 SDR 帧线性直通（k = 80/sdr_white）

//! - `g3_map_pixel`：模式 G3（自然档）逐像素链路（#70/#72 定稿）——G4 幂肩 +
//!   绿 H-K + Mantiuk 色度校正 + 白热化暖化 + soft_clip_srgb
//!
//! 四档语义（2026-09-02 恢复，文档 v12.4 第六部分；2026-09 收敛回裁定#6 仅自动）：
//! - 自动（默认）：内容识别 → PureSdr 直通 / HDR 统一 INV
//! - 明亮：内容识别 + 曝光 +1.0 EV（预设提亮，UI 隐藏）
//! - 自然：G3 曲线（纯 SDR 帧旁路直通，UI 隐藏）
//! - 自定义：内容识别 + 用户自选 EV（-2.0~+2.0，UI 隐藏）
//!
//! 性能路径（相对 POC 增强）：INV 每像素查 f16 全域 s 表（构建 ~20ms 一次、按
//! white_scale 缓存）替代对数插值——8.3MP 级映射提速一个量级；par_threads 动态
//! 并行度（<131072 像素串行、留 1 核给前台应用，POC capture/mod.rs 口径）。
//! G3 链路逐像素 oklab/powf 无 LUT（色度门依赖 RGB 三元组，非单变量函数），
//! 8.3MP 级几百 ms 级——自然档为用户主动选择，可接受。
//!
//! 输入输出契约：输入线性 scRGB FP16 RGBA（CapturedFrame.data）；输出**线性 SDR
//! 0~1 FP16 RGBA**（钳 1.0，未做 OETF）——OETF 由编码层按位深统一处理。

use std::sync::{Arc, LazyLock, Mutex};

use crate::core::config::ToneMapping;

/// scRGB 参考：线性 1.0 = 80 nits（POC SCRGB_NITS_PER_UNIT）
pub const SCRGB_NITS_PER_UNIT: f32 = 80.0;

/// L5（⑥）：映射工作线程降优先级——映射是后台角色，不得与交互主线程/被截图
/// 前台应用竞争 CPU（性能预算：空闲 CPU≈0%、运行期不干扰）。
fn set_thread_low_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// 并行度：小图串行（spawn 开销 > 计算收益）；大图按核数-1（截图工具是后台角色，
/// 给被截图的前台应用留 1 核，避免截图瞬间卡顿）。
pub fn par_threads(n_pixels: usize) -> usize {
    if n_pixels < 131_072 {
        return 1;
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    cores.saturating_sub(1).max(1)
}

/// Auto HDR 逆变换中位曲线（12 场景 fit-curve 聚合，问题 #72）：
/// (HDR 亮度 scRGB, 游戏 SDR 线性亮度)，对数值域线性插值。
pub const INV_LUT: [(f32, f32); 145] = [
    (0.010000, 0.002762),
    (0.010519, 0.002901),
    (0.011064, 0.003046),
    (0.011638, 0.003199),
    (0.012241, 0.003359),
    (0.012876, 0.003528),
    (0.013543, 0.003705),
    (0.014245, 0.003891),
    (0.014984, 0.004086),
    (0.015761, 0.004291),
    (0.016578, 0.004506),
    (0.017438, 0.004732),
    (0.018342, 0.004970),
    (0.019293, 0.005219),
    (0.020293, 0.005481),
    (0.021346, 0.005756),
    (0.022452, 0.006044),
    (0.023617, 0.006337),
    (0.024841, 0.006642),
    (0.026129, 0.006991),
    (0.027484, 0.007351),
    (0.028909, 0.007720),
    (0.030408, 0.008107),
    (0.031985, 0.008514),
    (0.033643, 0.008941),
    (0.035387, 0.009397),
    (0.037222, 0.009881),
    (0.039152, 0.010388),
    (0.041182, 0.010922),
    (0.043318, 0.011484),
    (0.045564, 0.012074),
    (0.047926, 0.012695),
    (0.050411, 0.013348),
    (0.053025, 0.014034),
    (0.055774, 0.014755),
    (0.058666, 0.015514),
    (0.061708, 0.016311),
    (0.064908, 0.017150),
    (0.068273, 0.018031),
    (0.071813, 0.018975),
    (0.075537, 0.019976),
    (0.079453, 0.021028),
    (0.083573, 0.022137),
    (0.087906, 0.023303),
    (0.092464, 0.024531),
    (0.097258, 0.025762),
    (0.102301, 0.027027),
    (0.107606, 0.028353),
    (0.113185, 0.029766),
    (0.119054, 0.031297),
    (0.125227, 0.032737),
    (0.131720, 0.034597),
    (0.138550, 0.036375),
    (0.145733, 0.038245),
    (0.153290, 0.040211),
    (0.161238, 0.042278),
    (0.169598, 0.044451),
    (0.178392, 0.046718),
    (0.187641, 0.049074),
    (0.197371, 0.051510),
    (0.207604, 0.054066),
    (0.218369, 0.056750),
    (0.229691, 0.059566),
    (0.241601, 0.062522),
    (0.254128, 0.065625),
    (0.267305, 0.068882),
    (0.281164, 0.072301),
    (0.295743, 0.075945),
    (0.311077, 0.079926),
    (0.327207, 0.083692),
    (0.344172, 0.087732),
    (0.362018, 0.091980),
    (0.380789, 0.096434),
    (0.400533, 0.101104),
    (0.421300, 0.106103),
    (0.443145, 0.111390),
    (0.466122, 0.116783),
    (0.490291, 0.122415),
    (0.515713, 0.128318),
    (0.542452, 0.134220),
    (0.570579, 0.140602),
    (0.600163, 0.147376),
    (0.631282, 0.153763),
    (0.664014, 0.160422),
    (0.698444, 0.167619),
    (0.734658, 0.176487),
    (0.772750, 0.184469),
    (0.812818, 0.192813),
    (0.854963, 0.201533),
    (0.899293, 0.210648),
    (0.945921, 0.220175),
    (0.994968, 0.230134),
    (1.046557, 0.240542),
    (1.100821, 0.250330),
    (1.157899, 0.261600),
    (1.217937, 0.272689),
    (1.281087, 0.281606),
    (1.347512, 0.292876),
    (1.417381, 0.304033),
    (1.490872, 0.315063),
    (1.568175, 0.326494),
    (1.649485, 0.338340),
    (1.735011, 0.350351),
    (1.824972, 0.362673),
    (1.919598, 0.375705),
    (2.019129, 0.389128),
    (2.123822, 0.402374),
    (2.233943, 0.413576),
    (2.349774, 0.429158),
    (2.471_61, 0.442765),
    (2.599764, 0.456977),
    (2.734562, 0.473338),
    (2.876_35, 0.488823),
    (3.025_49, 0.504575),
    (3.182363, 0.520744),
    (3.347369, 0.537980),
    (3.520931, 0.556255),
    (3.703493, 0.574730),
    (3.895_52, 0.593776),
    (4.097504, 0.612830),
    (4.309961, 0.630218),
    (4.533434, 0.646029),
    (4.768494, 0.662237),
    (5.015742, 0.678853),
    (5.275_81, 0.695921),
    (5.549362, 0.713418),
    (5.837098, 0.731355),
    (6.139754, 0.749742),
    (6.458102, 0.767877),
    (6.792957, 0.785691),
    (7.145174, 0.803178),
    (7.515653, 0.820760),
    (7.905342, 0.838016),
    (8.315237, 0.851375),
    (8.746384, 0.864863),
    (9.199887, 0.877542),
    (9.676904, 0.888481),
    (10.178655, 0.899557),
    (10.706421, 0.910771),
    (11.261553, 0.922125),
    (11.845468, 0.933620),
    (12.459659, 0.945941),
    (13.105697, 1.000000),
    (13.785231, 1.000000),
    (14.5, 1.0),
];

/// LUT 查询：对数值域线性插值；端点外阴影线性延伸、高光钳制 1.0（POC 同语义）。
pub fn inv_lut_lookup(y: f32) -> f32 {
    if y <= 0.0 {
        return 0.0;
    }
    if y < INV_LUT[0].0 {
        return y * (INV_LUT[0].1 / INV_LUT[0].0);
    }
    if y >= INV_LUT[INV_LUT.len() - 1].0 {
        return 1.0;
    }
    let ly = y.ln();
    let mut lo = 0usize;
    let mut hi = INV_LUT.len() - 1;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if INV_LUT[mid].0 <= y {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let (x0, y0) = INV_LUT[lo];
    let (x1, y1) = INV_LUT[hi];
    let t = (ly - x0.ln()) / (x1.ln() - x0.ln());
    (y0.ln() * (1.0 - t) + y1.ln() * t).exp()
}

/// 帧内容类型（内容识别：SDR vs HDR，2026-10-21 双管线收敛后二值化——
/// AHDR/THDR/Mixed 细分连根删除，处理层只认 SDR 直通 / HDR(INV)）。
/// 信号依据（scRGB 绝对亮度域）：
/// - HDR 帧：参考白被抬升（Auto HDR 场景）或有真高光余量（原生 HDR 内容）
/// - 纯 SDR 帧：峰值 ≤1.2×白点（HDR 屏上的 SDR 桌面/番剧视频，未经任何抬升）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Hdr,
    PureSdr,
}

/// 【实验开关 2026-10-09 用户实机取样用 → 2026-10-12 判定层大改落地后关闭】
/// HDR 屏内容识别断开：detect 分类恒 HDR——PureSdr 直通旁路、
/// Natural 档「纯 SDR 帧直通旁路」同步关闭（SDR 内容也走映射）。批12 新判据
/// （任务A/B + 置信度 + 兜底）接管后开关关闭恢复直通路由；机制保留至阶段7
/// 清理（计划 7.1）。动态 ws 后 kind 不影响 INV 缩放（white_ref/peak 帧实测）。
pub const HDR_SCREEN_FORCE_HDR: bool = false;

impl FrameKind {
    pub fn desc(&self) -> &'static str {
        match self {
            FrameKind::Hdr => "HDR",
            FrameKind::PureSdr => "纯SDR",
        }
    }
}

/// #75 内容识别完整结果：分类 + 特征占比 + 帧峰值 + 动态白参照。
#[derive(Debug, Clone, Copy)]
pub struct FrameDetect {
    pub kind: FrameKind,

    /// 帧亮度峰值（scRGB）
    pub peak: f32,
    /// 动态白参照（scRGB）：全像素亮度 p99（主体分布代表，2026-10-10 主体口径）
    pub white_ref: f32,
    /// 全量帧统计（2026-10-12 判定层大改：一次采样多统计量）
    pub stats: FrameStats,
    /// 任务A 判定（SDR vs HDR，含置信度）
    pub task_a: TaskA,
}

// ===== 判定层大改（2026-10-12 批12：按屏条件化 + 多维联合 + 置信度三档；
//       2026-10-21 双管线收敛：任务B AHDR/THDR 细分连根删除）=====
//
// 判据依据：`判据树全量验证报告_173帧跨屏_20261011.md`（173 帧按屏 LOO-CV）：
// - 任务A（SDR vs HDR）：屏0 92.4% / 屏1 90.6% / jxr 90.5%——物理锚前置 +
//   按屏多维联合树，可落地 v3；
// - 一切阈值①按帧 white 相对化②按屏峰倍率条件化；验证口径=按屏 LOO-CV。
// 旧绝对阈值判据（白峰带 11.6~14.2 / 高光>14.5）跨屏失效，本日起判定不消费
// （ra/rh 仅日志保留），PureSdr 直通路由由任务A 接管。
// 任务B（AHDR vs THDR：屏0 屏峰带 94.9% / 屏1 多维联合 78.2%）因处理层
// 双管线收敛（v9.0·2026-10-21 用户拍板）无消费方——连根删除，不预留。

/// 判定置信度三档（任务 A/B 分开定义，2026-10-12 计划 1.5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    High,
    Medium,
    Low,
}

impl Confidence {
    pub fn desc(&self) -> &'static str {
        match self {
            Confidence::High => "High",
            Confidence::Medium => "Medium",
            Confidence::Low => "Low",
        }
    }
}

/// 任务A 判定结果（SDR vs HDR）。
#[derive(Debug, Clone, Copy)]
pub struct TaskA {
    /// 树判定原值（Low 兜底见 detect_frame_kind 的 kind 汇总，不覆盖此字段）
    pub is_hdr: bool,
    /// 置信度：物理锚命中=High；接近分裂面=Medium；误差核=Low
    pub conf: Confidence,
    /// 判定理由（日志可归因）
    pub reason: &'static str,
}

/// 帧统计（方案 8.2 FrameStats 对齐；一次采样全量产出；负分量用原始 f16 不钳）。
#[derive(Debug, Clone, Copy)]
pub struct FrameStats {
    /// 帧亮度峰值（scRGB，钳后分量）
    pub peak: f32,
    /// 动态白参照（全像素亮度 p99，主体口径）
    pub white_ref: f32,
    /// 负分量占比 %（原始 f16，阈值 -1e-4 防量化噪声）
    pub frac_neg: f32,
    /// 饱和度 mean/p50（钳后分量 (max-min)/max）
    pub sat_mean: f32,
    pub sat_p50: f32,
    /// 过白占比 %（y > 1.15×white）
    pub over_white: f32,
}

/// 屏峰倍率分段（按屏条件化）：屏峰/sdr_white > 2× 用屏0 形态（屏峰远高于内容
/// 亮度，AHDR 白抬升钉屏峰带）；≤2× 用屏1 形态（多维联合）。
const HIGH_PEAK_RATIO: f32 = 2.0;
/// 任务A 物理锚（跨屏稳健，173 帧按屏 LOO 裁定 v3）
const A_FRAC_NEG_PCT: f32 = 0.1; // frac_neg > 0.1% → HDR（scRGB 负分量物理标记）
/// 过白独立锚（定稿 8.3「跨屏稳健」）：y > 1.15×white 占比 > 0.5% → HDR
const A_OVER_WHITE_PCT: f32 = 0.5;
const A_PEAK_RATIO: f32 = 2.5; // peak/white > 2.5 → HDR（5.5 下修，修 190924；两屏 SDR 峰值已复核 <2.5）
/// 峰值下界（2026-10-13 回归修复）：peak/white < 1.2 且低饱和主体 = 帧亮度域不超
/// SDR 白范围且无高饱和色度分量（旧「纯 SDR 帧：峰值 ≤1.2×白点」语义，批12
/// 判据树重构丢失——Qoder 等纯 SDR 内容落屏0 低饱和叶 p99w<0.845 被误判 HDR
/// → INV 压暗，用户实锤）。门闩用 sat_p50（主体饱和中位）——高饱和帧（如饱和
/// 红分量 1.2×白点但亮度 0.47 的低峰原生 HDR，测试 4c）与低屏峰误差核（
/// sat_p50>0.4 不可分区，测试 feed_records_kind_from_content）保留 HDR 路由。
const A_SDR_PEAK_RATIO: f32 = 1.2;
/// 任务A 屏0（高屏峰）形态
const A_P0_SAT_MEAN_LO: f32 = 0.334;
const A_P0_SAT_MEAN_HI: f32 = 0.400;
const A_P0_P99_RATIO: f32 = 0.845;
/// 任务A 屏1（低屏峰）形态
const A_P1_SAT_P50: f32 = 0.221;
const A_P1_PEAK_LO: f32 = 0.968;
const A_P1_PEAK_HI: f32 = 0.988;
/// 任务A 低屏峰误差核（已知不可分区：221615/222639/213057 类——高饱和 +
/// overW≈0 + frac≈0 + peak≈white 与中亮 THDR 数值撞车，诚实降 Low）
const A_P1_ERR_SAT_P50: f32 = 0.4;
const A_P1_ERR_PEAK_LO: f32 = 0.95;
const A_P1_ERR_PEAK_HI: f32 = 1.05;
/// 任务B 常量已删（2026-10-21 双管线收敛：AHDR/THDR 细分连根删除）。
/// 置信度「接近分裂面」初值：到最近分裂面的归一化距离 < 12% → Medium
/// （屏0 任务B 边界薄 0.32~0.38 相对阈值仅 3~6%，全覆盖；实机微调待做）
const CONF_NEAR: f32 = 0.12;

/// 任务A 判定（SDR vs HDR）：物理锚前置（跨屏稳健）→ 按屏峰倍率分段多维联合树。
/// 置信度：物理锚命中=High；纯度100%叶远离分裂面=High；接近分裂面（归一化距离
/// <12%）=Medium；低纯度叶恒 Medium（诚实）；低屏峰误差核（不可分区碰撞）=Low。
pub fn judge_task_a(s: &FrameStats, white: f32, screen_peak_ratio: f32) -> TaskA {
    let mut out = if !s.sat_mean.is_finite() {
        // 统计无效（全黑/全无效像素）→ 保守默认 HDR（旧语义：弱证据保守回 INV）
        TaskA { is_hdr: true, conf: Confidence::Low, reason: "统计无效兜底" }
    } else if s.frac_neg > A_FRAC_NEG_PCT {
        // 物理锚 1：真实负分量（scRGB 物理标记，暗 HDR 帧不漏判）
        TaskA { is_hdr: true, conf: Confidence::High, reason: "物理锚:负分量" }
    } else if s.over_white > A_OVER_WHITE_PCT {
        // 物理锚 2：过白占比（定稿 8.3 跨屏稳健）
        TaskA { is_hdr: true, conf: Confidence::High, reason: "物理锚:过白" }
    } else {
        let pw = s.peak / white.max(1e-3);
        if pw > A_PEAK_RATIO {
            // 物理锚 3：峰值保护
            TaskA { is_hdr: true, conf: Confidence::High, reason: "峰值保护" }
        } else if pw < A_SDR_PEAK_RATIO && s.sat_p50 < A_P1_ERR_SAT_P50 {
            // 物理锚 4（回归修复）：峰值低于 1.2×白点且主体低饱和 = 纯 SDR 亮度域
            // （无负分量/无过白已由锚 1/2 排除；高饱和低亮帧保留 HDR 路由）→
            // SDR 直通
            TaskA { is_hdr: false, conf: Confidence::High, reason: "峰值下界:SDR域" }
        } else if screen_peak_ratio > HIGH_PEAK_RATIO {
            if s.sat_mean < A_P0_SAT_MEAN_LO {
                // 屏0（高屏峰）形态：sat_mean 两级 + 低饱和区看 p99/w
                let p99w = s.white_ref / white.max(1e-3);
                if p99w < A_P0_P99_RATIO {
                    // 纯度 50% 叶：恒 Medium（诚实）
                    TaskA { is_hdr: true, conf: Confidence::Medium, reason: "按屏树:屏0形态" }
                } else {
                    let d = (p99w - A_P0_P99_RATIO) / A_P0_P99_RATIO;
                    TaskA {
                        is_hdr: false,
                        conf: if d < CONF_NEAR { Confidence::Medium } else { Confidence::High },
                        reason: "按屏树:屏0形态",
                    }
                }
            } else if s.sat_mean < A_P0_SAT_MEAN_HI {
                // 纯度 67% 窄带叶：恒 Medium（诚实）
                TaskA { is_hdr: true, conf: Confidence::Medium, reason: "按屏树:屏0形态" }
            } else {
                let d = (s.sat_mean - A_P0_SAT_MEAN_HI) / A_P0_SAT_MEAN_HI;
                TaskA {
                    is_hdr: true,
                    conf: if d < CONF_NEAR { Confidence::Medium } else { Confidence::High },
                    reason: "按屏树:屏0形态",
                }
            }
        } else {
            // 屏1（低屏峰）形态：sat_p50 首切 + peak/w 窄带
            if s.sat_p50 < A_P1_SAT_P50 {
                let d = (A_P1_SAT_P50 - s.sat_p50) / A_P1_SAT_P50;
                TaskA {
                    is_hdr: false,
                    conf: if d < CONF_NEAR { Confidence::Medium } else { Confidence::High },
                    reason: "按屏树:屏1形态",
                }
            } else if pw < A_P1_PEAK_LO {
                let d = (A_P1_PEAK_LO - pw) / A_P1_PEAK_LO;
                TaskA {
                    is_hdr: true,
                    conf: if d < CONF_NEAR { Confidence::Medium } else { Confidence::High },
                    reason: "按屏树:屏1形态",
                }
            } else if pw < A_P1_PEAK_HI {
                // 窄带 [0.968,0.988) 叶：恒 Medium（带薄 0.02）
                TaskA { is_hdr: false, conf: Confidence::Medium, reason: "按屏树:屏1形态" }
            } else {
                let d = (pw - A_P1_PEAK_HI) / A_P1_PEAK_HI;
                TaskA {
                    is_hdr: true,
                    conf: if d < CONF_NEAR { Confidence::Medium } else { Confidence::High },
                    reason: "按屏树:屏1形态",
                }
            }
        }
    };
    // 低屏峰误差核：已知不可分区（高饱和 SDR vs 中亮 THDR 数值撞车，任何兜底
    // 条件都会误杀屏1 中亮 THDR 帧）→ 诚实降 Low（维持树判定，仅置信度）
    if screen_peak_ratio <= HIGH_PEAK_RATIO && out.conf != Confidence::High {
        let pw = s.peak / white.max(1e-3);
        if (A_P1_ERR_PEAK_LO..=A_P1_ERR_PEAK_HI).contains(&pw)
            && s.sat_p50 > A_P1_ERR_SAT_P50
            && s.over_white <= A_OVER_WHITE_PCT
            && s.frac_neg <= A_FRAC_NEG_PCT
        {
            out.conf = Confidence::Low;
        }
    }
    out
}

// judge_task_b（任务B·AHDR vs THDR 细分）已删——2026-10-21 双管线收敛
// （v9.0 用户拍板）：处理层只认 SDR 直通 / HDR(INV)，无消费方即连根删除。

/// #75 内容识别（2026-10-12 判定层大改 1.1~1.6：一次采样多统计量 + 任务A
/// 判据 + 兜底；2026-10-21 双管线收敛：任务B 连根删除）。输入为线性 scRGB
/// FP16 RGBA 数据切片（capture 链零转换，负分量保留）。统计口径对齐方案
/// 8.2 FrameStats：负分量用原始 f16 不钳（阈值 -1e-4 防 f16 量化噪声——
/// detect 内部钳已删）；饱和度/亮度/峰值用钳后分量（≥0）。white_ref = 全像
/// 素亮度 p99（主体口径，2026-10-10 v7 裁定）。
/// screen_peak_nits：所在屏 HDR 峰值（nits）——按屏峰倍率条件化判据
/// （屏峰/sdr_white > 2× 屏峰带式 / ≤2× 多维联合式）；未知屏传 ≤0 走低屏峰
/// 保守形态。kind 二值（Hdr/PureSdr）只服务路由与日志。
pub fn detect_frame_kind(
    data: &[half::f16],
    sdr_white_nits: f32,
    screen_peak_nits: f32,
) -> FrameDetect {
    let white = sdr_white_nits / 80.0; // scRGB SDR 白点（240 nits → 3.0）
    // 屏峰倍率（按屏条件化锚）：屏峰相对 SDR 白点倍数——屏0 1086.9/80≈13.6×
    // （高屏峰带式）、屏1 455.5/240≈1.9×（低屏峰多维联合）。
    let screen_peak_ratio = if sdr_white_nits > 0.0 {
        screen_peak_nits / sdr_white_nits
    } else {
        0.0
    };
    let n = data.len() / 4;
    let step = (n / 65536).max(1);
    let total = n.div_ceil(step).max(1) as f32;

    let mut peak = 0.0_f32;
    let mut ys: Vec<f32> = Vec::with_capacity(n.div_ceil(step)); // 亮度（p99 源）
    let mut sats: Vec<f32> = Vec::with_capacity(n.div_ceil(step)); // 饱和度（钳后分量）
    let mut neg_cnt = 0usize; // 负分量像素（原始 f16，-1e-4 阈值）
    let mut over_white_cnt = 0usize; // y > 1.15×white

    for i in (0..n).step_by(step) {
        let p = &data[i * 4..i * 4 + 3];
        // 负分量统计用原始 f16 不钳（scRGB 物理标记——detect 内部钳已删，
        // 计划 1.1；capture 链 wgc/dxgi 已查证零钳制）
        let r_raw = p[0].to_f32();
        let g_raw = p[1].to_f32();
        let b_raw = p[2].to_f32();
        let r = r_raw.max(0.0);
        let g = g_raw.max(0.0);
        let b = b_raw.max(0.0);
        if !(r.is_finite() && g.is_finite() && b.is_finite()) {
            continue;
        }
        let mn_raw = r_raw.min(g_raw).min(b_raw);
        if mn_raw < -1e-4 {
            neg_cnt += 1;
        }

        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        peak = peak.max(y);
        ys.push(y);

        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        if mx > 1e-6 {
            sats.push((mx - mn) / mx);
        }
        if y > white * 1.15 {
            over_white_cnt += 1;
        }

    }
    // 分位辅助（升序切片；空切片返回 0）
    let quantile = |sorted: &[f32], q: f32| -> f32 {
        if sorted.is_empty() {
            0.0
        } else {
            sorted[(((sorted.len() - 1) as f32) * q).round() as usize]
        }
    };
    // 动态白参照（2026-10-10 主体口径，v7 目视裁定）：全像素亮度 p99 代表主体
    // 亮度分布——同场景帧对 p99 一致（差 <2%），旧口径受天空/UI 构图影响差 4 倍
    // → ws 差 1.3 倍 → 有 UI 帧整图偏暗。p99 口径帧对 ws 收敛（差 ≤1 码）。
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let white_ref = quantile(&ys, 0.99);
    // 饱和度分位（钳后分量 (max-min)/max）；空（全黑/全无效像素）→ NaN 诚实标注
    sats.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let stats = FrameStats {
        peak,
        white_ref,
        frac_neg: neg_cnt as f32 / total * 100.0,
        sat_mean: if sats.is_empty() {

            f32::NAN
        } else {
            sats.iter().sum::<f32>() / sats.len() as f32
        },
        sat_p50: quantile(&sats, 0.5),
        over_white: over_white_cnt as f32 / total * 100.0,

    };
    // 任务A（SDR vs HDR）兜底（计划 1.6）：任务A Low（误差核不可分区）→
    // 默认 HDR。被设置层强制时不走此兜底（阶段2）。任务B（AHDR/THDR 细分）
    // 已于 2026-10-21 双管线收敛连根删除——处理层只认 SDR 直通 / HDR(INV)。
    let task_a = judge_task_a(&stats, white, screen_peak_ratio);
    let is_hdr = task_a.conf == Confidence::Low || task_a.is_hdr;
    let kind = if is_hdr { FrameKind::Hdr } else { FrameKind::PureSdr };
    FrameDetect {
        kind,

        peak,
        white_ref,
        stats,
        task_a,
    }
}

/// INV LUT 缓存类型：white_scale 位模式 → f16 全域 s 表。
type InvLutCache = Mutex<Vec<(u32, Arc<[f32; 65536]>)>>;

/// INV 映射的 f16 全域 s 表：s[bits] = inv_lut_lookup(y)/y（y = 亮度 × white_scale 经
/// f16 量化——表索引位模式，与输出同一精度层）。每像素查表替代对数插值，提速一个
/// 量级；按 white_scale 位模式缓存（不同屏白点不同，一表一尺；构建 ~20ms 一次）。
pub(crate) fn inv_s_lut(white_scale: f32) -> Arc<[f32; 65536]> {
    static CACHE: LazyLock<InvLutCache> = LazyLock::new(|| Mutex::new(Vec::new()));
    let key = white_scale.to_bits();
    let mut cache = CACHE.lock().unwrap();
    if let Some((_, lut)) = cache.iter().find(|(k, _)| *k == key) {
        return lut.clone();
    }
    let mut lut = Box::new([0.0f32; 65536]);
    // 白点归一（2026-09-20 目视+自检验证基线）：索引即 y=luma×white_scale 的位模式
    // （与消费点 s_lut[f16(y).bits] 同域），值乘回 white_scale → out_luma=LUT(y)
    // 白点不变。HEAD 旧版索引用未缩放 v 与消费点错位 = 80nits 压暗 BUG，勿回退。
    for bits in 0..65536u32 {
        let y = half::f16::from_bits(bits as u16).to_f32();
        lut[bits as usize] =
            if y.is_finite() && y > 1e-6 { inv_lut_lookup(y) / y * white_scale } else { 0.0 };
    }
    let arc: Arc<[f32; 65536]> = Arc::from(lut);
    cache.push((key, arc.clone()));
    arc
}

/// INV 白点缩放单一真源（2026-10-10 动态化重构，废 2026-09-25 kind 恒定分治）：
/// 旧四值 kind 分治（AutoHdr→240/白点、NativeHdr→恒 1.0）依赖跨屏绝对阈值，且恒 1.0
/// 使 TrueHDR 白点码值仅 132~168 偏暗（用户目视实锤）。改为帧内容实测：
/// ws = max(1.0, min(2.0/white_ref, 14.5/peak))（2026-10-10 v7 主体口径目视裁定）。
/// - 2.0/white_ref：white_ref = 全像素亮度 p99（主体亮度分布代表）。旧口径「超白
///   中性像素中位数」测画面亮区构成（天空是否在画内），同场景帧对差 4 倍 → 有 UI
///   帧整图偏暗 14~15 码；p99 口径帧对 ws 收敛差 ≤1 码（用户目视差异不可见）；
/// - max(1.0)：TrueHDR 下限——p99>2.0 的高峰帧保持 1.0 绝对域（212 基线不回退）；
/// - 14.5/peak：峰值保护——峰值映射不越 LUT 顶键 14.5，防削顶过曝（K/p99 对极暗
///   帧会爆炸，峰约束接管）；
///
/// 2.0 / 14.5 是 LUT 曲线本体标定常数（scRGB 域锚点），非按内容/屏幕定的恒定值。
/// 全部 INV 入口（build_inv_map / tonemap_fp16_frame / tonemap_auto）
/// 共用此函数，杜绝各处重推 ws 造成口径漂移（pub：导出/分析 example 同源调用）。
pub fn dynamic_white_scale(white_ref: f32, peak: f32) -> f32 {
    // 无有效参照（全黑/空帧）兜底：ws=1.0 绝对域 1:1（LUT 低端乘 1 无放大）
    let mut ws = 1.0;
    if white_ref > 1e-4 {
        ws = (2.0 / white_ref).max(1.0);
    }
    if peak > 1e-4 {
        ws = ws.min(14.5 / peak);
    }
    ws
}

/// 模式 INV（问题 #72 结构性方案）：Auto HDR 逆变换，还原游戏原生 SDR。
/// 每像素：s = LUT(Y)/Y，RGB 等比乘 s（保持色度比，与 Auto HDR 色相不变性质一致）。
/// 输入线性 scRGB FP16，输出线性 SDR 0~1 FP16（钳 1.0）。
/// white_scale 由 dynamic_white_scale(white_ref, peak) 单一真源给出（勿在此重推）。
/// adj：用户调整包——EV 增益（ev_gain_for·Y 与 si 同乘 gain 平衡·2026-10-22
/// 三修：灰阶 out = LUT(luma×ws×G)——曝光补偿「内容亮度 ×2^EV 后进曲线」的
/// 完整实现·单乘 Y 变暗/单乘 si 输出域乘死白）+ 尾段对比度/饱和度（cs_ab）+
/// 3.4c 暗部/高光（sh_ab·si 缩放后 sh_curve 亮度曲线·与 tone_map_pixel INV
/// 分支逐字同式——S6 整帧版补齐 2026-10-21，消除显示链与导出链 sh/EV 分裂）。
pub fn tonemap_mode_inv(
    data: &[half::f16],
    white_scale: f32,
    adj: &ToneAdj,
) -> Vec<half::f16> {
    let s_lut = inv_s_lut(white_scale);
    let cs = cs_ab(adj); // 3.4b 对比度+饱和度尾段（恒等时 apply_cs 逐像素早退）
    let (shadows, highlights) = sh_ab(adj); // 3.4c 暗部/高光（非 Custom 恒 (0,0)）
    let gain = ev_gain_for(adj.mode, adj.ev); // EV 增益（与 tone_map_pixel INV 分支同源·Y 与 si 同乘平衡）
    let total = data.len() / 4;
    let threads = par_threads(total);
    let chunk = total.div_ceil(threads * 4);
    let mut out = vec![half::f16::ZERO; data.len()];
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for (src, dst) in data.chunks(chunk * 4).zip(out.chunks_mut(chunk * 4)) {
            let s_lut = s_lut.clone();
            handles.push(s.spawn(move || {
                set_thread_low_priority();
                for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                    // NaN/inf 经 f32::max 置 0（与 POC 串行版语义一致）
                    let r = s[0].to_f32().max(0.0);
                    let g = s[1].to_f32().max(0.0);
                    let b = s[2].to_f32().max(0.0);
                    // P0：EV/暗部/高光都在映射前、场景线性域处理；中间不 clamp。
                    let (mut r, mut g, mut b) = (r * gain, g * gain, b * gain);
                    let mut y = (0.2126 * r + 0.7152 * g + 0.0722 * b) * white_scale;
                    let k = scene_sh_gain(y, shadows, highlights);
                    r *= k;
                    g *= k;
                    b *= k;
                    y *= k;
                    // 场景亮度经 f16 量化查 s 表（s 表已是 LUT(y)/y 的比例）。
                    let si = s_lut[half::f16::from_f32(y).to_bits() as usize];
                    let (r, g, b) = (r * si, g * si, b * si);
                    // 3.4b：尾段对比度+饱和度（与 tone_map_pixel 同口径·恒等早退）
                    let (r, g, b) = apply_cs(cs, r, g, b);
                    d[0] = half::f16::from_f32(r);
                    d[1] = half::f16::from_f32(g);
                    d[2] = half::f16::from_f32(b);
                    d[3] = s[3];
                }
            }));
        }
        for h in handles {
            h.join().expect("色调映射线程异常退出");
        }
    });
    out
}

/// 模式 SDR 直通（#75）：HDR 屏上的纯 SDR 内容线性直通——SDR 白 → 1.0（码值 255）。
/// 背景：INV 会把未经 Auto HDR 抬升的 SDR 内容压暗（3.0 scRGB → LUT 0.504 → 码值 188），
/// 纯 SDR 帧（桌面/番剧视频）应直通还原而非套用 Auto HDR 逆变换。
/// 纯 ×k 白点归一直通（2026-10-22 用户裁定）：自定义调整是 HDR→SDR 映射管线
/// 参数，仅对需要映射的场景生效——不需要映射的直通不用任何调整（EV/对比度/
/// 饱和度/暗部/高光全不套·四链统一；adj 仅保留签名与家族一致，不参与直通）。
pub fn tonemap_mode_pure_sdr(
    data: &[half::f16],
    sdr_white_nits: f32,
    adj: &ToneAdj,
) -> Vec<half::f16> {
    let _ = adj; // 直通不用调整（签名与 tonemap_mode_inv 家族对齐）
    let k = 80.0 / sdr_white_nits; // SDR 白点 → 1.0 线性缩放
    let total = data.len() / 4;
    let threads = par_threads(total);
    let chunk = total.div_ceil(threads * 4);
    let mut out = vec![half::f16::ZERO; data.len()];
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for (src, dst) in data.chunks(chunk * 4).zip(out.chunks_mut(chunk * 4)) {
            handles.push(s.spawn(move || {
                set_thread_low_priority();
                for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                    // NaN/inf 经 f32::max 置 0（与串行版语义一致）·纯 ×k 直通
                    d[0] = half::f16::from_f32((s[0].to_f32().max(0.0) * k).clamp(0.0, 1.0));
                    d[1] = half::f16::from_f32((s[1].to_f32().max(0.0) * k).clamp(0.0, 1.0));
                    d[2] = half::f16::from_f32((s[2].to_f32().max(0.0) * k).clamp(0.0, 1.0));
                    d[3] = s[3];
                }
            }));
        }
        for h in handles {
            h.join().expect("色调映射线程异常退出");
        }
    });
    out
}

/// FP16 原始域帧批量映射（单帧导出按内容判定分派）：kind 与 k（白点归一
/// 系数，SDR 屏恒 1）由调用点判定传入。反推 sdr_white = 80/k：
/// PureSdr → k 缩放直通；其余 → INV LUT。动态 ws 重构（2026-10-10）：INV 缩放
/// 由帧内容实测（detect 的 white_ref/peak → dynamic_white_scale），不再依赖
/// kind 恒定分治——SDR 屏调用点传 PureSdr 短路 detect（SDR 域检测语义不适用）。
/// screen_peak_nits：所在屏 HDR 峰值（内部 detect 只取 white_ref/peak，kind 与
/// 任务判据被丢弃——调用点无屏参数时传 0.0 走低屏峰保守形态无害）。
/// adj：用户调整包（尾段对比度/饱和度·仅自定义档生效）。
/// 输出线性 SDR 0~1 FP16。
pub fn tonemap_fp16_frame(
    data: &[half::f16],
    kind: FrameKind,
    k: f32,
    adj: &ToneAdj,
    screen_peak_nits: f32,
) -> Vec<half::f16> {
    let sdr_white = 80.0 / k;
    // 【实验开关】识别断开：分类恒 HDR（const 条件编译期消除）。动态 ws 后
    // kind 不影响 INV 缩放，开关仅强制关闭 PureSdr 直通（SDR 内容也走 INV）。
    let kind = if HDR_SCREEN_FORCE_HDR {
        FrameKind::Hdr
    } else {
        kind
    };
    match kind {
        FrameKind::PureSdr => tonemap_mode_pure_sdr(data, sdr_white, adj),
        _ => {
            let det = detect_frame_kind(data, sdr_white, screen_peak_nits);
            tonemap_mode_inv(data, dynamic_white_scale(det.white_ref, det.peak), adj)
        }
    }
}

/// 主链路色调映射（#73/#75 + 2026-09 收敛裁定）：内容识别 + 自动选路径——
/// 纯 SDR 帧直通，HDR 统一走 INV 主链路
/// （单链路 INV；无源码回退分支）。
/// screen_peak_nits：所在屏 HDR 峰值（判定层按屏条件化；未知屏传 0.0）。
/// adj：用户调整包（尾段对比度/饱和度·仅自定义档生效）。
/// 返回 (识别类型, 映射后线性 SDR 0~1 FP16)。
pub fn tonemap_auto(
    data: &[half::f16],
    sdr_white_nits: f32,
    adj: &ToneAdj,
    screen_peak_nits: f32,
) -> (FrameKind, Vec<half::f16>) {
    let det = detect_frame_kind(data, sdr_white_nits, screen_peak_nits);
    let ws = dynamic_white_scale(det.white_ref, det.peak);
    crate::nlog!(
        "内容识别: {}（[judge] 判定为 {}·{}·{}；负分量{:.2}% 过白{:.2}% 峰值{:.2} scRGB，白参照{:.2} ws{:.3}）",
        det.kind.desc(),
        if det.task_a.is_hdr { "HDR" } else { "SDR" },
        det.task_a.conf.desc(),
        det.task_a.reason,
        det.stats.frac_neg,
        det.stats.over_white,
        det.peak,
        det.white_ref,
        ws
    );
    let mapped = match det.kind {
        FrameKind::PureSdr => tonemap_mode_pure_sdr(data, sdr_white_nits, adj),
        // INV 主链路（2026-09 收敛裁定）：HDR 统一走
// Auto HDR 逆变换——参数以 Auto HDR 实测标定；ws 由 dynamic_white_scale 单一真源
        // （white_ref/peak 帧实测，2026-10-10 动态化）给出。
        _ => tonemap_mode_inv(data, ws, adj),
    };
    (det.kind, mapped)
}

// ===== 模式 G3（自然档，#70/#72 POC 定稿移植）=====
//
// 2026-09-02 恢复四档设置（用户指令，推翻总览 §13.4 裁定#6「仅自动」）：
// 自然档完整移植 POC 侧 tonemap_mode_g3（poc/scripts/src/tonemap.rs L1291+）：
// - G4 幂肩（mode_g4_knee）：渐近 1.0 永不硬饱和，高光层次保留
// - 绿 H-K 收敛：green_hk=0.0（绿色个性化全撤销，POC G_GREEN_HK 现状），结构保留
// - Mantiuk 2009 色度校正：cs=k^(s/3)，s=G_CHROMA_POW=0.7
// - 白热化暖化：高亮近白 B 乘性压降（黑体白热物理色）
// - soft_clip_srgb：恒亮度恒色相软剪收尾
// 纯 SDR 帧旁路（白点归一峰值 ≤1.05）与 G/G2 同约定。

/// G2 中段软压窗（sin² 钟形 [0.3,1.0]，POC 同值）。
const G_MID_COMP: f32 = 0.14;
/// G4 白点输出位（POC 原神基准定稿）。
const G_WHITE_OUT: f32 = 0.76;
/// G3 色度校正指数（POC G_CHROMA_POW 定稿）。
const G3_CHROMA_POW: f32 = 0.7;
/// H-K 色度门边界（缩放后 oklab 色度 C，发光体豁免 vs 绿主导触发）。
const HK_C_LO: f32 = 0.10;
const HK_C_HI: f32 = 0.15;
/// 白热化暖化：B 压降强度与 sig/色度窗（POC 定稿）。
const WARM_BETA: f32 = 0.15;
const WARM_SIG_LO: f32 = 2.5;
const WARM_SIG_HI: f32 = 3.5;
const WARM_C_LO: f32 = 0.05;
const WARM_C_HI: f32 = 0.12;

/// smoothstep 平滑阶跃（连续 C1 无硬切，项目统一「断层零容忍」窗形）。
fn sstep(x: f32, lo: f32, hi: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// oklab 色相余弦窗（环形距离，跨 ±180° 边界正确）。
fn hue_window(hue: f32, center: f32, half: f32) -> f32 {
    let mut d = (hue - center).abs();
    if d > 180.0 {
        d = 360.0 - d;
    }
    if d >= half {
        return 0.0;
    }
    let t = std::f32::consts::PI * d / half;
    0.5 * (1.0 + t.cos())
}

/// G4 幂函数肩部（POC mode_g4_knee）：sig≤1 白点内线性（含中段软压），
/// knee 指数过渡 [1,1.15]，肩部幂函数渐近 1.0 永不硬饱和（任意亮度保留
/// 可分辨层次——旧 G2 线性肩 sig≥4 全饱和纯白的根治）。
fn mode_g4_knee(sig: f32, white_out: f32) -> f32 {
    const KNEE_END: f32 = 1.15;
    const M_SHOULDER: f32 = 0.18; // 肩部起点斜率（POC #72b 实测校准）
    if sig <= 1.0 {
        let mid = {
            let t = std::f32::consts::PI * (sig - 0.3) / 0.7;
            let w = if sig > 0.3 && sig < 1.0 {
                t.sin() * t.sin()
            } else {
                0.0
            };
            G_MID_COMP * w
        };
        return (sig - mid) * white_out;
    }
    // knee 指数过渡（白点斜率 white_out → M_SHOULDER，严格单调无过冲）
    let k = -(M_SHOULDER / white_out).ln() / (KNEE_END - 1.0);
    let a = white_out / k;
    let y_k = white_out + a * (1.0 - (-k * (KNEE_END - 1.0)).exp());
    if sig <= KNEE_END {
        return white_out + a * (1.0 - (-k * (sig - 1.0)).exp());
    }
    // 幂函数肩部：C1 衔接（端点斜率 = M_SHOULDER），渐近 1.0 永不饱和
    let p = M_SHOULDER * KNEE_END / (1.0 - y_k);
    1.0 - (1.0 - y_k) * (sig / KNEE_END).powf(-p)
}

/// linear sRGB/scRGB → oklab（Björn Ottosson 2021-01-25 官方矩阵）。
fn linear_to_oklab(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    (
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    )
}

/// oklab → linear sRGB（官方逆矩阵）。
fn oklab_to_linear(lab_l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let l = lab_l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m = lab_l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s = lab_l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l, m, s) = (l * l * l, m * m * m, s * s * s);
    (
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.0041960863 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    )
}

/// 恒亮度恒色相软剪（POC #38）：输出仍超 sRGB 边界时，oklab 亮度不变、色度
/// 方向不变，沿 (a,b) 方向二分收缩至 RGB 全 ≤1。仅超界像素调用。
fn soft_clip_srgb(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    if r <= 1.0 && g <= 1.0 && b <= 1.0 {
        return (r, g, b);
    }
    let (l, a, bb) = linear_to_oklab(r, g, b);
    let mut lo = 0.0_f32; // m=0：灰（必界内）
    let mut hi = 1.0_f32; // m=1：原色（超界）
    for _ in 0..14 {
        let m = 0.5 * (lo + hi);
        let (rr, gg, b2) = oklab_to_linear(l, a * m, bb * m);
        if rr <= 1.0 && gg <= 1.0 && b2 <= 1.0 {
            lo = m;
        } else {
            hi = m;
        }
    }
    oklab_to_linear(l, a * lo, bb * lo)
}


/// 模式 G3（自然档）逐像素链路（POC tonemap_mode_g3 内核）：输入 scRGB 绝对
/// 亮度域（r/g/b ≥ 0），输出线性 SDR 0~1。scale_w = 80/sdr_white（白点归一）。
/// 白点归一 → G4 幂肩 → 绿 H-K（green_hk=0 中性）→ Mantiuk 色度校正 cs=k^(s/3)
/// → 白热化暖化 → soft_clip_srgb。
#[inline]
pub fn g3_map_pixel(scale_w: f32, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let r = r * scale_w;
    let g = g * scale_w;
    let b = b * scale_w;
    let sig = r.max(g).max(b).max(1e-6);
    // a) 亮度链：G4 幂函数肩部（#72 高光永不硬饱和）
    let y_knee = mode_g4_knee(sig, G_WHITE_OUT);
    // b) 绿色高光 H-K 收敛（结构保留；green_hk=0 中性化后为恒等）
    let (_l0, a0, b0) = linear_to_oklab(r, g, b);
    let hue = b0.atan2(a0).to_degrees();
    let green_w = hue_window(hue, 135.0, 40.0);
    let k0 = y_knee / sig;
    let (_l1, a1, b1) = linear_to_oklab(r * k0, g * k0, b * k0);
    let c_gate = sstep((a1 * a1 + b1 * b1).sqrt(), HK_C_LO, HK_C_HI);
    let wt = ((sig - 0.55) / 0.55).clamp(0.0, 1.0);
    let w_tail = wt * wt * (3.0 - 2.0 * wt);
    let y_g = y_knee * (1.0 - 0.0 * green_w * c_gate * w_tail);
    // c) 等比缩放（保比例保色相）
    let k = y_g / sig;
    let (ro, go, bo) = (r * k, g * k, b * k);
    // d) Mantiuk 色度校正：cs=k^(s/3)，OKLab 色度缩放（亮度压缩比的连续单调
    // 函数，色相保持、无门控）
    let cs = k.clamp(0.0, 1.0).powf(G3_CHROMA_POW / 3.0);
    let (l_o, a_o, b_o) = linear_to_oklab(ro, go, bo);
    let c_o = (a_o * a_o + b_o * b_o).sqrt();
    let (ro, go, bo) = oklab_to_linear(l_o, a_o * cs, b_o * cs);
    // e) 白热化暖化：高亮近白 B 乘性压降（黑体白热暖白物理色）
    let w_wh = sstep(sig, WARM_SIG_LO, WARM_SIG_HI);
    let w_c = 1.0 - sstep(c_o * cs, WARM_C_LO, WARM_C_HI);
    let warm = WARM_BETA * w_wh * w_c;
    let (ro, go, bo) = (ro, go, bo * (1.0 - warm));
    // f) 界内色不动；仍超界（饱和高光）→ 恒亮度恒色相软剪
    soft_clip_srgb(ro, go, bo)
}

/// 快照/成品图区域分派用的预计算映射：一次内容识别，多块/多线程共享。
/// （区域转换在行并行循环内逐像素映射，检测与 s 表只构建一次）
#[derive(Clone)]
pub struct InvMap {
    pub kind: FrameKind,
    /// PureSdr 直通缩放系数（k = 80/sdr_white）
    pub scale: f32,
    /// INV s 表（kind != PureSdr 时构建；PureSdr 直通不用表，不构建——
    /// 与主链路同口径，避免直通帧白花 ~20ms 建表）
    pub s_lut: Option<Arc<[f32; 65536]>>,
    /// 亮度白点缩放（INV 每像素 y = lum × white_scale）
    pub white_scale: f32,
    /// 色调映射档位（自动/明亮/自然/自定义）
    pub mode: ToneMapping,
    /// EV 增益 2^ev（明亮档固定 2.0；自定义档用户值；自动/自然 1.0）
    pub ev_gain: f32,
    /// 3.4b 对比度+饱和度尾段三常数（cs_ab 产出·仅 Custom 档生效·其余 (1,0,0) 恒等）
    pub cs: (f32, f32, f32),
    /// 3.4c 暗部/高光曲线参数（sh_ab 产出·仅 Custom 档非 (0,0)·(0,0) 恒等
    /// 走 else 分支与 INV 主链逐位等价——单测守护）
    pub shadows: f32,
    /// 3.4c 高光（同 shadows·sh_ab 产出）
    pub highlights: f32,
    /// 白点归一帧峰值（自然档纯 SDR 旁路判定）
    pub peak: f32,
}

/// EV 曝光增益（单一真源）：明亮档固定 2.0（+1 EV）；自定义档 2^ev（钳 ±5）；
/// 自动/自然档 1.0（无补偿）。build_inv_map（填入 InvMap.ev_gain）、部分映射
/// 非映射区直通（tonemap_partial_masked）共用——统一「直通含 EV」语义，消除
/// 多处实现分裂（旧：非映射区直通缺 ev_gain，Bright/Custom 档下与映射区及
/// 底图 pureSdr 预览不一致，2026-10-14 修复）。
pub fn ev_gain_for(mode: ToneMapping, ev: f32) -> f32 {
    match mode {
        ToneMapping::Bright => 2.0_f32.powf(1.0), // 预设 +1.0 EV
        ToneMapping::Custom => 2.0_f32.powf(ev.clamp(-5.0, 5.0)),
        _ => 1.0,
    }
}

/// 3.4b 色调映射用户调整参数包（config 快照传递载体·替代散传 (mode, ev) 对）：
/// mode/ev 原有语义不变；contrast/saturation = 自定义档对比度/饱和度
/// （1.0 恒等·范围 [0,2]·仅 Custom 档生效——与 EV 同族语义）；shadows/highlights
/// = 3.4c 暗部/高光（基于亮度的分段调整·范围 [-2,2]·仅 Custom 档生效·
/// 0 恒等——与 EV 同族语义）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneAdj {
    pub mode: ToneMapping,
    pub ev: f32,
    pub contrast: f32,
    pub saturation: f32,
    /// 暗部调整（3.4c·达芬奇 log 域分区乘性·范围 [-2,2]·0 = 无效果·+=提亮/
    /// -=压暗·与高光同式镜像同力度·2026-10-22 v6）
    pub shadows: f32,
    /// 高光调整（3.4c·达芬奇 log 域分区乘性·范围 [-2,2]·0 = 无效果·+=提亮/
    /// -=压缩·与暗部同式镜像同力度·2026-10-22 v6）
    pub highlights: f32,
}

impl Default for ToneAdj {
    /// 恒等调整（自动档·对比度/饱和度 1.0 = 无效果）。
    fn default() -> Self {
        Self {
            mode: ToneMapping::Auto,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 0.0,
            highlights: 0.0,
        }
    }
}

/// 3.4b 对比度+饱和度尾段三常数（单一真源·CPU 与 GPU 标注跟随共用）。
/// 查证门⑤裁定（2026-10-19）：对比度 = 线性 pivot `(x-0.5)·c+0.5`（Photoshop
/// 对比度滑块/UE CheapContrast 同族数学；否决 S 曲线——需 LUT/标定·违反三件套
/// 克制边界）；饱和度 = luma-mix `s·x+(1-s)·luma`（线性 RGB 域色度向量纯缩放 =
/// 色相严格不变；luma 用 Rec.709 权重与 tone_map_pixel 同口径）。复合（先对比度
/// 后饱和度）为线性变换：T(x) = A·x + B·luma(x)·1 + b·1，A=s·c、B=(1-s)·c、
/// b=0.5(1-c)。仅 Custom 档生效（非 Custom 恒等 (1,0,0)——与 ev_gain_for 同族）。
#[inline]
pub fn cs_ab(adj: &ToneAdj) -> (f32, f32, f32) {
    if !matches!(adj.mode, ToneMapping::Custom) {
        return (1.0, 0.0, 0.0);
    }
    let c = adj.contrast.clamp(0.0, 3.0);
    let s = adj.saturation.clamp(0.0, 2.0);
    (s * c, (1.0 - s) * c, 0.5 * (1.0 - c))
}

/// 3.4c 暗部/高光曲线参数（单一真源·CPU 与 GPU 标注跟随共用）：仅 Custom 档
/// 生效（非 Custom (0,0) 恒等——与 ev_gain_for/cs_ab 同族）。各钳 [-2,2]。
#[inline]
pub fn sh_ab(adj: &ToneAdj) -> (f32, f32) {
    if !matches!(adj.mode, ToneMapping::Custom) {
        return (0.0, 0.0);
    }
    (
        adj.shadows.clamp(-1.0, 1.0),
        adj.highlights.clamp(-1.0, 1.0),
    )
}

/// 3.4c 暗部/高光亮度曲线（v9.0 S6·2026-10-22 达芬奇 log 域分区乘性 v6）：
/// shadows/highlights 同式镜像（GPU 标注跟随同式·HLSL 直译同数学）。
/// 结构：out = l·exp4(k)，k = s·0.5·w_d + h·0.5·w_h（w_d=clamp(1-2l,0,1) 暗区
/// 线性权重·w_h=clamp(2l-1,0,1) 高区线性权重·两域不相交 l=0.5 处 k=0 恒等）。
/// **力度一致根因修复**（用户实锤「高光和暗部调整力度不一样」）：旧加性式
/// 相对变化率暗区 128%@l=0.1 vs 高区 11%@l=0.9 差 6 倍；乘性同系数 → log 域
/// 加量镜像（距中灰等距处乘性因子相同）= 感知力度一致（达芬奇 Color Wheels
/// Lift/Gain log 域语义）。乘性天然纯白/纯黑恒等（×因子后 clamp）；高亮域
/// 饱和推向纯白是物理常态（达芬奇同理）。exp 四阶泰勒多项式（k∈[-0.5,0.5]
/// 误差 ≤0.03% 不可见·纯乘加性能·CPU/HLSL 逐位同源；三阶截断会破单调——
/// 压缩侧 l→1 导数 ek3-l·ek2 <0 单测实锤，四阶导数 = ek3·(1-l)+k⁴/24 ≥ 0
/// 解析恒非负）。
/// 严格单调解析保证：导数 = ek3(k)·(1-l) + k⁴/24（压缩侧·四阶泰勒）≥ 0
/// 恒非负（l=1 临界·单调非减保持）；s=h=0 逐位恒等（单测守护）；输入/输出
/// 均 [0,1] 亮度域（单测 0.001 步长扫描守护）。
#[inline]
pub fn sh_curve(l: f32, s: f32, h: f32) -> f32 {
    // 达芬奇 log 域分区乘性（v6·2026-10-22）：w_d/w_h 镜像权重·同系数 0.5
    let w_d = (1.0 - 2.0 * l).clamp(0.0, 1.0);
    let w_h = (2.0 * l - 1.0).clamp(0.0, 1.0);
    let k = s * 0.5 * w_d + h * 0.5 * w_h;
    // exp 四阶泰勒（k∈[-0.5,0.5] 误差 ≤0.03%·纯乘加·CPU/HLSL 逐位同源·
    // 四阶单调解析保证·三阶截断破单调单测实锤）
    let ek = 1.0 + k * (1.0 + k * (0.5 + k * (1.0 / 6.0 + k / 24.0)));
    (l * ek).clamp(0.0, 1.0)
}

/// 场景域暗部/高光增益（P0.1）：以中间灰 0.18 为轴，按 log2 曝光 stops 分域。
/// 暗部只作用于中间灰以下的场景亮度，高光只作用于以上，避免旧 `y/(1+y)`
/// 把几乎整张图都算进暗部导致“一拉全图动”。
#[inline]
fn scene_sh_gain(y: f32, s: f32, h: f32) -> f32 {
    if s == 0.0 && h == 0.0 {
        return 1.0;
    }
    const MID_GRAY: f32 = 0.18;
    // e = 相对中间灰的曝光档数（0 = 中间灰）
    let e = (y.max(1e-6) / MID_GRAY).log2();
    let ws = smoothstep01(-e / 5.0);
    let wh = smoothstep01(e / 5.0);
    // s/h ∈ [-2,2] 解释为 stops；两边权重在中间灰处为 0，不串扰。
    let stops = s * ws + h * wh;
    (stops * std::f32::consts::LN_2).exp()
}

#[inline]
fn smoothstep01(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 3.4b 对比度+饱和度尾段（输入已钳线性 SDR 0~1）：T(x) = A·x + B·luma(x) + b。
/// (A,B,b) 由 cs_ab 单一真源产出；恒等 (1,0,0) 时逐像素早退零开销。
#[inline]
pub fn apply_cs(cs: (f32, f32, f32), r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (a, bb, bias) = cs;
    if a == 1.0 && bb == 0.0 && bias == 0.0 {
        return (r, g, b);
    }
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    (
        (a * r + bb * luma + bias).clamp(0.0, 1.0),
        (a * g + bb * luma + bias).clamp(0.0, 1.0),
        (a * b + bb * luma + bias).clamp(0.0, 1.0),
    )
}

/// 按档位构建预计算映射（快照/保存管线的所有 MapMode 构建点共用）。
/// 四档语义（2026-09-02 恢复，文档 v12.4 第六部分）：自动=内容识别 + EV 0；
/// 明亮=内容识别 + EV +1.0；自然=G3 曲线（纯 SDR 旁路）；自定义=内容识别 +
/// 用户 EV + 对比度/饱和度（3.4b·尾段变换）。sdr_white_nits：所在屏 SDR 白点；
/// adj：用户调整包（ev 仅自定义档生效·其余档忽略；contrast/saturation 同）。
pub fn build_inv_map(
    data: &[half::f16],
    sdr_white_nits: f32,
    adj: &ToneAdj,
    screen_peak_nits: f32,
    force_kind: Option<FrameKind>,
) -> InvMap {
    let calib = build_frame_calib(data, sdr_white_nits, screen_peak_nits, force_kind);
    let map = assemble_inv_map(&calib, adj);
    crate::nlog!("内容识别: {}，档位 {} EV {:.2}", calib.det_log, map.mode.desc(), map.ev_gain.log2());
    map
}

/// 帧标定包：内容统计 + 屏标定（与 ToneAdj 无关的一次性重活——detect 全图
/// 统计是 CPU 大头，2880×1800 样本约 30ms/次）。预览链滑块拖动高频调参时
/// adj 每 tick 变，帧标定缓存后仅重走 assemble 零重活（2026-10-22 性能梳理：
/// 单条目 INV_CACHE 每 tick 全图统计重建是拖动卡顿/CPU 高的根因）。
pub struct FrameCalib {
    pub kind: FrameKind,
    pub scale: f32,
    pub s_lut: Option<Arc<[f32; 65536]>>,
    pub white_scale: f32,
    pub peak: f32,
    /// 内容识别日志摘要（det 详情串；build_inv_map 拼完整日志用——
    /// 预览链调 build_frame_calib 不刷日志，拖动高频零日志 IO）
    pub det_log: String,
}

/// 帧标定构建（与 adj 无关）：detect 全图统计 + ws + s 表——保存链与预览链
/// 同源同参（2026-10-22 拆分自 build_inv_map，预览链按样本缓存本包后
/// 拖动零重建）。
pub fn build_frame_calib(
    data: &[half::f16],
    sdr_white_nits: f32,
    screen_peak_nits: f32,
    force_kind: Option<FrameKind>,
) -> FrameCalib {
    let det = detect_frame_kind(data, sdr_white_nits, screen_peak_nits);
    // kind 三级优先（定稿 10.x 4.1 标记层用户覆盖进像素链）：force_kind（用户
    // 覆盖，仅 HDR 屏构建点由调用方传入）> 实验开关 > 检测结果。
    // 【实验开关】识别断开：分类恒原生 HDR（统计照算——peak 供 Natural 档 G3
    // 峰值自适应；const 条件编译期消除，恢复后零开销）。动态 ws
    // 后 kind 不影响 INV 缩放（white_ref/peak 帧实测），开关仅关 PureSdr 直通。
    let kind = match force_kind {
        Some(k) => k,
        None if HDR_SCREEN_FORCE_HDR => FrameKind::Hdr,
        None => det.kind,
    };
    let peak_norm = det.peak * 80.0 / sdr_white_nits; // scRGB 峰值 → 白点归一域

    // INV 参照域 ws 由 dynamic_white_scale 单一真源给出（帧内容实测，2026-10-10）
    let ws = dynamic_white_scale(det.white_ref, det.peak);
    FrameCalib {
        kind,
        scale: 80.0 / sdr_white_nits,
        s_lut: if matches!(kind, FrameKind::PureSdr) {
            None
        } else {
            Some(inv_s_lut(ws))
        },
        white_scale: ws,
        peak: peak_norm,
        det_log: format!(
            "{}（[judge] 判定为 {}·{}·{}；负分量{:.2}% 过白{:.2}% 峰值{:.2} scRGB / {:.2}×白点，白参照{:.2} ws{:.3}，白点 {:.0} nits）{}",
            det.kind.desc(),
            if det.task_a.is_hdr { "HDR" } else { "SDR" },
            det.task_a.conf.desc(),
            det.task_a.reason,
            det.stats.frac_neg,
            det.stats.over_white,
            det.peak,
            peak_norm,
            det.white_ref,
            ws,
            sdr_white_nits,
            if force_kind.is_some() {
                "【标记层覆盖】"
            } else if HDR_SCREEN_FORCE_HDR {
                "【识别断开：强制按原生 HDR 处理】"
            } else {
                ""
            }
        ),
    }
}

/// 帧标定 + 参数包组装 InvMap（adj 标量段零重活——预览链拖动热路径；
/// ev_gain/cs/sh 仅标量计算，不触全图统计与 s 表重建）。
pub fn assemble_inv_map(calib: &FrameCalib, adj: &ToneAdj) -> InvMap {
    let (mode, ev) = (adj.mode, adj.ev);
    let ev_gain = ev_gain_for(mode, ev); // 单一真源（ev_gain_for）
    let (shadows, highlights) = sh_ab(adj); // 3.4c（单一真源·非 Custom 恒 (0,0)）
    InvMap {
        kind: calib.kind,
        scale: calib.scale,
        s_lut: calib.s_lut.clone(),
        white_scale: calib.white_scale,
        mode,
        ev_gain,
        cs: cs_ab(adj),
        shadows,
        highlights,
        peak: calib.peak,
    }
}

/// 逐像素映射（所有行并行循环共用）：输入 scRGB 绝对亮度域（r/g/b ≥ 0），
/// 输出线性 SDR 0~1。按档位分派：自然档走 G3 链路（纯 SDR 帧直通旁路）；
/// 其余档走内容识别路径（PureSdr 直通白 → 1.0 / HDR 统一
/// INV s 表等比乘），EV 进曲线
/// = Y 与 si 同乘 gain 平衡（灰阶 out = LUT(luma×ws×G)·2026-10-22 三修）。
#[inline]
pub fn tone_map_pixel(map: &InvMap, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    use crate::core::config::ToneMapping::*;
    // 不映射（PureSdr）直通：提前于档位分派——Natural 档 G3 旁路按白点归一
    // 峰值判定、不看 kind，用户强制直通必须前置分支（定稿 10.x 4.1 覆盖进像素链）。
    // 直通：SDR 白 → 1.0（纯白点归一）。自定义调整（EV/对比度/饱和度/暗部/高光）
    // 是 HDR→SDR 映射管线参数，仅对需要映射的场景生效——不需要映射的直通
    // 不用任何调整（2026-10-22 用户裁定·四链统一：预览/保存/显示链/GPU 标注
    // 同此口径）。
    if map.kind == FrameKind::PureSdr {
        return (
            (r * map.scale).clamp(0.0, 1.0),
            (g * map.scale).clamp(0.0, 1.0),
            (b * map.scale).clamp(0.0, 1.0),
        );
    }
    if map.mode == Natural {
        // 自然档：G3 曲线；纯 SDR 帧（白点归一峰值 ≤1.05）直通。
        // 【实验开关】识别断开期直通旁路同步关闭——SDR 内容也走 G3
        // （按 HDR 处理，2026-10-09 取样）；const 条件编译期消除。
        if !HDR_SCREEN_FORCE_HDR && map.peak <= 1.05 {
            let (r, g, b) = (
                (r * map.scale).clamp(0.0, 1.0),
                (g * map.scale).clamp(0.0, 1.0),
                (b * map.scale).clamp(0.0, 1.0),
            );
            return apply_cs(map.cs, r, g, b);
        }
        let (r, g, b) = g3_map_pixel(map.scale, r, g, b);
        return apply_cs(map.cs, r, g, b);
    }
    let gain = map.ev_gain;
    // P0：EV/暗部/高光都在映射前、场景线性域处理；中间不 clamp。
    let (mut r, mut g, mut b) = (r * gain, g * gain, b * gain);
    let mut y = (0.2126 * r + 0.7152 * g + 0.0722 * b) * map.white_scale;
    let k = scene_sh_gain(y, map.shadows, map.highlights);
    r *= k;
    g *= k;
    b *= k;
    y *= k;
    let s_lut = map.s_lut.as_ref().expect("非 PureSdr 帧必须构建 INV s 表");
    let si = s_lut[half::f16::from_f32(y).to_bits() as usize];
    let (r, g, b) = (r * si, g * si, b * si);
    apply_cs(map.cs, r, g, b)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn gray_frame(vals: &[f32]) -> Vec<half::f16> {
        let mut px = Vec::new();
        for &v in vals {
            px.extend_from_slice(&[
                half::f16::from_f32(v),
                half::f16::from_f32(v),
                half::f16::from_f32(v),
                half::f16::from_f32(1.0),
            ]);
        }
        px
    }

    /// 期望值辅助：线性值 → f32 解析期望（与 POC 自检同口径）
    fn expect_linear(vals: &[f32], f: impl Fn(f32) -> f32) -> Vec<f32> {
        vals.iter().map(|&v| f(v)).collect()
    }

    /// 灰阶 6 档 + INV（sdr_white=240 → white_scale=1.0 → 输出 = LUT(y)）：
    /// f16 量化容差（POC 自检同一精度层）
    #[test]
    fn inv_gray_bands_match_lut() {
        let units = [0.0f32, 0.25, 1.0, 2.0, 3.0, 3.75];
        let frame = gray_frame(&units);
        let out = tonemap_mode_inv(&frame, 1.0, &ToneAdj::default());
        let expect = expect_linear(&units, |y| if y > 1e-6 { inv_lut_lookup(y) } else { 0.0 });
        for (i, (got, want)) in out.chunks_exact(4).zip(expect.iter()).enumerate() {
            let err = (got[0].to_f32() - want).abs();
            assert!(
                err < 5e-3,
                "档位 {i} 输入 {:.2} 期望 {want:.6} 实得 {:.6}",
                units[i],
                got[0].to_f32()
            );
        }
    }

    /// INV 色度保持/白锚/超域钳位（三像素帧，POC 自检同构）：
    /// 像素0 (6,3,1.5) 比例 4:2:1 → 等比缩放 s=LUT(y)/y；像素1 14.5 = LUT 顶键 → 1.0；
    /// 像素2 20 超域 → 钳 1.0。
    #[test]
    fn inv_chroma_preserve_and_anchors() {
        let px: Vec<half::f16> = [(6.0, 3.0, 1.5), (14.5, 14.5, 14.5), (20.0, 20.0, 20.0)]
            .iter()
            .flat_map(|&(r, g, b)| {
                vec![
                    half::f16::from_f32(r),
                    half::f16::from_f32(g),
                    half::f16::from_f32(b),
                    half::f16::from_f32(1.0),
                ]
            })
            .collect();
        let out = tonemap_mode_inv(&px, 1.0, &ToneAdj::default());
        let y0 = 0.2126 * 6.0 + 0.7152 * 3.0 + 0.0722 * 1.5;
        let s0 = inv_lut_lookup(y0) / y0;
        let p0: Vec<f32> = out[0..3].iter().map(|h| h.to_f32()).collect();
        assert!((p0[0] - 6.0 * s0).abs() < 5e-3, "R 通道等比缩放失败");
        assert!((p0[1] - 3.0 * s0).abs() < 5e-3, "G 通道等比缩放失败");
        assert!((p0[2] - 1.5 * s0).abs() < 5e-3, "B 通道等比缩放失败");
        // 比例保持（色相不变性质）：4:2:1
        assert!((p0[0] / p0[1] - 2.0).abs() < 1e-3);
        assert!((p0[1] / p0[2] - 2.0).abs() < 1e-3);
        assert!((out[4].to_f32() - 1.0).abs() < 1e-3, "白锚 14.5 应映射 1.0");
        assert!((out[8].to_f32() - 1.0).abs() < 1e-3, "超域 20 应钳 1.0");
    }

    /// LUT 表锚点硬断言（与 f16 往返无关）：白点键 3.025490→0.504575、白锚
    /// 13.105697→1.0、顶键 14.5→1.0
    #[test]
    fn inv_lut_anchor_hard_asserts() {
        assert!((inv_lut_lookup(3.025_49) - 0.504575).abs() < 1e-4);
        assert!((inv_lut_lookup(13.105697) - 1.0).abs() < 1e-4);
        assert!((inv_lut_lookup(14.5) - 1.0).abs() < 1e-4);
    }

    /// PureSdr 直通期望：k = 80/sdr_white = 1/3，u×k 钳 0..1（3.0 白 → 1.0，超白钳 1.0）
    #[test]
    fn pure_sdr_linear_scale() {
        let units = [0.0f32, 0.25, 1.0, 2.0, 3.0, 3.75];
        let frame = gray_frame(&units);
        let out = tonemap_mode_pure_sdr(&frame, 240.0, &ToneAdj::default());
        for (i, (got, want)) in out.chunks_exact(4).zip(units.iter()).enumerate() {
            let w = (*want * 80.0 / 240.0).min(1.0);
            let err = (got[0].to_f32() - w).abs();
            assert!(
                err < 5e-3,
                "档位 {i} 期望 {w:.6} 实得 {:.6}",
                got[0].to_f32()
            );
        }
        // 3.0 白 → 1.0（码值 255 语义）、0.2 → 1/15 ≈ 0.0667（码值 ~73 语义，POC 验证值）
        let dark = gray_frame(&[0.2]);
        let d = tonemap_mode_pure_sdr(&dark, 240.0, &ToneAdj::default());
        assert!((d[0].to_f32() - 0.2 / 3.0).abs() < 5e-3);
    }

    /// 保存链 PureSdr 直通守护（2026-10-22 用户裁定）：不需要映射的场景不用
    /// 任何调整——Custom 档 EV/对比度/饱和度/暗部/高光全不生效，纯 ×k 白点
    /// 归一（0.25 → 1/12），与预览链 tone_map_pixel 直通逐位同源。
    #[test]
    fn pure_sdr_passthrough_ignores_adj() {
        let units = [0.0f32, 0.25, 1.0, 2.0, 3.0];
        let frame = gray_frame(&units);
        // 恒等 adj（default）：纯 ×k 直通
        let base = tonemap_mode_pure_sdr(&frame, 240.0, &ToneAdj::default());
        for (i, want) in units.iter().enumerate() {
            let w = (*want * 80.0 / 240.0).min(1.0);
            assert!(
                (base[i * 4].to_f32() - w).abs() < 5e-3,
                "档位 {i} 恒等直通期望 {w:.6} 实得 {:.6}",
                base[i * 4].to_f32()
            );
        }
        // Custom 档全参数：直通不套任何调整（不映射不用）→ 与恒等逐位相同
        let adj = ToneAdj {
            mode: crate::core::config::ToneMapping::Custom,
            ev: 1.0,
            contrast: 1.5,
            saturation: 1.5,
            shadows: 1.0,
            highlights: 1.0,
        };
        let out = tonemap_mode_pure_sdr(&frame, 240.0, &adj);
        for (i, want) in units.iter().enumerate() {
            let w = (*want * 80.0 / 240.0).min(1.0);
            assert!(
                (out[i * 4].to_f32() - w).abs() < 5e-3,
                "档位 {i} 直通应忽略调整期望 {w:.6} 实得 {:.6}",
                out[i * 4].to_f32()
            );
        }
    }

    /// 预览链 tone_map_pixel 的 PureSdr 直通守护（2026-10-22 用户裁定）：不需要
    /// 映射的场景不用任何调整——白 3.0→1.0、中灰 1.5→0.5（纯 ×scale=80/240）；
    /// Custom 档全参数（EV/暗部/高光/对比度/饱和度）下输出与恒等逐位相同
    /// （直通与保存链 tonemap_mode_pure_sdr 同源）。
    #[test]
    fn tone_map_pixel_pure_sdr_passthrough_ignores_adj() {
        let frame = gray_frame(&[3.0, 1.5, 0.5, 2.0]);
        // 恒等 adj：直通不变
        let map = build_inv_map(&frame, 240.0, &ToneAdj::default(), 1000.0, Some(FrameKind::PureSdr));
        assert_eq!(map.kind, FrameKind::PureSdr, "force_kind 应强制 PureSdr");
        let (r, g, b) = tone_map_pixel(&map, 3.0, 3.0, 3.0);
        assert!((r - 1.0).abs() < 5e-3, "PureSdr 白应直通 1.0，实得 {r}");
        assert!((g - 1.0).abs() < 5e-3 && (b - 1.0).abs() < 5e-3);
        let (m, _, _) = tone_map_pixel(&map, 1.5, 1.5, 1.5);
        assert!((m - 0.5).abs() < 5e-3, "PureSdr 中灰应直通 0.5，实得 {m}");
        // Custom 档全参数：直通不套任何调整（不映射不用）→ 0.5 → 1/6 不变
        let adj = ToneAdj {
            mode: crate::core::config::ToneMapping::Custom,
            ev: 1.0,
            contrast: 1.5,
            saturation: 1.5,
            shadows: 1.0,
            highlights: 1.0,
        };
        let map2 = build_inv_map(&frame, 240.0, &adj, 1000.0, Some(FrameKind::PureSdr));
        let (e, _, _) = tone_map_pixel(&map2, 0.5, 0.5, 0.5);
        assert!(
            (e - 1.0 / 6.0).abs() < 5e-3,
            "直通应忽略 EV：0.5 → 1/6，实得 {e}"
        );
        let (s2, _, _) = tone_map_pixel(&map2, 0.25, 0.25, 0.25);
        assert!(
            (s2 - 1.0 / 12.0).abs() < 5e-3,
            "直通应忽略暗部：0.25 → 1/12，实得 {s2}"
        );
    }

    /// 预览恒映射守护（2026-10-22 用户裁定）：预览/缩略图 = HDR→SDR 映射管线
    /// 展示器，导入样本一律 INV 映射——低峰纯 SDR 内容（detect 天然判
    /// PureSdr）在 force_kind=Hdr 下仍走 INV 链（kind=Hdr·s 表构建·五滑杆
    /// 参数落地）。preview_store inv_map_for 传 Some(Hdr) 依赖此语义——
    /// 判定是导出门控上层调用，不得进预览链（防回归守护）。
    #[test]
    fn force_hdr_keeps_inv_for_pure_sdr_content() {
        // 低峰纯 SDR 帧（白 1.0·无高光）：前置确认天然判定为 PureSdr
        let frame = gray_frame(&[1.0, 0.5, 0.25]);
        let adj = ToneAdj {
            mode: crate::core::config::ToneMapping::Custom,
            ev: 1.0,
            contrast: 1.5,
            saturation: 1.5,
            shadows: 0.7,
            highlights: -0.4,
        };
        let auto = build_inv_map(&frame, 80.0, &adj, 1000.0, None);
        assert_eq!(auto.kind, FrameKind::PureSdr, "前置：低峰帧天然判 PureSdr");
        assert!(auto.s_lut.is_none());
        // 预览恒映射：force_kind=Hdr 覆盖判定 → INV s 表 + 五滑杆参数全落地
        let map = build_inv_map(&frame, 80.0, &adj, 1000.0, Some(FrameKind::Hdr));
        assert_eq!(map.kind, FrameKind::Hdr, "预览不得回落 PureSdr 直通");
        assert!(map.s_lut.is_some(), "预览必须构建 INV s 表");
        assert_eq!(map.ev_gain, 2.0_f32.powf(1.0));
        assert_eq!(map.shadows, 0.7);
        assert_eq!(map.highlights, -0.4);
        assert_ne!(map.cs, (1.0, 0.0, 0.0));
    }

    /// RGB 合成帧辅助（非灰：可产饱和度/负分量特征）
    fn rgb_frame(pairs: &[(f32, f32, f32)]) -> Vec<half::f16> {
        pairs
            .iter()
            .flat_map(|&(r, g, b)| {
                vec![
                    half::f16::from_f32(r),
                    half::f16::from_f32(g),
                    half::f16::from_f32(b),
                    half::f16::from_f32(1.0),
                ]
            })
            .collect()
    }

    /// 判定层大改（2026-10-12 计划 1.1~1.6）锚点验证：负分量物理锚（detect 内部
    /// 钳已删的证明）/ 屏0 屏峰带 / 屏1 多维联合 / 误差核兜底 / 统计无效兜底。
    /// 2026-10-21 双管线收敛：任务B 连根删除，kind 二值断言（Hdr/PureSdr）。
    /// 屏参数：屏0 1086.9nits@80 白点（13.6×高屏峰）、屏1 455.5nits@240 白点
    /// （1.9×低屏峰）。
    #[test]
    fn detect_new_criteria_anchors() {
        // 屏0（高屏峰）：white=1.0
        // 1) 负分量物理锚：暗 HDR 帧含负分量 → 任务A High（不因暗峰误判 SDR）
        let mut neg = vec![0.5f32; 99];
        neg.push(-0.5);
        let det = detect_frame_kind(&gray_frame(&neg), 80.0, 1086.9);
        assert!(det.task_a.is_hdr);
        assert_eq!(det.task_a.conf, Confidence::High);
        assert_eq!(det.task_a.reason, "物理锚:负分量");
        assert_eq!(det.kind, FrameKind::Hdr);
        // 2) 纯 SDR：UI 白主导灰帧 → 任务A SDR High → PureSdr 直通
        let sdr = detect_frame_kind(&gray_frame(&vec![1.0; 100]), 80.0, 1086.9);
        assert!(!sdr.task_a.is_hdr);
        assert_eq!(sdr.kind, FrameKind::PureSdr);
        // 3) 屏峰带内（peak/w=8）→ 任务A HDR → kind Hdr
        let ahdr = detect_frame_kind(&gray_frame(&vec![8.0; 100]), 80.0, 1086.9);
        assert_eq!(ahdr.kind, FrameKind::Hdr);
        // 4) 屏峰带外（原生高光自由）：peak/w=20 → Hdr
        let thdr = detect_frame_kind(&gray_frame(&vec![20.0; 100]), 80.0, 1086.9);
        assert_eq!(thdr.kind, FrameKind::Hdr);
        // 4c) 屏0 带下远端：peak/w=1.2 饱和帧 → Hdr
        let below = detect_frame_kind(&rgb_frame(&[(1.2, 0.3, 0.0); 100]), 80.0, 1086.9);
        assert_eq!(below.kind, FrameKind::Hdr);
        // 屏1（低屏峰）：white=3.0
        // 5) 多维联合：饱和中亮帧 → 任务A HDR → kind Hdr
        let sat = rgb_frame(&[(6.0, 3.0, 0.0); 100]);
        let det = detect_frame_kind(&sat, 240.0, 455.5);
        assert!(det.task_a.is_hdr);
        assert_eq!(det.kind, FrameKind::Hdr);
        // 6) 高亮饱和帧（原任务B 碰撞带样本）→ kind Hdr
        let coll = rgb_frame(&[(9.0, 4.5, 0.0); 100]);
        let det = detect_frame_kind(&coll, 240.0, 455.5);
        assert_eq!(det.kind, FrameKind::Hdr);
        // 7) 任务A 误差核（不可分区）：sat_p50>0.4 且 peak/w≈1.0 → Low 兜底 HDR
        let err = rgb_frame(&[(5.2632, 2.6316, 0.0); 100]);
        let det = detect_frame_kind(&err, 240.0, 455.5);
        assert_eq!(det.task_a.conf, Confidence::Low);
        assert_eq!(det.kind, FrameKind::Hdr);
        // 8) 统计无效兜底：全黑帧 sat_mean=NaN → 任务A Low 兜底 HDR（保守回 INV）
        let dark = detect_frame_kind(&gray_frame(&vec![0.0; 100]), 240.0, 455.5);
        assert_eq!(dark.task_a.conf, Confidence::Low);
        assert_eq!(dark.kind, FrameKind::Hdr);
    }

    /// par_threads 动态并行度：小图串行、大图留 1 核
    #[test]
    fn par_threads_small_serial_big_parallel() {
        assert_eq!(par_threads(131_071), 1);
        assert_eq!(par_threads(0), 1);
        let big = par_threads(131_072 * 4);
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        assert_eq!(big, cores.saturating_sub(1).max(1));
    }

    /// tonemap_auto 端到端（2026-09 收敛后）：PureSdr 帧直通（k 缩放）、
    /// HDR 帧 INV（LUT 曲线）。2026-10-12 判定层大改后：PureSdr 由任务A 树
    /// 给出（屏1 低屏峰形态）。2026-10-21 双管线收敛：kind 二值。
    #[test]
    fn auto_selects_path_by_kind() {
        // 纯 SDR 帧（UI 白 3.0 主导，低饱和）→ 任务A SDR → 直通：3.0 → 1.0
        let sdr = gray_frame(&[3.0; 100]);
        let (kind, out) = tonemap_auto(&sdr, 240.0, &ToneAdj::default(), 455.5);
        assert_eq!(kind, FrameKind::PureSdr);
        assert!((out[0].to_f32() - 1.0).abs() < 5e-3);
        // HDR 帧（主体 1.63 + 1% 白峰 12.9，v7 主体口径 2026-10-10）：
        // 任务A 物理锚过白（12.9 > 1.15×3.0）→ HDR。white_ref=p99=1.63、
        // 峰值=12.9 → ws=min(2/1.63,14.5/12.9)=1.124（峰约束主导）→
        // 主体输出 LUT(1.63×ws)。
        let mut vals = vec![1.63; 99];
        vals.push(12.9);
        let ahdr = gray_frame(&vals);
        let (kind, out) = tonemap_auto(&ahdr, 240.0, &ToneAdj::default(), 455.5);
        assert_eq!(kind, FrameKind::Hdr);
        let ws = dynamic_white_scale(1.63, 12.9);
        let want = inv_lut_lookup(1.63 * ws);
        assert!((out[0].to_f32() - want).abs() < 5e-3);
    }

    /// 3.4c 恒等守护（v9.0 S6 拍板硬约束）：s=h=0 时 sh_curve 逐位返回原值。
    #[test]
    fn sh_curve_identity() {
        for i in 0..=1000 {
            let l = i as f32 / 1000.0;
            assert_eq!(sh_curve(l, 0.0, 0.0).to_bits(), l.to_bits(), "l={l}");
        }
    }

    /// 3.4c 曲线性质：参数扫描下输出恒 [0,1] 且单调非减；方向语义（s=+1 暗部提亮/
    /// s=-1 压暗·h=+1 高光提亮/h=-1 压缩·v6 乘性同式镜像）；中灰 0.5 掩膜零点不动。
    #[test]
    fn sh_curve_monotonic_and_direction() {
        let scans = [
            (1.0f32, 0.0f32),
            (0.5, 0.0),
            (-1.0, 0.0),
            (0.0, 1.0),
            (0.0, 0.5),
            (0.0, -1.0),
            (1.0, 1.0),
            (-1.0, -1.0),
        ];
        for &(s, h) in &scans {
            let mut prev = 0.0f32;
            for i in 0..=1000 {
                let l = i as f32 / 1000.0;
                let v = sh_curve(l, s, h);
                assert!((0.0..=1.0).contains(&v), "s={s} h={h} l={l} 输出 {v} 越界");
                assert!(v >= prev - 1e-6, "s={s} h={h} l={l} 非单调（{v} < {prev}）");
                prev = v;
            }
        }
        assert!(sh_curve(0.2, 1.0, 0.0) > 0.2, "s=+1 应提亮暗部");
        assert!(sh_curve(0.2, -1.0, 0.0) < 0.2, "s=-1 应压暗暗部");
        assert!(sh_curve(0.8, 0.0, 1.0) > 0.8, "h=+1 应提亮高光");
        assert!(sh_curve(0.8, 0.0, -1.0) < 0.8, "h=-1 应压缩高光");
        assert!(
            (sh_curve(0.5, 1.0, 1.0) - 0.5).abs() < 1e-6,
            "中灰掩膜零点应不动"
        );
    }

    /// 3.4c 力度镜像锚点锁定（2026-10-22 达芬奇 log 域分区乘性 v6）：out =
    /// l·exp3(±0.5·w)——高光 h=1 提亮 0.6/0.7 → +6.3%/+15.5%（0.8/1.0 饱和
    /// +20%/0）；暗部 s=1 镜像提亮 0.4/0.3 → +4.2%/+6.6%（距中灰等距处乘性
    /// 因子相同 = 感知力度一致·用户实锤「力度不一样」根因修复）。
    #[test]
    fn sh_curve_highlight_strength_anchors() {
        let hi_cases = [
            (0.6f32, 0.0631f32),
            (0.7, 0.1549),
            (0.8, 0.20),
            (1.0, 0.0),
        ];
        for &(l, want) in &hi_cases {
            let got = sh_curve(l, 0.0, 1.0) - l;
            assert!(
                (got - want).abs() < 1e-3,
                "l={l} 高光提亮 {got:.4} 应≈{want:.4}（v6 乘性 exp4）"
            );
        }
        // 暗部镜像锚（同系数同权重形 → log 域加量镜像 = 力度一致守护）
        let sh_cases = [(0.4f32, 0.0421f32), (0.3, 0.0664)];
        for &(l, want) in &sh_cases {
            let got = sh_curve(l, 1.0, 0.0) - l;
            assert!(
                (got - want).abs() < 1e-3,
                "l={l} 暗部提亮 {got:.4} 应≈{want:.4}（v6 镜像同式）"
            );
        }
        // 0.5 锚点不动·l<0.5 无 shoulder 作用（lift=0 时恒等）
        assert_eq!(sh_curve(0.5, 0.0, 1.0).to_bits(), 0.5f32.to_bits());
        assert_eq!(sh_curve(0.3, 0.0, 1.0).to_bits(), 0.3f32.to_bits());
    }

    /// 3.4c sh_ab 档位语义：仅 Custom 档生效（非 Custom 恒 (0,0)·与 ev_gain_for/
    /// cs_ab 同族）；参数钳 [-2,2]。
    #[test]
    fn sh_ab_mode_gating_and_clamp() {
        let auto = ToneAdj {
            mode: ToneMapping::Auto,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 0.9,
            highlights: 0.9,
        };
        assert_eq!(sh_ab(&auto), (0.0, 0.0));
        let custom = ToneAdj {
            mode: ToneMapping::Custom,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 3.0,
            highlights: -5.0,
        };
        assert_eq!(sh_ab(&custom), (1.0, -1.0));
    }

    /// 3.4c 默认逐位等价（v9.0 S6 拍板硬约束·单测守护）：ToneAdj::default()
    /// （shadows/highlights=0）构建的 INV 映射在 tone_map_pixel 出口与旧 INV
    /// 主链公式（si 等比乘 → apply_cs）逐位一致。
    #[test]
    fn sh_default_inv_mainline_identical() {
        let data = gray_frame(&[0.02, 0.1, 0.25, 0.5, 1.0, 2.0]);
        let adj = ToneAdj::default();
        let map = build_inv_map(&data, 80.0, &adj, 1000.0, Some(FrameKind::Hdr));
        assert_eq!(map.shadows, 0.0);
        assert_eq!(map.highlights, 0.0);
        let s_lut = map.s_lut.as_ref().expect("Hdr 帧必须构建 INV s 表");
        for v in [0.0f32, 0.01, 0.05, 0.2, 0.5, 0.8, 1.2, 2.5, 5.0] {
            let (r0, g0, b0) = (v, v * 0.8, v * 1.2);
            let (r, g, b) = tone_map_pixel(&map, r0, g0, b0);
            // INV 主链参考公式（y=luma×ws×gain 查表 → si 等比乘 ×gain →
            // apply_cs 恒等早退·2026-10-22 三修；ev_gain=1.0 时与旧公式逐位等价）
            let y = (0.2126 * r0 + 0.7152 * g0 + 0.0722 * b0) * map.white_scale * map.ev_gain;
            let si = s_lut[half::f16::from_f32(y).to_bits() as usize] * map.ev_gain;
            let (er, eg, eb) = (
                (r0 * si).clamp(0.0, 1.0),
                (g0 * si).clamp(0.0, 1.0),
                (b0 * si).clamp(0.0, 1.0),
            );
            assert_eq!(r.to_bits(), er.to_bits(), "v={v} R 偏离 INV 主链");
            assert_eq!(g.to_bits(), eg.to_bits(), "v={v} G 偏离 INV 主链");
            assert_eq!(b.to_bits(), eb.to_bits(), "v={v} B 偏离 INV 主链");
        }
    }

    /// 3.4c 非默认路径 = 实验定稿公式（生产 = 实验 A）：Custom 档非零 s/h 时
    /// tone_map_pixel 输出与手写「INV si 等比乘 → sh_curve 亮度曲线等比乘 →
    /// apply_cs」逐位一致（cs 恒等早退）。
    #[test]
    fn sh_custom_matches_formula() {
        let data = gray_frame(&[0.02, 0.1, 0.25, 0.5, 1.0, 2.0]);
        let adj = ToneAdj {
            mode: ToneMapping::Custom,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 0.7,
            highlights: -0.4,
        };
        let map = build_inv_map(&data, 80.0, &adj, 1000.0, Some(FrameKind::Hdr));
        assert_eq!(map.shadows, 0.7);
        assert_eq!(map.highlights, -0.4);
        let s_lut = map.s_lut.as_ref().expect("Hdr 帧必须构建 INV s 表");
        for v in [0.0f32, 0.01, 0.05, 0.2, 0.5, 0.8, 1.2, 2.5, 5.0] {
            let (r0, g0, b0) = (v, v * 0.8, v * 1.2);
            let (r, g, b) = tone_map_pixel(&map, r0, g0, b0);
            // P0 公式：EV/暗部/高光在映射前，场景线性域；si = s_lut(y)。
            let (mut er, mut eg, mut eb) = (
                r0 * map.ev_gain,
                g0 * map.ev_gain,
                b0 * map.ev_gain,
            );
            let mut y = (0.2126 * er + 0.7152 * eg + 0.0722 * eb) * map.white_scale;
            let k = scene_sh_gain(y, 0.7, -0.4);
            er *= k;
            eg *= k;
            eb *= k;
            y *= k;
            let si = s_lut[half::f16::from_f32(y).to_bits() as usize];
            let (er, eg, eb) = (er * si, eg * si, eb * si);
            assert_eq!(r.to_bits(), er.to_bits(), "v={v} R 偏离公式");
            assert_eq!(g.to_bits(), eg.to_bits(), "v={v} G 偏离公式");
            assert_eq!(b.to_bits(), eb.to_bits(), "v={v} B 偏离公式");
        }
    }

    /// EV 进曲线方向守护（2026-10-22 三修）：+1EV 输出亮度 > 0EV（Y 与 si 同乘
    /// gain 平衡·灰阶 out = LUT(luma×ws×G) 进曲线提亮）；-1EV < 0EV；Bright 档
    /// （+1EV）比 Auto 亮；ev=0 时与 ev_gain=1.0 逐位一致；灰输入不偏色。
    #[test]
    fn ev_output_domain_direction() {
        // 手工构造 InvMap（white_scale=1.0 绝对域·与 inv_frame_vs_pixel_identical_custom 同口径）
        let mk = |mode: ToneMapping, ev_gain: f32| InvMap {
            kind: FrameKind::Hdr,
            scale: 1.0,
            s_lut: Some(std::sync::Arc::new(*inv_s_lut(1.0))),
            white_scale: 1.0,
            mode,
            ev_gain,
            peak: 0.0,
            cs: (1.0, 0.0, 0.0),
            shadows: 0.0,
            highlights: 0.0,
        };
        // 灰输入 v=0.3（远离钳 1 边界·方向差异可见）
        let (r0, g0, b0) = (0.3f32, 0.3, 0.3);
        let luma_of = |v: (f32, f32, f32)| 0.2126 * v.0 + 0.7152 * v.1 + 0.0722 * v.2;
        // 0EV（Custom ev=0 → gain=1）vs +1EV（gain=2）vs -1EV（gain=0.5）
        let zero = tone_map_pixel(&mk(ToneMapping::Custom, 1.0), r0, g0, b0);
        let plus = tone_map_pixel(&mk(ToneMapping::Custom, 2.0), r0, g0, b0);
        let minus = tone_map_pixel(&mk(ToneMapping::Custom, 0.5), r0, g0, b0);
        // 进曲线语义：+EV = LUT(0.6) > LUT(0.3) 提亮（非输出域乘 2×LUT(0.3) 死白）；
        // -EV = LUT(0.15) < LUT(0.3) 变暗（非单乘 Y 的 LUT(0.15)/0.5 反而亮）
        assert!(
            luma_of(plus) > luma_of(zero),
            "+1EV 应提亮（{} > {}）——EV 方向仍反？",
            luma_of(plus),
            luma_of(zero)
        );
        assert!(
            luma_of(minus) < luma_of(zero),
            "-1EV 应变暗（{} < {}）——EV 方向仍反？",
            luma_of(minus),
            luma_of(zero)
        );
        // 进曲线值硬锚：out = LUT(v×G)（灰阶·ws=1）
        assert!((luma_of(plus) - inv_lut_lookup(0.6)).abs() < 5e-3);
        assert!((luma_of(minus) - inv_lut_lookup(0.15)).abs() < 5e-3);
        // EV 等比乘不偏色（灰输入输出仍灰）
        assert!((plus.0 / plus.1 - 1.0).abs() < 1e-4, "灰输入 EV 不应偏色");
        // Bright 档（固定 +1EV）比 Auto（无补偿）亮
        let bright = tone_map_pixel(&mk(ToneMapping::Bright, 2.0), r0, g0, b0);
        let auto = tone_map_pixel(&mk(ToneMapping::Auto, 1.0), r0, g0, b0);
        assert!(
            luma_of(bright) > luma_of(auto),
            "Bright 档应比 Auto 亮（{} vs {}）",
            luma_of(bright),
            luma_of(auto)
        );
        // ev=0 恒等：gain=1.0 的 Custom 输出与 Auto 逐位一致
        let auto2 = tone_map_pixel(&mk(ToneMapping::Auto, 1.0), r0, g0, b0);
        assert_eq!(zero.0.to_bits(), auto2.0.to_bits(), "ev=0 应与恒等逐位一致");
        assert_eq!(zero.1.to_bits(), auto2.1.to_bits());
        assert_eq!(zero.2.to_bits(), auto2.2.to_bits());
    }

    /// 3.4c 整帧版 vs 逐像素版逐位一致（2026-10-21 核查修复守护）：
    /// tonemap_mode_inv（整帧版 INV）与 tone_map_pixel
    /// INV 分支在 Custom 档参数全非平凡（EV/暗部/高光/对比度/饱和度）时
    /// 输出逐位一致——同一 INV 数学两实现分裂则 WYSIWYG 铁律破坏。
    #[test]
    fn inv_frame_vs_pixel_identical_custom() {
        let adj = ToneAdj {
            mode: ToneMapping::Custom,
            ev: 0.5,
            contrast: 1.2,
            saturation: 0.9,
            shadows: 0.7,
            highlights: -0.4,
        };
        let units = [0.0f32, 0.05, 0.25, 0.5, 1.0, 2.0, 3.0, 3.75, 5.0];
        let frame = gray_frame(&units);
        // 整帧版（white_scale=1.0·内部 y=luma×ws×gain）
        let out = tonemap_mode_inv(&frame, 1.0, &adj);
        // 逐像素版：InvMap 与 build_inv_map 同口径（white_scale=1.0）
        let map = InvMap {
            kind: FrameKind::Hdr,
            scale: 1.0,
            s_lut: Some(std::sync::Arc::new(*inv_s_lut(1.0))),
            white_scale: 1.0,
            mode: ToneMapping::Custom,
            ev_gain: ev_gain_for(adj.mode, adj.ev),
            peak: 0.0,
            cs: cs_ab(&adj),
            shadows: sh_ab(&adj).0,
            highlights: sh_ab(&adj).1,
        };
        for (i, px) in out.chunks_exact(4).enumerate() {
            // 输入取帧内 f16 量化后的值（与整帧版同输入·量化同精度层）
            let (r0, g0, b0) = (
                frame[i * 4].to_f32(),
                frame[i * 4 + 1].to_f32(),
                frame[i * 4 + 2].to_f32(),
            );
            let (r, g, b) = tone_map_pixel(&map, r0, g0, b0);
            // 像素版 f32 输出经 f16 量化后与整帧版 f16 输出逐位一致
            // （整帧版按项目口径存 f16——输出同一精度层）
            assert_eq!(
                px[0].to_bits(),
                half::f16::from_f32(r).to_bits(),
                "R 分裂 @ 输入 {:.2}：整帧版 {:.6} vs 像素版 {:.6}",
                units[i],
                px[0].to_f32(),
                r
            );
            assert_eq!(
                px[1].to_bits(),
                half::f16::from_f32(g).to_bits(),
                "G 分裂 @ 输入 {:.2}",
                units[i]
            );
            assert_eq!(
                px[2].to_bits(),
                half::f16::from_f32(b).to_bits(),
                "B 分裂 @ 输入 {:.2}",
                units[i]
            );
        }
    }

    /// EV 进曲线守护（2026-10-22 三修·终结输入/输出域摇摆）：曝光补偿 = 内容
    /// 亮度 ×2^EV 后进映射曲线——灰阶 out = LUT(luma×ws×G)（Y 与 si 同乘 gain
    /// 平衡·缺一不可）。单乘 Y（二修）灰阶 = LUT(·)/G 变暗；单乘 si（方向修复）
    /// 输出域乘+钳位高光死白（用户反馈「效果意外的叠加」根因）——本测试守护
    /// 两个半拉实现均不得回归。
    #[test]
    fn ev_input_domain_semantics() {
        let mk = |mode: ToneMapping, gain: f32| InvMap {
            kind: FrameKind::Hdr,
            scale: 1.0,
            s_lut: Some(std::sync::Arc::new(*inv_s_lut(1.0))),
            white_scale: 1.0,
            mode,
            ev_gain: gain,
            peak: 0.0,
            cs: (1.0, 0.0, 0.0),
            shadows: 0.0,
            highlights: 0.0,
        };
        // 白点键 3.025490（LUT 0.504575）在 Bright 档（gain=2）：进曲线
        // out = LUT(3.02549×2) = LUT(6.05098) ≈ 0.744 提亮（不得单乘 Y 变暗
        // 至 0.372 = LUT(·)/2，也不得单乘 si 输出域乘钳 1.0 死白）
        let bright = mk(ToneMapping::Bright, 2.0);
        let (r, _, _) = tone_map_pixel(&bright, 3.025_49, 3.025_49, 3.025_49);
        let want = inv_lut_lookup(3.025_49 * 2.0);
        assert!(
            (r - want).abs() < 5e-3,
            "白点键 Bright 档应 = LUT(2×键) = {want}，实得 {r}"
        );
        assert!(r < 0.999, "输入域乘不得硬剪 1.0（输出域乘死白回归），实得 {r}");
        // +EV 提亮 / -EV 变暗（同像素·非饱和区）
        let (auto_r, _, _) = tone_map_pixel(&mk(ToneMapping::Auto, 1.0), 3.025_49, 3.025_49, 3.025_49);
        assert!((auto_r - inv_lut_lookup(3.025_49)).abs() < 5e-3, "Auto 档 = LUT(键)");
        assert!(r > auto_r, "+EV 应提亮：{r} vs {auto_r}");
        let (neg_r, _, _) = tone_map_pixel(&mk(ToneMapping::Custom, 0.5), 3.025_49, 3.025_49, 3.025_49);
        let want_neg = inv_lut_lookup(3.025_49 * 0.5);
        assert!((neg_r - want_neg).abs() < 5e-3, "-EV 应 = LUT(0.5×键)");
        assert!(neg_r < auto_r, "-EV 应变暗：{neg_r} vs {auto_r}");
        // 灰阶单调（gain=2·无死白平台）
        let mut prev = 0.0f32;
        for v in [0.1f32, 0.5, 1.0, 2.0, 3.0, 4.0, 6.0, 8.0] {
            let (o, _, _) = tone_map_pixel(&bright, v, v, v);
            assert!(o >= prev - 1e-6, "灰阶应单调：v={v} 输出 {o} < 前值 {prev}");
            prev = o;
        }
        // 整帧版与逐像素版 Bright 档同式（输入域乘·两实现不分裂）
        let units = [0.5f32, 1.0, 2.0, 3.0, 5.0];
        let frame = gray_frame(&units);
        let adj_bright = ToneAdj { mode: ToneMapping::Bright, ..ToneAdj::default() };
        let out = tonemap_mode_inv(&frame, 1.0, &adj_bright);
        for (i, px) in out.chunks_exact(4).enumerate() {
            let v = frame[i * 4].to_f32();
            let (r, _, _) = tone_map_pixel(&bright, v, v, v);
            assert_eq!(
                px[0].to_bits(),
                half::f16::from_f32(r).to_bits(),
                "整帧/逐像素 Bright 档分裂 @ 输入 {:.2}",
                units[i]
            );
        }
    }

    /// 帧标定/组装拆分等价（2026-10-22 性能拆分守护）：build_inv_map 全参构建
    /// 与 build_frame_calib + assemble_inv_map 两段组装必须逐字段一致且逐像素
    /// 同结果——预览链缓存帧标定后拖动调参只重走 assemble，不得与保存链分裂。
    #[test]
    fn calib_assemble_equiv_to_build_inv_map() {
        let units = [0.0f32, 0.25, 1.0, 2.0, 3.0, 5.0, 10.0];
        let frame = gray_frame(&units);
        let adj = ToneAdj {
            mode: ToneMapping::Custom,
            ev: 1.0,
            contrast: 0.3,
            saturation: 0.2,
            shadows: 0.15,
            highlights: 0.1,
        };
        let sdr_white = 240.0f32;
        let full = build_inv_map(&frame, sdr_white, &adj, 1000.0, Some(FrameKind::Hdr));
        let calib = build_frame_calib(&frame, sdr_white, 1000.0, Some(FrameKind::Hdr));
        let staged = assemble_inv_map(&calib, &adj);
        assert_eq!(full.kind, staged.kind);
        assert!((full.scale - staged.scale).abs() < 1e-6);
        assert!((full.white_scale - staged.white_scale).abs() < 1e-6);
        assert!((full.peak - staged.peak).abs() < 1e-6);
        assert_eq!(full.mode, staged.mode);
        assert!((full.ev_gain - staged.ev_gain).abs() < 1e-6);
        assert!((full.cs.0 - staged.cs.0).abs() < 1e-6);
        assert!((full.cs.1 - staged.cs.1).abs() < 1e-6);
        assert!((full.cs.2 - staged.cs.2).abs() < 1e-6);
        assert!((full.shadows - staged.shadows).abs() < 1e-6);
        assert!((full.highlights - staged.highlights).abs() < 1e-6);
        // s 表同 Arc（inv_s_lut 缓存命中同表）且逐像素同结果
        assert!(Arc::ptr_eq(
            full.s_lut.as_ref().unwrap(),
            staged.s_lut.as_ref().unwrap()
        ));
        for &v in &units {
            let a = tone_map_pixel(&full, v, v, v);
            let b = tone_map_pixel(&staged, v, v, v);
            assert_eq!(a.0.to_bits(), b.0.to_bits(), "两段组装分裂 @ 输入 {v}");
        }
    }
}
