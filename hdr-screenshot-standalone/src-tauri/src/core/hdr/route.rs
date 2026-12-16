//! INV 映射名单查询链（v9.0 双管线收敛 2026-10-21）：设置层二态语义——管线
//! 步骤第 2 层，位于应用识别（第 1 层）之后、判定层（第 3 层）之前。
//!
//! 二态语义（v9.0 方案，用户已裁定；旧白名单三态细分 AHDR/THDR 已废弃）：
//! - 映射名单命中 → 强制 HDR（走 INV 处理）；
//! - 不映射名单命中 → 强制 SDR（直通，PureSdr）；
//! - 未命中 → 走判定层（detect_frame_kind 全量）。
//!
//! 多应用冲突（区域内多个 exe 分属两名单）：映射名单优先（语义更显式精确；
//! 冲突属罕见场景，可观测——调用点打 WARN 日志）。
//!
//! 查询纯函数（可测）：不落盘、不改设置、只读 Settings 快照；名单只存 exe
//! 文件名（安全边界 7.5——config 层已归一），匹配大小写不敏感。

use crate::core::config::{exe_basename, InvName, Settings};
use crate::core::hdr::tonemap::{detect_frame_kind, FrameKind};

/// 设置层查询结果（二态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingOverride {
    /// 映射名单命中：强制 HDR（走 INV 处理）
    ForceHdr,
    /// 不映射名单命中：强制 SDR 直通
    ForceSdr,
    /// 未命中：走判定层
    None,
}

/// 设置层查询（纯函数）：区域内应用 exe 列表 → 二态。exes 需与名单同口径
/// （不含路径/扩展名；未归一输入经 `exe_key` 归一）。映射名单优先于不映射。
pub fn query_settings(exes: &[String], settings: &Settings) -> SettingOverride {
    for w in &settings.inv_whitelist {
        if exes.iter().any(|e| exe_key(e) == exe_key(&w.exe)) {
            return SettingOverride::ForceHdr;
        }
    }
    for b in &settings.inv_blacklist {
        if exes.iter().any(|e| exe_key(e) == exe_key(&b.exe)) {
            return SettingOverride::ForceSdr;
        }
    }
    SettingOverride::None
}

/// 最终 FrameKind 决议（设置层 + 判定层衔接，第 2/3 层一步到位）：
/// settings=None（无配置场景/测试）等价未命中走判定层。
/// 名单匹配只看**主体应用**（exes z 序首位 = 区域内最上层窗口，region_exes
/// 保 z 序）——并排可见的其他应用（如不映射名单内 IDE）不再劫持主体内容（如
/// 浏览器 HDR 视频）决议（2026-10-13 用户实机裁定）；完整 exes 列表仍供
/// 候选清单记录/提示条消费端使用。
/// 返回 (kind, 路由说明)（路由说明供调用点日志归因）。
pub fn resolve_kind(
    exes: &[String],
    settings: Option<&Settings>,
    data: &[half::f16],
    sdr_white_nits: f32,
    screen_peak_nits: f32,
) -> (FrameKind, &'static str) {
    // 主体应用（z 序首位）；空列表（桌面/识别失败）→ 未命中走判定层
    let subject = exes.first().cloned().unwrap_or_default();
    let subject_list: Vec<String> = if subject.is_empty() {
        Vec::new()
    } else {
        vec![subject]
    };
    let query = match settings {
        Some(s) => query_settings(&subject_list, s),
        None => SettingOverride::None,
    };
    match query {
        SettingOverride::ForceSdr => (FrameKind::PureSdr, "设置层:不映射直通"),
        SettingOverride::ForceHdr => (FrameKind::Hdr, "设置层:映射强制"),
        SettingOverride::None => {
            let det = detect_frame_kind(data, sdr_white_nits, screen_peak_nits);
            (det.kind, "判定层")
        }
    }
}

/// 部分映射决议（定稿 10.3 手动覆盖语义，2026-10-13 决议单轨化）：跳过设置层
/// 名单直接走判定层——名单只决定初始状态，用户框选部分映射 = 手动覆盖
/// （本次会话有效），区域映射类型 = 判定层结果；不映射名单不再劫持用户框选区域。
/// 返回 (kind, 路由说明)。
pub fn resolve_kind_partial(
    data: &[half::f16],
    sdr_white_nits: f32,
    screen_peak_nits: f32,
) -> (FrameKind, &'static str) {
    let det = detect_frame_kind(data, sdr_white_nits, screen_peak_nits);
    (det.kind, "标记层:部分映射（区域类型=判定层）")
}

