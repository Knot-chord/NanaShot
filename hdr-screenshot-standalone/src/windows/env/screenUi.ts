// 逐屏独立 UI 管理（D39/D40 收口，2026-12-15）——唯一来源。
//
// 背景（官方 High DPI / Per-Monitor V2 文档）：应用看到每块屏的原始物理像素；
// 窗口 DPI = 窗口主要所在显示器 DPI → 单 WebView overlay 跨并集时只有一个
// devicePixelRatio（窗口物理→CSS 换算 windowScale，当前环境=2，取主屏）。
// 因此"分屏独立"不能在 CSS 层按屏分裂 DPR，而是：
//   1) 每块屏 S 有自己的逻辑坐标系：原点=S 物理矩形左上角，1 逻辑 px = 物理 / S.scale；
//      屏 S 上的 UI 尺寸/位置只由 S.rect + S.work + S.scale 决定（不共享全局基准）。
//   2) 唯一坐标桥：窗口物理→CSS（css = (phys − windowOrigin) ÷ windowScale）——
//      windowScale 只承担坐标变换，不参与 UI 尺寸设计。
//   3) 本文件的 ScreenUi 帧是唯一数据结构：place/size 输出 overlay CSS 框；
//      cssScale = S.scale / windowScale 是帧的输出属性（供 transform:scale），
//      不是输入基准、也不是"全局 CSS 基准 × k"的补丁。
//
// 纯函数（无 Vue/DOM 依赖），可单测；帧由 useViewportGeom 随 monitors /
// dpi-snapshot / winPhys/viewport 响应式重建，不跨 DPI 缓存。

/** 物理矩形（并集物理坐标）或逻辑框（该屏逻辑坐标，原点=该屏物理左上角） */
export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface ScreenUiInput {
  /** 该屏物理矩形（并集物理坐标） */
  screen: Rect;
  /** 该屏工作区物理矩形（扣除任务栏；缺省 = screen） */
  work?: Rect;
  /** 该屏自己的 DPI 缩放（物理 px / 逻辑 px），独立取值 */
  scale: number;
  /** 窗口坐标桥：并集物理原点 */
  windowOrigin: { x: number; y: number };
  /** 窗口坐标桥：物理→CSS 换算（scaleX/scaleY，仅坐标变换） */
  windowScale: { x: number; y: number };
}

export interface ScreenUi {
  readonly screen: Rect;
  readonly work: Rect;
  readonly scale: number;
  /** 该屏工作区在该屏逻辑坐标中的矩形（逻辑 px） */
  readonly logicalWork: Rect;
  /** 该屏工作区在 overlay CSS 中的矩形 */
  readonly cssWork: Rect;
  /** 该屏 1 逻辑 px → CSS px（= scale / windowScale；帧输出属性） */
  readonly cssScale: { x: number; y: number };
  /** 逻辑框（该屏逻辑坐标）→ overlay CSS 框（唯一框映射入口） */
  place(box: Rect): Rect;
  /** 该屏逻辑长度 → CSS 长度（留白/尺寸常量换算） */
  size(w: number, h?: number): { w: number; h: number };
  /** 反向：overlay CSS 框 → 该屏逻辑框（已有 CSS 几何的 UI 用，如尺寸标签/选区工具条） */
  toLogical(box: Rect): Rect;
  /** 把逻辑框钳制在该屏逻辑工作区内（宽高超过工作区时压到工作区尺寸） */
  clampToWork(box: Rect): Rect;
}

function positive(n: number, fallback: number): number {
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

export function makeScreenUi(input: ScreenUiInput): ScreenUi {
  const screen = input.screen;
  const work = input.work ?? screen;
  // 防御非法输入（屏/窗口换算为 0 或 NaN）：钳到正数避免 NaN 扩散；正常路径不触发。
  const scale = positive(input.scale, 1);
  const wsx = positive(input.windowScale.x, 1);
  const wsy = positive(input.windowScale.y, 1);
  const ox = input.windowOrigin.x;
  const oy = input.windowOrigin.y;
  const logicalWork: Rect = {
    x: (work.x - screen.x) / scale,
    y: (work.y - screen.y) / scale,
    w: work.w / scale,
    h: work.h / scale,
  };
  const cssScale = { x: scale / wsx, y: scale / wsy };
  const place = (box: Rect): Rect => ({
    x: (screen.x + box.x * scale - ox) / wsx,
    y: (screen.y + box.y * scale - oy) / wsy,
    w: (box.w * scale) / wsx,
    h: (box.h * scale) / wsy,
  });
  const size = (w: number, h?: number) => ({
    w: (w * scale) / wsx,
    h: ((h ?? w) * scale) / wsy,
  });
  const toLogical = (box: Rect): Rect => ({
    x: (ox + box.x * wsx - screen.x) / scale,
    y: (oy + box.y * wsy - screen.y) / scale,
    w: (box.w * wsx) / scale,
    h: (box.h * wsy) / scale,
  });
  const clampToWork = (box: Rect): Rect => {
    const w = Math.min(box.w, logicalWork.w);
    const h = Math.min(box.h, logicalWork.h);
    return {
      x: Math.min(Math.max(box.x, logicalWork.x), logicalWork.x + logicalWork.w - w),
      y: Math.min(Math.max(box.y, logicalWork.y), logicalWork.y + logicalWork.h - h),
      w,
      h,
    };
  };
  return {
    screen,
    work,
    scale,
    logicalWork,
    cssWork: place(logicalWork),
    cssScale,
    place,
    size,
    toLogical,
    clampToWork,
  };
}
