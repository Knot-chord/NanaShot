<script setup lang="ts">
/**
 * 标注捕获层（D1·2.5 Canvas 2D 退役后）：覆盖在成品图上的透明 div——**纯指针
 * 捕获层**，零渲染（前端 Canvas 2D 绘制已退役：实体 + UI 覆盖 + 橡皮擦指示器
 * 全部由后端 hdr_layer/compose 统一渲染，本层只做命中判定与草稿计算）。
 *
 * 数据流（快照式历史的分界点）：
 * - 指针按下不立刻入史；**首个有效位移**才 emit commit-begin（父组件快照），
 *   误触（<4px 或 pen <2 点）全程无事件——历史栈零污染
 * - 指针抬起：有效则 emit commit(新列表)（父组件替换元素 + 入栈），无效静默丢弃
 * - 绘制中/拖拽中仅本地草稿（draft/editing）驱动 rAF 帧下发，不打扰父组件
 * - 每帧 emit anno-place（shown + 选中/悬停 + dispScale + caret + eraser）转
 *   后端 compose——唯一渲染路（前端零绘制）
 *
 * 坐标全部为成品图物理像素：div 显示矩形经 getBoundingClientRect 换算（含完成态
 * 缩放/平移后的显示矩形，缩放时绘制位置仍然正确）。pen 元素控制点拖动退化为
 * 整体移动（自由轨迹不可二次调整，对齐 Win11 自由形式语义）。
 */
import { computed, onMounted, ref, watch } from "vue";
import { flog } from "../../flog";
import {
  allocAnnoId,
  cloneEl,
  syncRectFromPts,
  type AnnoEl,
  type AnnoKind,
  type AnnoStyle,
} from "./model";
import {
  hitAnnoEl,
  hitAnnoEls,
  hitHandle,
  hitShapeEdge,
  recomputeTextRect,
  syncRectFromEnds,
  type CaretRect,
} from "./render";
import {
  clampEraserSize,
  ERASER_WHEEL_STEP_UNITS,
  eraserWheelSteps,
  type EraserWheelAccum,
} from "./eraserWheel";

const props = defineProps<{
  /** 成品图物理尺寸（canvas 像素） */
  width: number;
  height: number;
  elements: AnnoEl[];
  selectedId: number | null;
  tool: AnnoKind;
  /** Shift 按下（父组件监听全局键盘转发；绘制时等比/正圆/45°吸附/画笔直线） */
  shiftHeld: boolean;
  /** 当前绘制样式（样式面板状态，新建元素按工具分派字段） */
  stylePanel: AnnoStyle;
  /** 2.3 重编辑隐藏（2026-10-19 用户反馈二次编辑新旧重叠）：非空时剔除该 id 元素——
   * 重编辑期 TextPop 弹层是文字唯一显示（Canvas/后端均不画原文字，弹层透明底
   * 不再叠影）；确认后 id 归 null 元素重进列表。OverlayWindow 传 textDraft.editingId。 */
  hiddenTextId?: number | null;
  /** 2.3 文字输入草稿元素（固定 id=-1·useTextAnnotate draftTextEl）：输入期后端
   * compose 内容层当临时元素渲染（零亮度跳变）·门控关时 Canvas 同路径画。
   * null = 非输入期。 */
  draftTextEl?: AnnoEl | null;
  /** 2.3 文字输入光标矩形（成品图物理像素·w 已反补偿）：非空 = 亮相位——
   * 后端 UI 覆盖层画闪烁竖线（门控关时 Canvas 画）·color/alpha 平滑波形逐拍变化。 */
  caret?: CaretRect | null;
}>();

const emit = defineEmits<{
  "commit-begin": [];
  commit: [els: AnnoEl[]];
  select: [id: number | null];
  /** 文字工具点击 / 双击文字：x/y 为成品图物理坐标；editingId 非空=重编辑 */
  "text-at": [x: number, y: number, editingId: number | null];
  /** 双击元素（父组件：形状组切虚线 / 文字重编辑） */
  "dbl-el": [el: AnnoEl];
  /** 橡皮擦 Ctrl+滚轮调大小（父组件：默认样式 + 持久化） */
  "eraser-size": [v: number];
  /** 2.2-c/d → 2.5：每帧下发预览真相源 shown（committed+draft+editing）+ 选中/悬停 id
   * 给父组件转后端 compose（唯一渲染路·Canvas 2D 已退役）。
   * 2.2(e)：dispScale = 画布显示比例（compose UI 覆盖线宽反补偿·量化 3 位小数）。
   * 2.3：caret = 文字输入光标（后端 UI 覆盖层闪烁竖线）。
   * 2.5：eraser = 橡皮擦指示器（x/y 指针物理坐标·radius 已反补偿·后端画空心圆环）。 */
  "anno-place": [
    els: AnnoEl[],
    selectedId: number | null,
    hoverId: number | null,
    dispScale: number,
    caret: CaretRect | null,
    eraser: { x: number; y: number; radius: number } | null,
  ];
}>();

const captureEl = ref<HTMLDivElement | null>(null);

// ---------- 内部状态 ----------
/** 绘制中的新元素（未提交） */
let draft: AnnoEl | null = null;
/** 调整中的选中元素副本（提交前不触碰正式列表） */
let editing: AnnoEl | null = null;
type DragMode = "none" | "draw" | "move" | "resize" | "erase";
let dragMode: DragMode = "none";
/** 按下时快照：px/py=指针物理坐标；x/y/w/h=元素几何基准；fs=文字字号基准
 * （resize 等比缩放的唯一基准——el.fontSize 每帧更新，不能逐帧累积） */
