/**
 * 标注颜色选择编排 composable（定稿 13.3 颜色选择器——2026-10-13 定稿落地计划 1.1）
 *
 * 职责边界：
 * - 单一 currentColor 状态源（选中元素优先，否则当前工具默认样式——与 StylePanel
 *   旧 styleColor 语义同源）：色盘 / Hex-RGB 输入 / 预设色板 / 取色器四路联动。
 * - 写逻辑唯一入口 = ctx.applyPatch（父组件 setStyle 包装）：本模块零私有标注
 *   写入，分派口径与父组件同源（批B 迁 useAnnoCore 后接口不变零返工）。
 * - 色盘拖动会话历史纪律：按下 begin（仅选中元素时）→ 拖动 live → 松手 commit，
 *   与旧「色相+明度双滑块」同栈纪律（拖动过程不污染历史）。
 * - 取色器状态机（定稿 13.3 + 计划 1.1；fb-picker 重构 2026-10-13）：startPick
 *   进入（样式面板收回·父组件编排）→ 取色层（父组件 DOM）全窗口接管（fixed
 *   覆盖整窗，任何点击只做取色，杜绝误触发平移/绘制等交互）→ 移动实时采样
 *   预览（浮层：色块 + hex + HDR 态亮度——即进入模式提示）→ 图内单击定色写
 *   currentColor（HDR 预览态同写 brightness，用户裁定：取色+取亮度联动）→
 *   退出并弹回样式面板（父组件编排）；图外单击忽略；Esc 一口气全退（取色
 *   取消 + 会话退出——2026-10-20 用户裁定改设计）。
 * - 坐标换算基准 = 成品图（result-wrap）实际渲染盒（ctx.pickRect 含 transform），
 *   任意缩放/平移下与成品图严格对齐；指针出盒 = 成品图外。
 * - 纯 DOM/CSS 色盘（白→色相叠透明→黑双层渐变 SV 面板 + 彩虹色相条），
 *   零 canvas、零依赖；UI 控件属 WebView2 永久层，与批7 零冲突。
 */
import { computed, ref, watch, type Ref } from "vue";
import { flog } from "../../flog";
import { createLatestTask } from "../sync/latest";
import { AnnoHistory } from "./history";
import type { ScreenUi } from "../env/screenUi";
import {
  COLOR_PALETTE,
  highlightFill,
  type AnnoEl,
  type AnnoKind,
  type AnnoStyle,
  type AnnoStyleSet,
} from "./model";

/** 后端取色采样结果（1.5 sample_color 命令契约）：
 * raw = FP16 scRGB 线性全值（1.0 = 80 nits，>1 为 HDR 亮度语义）；
 * mapped = 后端单像素复用显示管线 tone_map_pixel 的 sRGB 编码 0-1
 * （所见即所得——SDR 预览态取色与用户所见一致）。 */
export interface SampleResult {
  raw: [number, number, number];
  mapped: [number, number, number];
  /** 后端直接给出的单点 Rec.709 相对亮度（线性 scRGB，1.0 = 80 nits） */
  luminance: number;
  /** 该像素所属屏的 Windows SDR 白点（nits） */
  sdr_white_nits: number;
}

