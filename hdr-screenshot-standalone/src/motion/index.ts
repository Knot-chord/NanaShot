/** 动效模块统一出口。CSS 令牌与过渡规则见 `motion.css`（main.ts 已引入）。 */
export { default as Motion } from "./Motion.vue";
export {
  DURATION,
  EASING,
  EASING_POINTS,
  MORPH_MS,
  MORPH_BEZIER,
  SPRING,
  DELAY,
  CHROME_WAKE,
  MODE_TIMING,
} from "./tokens";
export type { MotionMode } from "./tokens";
/** 档位滑动指示器（S8）：标注样式档位 / 设置页标签共用的**唯一**指示器实现 */
export { vSegPill } from "./segPill";