/// 候选清单自动记录（新方案 7.4：截图完成后区域内应用自动记录，exe 去重）：
/// 纯函数返回「追加去重后的新清单」——落盘由调用点经 ConfigState update
/// 完成（阶段3 应用识别矩形相交接数据源后调用）。比较用小写键（大小写不敏感），
/// 存储保留原名（剥路径/扩展名，与 config 归一同口径）。新识别项追加尾部
/// （alias 无，用户后续可在设置页改名）。
pub fn record_candidates(exes: &[String], current: &[InvName]) -> Vec<InvName> {
    let mut out = current.to_vec();
    for e in exes {
        let key = exe_key(e);
        if key.is_empty() {
            continue;
        }
        if !out.iter().any(|c| exe_key(&c.exe) == key) {
            out.push(InvName {
                exe: exe_basename(e),
                alias: None,
            });
        }
    }
    out
}

/// exe 比较键：剥路径与 .exe 扩展名 + 小写（大小写不敏感匹配）。
fn exe_key(raw: &str) -> String {
    exe_basename(raw).to_lowercase()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::InvName;

    fn settings() -> Settings {
        Settings {
            inv_whitelist: vec![
                InvName {
                    exe: "原神".to_string(),
                    alias: None,
                },
                InvName {
                    exe: "WeChat".to_string(),
                    alias: Some("微信".to_string()),
                },
            ],
            inv_blacklist: vec![InvName {
                exe: "记事本".to_string(),
                alias: None,
            }],
            ..Default::default()
        }
    }

    fn exes(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// 二态：映射名单 → ForceHdr；不映射名单 → ForceSdr；未命中 → None。
    #[test]
    fn query_two_states() {
        let s = settings();
        assert_eq!(query_settings(&exes(&["原神"]), &s), SettingOverride::ForceHdr);
        assert_eq!(query_settings(&exes(&["记事本"]), &s), SettingOverride::ForceSdr);
        assert_eq!(query_settings(&exes(&["QQ"]), &s), SettingOverride::None);
        // 区域多应用：命中任一映射名单项即生效
        assert_eq!(
            query_settings(&exes(&["QQ", "原神"]), &s),
            SettingOverride::ForceHdr
        );
    }

    /// 匹配归一：带路径/扩展名/大小写均命中（与 config 归一同口径）。
    #[test]
    fn query_normalizes_input() {
        let s = settings();
        assert_eq!(
            query_settings(&exes(&[r"C:\Program Files\WeChat\WeChat.exe"]), &s),
            SettingOverride::ForceHdr
        );
        assert_eq!(
            query_settings(&exes(&["wechat"]), &s),
            SettingOverride::ForceHdr
        );
        assert_eq!(
            query_settings(&exes(&[r"D:\Games\原神.exe"]), &s),
            SettingOverride::ForceHdr
        );
    }

    /// 两名单冲突：映射名单优先（可观测——调用点日志）。
    #[test]
    fn query_whitelist_overrides_blacklist() {
        let s = settings();
        assert_eq!(
            query_settings(&exes(&["记事本", "原神"]), &s),
            SettingOverride::ForceHdr
        );
    }

    /// 空名单/空输入：恒 None（判定层接管）。
    #[test]
    fn query_empty_lists() {
        assert_eq!(
            query_settings(&exes(&["原神"]), &Settings::default()),
            SettingOverride::None
        );
        assert_eq!(query_settings(&[], &settings()), SettingOverride::None);
    }

    /// 候选清单自动记录：去重 + 归一（剥路径/扩展名，保留原名）+ 已存在不动 + 新项追加尾部。
    #[test]
    fn record_candidates_dedup_and_normalize() {
        let cur = vec![InvName {
            exe: "微信".to_string(),
            alias: None,
        }];
        assert_eq!(
            record_candidates(&exes(&[r"C:\a\微信.exe", "QQ", "微信"]), &cur),
            vec![
                InvName {
                    exe: "微信".to_string(),
                    alias: None,
                },
                InvName {
                    exe: "QQ".to_string(),
                    alias: None,
                },
            ]
        );
        // 大小写不同视为同一项（不去重时输出保留新见原名）
        let cur2 = vec![InvName {
            exe: "WeChat".to_string(),
            alias: None,
        }];
        assert_eq!(
            record_candidates(&exes(&["wechat.exe"]), &cur2),
            vec![InvName {
                exe: "WeChat".to_string(),
                alias: None,
            }]
        );
        // 空输入不动清单
        assert_eq!(record_candidates(&[], &cur), cur);
    }

    /// 决议端到端：不映射直通 / 映射强制 / 未命中走判定。
    #[test]
    fn resolve_kind_routes() {
        // 灰帧 white=1.0（屏0 参数：80 nits 白点）——判定层会判 SDR
        let px: Vec<half::f16> = vec![1.0f32; 100]
            .into_iter()
            .flat_map(|v| {
                let h = half::f16::from_f32(v);
                [h, h, h, half::f16::ONE]
            })
            .collect();
        // 不映射名单 → 直通（判定层会把灰帧判 SDR，路径仍正确且归因不同）
        let (k, p) = resolve_kind(&exes(&["记事本"]), Some(&settings()), &px, 80.0, 1086.9);
        assert_eq!(k, FrameKind::PureSdr);
        assert_eq!(p, "设置层:不映射直通");
        // 映射名单 → 强制 HDR（灰帧判定层本会判 SDR，映射强制生效）
        let (k, p) = resolve_kind(&exes(&["原神"]), Some(&settings()), &px, 80.0, 1086.9);
        assert_eq!(k, FrameKind::Hdr);
        assert_eq!(p, "设置层:映射强制");
        // 未命中 → 判定层（灰帧 → SDR）
        let (k, p) = resolve_kind(&exes(&["QQ"]), Some(&settings()), &px, 80.0, 1086.9);
        assert_eq!(k, FrameKind::PureSdr);
        assert_eq!(p, "判定层");
        // settings=None（无配置场景）→ 判定层
        let (k, p) = resolve_kind(&exes(&["原神"]), None, &px, 80.0, 1086.9);
        assert_eq!(k, FrameKind::PureSdr);
        assert_eq!(p, "判定层");
    }

    /// 部分映射决议（2026-10-13 决议单轨化）：跳过名单——不映射名单命中场景仍走
    /// 判定层（用户手动覆盖语义：名单只决定初始状态，不劫持框选区域映射类型）。
    #[test]
    fn resolve_partial_skips_lists() {
        // 物理锚帧（负分量 1% > 0.1% 阈值 → 判定层判 HDR）
        let neg = half::f16::from_f32(-0.1);
        let mid = half::f16::from_f32(0.5);
        let mut hdr: Vec<half::f16> = Vec::with_capacity(400 * 4);
        for i in 0..400 {
            let r = if i < 4 { neg } else { mid };
            hdr.extend_from_slice(&[r, mid, mid, half::f16::ONE]);
        }
        // 对照：不映射名单命中 → 二态直通 PureSdr
        let (k0, _) = resolve_kind(&exes(&["记事本"]), Some(&settings()), &hdr, 80.0, 1086.9);
        assert_eq!(k0, FrameKind::PureSdr);
        // 部分映射：跳过名单走判定层 → 物理锚 HDR（非 PureSdr）
        let (k1, p1) = resolve_kind_partial(&hdr, 80.0, 1086.9);
        assert_ne!(k1, FrameKind::PureSdr);
        assert_eq!(p1, "标记层:部分映射（区域类型=判定层）");
        // 灰帧 → 判定层判 SDR（区域类型 = SDR，与名单无关）
        let gray: Vec<half::f16> = vec![1.0f32; 100]
            .into_iter()
            .flat_map(|v| {
                let h = half::f16::from_f32(v);
                [h, h, h, half::f16::ONE]
            })
            .collect();
        let (k2, _) = resolve_kind_partial(&gray, 80.0, 1086.9);
        assert_eq!(k2, FrameKind::PureSdr);
    }

    /// 名单主体语义（2026-10-13 用户实机裁定）：多应用区域只看 z 序首位（
    /// 主体应用）——并排可见的不映射名单应用不劫持主体内容决议。
    #[test]
    fn resolve_subject_semantics() {
        let px: Vec<half::f16> = vec![1.0f32; 100]
            .into_iter()
            .flat_map(|v| {
                let h = half::f16::from_f32(v);
                [h, h, h, half::f16::ONE]
            })
            .collect();
        // 主体（首位）未命中名单 → 判定层（灰帧 → SDR），不因次位不映射劫持
        let (k, p) = resolve_kind(
            &exes(&["QQ", "记事本"]),
            Some(&settings()),
            &px,
            80.0,
            1086.9,
        );
        assert_eq!(k, FrameKind::PureSdr);
        assert_eq!(p, "判定层");
        // 主体（首位）命中不映射名单 → 直通
        let (k, p) = resolve_kind(
            &exes(&["记事本", "QQ"]),
            Some(&settings()),
            &px,
            80.0,
            1086.9,
        );
        assert_eq!(k, FrameKind::PureSdr);
        assert_eq!(p, "设置层:不映射直通");
        // 主体（首位）命中映射名单 → 强制（次位不映射不影响）
        let (k, p) = resolve_kind(
            &exes(&["原神", "记事本"]),
            Some(&settings()),
            &px,
            80.0,
            1086.9,
        );
        assert_eq!(k, FrameKind::Hdr);
        assert_eq!(p, "设置层:映射强制");
    }
}
