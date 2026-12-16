// D57：完成态预览平移/缩放纯几何数学（node 单测：scripts/test-screen-ui.mjs）。
//
// 统一口径（单一来源）：
// - **增量平移**：中键拖拽 / 锁定的左键空白拖拽 / 滚轮平移 / 触控板双指平移，
//   全部对"当前 pan"应用本次增量后、用**当前 zoom** 钳制一次（panByDelta）。
//   不再以“pointerdown 起点 + 总位移”重算——那条路径会：
//   ① 越界后回拖：图像先被钳在边界（假死区），指针回到越界点才动 → 一步跳回；
//   ② 拖拽中并发滚轮/缩放改了 resultPan，下一次 move 用旧起点重算并覆盖对方 → 跳位。
// - **缩放钳制同源**：zoomViewAt 先按锚定公式求新 pan，再用**新 zoom（z1）**钳制；
//   旧实现用旧 zoom 钳制，会把越界 pan 写进状态，留到下一次平移/缩放才被钳回 → 跳位。
// - 平移/缩放都只产出新的 pan/zoom 值，由 useResultView 唯一写入（状态真源）。
export type PanPoint = { x: number; y: number };
export type ResultGeom = { x: number; y: number; w: number; h: number };
/** 钳制边界（css 坐标，来自落点屏工作区帧与顶/底工具栏让位，口径与 resultTarget 同源）。 */
export type PanBounds = {
  nearX: number;
  farX: number;
  nearY: number;
  farY: number;
};

/** 单轴钳制：范围 = 近边贴屏近边到远边贴屏远边（lo..hi），再与 0 取并
 * （pan=0 恒合法：初始态/双击复位零跳变；未溢出轴成 [lo,hi]，lo<0<hi 四向可挪）。 */
function axis(
  v: number,
  t0: number,
  size: number,
  zoom: number,
  near: number,
  far: number
): number {
  const lo = near - t0;
  const hi = far - t0 - zoom * size;
  return Math.min(Math.max(v, Math.min(0, lo, hi)), Math.max(0, lo, hi));
}

/** 用给定 zoom 钳制 pan（与 resultTarget/落点屏同源边界；不读模块状态）。 */
export function clampPanAt(
  p: PanPoint,
  t: ResultGeom,
  zoom: number,
  b: PanBounds
): PanPoint {
  return {
    x: axis(p.x, t.x, t.w, zoom, b.nearX, b.farX),
    y: axis(p.y, t.y, t.h, zoom, b.nearY, b.farY),
  };
}

/** 增量平移：在当前 pan 上叠加本次屏幕位移（css px）后钳制。
 *  越界后立即回拖会立刻跟手（无累计 overshoot 死区）；并发 wheel/zoom 的 pan
 *  变更天然保留（下一次增量在最新 pan 上叠加）。 */
export function panByDelta(
  p: PanPoint,
  dx: number,
  dy: number,
  t: ResultGeom,
  zoom: number,
  b: PanBounds
): PanPoint {
  return clampPanAt({ x: p.x + dx, y: p.y + dy }, t, zoom, b);
}

/** 光标锚定缩放：光标下内容点缩放前后不动
 *  pan' = cursor - pos - (cursor - pos - pan) × (z1/z0)。
 *  返回的 pan 用**新 zoom z1** 钳制（与写入的 zoom 同一来源，杜绝遗留越界 pan）。 */
export function zoomViewAt(
  p: PanPoint,
  z0: number,
  z1: number,
  cx: number,
  cy: number,
  t: ResultGeom,
  b: PanBounds
): { pan: PanPoint; zoom: number } {
  if (z1 === z0) return { pan: { ...p }, zoom: z0 };
  const px = cx - t.x;
  const py = cy - t.y;
  const raw = {
    x: px - (px - p.x) * (z1 / z0),
    y: py - (py - p.y) * (z1 / z0),
  };
  return { pan: clampPanAt(raw, t, z1, b), zoom: z1 };
}