let dragOrigin = { px: 0, py: 0, x: 0, y: 0, w: 0, h: 0, fs: 36 };
let resizeIdx = -1;
/** 最近一次指针位置（物理像素）：Shift 状态变化时（无指针事件伴随）作重算基准
 * ——对齐选区「Shift 刷新要及时」（用户反馈：Shift 按下/松开要立即生效，不等
 * 指针移动） */
let lastPtr = { x: 0, y: 0 };
/** 首次有效位移标志（commit-begin 只发一次） */
let begun = false;
/** 橡皮擦会话中已删元素 id 集合（本地暂存，松手统一 commit——历史栈只入一帧） */
const erasing = new Set<number>();
// ---------- 重叠循环选择（Snipaste 语义：悬停+滚轮循环候选项，2026-09-03） ----------
/** 悬停位置命中的全部元素（顶层→底层）；>1 时滚轮循环候选 */
let hoverCandidates: AnnoEl[] = [];
/** 当前候选索引（滚轮循环；指针移动重置 0） */
let hoverIdx = 0;
/** 最近一次渲染的悬停光晕 id（脏判定用） */
let lastHoverId: number | null = null;

// ---------- 渲染（rAF 节流：拖动/绘制高频事件合并到每帧一次） ----------
let renderDirty = false;
function scheduleRender() {
  if (renderDirty) return;
  renderDirty = true;
  requestAnimationFrame(() => {
    renderDirty = false;
    // 绘制中：正式列表 + 草稿；调整中：正式列表去掉被调整元素 + 副本；
    // 橡皮擦会话：剔除已删元素（本地暂存，松手统一提交）；重编辑期（2.3）：
    // 剔除被编辑文字元素（TextPop 弹层独占显示·防新旧叠影）
    const shown = props.elements.filter(
      (e) => !erasing.has(e.id) && e.id !== props.hiddenTextId
    );
    if (editing) {
      const i = shown.findIndex((e) => e.id === editing!.id);
      if (i >= 0) shown.splice(i, 1, editing);
    }
    if (draft) shown.push(draft);
    // 2.3 文字输入草稿（固定 id=-1）：重编辑期插回原元素 z 位置（严格 Z-order·
    // 原元素已剔除·其 index 即草稿位）；新建文字 append 顶层。
    if (props.draftTextEl) {
      const oi =
        props.hiddenTextId != null
          ? props.elements.findIndex((e) => e.id === props.hiddenTextId)
          : -1;
      if (oi >= 0 && oi <= shown.length) shown.splice(oi, 0, props.draftTextEl);
      else shown.push(props.draftTextEl);
    }
    // 悬停候选清理（元素可能已被提交替换/删除）
    hoverCandidates = hoverCandidates.filter((c) => props.elements.some((e) => e.id === c.id));
    if (hoverIdx >= hoverCandidates.length) hoverIdx = 0;
    const hoverId = hoverCandidates.length > 1 ? hoverCandidates[hoverIdx].id : null;
    // 2.5：每帧把预览真相源 shown（committed+draft+editing）+ 选中/悬停 id 整体
    // 下发后端 compose（唯一渲染路——实体 + UI 覆盖全归后端·本层零绘制），
    // draft/editing 也在 shown 内，拖拽期后端实时镜像。
    const selId = editing ? editing.id : props.selectedId;
    // 2.3 输入期虚线框统一（2026-10-19 用户反馈「新建与确认后虚线框大小密度
    // 不统一」）：草稿视为选中（id=-1）→ 后端 UI 覆盖 Pass 给草稿画 4 边独立
    // 虚线框——与确认后同渲染器同参数（大小/密度绝对一致）。
    const effSel = props.draftTextEl ? -1 : selId;
    // 2.5 橡皮擦指示器（Canvas renderEraserCursor 迁后端 UI 覆盖 Pass）：工具为
    // 橡皮擦且指针在画布内才下发；radius = (eraserSize/2)/dispScale 反补偿
    // （橡皮擦绝对大小不随视图缩放·屏幕观感恒定）；指针溢出画布即隐藏
    // （eraserVisible，pointerleave 置位）。
    const eraser =
      props.tool === "eraser" && eraserVisible
        ? {
            x: lastPtr.x,
            y: lastPtr.y,
            radius: Math.max(
              1,
              (props.stylePanel.eraserSize / 2) / Math.max(0.05, canvasDispScale())
            ),
          }
        : null;
    emit(
      "anno-place",
      shown,
      effSel,
      hoverId,
      canvasDispScale(),
      props.caret ?? null,
      eraser
    );
  });
}

/** 橡皮擦指示器可见性（2026-09-03 r11）：指针在画布内才下发，溢出
 * 画布（pointerleave）即隐藏——用户反馈「橡皮擦等鼠标溢出屏幕区域就消失
 * 就行」；否则 leave 后残留最后位置的圈误导擦除范围。指示器本体由后端
 * UI 覆盖 Pass 绘制（2.5 Canvas 迁入·本层只下发 eraser 参数）。 */
let eraserVisible = false;

watch(
  () => [
    props.elements,
    props.selectedId,
    props.width,
    props.height,
    props.draftTextEl,
    props.caret,
  ],
  () => {
    scheduleRender();
  },
  { deep: false }
);

