/**
 * 动效模块 · 令牌（唯一数字来源）。
 *
 * 规范（D44 · 参考 Apple 官方曲线，2026-12-16）：
 *  - 曲线三条（按语义，不再各写一套）：
 *    standard = 屏幕内状态/位置变化（含 D46 hover 边框切换几何；Core Animation 默认
 *      kCAMediaTimingFunctionDefault，等价 cubic-bezier(0.25, 0.1, 0.25, 1)）；
 *    enter = 出现/进入（含 hover 进入、切换的边框可见度与标题淡入；Core Animation
 *      Ease Out，cubic-bezier(0, 0, 0.58, 1)）；
 *    exit = 消失/退场（UIKit easeIn，cubic-bezier(0.42, 0, 1, 1)）。
 *  - 时长按语义取 DURATION：进入 base/slow、退场 exit、容器变换 morph、
 *    原生唤醒/淡入 wake/fast、微交互 quick、WebView 界面状态 state。
 *  - 镜像：CSS 侧 `motion.css`（同值）、后端 Rust 侧 `src-tauri/src/motion.rs`
 *    （同值）。三处一致由 `scripts/check-motion.ps1` 与 `motion.rs` 单测校验。
 * 组件/后端禁止写裸毫秒/裸曲线，一律用这里的常量、令牌变量或 <Motion mode="...">。
 */

/** 时长（ms），语义分配。 */
export const DURATION = {
  /** 退场（快：让开视线）；原生压暗渐入（DIM 系数线性渐变）同值 */
  fast: 100,
  /** 入场（比退场长：要被看见） */
  base: 200,
  /** 整窗、大面板、原生窗口 chrome（CHROME_WAKE / D43 hover 进入与切换） */
  slow: 220,
  /** 容器变换（确认过渡，JS 驱动） */
  morph: 380,
  /** 原生层唤醒淡入 / 展开内容淡入 */
  wake: 140,
  /** 原生层退出淡出 / 面板关闭缩出 */
  exit: 120,
  /** 滑杆拇指等微交互 */
  quick: 80,
  /** WebView 界面状态变化（悬停底色、页签切换） */
  state: 160,
} as const;

/** 缓动曲线四点（x1, y1, x2, y2）——**唯一数值来源**；EASING 字符串由它派生。 */
export const EASING_POINTS = {
  standard: [0.25, 0.1, 0.25, 1],
  enter: [0, 0, 0.58, 1],
  exit: [0.42, 0, 1, 1],
} as const;

export type EasingName = keyof typeof EASING_POINTS;

const bezier = (p: readonly number[]) => `cubic-bezier(${p.join(", ")})`;

/** 曲线（字符串，供 WAAPI / 内联样式用）。 */
export const EASING: Record<EasingName, string> = {
  standard: bezier(EASING_POINTS.standard),
  enter: bezier(EASING_POINTS.enter),
  exit: bezier(EASING_POINTS.exit),
};

/** 五种语义过渡模式（docs/04 §3.2）。`transform` 由 JS 逐帧驱动，不进 CSS。 */
export type MotionMode = "axisY" | "axisX" | "axisXBack" | "fade" | "scale";

/** 确认过渡（容器变换）的 JS 动画时长。 */
export const MORPH_MS = DURATION.morph;
/** 确认过渡曲线四点：后端 DComp / 逐拍与前端兜底 WAAPI 共用同一份
 *  `EASING_POINTS.enter`（D44 起统一为苹果 Ease Out，不再单独写曲线）。 */
export const MORPH_BEZIER = EASING_POINTS.enter;

/** 弹簧窗口（ms）：Apple WWDC18 口径的 response——入场 320、退场 140。
 *  与 motion.css 的 --m-dur-spring-in/out 同值。 */
export const SPRING = { enterMs: 320, exitMs: 140 } as const;

/** 延迟（ms）。 */
export const DELAY = { contentIn: 60 } as const;

/** 启动入场（chrome）：起点由原生 `hdr-layer-shown`（首帧真正上屏）给出，
 *  所以这里只描述"淡入本身"，不需要任何等待段。曲线 = 统一入场曲线。 */
export const CHROME_WAKE = {
  /** 淡入时长（整窗 chrome 令牌 slow） */
  enterMs: DURATION.slow,
  /** 曲线：统一入场 Ease Out（Apple Core Animation） */
  ease: EASING.enter,
} as const;

/** 每种模式的时长与曲线：**按语义分配**，曲线只用统一三条：
 *  - 面板/工具条（axisY/axisX/axisXBack）：spring 响应 320/140，入场 Ease Out、退场 easeIn；
 *  - 小浮层（scale）：base/exit 200/120；
 *  - 纯淡（fade）：base/exit 200/120。 */
export const MODE_TIMING: Record<
  MotionMode,
  { enterMs: number; exitMs: number; easeIn: string; easeOut: string }
> = {
  axisY: { enterMs: SPRING.enterMs, exitMs: SPRING.exitMs, easeIn: EASING.enter, easeOut: EASING.exit },
  axisX: { enterMs: SPRING.enterMs, exitMs: SPRING.exitMs, easeIn: EASING.enter, easeOut: EASING.exit },
  axisXBack: { enterMs: SPRING.enterMs, exitMs: SPRING.exitMs, easeIn: EASING.enter, easeOut: EASING.exit },
  scale: { enterMs: DURATION.base, exitMs: DURATION.exit, easeIn: EASING.enter, easeOut: EASING.exit },
  fade: { enterMs: DURATION.base, exitMs: DURATION.exit, easeIn: EASING.enter, easeOut: EASING.exit },
};
