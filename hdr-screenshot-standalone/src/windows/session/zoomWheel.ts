/**
 * D56②：预览缩放 wheel 增量归一（触控板捏合灵敏度）。
 *
 * 当前缩放入口：完成态 Ctrl+滚轮 / 触控板捏合（Chromium 把捏合合成为
 * `wheel` 且 `ctrlKey=true`，与 Excalidraw 等一致的业界做法；页面级 zoom 已由
 * OverlayWindow 的 capture 守卫 preventDefault 拦掉）。增量按
 * `stepBase^(-deltaY/100)` 取幂——动态 stepBase 由图像体量决定（既有语义）。
 *
 * 问题：触控板捏合单事件 |deltaY| 很小（常见 1~10 量级，鼠标滚轮刻度典型
 * 100~120），按 /100 取幂几乎不动 → 用户反馈「触控板缩放灵敏度太低」。
 * 取舍：仅对「像素模式且小增量」按 TP_ZOOM_GAIN 放大（鼠标滚轮与行/页模式
 * 完全不变 → 鼠标手感保持）；缩放语义/范围/光标锚定/边界全部沿用既有 zoomAt。
 */
/** 触控板捏合增量增益（小增量换算到鼠标刻度量级；实机手感可调）。 */
export const TP_ZOOM_GAIN = 5;
/** 「触控板小增量」阈值：像素模式且 |deltaY| < 该值（鼠标刻度 100~120 远大于此）。 */
export const TP_ZOOM_SMALL_DELTA = 40;

/** wheel delta 像素归一：行(1)/页(2)模式按常见行高/页高换算；像素(0)原样。 */
export function normalizeWheelPixels(deltaY: number, deltaMode: number): number {
  if (deltaMode === 1) return deltaY * 16;
  if (deltaMode === 2) return deltaY * 400;
  return deltaY;
}

/** 是否触控板捏合式小增量（像素模式 + 小 |deltaY|）。 */
export function isTouchpadPinchDelta(deltaY: number, deltaMode: number): boolean {
  return deltaMode === 0 && Math.abs(deltaY) < TP_ZOOM_SMALL_DELTA;
}

/** 缩放用有效增量：触控板小增量放大 TP_ZOOM_GAIN；鼠标滚轮/行页模式原样。 */
export function zoomEffectiveDelta(deltaY: number, deltaMode: number): number {
  const normalized = normalizeWheelPixels(deltaY, deltaMode);
  return isTouchpadPinchDelta(deltaY, deltaMode) ? normalized * TP_ZOOM_GAIN : normalized;
}
