<script setup lang="ts">
/**
 * 样式面板（批A 归位：自 OverlayWindow.vue 旧簇整迁——2026-10-13 定稿落地计划 1.0）
 *
 * 职责边界（归位地图）：
 * - 纯 UI 组件：props 输入（当前分派目标/样式集/元素/定位）→ patch 事件输出。
 * - 写逻辑（annoStyle 分键写入 + 选中元素分派 + 快照历史）由父组件 setStyle 唯一持有
 *   （批B 迁 useAnnoCore）——组件不直接改父状态，只发事件，防双份写逻辑分叉。
 * - 样式面板显示语义：有选中元素 → 修改作用于该元素（快照式入史）；无选中 →
 *   修改当前绘制默认样式（下次绘制生效）。字段按工具分派（见 AnnoStyle 注释）。
 */
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { vSegPill } from "../../motion";
import type { ScreenUi } from "../env/screenUi";
import {
  BRIGHTNESS_STEPS,
  COLOR_PALETTE,
  ERASER_STEPS,
  HIGHLIGHT_OPACITY_STEPS,
  HIGHLIGHT_PALETTE,
  HL_SHAPES,
  MOSAIC_STEPS,
  OPACITY_STEPS,
  SHAPE_KINDS,
  STROKE_STEPS,
  TEXT_SIZE_STEPS,
  TOOL_LABELS,
  highlightFill,
  type AnnoEl,
  type AnnoKind,
  type AnnoStyle,
  type AnnoStyleSet,
  type HlShape,
} from "./model";
import { type AnnoColorCtl } from "./useAnnoStyle";

const props = defineProps<{
  /** 面板分派目标 kind（父组件 styleKind：选中元素优先，否则当前工具） */
  kind: AnnoKind;
  /** 全工具默认样式集（reactive 代理，父组件 annoStyle） */
  styleSet: AnnoStyleSet;
  /** 标注元素列表（选中元素查找） */
  els: AnnoEl[];
  /** 当前选中元素 id */
  selectedId: number | null;
  /** 工具栏定位（面板钉工具栏上方；left/top/transform 与工具栏同源） */
  toolbarStyle: { left: string; top: string; transform: string };
  /** 落点屏逐屏帧（与工具栏同一个 ScreenUi；不再按 css 点二次反查屏） */
  frame: ScreenUi | null;
  /** 颜色控制（父组件 useAnnoStyle 值解包：色盘/Hex-RGB/预设/取色器四路联动） */
  color: AnnoColorCtl;
  /** 2.4 亮度行**可见**（父组件由 plan 的屏支持派生（存在 HDR 屏））：
   *  SDR 屏内容无 HDR 亮度余量→隐藏（定稿 14.1 亮度列）；HDR 屏内容无论当前
   *  显示模式均可见（2026-10-29 用户裁定，与 14.1「控件消失会让用户困惑」同口径） */
  brightnessVisible: boolean;
  /** 2.4 亮度行**可调**（父组件 hdrPreviewActive = HDR 层路径 × 当前 HDR 预览）：
   *  false → 整行置灰不可调（2026-10-29 用户裁定：SDR 显示模式下仍显示亮度调整、
   *  仅变灰）——亮度值仍写入样式（导出 HDR 时生效），只是当前显示模式看不到效果 */
  brightnessEnabled: boolean;
}>();

const emit = defineEmits<{
  /** 样式变更统一入口：父组件 setStyle(patch, mode) 承接（含历史栈纪律） */
  patch: [patch: Partial<AnnoStyle>, mode: "commit" | "live"];
}>();

/** 面板分派目标（与父组件 styleKind 同源，props 透传） */
const styleKind = computed<AnnoKind>(() => props.kind);

/** 面板当前作用的选中元素（无选中 = 改默认样式） */
function styleTargetEl(): AnnoEl | null {
  if (props.selectedId == null) return null;
  return props.els.find((e) => e.id === props.selectedId) ?? null;
}

/** 色板：高亮专用荧光色板，其余共用主色板 */
const stylePalette = computed(() =>
  styleKind.value === "highlight" ? HIGHLIGHT_PALETTE : COLOR_PALETTE
);

/** 当前色值（高亮为合成 rgba；其余为基色） */
const styleColor = computed(() => {
  const el = styleTargetEl();
  if (el) return el.color;
  const st = props.styleSet[styleKind.value];
  if (styleKind.value === "text") return st.textColor;
  if (styleKind.value === "highlight") return st.highlightColor;
  return st.color;
});

/** 形状组（线型/透明度档位显示条件，2026-09-02 批 3 档位化） */
const styleIsShape = computed(() => SHAPE_KINDS.includes(styleKind.value));

/** 档位当前值读取（选中元素优先，否则默认样式） */
function styleCurVal(
  field:
    | "strokeWidth"
    | "textSize"
    | "opacity"
    | "highlightOpacity"
    | "mosaicBlock"
    | "dashed"
    | "arrowDouble"
    | "eraserSize"
    | "hlShape"
    | "brightness"
): number | boolean | string {
  const el = styleTargetEl();
  const st = props.styleSet[styleKind.value];
  switch (field) {
    case "strokeWidth":
      return el?.strokeWidth ?? st.strokeWidth;
    case "textSize":
      return el?.fontSize ?? st.textSize;
    case "opacity":
      return el?.opacity ?? st.opacity;
    case "highlightOpacity":
      return el?.opacity ?? st.highlightOpacity;
    case "mosaicBlock":
      return el?.strokeWidth ?? st.mosaicBlock;
    case "dashed":
      return el?.dashed ?? st.dashed;
    case "arrowDouble":
      return el?.double ?? st.arrowDouble;
    case "eraserSize":
      return st.eraserSize; // 仅默认样式（非元素字段，无选中分派）
    case "hlShape":
      return el?.hlShape ?? st.hlShape;
    case "brightness":
      return el?.brightness ?? st.brightness ?? 1;
  }
}

