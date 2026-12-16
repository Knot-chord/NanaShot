/**
 * D55：橡皮擦鼠标滚轮调大小——把 wheel 事件归一为「步数」（正=变大）。
 *
 * 既有尺寸规则：范围 8~96 css px、每步 4（useAnnoCore.stepEraserSize / 样式面板
 * 档位 ERASER_STEPS 同源）；这里只负责把不同设备/模式的 delta **归一**，步进
 * 单位与夹取仍由调用方按既有规则执行。
 *
 * 归一策略（鼠标手感保持不变、触控板小增量不跳变）：
 * - `deltaMode !== 0`（行/页模式，老式滚轮）：一次事件 = 一个刻度（±1 步）；
 * - `deltaMode === 0`（像素模式）：鼠标滚轮一个刻度典型 |deltaY|≈100~120 → 累计
 *   到 100 才步进一次（= 一个刻度一步）；触控板双指滚动/捏合合成的 wheel 单事件
 *   |deltaY| 很小（1~10 量级）→ 累计到同一阈值才走一步，避免每个小事件都跳 4px
 *   导致过灵敏/乱跳。
 */
export const ERASER_WHEEL_STEP_UNITS = 4;
/** 一个鼠标滚轮刻度对应的像素增量（Chromium/WebView2 像素模式典型值 100~120）。 */
const WHEEL_NOTCH_PX = 100;

/** 滚轮累计状态（调用方各持一份；工具切换/其它手势时可清零）。 */
export interface EraserWheelAccum {
  acc: number;
}

export function eraserWheelSteps(
  e: { deltaY: number; deltaMode: number },
  state: EraserWheelAccum
): number {
  if (!Number.isFinite(e.deltaY) || e.deltaY === 0) return 0;
  if (e.deltaMode !== 0) {
    state.acc = 0;
    return e.deltaY < 0 ? 1 : -1;
  }
  state.acc += e.deltaY;
  let steps = 0;
  while (Math.abs(state.acc) >= WHEEL_NOTCH_PX) {
    steps += state.acc < 0 ? 1 : -1;
    state.acc -= Math.sign(state.acc) * WHEEL_NOTCH_PX;
  }
  return steps;
}

/** 橡皮擦尺寸夹取（与既有范围 8~96 一致）。 */
export function clampEraserSize(v: number): number {
  return Math.min(96, Math.max(8, v));
}
