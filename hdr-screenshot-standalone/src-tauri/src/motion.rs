//! D44：后端动效令牌镜像（唯一数字来源 = 前端 `src/motion/tokens.ts`）。
//!
//! 镜像保持与前端完整一致（部分令牌仅由守卫/单测引用，后端渲染路径暂未用到；
//! 为让 `check-motion.ps1` / 单测能做全量同值校验而保留）。
#![allow(dead_code)]
//!
//! 统一规范（参考 Apple 官方曲线）：
//! - `EASE_STANDARD` = Core Animation 默认 `kCAMediaTimingFunctionDefault`
//!   `cubic-bezier(0.25, 0.1, 0.25, 1)`：屏幕内状态/位置变化（D46 起含 hover 边框
//!   切换几何——位置变化语义，尾段不"先冲后蹭"）；
//! - `EASE_ENTER` = Core Animation Ease Out `cubic-bezier(0, 0, 0.58, 1)`：
//!   出现/进入（D43 hover 进入、D46 切换的边框可见度与标题淡入、D34 确认过渡回退）；
//! - `EASE_EXIT` = UIKit easeIn `cubic-bezier(0.42, 0, 1, 1)`：消失/退场
//!   （D43 hover 离开、面板关闭）。
//!
//! 时长与前端 `DURATION` / `SPRING` / `DELAY` 逐项同值；`check-motion.ps1`
//! 与下方单测校验。后端渲染路径不得再写裸毫秒/裸曲线，统一引用本模块常量
//! （或由前端传入的 `MORPH_BEZIER`，其值即 `EASE_ENTER`）。

/// 时长（ms）——与 tokens.ts `DURATION` 同值。
pub const DURATION_FAST_MS: u32 = 100;
pub const DURATION_BASE_MS: u32 = 200;
pub const DURATION_SLOW_MS: u32 = 220;
pub const DURATION_MORPH_MS: u32 = 380;
pub const DURATION_WAKE_MS: u32 = 140;
pub const DURATION_EXIT_MS: u32 = 120;
pub const DURATION_QUICK_MS: u32 = 80;
pub const DURATION_STATE_MS: u32 = 160;

/// Apple WWDC18 弹簧响应（ms）——与 tokens.ts `SPRING` 同值（仅登记）。
pub const SPRING_ENTER_MS: u32 = 320;
pub const SPRING_EXIT_MS: u32 = 140;

/// 延迟（ms）——与 tokens.ts `DELAY.contentIn` 同值。
pub const DELAY_CONTENT_IN_MS: u32 = 60;

/// 曲线四点（x1, y1, x2, y2）——与 tokens.ts `EASING_POINTS` 同值。
pub const EASE_STANDARD: [f32; 4] = [0.25, 0.1, 0.25, 1.0];
pub const EASE_ENTER: [f32; 4] = [0.0, 0.0, 0.58, 1.0];
pub const EASE_EXIT: [f32; 4] = [0.42, 0.0, 1.0, 1.0];

#[cfg(test)]
mod tests {
    use super::*;

    const TOKENS_TS: &str = include_str!("../../src/motion/tokens.ts");

    fn ts_duration(key: &str) -> u32 {
        let needle = format!("  {key}: ");
        let line = TOKENS_TS
            .lines()
            .find(|l| l.starts_with(&needle))
            .unwrap_or_else(|| panic!("tokens.ts 缺 DURATION.{key}"));
        line[needle.len()..]
            .trim()
            .trim_end_matches(',')
            .trim()
            .parse()
            .unwrap_or_else(|e| panic!("tokens.ts DURATION.{key} 解析失败: {e}"))
    }

    fn ts_points(key: &str) -> [f32; 4] {
        let needle = format!("  {key}: [");
        let line = TOKENS_TS
            .lines()
            .find(|l| l.starts_with(&needle))
            .unwrap_or_else(|| panic!("tokens.ts 缺 EASING_POINTS.{key}"));
        let inner = line[needle.len()..]
            .split(']')
            .next()
            .unwrap_or_else(|| panic!("tokens.ts EASING_POINTS.{key} 未闭合"));
        let vals: Vec<f32> = inner
            .split(',')
            .map(|s| {
                s.trim()
                    .parse()
                    .unwrap_or_else(|e| panic!("tokens.ts EASING_POINTS.{key} 解析失败: {e}"))
            })
            .collect();
        assert_eq!(vals.len(), 4, "tokens.ts EASING_POINTS.{key} 应为四点");
        [vals[0], vals[1], vals[2], vals[3]]
    }

    /// 守卫：后端令牌 == 前端 tokens.ts（时长 / 曲线 / 弹簧 / 延迟）。
    #[test]
    fn rust_motion_tokens_match_frontend_tokens() {
        assert_eq!(ts_duration("fast"), DURATION_FAST_MS);
        assert_eq!(ts_duration("base"), DURATION_BASE_MS);
        assert_eq!(ts_duration("slow"), DURATION_SLOW_MS);
        assert_eq!(ts_duration("morph"), DURATION_MORPH_MS);
        assert_eq!(ts_duration("wake"), DURATION_WAKE_MS);
        assert_eq!(ts_duration("exit"), DURATION_EXIT_MS);
        assert_eq!(ts_duration("quick"), DURATION_QUICK_MS);
        assert_eq!(ts_duration("state"), DURATION_STATE_MS);
        assert_eq!(ts_points("standard"), EASE_STANDARD);
        assert_eq!(ts_points("enter"), EASE_ENTER);
        assert_eq!(ts_points("exit"), EASE_EXIT);
        assert!(
            TOKENS_TS.contains(&format!("enterMs: {SPRING_ENTER_MS}, exitMs: {SPRING_EXIT_MS}")),
            "SPRING 与 tokens.ts 不一致"
        );
        assert!(
            TOKENS_TS.contains(&format!("contentIn: {DELAY_CONTENT_IN_MS}")),
            "DELAY 与 tokens.ts 不一致"
        );
    }

    /// 守卫：后端渲染路径不再出现裸曲线/裸毫秒（统一引用 motion 常量或前端传值）。
    #[test]
    fn backend_has_no_bare_motion_literals() {
        let layer = include_str!("hdr_layer.rs");
        assert!(!layer.contains("hover_ease_out"), "hover 自写缓动应已删除");
        assert!(!layer.contains("HOVER_SWITCH_MS: u32 = 1"), "hover 切换时长应引用令牌");
        assert!(!layer.contains("HOVER_ENTER_MS: u32 = 1"), "hover 进入时长应引用令牌");
        assert!(!layer.contains("HOVER_LEAVE_MS: u32 = 1"), "hover 离开时长应引用令牌");
        assert!(!layer.contains("DIM_FADE_MS: u32 = 1"), "压暗渐入时长应引用令牌");
        assert!(!layer.contains("const OUT_S"), "退出淡出时长应引用令牌");
        let cmds = include_str!("commands/mod.rs");
        assert!(
            !cmds.contains("let mut curve = ["),
            "D34 过渡缺省曲线应引用令牌，不得写裸四点"
        );
    }
}