/** 颜色编排依赖注入（父组件状态与工具函数） */
export interface AnnoStyleCtx {
  /** 全工具默认样式集（当前工具分键读写源） */
  styleSet: Ref<AnnoStyleSet>;
  /** 标注元素列表（选中元素读取） */
  els: Ref<AnnoEl[]>;
  /** 当前选中元素 id */
  selectedId: Ref<number | null>;
  /** 面板分派目标 kind（选中元素优先，否则当前工具） */
  kind: () => AnnoKind;
  /** 样式变更统一入口（父组件 setStyle 包装：commit 入史 / live 拖动中） */
  applyPatch: (patch: Partial<AnnoStyle>, mode: "commit" | "live") => void;
  /** 快照式历史栈（色盘拖动会话 begin/commit） */
  history: AnnoHistory;
  /** 历史版本戳（begin/commit 后自增恢复响应式） */
  historyVer: Ref<number>;
  /** 成品图物理尺寸（取色坐标钳制） */
  physSize: () => { w: number; h: number };
  /** 成品图（result-wrap）实际渲染盒（含 transform）——取色全窗口接管后
   * 按图等比换算指针坐标；指针出盒 = 成品图外（null = 图未挂载/零尺寸） */
  pickRect: () => { left: number; top: number; width: number; height: number } | null;
  /** 是否真实 HDR 预览（hdr_layer 纹理显示中）：HDR 态取色用 raw+取亮度，
   *  SDR 态只用 mapped */
  isHdrPreview: () => boolean;
  /** 后端采样（1.5 sample_color 包装；失败返回 null） */
  sampleColor: (x: number, y: number) => Promise<SampleResult | null>;
  /** 按 CSS 点取该点所在屏的逐屏 UI 帧（取色胶囊逐屏缩放/翻转；D39/D40） */
  screenUiAt: (cssX: number, cssY: number) => ScreenUi | null;
  /** CSS 视口坐标 → 屏幕物理坐标（并集窗口原点 + 缩放；与 HDR 层同口径） */
  toScreenPhys: (cssX: number, cssY: number) => { x: number; y: number };
  /** 取色原生胶囊（R2）：矩形为屏幕物理坐标、chip 为 scRGB 线性 raw；
   *  null/null = 隐藏。胶囊底/边框/阴影/色块由后端绘制，前端只叠文字 */
  pickCap: (
    rect: { x: number; y: number; w: number; h: number } | null,
    chip: [number, number, number] | null
  ) => void;
}

/** 传给 StylePanel 的颜色控制接口（值解包版：父组件 computed 包装后
 * 模板可直接 color.xxx 使用） */
export interface AnnoColorCtl {
  /** 当前色（高亮为合成 rgba；其余为 #RRGGBB）——四路联动单一状态源 */
  currentColor: string;
  /** 预设按值匹配（定稿 13.3：preset.selected = value == currentColor；
   *  高亮按 rgba 前缀 rgb 部分比较——不透明度独立） */
  presetActive: (base: string) => boolean;
  /** 预设点击（高亮取基色 + 当前不透明度合成） */
  pickPreset: (base: string) => void;
  /** 色盘展开面板开关 */
  customOpen: boolean;
  /** 点击彩色环：展开/收起面板 */
  openCustom: () => void;
  /** 色相 0-360 */
  hue: number;
  /** 饱和度 0-1 */
  sat: number;
  /** 明度 0-1 */
  val: number;
  /** 纯色相色（SV 面板右端渐变源） */
  svColor: string;
  /** SV 面板拖动会话：按下（选中元素时 begin 历史）/ 移动（live）/ 松手（commit） */
  svDown: () => void;
  svMove: (u: number, v: number) => void;
  svUp: () => void;
  /** 色相条拖动会话（历史纪律同上） */
  hueDown: () => void;
  hueMove: (h: number) => void;
  hueUp: () => void;
  /** Hex/RGB 自适应单输入草稿 */
  hexText: string;
  /** 输入草稿（解析前不回写） */
  onHexText: (t: string) => void;
  /** 解析应用（#RRGGBB / #RGB / rgb(r,g,b)；失败回退当前色） */
  applyHexText: () => void;
  /** 取色模式进行中（父组件据此显示取色层） */
  picking: boolean;
  /** 进入取色模式（2026-10-20 改设计：点取色器进入——样式面板收回由父组件
   * 编排；退出 = 图内定色自动退出 or Esc 全退） */
  startPick: () => void;
}

/** 模块级颜色工具（数值域；与 model.ts 的字符串域 hexToRgb 互补） */

function clamp01(x: number): number {
  return Math.min(1, Math.max(0, x));
}

/** 0-255 通道 → #RRGGBB（取色映射/HSV 合成共用） */
function rgbToHex(r: number, g: number, b: number): string {
  const to = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n)))
      .toString(16)
      .padStart(2, "0")
      .toUpperCase();
  return `#${to(r)}${to(g)}${to(b)}`;
}

