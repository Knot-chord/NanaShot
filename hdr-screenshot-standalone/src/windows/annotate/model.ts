/**
 * 标注数据模型（D1，方案 v12.4 §第三部分五 元素数据模式）
 *
 * 参考 Selah / MarkerOn：维护元素数据列表 + 快照式撤销/重做历史，支持
 * 选中、移动、缩放（二次调整）、序列化。坐标全部为**成品图物理像素**
 * （与标注 canvas 的 width/height 同系，1:1 导出无需换算）。
 *
 * 渲染与导出共用同一模型：预览 canvas 直接渲染元素；导出时按同一批元素
 * 渲染成透明 PNG 交后端 alpha 合成（16-bit PNG 空间合成不降级色深，
 * JXR 恒为原始 FP16 底片不含标注）。
 */

export type AnnoKind =
  | "rectangle"
  | "ellipse"
  | "arrow"
  | "line"
  | "pen"
  | "eraser"
  | "text"
  | "highlight"
  | "mosaic";

/** 9 工具全量列表（样式集遍历/初始化用） */
export const ALL_KINDS: AnnoKind[] = [
  "rectangle",
  "ellipse",
  "arrow",
  "line",
  "pen",
  "eraser",
  "text",
  "highlight",
  "mosaic",
];

/** 高亮子形状（2026-09-03：矩形/圆形/自由涂抹——用户要求高亮不止矩形） */
export type HlShape = "rect" | "ellipse" | "free";

/** 高亮子形状入口（工具栏下拉 + 样式面板记忆） */
export const HL_SHAPES: { key: HlShape; label: string }[] = [
  { key: "rect", label: "矩形" },
  { key: "ellipse", label: "圆形" },
  { key: "free", label: "自由" },
];

/** 工具栏 11 入口 = 9 工具 + 撤销 + 重做（方案 v12.4 §第四部分六 + 橡皮擦） */
export type AnnoTool = AnnoKind | "undo" | "redo";

export interface AnnoEl {
  id: number;
  kind: AnnoKind;
  /** 外接矩形（左上角 + 宽高，成品图物理像素；w/h 恒正） */
  x: number;
  y: number;
  w: number;
  h: number;
  /** 直线/箭头两端点（成品图物理像素；存在时渲染/调整优先用两点，
   *  外接矩形由两点推导同步——拖端点二次调整不割裂） */
  sx?: number;
  sy?: number;
  ex?: number;
  ey?: number;
  /** pen 轨迹点（成品图物理像素，仅 pen 使用） */
  pts?: { x: number; y: number }[];
  /** 主色（CSS 颜色串） */
  color: string;
  /** 描边宽（物理像素） */
  strokeWidth: number;
  /** 整体透明度 0~1 */
  opacity: number;
  /** 形状组（矩形/椭圆/箭头/直线）虚线标记：双击元素切换 */
  dashed?: boolean;
  /** 箭头双头标记（arrow 元素，2026-09-02 批 3 面板开关） */
  double?: boolean;
  /** 文字内容（text 元素） */
  text?: string;
  /** 字号（物理像素，text 元素） */
  fontSize?: number;
  /** 文字背景填充（text 元素：深底圆角矩形 + 白字，Snipaste 语义——
   *  复杂背景可读性，2026-09-02 批 3） */
  textBg?: boolean;
  /** 高亮子形状（highlight 元素，2026-09-03）：rect 矩形 / ellipse 圆形 /
   *  free 自由涂抹（pts 轨迹宽笔触） */
  hlShape?: HlShape;
  /** 标注亮度（2.4 消费·相对 SDR 白倍数 0.1~4.0；缺省 1.0·旧数据无此字段） */
  brightness?: number;
}

export type AnnoPoint = { x: number; y: number };

/** 元素 id 递增源（跨会话重置清零） */
let nextId = 1;
export function allocAnnoId(): number {
  return nextId++;
}
export function resetAnnoIds() {
  nextId = 1;
}

/** 9 工具中文名（title 提示） */
export const TOOL_LABELS: Record<AnnoKind, string> = {
  rectangle: "矩形",
  ellipse: "椭圆",
  arrow: "箭头",
  line: "直线",
  pen: "画笔",
  eraser: "橡皮擦",
  text: "文字",
  highlight: "高亮",
  mosaic: "马赛克",
};

/** 形状组（支持虚线） */
export const SHAPE_KINDS: AnnoKind[] = ["rectangle", "ellipse", "arrow", "line"];

/** 可调样式（样式面板状态，用户反馈：标记要支持不同色彩、粗细等细节调整）。
 * 字段按工具分派：形状/画笔 → color+strokeWidth；文字 → textColor+textSize；
 * 高亮 → highlightColor+opacity；马赛克 → mosaicBlock。 */