watch(
  () => props.tool,
  () => {
    // 切工具 = 新元素语义：清空选中（父组件同步）与本地草稿
    draft = null;
    dragMode = "none";
    hoverCandidates = [];
    hoverIdx = 0;
    lastHoverId = null;
    emit("select", null);
  }
);

watch(
  () => props.shiftHeld,
  () => {
    // Shift 状态变化即时重算（对齐选区「Shift 刷新要及时」——用户反馈）：
    // 绘制中/调整中用最近指针位置立即重算几何，不等下一次指针移动；
    // 空闲态无草稿，无操作零成本。
    if (dragMode === "draw" && draft) {
      if (
        (draft.kind === "pen" || (draft.kind === "highlight" && draft.hlShape === "free")) &&
        draft.pts &&
        draft.pts.length > 0
      ) {
        // 画笔/自由高亮 Shift 直线：轨迹退化两点（起点→最近指针），实时替换
        const pts = draft.pts;
        pts.length = 1;
        pts.push({ x: lastPtr.x, y: lastPtr.y });
      } else {
        applyDraftMove(draft, lastPtr.x, lastPtr.y);
      }
      if (draftValid(draft)) scheduleRender();
    } else if (dragMode === "resize" && editing) {
      applyResize(editing, lastPtr.x, lastPtr.y, resizeIdx);
      scheduleRender();
    } else if (dragMode === "move" && editing) {
      // Shift 锁轴即时重算（同 draw/resize：按最近指针位置重算，不等下次指针移动）
      applyMove(editing, lastPtr.x, lastPtr.y);
      scheduleRender();
    }
  }
);

onMounted(() => {
  scheduleRender();
});

// ---------- 坐标换算 ----------
/** 捕获层显示比例（div 显示尺寸 / 成品图物理尺寸）：控制点命中半径反补偿口径。
 * 量化 3 位小数（2026-10-19 用户反馈虚线框抽搐）：getBoundingClientRect 浮点
 * 尾位微抖 → 后端 disp_scale 反补偿的 dash/线宽每帧微变 → 虚线沿路径相位累积
 * 漂移——量化后同帧参数完全一致·相位零漂移（与 render.ts dispScale 同口径）。 */
function canvasDispScale(): number {
  const c = captureEl.value;
  if (!c) return 1;
  const r = c.getBoundingClientRect();
  const s = r.width > 0 ? r.width / props.width : 1;
  return Math.round(s * 1000) / 1000;
}

function toPhys(e: PointerEvent) {
  const c = captureEl.value;
  if (!c) return { x: 0, y: 0 };
  const r = c.getBoundingClientRect();
  if (r.width <= 0 || r.height <= 0) return { x: 0, y: 0 };
  return {
    x: ((e.clientX - r.left) / r.width) * props.width,
    y: ((e.clientY - r.top) / r.height) * props.height,
  };
}

// ---------- 新元素工厂（样式取自样式面板状态；字段按工具分派） ----------
function newEl(kind: AnnoKind, x: number, y: number): AnnoEl {
  const st = props.stylePanel;
  const twoPoint = kind === "line" || kind === "arrow";
  const free = kind === "pen" || (kind === "highlight" && st.hlShape === "free");
  const el: AnnoEl = {
    id: allocAnnoId(),
    kind,
    x,
    y,
    w: 0,
    h: 0,
    color:
      kind === "text"
        ? st.textColor
        : kind === "highlight"
          ? st.highlightColor
          : st.color,
    strokeWidth: kind === "mosaic" ? st.mosaicBlock : kind === "text" ? 0 : st.strokeWidth,
    // 马赛克恒不透明（打码遮罩语义，无透明度概念）：不受形状透明度档位影响
    opacity: kind === "highlight" ? st.highlightOpacity : kind === "mosaic" ? 1 : st.opacity,
    // 2.4 亮度：随当前工具样式记忆写入（后端 render_el / Canvas 门控关路径同乘）
    brightness: st.brightness ?? 1,
    dashed: st.dashed,
    ...(twoPoint ? { sx: x, sy: y, ex: x, ey: y } : {}),
    ...(kind === "arrow" ? { double: st.arrowDouble } : {}),
    ...(free ? { pts: [{ x, y }] } : {}),
    ...(kind === "text" ? { text: "", fontSize: st.textSize } : {}),
    ...(kind === "highlight" ? { hlShape: st.hlShape } : {}),
  };
  return el;
}

/** 绘制几何（矩形/椭圆/箭头/直线/高亮/马赛克）：起点固定，终点跟指针。
 * Shift：矩形/椭圆等比（正圆/正方形）、直线/箭头 45° 吸附（Snipaste 语义） */
function applyDraftMove(el: AnnoEl, px: number, py: number) {
  const o = dragOrigin;
  if (el.kind === "line" || el.kind === "arrow") {
    if (props.shiftHeld) {
      const ang = Math.atan2(py - o.py, px - o.px);
      const snap = Math.round(ang / (Math.PI / 4)) * (Math.PI / 4);
      const len = Math.hypot(px - o.px, py - o.py);
      el.ex = o.px + len * Math.cos(snap);
      el.ey = o.py + len * Math.sin(snap);
    } else {
      el.ex = px;
      el.ey = py;
    }
    syncRectFromEnds(el);
    return;
  }
  if (props.shiftHeld) {
    // 等比锁定：取两个方向位移的较大值，方向由起点→指针象限决定
    const dx = px - o.px;
    const dy = py - o.py;
    const m = Math.max(Math.abs(dx), Math.abs(dy));
    el.x = dx < 0 ? o.px - m : o.px;
    el.y = dy < 0 ? o.py - m : o.py;
    el.w = m;
    el.h = m;
    return;
  }
  el.x = Math.min(o.px, px);
  el.y = Math.min(o.py, py);
  el.w = Math.abs(px - o.px);
  el.h = Math.abs(py - o.py);
}

