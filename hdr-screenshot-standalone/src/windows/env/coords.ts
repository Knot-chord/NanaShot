// 坐标空间唯一入口（2026-12-08 立：反复踩坑后收口）。
//
// 本项目同时存在三种坐标：
//   1. CSS / 窗口内像素（Vue 布局、选区 geom、DOM 事件）——单位是 CSS px；
//   2. 物理像素（monitors[]、WGC 快照、原生层并集坐标）——单位是物理 px；
//   3. 并集本地坐标（原生层可视树）——物理 px，原点 = 并集左上。
//
// 规则：**任何跨空间计算必须经过本文件**，禁止在自己代码里 `+ origin` 或
// `* scale` 手写拼接（历史上多次"位置/尺寸算错"都源于此：漏乘缩放、漏加原点、
// 或把 CSS px 当物理 px）。
//
// 另：这里也是"某点属于哪块屏"的唯一实现——判屏不许各写一份 find()。

export interface ScreenRect {
  x: number;
  y: number;
  w: number;
  h: number;
  hdr?: boolean;
}

/** 窗口内 CSS 坐标 → 物理坐标（并集坐标系）。origin 为并集原点（物理 px）。 */
export function cssToPhys(
  css: { x: number; y: number },
  origin: { vx: number; vy: number },
  scale: { x: number; y: number }
): { x: number; y: number } {
  return { x: origin.vx + css.x * scale.x, y: origin.vy + css.y * scale.y };
}

/** 物理点落在哪块屏（左闭右开，与 Windows 屏幕逻辑一致）。 */
export function screenAt<T extends ScreenRect>(
  screens: readonly T[],
  phys: { x: number; y: number }
): T | undefined {
  return screens.find(
    (s) => phys.x >= s.x && phys.x < s.x + s.w && phys.y >= s.y && phys.y < s.y + s.h
  );
}