/** 高亮子形状选择（统合入样式面板 2026-09-03 用户裁定）：仅写样式（选中
 * 元素时作用于元素，无选中时改默认样式），不切工具——形状是样式属性。 */
function setHlShape(s: HlShape) {
  emit("patch", { hlShape: s }, "commit");
}

/** 档位按钮操作（单击 commit 入史；档位化替代旧滑块——2026-09-02 批 3，
 * 对标 QQ 截图档位范式：直观可点、免拖动精度负担） */
function setStrokeStep(v: number) {
  emit("patch", { strokeWidth: v }, "commit");
}
/** 粗细数值自定义（r14 用户要求）：封闭图形粗细有极限——strokeWidth ≥
 * 短边时渲染改为纯填充（见 render.ts rectangle/ellipse 分支），输入范围 1~100 */
function setStrokeNum(e: Event) {
  const v = Number((e.target as HTMLInputElement).value);
  if (!Number.isFinite(v)) return;
  emit("patch", { strokeWidth: Math.min(100, Math.max(1, v)) }, "commit");
}
function setTextSizeStep(v: number) {
  emit("patch", { textSize: v }, "commit");
}
function setOpacityStep(v: number) {
  emit("patch", { opacity: v }, "commit");
}

/** 数值自定义输入（r13 用户要求「不透明度和字体大小可以加一个数值自定义」）：
 * 档位按钮满足不了任意值需求；输入框恒显示当前实际值——拖动调整框松手后
 * annoEls 更新，styleCurVal 返回实际值（可能不在档位表内）→ 档位按钮
 * 无高亮、输入框显示实际数值 = 自动切换自定义态。这正是用户裁定的机制：
 * 「当用户拖动调整框的时候，字体调整自动切换到自定义，并对应到调整框
 * 对应的数值」——数据驱动，无需额外状态。 */
function setTextSizeNum(e: Event) {
  const v = Number((e.target as HTMLInputElement).value);
  if (!Number.isFinite(v)) return;
  emit("patch", { textSize: Math.min(200, Math.max(8, v)) }, "commit");
}
function setOpacityNum(e: Event) {
  const v = Number((e.target as HTMLInputElement).value);
  if (!Number.isFinite(v)) return;
  emit("patch", { opacity: Math.min(1, Math.max(0.05, v / 100)) }, "commit");
}
/** 2.4 亮度档位（SDR 白倍数·单击 commit 入史·选中元素与默认样式同派） */
function rememberBrightness(v: number) {
  try {
    // 按工具记忆：箭头/文字/形状各记各的；同时写全局键作旧版兜底
    localStorage.setItem(`anno.brightness.${styleKind.value}`, String(v));
    localStorage.setItem("anno.brightness", String(v));
  } catch {
    /* 存储不可用：不影响本次会话 */
  }
}
function setBrightnessStep(v: number) {
  emit("patch", { brightness: v }, "commit");
  rememberBrightness(v);
}
/** 2.4 亮度数值自定义（0.1~4.0 连续·任意值不入档位表则档位无高亮） */
function setBrightnessNum(e: Event) {
  const v = Number((e.target as HTMLInputElement).value);
  if (!Number.isFinite(v)) return;
  const b = Math.min(4, Math.max(0.1, Math.round(v * 100) / 100));
  emit("patch", { brightness: b }, "commit");
  rememberBrightness(b);
}
function setHighlightOpacityNum(e: Event) {
  const v = Number((e.target as HTMLInputElement).value);
  if (!Number.isFinite(v)) return;
  setHighlightOpacityStep(Math.min(1, Math.max(0.05, v / 100)));
}
function setDashed(v: boolean) {
  emit("patch", { dashed: v }, "commit");
}
function setArrowDouble(v: boolean) {
  emit("patch", { arrowDouble: v }, "commit");
}
function setMosaicStep(v: number) {
  emit("patch", { mosaicBlock: v }, "commit");
}
function setEraserStep(v: number) {
  emit("patch", { eraserSize: v }, "commit");
}

/** 高亮不透明度档位：同步重算填充色（基色从当前色反推 + 新透明度合成） */
function setHighlightOpacityStep(v: number) {
  const cur = styleColor.value;
  const m = /^rgba\(([\d, ]+),/.exec(cur);
  const base = m ? rgbStrToHex(m[1]) : HIGHLIGHT_PALETTE[0];
  emit("patch", { highlightOpacity: v, highlightColor: highlightFill(base, v) }, "commit");
}

/** "r, g, b" 串 → #RRGGBB（高亮不透明度重算基色用） */
function rgbStrToHex(rgb: string): string {
  const parts = rgb.split(",").map((n) => Number(n.trim()));
  if (parts.length < 3 || parts.some((n) => Number.isNaN(n))) return HIGHLIGHT_PALETTE[0];
  const to = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n)))
      .toString(16)
      .padStart(2, "0");
  return `#${to(parts[0])}${to(parts[1])}${to(parts[2])}`;
}