/** 控制点二次调整（8 方向，对角/对边锚定；最小 4px 防退化）。
 * 直线/箭头：端点手柄拖动（改 sx/sy/ex/ey，外接矩形同步——不再角度漂移）；
 * Shift 时以未拖动端点为锚 45° 吸附（与绘制时 applyDraftMove 同语义，
 * 用户反馈「直线、箭头调整逻辑不对」残余项：只有绘制吸附、调整不吸附）；
 * 文字（PS 语义 r10 D）：resize = 等比改 fontSize——文字渲染以中心为锚且
 * fontSize 是唯一尺寸源（w/h 由文本测量决定，无法单轴变形），角点/边手柄
 * 统一等比缩放字号后重算外框；锚定：角点对角、边手柄对边+正交中心。
 * Shift 对文字无额外语义（恒等比）。 */
function applyResize(el: AnnoEl, px: number, py: number, idx: number) {
  if (el.kind === "text") {
    const o = dragOrigin;
    const ox = o.x;
    const oy = o.y;
    const ow = Math.max(1, o.w);
    const oh = Math.max(1, o.h);
    // 缩放比例：角点取对角锚点欧氏距离比（方向无关、各向跟手——旧 Chebyshev
    // 主轴比只往单轴拖时 r 偏低手感不自然）；边手柄取拖动轴新长/原长（对边锚定）
    let r: number;
    if ([0, 2, 5, 7].includes(idx)) {
      // 角点：对角锚点新距离 / 原对角尺寸（2026-09-03 修复「一拖就缩小到很小」：
      // 旧公式取指针相对原框位移当缩放比——角点手柄任意小幅拖动 r 即坍缩到
      // ~0，文字瞬间缩到最小；锚点距离才是等比缩放正确口径）
      const ax = idx === 0 || idx === 5 ? ox + ow : ox;
      const ay = idx === 0 || idx === 2 ? oy + oh : oy;
      r = Math.hypot(px - ax, py - ay) / Math.hypot(ow, oh);
    } else if (idx === 1 || idx === 6) {
      r = (idx === 1 ? oy + oh - py : py - oy) / oh;
    } else {
      r = (idx === 3 ? ox + ow - px : px - ox) / ow;
    }
    // 基准 = 按下时字号快照 o.fs（2026-09-03 指数累积根治）：旧实现用
    // el.fontSize（每帧更新）× r（每帧重算）——字号 = 原值 × rⁿ，拖动中
    // n 次 move 即指数坍缩，「灵敏度高得离谱」根因；快照基准 × 单次比例
    // 每帧幂等重算，无累积。
    recomputeTextRect(el, Math.max(8, o.fs * Math.max(0.25, r)));
    if ([0, 2, 5, 7].includes(idx)) {
      // 对角锚定（与通用 Shift 等比分支同款位移）
      if (idx === 0) {
        el.x = ox + ow - el.w;
        el.y = oy + oh - el.h;
      } else if (idx === 2) {
        el.x = ox;
        el.y = oy + oh - el.h;
      } else if (idx === 5) {
        el.x = ox + ow - el.w;
        el.y = oy;
      } else {
        el.x = ox;
        el.y = oy;
      }
    } else if (idx === 1 || idx === 6) {
      // 上下边：垂直对边锚定 + 水平中心锚定
      el.y = idx === 1 ? oy + oh - el.h : oy;
      el.x = ox + ow / 2 - el.w / 2;
    } else {
      // 左右边：水平对边锚定 + 垂直中心锚定
      el.x = idx === 3 ? ox + ow - el.w : ox;
      el.y = oy + oh / 2 - el.h / 2;
    }
    return;
  }
  if (el.kind === "line" || el.kind === "arrow") {
    const anchorX = idx === 0 ? (el.ex ?? el.x + el.w) : (el.sx ?? el.x);
    const anchorY = idx === 0 ? (el.ey ?? el.y + el.h) : (el.sy ?? el.y);
    let nx = px;
    let ny = py;
    if (props.shiftHeld) {
      const ang = Math.atan2(py - anchorY, px - anchorX);
      const snap = Math.round(ang / (Math.PI / 4)) * (Math.PI / 4);
      const len = Math.hypot(px - anchorX, py - anchorY);
      nx = anchorX + len * Math.cos(snap);
      ny = anchorY + len * Math.sin(snap);
    }
    if (idx === 0) {
      el.sx = nx;
      el.sy = ny;
    } else {
      el.ex = nx;
      el.ey = ny;
    }
    syncRectFromEnds(el);
    return;
  }
  const o = dragOrigin;
  const MIN = 4;
  const ox = o.x;
  const oy = o.y;
  const ow = o.w;
  const oh = o.h;
  const set = (x: number, y: number, w: number, h: number) => {
    el.x = x;
    el.y = y;
    el.w = Math.max(MIN, w);
    el.h = Math.max(MIN, h);
  };
  // Shift 等比缩放（2026-09-01 补齐，Snipaste 语义）：角点拖动保持原宽高比，
  // 以拖动角的对角为锚；缩放系数 = 主轴位移比（两轴取较大者相对原尺寸）。
  if (props.shiftHeld && [0, 2, 5, 7].includes(idx)) {
    // 锚点距离口径（与文字分支同修复）：对角锚点新距离/原尺寸——旧公式
    // |px-ox| 恒正与方向无关，朝对角锚点方向拖反而放大
    const ax = idx === 0 || idx === 5 ? ox + ow : ox;
    const ay = idx === 0 || idx === 2 ? oy + oh : oy;
    const r = Math.max(Math.abs(px - ax), Math.abs(py - ay)) / Math.max(ow, oh);
    const nw = ow * r;
    const nh = oh * r;
    if (idx === 0) set(ox + ow - nw, oy + oh - nh, nw, nh);
    else if (idx === 2) set(ox, oy + oh - nh, nw, nh);
    else if (idx === 5) set(ox + ow - nw, oy, nw, nh);
    else set(ox, oy, nw, nh);
    return;
  }
  switch (idx) {
    case 0:
      set(px, py, ox + ow - px, oy + oh - py);
      break;
    case 1:
      set(ox, py, ow, oy + oh - py);
      break;
    case 2:
      set(ox, py, px - ox, oy + oh - py);
      break;
    case 3:
      set(px, oy, ox + ow - px, oh);
      break;
    case 4:
      set(ox, oy, px - ox, oh);
      break;
    case 5:
      set(px, oy, ox + ow - px, py - oy);
      break;
    case 6:
      set(ox, oy, ow, py - oy);
      break;
    case 7:
      set(ox, oy, px - ox, py - oy);
      break;
  }
}