export interface AnnoStyle {
  /** 形状/画笔主色（CSS 颜色串） */
  color: string;
  /** 描边宽（物理像素） */
  strokeWidth: number;
  /** 文字颜色 */
  textColor: string;
  /** 字号（物理像素） */
  textSize: number;
  /** 高亮填充（含透明度，如 rgba(255,210,77,0.32)） */
  highlightColor: string;
  /** 高亮不透明度 0~1（独立滑块，粗细对高亮无意义） */
  highlightOpacity: number;
  /** 马赛克块（物理像素） */
  mosaicBlock: number;
  /** 形状组默认虚线（面板线型切换入口；双击元素切换保留） */
  dashed: boolean;
  /** 箭头默认双头（面板切换；仅 arrow 分派） */
  arrowDouble: boolean;
  /** 文字背景填充（废弃 r12：用户裁定「文字的深底调整就没必要有了」，
   * 仅保留字段兼容历史数据，渲染恒纯色） */
  textBg: boolean;
  /** 形状/文字整体透明度 0~1（高亮用 highlightOpacity 独立） */
  opacity: number;
  /** 橡皮擦半径（css px，2026-09-03：Ctrl+滚轮 / 样式面板档位调整） */
  eraserSize: number;
  /** 高亮默认子形状（样式记忆；工具栏下拉切换时写入） */
  hlShape: HlShape;
  /** 标注亮度（定稿 13.4/13.5，1.1 提前落地）：相对 SDR 白倍数（0.1~4.0，
   * 1.0 = 80 nits 基准）。纯数据零渲染（第四红线）——消费随主线 B 2.4
   * （D3D 合成）启用；旧持久化数据无此字段 → 可选，消费处 `?? 1` */
  brightness?: number;
}

/** 全工具样式集（2026-10-12 用户裁定：一个标记功能一个样式，切工具互不干扰——
 * 每个工具独立一份默认样式记忆，与元素级样式（单条标记携带自身样式）两层独立） */
export type AnnoStyleSet = Record<AnnoKind, AnnoStyle>;

/** 全工具默认样式集（每工具独立副本；后续修改互不影响） */
export function defaultAnnoStyleSet(): AnnoStyleSet {
  const set = {} as AnnoStyleSet;
  for (const k of ALL_KINDS) {
    // 亮度记忆：按工具分别继承上次设定（局部优先，旧全局键兜底，最后回默认 1）
    let saved = DEFAULT_STYLE.brightness;
    try {
      const raw =
        localStorage.getItem(`anno.brightness.${k}`) ??
        localStorage.getItem("anno.brightness");
      const v = Number(raw);
      if (Number.isFinite(v) && v >= 0.1 && v <= 4) saved = v;
    } catch {
      /* 无存储环境（测试/SSR）：用默认值 */
    }
    set[k] = { ...DEFAULT_STYLE, brightness: saved };
  }
  return set;
}

/** 默认样式（物理像素）；颜色取 Nahida 草木绿系 + 常用标注色 */
export const DEFAULT_STYLE: AnnoStyle = {
  color: "#8FA36B", // 草木绿（用户裁定暖调黄绿）
  strokeWidth: 3,
  textColor: "#F5F0E8",
  textSize: 36,
  // r14 用户裁定「高亮不透明度预设直接给到 100%」：完全遮盖，半透明为可选档位
  highlightColor: "rgba(255, 210, 77, 1)", // 荧光黄（alpha 与 highlightOpacity 对齐）
  highlightOpacity: 1,
  mosaicBlock: 12, // 马赛克块（物理像素；对齐档位 MOSAIC_STEPS）
  dashed: false,
  arrowDouble: false,
  textBg: false, // 废弃（r12）：保留字段兼容历史持久化数据，渲染不再使用
  opacity: 1,
  eraserSize: 24, // 橡皮擦默认半径（对齐 STROKE 档位级视觉）
  hlShape: "rect",
  brightness: 1, // 标注亮度（相对 SDR 白倍数，1.0 = 不调；消费随主线 B 2.4）
};

/** 描边宽档位（物理像素；QQ 截图档位范式——圆点直径直观呈现） */
export const STROKE_STEPS = [2, 3, 4, 6, 8];

/** 字号档位（物理像素） */
export const TEXT_SIZE_STEPS = [12, 16, 20, 28, 36, 48];

/** 形状/文字整体透明度档位 */
export const OPACITY_STEPS = [1, 0.75, 0.5, 0.3];

/** 高亮不透明度档位（r14：100% 为默认首档，用户裁定预设直接不透明） */
export const HIGHLIGHT_OPACITY_STEPS = [1, 0.75, 0.5, 0.3];

/** 标注亮度档位（2.4·相对 SDR 白倍数 0.1~4.0）：首档 1 = 不调（默认），
 * 0.5 = 暗化，>1 = HDR 提亮（只对 HDR 显示环境有完整语义） */
export const BRIGHTNESS_STEPS = [1, 1.5, 2, 3, 4];

/** 马赛克块档位（物理像素） */
export const MOSAIC_STEPS = [4, 8, 12, 16, 24];

/** 橡皮擦半径档位（css px，样式面板按钮；Ctrl+滚轮自由步进 4、范围 8~96） */
export const ERASER_STEPS = [12, 16, 24, 32, 48, 64];