/** HSV → #RRGGBB（标准 HSV→RGB 算法） */
function hsvToHex(h: number, s: number, v: number): string {
  const c = v * s;
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
  const m = v - c;
  let r = 0;
  let g = 0;
  let b = 0;
  if (h < 60) {
    r = c;
    g = x;
  } else if (h < 120) {
    r = x;
    g = c;
  } else if (h < 180) {
    g = c;
    b = x;
  } else if (h < 240) {
    g = x;
    b = c;
  } else if (h < 300) {
    r = x;
    b = c;
  } else {
    r = c;
    b = x;
  }
  return rgbToHex((r + m) * 255, (g + m) * 255, (b + m) * 255);
}

/** RGB（0-1）→ HSV（色盘状态同步用） */
function rgbToHsv(r: number, g: number, b: number): [number, number, number] {
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const d = max - min;
  let h = 0;
  if (d > 0) {
    if (max === r) h = 60 * (((g - b) / d) % 6);
    else if (max === g) h = 60 * ((b - r) / d + 2);
    else h = 60 * ((r - g) / d + 4);
  }
  if (h < 0) h += 360;
  const s = max === 0 ? 0 : d / max;
  return [h, s, max];
}

/** Hex/RGB 自适应解析（定稿 13.3 自定义输入）：#RRGGBB / #RGB / rgb(r,g,b)
 * （含 rgba 前缀兼容——高亮当前色反推）；失败返回 null */
function parseHexOrRgb(text: string): string | null {
  const t = text.trim();
  let m = /^#?([0-9a-f]{6})$/i.exec(t);
  if (m) return `#${m[1].toUpperCase()}`;
  m = /^#?([0-9a-f]{3})$/i.exec(t);
  if (m) {
    const s = m[1]
      .split("")
      .map((c) => c + c)
      .join("");
    return `#${s.toUpperCase()}`;
  }
  m = /^rgba?\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})/i.exec(t);
  if (m) return rgbToHex(+m[1], +m[2], +m[3]);
  return null;
}

/** 当前色（任意 CSS 颜色串）→ #RRGGBB（hexText 显示与 HSV 同步共用；
 * 高亮 rgba 取 rgb 部分） */
function currentColorToHex(c: string): string {
  return parseHexOrRgb(c) ?? COLOR_PALETTE[0];
}

/** scRGB 线性 → sRGB OETF。 */
function linearToSrgb(c: number): number {
  return c <= 0.0031308 ? 12.92 * c : 1.055 * Math.pow(c, 1 / 2.4) - 0.055;
}