/** 校验草稿有效性（误触丢弃判定） */
function draftValid(el: AnnoEl): boolean {
  if (el.kind === "pen" || (el.kind === "highlight" && el.hlShape === "free")) {
    return (el.pts?.length ?? 0) >= 2;
  }
  return el.w >= 4 && el.h >= 4;
}

// ---------- 指针交互 ----------
function onPointerDown(e: PointerEvent) {
  if (e.button !== 0) return;
  const c = captureEl.value;
  if (!c) return;
  const { x, y } = toPhys(e);
  dragOrigin = { px: x, py: y, x: 0, y: 0, w: 0, h: 0, fs: 36 };
  // lastPtr 同步按下点：Shift 在首次指针移动前按下时，watch 立即重算的
  // 基准不再是陈旧残留（2026-09-01 修复「标注中 Shift 无用/草稿跳左上角」）
  lastPtr.x = x;
  lastPtr.y = y;
  begun = false;
  const sel = props.selectedId == null ? null : props.elements.find((el) => el.id === props.selectedId);

  if (props.tool === "eraser") {
    // 橡皮擦：点擦 + 拖动连续擦（本地暂存，松手统一入史）
    eraserVisible = true;
    dragMode = "erase";
    eraseAt(x, y);
    c.setPointerCapture?.(e.pointerId);
    return;
  }

  // 统一分派（2026-09-03）：全部工具（含文字）同一套命中优先分派——
  // 手柄→resize、选中本体→move、其他元素→选中（重叠候选滚轮循环项）、
  // 空白→绘制（text 工具空白 = 弹输入框，见 beginDraw）。旧逻辑 text 工具
  // 无条件 emit text-at：选中文字后调整框点击直接新建输入（用户反馈
  // 「调整框点击没用，直接新建了一个输入标记」根因）。
  if (sel) {
    let hi = hitHandle(sel, x, y, canvasDispScale());
    if (hi < 0) hi = hitShapeEdge(sel, x, y, canvasDispScale()); // 形状类边缘热区 resize
    if (hi >= 0 && sel.kind !== "pen" && sel.hlShape !== "free") {
      // 拖动热区命中（r12）：文字/马赛克 = 绿虚线边框带（用户裁定「调整的
      // 节点就不用了，拖动绿色虚线直接调整便好，就像选择截图区域的那个
      // 一样」——无可见控制点，hitShapeEdge 边框带即调整入口）；直线/箭头
      // = 两端点热区（改长度/角度）。文字 resize 等比改字号走 applyResize
      // 快照基准 + 对角锚点距离比，无「一拖就坍缩」风险。
      editing = cloneEl(sel);
      dragMode = "resize";
      resizeIdx = hi;
      dragOrigin.x = sel.x;
      dragOrigin.y = sel.y;
      dragOrigin.w = sel.w;
      dragOrigin.h = sel.h;
      dragOrigin.fs = sel.fontSize ?? 36; // 文字字号基准快照（resize 唯一基准）
    } else if (hitAnnoEl([sel], x, y, undefined, canvasDispScale(), false)) {
      editing = cloneEl(sel);
      dragMode = "move";
      dragOrigin.x = sel.x;
      dragOrigin.y = sel.y;
      dragOrigin.w = sel.w;
      dragOrigin.h = sel.h;
      if (sel.sx !== undefined) {
        dragEndBase = {
          sx: sel.sx ?? sel.x,
          sy: sel.sy ?? sel.y,
          ex: sel.ex ?? sel.x + sel.w,
          ey: sel.ey ?? sel.y + sel.h,
        };
      }
      if (
        (sel.kind === "pen" || (sel.kind === "highlight" && sel.hlShape === "free")) &&
        sel.pts
      ) {
        // pen/自由高亮整体移动基准快照（原有 bug：从未赋值 → 移动后轨迹变空）
        dragPenBase = sel.pts.map((p) => ({ ...p }));
      }
    } else {
      // 点击选中元素外：改选其他元素（重叠候选取滚轮循环当前项）或开始新绘制
      const hit = pickHit(x, y);
      if (hit) {
        emit("select", hit.id);
        hoverCandidates = []; // 选中反馈接管，清悬停光晕
        hoverIdx = 0;
        return;
      }
      beginDraw(x, y);
    }
  } else {
    const hit = pickHit(x, y);
    if (hit) {
      emit("select", hit.id);
      hoverCandidates = []; // 选中反馈接管，清悬停光晕
      hoverIdx = 0;
      return;
    }
    beginDraw(x, y);
  }
  c.setPointerCapture?.(e.pointerId);
}