// ---------- 色盘拖动换算（展开面板本地交互；历史会话纪律在父组件 useAnnoStyle） ----------
// 不用系统选色器：原生 input[type=color] 会弹系统对话框夺焦点 → overlay
// blur → 失焦退出会话（2026-09-02 批 3 决策）。定稿 13.3 色盘为纯 DOM/CSS
// 自绘（SV 面板双层渐变 + 彩虹色相条），零 canvas 零依赖。

/** SV 面板 pointer 事件 → (u, v)（0-1；v 自底向上 = 明度） */
function svFromEvent(e: PointerEvent): [number, number] {
  const el = e.currentTarget as HTMLElement;
  const rect = el.getBoundingClientRect();
  const u = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
  const v = Math.min(1, Math.max(0, 1 - (e.clientY - rect.top) / rect.height));
  return [u, v];
}
function svDown(e: PointerEvent) {
  (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
  props.color.svDown();
  const [u, v] = svFromEvent(e);
  props.color.svMove(u, v);
}
function svMove(e: PointerEvent) {
  if (e.buttons === 0) return; // 未按压拖动忽略（防悬停误调）
  const [u, v] = svFromEvent(e);
  props.color.svMove(u, v);
}
function svUp() {
  props.color.svUp();
}
/** 色相条 pointer 事件 → 色相 0-360 */
function hueFromEvent(e: PointerEvent): number {
  const el = e.currentTarget as HTMLElement;
  const rect = el.getBoundingClientRect();
  return Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width)) * 360;
}
function hueDown(e: PointerEvent) {
  (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
  props.color.hueDown();
  props.color.hueMove(hueFromEvent(e));
}
function hueMove(e: PointerEvent) {
  if (e.buttons === 0) return;
  props.color.hueMove(hueFromEvent(e));
}
function hueUp() {
  props.color.hueUp();
}

/** 面板标题（2026-09-03 r11 用户要求「得让用户知道现在的样式调整是在
 * 调整啥，还不能太丑」）：选中元素时显式标明类型（如「正在调整：文字」），
 * 默认样式态标「默认样式（下次绘制）」。复用工具栏 TOOL_LABELS 中文名，
 * 风格与现有米白标题栏一致，仅文案增信息量。 */
const stylePanelTitle = computed(() => {
  const el = styleTargetEl();
  return el ? `正在调整：${TOOL_LABELS[el.kind]}` : "默认样式（下次绘制）";
});

/** 面板行数估算（定位钳制用——不同工具分派行数不同，固定偏移会留大间隙）：
 * 色板 1 行 + 属性档位行数（pen/eraser/mosaic=1，highlight=2（形状+
 * 不透明度），text/形状=3，arrow=4）+ 色盘展开面板 7 行（SV 面板/色相条/
 * Hex 输入行） */
function stylePanelRows(): number {
  const k = styleKind.value;
  let rows = 2; // 色板 + 至少一个属性行
  if (k === "arrow") rows = 5; // 色板+粗细+线型+箭头+透明度
  else if (k === "text") rows = 3; // 色板+字号+透明度（背景行已删 r12）
  else if (k === "highlight") rows = 3; // 色板+形状+不透明度
  else if (styleIsShape.value) rows = 4; // 色板+粗细+线型+透明度
  // 2.4 亮度行（eraser 无持久元素不显示）
  if (props.brightnessVisible && k !== "eraser") rows += 1;
  // 色盘改为浮层（不参与卡片高度）——卡片高度恒定，展开时不再“长高/平移”
  return rows;
}

/** 样式面板定位（2026-09-03 r13 遮挡根治——用户反馈「样式的ui框会对图片
 * 产生遮挡」）：面板放工具栏**远离成品图的一侧**——工具栏恒钉屏底，
 * 面板落点：**恒向上展开**（2026-10-12 布局裁定：下拉菜单统一向上，兼顾任意
 * 尺寸/长度图片显示与 UI 协调——工具栏恒钉屏底，向上空间最大且不压图）；
 * 顶部钳制（面板超高时顶到屏顶不翻下）。批④逐屏补偿与工具栏同源（两者
 * 相邻必同屏）；transform scale(k) 后渲染高 = css 高 × k，top 抬升量必须乘
 * 同系数——旧代码用未缩放的 css 高计算，高缩放屏（200%）面板底边压住
 * 工具栏遮挡按钮（用户反馈：注意 windows 缩放带来的遮挡问题）。 */
const pickPanelEl = ref<HTMLElement | null>(null);
/** 色盘内容自然高度（scrollHeight，不受包裹层 max-height 裁剪影响）。
 *  包裹层只做 max-height 动画：子元素排版始终按自然尺寸，不会被压扁。 */
const pickH = ref(0);
let pickRO: ResizeObserver | null = null;
onMounted(() => {
  const el = pickPanelEl.value;
  if (!el) return;
  const sync = () => {
    pickH.value = el.scrollHeight;
  };
  sync();
  pickRO = new ResizeObserver(sync);
  pickRO.observe(el);
});
onBeforeUnmount(() => {
  pickRO?.disconnect();
  pickRO = null;
});

const rootEl = ref<HTMLElement | null>(null);
/** 卡片真实渲染高度：定位用它（而不是"按行数预测"），
 *  否则色盘展开时 top 会先按 +7 行跳上去、内容却还在长 → 卡片先飞。 */
const cardH = ref(0);
let cardRO: ResizeObserver | null = null;
onMounted(() => {
  const el = rootEl.value;
  if (!el) return;
  const sync = () => {
    cardH.value = el.offsetHeight;
  };
  sync();
  cardRO = new ResizeObserver(sync);
  cardRO.observe(el);
});
onBeforeUnmount(() => {
  cardRO?.disconnect();
  cardRO = null;
});

const stylePanelStyle = computed(() => {
  const ts = props.toolbarStyle;
  const left = parseFloat(ts.left);
  const topT = parseFloat(ts.top);
  const predicted = 46 + stylePanelRows() * 28;
  // cardH 是布局逻辑高度（transform 前的 offsetHeight）；面板内部排版全部
  // 按逻辑 px，缩放只由 transform:scale(帧 cssScale) 承担。
  const cardHLogical = cardH.value > 0 ? cardH.value : predicted;
  const ui = props.frame;
  if (ui) {
    // 与工具栏同一个落点屏帧：把工具栏 CSS 锚点转回逻辑坐标，在其上方排布
    const tl = ui.toLogical({ x: left, y: topT, w: 0, h: 0 });
    const work = ui.logicalWork;
    const topL = Math.max(work.y + 8, tl.y - 8 - cardHLogical);
    const leftL = tl.x + 224;
    const p = ui.place({ x: leftL, y: topL, w: 0, h: 0 });
    return {
      left: `${p.x}px`,
      top: `${p.y}px`,
      transform: `translateX(-50%) scale(${ui.cssScale.x})`,
      transformOrigin: "top center",
    };
  }
  // 屏数据未就绪兜底（不重查屏，沿用工具栏 transform）
  const top = Math.max(8, topT - 8 - cardHLogical);
  return {
    left: `${left + 224}px`,
    top: `${top}px`,
    transform: ts.transform,
    transformOrigin: "top center",
  };
});
</script>

<template>
  <!-- 样式面板浮层（2026-09-02 批 3 米白体系 + 档位化）：米白玻璃卡片
       （对标选区 UI 材质）+ 色板/自定义色 + 按工具分派的档位组（粗细/
       线型/箭头/字号/文字背景/透明度/高亮不透明度/马赛克块）；定位
       工具栏正上方（stylePanelStyle 按行数动态上移，顶部钳制） -->
  <div
    ref="rootEl"
    class="style-panel nahida-surface"
    :style="stylePanelStyle"
    @pointerdown.stop
    @dblclick.stop
  >
    <div class="sp-title">
      {{ stylePanelTitle }}
    </div>
    <!-- 色板（高亮=荧光板；末尾彩色环=色盘展开面板入口，定稿 13.1/13.3）：
         预设按值匹配（color.presetActive）——选中态由单一 currentColor 驱动 -->
    <div class="sp-row sp-swatch-row" v-seg-pill>
      <button
        v-for="c in stylePalette"
        :key="c"
        class="sp-swatch"
        :class="{ active: color.presetActive(c) }"
        :style="{ background: c }"
        :title="c"
        @click="color.pickPreset(c)"
      ></button>
      <button
        class="sp-swatch sp-color-ring"
        :class="{ active: color.customOpen }"
        title="展开色盘"
        @click="color.openCustom"
      ></button>
    </div>
    <!-- 色盘展开面板（定稿 13.3：色盘微调 + Hex/RGB 自定义输入 + 取色器）：
         纯 CSS 自绘（白→色相叠透明→黑双层渐变 SV 面板 + 彩虹色相条），
         零 canvas 零依赖；拖动会话历史纪律在父组件 useAnnoStyle -->
    <div
      class="sp-pick-wrap"
      :class="{ 'is-open': color.customOpen }"
      :style="{ '--pick-h': `${pickH}px` }"
    >
    <div class="sp-pick-clip">
    <div ref="pickPanelEl" class="sp-pick-panel">
      <div
        class="pick-sv"
        :style="{
          background:
            'linear-gradient(to top, #000, transparent), linear-gradient(to right, #fff, ' +
            color.svColor +
            ')',
        }"
        title="饱和度 / 明度"
        @pointerdown="svDown"
        @pointermove="svMove"
        @pointerup="svUp"
        @pointercancel="svUp"
      >
        <div
          class="pick-sv-thumb"
          :style="{ left: `${color.sat * 100}%`, top: `${(1 - color.val) * 100}%` }"
        ></div>
      </div>
      <div
        class="pick-hue"
        title="色相"
        @pointerdown="hueDown"
        @pointermove="hueMove"
        @pointerup="hueUp"
        @pointercancel="hueUp"
      >
        <div class="pick-hue-thumb" :style="{ left: `${(color.hue / 360) * 100}%` }"></div>
      </div>
      <div class="pick-hex-row">
        <input
          class="pick-hex-input"
          type="text"
          spellcheck="false"
          :value="color.hexText"
          title="颜色值（#RRGGBB / #RGB / rgb(r,g,b)）"
          @input="color.onHexText(($event.target as HTMLInputElement).value)"
          @blur="color.applyHexText"
          @keydown.enter.prevent="color.applyHexText"
        />
        <button
          class="pick-btn"
          :class="{ active: color.picking }"
          title="取色器：点击进入取色模式（面板收起，鼠标旁实时色彩提示）\n图内单击定色后退出并弹回面板；Esc 取消取色并退出会话"
          @click="color.startPick"
        >
          <svg viewBox="0 0 24 24" width="13" height="13" aria-hidden="true">
            <path
              d="M19.3 4.7a2.1 2.1 0 0 0-3 0l-1.2 1.2-1.4-1.4a1 1 0 0 0-1.4 0l-.7.7a1 1 0 0 0 0 1.4l1.4 1.4-7.3 7.3a2 2 0 0 0-.6 1.4v2.1a1 1 0 0 0 1 1h2.1a2 2 0 0 0 1.4-.6l7.3-7.3 1.4 1.4a1 1 0 0 0 1.4 0l.7-.7a1 1 0 0 0 0-1.4L19.3 4.7z"
              fill="currentColor"
            />
          </svg>
        </button>
      </div>
    </div>
    </div>
    </div>
    <!-- 粗细档位（形状/画笔：圆点直径直观呈现，对标 QQ 截图范式；
         橡皮擦走独立大小档位）+ 数值自定义输入（r14） -->
    <div
      v-if="styleKind !== 'text' && styleKind !== 'highlight' && styleKind !== 'mosaic' && styleKind !== 'eraser'"
      class="sp-row"
      v-seg-pill
    >
      <span class="sp-label">粗细</span>
      <button
        v-for="v in STROKE_STEPS"
        :key="v"
        class="sp-dot-btn"
        :class="{ active: styleCurVal('strokeWidth') === v }"
        :title="`${v}px`"
        @click="setStrokeStep(v)"
      >
        <i :style="{ width: v + 2 + 'px', height: v + 2 + 'px' }"></i>
      </button>
      <input
        class="sp-num"
        type="number"
        min="1"
        max="100"
        step="1"
        :value="Math.round(Number(styleCurVal('strokeWidth')))"
        title="自定义粗细（px；超出封闭图形尺寸时完全填充）"
        @change="setStrokeNum"
      />
    </div>
    <!-- 橡皮擦大小档位（2026-09-03：Ctrl+滚轮亦可调，面板档位同步） -->
    <div v-if="styleKind === 'eraser'" class="sp-row">
      <span class="sp-label">大小</span>
      <div class="seg" v-seg-pill>
        <button
          v-for="v in ERASER_STEPS"
          :key="v"
          :class="{ active: styleCurVal('eraserSize') === v }"
          @click="setEraserStep(v)"
        >
          {{ v }}
        </button>
      </div>
    </div>
    <!-- 线型（形状组：实线/虚线） -->
    <div v-if="styleIsShape" class="sp-row">
      <span class="sp-label">线型</span>
      <div class="seg" v-seg-pill>
        <button :class="{ active: !styleCurVal('dashed') }" @click="setDashed(false)">实线</button>
        <button :class="{ active: !!styleCurVal('dashed') }" @click="setDashed(true)">虚线</button>
      </div>
    </div>
    <!-- 箭头单双头 -->
    <div v-if="styleKind === 'arrow'" class="sp-row">
      <span class="sp-label">箭头</span>
      <div class="seg" v-seg-pill>
        <button :class="{ active: !styleCurVal('arrowDouble') }" @click="setArrowDouble(false)">单头</button>
        <button :class="{ active: !!styleCurVal('arrowDouble') }" @click="setArrowDouble(true)">双头</button>
      </div>
    </div>
    <!-- 字号档位（文字）+ 数值自定义输入（r13：档位满足不了任意值；
         输入框恒显当前实际值，拖动调整框松手后自动切自定义态） -->
    <div v-if="styleKind === 'text'" class="sp-row">
      <span class="sp-label">字号</span>
      <div class="seg" v-seg-pill>
        <button
          v-for="v in TEXT_SIZE_STEPS"
          :key="v"
          :class="{ active: styleCurVal('textSize') === v }"
          @click="setTextSizeStep(v)"
        >{{ v }}</button>
      </div>
      <input
        class="sp-num"
        type="number"
        min="8"
        max="200"
        step="1"
        :value="Math.round(Number(styleCurVal('textSize')))"
        title="自定义字号（px）"
        @change="setTextSizeNum"
      />
    </div>
    <!-- 透明度档位（形状/文字整体透明度）+ 数值自定义输入 -->
    <div v-if="styleIsShape || styleKind === 'text'" class="sp-row">
      <span class="sp-label">透明度</span>
      <div class="seg" v-seg-pill>
        <button
          v-for="v in OPACITY_STEPS"
          :key="v"
          :class="{ active: styleCurVal('opacity') === v }"
          @click="setOpacityStep(v)"
        >{{ Math.round(v * 100) }}%</button>
      </div>
      <input
        class="sp-num"
        type="number"
        min="5"
        max="100"
        step="1"
        :value="Math.round(Number(styleCurVal('opacity')) * 100)"
        title="自定义不透明度（%）"
        @change="setOpacityNum"
      />
    </div>
    <!-- 2.4 亮度档位（相对 SDR 白倍数）+ 数值自定义输入：
         可见 = 内容来自 HDR 屏（SDR 屏内容无 HDR 余量→隐藏·定稿 14.1 亮度列）；
         可调 = 当前 HDR 预览（2026-10-29 用户裁定：SDR 显示模式下**置灰可见**而非
         隐藏，与预览切换控件同口径）。锁定提示挂行容器（disabled 元素不弹 tooltip）。
         eraser 无持久元素不显示 -->
    <div
      v-if="brightnessVisible && styleKind !== 'eraser'"
      class="sp-row"
      :class="{ locked: !brightnessEnabled }"
      :title="
        brightnessEnabled
          ? ''
          : '当前为 SDR 显示模式，亮度调整不可调（亮度 >1 倍的 HDR 余量只在 HDR 预览中体现；设置值仍会应用于 HDR 导出）'
      "
    >
      <span class="sp-label">HDR 亮度</span>
      <div class="seg" v-seg-pill>
        <button
          v-for="v in BRIGHTNESS_STEPS"
          :key="v"
          :class="{ active: styleCurVal('brightness') === v }"
          :disabled="!brightnessEnabled"
          @click="setBrightnessStep(v)"
        >{{ v }}×</button>
      </div>
      <input
        class="sp-num"
        type="number"
        min="0.1"
        max="4"
        step="0.01"
        :value="Math.round(Number(styleCurVal('brightness')) * 100) / 100"
        :disabled="!brightnessEnabled"
        title="HDR 标注亮度（相对 SDR 白的倍数 0.10~4.00，精度 0.01；不是显示器白点）"
        @change="setBrightnessNum"
      />
    </div>
    <!-- 高亮形状（矩形/圆形/自由涂抹，统合入样式面板 2026-09-03 用户裁定：
         形状是样式属性，不放工具栏小三角下拉） -->
    <div v-if="styleKind === 'highlight'" class="sp-row">
      <span class="sp-label">形状</span>
      <div class="seg" v-seg-pill>
        <button
          v-for="s in HL_SHAPES"
          :key="s.key"
          :class="{ active: styleCurVal('hlShape') === s.key }"
          @click="setHlShape(s.key)"
        >{{ s.label }}</button>
      </div>
    </div>
    <!-- 高亮不透明度档位 + 数值自定义输入 -->
    <div v-if="styleKind === 'highlight'" class="sp-row">
      <span class="sp-label">不透明度</span>
      <div class="seg" v-seg-pill>
        <button
          v-for="v in HIGHLIGHT_OPACITY_STEPS"
          :key="v"
          :class="{ active: styleCurVal('highlightOpacity') === v }"
          @click="setHighlightOpacityStep(v)"
        >{{ Math.round(v * 100) }}%</button>
      </div>
      <input
        class="sp-num"
        type="number"
        min="5"
        max="100"
        step="1"
        :value="Math.round(Number(styleCurVal('highlightOpacity')) * 100)"
        title="自定义不透明度（%）"
        @change="setHighlightOpacityNum"
      />
    </div>
    <!-- 马赛克块大小档位 -->
    <div v-if="styleKind === 'mosaic'" class="sp-row">
      <span class="sp-label">块大小</span>
      <div class="seg" v-seg-pill>
        <button
          v-for="v in MOSAIC_STEPS"
          :key="v"
          :class="{ active: styleCurVal('mosaicBlock') === v }"
          @click="setMosaicStep(v)"
        >{{ v }}px</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* 样式面板（2026-11-06 去模糊材质）：工具栏正上方米白纯色卡片——渐变反光
   边 + 多层阴影 + 噪点，零 backdrop-filter；深墨字 + 绿选中态；z-index 高于工具栏 */