export function useAnnoStyle(ctx: AnnoStyleCtx) {
  /** 选中元素（色盘拖动会话历史判定共用） */
  function selectedEl(): AnnoEl | null {
    if (ctx.selectedId.value == null) return null;
    return ctx.els.value.find((e) => e.id === ctx.selectedId.value) ?? null;
  }

  // ---------- 单一颜色状态（四路联动源） ----------

  /** 当前色（与 StylePanel 旧 styleColor 语义同源：选中元素优先，否则当前
   * 工具默认样式；高亮为合成 rgba，文字为 textColor，其余为 color） */
  const currentColor = computed(() => {
    const el = selectedEl();
    if (el) return el.color;
    const k = ctx.kind();
    const st = ctx.styleSet.value[k];
    if (k === "text") return st.textColor;
    if (k === "highlight") return st.highlightColor;
    return st.color;
  });

  // ---------- 色盘状态（HSV 与 currentColor 双向同步） ----------

  const hue = ref(0);
  const sat = ref(1);
  const val = ref(1);
  /** 纯色相色（SV 面板右端渐变源） */
  const svColor = computed(() => hsvToHex(hue.value, 1, 1));
  /** 色盘展开开关（定稿 13.1：彩色环点击展开面板） */
  const customOpen = ref(false);
  /** Hex/RGB 单输入草稿（定稿 13.3）：声明必须早于下方 immediate watch
   * （回调立即写 hexText.value——2026-10-13 起动 TDZ 崩根治，勿后移） */
  const hexText = ref("#8FA36B");

  /** 拖动会话标志：拖动中不回写 hue/sat/val（8bit 量化抖动防抖——拖动源
   * 即 hsv，watch 回算会有微小偏差导致 thumb 抖动） */
  let dragging = false;
  /** 本次拖动会话是否已 begin 历史（选中元素时才 begin） */
  let dragBegan = false;

  /** currentColor 外部变更（预设/Hex/取色/选中切换）→ 同步 HSV 与 hexText
   * （三者联动：任一处变其余实时同步） */
  watch(
    currentColor,
    (c) => {
      if (!dragging) {
        const hex = currentColorToHex(c);
        const rgb = parseHexOrRgb(hex);
        if (rgb) {
          const m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(rgb);
          if (m) {
            const [h, s, v] = rgbToHsv(
              parseInt(m[1], 16) / 255,
              parseInt(m[2], 16) / 255,
              parseInt(m[3], 16) / 255
            );
            hue.value = h;
            sat.value = s;
            val.value = v;
          }
        }
      }
      hexText.value = currentColorToHex(c);
    },
    { immediate: true }
  );

  // ---------- 写分派（单一入口：ctx.applyPatch → 父组件 setStyle） ----------

  /** 颜色 patch 按 kind 分派（沿用旧 applyCustomColor 口径）：高亮取基色 +
   * 当前不透明度合成；文字 → textColor；其余 → color */
  function setColor(hex: string, mode: "commit" | "live") {
    const k = ctx.kind();
    const patch: Partial<AnnoStyle> = {};
    if (k === "highlight") {
      const op = selectedEl()?.opacity ?? ctx.styleSet.value.highlight.highlightOpacity;
      patch.highlightColor = highlightFill(hex, op);
    } else if (k === "text") {
      patch.textColor = hex;
    } else {
      patch.color = hex;
    }
    ctx.applyPatch(patch, mode);
  }

  // ---------- 预设色板（按值匹配；定稿 13.3） ----------

  /** 高亮比较 rgba 前缀 rgb 部分（不透明度独立档位），其余精确匹配 */
  function presetActive(base: string): boolean {
    if (ctx.kind() === "highlight") {
      const cur = currentColor.value;
      const m = /^rgba\(([\d, ]+),/.exec(cur);
      if (m) {
        const rgb = m[1].replace(/\s+/g, "");
        return highlightFill(base, 0.5).startsWith(`rgba(${rgb},`);
      }
      return false;
    }
    return currentColor.value.toLowerCase() === base.toLowerCase();
  }

  function pickPreset(base: string) {
    setColor(base, "commit");
  }

  function openCustom() {
    customOpen.value = !customOpen.value;
  }

  // ---------- 色盘拖动会话（历史纪律与旧双滑块同源） ----------

  function dragDown() {
    dragging = true;
    dragBegan = false;
    if (selectedEl()) {
      ctx.history.begin(ctx.els.value);
      ctx.historyVer.value++;
      dragBegan = true;
    }
  }

  function dragUp() {
    dragging = false;
    if (dragBegan) {
      ctx.history.commit(ctx.els.value);
      ctx.historyVer.value++;
      dragBegan = false;
    }
  }

  function svDown() {
    dragDown();
  }
  function svMove(u: number, v: number) {
    sat.value = clamp01(u);
    val.value = clamp01(v);
    setColor(hsvToHex(hue.value, sat.value, val.value), "live");
  }
  function svUp() {
    dragUp();
  }
  function hueDown() {
    dragDown();
  }
  function hueMove(h: number) {
    hue.value = ((Math.round(h) % 360) + 360) % 360;
    setColor(hsvToHex(hue.value, sat.value, val.value), "live");
  }
  function hueUp() {
    dragUp();
  }

  // ---------- Hex/RGB 自适应单输入（定稿 13.3） ----------

  function onHexText(t: string) {
    hexText.value = t;
  }
  function applyHexText() {
    const hex = parseHexOrRgb(hexText.value);
    if (!hex) {
      // 解析失败回退当前色（诚实反馈：输入框还原，不静默吞错）
      hexText.value = currentColorToHex(currentColor.value);
      return;
    }
    setColor(hex, "commit");
  }

  // ---------- 取色器状态机（计划 1.1 + 1.5；fb-picker 重构：单点定色 +
  // 鼠标旁实时预览浮层——2026-10-13 实机验收裁定） ----------

  const picking = ref(false);
  /** 实时预览浮层数据：最近一次采样结果（null = 无有效采样/图外隐藏） */
  const pickPrev = ref<{ hex: string; brightness: number | null } | null>(null);
  /** 浮层锚点（css 视口坐标，鼠标旁；边界翻转由下面 pickCapCss 计算） */
  const pickPt = ref<{ x: number; y: number } | null>(null);

  /** 胶囊几何基准（CSS px）：与后端 bake_pick_cap 的 18/9/8 同步——高 30、
   *  芯片 18×18（左 9、垂直居中）、胶囊圆角 8、文字左边距 33。
   *  **宽度不再是常量**：由父组件渲染后量 DOM 文字盒宽度回传（空间贴合内容），
   *  否则固定宽会在文字右侧留一大块空白。 */
  const PICK_H = 30;
  const PICK_W_FALLBACK = 176;
  /** DOM 实测胶囊盒尺寸（CSS px；父组件每次渲染后回填） */
  const pickCapSize = ref<{ w: number; h: number } | null>(null);

  /** 原生胶囊是否接管绘制（HDR 预览态）：是则 DOM 只留文字，底色/芯片全归后端 */
  /** 原生胶囊总开关（2026-12-06）：开启后胶囊底/描边/HDR 色块全部由后端绘制，
   *  前端只留文字。合成层级/材质仍在收敛，排障期可一键回到 DOM 胶囊。 */
  const PICK_NATIVE_ENABLED = true;
  const pickNative = computed(() => PICK_NATIVE_ENABLED && ctx.isHdrPreview());

  /** 胶囊 CSS 盒：鼠标右下方 16 逻辑 px；越界翻转/钳制按**鼠标所在屏**逻辑
   *  工作区（不再用并集视口 innerWidth/Height）；逻辑尺寸经该屏帧 place 得 CSS，
   *  同时携带 scale 供 DOM transform 使用（D39/D40 同族逐屏收口）。 */
  const pickCapCss = computed(() => {
    const pt = pickPt.value;
    if (!pt) return null;
    // 逻辑宽高（DOM 布局值；transform 前）；缺省回退逻辑常量
    const w = pickCapSize.value?.w ?? PICK_W_FALLBACK;
    const h = pickCapSize.value?.h ?? PICK_H;
    const ui = ctx.screenUiAt(pt.x, pt.y);
    if (ui) {
      const lw = ui.logicalWork;
      const lp = ui.toLogical({ x: pt.x, y: pt.y, w: 0, h: 0 });
      const flipX = lp.x + 16 + w > lw.x + lw.w;
      const flipY = lp.y + 16 + h > lw.y + lw.h;
      const leftL = flipX ? lp.x - 16 - w : lp.x + 16;
      const topL = flipY ? lp.y - 16 - h : lp.y + 16;
      const box = ui.place({ x: leftL, y: topL, w, h });
      return {
        left: box.x,
        top: box.y,
        width: box.w,
        height: box.h,
        scale: ui.cssScale.x,
      };
    }
    // 兜底（屏数据未就绪）：旧行为 k=1
    const flipX = pt.x + 16 + w > window.innerWidth;
    const flipY = pt.y + 16 + h > window.innerHeight;
    const left = flipX ? pt.x - 16 - w : pt.x + 16;
    const top = flipY ? pt.y - 16 - h : pt.y + 16;
    return { left, top, width: w, height: h, scale: 1 };
  });

  /** 最近一次采样结果（尺寸变化后要按新尺寸重发胶囊几何，缓存一份） */
  let lastPickSample: SampleResult | null = null;

  /** 把当前胶囊盒 + 芯片颜色下发给后端（原生绘制）；非 HDR 预览态则隐藏 */
  function pushPickCap(s: SampleResult | null) {
    lastPickSample = s;
    const r = pickCapCss.value;
    if (!r || !s || !pickNative.value) {
      ctx.pickCap(null, null);
      return;
    }
    const p0 = ctx.toScreenPhys(r.left, r.top);
    const p1 = ctx.toScreenPhys(r.left + r.width, r.top + r.height);
    ctx.pickCap(
      { x: p0.x, y: p0.y, w: p1.x - p0.x, h: p1.y - p0.y },
      [s.raw[0], s.raw[1], s.raw[2]]
    );
  }

  /** 父组件量到 DOM 胶囊盒后回填：尺寸变了就按最新采样重发一次（位置可能翻转） */
  function setPickCapSize(w: number, h: number) {
    if (!(w > 0) || !(h > 0)) return;
    const cur = pickCapSize.value;
    if (cur && Math.abs(cur.w - w) < 0.5 && Math.abs(cur.h - h) < 0.5) return;
    pickCapSize.value = { w, h };
    if (picking.value && lastPickSample) pushPickCap(lastPickSample);
  }
  /** 移动采样槽（P2：latest-wins + 单飞，零频率常量）：后端 spawn_blocking
   * 单像素读取，在途堆积无意义——同一时刻最多一个采样在飞；在途期间指针
   * 继续移动只覆盖"待采的那一点"（旧点直接作废，不会排队），返回后立刻补采
   * 最新一点。频率只由指针事件速率 + 后端读取耗时决定，无毫秒节流。 */
  const pickTask = createLatestTask<{ x: number; y: number }, SampleResult | null>(
    (pt) => ctx.sampleColor(pt.x, pt.y),
    (s) => {
      if (!picking.value) return; // 结果返回前已定色/取消：丢弃，不写预览
      pickPrev.value = s ? pickInfo(s) : null;
      pushPickCap(s);
    }
  );

  function startPick() {
    picking.value = true;
    lastPickSample = null;
    pickPrev.value = null;
    pickPt.value = null;
    ctx.pickCap(null, null);
    flog("[anno-style] 取色模式开启");
  }

  function cancelPick() {
    picking.value = false;
    lastPickSample = null;
    pickPrev.value = null;
    pickPt.value = null;
    pickTask.cancel(); // 丢弃未发起的采样（退出取色态不再补采）
    ctx.pickCap(null, null); // 原生胶囊一并隐藏（不留残影）
    flog("[anno-style] 取色模式退出");
  }

  /** 指针 → 成品图物理像素坐标：按成品图实际渲染盒（ctx.pickRect 含 transform）
   * 等比换算——任意缩放/平移下与成品图严格对齐；指针出图（盒外）返回 null */
  function toPickPhys(e: PointerEvent): { x: number; y: number } | null {
    const rect = ctx.pickRect();
    const { w, h } = ctx.physSize();
    if (!rect || rect.width <= 0 || rect.height <= 0 || w <= 0 || h <= 0) return null;
    const fx = (e.clientX - rect.left) / rect.width;
    const fy = (e.clientY - rect.top) / rect.height;
    if (fx < 0 || fy < 0 || fx >= 1 || fy >= 1) return null;
    return {
      x: Math.min(w - 1, Math.max(0, Math.floor(fx * w))),
      y: Math.min(h - 1, Math.max(0, Math.floor(fy * h))),
    };
  }

  /** 采样结果拆成可精确还原的两个量：
   * - 颜色 = raw / maxChannel（只保留色度，线性 0~1）；
   * - HDR 亮度 = maxChannel / 屏幕SDR白（相对 SDR 白的峰值倍数）。
   * 后端渲染 = 颜色线性 × 亮度 × (SDR白/80)，逐通道还原 raw。
   * 注意：Rec.709 Y 只是派生亮度信息，不能替代 max 作为还原标量；
   * 用 Y 会让高饱和颜色的通道被截断，画出来就和采样不一致。
   * SDR 预览没有 HDR 维度，颜色用 mapped、brightness=1。 */
  function pickInfo(s: SampleResult): { hex: string; brightness: number } {
    if (!ctx.isHdrPreview()) {
      const [r, g, b] = s.mapped;
      return { hex: rgbToHex(clamp01(r) * 255, clamp01(g) * 255, clamp01(b) * 255), brightness: 1 };
    }
    const [r, g, b] = s.raw;
    const m = Math.max(r, g, b);
    if (!(m > 1e-6)) return { hex: "#000000", brightness: 0.1 };
    const whiteN =
      Number.isFinite(s.sdr_white_nits) && s.sdr_white_nits > 0 ? s.sdr_white_nits : 80;
    const hex = rgbToHex(
      clamp01(linearToSrgb(r / m)) * 255,
      clamp01(linearToSrgb(g / m)) * 255,
      clamp01(linearToSrgb(b / m)) * 255
    );
    return {
      hex,
      brightness: Math.min(4, Math.max(0.1, m / (whiteN / 80))),
    };
  }

  /** 单点定色写入：颜色按 kind 分派，亮度始终随采样一起写入（两者已分离）。 */
  function applyPick(hex: string, brightness: number) {
    const k = ctx.kind();
    const patch: Partial<AnnoStyle> = { brightness };
    if (k === "highlight") {
      const op = selectedEl()?.opacity ?? ctx.styleSet.value.highlight.highlightOpacity;
      patch.highlightColor = highlightFill(hex, op);
    } else if (k === "text") {
      patch.textColor = hex;
    } else {
      patch.color = hex;
    }
    ctx.applyPatch(patch, "commit");
    // 取证：写入后样式表里的真实值
    const after = ctx.styleSet.value[k]?.brightness;
    flog(
      `[anno-style] 取色写入 kind=${k} brightness=${String(brightness)} 样式表现值=${String(after)}`
    );
  }

  /** 取色层移动（父组件 DOM 绑定）：实时预览采样——采样请求交给 latest 槽
   *  （同一时刻最多一个采样在飞，期间只记最新一点，绝不排队）；浮层锚点即时
   *  跟手，颜色值采样完成后刷新（读取耗时内微滞后可接受） */
  function onPickMove(e: PointerEvent) {
    if (!picking.value) return;
    e.stopPropagation();
    const p = toPickPhys(e);
    if (!p) {
      // 指针出成品图：隐藏浮层（不退出取色模式）
      pickPt.value = null;
      pickPrev.value = null;
      ctx.pickCap(null, null);
      return;
    }
    pickPt.value = { x: e.clientX, y: e.clientY };
    pickTask.run(p);
  }

  /** 取色层点击（父组件 DOM 绑定）：单点定色——成品图内单击 = 采样 → 写色 →
   * 退出取色模式；图外单击忽略（保持取色模式——全窗口接管下杜绝误触发平移/
   * 绘制等其他交互，「单点才对」2026-10-13 实机验收裁定） */
  async function onPickDown(e: PointerEvent) {
    if (!picking.value) return;
    e.preventDefault();
    e.stopPropagation();
    const p = toPickPhys(e);
    if (!p) return; // 图外：忽略，不退出
    picking.value = false; // 单点定色：点击即退出取色模式
    pickPt.value = null;
    ctx.pickCap(null, null); // 定色即收胶囊（颜色已写入样式）
    pickTask.cancel(); // 退出取色态：丢弃未发起的预览采样（本点定色单独直采）
    const s = await ctx.sampleColor(p.x, p.y);
    if (!s) {
      pickPrev.value = null;
      flog(`[anno-style] ⚠ 取色失败 pos=(${p.x},${p.y})`);
      return;
    }
    const info = pickInfo(s);
    pickPrev.value = null;
    applyPick(info.hex, info.brightness);
    flog(
      `[anno-style] 取色 pos=(${p.x},${p.y}) ${ctx.isHdrPreview() ? "HDR" : "SDR"} 态 hex=${info.hex} brightness=${info.brightness.toFixed(3)}（色度/亮度分离）`
    );
  }

  return {
    currentColor,
    presetActive,
    pickPreset,
    customOpen,
    openCustom,
    hue,
    sat,
    val,
    svColor,
    svDown,
    svMove,
    svUp,
    hueDown,
    hueMove,
    hueUp,
    hexText,
    onHexText,
    applyHexText,
    picking,
    startPick,
    cancelPick,
    onPickDown,
    onPickMove,
    pickPrev,
    pickPt,
    pickCapCss,
    pickNative,
    setPickCapSize,
  };
}