/** 色板（样式面板：点击即选；形状/画笔/文字共用，高亮取半透明化） */
export const COLOR_PALETTE = [
  "#8FA36B", // 草木绿（默认）
  "#F5F0E8", // 米白
  "#FF6B6B", // 珊瑚红
  "#FFD24D", // 荧光黄
  "#4DC9F6", // 天蓝
  "#9B6DFF", // 紫
  "#FF9F43", // 橙
  "#57D9A3", // 青绿
  "#31451F", // 深绿
  "#20252E", // 炭黑
];

/** 高亮专用色（荧光笔语义：高透明低遮盖，Snipaste 同款） */
export const HIGHLIGHT_PALETTE = [
  "#FFD24D", // 荧光黄（默认）
  "#57D9A3", // 荧光绿
  "#4DC9F6", // 荧光蓝
  "#FF8FBF", // 荧光粉
  "#FF9F43", // 荧光橙
];

/** 由色板基色 + 高亮不透明度合成高亮填充色 */
export function highlightFill(base: string, opacity: number): string {
  return `rgba(${hexToRgb(base) ?? "255, 210, 77"}, ${opacity})`;
}

function hexToRgb(hex: string): string | null {
  const m = /^#([0-9a-f]{6})$/i.exec(hex.trim());
  if (!m) return null;
  const n = parseInt(m[1], 16);
  return `${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}`;
}

/** 深色胶囊上的工具选中态：浅底 + 深字（与 --nahida-green / --nahida-green-deep 同值）*/
export const TOOL_ACTIVE_BG = "#9EC07C";
export const TOOL_ACTIVE_FG = "#40532D";

/** 元素深拷贝（快照式历史：全量深拷贝，元素为纯 JSON 数据） */
export function cloneEl(el: AnnoEl): AnnoEl {
  return {
    ...el,
    pts: el.pts ? el.pts.map((p) => ({ ...p })) : undefined,
  };
}
export function cloneEls(els: AnnoEl[]): AnnoEl[] {
  return els.map(cloneEl);
}

/** pts 轨迹 → 外接矩形同步（r14 最佳拟合）：free 高亮绘制过程只推 pts，
 * 外框 x/y/w/h 未同步——命中判定、选中框、形状转换（free → rect/ellipse）
 * 全部依赖外框。按轨迹点计算最小外接矩形写入（与同步线/箭头外框同语义）。 */
export function syncRectFromPts(el: AnnoEl) {
  const pts = el.pts;
  if (!pts || pts.length === 0) return;
  let minX = pts[0].x;
  let minY = pts[0].y;
  let maxX = pts[0].x;
  let maxY = pts[0].y;
  for (const p of pts) {
    if (p.x < minX) minX = p.x;
    if (p.x > maxX) maxX = p.x;
    if (p.y < minY) minY = p.y;
    if (p.y > maxY) maxY = p.y;
  }
  el.x = minX;
  el.y = minY;
  el.w = Math.max(1, maxX - minX);
  el.h = Math.max(1, maxY - minY);
}

// ---------- 样式持久化（2026-09-02 批 3，Snipaste 行为：样式记忆正确） ----------
// Snipaste changelog 明确修复过「未记住文字大小/箭头样式」——样式面板修改
// 即写 localStorage，会话重置读回；仅模式/形状会话级重置（用户历史裁定不冲突）。
// 2026-10-12 用户裁定升级：一个标记功能一个样式——持久化结构由单对象改为
// 按工具分键（AnnoStyleSet），旧单对象数据自动迁移（全字段复制到每工具，
// 字段按工具分派读取，多带无害）。

/** 标注样式持久化键 */
const ANNO_STYLE_KEY = "nahida-anno-style";

/** 读持久化样式集（容错：坏 JSON / 缺字段逐字段回退默认——坏数据不得拖垮标注；
 * 旧版单对象结构自动迁移为按工具分键） */
export function loadAnnoStyles(): AnnoStyleSet {
  const def = defaultAnnoStyleSet();
  try {
    const raw = localStorage.getItem(ANNO_STYLE_KEY);
    if (!raw) return def;
    const saved = JSON.parse(raw) as Partial<AnnoStyleSet> & Partial<AnnoStyle>;
    if (saved.rectangle && typeof saved.rectangle === "object") {
      // v2 结构：逐工具合并
      for (const k of ALL_KINDS) {
        const s = (saved as Partial<AnnoStyleSet>)[k];
        if (s) def[k] = { ...def[k], ...s };
      }
      return def;
    }
    // 旧单对象：全字段复制到每工具
    const legacy = { ...DEFAULT_STYLE, ...(saved as Partial<AnnoStyle>) };
    for (const k of ALL_KINDS) def[k] = { ...legacy };
    return def;
  } catch {
    return def;
  }
}

/** 写持久化样式集（样式面板修改即写；失败静默——localStorage 禁用等不阻断标注） */
export function saveAnnoStyles(set: AnnoStyleSet) {
  try {
    localStorage.setItem(ANNO_STYLE_KEY, JSON.stringify(set));
  } catch {
    /* 忽略：持久化失败不影响本次会话 */
  }
}