.style-panel {
  position: absolute;
  transform: translateX(-50%);
  z-index: 45;
  padding: 10px 12px;
  border-radius: 12px;
  color: var(--nahida-ink);
  /* 去模糊材质走全局 .nahida-surface 类（模板已加） */
  user-select: none;
  /* 展开/收起色盘时，面板定位 top 会随行数变化——不跟随过渡就会"位置瞬跳、
     高度渐变"，看起来像两个动作打架（用户反馈：色盘开合动画极差）。
     这里让 top 与网格行过渡同节奏，卡片整体是"长高 + 上移"一个动作。 */

  /* D3 面板过渡：样式面板 v-if 挂载（工具栏上方）时淡入上浮；keyframe 保留
     translateX(-50%) 水平居中基位（与 anno-tb-fade-in 同口径）。 */
}

.sp-title {
  font: 11px "Microsoft YaHei", sans-serif;
  color: var(--nahida-ink);
  opacity: 0.6;
  margin-bottom: 6px;
}

.sp-row {
  display: flex;
  align-items: center;
  gap: 5px;
  margin-top: 4px;
}

/* 色板方块（圆角方块 + 深墨细描边；白底面板用深墨包边，白描边在白底不可见）。
   **悬停不放大**——旧实现是瞬间 scale(1.12)，"一下子就变大"没有语义；用户
   2026-12-09 要求动画要能表达"要不要选我？"（参考 Apple 的做法），语义分三层：
     悬停 = 预告：选中环的弱化版淡入（浅抹茶环，表示"选我的话会是这样"）；
     按下 = 触感：轻微内收 scale(0.94)——只有按下这一瞬才动尺寸；
     选中 = 实心抹茶环（由 v-seg-pill 承载，会从旧色滑到新色）。 */