/** 按下命中（重叠循环选择 2026-09-03）：全部命中取当前滚轮候选索引——
 * 悬停滚轮循环到哪个，点击就选中哪个（Snipaste 语义）；无重叠即顶层元素。 */
function pickHit(x: number, y: number): AnnoEl | null {
  const hits = hitAnnoEls(props.elements, x, y, undefined, canvasDispScale());
  if (hits.length === 0) return null;
  return hits[Math.min(hoverIdx, hits.length - 1)];
}

/** 橡皮擦：命中即标记删除（已标记的跳过；首次命中发 commit-begin）。
 * 半径命中（padOverride = 橡皮擦半径反补偿——白圈内即擦除，与指示器
 * 视觉一致：指示器圆按显示比例反补偿，命中半径同口径） */
function eraseAt(x: number, y: number) {
  const hit = hitAnnoEl(
    props.elements,
    x,
    y,
    (props.stylePanel.eraserSize / 2) / canvasDispScale()
  );
  if (!hit || erasing.has(hit.id)) return;
  erasing.add(hit.id);
  maybeBegin();
  if (hit.id === props.selectedId) emit("select", null);
  scheduleRender();
}

function beginDraw(x: number, y: number) {
  // 新元素语义（r13 选中框跟随）：开始绘制即清空旧选中——用户反馈「标记的
  // 输入框刷新，不要等着更改产生了再刷新」：编辑好文字后再点其他位置新建时，
  // 绿虚线更改框必须立即离开旧元素（不是换颜色/改样式时才过去），样式面板
  // 同步切「默认样式（下次绘制）」，让用户明确知道修改作用于哪个新标记。
  // 文字工具：绿框视觉由输入弹层绿虚线边框接管（见 OverlayWindow
  // .anno-text-pop）；绘制完成 onPointerUp 再 emit select(draft.id)，
  // 绿框跟随到新元素。
  emit("select", null);
  if (props.tool === "text") {
    // 文字：不绘制，交给父组件弹输入框（无 commit-begin——输入确认后父组件统一入史）
    flog(`[anno] beginDraw text 分支 phys=(${x.toFixed(1)},${y.toFixed(1)})`);
    emit("text-at", x, y, null);
    return;
  }
  draft = newEl(props.tool, x, y);
  dragMode = "draw";
}

/** 整体移动（move 模式）：位移钳制在画布内（标注不能拖出成品图）+ Shift 锁定
 * 主轴水平/垂直平移（Snipaste 语义）。onPointerMove 与 shift watch 共用——
 * Shift 状态变化即时重算（用户反馈「不要鼠标移动才变换，要根据 shift 长按/松开状态变换」），
 * 不等下一次指针移动。 */
function applyMove(el: AnnoEl, px: number, py: number) {
  let dx = px - dragOrigin.px;
  let dy = py - dragOrigin.py;
  if (props.shiftHeld) {
    if (Math.abs(dx) > Math.abs(dy)) dy = 0;
    else dx = 0;
  }
  el.x = Math.min(Math.max(0, dragOrigin.x + dx), props.width - 1);
  el.y = Math.min(Math.max(0, dragOrigin.y + dy), props.height - 1);
  if (
    (el.kind === "pen" || (el.kind === "highlight" && el.hlShape === "free")) &&
    el.pts
  ) {
    const ox = el.x - dragOrigin.x;
    const oy = el.y - dragOrigin.y;
    el.pts = dragPenBase.map((p) => ({ x: p.x + ox, y: p.y + oy }));
  } else if (el.sx !== undefined && dragEndBase) {
    // 直线/箭头：两端点同步平移（外接矩形已更新，两点不同步会撕裂）
    const ox = el.x - dragOrigin.x;
    const oy = el.y - dragOrigin.y;
    el.sx = dragEndBase.sx + ox;
    el.sy = dragEndBase.sy + oy;
    el.ex = dragEndBase.ex + ox;
    el.ey = dragEndBase.ey + oy;
    syncRectFromEnds(el);
  }
}