.sp-swatch {
  width: 22px;
  height: 22px;
  border-radius: 6px;
  border: 1px solid rgba(70, 65, 58, 0.35);
  cursor: pointer;
  padding: 0;
  transition:
    box-shadow var(--m-dur-quick) var(--m-ease-standard),
    transform var(--m-dur-quick) var(--m-ease-standard);
}

/* 悬停：预告环淡入（与选中环同一形状、更低对比）——"要不要选我" */
.sp-swatch:hover {
  box-shadow: 0 0 0 2px var(--nahida-green-soft);
}

/* 键盘聚焦：同一预告环但更明确（无障碍：不能只靠鼠标悬停表达可选中） */
.sp-swatch:focus-visible {
  outline: none;
  box-shadow: 0 0 0 2px var(--nahida-green);
}

/* 按下：只有这一刻尺寸才变（内收 = 按到了），不做"悬停变大" */
.sp-swatch:active {
  transform: scale(0.94);
}

/* 触屏/减少动效：保留环提示，去掉尺寸变化 */
@media (prefers-reduced-motion: reduce) {
  .sp-swatch:active {
    transform: none;
  }
}

/* 选中态：绿环由 v-seg-pill 指示器承载（会随选中色滑动，2026-12-09 用户要求），
   swatch 自身保留深墨细边（颜色必须透出来，指示器只画环不填色）。 */
.sp-swatch.active {
  box-shadow: none;
}

/* 色板行的指示器：透明底 + 外扩 2px 绿环（不遮挡色块，视觉等同原选中环） */
.sp-swatch-row :deep(.m-seg-pill) {
  background: transparent;
  border-radius: 6px;
  box-shadow: 0 0 0 2px var(--nahida-green);
}

/* 彩色环（定稿 13.1 色板末尾展开面板入口）：conic-gradient 环形 + mask 挖洞
   （不弹系统选色器——原生 input[type=color] 夺焦点退会话既有坑） */
.sp-color-ring {
  background: conic-gradient(red, yellow, lime, cyan, blue, magenta, red);
  -webkit-mask: radial-gradient(circle, transparent 5px, #000 6px);
  mask: radial-gradient(circle, transparent 5px, #000 6px);
}

/* 色盘展开面板（定稿 13.3）：与色板行虚线分隔 */
/* 色盘展开：0fr → 1fr 的网格行过渡（高度从内容自然长出来，不再瞬间跳变），
   内容随后淡入。这是"就地展开/收起"的状态过渡，不走 <Motion>（那是出现/消失）。 */
/* 展开 = 包裹层 max-height 0 → 内容自然高度（scrollHeight 量测）。
   max-height 只裁剪盒子，**不改变子元素排版** —— 内容始终按最终尺寸排版，
   不会出现"被压扁后长开"；也不再需要绝对定位与固定延迟。 */
/* 色盘 = 从色环位置浮出的浮层：不参与布局、不改变卡片高度、卡片本身不平移。
   卡片尺寸恒定，展开/收起只有浮层的"透明度 + 极轻缩放"（Apple 手感）。 */
.sp-pick-wrap {
  position: static;
  height: 0;
  overflow: visible;
}
.sp-pick-clip {
  min-height: 0;
}
.sp-pick-panel {
  position: absolute;
  right: 4px;
  bottom: 100%;
  margin-bottom: 8px;
  padding: 10px 12px;
  border-radius: 12px;
  background: var(--nahida-paper, #f7f5f0);
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.3);
  /* 内容从色环那一侧"轻轻长出来"：淡入 + 极轻缩放，不做平移。
     origin 在右上（色环位于色板行末尾），所以观感是从按钮里浮出。 */
  opacity: 0;
  transform: scale(0.96);
  transform-origin: 100% 100%;
  transition:
    opacity var(--m-dur-exit) var(--m-ease-exit),
    transform var(--m-dur-exit) var(--m-ease-exit);
  will-change: opacity, transform;
}
.sp-pick-wrap.is-open .sp-pick-panel {
  opacity: 1;
  transform: none;
  transition:
    opacity var(--m-dur-base) var(--m-ease-enter) var(--m-delay-content-in),
    transform var(--m-dur-base) var(--m-ease-enter) var(--m-delay-content-in);
}

/* SV 面板（计划 1.1 纯 DOM/CSS：白→色相 叠 透明→黑 双层 linear-gradient） */
.pick-sv {
  position: relative;
  width: 200px;
  height: 120px;
  border-radius: 8px;
  border: 1px solid rgba(70, 65, 58, 0.25);
  cursor: crosshair;
  touch-action: none;
}

.pick-sv-thumb {
  position: absolute;
  width: 10px;
  height: 10px;
  border-radius: 50%;
  border: 2px solid #fff;
  box-shadow: 0 0 0 1px rgba(70, 65, 58, 0.5);
  transform: translate(-50%, -50%);
  pointer-events: none;
}

/* 色相条（rainbow linear-gradient） */
.pick-hue {
  position: relative;
  width: 200px;
  height: 12px;
  margin-top: 6px;
  border-radius: 6px;
  border: 1px solid rgba(70, 65, 58, 0.25);
  background: linear-gradient(to right, #f00, #ff0, #0f0, #0ff, #00f, #f0f, #f00);
  cursor: pointer;
  touch-action: none;
}

.pick-hue-thumb {
  position: absolute;
  top: 50%;
  width: 6px;
  height: 18px;
  border-radius: 3px;
  background: #fff;
  border: 1px solid rgba(70, 65, 58, 0.45);
  transform: translate(-50%, -50%);
  pointer-events: none;
}

/* Hex/RGB 自适应单输入行（定稿 13.3） */
.pick-hex-row {
  display: flex;
  align-items: center;
  gap: 5px;
  margin-top: 6px;
}

.pick-hex-input {
  flex: 1;
  width: 0;
  height: 22px;
  padding: 0 6px;
  border: 1px solid rgba(70, 65, 58, 0.3);
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.65);
  font: 11px Consolas, "Courier New", monospace;
  color: var(--nahida-ink);
  text-align: center;
  outline: none;
  transition: border-color var(--nahida-dur) var(--nahida-ease), box-shadow var(--nahida-dur) var(--nahida-ease);
}

.pick-hex-input:focus {
  border-color: var(--nahida-green);
  box-shadow: 0 0 0 2px rgba(158, 192, 124, 0.25);
}

/* 取色器按钮（吸管图标；取色模式中高亮） */
.pick-btn {
  display: grid;
  place-items: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border: 1px solid rgba(70, 65, 58, 0.3);
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.65);
  color: var(--nahida-ink);
  cursor: pointer;
  flex-shrink: 0;
  transition: background var(--nahida-dur) var(--nahida-ease), border-color var(--nahida-dur) var(--nahida-ease);
}

.pick-btn:hover {
  background: var(--nahida-hover-green);
}

/* 取色模式选中态（2026-10-20 改设计）：整体加深提示已进入模式——
   全按钮绿底 + 图标深绿 + 外圈光晕；再次点击退出模式 */
.pick-btn.active {
  border-color: var(--nahida-green);
  background: var(--nahida-green);
  color: var(--nahida-green-deep);
  box-shadow: 0 0 0 2px rgba(158, 192, 124, 0.35);
}

.sp-label {
  font: 12px "Microsoft YaHei", sans-serif;
  color: var(--nahida-ink);
  min-width: 52px;
  flex-shrink: 0;
}

/* 粗细档位：圆点按钮（圆点直径直观呈现档位，对标 QQ 截图范式） */
.sp-dot-btn {
  display: grid;
  place-items: center;
  width: 22px;
  height: 22px;
  border: none;
  border-radius: 5px;
  background: transparent;
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
}

.sp-dot-btn i {
  display: block;
  border-radius: 50%;
  background: var(--nahida-ink);
  opacity: 0.7;
}

.sp-dot-btn:hover {
  background: var(--nahida-hover-green);
}

.sp-dot-btn.active {
  /* 高亮块由 v-seg-pill 承载（S8 统一指示器）：按钮本身透明，避免"两层绿"盖住滑动 */
  background: transparent;
}

.sp-dot-btn.active i {
  background: var(--nahida-green-deep);
  opacity: 1;
}

/* 档位组（实线/虚线、单头/双头、字号、透明度、块大小）：
   凹槽底 + 平按钮，与设置窗口档位组同范式 */
.seg {
  display: flex;
  gap: 2px;
  padding: 2px;
  border-radius: 7px;
  background: rgba(70, 65, 58, 0.08);
}

.seg button {
  height: 20px;
  padding: 0 8px;
  border: none;
  border-radius: 5px;
  background: transparent;
  font: 11px "Microsoft YaHei", sans-serif;
  color: var(--nahida-ink);
  cursor: pointer;
  /* 高亮块由 v-seg-pill 承载（S8 统一指示器）：按钮本身透明、只负责命中与文字 */
  position: relative;
  z-index: 1;
  transition: color var(--nahida-dur) var(--nahida-ease);
  white-space: nowrap;
}

.seg button:hover {
  background: var(--nahida-hover-green);
}

.seg button.active {
  background: transparent;
  color: var(--nahida-green-deep);
}

/* 2.4 亮度行锁定态（2026-10-29 用户裁定：SDR 显示模式下置灰可见）：整行降不透明
   + 禁交互；选中档保留高亮底色（当前亮度是会话真实状态，HDR 导出仍生效），
   仅靠置灰传达“此处可调、当前不可调”。
   2026-10-30 用户反馈「不要禁止图标，很丑」：不用 cursor:not-allowed，改置 default
   （与 Toolbar/PartialBar/TopBar 禁用态同一口径），禁用由置灰 + title 承担。 */
.sp-row.locked .seg button:not(.active),
.sp-row.locked .sp-num {
  opacity: 0.45;
}

.sp-row.locked .seg button:disabled,
.sp-row.locked .sp-num:disabled {
  cursor: default;
}

.sp-row.locked .seg button:hover {
  background: transparent;
}

/* 数值自定义输入（r13 字号/不透明度）：半透明白底小输入框，聚焦草木绿描边
   与面板选中态同套；隐藏 number 微调钮（档位已满足粗调，输入框只为任意值） */
.sp-num {
  width: 48px;
  height: 20px;
  padding: 0 5px;
  border: 1px solid rgba(70, 65, 58, 0.3);
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.65);
  font: 11px "Microsoft YaHei", sans-serif;
  color: var(--nahida-ink);
  text-align: center;
  outline: none;
  flex-shrink: 0;
  transition: border-color var(--nahida-dur) var(--nahida-ease), box-shadow var(--nahida-dur) var(--nahida-ease);
}
.sp-num:hover {
  border-color: rgba(70, 65, 58, 0.55);
}
.sp-num:focus {
  border-color: var(--nahida-green);
  box-shadow: 0 0 0 2px rgba(158, 192, 124, 0.25);
}
.sp-num::-webkit-outer-spin-button,
.sp-num::-webkit-inner-spin-button {
  -webkit-appearance: none;
  margin: 0;
}
</style>