function onPointerMove(e: PointerEvent) {
  if (dragMode === "none") {
    updateHoverCursor(e);
    return;
  }
  const { x, y } = toPhys(e);
  lastPtr.x = x;
  lastPtr.y = y;
  if (dragMode === "erase") {
    // 橡皮擦连续擦（拖动路径上所有命中元素）+ 无条件重绘——eraseAt 只在
    // 命中时重绘，未命中区段指示器位置不更新（「拖不动」根因：指示器不跟手）
    eraseAt(x, y);
    scheduleRender();
    return;
  }
  if (dragMode === "draw" && draft) {
    if (draft.kind === "pen" || (draft.kind === "highlight" && draft.hlShape === "free")) {
      const pts = draft.pts!;
      if (props.shiftHeld) {
        // Shift 直线：轨迹退化为两点（起点→当前点），实时替换
        pts.length = 1;
        pts.push({ x, y });
      } else {
        const last = pts[pts.length - 1];
        if (Math.hypot(x - last.x, y - last.y) >= 3) pts.push({ x, y });
      }
    } else {
      applyDraftMove(draft, x, y);
    }
    maybeBegin();
    if (draftValid(draft)) scheduleRender();
    return;
  }
  if (editing) {
    if (dragMode === "move") {
      applyMove(editing, x, y);
    } else if (dragMode === "resize") {
      applyResize(editing, x, y, resizeIdx);
    }
    maybeBegin();
    scheduleRender();
  }
}

/** pen 整体移动基准（按下时的点序列快照，重算而非累加——防越拖越偏） */
let dragPenBase: { x: number; y: number }[] = [];
/** 直线/箭头整体移动基准（按下时的两端点快照，同 pen 语义） */
let dragEndBase: { sx: number; sy: number; ex: number; ey: number } | null = null;

/** 首个有效位移才入史（commit-begin 一次） */
function maybeBegin() {
  if (begun) return;
  begun = true;
  emit("commit-begin");
}

function onPointerUp() {
  if (dragMode === "erase") {
    // 橡皮擦收口：有删除则提交（begin 已发），无误触则静默
    if (erasing.size > 0) {
      emit("commit", props.elements.filter((e) => !erasing.has(e.id)));
    }
    finishDrag();
    return;
  }
  if (draft && draftValid(draft)) {
    // 自由高亮外框同步（r14 最佳拟合）：绘制过程只推 pts，外框 x/y/w/h
    // 未同步——命中判定/选中框/形状转换（free→rect/ellipse）全部依赖外框，
    // 提交前按轨迹点最小外接矩形写入
    if (draft.kind === "highlight" && draft.hlShape === "free") {
      syncRectFromPts(draft);
    }
    // 绘制完成：提交新列表 + 自动选中新元素（Snipaste 语义：画完即可调整）
    emit("commit", [...props.elements, draft]);
    emit("select", draft.id);
  }
  // 无效草稿（误触）：begin 未发则无事件；已发（如拖动过半又缩回）则补一次
  // 空提交——begin 快照与当前列表相同，撤销回到 begin 前，语义无损
  if (draft && !draftValid(draft) && begun) {
    emit("commit", props.elements);
  }
  if (editing) {
    const id = editing.id;
    const next = props.elements.map((el) => (el.id === id ? editing! : el));
    emit("commit", next);
  }
  finishDrag();
}

function onPointerCancel() {
  // 中断：丢弃草稿；调整中保留编辑态（下次按下重新从正式列表克隆）
  if (begun && draft) emit("commit", props.elements);
  finishDrag();
}

function finishDrag() {
  draft = null;
  editing = null;
  dragMode = "none";
  resizeIdx = -1;
  dragPenBase = [];
  dragEndBase = null;
  erasing.clear();
  begun = false;
}

// ---------- 双击：形状切虚线 / 文字重编辑（父组件裁决） ----------
function onDblClick(e: MouseEvent) {
  const { x, y } = toPhys(e as unknown as PointerEvent);
  const hit = hitAnnoEl(props.elements, x, y, undefined, canvasDispScale());
  if (hit) {
    // r15：命中元素（形状切虚线/文字重编辑）阻止冒泡——放大后双击文字
    // 重编辑不得复位缩放（未命中继续冒泡复位，设计行为保留）
    e.stopPropagation();
    emit("dbl-el", hit);
  }
  // 双击未命中元素 = 冒泡到根层复位缩放（onResultDblClick）——复位后显示
  // 比例变化，重绘使橡皮擦指示器反补偿生效（与纯滚轮缩放同根因）
  scheduleRender();
}

// ---------- 悬停光标反馈（命中控制点/元素时给 resize/move 提示） ----------
const cursor = ref("default");
function updateHoverCursor(e: PointerEvent) {
  const { x, y } = toPhys(e);
  lastPtr.x = x;
  lastPtr.y = y;
  if (props.tool === "eraser") {
    // 橡皮擦：系统光标隐藏（后端画空心圆指示器），移动即下发指示器位置
    eraserVisible = true;
    hoverCandidates = [];
    hoverIdx = 0;
    cursor.value = "none";
    scheduleRender();
    return;
  }
  // 重叠循环选择：更新悬停候选（顶层→底层），>1 时滚轮循环、光晕提示当前候选
  hoverCandidates = hitAnnoEls(props.elements, x, y, undefined, canvasDispScale());
  hoverIdx = 0;
  const hoverId = hoverCandidates.length > 1 ? hoverCandidates[hoverIdx].id : null;
  if (hoverId !== lastHoverId) {
    lastHoverId = hoverId;
    scheduleRender(); // 光晕状态变化才重绘（悬停移动不空转）
  }
  const sel = props.selectedId == null ? null : props.elements.find((el) => el.id === props.selectedId);
  if (sel) {
    let hi = hitHandle(sel, x, y, canvasDispScale());
    if (hi < 0) hi = hitShapeEdge(sel, x, y, canvasDispScale()); // 形状类边缘 resize 光标
    if (hi >= 0 && sel.kind !== "pen" && sel.hlShape !== "free") {
      // 直线/箭头端点手柄：move 光标（端点拖动），其余 8 向 resize
      cursor.value = sel.kind === "line" || sel.kind === "arrow" ? "move" : RESIZE_CURSORS[hi];
      return;
    }
    if (hitAnnoEl([sel], x, y, undefined, canvasDispScale(), false)) {
      cursor.value = "move";
      return;
    }
  }
  if (hoverCandidates.length > 0) {
    cursor.value = props.tool === "text" ? "text" : "pointer";
    return;
  }
  cursor.value = props.tool === "text" ? "text" : "crosshair";
}

/** 橡皮擦滚轮累计（D55）：触控板小增量累计到阈值才走一步（鼠标一个刻度一步）。 */
const eraserWheelAccum: EraserWheelAccum = { acc: 0 };
/** 滚轮（2026-10-06 手势矩阵终裁 + D55 橡皮擦滚轮调大小）：
 * 纯滚轮 = 平移 / Shift+滚轮 = 换轴平移 / Ctrl+滚轮 = 锚定缩放 /
 * Alt+滚轮 = 标注层循环选择（根层全局，画布/空白/工具栏处处一致）；
 * 橡皮擦工具激活时 **纯滚轮 / Alt+滚轮 = 半径调节**（D55 用户要求；8~96 步进 4，
 * 绝对大小不随视图缩放）——需本组件即时重绘指示圈故在此消费并阻止冒泡（防同时
 * 平移/缩放）；Shift+滚轮仍走换轴平移、Ctrl+滚轮仍走锚定缩放。非橡皮擦工具
 * 不拦截（冒泡根层统一处理）。 */
function onWheel(e: WheelEvent) {
  if (props.tool === "eraser" && !e.ctrlKey && !e.shiftKey) {
    const steps = eraserWheelSteps(e, eraserWheelAccum);
    if (steps !== 0) {
      const cur = props.stylePanel.eraserSize;
      const v = clampEraserSize(cur + steps * ERASER_WHEEL_STEP_UNITS);
      if (v !== cur) {
        emit("eraser-size", v);
        scheduleRender(); // 指示器半径立即反映（stylePanel 不在 watch 依赖内）
      }
    }
    e.preventDefault();
    e.stopPropagation(); // 橡皮擦半径：消费不冒泡（防既调半径又平移/缩放）
    return;
  }
  eraserWheelAccum.acc = 0; // 其它滚轮手势：清累计，避免下一次橡皮擦首步跳变
  // 其余手势（纯/Ctrl/Shift/非橡皮擦 Alt）：重绘 + 清悬停候选后冒泡根层
  // （2026-09-18 手势统一终裁：两指滑=平移、捻合/Ctrl+滚轮=锚定缩放；
  // 2026-10-06 增：Alt+滚轮图层循环由根层全局处理）——标注层不拦截。
  // r11：视图变更后立即重绘（rAF 在 Vue DOM 更新之后执行，读取到新显示比例）——
  // 橡皮擦指示器按显示比例反补偿绘制在位图里，不重绘则旧位图随 CSS
  // transform 一起缩放、屏幕大小漂移（用户反馈「滚轮时橡皮擦大小跟着
  // 图片变化」根因）。
  scheduleRender();
  if (hoverCandidates.length > 0) {
    hoverCandidates = [];
    hoverIdx = 0;
    if (lastHoverId !== null) {
      lastHoverId = null;
      scheduleRender();
    }
  }
}

/** 指针离开：清悬停候选与指示器（元素拖拽中 pointer capture 不触发此处）。
 * r11：橡皮擦指示器同步隐藏（用户反馈「溢出屏幕区域就消失」） */
function onPointerLeave() {
  eraserVisible = false;
  scheduleRender();
  if (dragMode !== "none") return;
  hoverCandidates = [];
  hoverIdx = 0;
  if (lastHoverId !== null) {
    lastHoverId = null;
    scheduleRender();
  }
}

const RESIZE_CURSORS = [
  "nwse-resize",
  "ns-resize",
  "nesw-resize",
  "ew-resize",
  "ew-resize",
  "nesw-resize",
  "ns-resize",
  "nwse-resize",
];

// 拖拽中光标跟模式走（覆盖 hover 结果）
const dragCursor = computed(() => {
  if (dragMode === "draw") return "crosshair";
  if (dragMode === "move") return "move";
  if (dragMode === "erase") return "none"; // 指示器由后端 UI 覆盖 Pass 画（本层 cursor:none）
  if (dragMode === "resize") return RESIZE_CURSORS[Math.max(0, resizeIdx)];
  return "";
});
</script>

<template>
  <div
    ref="captureEl"
    class="anno-canvas"
    :style="{ cursor: dragCursor || cursor }"
    @pointerdown="onPointerDown"
    @pointermove="onPointerMove"
    @wheel="onWheel"
    @pointerleave="onPointerLeave"
    @pointerup="onPointerUp"
    @pointercancel="onPointerCancel"
    @lostpointercapture="onPointerCancel"
    @dblclick="onDblClick"
  ></div>
</template>

<style scoped>
.anno-canvas {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  display: block;
  touch-action: none;
  user-select: none;
}
</style>
