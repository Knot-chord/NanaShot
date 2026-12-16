<script setup lang="ts">
/**
 * Overlay 窗口（常驻隐藏 + 快照背景层 + 选区交互）
 *
 * §B3 快照背景链：监听 `overlay-snapshot-ready`，全分辨率快照 <img> 铺满。
 *   会话重置：窗口常驻，每次唤起后端先发 `overlay-session-reset` 清旧选区/旧快照。
 * §B4 选区：矩形拖拽 + 整条边框/角拖动二次调整（无控制点位，Snipaste 同款）+
 *   整体移动 + 蒙版挖洞 + 物理像素尺寸标签 + 选区工具条（✓ 确认 / ✕ 重选）。
 *   坐标全在 WebView css 空间运算，展示/上报按 窗口物理尺寸÷视口 线性换算
 *   （混合 DPI 下虚拟桌面为统一物理坐标系，POC P0-DPI-1 实证零误差）。
 *
 * 完成态过渡（v12.4 §四 截图界面布局）：✓ 确认后**焦点屏区域**背景开始虚化
 *   （blur 20px+加深），选区裁剪为成品图，从选区位置平滑过渡到**选区屏中心**
 *   合适大小（大选区缩至 ≤60% 屏，小选区保持原大），圆角+大阴影突出。
 *   完成态窗口**不收缩**（2026-08-31 定稿，对齐 Snipaste/Win11 全屏定格语义）：
 *   窗口常驻并集，蒙版/虚化全程只作用于**唤起时焦点屏**，副屏保持清晰快照
 *   零跳变——历史「收缩让出副屏」让副屏从压暗快照跳变真实桌面（用户反馈：
 *   确认时闪一下是闪副屏的画面）；✕ 返回唤醒层重选，Esc / 右键退出会话。
 *   标注工具按计划阶段 D 重做（用户裁定：现阶段 UI 与实现均不达标，到 D 阶段再做），
 *   完成态保持纯净预览，不摆空壳。
 *
 * 提示胶囊按焦点屏居中（后端随快照事件下发焦点屏矩形），不落在别的屏。
 * 退出交互（零钩子终局：2026-08-31 去钩子化 + 2026-09-01 键盘钩移除）：
 *   本窗口为可激活窗口持有焦点——页面直收 Esc / Shift / 右键（contextmenu =
 *   退出）/ 失焦（= 退出，Snipaste 语义）；全局仅剩 RegisterHotKey 唤起热键。
 *
 * 快照背景即 INV 主链路映射产物（阶段 C3 已接入，逐屏分派：HDR 屏块
 * INV/PureSdr、SDR 屏块直通）。HDR 屏真 HDR 显示由下层原生 HDR 层
 * （hdr_layer.rs D3D11 HDR10）直出——前端 PQ canvas 路径已退役。
 */
import { computed, onMounted, onUnmounted, reactive, ref, watch } from "vue";
import type { Ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { useDisplayPlan } from "./display/useDisplayPlan";
import { flog } from "../flog";
import AnnotateCanvas from "./annotate/AnnotateCanvas.vue";
import {
  SHAPE_KINDS,
  type AnnoEl,
} from "./annotate/model";
import { ANNO_FONT_STACK, type CaretRect } from "./annotate/render";
import StylePanel from "./annotate/StylePanel.vue";
import TextPop from "./annotate/TextPop.vue";
import Toolbar from "./annotate/Toolbar.vue";
import PartialBar from "./annotate/PartialBar.vue";
import TopBar, { type CaptureMode } from "./components/TopBar.vue";
import InvPanel from "./components/InvPanel.vue";
import NoticeHost from "../components/NoticeHost.vue";
import { notify, setNoticeReady } from "../notice";
import { Motion, CHROME_WAKE } from "../motion";
import { useAnnoCore } from "./annotate/useAnnoCore";
import { usePartialMapping } from "./annotate/usePartialMapping";
import { partialMappingAllowed, useStage4, type MappingChoice } from "./annotate/useStage4";
import { useTextAnnotate } from "./annotate/useTextAnnotate";
import { useAnnoStyle, type AnnoColorCtl, type SampleResult } from "./annotate/useAnnoStyle";
import { useHdrProbe } from "./env/useHdrProbe";
import { subscribeWindowEvent } from "./env/windowEvents";
import { useViewportGeom } from "./env/useViewportGeom";
import { makeScreenUi } from "./env/screenUi";
import { useSelection } from "./capture/useSelection";
import { useResultView } from "./session/useResultView";
import { useHotkeys } from "./session/useHotkeys";
import { useSessionFlow } from "./session/useSessionFlow";

// #0 顶部功能条逻辑已随 S8 迁入 components/TopBar.vue（MODES/SHAPES/ShapeIcon/
// shapeMenuOpen/selectMode/pickShape/toggleShapeMenu/onDocClick）；CaptureMode
// 类型由 TopBar 导出经 import 引用。TOPBAR_TOP_GAP/topBarStyle 留顶层——
// topBarStyle 依赖 anchorScreenUi（env 域逐屏帧），按 §3.3
// 组件依赖注入纪律由装配层算好经 Props 传入。

/** 功能条贴顶留白（css px）：功能条不紧贴屏幕物理第 0 行——顶边（1px 边框 +
 * 圆角）压在屏幕最顶边会被显示器顶边/边框 overscan 切住（用户反馈：顶部工具栏
 * 超出屏幕、被切看不到）。留一小段悬浮间距，对齐 Win+Shift+S 工具栏「贴顶但
 * 不顶死」的观感。 */
const TOPBAR_TOP_GAP = 8;

/** 功能条定位：焦点屏内水平居中、贴顶留白（对齐 Win+Shift+S 工具栏——用户明示
 * 参考系统工具栏贴顶效果）。焦点屏无效（快照未达）回退窗口水平居中。top 用
 * max(0)+GAP：焦点屏在并集上方（负坐标副屏）时贴屏顶=窗口外被裁，钳到视口顶
 * 再留白，功能条恒完整可见不被顶边切。**锚工作区顶（落点屏帧，穿透带
 * 根治）**：任务栏在顶部时全屏顶 = 穿透带（点击穿透 → 失焦退出），功能条
 * 落带即中招；任务栏在底部时工作区顶 = 全屏顶，零变化。 */
const topBarStyle = computed(() => {
  // 逐屏帧（D39/D40 统一）：落点屏逻辑坐标布局 → 帧 place 到 CSS；
  // 逻辑留白 8 经帧换算（TV scale=1 → 4 CSS/8 物理，与主屏 8 逻辑一致）。
  const ui = anchorScreenUi();
  if (!ui) {
    // 契约：顶栏只在「层就绪 + 布局就绪」后挂载，就绪即意味着屏数据在位、
    // 锚定屏可解析（resolveAnchorMon 在 monitors 非空时必然命中）。走到这里是
    // 契约被打破，属于**缺陷**——必须大声报错，而不是悄悄渲染到并集中心。
    flog("[topbar] 契约违反：布局已就绪但锚定屏解析失败（不是正常路径）", "error");
    return { left: "0", top: "0", visibility: "hidden" as const };
  }
  const lw = ui.logicalWork;
  const barTop = Math.max(0, ui.cssWork.y) + ui.size(TOPBAR_TOP_GAP).h;
  const center = ui.place({ x: lw.x + lw.w / 2, y: 0, w: 0, h: 0 });
  return {
    left: `${center.x.toFixed(1)}px`,
    top: `${barTop.toFixed(1)}px`,
    transform: `translateX(-50%) scale(${ui.cssScale.x})`,
    transformOrigin: "top center",
  };
});

interface SnapshotPayload {
  /** 虚拟桌面尺寸与并集原点（物理像素） */
  w: number;
  h: number;
  vx: number;
  vy: number;
  /** 捕获同步段 / 编码异步段耗时（ms），诊断用 */
  capMs: number;
  encodeMs: number;
  /** 焦点屏矩形（并集物理坐标）：提示胶囊按此屏居中；全零回退虚拟桌面中心 */
  focusMonX: number;
  focusMonY: number;
  focusMonW: number;
  focusMonH: number;
  /** 光标屏矩形（并集物理坐标）：焦点屏无效（全零）时提示胶囊回退链第二级 */
  cursorMonX: number;
  cursorMonY: number;
  cursorMonW: number;
  cursorMonH: number;
  /** 本次会话捕获模式：region=框选就绪 / fullscreen=直接自动完成 / window=窗口高亮 */
  mode: string;
  /** 本次会话区域形状（唤起时后端重置为 rect，此处为初始值） */
  shape: string;
  /** 各显示器物理矩形 + 逐屏缩放比（批④混合 DPI UI 补偿）+ 屏级 HDR 标志
   * （原生 HDR 层路线：sdrMonitorViews 逐 SDR 屏垫 JPEG，HDR 屏区域零像素
   * 透出下层原生 HDR 层真 HDR 直出） */
  monitors: {
    x: number;
    y: number;
    w: number;
    h: number;
    scale: number;
    hdr: boolean;
    /** 工作区矩形（并集坐标，扣除任务栏，后端 work_rect）：贴屏边 UI 锚
     * 工作区而非全屏（穿透带根治，见 workRectOf/anchorWorkCss） */
    wx: number;
    wy: number;
    ww: number;
    wh: number;
  }[];
  /** 统一显示管线**期望**标志（2026-09-06 语义修正）：true = 统一层开关开
   * + scRGB 就绪（**全环境**，含纯 SDR 桌面），期望 hdr_layer 承载显示。
   * ⚠ 期望≠已建成：真实 ready 由独立事件 hdr-layer-ready 通知。前端据此设
   * hdrExpected（决定隐藏 SDR 垫底），hdrLayerReady 必须等 ready 事件（杜绝
   * 盲目信任 → 黑屏/透明）。false = 统一层开关关闭，走 JPEG 垫底（非降级）。 */
  hdrExpected: boolean;
  /** 窗口设备像素比（后端 scale_factor，已弃用 2026-09-02 错位根治）：
   * 后端 scale_factor 与 Chromium RasterizationScale 可能不一致，用它直算
   * 视口正是错位根因——本层不再使用，视口以 innerWidth/devicePixelRatio
   * 为唯一权威（resize 事件同步 + geomAligned 门控） */
  dpr: number;
}


// ---------- 环境/几何域装配（S1 拆解·god-file 拆解计划）：env/ composable
// 顶层解构同名（批B 范式）= 全部消费点/模板零改动 ----------
const {
  phys, snapOrigin, focusMon, cursorMon, monitors, shrinkMon, winOrigin, winPhys,
  viewport, syncViewport, layoutReady, monitorsSeen,
  screenUiOf, screenUiAt, anchorScreenUi, scaleX, scaleY, resolveAnchorMon,
} = useViewportGeom();
/** 落点屏 UI 帧 = 唯一逐屏来源（D39/D40；与顶部功能条/工具栏/提示层同源）。
 * 2026-12-05 用户裁定：成品图与选区工具条落唤醒屏；帧由 useViewportGeom
 * 的 anchorScreenUi 提供（resolveAnchorMon 落点屏 → 屏 rect/work/scale）。 */
const anchorUi = computed(() => anchorScreenUi());

const { hdrExpected, hdrLayerReady, hdrPlaceActive, hdrDoneGeom, evaluateHdr, startHdrReadyWait, clearHdrReadyWait } =
  useHdrProbe({ showToast });

/** AnnotateCanvas 每帧下发预览真相源 shown + 选中/悬停 id → 转后端 compose 渲染
 * （hdr_anno_place 恒 true·Canvas 2D 已退役）。
 * 2.2-d：selectedId/hoverId 供后端在 UI 覆盖 Pass 垫画选中/悬停高亮光晕。
 * 2.2(e)：dispScale = 画布显示比例（compose UI 覆盖 Pass 线宽反补偿）。
 * 2.3：caret = 文字输入光标（后端 UI 覆盖层闪烁竖线·500ms toggle）。
 * 2.5：eraser = 橡皮擦指示器（后端 UI 覆盖层空心圆环·Canvas 迁入）。 */
function onAnnoPlace(
  els: AnnoEl[],
  selectedId: number | null,
  hoverId: number | null,
  dispScale: number,
  caret: CaretRect | null,
  eraser: { x: number; y: number; radius: number } | null
) {
  invoke("hdr_anno_place", { els, selectedId, hoverId, dispScale, caret, eraser }).catch(
    (e) => flog(`[overlay] ✗ hdr_anno_place 失败: ${e}`)
  );
}
// 完成态虚化层（blur-bg/blurSrc）已退役（2026-09-04 阶段 1）：虚化属压暗
// 族，与压暗一并移除——阶段 2 按显示矩阵分屏回归（SDR 屏限区 SVG 遮罩，
// HDR 屏走 hdr_layer 内容衰减 set_dim，方案见计划）；后端 blur_data 字段
// 仍在快照事件中下发，前端不再引用。
/** 快照位图实例（快照事件到达时后台预解码缓存）：确认瞬间 canvas 直绘零等待——
 * 任意形状确认「卡」的感知根治之一：确认即反馈（快照直绘）→ 无损 PNG 精修
 * 后台替换（2026-08-31，原神「先反馈后精修」流式思想迁移） */

// r7 统一浅色亚克力：r5b/r6 的「材料感知明暗自适应」（lumaMap 亮度采样 +
// .dark 白色高不透明变体）退役——用户裁定自适应切换效果不好（暗底 0.94 白
// 观感≈纯白底，亮底 0.28 米白又看不清），改为恒浅色亚克力（0.78 白 + 强模糊
// + 深墨图标，明暗背景皆可读，tokens 见 global.css）。

// ---------- capture 域装配（S2 拆解·god-file 拆解计划）：useSelection（选区状态
// + 指针交互 + free 多边形）+ 内部组合 useHdrGeomSync（hdr_layer 几何联动）。
// 顶层解构同名（批B 范式）= 全部消费点/模板零改动。装配层状态（无自然域主）
// 前置声明于本装配之前：captureMode（§3.2 留顶层）/ confirmed+phase（S6 收编）——
// 声明前置为纯搬移（ref 初始化零副作用）。resultZoom/resultPan 已迁 useResultView
// （S4）——useSelection 的平移/缩放经晚绑定包装传入（见下方 ctx）。
/** 当前会话捕获模式：region=框选 / window=窗口高亮 / fullscreen=自动完成。
 * 完成态忽略切换（对齐 Win11：切模式=重新截图，Esc 退出重新唤起）。 */
const captureMode = ref<CaptureMode>("region");
/** 会话状态懒绑定盒子（S7 状态归属定稿；**第 3 步：只读**）：`stage` 是唯一可写
 * 状态，confirmed/phase 是它的派生视图——盒子只提供 getter，任何模块都不能再
 * 直接写会话状态（要迁移阶段请走 useSessionFlow 的 enterStage / 各意图入口）。 */
const confirmedBox = {
  get value(): boolean {
    return sessionFlow.confirmed.value;
  },
} as Ref<boolean>;
const phaseBox = {
  get value(): "edit" | "placing" | "done" {
    return sessionFlow.phase.value;
  },
} as Ref<"edit" | "placing" | "done">;
const {
  sel, dragState, dragOrigin, shiftHeld, altActive, onKeyAltChange,
  freeClosed, freePathBuf, computeFreePath, physW, physH, rootCursor, lastPtr,
  selPhysRect, freeCropPolyline,
  onPointerDown, onPointerMove, onPointerUp, onPointerCancel,
  applyDrawMove, applyResizeMove,
  resetFreeBounds,
  hdrRadius, flushHdrDim, scheduleHdrMove, flushHdrMove,
} = useSelection({
  scaleX, scaleY, winOrigin, viewport,
  captureMode, confirmed: confirmedBox, phase: phaseBox,
  // 反向依赖晚绑定（S6）：sessionFlow 装配在本装配之后——箭头闭包惰性求值
  // （首次调用在窗口点击确认事件回调·装配完成后）
  confirmSelection: (shape) => sessionFlow.confirmSelection(shape),
  // 反向依赖晚绑定（S6/迁移期）：模式/形状切换按会话阶段表决策
  stageNow: () => sessionFlow.currentStage(),
  // 反向依赖晚绑定（S7：mode/shape 事件随域迁入本域引入）——箭头闭包惰性求值
  resetToEdit: (s) => resetToEdit(s),
  enterFullscreenAuto: () => enterFullscreenAuto(),
  // 反向依赖晚绑定（S4）：resultView 声明在本装配之后——resultPan/resultZoom
  // 为读写 Ref（完成态拖拽平移写 .value），用 computed get/set 双向转发；
  // resultTarget/panBy 函数箭头包装（惰性求值·首次访问在事件回调）
  resultPan: computed({
    get: () => resultView.resultPan.value,
    set: (v) => {
      resultView.resultPan.value = v;
    },
  }),
  resultZoom: computed({
    get: () => resultView.resultZoom.value,
    set: (v) => {
      resultView.resultZoom.value = v;
    },
  }),
  resultTarget: () => resultView.resultTarget(),
  panBy: (dx, dy) => resultView.panBy(dx, dy),
  hdrLayerReady, hdrPlaceActive, hdrDoneGeom,
});
/** TopBar 形状 prop（S8）：sel.shape 经 computed 转发保持响应性（组件收值） */
const topbarShape = computed(() => sel.shape);
// ---------- 完成态（确认后过渡：选区 → 焦点屏中心成品图 + 背景虚化，v12.4 §四） ----------
/** 完成态成品图元素（WAAPI 过渡动画目标） */
const resultWrapEl = ref<HTMLElement | null>(null);
/** 完成态快照直绘垫底画布（PNG 精修到达前选区内容立即可见，见 drawQuickToCanvas） */


// ---------- D 标注核心编排（批B 归位：状态/D 事件/样式读写/会话生命周期 →
// annotate/useAnnoCore；顶层解构同名装配，模板与显示管线零改动。装配须在
// annoPhys 声明之后——ctx.phys 传引用） ----------

/** 成品图物理尺寸（标注坐标空间基准）：确认时从选区物理矩形记录，PNG 精修
 * 解码后以实际位图尺寸精修（窗口重抓 PNG 与选区矩形可能有亚像素差异，
 * 以最终渲染图为准——导出合成必须与预览同空间） */
const annoPhys = reactive({ w: 0, h: 0 });
/** 完成态预览亮度增强已退役（r8 删 boost 链）：r6 的 brightness(1.6) 烘焙是在
 * 后端正确 tonemap（内容识别 + INV/PureSdr）之上再放大，中高亮度 clip 过曝
 * （用户反馈「hdr 部分在标注界面过曝」）。显示链统一：后端 tonemap → sRGB 原图
 * ——HDR 屏上 DWM 按 SDR 白点合成（SDR 预览），SDR 屏直接显示映射后图，
 * 两屏同一源、预览与导出一致。 */

// ---------- D 标注核心编排装配（批B 归位） ----------
const annoCore = useAnnoCore({ phys: annoPhys, resultWrapEl });
const {
  annoEls,
  selectedId,
  annoTool,
  annoStyle,
  stylePanelOpen,
  annoHistory,
  historyVer,
  canUndo,
  canRedo,
  onCommitBegin,
  onCommit,
  onSelect,
  deleteSelected: deleteAnnoSelected,
  onUndo,
  onRedo,
  onToolSelect,
  styleKind,
  setStyle,
  onStylePatch,
  currentToolStyle,
  onEraserSize,
  stepEraserSize,
  toggleDashed,
  annoCanvasDispScale,
  reset: resetAnno,
  resetSession: resetAnnoSession,
} = annoCore;
/** 完成态成品图 <img>（标注马赛克采样底层图 + 导出合成共用） */
const resultImgEl = ref<HTMLImageElement | null>(null);
/** 保存/复制反馈由统一 NoticeHost 承载。 */
/** 阶段3 提示条（新方案 7.4）：保存成功后显示「截图区域包含：A、B」——
 * 区域应用列表随 save_capture 结果返回（后端矩形相交识别）；点击弹白/黑
 * 选择面板（invPanelOpen），非模态常驻（用户可继续标注），会话重置清空 */
const regionApps = ref<string[]>([]);
const invPanelOpen = ref(false);
// ---------- 阶段4 决策编排（批B 归位：纯状态+决策 → annotate/useStage4；
// 显示管线编排留本文件——顶层解构同名装配，模板与调用方零改动） ----------
const stage4 = useStage4();

const {
  mappingChoice, initialKind, kindPath, viewIntent, currentOverrideScreens,
  screenResolve, perScreenMapping, isCrossScreen, crossPartialActive, setScreenResolve,
  setScreenMapping, setPlanScreens,
} = stage4;

// 消费端唯一真相（R2.2）：显示模式/映射档/亮度/逐屏项一律读后端 plan，前端不再推导。
const { plan: displayPlan, refresh: refreshDisplayPlan, reset: resetDisplayPlan } =
  useDisplayPlan();
/** 当前显示模式（H1）：**唯一来源 = plan.view**。前端不再持有权威 viewMode——
 *  用户显式选择只写 `viewIntent` 作为意图传给后端 plan；默认由 plan 按落点屏
 *  支持集给出（06 §1/§2：HDR 落点屏默认 HDR、SDR 落点屏仅 SDR；内容来源屏/
 *  内容类型不参与默认视图）。plan 未就绪时回落 SDR（控件按 plan 未就绪禁用）。 */
const viewMode = computed<"hdr" | "sdr">(() => displayPlan.value?.view ?? "sdr");
/** L2 内容类型（识别结果；名单强制时由后端给出强制值） */
const contentHdrL2 = computed(() => initialKind.value !== "" && initialKind.value !== "pureSdr");
/** H4 降噪：`[plan] 意图 …` 每次刷新都打一行 JSON，默认不打（结论行 `[plan] {...}` 保留）。
 *  排查意图时在控制台执行 `localStorage.NLS_PLAN_LOG = "1"` 后重开窗口；读不到视作关闭。 */
const PLAN_LOG_ON = (() => {
  try {
    return localStorage.getItem("NLS_PLAN_LOG") === "1";
  } catch {
    return false;
  }
})();
async function syncDisplayPlan() {
  if (!initialKind.value) return;
  // 视图意图只来自用户显式选择（viewIntent；null = 未选 → plan 按落点屏支持集
  // 给默认，06 §1/§2）。前端不再把本地默认/当前 viewMode 当意图（H1）。
  const r = selPhysRect();
  // 映射意图也交给 plan（06：意图变化即重算）——这样 plan 的 target 始终是最新的。
  // 事实（日志取证）：**单屏菜单写 `mappingChoice`**，逐屏 `perScreenMapping` 仅跨屏使用。
  // 故单屏必须读 `mappingChoice`；先前优先读逐屏档导致意图恒为旧值（D7 真因）。
  const tier = mappingChoice.value;
  const mapIntent = tier === "no-map" ? "none" : tier === "partial" ? "partial" : "all";
  // 屏编号已统一为 Windows 显示器编号（06 §5.6；H3/H8：删除阅读序编号源），
  // perScreenMapping 的键与 plan 同源。逐屏意图仍按**屏幕原点**（mon_x, mon_y）
  // 传——原点是与编号无关的几何唯一键，后端按原点映射到 Windows 编号。
  const toPlanMap = (c: string) =>
    c === "no-map" ? "none" : c === "partial" ? "partial" : "all";
  // 逐屏意图按**屏幕原点**（mon_x, mon_y）传：不再依赖编号，也不再用旧 plan 反查。
  // 只有跨屏才发逐屏意图；单屏必须为空，否则 perScreenMapping 的初始值
  // 会覆盖全局档（实测 map=none 但 screens=[[0,0,"all"]] → 永远映射）。
  const screenIntent: Array<[number, number, "all" | "none" | "partial"]> =
    screenResolve.value.length <= 1
      ? []
      : screenResolve.value
          .filter((s) => s.hdr)
    .map((s) => {
      const c = perScreenMapping.value[s.num];
      return c ? ([s.mon_x, s.mon_y, toPlanMap(c)] as [number, number, "all" | "none" | "partial"]) : null;
    })
    .filter((x): x is [number, number, "all" | "none" | "partial"] => x != null);
  if (PLAN_LOG_ON) {
    flog(
      `[plan] 意图 map=${mapIntent} screens=${JSON.stringify(screenIntent)}` +
        ` 前端逐屏=${JSON.stringify(perScreenMapping.value)}`
    );
  }
  const p = await refreshDisplayPlan(contentHdrL2.value, {
    // 用户显式选择才作为意图；未选 = null，由 plan 给默认（落点屏支持集）。
    view: viewIntent.value,
    mapping: mapIntent,
    screenMapping: screenIntent,
    // region 只把选区覆盖屏纳入 plan.screens；支持集/默认视图/亮度另由 landing
    // 在全体显示器中解析（06 §1/§2：只看落点屏，与来源/覆盖屏无关）。
    region: [r.x, r.y, r.x + r.w, r.y + r.h],
    // 落点屏 = 唤醒时鼠标(光标)所在屏（06 §5；D38：焦点窗口不参与，无焦点回退）。
    // focusMon 为唤醒时后端定格下发的落点屏（历史字段名），不是选区中心。
    landing: focusMon.valid
      ? [focusMon.x, focusMon.y, focusMon.x + focusMon.w, focusMon.y + focusMon.h]
      : null,
    // 最终域由保存链按真实最终合成帧重算；这里显式传 null（意图必填）
    finalHdr: null,
  });
  if (p) {
    // R2.3d：把逐屏结论交给 stage4，映射覆盖不再自行推导。
    // D6：矩形原点/屏能力一并搬入——覆盖统一由 plan.screens 映射成逐屏列表。
    setPlanScreens(
      p.screens.map((s) => ({
        num: s.num,
        hdr: s.hdr,
        mapping: s.mapping,
        target: s.target,
        monX: s.rectUnionLocal[0],
        monY: s.rectUnionLocal[1],
      }))
    );
    // R3-B1/H1：**显示域唯一输入 = plan.view**（viewMode 即它的派生，前端不再写权威）。
    void invoke("hdr_set_sdr_preview", { on: p.view === "sdr" }).catch(() => {});
    flog(`[plan] ${JSON.stringify(p)}`);
  }
}
watch([initialKind, viewIntent], syncDisplayPlan, { flush: "post" });

// 首次确认进入完成态：plan 就绪后必须**立即按 plan 渲染一次**，
// 否则只有绿框没有图（首次渲染曾被守卫跳过，要切一次映射才出来）。
watch(
  [hdrPlaceActive],
  async ([place]) => {
    // confirmed 在其后声明：只在回调体内读取（延迟求值），不放进 watch 源。
    if (!place || !confirmed.value) return;
    if (!displayPlan.value) await syncDisplayPlan();
    await renderByPlan();
  },
  { flush: "post" }
);

// 映射/逐屏映射变化 → D5（删除优先）：唯一渲染入口 renderByPlan——旧的
// `reRenderPreview(...)` 直调已删，渲染只此一处；顺序仍是**先重算 plan，再渲染**
//（不可反，否则用旧 target 渲染 = 「闪一下又回来」）。
// 首次确认时 plan 尚未建立 → 先拉一次让入口的守卫放行。
watch(
  [mappingChoice, perScreenMapping],
  async () => {
    if (!initialKind.value) return;
    if (!displayPlan.value) await syncDisplayPlan();
    await renderByPlan();
  },
  { deep: true, flush: "post" }
);
/** HDR 预览激活（hdr_layer 纹理显示中）：hdrPlaceActive 且视图未切到 SDR 预览。
 * 兼作样式面板亮度行的**可调**轴（2026-10-29 用户裁定）：可见轴另按内容来源
 * （由 plan 的屏支持派生）——SDR 预览下亮度行置灰可见而非隐藏。 */
const hdrPreviewActive = computed(() => hdrPlaceActive.value && viewMode.value === "hdr");

/** 落点屏 HDR 可用性（F1）：只读 plan 的落点字段 `landingSupports`（后端唯一来源）。
 *  `plan.screens` 只含与选区相交的覆盖屏，落点屏可能不在其中 → 不得再本地查找/回退。 */
const hdrAvailable = computed(() =>
  displayPlan.value ? displayPlan.value.landingSupports.includes("hdr") : false
);
/** 映射是否可调：从 plan 的覆盖屏能力派生（E4：映射按选区覆盖屏，与落点屏可用性
 *  不同源，保持不变）；plan 未就绪=false（不放行旧矩阵） */
const mappingAvailable = computed(() =>
  displayPlan.value ? displayPlan.value.screens.some((s) => s.supports.includes("hdr")) : false
);
/** 跨屏工具栏逐屏选择器数据（2026-10-25）：num=显示编号（屏幕1/2 标签）、
 * mappable=逐屏映射可调性。**按 06：映射档是一个档，不按屏拆权限**，故恒 true
 * （此前"SDR 屏无 HDR 显示能力→置灰"是实现自加的规则，不在逻辑里，已去除）、
 * choice=当前逐屏处理方式。仅 isCrossScreen 时渲染。
 * ★ 2026-10-28 口径修正（用户裁定）：置灰只听**屏幕能力**（s.hdr），不听内容判定结果
 * （s.kind = 判定管线给的「该屏块内容是 HDR 还是纯 SDR」）。旧实现用 s.kind 置灰 →
 * HDR 屏上截到纯 SDR 内容时该屏选择器变灰，用户看到「我的 HDR 屏没被识别出来」。
 * 内容判定只决定**默认选中哪一项**（setScreenResolve 初始化），不决定能不能调。 */
const toolbarScreens = computed(() =>
  screenResolve.value.map((s) => ({
    num: s.num,
    // 06：映射档只对 HDR 屏段有意义（SDR 屏段不可能含 HDR 内容）→ SDR 行置灰。
    mappable: !!s.hdr,
    choice: (perScreenMapping.value[s.num] ?? "map-all") as MappingChoice,
  }))
);
/** 部分映射可用（B2 唯一判定源）：窗口模式禁用/拒绝，工具栏与事件守卫同读
 *  `partialMappingAllowed`（useStage4），不再各自判断 captureMode。 */
const partialAllowed = computed(() => partialMappingAllowed(captureMode.value));
/** 跨屏部分映射按钮可用（2026-10-25 裁定5③）：至少一屏是 HDR 屏（两屏都是 SDR 屏 →
 * 置灰）且部分映射当前可用（非窗口模式，与单屏 partialAllowed 同口径）。与逐屏
 * 选择器同口径（s.hdr，不看内容判定 kind）。 */
const crossPartialEnabled = computed(
  () =>
    // 2026-11-29 修正：去掉「唤醒屏 HDR」门控——跨屏选区中心落在 SDR 侧时，
    // 覆盖屏里有 HDR 仍会被置灰（与默认预览同一类低级错误）。判据只看
    // 覆盖屏（toolbarScreens.some(mappable) 即 s.hdr）且部分映射窗口模式禁用。
    toolbarScreens.value.some((s) => s.mappable) && partialAllowed.value
);
/** 可用性/默认视图口径（H1，2026-12-15 用户裁定 → 06 §1/§2）：支持集与默认视图
 *  只看落点屏 L1（plan.landingSupports / plan.view）；内容来源屏与内容类型（L2）
 *  不参与默认视图（L2 只决定默认映射档）。视图按钮/HDR 菜单项只读 plan；
 *  plan 未就绪时 hdrAvailable/mappingAvailable 恒 false（H2）。映射可用性仍按
 *  选区覆盖屏（E4 裁定，未改）。不支持 → 置灰（2026-10-25 裁定：隐藏改置灰）。 */

/** 显示源统一仲裁（方案 1.6）：「最新提交者显示，代次失配丢弃」。所有投图
 * 入口提交时 ++displayGen 取代次；异步链落地前自检失配即丢弃——根治链 B
 * （确认装载链晚到覆盖 partial 混合图）。previewGen 已退役（决议单轨化
 * 2026-10-13）：reRenderPreview 落地前自检 dgen 失配即丢弃，不再建 blob URL，
 * 与 displayGen 单一令牌分工收口。 */
let displayGen = 0;
// ---------- 部分映射编排（批B 归位：状态/视觉/框选/历史/完成 →
// annotate/usePartialMapping；显示管线经 ctx 注入——顶层解构同名装配） ----------
const partial = usePartialMapping({
  selPhysRect,
  // 反向依赖晚绑定（S4）：resultView 声明在本装配之后——箭头闭包惰性求值
  // （首次访问在事件回调·装配完成后），无 use-before-declaration 风险
  getResultSrc: () => resultView.resultSrc.value,
  claimDisplayGen: () => ++displayGen,
  isDisplayGenCurrent: (g: number) => g === displayGen,
  commitResult: (src: string, gen: number) => resultView.commitResult(src, gen),
  showToast,
  shiftHeld: () => shiftHeld.value,
  getOverrideScreens: () => currentOverrideScreens(),
  // 门控退役后（2.5）显示真源恒 = 后端 hdr_layer；未走 HDR 放置路径时
  // 不适用 → 走原 PNG 投图兜底（零回归）。
  remapPartial: async (shapes, overrideScreens) => {
    if (!hdrPlaceActive.value) return null;
    const r = selPhysRect();
    // D6 契约统一（2026-12-13）：部分映射与保存/复制同口径——只发逐屏列表
    // （`{mapped,partial}`，单屏即长度 1）+ shapes；不再有整帧布尔参数。
    return await invoke<boolean>("hdr_result_partial", {
      x: r.x,
      y: r.y,
      w: r.w,
      h: r.h,
      shapes,
      overrideScreens,
    }).catch((e) => {
      flog(`[overlay] 部分映射显示层混合渲染失败: ${String(e)}`, "warn");
      return false;
    });
  },
  // 跨屏部分映射绘制裁剪（2026-10-25 裁定5②；2026-11-08 Bug2 根因修正）：混合 HDR+SDR
  // 跨屏时返回 HDR **能力屏**块并集包围盒（annoPhys 相对选区原点）；单屏 / 两屏都有
  // HDR 能力 / 都 SDR → null（不裁剪）。monitors 矩形与 selPhysRect 同为并集物理空间，
  // 按 num 匹配屏。★ 过滤必须按屏幕能力 s.hdr（对齐 2026-10-28 口径裁定），不得用
  // 内容判定 s.kind——旧实现用 kind 导致 SDR 屏在 Windows 设置切 HDR 后（屏块内容
  // 判定仍 pureSdr）可绘制区不跟随新 HDR 屏，「改到 HDR 的屏依旧框选不过去」。
  getPartialClipRect: () => {
    if (!isCrossScreen.value) return null;
    const hdrScreens = screenResolve.value.filter((s) => s.hdr);
    if (hdrScreens.length === 0 || hdrScreens.length === screenResolve.value.length) return null;
    const sel = selPhysRect();
    let minX = Infinity,
      minY = Infinity,
      maxX = -Infinity,
      maxY = -Infinity;
    for (const s of hdrScreens) {
      // 屏矩形按**屏幕原点**取（与 plan 的 `rectUnionLocal` 同口径）；`num` 只是
      // 「屏幕N」标签，不参与几何换算（H3 / R3-B2）。
      const m = monitors.value.find((mm) => mm.x === s.mon_x && mm.y === s.mon_y);
      if (!m) continue;
      const ix = Math.max(m.x, sel.x);
      const iy = Math.max(m.y, sel.y);
      const ix2 = Math.min(m.x + m.w, sel.x + sel.w);
      const iy2 = Math.min(m.y + m.h, sel.y + sel.h);
      if (ix2 <= ix || iy2 <= iy) continue;
      minX = Math.min(minX, ix);
      minY = Math.min(minY, iy);
      maxX = Math.max(maxX, ix2);
      maxY = Math.max(maxY, iy2);
    }
    if (minX === Infinity) return null;
    return { x: minX - sel.x, y: minY - sel.y, w: maxX - minX, h: maxY - minY };
  },
  // 跨屏部分映射「完成」收口（2026-11-08 判据2）：点完成后按已提交区域实际
  // 波及调整逐屏 partial 模式（反向依赖晚绑定 S6：sessionFlow 装配在本装配之后，
  // 箭头惰性求值首次调用在完成事件回调·装配完成后）。
  onPartialCommitted: () => sessionFlow.finalizePartialCoverage(),
});
const {
  partialActive,
  partialTool,
  partialMode,
  partialShapes,
  partialHist,
  partialRedo,
  setPartialVisualEl,
  onPartialPointerDown,
  onPartialPointerMove,
  onPartialPointerUp,
  onPartialShiftChange,
  deletePartialSelected,
  onPartialUndo,
  onPartialRedo,
  partialShapesArg,
  onPartialFinish: partialFinishRaw,
} = partial;
/** 显示代次盒子（S4）：useResultView 的 commitResult 经此读顶层 displayGen
 * 当前值（失配判定），claimDisplayGen 自增取号——两包装语义与顶层直接
 * 读/++ 完全等价。 */
const displayGenBox = {
  get value(): number {
    return displayGen;
  },
  set value(v: number) {
    displayGen = v;
  },
};
const resultView = useResultView({
  scaleX, scaleY, winOrigin, snapOrigin, viewport, phys,
  screenUi: () => anchorScreenUi(),
  hdrPlaceActive, hdrDoneGeom,
  confirmed: confirmedBox, phase: phaseBox,
  sel, scheduleHdrMove, flushHdrMove, altActive,
  annoEls, selectedId, annoTool, stepEraserSize,
  partialActive,
  displayGenBox, claimDisplayGen: () => ++displayGen,
  
  annoPhys,
  partialPrevSrc: () => partial.prevSrc(),
});
const {
  resultSrc, resultZoom, resultPan,
  commitResult, preloadAndSetResultSrc,
  resultTarget, resultStyle,
  onWheel, onToolbarWheel, onResultDblClick,
  annoToolbarStyle, partialBarStyle, annoToolbarPos,
} = resultView;

/** 提示底边距：贴着标注工具栏上方 8px（按实际位置/缩放算，避免高 DPI 重合）。 */
/** 布局就绪上报（纯观测）：把前端"几何+屏数据就绪"告诉后端就绪聚合，
 *  这样 `[ready] ★ ALL READY` 能真正代表三方齐备。不参与任何功能判断。
 *  上报的是**当前**是否精确（双向）——后端要的是"此刻能不能按正确缩放布局"；
 *  "曾经就绪"是窗口级事实，只用于 chrome 挂载（见模板 layoutLatched）。 */
watch(
  layoutReady,
  (v) => {
    void invoke("overlay_layout_ready", { ready: v }).catch(() => {});
  },
  { immediate: true }
);
// 取证（2026-12-07）：顶栏挂载与窗口显示若错开，观感就是"压暗先出、顶栏后蹦"
// 感知口径：日志时间点是"代码做完"，不是"用户看到"。这里在 overlay-shown 之后
// 等两帧 rAF 再报，代表页面**实际绘制**的时刻（仍不含 DWM/显示扫描滞后）。
/** 窗口已显示（每次唤起置真）：chrome 等它到位后再挂载，入场动画才会被看见。 */
const windowRevealed = ref(false);
/** 会话正在收口：chrome 走正常退场动画（否则 instant-hide 直接消失）。 */
const closing = ref(false);
subscribeWindowEvent("overlay-closing", () => {
  closing.value = true;
  windowRevealed.value = false;
});
subscribeWindowEvent("overlay-session-reset", () => {
  closing.value = false;
  // 新会话：先收回（instant-hide，不播退场；此刻窗口仍在屏外），待 shown 再入场
  windowRevealed.value = false;
});
// 原生层"首帧已上屏"事件（后端在帧延迟等待对象回调后发出）：
// 顶栏入场与压暗渐入都以它为起点——两边同源，不靠任何固定等待。
subscribeWindowEvent("hdr-layer-shown", () => {
  windowRevealed.value = true;
  flog("[chrome] 顶栏入场（原生首帧上屏事件）");
});
subscribeWindowEvent("overlay-shown", () => {
  const t0 = performance.now();
  requestAnimationFrame(() => {
    requestAnimationFrame(() => {
      flog(`[paint] 首帧已绘制（overlay-shown 后 ${(performance.now() - t0).toFixed(1)}ms）`);
    });
  });
});
watch(
  () => windowRevealed.value,
  (v) => {
    if (v) flog("[chrome] 顶栏入场（首帧之后）");
  }
);
watch(monitorsSeen, (v) => {
  if (v) flog("[chrome] 顶栏挂载（屏数据已到）");
});

/** 提示层/区域条逐屏定位（D39/D40）：统一消费落点屏帧 + 工具栏逻辑位。
 *  锚点 = 工具栏逻辑顶（partialActive 时按已上移后的顶）− 8 逻辑；水平 =
 *  工具栏逻辑中心；输出 CSS 锚点 + 帧 scale + 逻辑 max-width（元素内排版单位）。 */
const noticePlacement = computed(() => {
  if (!layoutReady.value) return null;
  const tp = annoToolbarPos();
  const ui = tp.frame;
  const lg = tp.logical;
  if (!ui || !lg) return null;
  const barTopL = lg.top - (partialActive.value ? 44 + 8 : 0);
  const anchor = ui.place({ x: lg.left, y: barTopL - 8, w: 0, h: 0 });
  return {
    left: anchor.x,
    top: anchor.y,
    scale: ui.cssScale.x,
    maxWidth: Math.min(420, Math.max(0, ui.logicalWork.w * 0.52)),
  };
});
/** 区域应用提示条（RegionBar/InvPanel）：锚定落点屏工作区右下、工具栏上方
 *  （右缘 −16 逻辑；底边 = 工具栏逻辑顶 −8 逻辑 = 工作区底 −72 逻辑），与
 *  工具栏/提示条同源；展开面板复用同一锚点（向左上生长）。 */
const regionPlacement = computed(() => {
  if (!layoutReady.value) return null;
  const tp = annoToolbarPos();
  const ui = tp.frame;
  const lg = tp.logical;
  if (!ui || !lg) return null;
  const lw = ui.logicalWork;
  const barTopL = lg.top - (partialActive.value ? 44 + 8 : 0);
  const anchor = ui.place({ x: lw.x + lw.w - 16, y: barTopL - 8, w: 0, h: 0 });
  return {
    left: anchor.x,
    top: anchor.y,
    scale: ui.cssScale.x,
    maxWidth: Math.min(720, Math.max(0, lw.w - 32)),
    maxHeight: Math.min(400, Math.max(0, lw.h * 0.5)),
  };
});
/** 样式面板与工具栏共用同一个落点屏帧（不再按 css 坐标二次反查屏）。 */
const toolbarFrame = computed(() => annoToolbarPos().frame);
/** 部分映射完成包装（方案 1.6）：uPM 内部提交时 claimDisplayGen 已作废在途
 * 确认装载链（链 B）与在途预览重渲染（落地时 displayGen 失配丢弃）——单一
 * 代次令牌，无借道。 */
async function onPartialFinish() {
  await partialFinishRaw();
  // 取证（2026-10-13 用户反馈「部分映射完成画面完全没变」）：投图后回读
  // <img> 实际加载态——complete=false/尺寸旧 = 换图未生效（渲染层）；尺寸
  // = 选区物理 = 混合图已上屏（则无变化归因于显示源/画面语义）
  const img = resultImgEl.value;
  if (img) {
    // 第二层（2026-10-13 二轮反馈「依旧不行」）：加载态已证换图成功，加
    // 视觉命中取证——display/rect/elementFromPoint（用户视线中心命中的真实
    // 元素）。命中非 img（v-show 假/父容器几何错/被盖）→ 显示源问题实锤。
    const cs = getComputedStyle(img);
    const r = img.getBoundingClientRect();
    const wrap = resultWrapEl.value;
    const wr = wrap ? wrap.getBoundingClientRect() : null;
    const hit = r.width > 0 && r.height > 0
      ? document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)
      : null;
    flog(
      `[stage4] 部分映射 img 取证: complete=${img.complete} natural=${img.naturalWidth}x${img.naturalHeight} ` +
        `display=${cs.display} vis=${cs.visibility} rect=${Math.round(r.left)},${Math.round(r.top)} ${Math.round(r.width)}x${Math.round(r.height)} ` +
        `wrap=${wr ? `${Math.round(wr.left)},${Math.round(wr.top)} ${Math.round(wr.width)}x${Math.round(wr.height)}` : "null"} ` +
        `hit=${hit === img ? "img" : hit ? `${hit.tagName}.${hit.className}`.slice(0, 40) : "null"} ` +
        `viewMode=${viewMode.value} hdrPlaceActive=${hdrPlaceActive.value}`
    );
  }
}
/** 阶段4 用户覆盖保护：region_resolve 在完成动画期异步返回——返回前用户已
 * 改处理方式/强制类型时置真，异步结果不再覆盖用户选择（竞态根治） */
let stage4Dirty = false;
/** 阶段4 用户覆盖标志盒子（S6）：useSessionFlow 经此读写顶层 stage4Dirty
 * （let 非响应式，getter/setter 转发——顶层其余消费点保持 stage4Dirty 零改动） */
const stage4DirtyBox = {
  get value(): boolean {
    return stage4Dirty;
  },
  set value(v: boolean) {
    stage4Dirty = v;
  },
};
/** 完成态过渡动画（WAAPI 显式关键帧驱动，取代 rAF×2+CSS transition）：
 * 旧方案切 phase="done" 依赖「浏览器已绘制起点帧」——确认瞬间主线程被 WIC
 * 编码 + base64 传输占用，WebView2 帧调度繁忙时两次 rAF 可能同帧触发，CSS
 * transition 无起点 → 成品图从默认位置飞入（概率性错位，用户反馈）。显式
 * from/to 关键帧的起点由值定义、与渲染历史无关：任何调度下都从选区位置
 * 平滑插值到目标位。resetToEdit 时取消防残留。 */
let resultAnim: Animation | null = null;

/** 完成态动画世代令牌（问题②根因2·竞态根治）：HDR 完成动画是 setTimeout tick 链
 * （无 WAAPI 句柄可 cancel）——动画进行中切模式/重确认时，resetToEdit 只 cancel 了
 * SDR 的 resultAnim，旧 tick 链 pending 末拍仍会重发 hdr_stage_annotate（重新模糊）
 * + phase="done"（覆盖编辑态）→「虚化不消失，所有组合都有概率」。每次进入完成动画
 * 与 resetToEdit 递增**会话代际**（sessionEpoch）；tick/then/onfinish 每拍凭号自检，
 * 旧链自然失效（无需持有句柄，从底层根治时序依赖）。
 * 2026-12-09 第 4 步：顶层 placeAnimGen 已删除——它与 hdrEpoch 本是同一个号，
 * 合并为 `sessionEpoch`（见 session/sessionEpoch.ts），不再有第二个世代来源。 */

/** 完成态过渡动画句柄盒子（S3）：useSessionFlow 经此读写顶层 resultAnim
 * （let 非响应式，getter/setter 转发——顶层其余消费点保持 resultAnim 零改动） */
const resultAnimBox = {
  get value(): Animation | null {
    return resultAnim;
  },
  set value(v: Animation | null) {
    resultAnim = v;
  },
};

/** 亮度增强烘焙已退役（r8 删 boost 链，见上方退役注释）——成品图统一显示
 * 后端 tonemap 结果，无任何屏相关提亮。 */

/** 全屏 PQ 快照垫底已退役（2026-09-04 换思路）：HDR 屏唤起界面由下层原生
 * HDR 层（hdr_layer.rs D3D11 HDR10，POC 两轮验收）直出真 HDR——WebView2
 * canvas PQ 路径探针全过但窗口合成输出仍 SDR（实机验收「无任何改善」），
 * 不再作为显示路径；后端 get_pq_snapshot 命令与暂存链已同步移除。 */

/** 完成态选区 PQ 直出预览已退役（2026-09-04 换思路）：完成态统一走 SDR
 * 成品图（标注态需稳定 WYSIWYG 对齐的 DOM img）；WebView2 canvas PQ 路径
 * 实机验收「无任何改善」，不再作为显示路径；后端 crop_region_pq 命令已同步移除。 */

/** 全局捏合/ctrl+滚轮守卫（2026-09-18 触控板方案分层梳理·全局守卫层）：
 * 宿主层 tauri.conf.json overlay 窗 zoomHotkeysEnabled:true 解锁 WebView2
 * IsPinchZoomEnabled（wry 0.55 webview2/mod.rs L593 绑定）后，触控板捏合
 * 手势才会以 ctrlKey=true 的 wheel 事件投递到页面（Chromium 捏合→ctrl+wheel
 * 转换，业界标准见 Excalidraw handleWheel）；但同一开关也放开了浏览器级
 * 页面缩放（整页视觉 zoom，会破坏坐标映射）——本守卫在 window **capture**
 * 阶段无条件 preventDefault 挡掉浏览器默认缩放（capture 先于任何元素
 * handler，不受 topbar @wheel.stop 阻泡影响；preventDefault 不阻止事件继续
 * 派发到各组件的自定义缩放逻辑 onWheel/AnnotateCanvas）。 */
function onWinWheelCapture(e: WheelEvent) {
  if (e.ctrlKey) e.preventDefault();
}

/** D56①：中键拖拽平移的默认行为抑制——阻止浏览器中键自动滚动/中键粘贴等
 * （文本输入框内保留系统粘贴）。平移本身由 useSelection 的根 pointerdown 接管。 */
function onOverlayMouseDown(e: MouseEvent) {
  if (e.button !== 1) return;
  const t = e.target instanceof Element ? e.target : null;
  if (t?.closest("input, textarea, [contenteditable='true']")) return;
  e.preventDefault();
}
function onOverlayAuxClick(e: MouseEvent) {
  if (e.button === 1) e.preventDefault();
}

/** 形状同步生效（顶部功能条下拉经广播下发——用户裁定：形状在唤起后、框选
 * 前于顶部功能条选定，工具条不放形状入口）：**任何切换 = 全新开始**
 * （用户裁定：不做边界盒转换——任意形状切矩形/圆形保留外接矩形无意义，
 * 切形状即清空选区等新轨迹，与唤起初始态一致）。本函数已迁入 capture/useSelection
 * （S2 拆解），此处经顶层解构同名装配（L582 装配块）。 */

// ---------- 阶段4 处理方式/视图切换/部分映射（定稿 10.2~10.4） ----------

/** 阶段4 状态复位（回编辑态/重确认/会话重置共用——新截图 = 重新决议，
 * 用户覆盖仅本次会话有效）：处理方式回初始、视图回 HDR 预览（stage4.reset）、
 * 部分映射全清、在途预览代次作废、预留旧源释放（partial.reset）。不动
 * resultSrc（显示源由 resetToEdit/setResultSrc 管）。 */
function resetStage4() {
  stage4Dirty = false;
  stage4.reset();
  partial.reset();
  // H2：会话/阶段复位即作废 plan（不得把上一场结论当作"已就绪"继续用于
  // 可用性/渲染）；未就绪期间 hdrAvailable/mappingAvailable 恒 false（首帧禁交互）。
  resetDisplayPlan();
}

// （Bug A 诊断点已于 2026-10-27 移除：实机验证整体几何子像素级对齐，用户确认错位不再复现。）

/** 视图切换（定稿 10.4）：只切显示源，内容不重新映射（后端纹理/映射 PNG
 * 均已有）；标注不动（标记存储中性——前端 Canvas 层独立于图片源）。
 * 2026-10-19 解锁：部分映射完成态 HDR 预览不禁用（预览模式与映射方式正交
 * ——HDR 预览 = raw 原始域直出，部分映射是 SDR 域语义，两者独立）。 */
function onViewChange(m: "hdr" | "sdr") {
  if (m === viewMode.value) return;
  // 可用性 = plan.landingSupports 含 hdr（F1：落点屏支持集，后端唯一来源）。
  // 落点屏无 HDR 能力 → 菜单项已 disabled，此处兜底拦程序化误调。
  if (m === "hdr" && !hdrAvailable.value) {
    flog("[stage4] HDR 预览请求被拒（落点屏无 HDR 显示能力）");
    return;
  }
  // H1：只写**用户意图**（viewIntent），实际视图由后端 plan 计算后经 plan.view
  // 派生（viewMode）；前端不维护第二份权威视图状态。
  viewIntent.value = m;
  flog(`[stage4] 视图切换 → ${m === "hdr" ? "HDR 预览" : "SDR 预览"}`);
  // D5（删除优先）：切档 = 视图变化 → 唯一渲染入口。renderByPlan 内按当前意图
  // 重算 plan（view=viewIntent）再由 plan.screens[].target 重烘合成——
  // 只改开关不换源会「切 SDR 仍过曝」，故必须重渲（与改映射同一条路）。
  void renderByPlan();
}

// Bug B（2026-10-17）：显示模式 → 后端 SDR 预览同步。切 SDR 预览需后端强制成品图
// 整片采 result_sdr(tonemap)——2.2-c 迁移后 <img> 恒隐藏，旧「显 img 映射 PNG」通路
// 已断（切 SDR 无反应）。on=viewMode==='sdr'。
// 门控修正（2026-10-25·跨屏改映射无反应根治）：旧「仅第二行(hdrSelectable)下发、
// 第一/三行靠 InSdrRegion 按屏采 SDR」的前提在 compose 管线(2.2e·Anno.x=2)迁移后
// **失效**——compose 路径整片采 slot5=Tex_Final，base 由 CPU 侧按 sdr_preview 选源
// (raw↔result_sdr)，InSdrRegion 逐屏采样被整个绕过（hdr_layer.rs recompose base_tex）。
// 旧实现只在下第二行(hdrSelectable)；当时存在的「跨屏含 HDR 段但 hdrSelectable=false
// （被显示环境否决）」状态下不下发，sdr_preview 恒 false → compose base 恒 raw →
// 改映射更新的 t3(result_sdr) 进不了 base → 预览对改映射零反应（实机取证：remap
// 纹理已就位但画面不变）。改按 mapping 下发：选区全在 SDR 屏(mapping=false)仍不
// 下发保直通零回归；mapping=true 时 on=viewMode==="sdr"，使 base=result_sdr，
// 改映射即时可见（E4 裁定 2026-10-30：屏幕维下 mapping 与 hdrSelectable 已同值，
// 上述不下发状态不再存在；2026-11-08 拆源后两者不再同值——本门控仍只按 mapping
// 下发，行为不变：唤醒屏 SDR 但选区含 HDR 屏时 mapping=true，SDR 预览基照常切换）。



// ---------- 文字标注编排（批A 归位：草稿/测量/确认/取消整迁 useTextAnnotate；
// 弹层 DOM 生命周期归 TextPop，样式面板 UI 归 StylePanel） ----------
const textAnno = useTextAnnotate({
  els: annoEls,
  textStyle: () => annoStyle.value.text,
  history: annoHistory,
  historyVer,
  selectedId,
  dispScale: annoCanvasDispScale,
  // 反向依赖晚绑定（S6）：sessionFlow 装配在本装配之后——箭头闭包惰性求值
  // （首次调用在文字输入事件回调·装配完成后）
  armBlurExempt: (ms: number) => sessionFlow.armBlurExempt(ms),
});
const {
  textDraft,
  textInputStyle,
  onTextInput,
  onTextCompositionEnd,
  onTextKeydown,
  openTextInput,
  onRootPointerdown,
  onTextAt,
  draftTextEl,
  caretRect,
} = textAnno;

// ---------- 颜色选择编排（定稿 13.3 → useAnnoStyle：单一 currentColor 状态源，
// 色盘/Hex-RGB/预设/取色器四路联动；写逻辑经 applyPatch → setStyle 唯一入口） ----------

/** 取色器后端采样包装（1.5 sample_color 命令：入参 = 模式 + 选区原点 + 图像
 * 像素坐标 + 部分映射 shapes；映射参数后端自持于映射缓存，不随命令传参）。
 * x/y = 选区相对物理坐标（annoPhys 空间）；失败返回 null（取色状态机退出）。 */
async function sampleAnnoColor(x: number, y: number): Promise<SampleResult | null> {
  try {
    const r = selPhysRect();
    return await invoke<SampleResult>("sample_color", {
      mode: captureMode.value,
      selX: r.x,
      selY: r.y,
      x,
      y,
      shapes: partialShapesArg(),
    });
  } catch (e) {
    flog(`[anno-style] ⚠ sample_color 调用失败：${String(e).slice(0, 200)}`);
    showToast("取色失败", "error");
    return null;
  }
}

const annoColor = useAnnoStyle({
  styleSet: annoStyle,
  els: annoEls,
  selectedId,
  kind: () => styleKind.value,
  applyPatch: (p, m) => setStyle(p, m),
  history: annoHistory,
  historyVer,
  physSize: () => ({ w: annoPhys.w, h: annoPhys.h }),
  isHdrPreview: () => hdrPreviewActive.value,
  sampleColor: sampleAnnoColor,
  screenUiAt: (cssX, cssY) => screenUiAt(cssX, cssY),
  pickRect: () => {
    const el = resultWrapEl.value;
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { left: r.left, top: r.top, width: r.width, height: r.height };
  },
  // CSS 视口坐标 → 屏幕物理坐标（与 HDR 层 rect 同口径：并集窗口原点 + 缩放）
  toScreenPhys: (cssX, cssY) => ({
    x: Math.round(cssX * scaleX.value + winOrigin.x),
    y: Math.round(cssY * scaleY.value + winOrigin.y),
  }),
  // 取色器原生胶囊（R2）：后端 SDF 绘制胶囊底/边框/阴影/HDR 色块
  pickCap: (rect, chip) => {
    void invoke("hdr_pick_cap", {
      rect: rect ? [rect.x, rect.y, rect.w, rect.h] : null,
      chip: chip ?? null,
    }).catch(() => {});
  },
});

/** StylePanel 颜色控制（值解包：模板直接 color.xxx） */
const colorCtl = computed<AnnoColorCtl>(() => ({
  currentColor: annoColor.currentColor.value,
  presetActive: annoColor.presetActive,
  pickPreset: annoColor.pickPreset,
  customOpen: annoColor.customOpen.value,
  openCustom: annoColor.openCustom,
  hue: annoColor.hue.value,
  sat: annoColor.sat.value,
  val: annoColor.val.value,
  svColor: annoColor.svColor.value,
  svDown: annoColor.svDown,
  svMove: annoColor.svMove,
  svUp: annoColor.svUp,
  hueDown: annoColor.hueDown,
  hueMove: annoColor.hueMove,
  hueUp: annoColor.hueUp,
  hexText: annoColor.hexText.value,
  onHexText: annoColor.onHexText,
  applyHexText: annoColor.applyHexText,
  picking: annoColor.picking.value,
  // 点取色器进入（2026-10-20 改设计）：先收回样式面板（无遮挡），图内
  // 单击定色后由 onPickDown 包装弹回面板
  startPick: () => {
    stylePanelOpen.value = false;
    annoColor.startPick();
  },
}));

// ---------- 会话流程域装配（S6 拆解·god-file 拆解计划）：useSessionFlow
// （确认触发/保存/复制/设置窗打开/退出——#7 流程 + #8 流程 + #10 + #2）。
// 顶层解构同名（批B 范式）= 全部消费点/模板/事件注册零改动。装配在
// useSelection/useStage4/usePartialMapping/useResultView/
// useTextAnnotate/useAnnoStyle 之后（依赖产物全部在前，零晚绑定）；反向
// 依赖（useSelection ctx 的 confirmSelection / useTextAnnotate ctx 的
// armBlurExempt）已在上方晚绑定箭头包装。
const sessionFlow = useSessionFlow({
  scaleX, scaleY, winOrigin, snapOrigin, phys, viewport,
  focusMon, cursorMon, shrinkMon, monitors,
  hdrLayerReady, hdrPlaceActive, hdrDoneGeom,
  captureMode,
  sel, selPhysRect, freeCropPolyline,
  flushHdrDim, hdrRadius, resetFreeBounds, freeClosed, freePathBuf,
  annoPhys, annoEls, resetAnno, textDraft,
  resultWrapEl, resultImgEl, resultSrc, resultZoom, resultPan,
  commitResult, preloadAndSetResultSrc, resultTarget,
  mappingChoice, initialKind, kindPath, displayPlan,
  partialActive, partialShapes, partialShapesArg,
  crossPartialActive, screenResolve, perScreenMapping, setScreenResolve,
  setScreenMapping,
  partialEnter: (preserve?: boolean) => partial.enter(preserve),
  // 三裁实机修正 v2 终版（2026-11-09）：改走其他映射再改回 → 已提交区域按
  // 操作屏边界裁剪替换（新表由会话层算好传入，见 useSessionFlow.cropReturnedScreenAreas）
  partialEnterReplaceAreas: (next) => partial.enterReplaceAreas(next),
  partialExit: () => partial.exit(),
  resetStage4, renderByPlan,
  stage4DirtyBox,
  displayGenBox, resultAnimBox,
  showToast, regionApps, invPanelOpen,
});
const {
  onSelToolbarConfirm, openSettings, enterFullscreenAuto,
  dismiss, cancelToAwake, onContextMenu,
  resetToEdit, onMappingChange, onScreenMappingChange, onPartialCancel,
  onSave, onCopy, onSettings, reRenderPreview,
  confirmed, phase, morphing, busy,
} = sessionFlow;

/** D5（删除优先）：映射/视图变化的**唯一**渲染触发入口。
 * 判据（07 §3.8）：同一动作只允许一条渲染路——`useSessionFlow` 不再自行拼覆盖/
 * 视图去渲染，会话层的切映射/切视域/部分映射提交退出/设置变更全部经本入口。
 * 顺序：先按完整意图（contentHdr/view/mapping/screenMapping/region/landing）
 * 重算 plan，再按 plan.screens[].target 重烘合成；顺序不可反，否则用旧 target
 * 渲染（「闪一下又回来」的根源）。
 * 会话未确认（成品图还没落定）→ 不渲染；plan 未建立（新会话复位后）→ 先重算
 * （initialKind/决议未回则本次不渲染），不再复用上一场 plan。
 * 函数声明（提升）以便上方 watch 装配时直接传引用。 */
async function renderByPlan() {
  if (!confirmed.value) return;
  await syncDisplayPlan();
  const p = displayPlan.value;
  if (!p) return;
  // D6 契约统一（2026-12-13）：后端 `hdr_result_remap` 只收逐屏列表，单屏即
  // 长度 1——不再按 `screens.length` 分叉成布尔/数组两条入参路径。
  // mapped 仍取 plan.target（M 生效只看 L3=SDR），逐屏列表只换形状不换判定。
  void reRenderPreview(
    p.screens.map((s) => ({
      mon_x: s.rectUnionLocal[0],
      mon_y: s.rectUnionLocal[1],
      mapped: s.target === "mapped",
    }))
  );
}

// ---------- 键盘域装配（S5 拆解·god-file 拆解计划）：useHotkeys（全局
// keydown/keyup 处理 + Shift 即时重算）。顶层解构同名（批B 范式）= 事件注册
// （addEventListener/removeEventListener 留顶层待 S7）零改动。装配在
// useSelection/usePartialMapping/useTextAnnotate/useAnnoStyle
// 之后（依赖产物全部在前，零晚绑定）。
useHotkeys({
  shiftHeld, sel, dragState, dragOrigin, lastPtr,
  applyDrawMove, applyResizeMove, onKeyAltChange,
  confirmed: confirmedBox,
  dismiss: () => dismiss(),
  // Enter = 确认（2026-12-09 用户要求）：会话域按模式派发到唯一确认入口
  onConfirmKey: () => void sessionFlow.confirmKey(),
  textDraftVisible: () => textDraft.visible,
  colorPicking: () => colorCtl.value.picking,
  cancelPick: () => annoColor.cancelPick(),
  onPartialShiftChange: () => onPartialShiftChange(),
  // Delete 键删除通道（2026-11-08 用户要求：点击高亮对象可按 Delete 删）：
  // 标定选择期删部分映射区域，否则删选中标注元素（无选中各自 no-op）
  partialActive: () => partialActive.value,
  deletePartialSelected: () => deletePartialSelected(),
  deleteAnnoSelected: () => deleteAnnoSelected(),
  stylePanelOpen,
});

/** 取色层点击（fb-picker：单点定色；模板 anno-pick-layer 绑定）。
 * 2026-10-20 改设计：图内单击定色即退出取色——退出后样式面板重新弹出
 * （onPickDown 内同步置 picking=false 再异步采样，此处同步判定即可）；
 * 图外单击忽略（保持取色模式），面板保持收回 */
function onPickDown(e: PointerEvent) {
  const wasPicking = colorCtl.value.picking;
  void annoColor.onPickDown(e);
  if (wasPicking && !annoColor.picking.value) {
    stylePanelOpen.value = true;
  }
}

/** 取色层指针移动（fb-picker：实时预览采样——useAnnoStyle 内 50ms 节流 +
 * 在途跳过） */
function onPickMove(e: PointerEvent) {
  void annoColor.onPickMove(e);
}

/** 取色实时预览浮层数据（值解包：模板直接 picker.xxx） */
const pickerCtl = computed(() => ({
  prev: annoColor.pickPrev.value,
  pt: annoColor.pickPt.value,
  cap: annoColor.pickCapCss.value,
  /** true = 胶囊底/边框/阴影/色块全由后端原生绘制，DOM 只留文字 */
  native: annoColor.pickNative.value,
}));

/** 浮层定位：胶囊盒由取色状态机统一给出（与下发给后端的矩形同一份几何，
 *  DOM 文字与原生胶囊像素对齐；越界翻转已在 pickCapCss 内完成） */
const pickPreviewStyle = computed(() => {
  const cap = pickerCtl.value.cap;
  if (!cap) return { display: "none" };
  return {
    left: `${cap.left}px`,
    top: `${cap.top}px`,
    // 逐屏帧输出：元素本身按逻辑 CSS 排版，transform 缩放由鼠标所在屏帧给出
    transform: `scale(${cap.scale})`,
    transformOrigin: "top left",
  };
});

/** 原生胶囊：DOM 文字盒渲染后量真实尺寸回传给取色状态机（宽度贴合内容，
 *  后端按同一矩形画胶囊底/色块；固定宽会在文字右侧留空白） */
const pickEl = ref<HTMLElement | null>(null);
watch(
  () => [pickerCtl.value.prev, pickerCtl.value.pt, colorCtl.value.picking] as const,
  () => {
    const el = pickEl.value;
    if (!el) return;
    // 布局逻辑尺寸（transform 前）——与屏幕无关的设计尺寸；缩放由帧负责。
    annoColor.setPickCapSize(el.offsetWidth, el.offsetHeight);
  },
  { flush: "post" }
);


/** 双击元素：形状组切虚线（标注核心 toggleDashed）/ 文字重编辑（useTextAnnotate
 * openTextInput）——跨核心/文字两簇的父组件编排，AnnotateCanvas 转发 */
function onDblEl(el: AnnoEl) {
  if (SHAPE_KINDS.includes(el.kind)) {
    toggleDashed(el);
  } else if (el.kind === "text") {
    openTextInput(el.x + el.w / 2, el.y + el.h / 2, el.id, el.text ?? "");
  }
}


function showToast(msg: string, severity: "info" | "error" = "info", code?: string) {
  notify({
    severity,
    message: msg,
    code,
    durationMs: severity === "error" ? 7000 : 3000,
    actions:
      severity === "error"
        ? [{ label: "打开日志", run: () => void invoke("open_logs_dir").catch(() => {}) }]
        : undefined,
  });
}

/** 提示条弹白/黑选择面板的确认动作：后端 inv_add_exe 原子读-改-写（冲突拦截
 * 返回 Err），成功后从提示条列表移除该应用（列表空则面板一并收起） */
async function invAdd(kind: "white" | "black", exe: string) {
  try {
    await invoke("inv_add_exe", { kind, exe });
    showToast(kind === "white" ? `已加入白名单：${exe}` : `已加入黑名单：${exe}`);
    regionApps.value = regionApps.value.filter((a) => a !== exe);
    if (!regionApps.value.length) invPanelOpen.value = false;
  } catch (e) {
    showToast("操作失败", "error");
  }
}

/** hdr_layer ready 等待超时族（startHdrReadyWait/clearHdrReadyWait/
 * notifyHdrLayerFailed）已随域迁入 env/useHdrProbe（S7）——与 hdr-layer-
 * ready/unavailable 监听同域自持；顶层经解构同名消费（snapshot-ready 启动
 * 等待 / session-reset 取消等待）。
 *
 * 全局错误观测（崩溃现场留痕）：WebView 渲染进程崩溃无法自捕，但 JS 层
 * 未捕获异常/未处理拒绝先打日志——复现后先看日志归因，不做玄学修复 */
function onGlobalError(e: ErrorEvent) {
  flog(`[overlay] 未捕获错误: ${String(e.error ?? e.message)}`, "error");
}
function onUnhandledRejection(e: PromiseRejectionEvent) {
  flog(`[overlay] 未处理 Promise 拒绝: ${String(e.reason)}`, "error");
}

/** 选区工具条：选区下方居中（贴底时翻到选区上方；上下都放不下——跨屏全屏
 * 选区占满整个视口——则放选区内垂直居中），并**整体钳制在视口内**：任意形状
 * 能贴屏幕边缘绘制（矩形/椭圆框选不会贴边，任意形状可以），边界盒贴边时
 * 工具条中心随之贴边，translateX(-50%) 后半个工具条跑到屏外（用户反馈：
 * 对勾/取消容易消失，应该是跑到屏幕外面了，尤其是任意形状的时候） */
const TOOLBAR_W = 78; // 2×30px 按钮 + gap 6 + padding 10 + 边框 2
const TOOLBAR_H = 42;
/** 屏数据未就绪时的安全兜底帧：把整个视口当一屏（逻辑=CSS，scale=windowScale）
 *  ——仅避免 NaN/契约报错，不参与正常布局。 */
function viewportFallbackUi() {
  const ws = { x: Math.max(0.01, scaleX.value), y: Math.max(0.01, scaleY.value) };
  const screen = {
    x: winOrigin.x,
    y: winOrigin.y,
    w: viewport.w * ws.x,
    h: viewport.h * ws.y,
  };
  return makeScreenUi({
    screen,
    work: screen,
    scale: ws.x,
    windowOrigin: { x: winOrigin.x, y: winOrigin.y },
    windowScale: ws,
  });
}
/** 选区所在屏的逐屏帧（2026-12-05 用户裁定：选区工具条归属选区所在屏——
 *  跨屏取与选区相交面积最大的屏；中心命中优先；再回退落点屏/视口帧）。 */
const selectionUi = computed(() => {
  const selPhys = {
    x: sel.x * scaleX.value + winOrigin.x,
    y: sel.y * scaleY.value + winOrigin.y,
    w: sel.w * scaleX.value,
    h: sel.h * scaleY.value,
  };
  let m: { x: number; y: number; w: number; h: number } | null = resolveAnchorMon();
  const ms = monitors.value;
  if (ms.length > 0 && selPhys.w > 0 && selPhys.h > 0) {
    const cx = selPhys.x + selPhys.w / 2;
    const cy = selPhys.y + selPhys.h / 2;
    const hit = ms.find(
      (mm) => cx >= mm.x && cx < mm.x + mm.w && cy >= mm.y && cy < mm.y + mm.h
    );
    let bestArea = 0;
    let bestM: (typeof ms)[number] | null = null;
    for (const mm of ms) {
      const ix = Math.max(
        0,
        Math.min(selPhys.x + selPhys.w, mm.x + mm.w) - Math.max(selPhys.x, mm.x)
      );
      const iy = Math.max(
        0,
        Math.min(selPhys.y + selPhys.h, mm.y + mm.h) - Math.max(selPhys.y, mm.y)
      );
      const area = ix * iy;
      if (area > bestArea) {
        bestArea = area;
        bestM = mm;
      }
    }
    m = hit ?? bestM ?? m;
  }
  const hitMon = m
    ? ms.find((mm) => mm.x === m.x && mm.y === m.y && mm.w === m.w && mm.h === m.h)
    : undefined;
  if (hitMon) return screenUiOf(hitMon);
  return (
    screenUiAt(sel.x + sel.w / 2, sel.y + sel.h / 2) ??
    anchorScreenUi() ??
    viewportFallbackUi()
  );
});
const toolbarStyle = computed(() => {
  // 选区所在屏的逐屏帧：布局全在该屏逻辑坐标（TOOLBAR_W/H 与 10/4/12 留白
  // 均为逻辑 px），再由帧 place 到 CSS、帧 cssScale 缩放。
  const ui = selectionUi.value;
  const lw = ui.logicalWork;
  const selL = ui.toLogical({ x: sel.x, y: sel.y, w: sel.w, h: sel.h });
  // 顶部功能条带（我们自己的 chrome）：工具条任何落点都不得进入该带，
  // 否则大选区"翻到上方"时会压在顶栏上、✓/✕ 点不到（用户反馈）。
  // 带高 = 顶栏上间距 + 栏高 44 + 8 呼吸，与 topBarStyle 同源（均逻辑 px）。
  const topBandBottom = lw.y + (TOPBAR_TOP_GAP + 44 + 8);
  const below = selL.y + selL.h + TOOLBAR_H + 10 <= lw.y + lw.h;
  const above = selL.y >= topBandBottom + TOOLBAR_H + 4;
  let topL: number;
  if (below) topL = selL.y + selL.h + 10;
  else if (above) topL = selL.y - TOOLBAR_H - 4;
  else {
    // 全屏/贴边选区：上下都放不下时，放到选区内部靠底边——贴着两屏交界也行，
    // 但不能"没有"（用户反馈：选另一屏全屏时 ✓ 不见了）。
    // 之前这里是居中，落点被 topFloor 顶到顶栏带里、被顶栏遮住。
    topL = selL.y + selL.h - TOOLBAR_H - 12;
  }
  // 归属屏工作区逻辑矩形内钳制：半宽/半高兜底（极端小屏时居中而非出屏）
  const halfW = Math.min(TOOLBAR_W / 2, lw.w / 2);
  const halfH = Math.min(TOOLBAR_H / 2, lw.h / 2);
  const leftL = Math.min(
    Math.max(selL.x + selL.w / 2, lw.x + halfW),
    lw.x + lw.w - halfW
  );
  // 最终落点再钳一次：即便 below 分支算出的位置低于带底，也不允许回到带内；
  // 极端小屏（带底 + 半高 > 屏底）时只能贴着带底，保证可点优先于居中。
  const topFloor = Math.max(lw.y + halfH, Math.min(topBandBottom, lw.y + lw.h - halfH));
  const topC = Math.min(Math.max(topL, topFloor), lw.y + lw.h - halfH);
  const p = ui.place({ x: leftL, y: topC, w: 0, h: 0 });
  return {
    left: `${p.x}px`,
    top: `${p.y}px`,
    transform: `translateX(-50%) scale(${ui.cssScale.x})`,
    transformOrigin: "top center",
  };
});
/** 选区尺寸标签（逻辑布局：选区所在屏帧；钳制用该屏工作区逻辑矩形，不再用
 *  并集 viewport 宽度；12px 字体/内边距为逻辑值，随帧缩放）。 */
const sizeLabelStyle = computed(() => {
  const ui = selectionUi.value;
  const lw = ui.logicalWork;
  const selL = ui.toLogical({ x: sel.x, y: sel.y, w: sel.w, h: sel.h });
  const leftL = Math.min(
    Math.max(selL.x, lw.x),
    Math.max(lw.x, lw.x + lw.w - 112)
  );
  const topL = selL.y > 30 ? selL.y - 28 : selL.y + 6;
  const p = ui.place({ x: leftL, y: topL, w: 0, h: 0 });
  return {
    left: "0px",
    top: "0px",
    transform: `translate(${p.x}px, ${p.y}px) scale(${ui.cssScale.x})`,
    transformOrigin: "0 0",
  };
});
// D41：窗口模式 hover 完整框/标题/亮区已全部迁到后端原生（hdr_layer + PSMain +
// hdr_chrome），前端不再计算/渲染任何 hover 几何或框/标题。
/** 缩放百分比标签：锚定落点屏工作区右上（逻辑 12/16），不再相对并集视口。 */
const zoomLabelStyle = computed(() => {
  const ui = anchorUi.value;
  if (!ui) return {};
  const lw = ui.logicalWork;
  const p = ui.place({ x: lw.x + lw.w - 16, y: lw.y + 12, w: 0, h: 0 });
  return {
    left: "0px",
    top: "0px",
    transform: `translate(${p.x}px, ${p.y}px) scale(${ui.cssScale.x}) translateX(-100%)`,
    transformOrigin: "0 0",
  };
});


// S7 事件注册随域迁后：顶层只余会话级跨域编排事件（session-reset /
// snapshot-ready）的 unlisten——其余各域 listen 自持反注册。

  // 自定义悬停提示（2026-11-29）：原生 `title` 提示在「跨屏并集窗口」里由浏览器
  // 定位，实测会跑到另一块屏且样式丑。这里把 title 抢成 data-tip，自己画一个
  // 贴着按钮的提示（视口坐标 = 并集本地坐标，天然落在按钮所在屏）。
  let tipEl: HTMLDivElement | null = null;
  let tipShowTimer: number | undefined;
  let tipHideTimer: number | undefined;
  function clearTipTimers() {
    if (tipShowTimer !== undefined) window.clearTimeout(tipShowTimer);
    if (tipHideTimer !== undefined) window.clearTimeout(tipHideTimer);
    tipShowTimer = undefined;
    tipHideTimer = undefined;
  }
  function hideTip() {
    clearTipTimers();
    if (tipEl) tipEl.style.display = "none";
  }
  function scheduleTip(text: string, el: HTMLElement) {
    clearTipTimers();
    if (!text) return;
    // 悬停 900ms 才出现：扫过工具栏时不闪，只有真正停留才提示。
    tipShowTimer = window.setTimeout(() => {
      tipShowTimer = undefined;
      showTip(text, el);
    }, 900);
  }
  function showTip(text: string, el: HTMLElement) {
    if (!text) {
      hideTip();
      return;
    }
    if (!tipEl) {
      tipEl = document.createElement("div");
      tipEl.style.cssText = [
        "position:fixed",
        "z-index:2147483647",
        "pointer-events:none",
        "max-width:260px",
        "padding:4px 7px",
        "border-radius:6px",
        "background:#f6faf7",
        "color:#33403a",
        "font-size:11px",
        "line-height:1.4",
        "box-shadow:none",
        "border:1px solid rgba(51,64,58,0.14)",
        "white-space:normal",
        "display:none",
      ].join(";");
      document.body.appendChild(tipEl);
    }
    tipEl.textContent = text;
    tipEl.style.display = "block";
    const r = el.getBoundingClientRect();
    const w = tipEl.offsetWidth;
    const h = tipEl.offsetHeight;
    // 逐屏帧（D39/D40）：元素所在屏的逻辑坐标里做偏移/翻转/钳制，再经帧
    // place 回 CSS；字体/内边距/最大宽是逻辑 px，由 transform scale 缩放。
    const ui = screenUiAt(r.left + r.width / 2, r.top + r.height / 2);
    if (ui) {
      const lw = ui.logicalWork;
      const lr = ui.toLogical({ x: r.left, y: r.top, w: r.width, h: r.height });
      let leftL = lr.x + lr.w / 2 - w / 2;
      let topL = lr.y - h - 8;
      if (topL < lw.y + 8) topL = lr.y + lr.h + 8;
      leftL = Math.max(lw.x + 8, Math.min(leftL, lw.x + lw.w - w - 8));
      topL = Math.max(lw.y + 8, Math.min(topL, lw.y + lw.h - h - 8));
      const p = ui.place({ x: leftL, y: topL, w: 0, h: 0 });
      tipEl.style.left = `${Math.round(p.x)}px`;
      tipEl.style.top = `${Math.round(p.y)}px`;
      tipEl.style.transform = `scale(${ui.cssScale.x})`;
      tipEl.style.transformOrigin = "top left";
    } else {
      let left = r.left + r.width / 2 - w / 2;
      let top = r.top - h - 8;
      if (top < 8) top = r.bottom + 8;
      left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
      top = Math.max(8, Math.min(top, window.innerHeight - h - 8));
      tipEl.style.left = `${Math.round(left)}px`;
      tipEl.style.top = `${Math.round(top)}px`;
      tipEl.style.transform = "";
    }
  }
  function onTipOver(e: MouseEvent) {
    const t = e.target as HTMLElement | null;
    if (!t || !t.closest) return;
    const withTitle = t.closest("[title]") as HTMLElement | null;
    if (withTitle) {
      withTitle.setAttribute("data-tip", withTitle.getAttribute("title") || "");
      withTitle.removeAttribute("title");
    }
    const hit = t.closest("[data-tip]") as HTMLElement | null;
    if (hit && !(hit as HTMLButtonElement).disabled) {
      scheduleTip(hit.getAttribute("data-tip") || "", hit);
    } else {
      hideTip();
    }
  }
  document.addEventListener("mouseover", onTipOver, true);
  document.addEventListener("mouseout", hideTip, true);

/** 事件订阅句柄（同步订阅：赋值不经过 await，卸载时一定拿得到） */
let subReady: { dispose(): void } | undefined;
let subReset: { dispose(): void } | undefined;
let subSettings: { dispose(): void } | undefined;

onMounted(async () => {
  setNoticeReady(true);
  // 首航时间线基准（index.html 内联脚本 __tNav 打点；未取到回退 now）——
  // 2026-10-13 首航优化：启动缓慢归因证据链（tNav → onMounted → 握手）
  const tNav = (window as unknown as { __tNav?: number }).__tNav ?? performance.now();
  flog(`[boot] onMounted 进入 +${(performance.now() - tNav).toFixed(0)}ms`);
  // 字体预热（r15 字体统一）：HarmonyOS Sans SC 捆绑字体就位/系统已装时，
  // 等其加载完成后重绘画布——canvas 是即时模式，字体就绪不会自动换字体；
  // 字体不存在时 load 静默 resolve 空数组，无副作用（回退微软雅黑）。
  // 重绘触发 = 克隆赋值换引用（AnnotateCanvas 对 elements 浅监听即重绘）。
  // 2026-10-13 首航优化：requestIdleCallback 空闲期加载——20.6MB 本地字体
  // 毫秒级就绪，但 load 调用本身抢占首帧渲染路径（main.ts 重复 load 已删）
  const warmFont = () => {
    if (!document.fonts?.load) return;
    void document.fonts
      .load(`16px ${ANNO_FONT_STACK}`)
      .then((fs) => {
        if (fs.length > 0 && annoEls.value.length > 0) {
          annoEls.value = [...annoEls.value];
        }
      })
      .catch(() => {});
  };
  if (typeof requestIdleCallback === "function") {
    requestIdleCallback(warmFont, { timeout: 2000 });
  } else {
    setTimeout(warmFont, 500);
  }
  // 全局错误观测（可观测降级铁律）：未捕获异常/未处理拒绝打日志——崩溃现场
  // 先有日志再修，不做玄学（用户反馈：滑动太快太猛崩溃，UI 全没且无日志可查）
  window.addEventListener("error", onGlobalError);
  window.addEventListener("unhandledrejection", onUnhandledRejection);
  // 去钩子化（2026-08-31）：overlay 为可激活窗口（WS_EX_NOACTIVATE 退役）——
  // 唤起即持有焦点，页面直收键盘（Esc/Shift）与右键（contextmenu = 退出），
  // blur = 退出（Snipaste 语义，S7 后注册已随域迁入 useSessionFlow）。焦点激活统一由后端 show 链路
  // 负责（show → force_topmost → set_focus，2026-09-01 批 D 焦点收口）；
  // onMounted 不再 setFocusable/setFocus——本函数在 reload 后隐藏窗口上执行，
  // 抢焦点会把用户当前应用的焦点夺走（不抢焦点原则）。keydown/keyup 注册
  // 已随域迁入 useHotkeys（S7·含取色 Esc 弹回面板包装）、blur 随域迁入
  // useSessionFlow（S7）——顶层只余捏合守卫（形状菜单外点关闭已随 S8 迁入 TopBar）。
  // 捏合守卫必须 capture + 非 passive：capture 才能先于 @wheel.stop 元素
  // 拦截，非 passive 才能 preventDefault（见 onWinWheelCapture 注释）
  window.addEventListener("wheel", onWinWheelCapture, { capture: true, passive: false });
  // Bug C（2026-10-26）：设置窗改映射方式/色调曲线 → 标记界面实时重映射刷新。
  // 「冻结 = 禁操作而非停刷新」语义纠正：部分映射期禁用标注交互（.anno-disabled
  // pointer-events:none），但预览仍须随设置刷新——故本监听不受「冻结」影响，仅
  // 部分映射框选进行中（partialActive）暂缓（底图恒 pureSdr 直通、色调设置对其无影响，
  // 且中途重渲会打断标定），完成/切出后由既有链路刷新。按当前会话覆盖重映射
  //（D5：与 onMappingChange 同源——唯一入口 renderByPlan，先按 plan 重算再渲染）。
  subSettings = subscribeWindowEvent("settings-changed", () => {
    if (!confirmed.value || phase.value !== "done" || partialActive.value) return;
    void renderByPlan();
    flog("[settings] 设置变更 → 标记界面按当前覆盖实时重映射刷新");
  });
  subReset = subscribeWindowEvent("overlay-session-reset", () => {
    sessionFlow.resetSessionEnded(); // 新会话：收口幂等标志复位
    // 窗口常驻：每次会话清掉上一轮的选区与旧快照（用户反馈：残留上次框选）；
    // 窗口几何归位并集（后端已 set_position/set_size，快照事件到达后同步原点）
    // D 标注清理：会话重置 = 全新开始（不记忆上次模式——用户裁定）
    resetAnnoSession();
    // 取色模式必须随会话复位：取色失败/右键退出时 picking 残留 true，下一会话
    // 全屏 anno-pick-layer 会接管拖拽 → 「选区没效果」。同时收起样式面板。
    if (annoColor.picking.value) annoColor.cancelPick();
    stylePanelOpen.value = false;
    textDraft.visible = false;
    annoPhys.w = 0;
    annoPhys.h = 0;
    // 阶段3 提示条随会话重置（下次保存重新识别，防上会话残留）
    regionApps.value = [];
    invPanelOpen.value = false;
    // 阶段4 处理方式覆盖随会话重置（用户覆盖仅本次会话有效；在途预览作废、
    // 部分映射全清、预留旧源释放——见 resetStage4）
    resetStage4();
    busy.value = false;
    sel.active = false;
    sel.freePts = [];
    resetFreeBounds();
    freePathBuf.value = "";
    // 会话阶段归位（第 3 步）：本 handler 开头的 sessionFlow.resetSessionEnded()
    // 已经把 stage 置回 ready（confirmed/phase 随之派生），此处不再单写旧布尔量。
    // 后端已把就绪聚合清零；这里按前端**当前**状态补报（否则 ALL READY 永远凑不齐）
    void invoke("overlay_layout_ready", { ready: layoutReady.value }).catch(() => {});
    commitResult("", ++displayGen); // 统一出口：revoke 旧 Blob URL（防每会话数 MB 级泄漏）
    resultZoom.value = 1;
    resultPan.value = { x: 0, y: 0 };
    // 统一显示管线会话级归位（阶段 2）：上个会话的 hdr_layer 已随收口 dismiss，
    // active 标志回 false（新快照到达后重新下发）——防 snapshot-bg 在新 ready
    // 前被残留 true 误隐；HDR 放置路径状态复位（新会话重新判定）
    hdrExpected.value = false;
    hdrLayerReady.value = false;
    clearHdrReadyWait();
    hdrPlaceActive.value = false;
    // 1.4 可见性矩阵复位（新会话确认时按内容来源×显示环境重新算定）
    // 旧快照**保留**作预热垫底（2026-09-02）：每会话 reload 退役后窗口常驻，
    // 唤起 show 到新 ready 快照到达之间若清空快照会露透明窗透真实桌面；
    // 旧快照几何基准（snapOrigin/phys）与并集几何一致，渲染位置正确，
    // ready 到达同帧替换（几何变化时由 resize 自愈 + 双 rAF 复核兜底）
    captureMode.value = "region"; // 会话级模式：后端唤起必重置并广播，本地先行归位防竞态
    winOrigin.x = snapOrigin.vx;
    winOrigin.y = snapOrigin.vy;
    winPhys.w = phys.w;
    winPhys.h = phys.h;
  });
  subReady = subscribeWindowEvent<SnapshotPayload>(
    "overlay-snapshot-ready",
    (p) => {
      // 窗口几何已由后端 setSize（含隐藏期）——resize 事件未必先于快照事件
      // 到达（事件队列竞态），主动同步视口：杜绝用陈旧 viewport 渲染错乱帧
      // （用户反馈：启动时概率闪烁——首帧换算基准与窗口实际几何不一致）
      syncViewport();
      // 统一显示管线**期望**标志（2026-09-06 语义修正）：HDR 环境期望 hdr_layer
      // 承载显示 → 隐藏 SDR 垫底（绝不降级）。⚠ 不在此设 hdrLayerReady——真实
      // 建成由 hdr-layer-ready 事件独立通知（杜绝盲目信任：后端线程异步启动可能
      // 崩溃，期望≠已建成）。期望成立即启动 ready 等待超时（未 ready 则报错不降级）。
      hdrExpected.value = !!p.hdrExpected;
      // ⚠ 不再回置 hdrLayerReady：ready 事件可能先于快照到达（实测层就绪 289ms、
      // 快照 623ms），一置 false 就会在 2.5s 后误报「HDR 显示层初始化失败」。
      // 真失败由 hdr-layer-unavailable 事件独立上报。
      if (hdrExpected.value) {
        if (!hdrLayerReady.value) startHdrReadyWait();
      } else {
        clearHdrReadyWait();
      }
      // 窗口已铺开的权威重探（2026-09-04：导航自愈重建渲染进程后
      // dynamic-range 可能变化，快照到达时窗口必已显示）→ 仅日志观测（原生
      // HDR 层路线后探针不参与显示决策，见 evaluateHdr）
      evaluateHdr("snapshot");
      phys.w = p.w;
      phys.h = p.h;
      snapOrigin.vx = p.vx;
      snapOrigin.vy = p.vy;
      // 后端每次会话都把窗口铺回并集 → 窗口原点/尺寸同步回编辑态基准；
      // 完成态（已收缩到焦点屏）后到达的快照事件只更新内容与基准，
      // 不得覆盖窗口几何——否则换算基准回弹导致成品图/虚化范围错乱
      if (!confirmed.value) {
        winOrigin.x = p.vx;
        winOrigin.y = p.vy;
        winPhys.w = p.w;
        winPhys.h = p.h;
      }
      focusMon.valid = p.focusMonW > 0 && p.focusMonH > 0;
      if (focusMon.valid) {
        focusMon.x = p.focusMonX;
        focusMon.y = p.focusMonY;
        focusMon.w = p.focusMonW;
        focusMon.h = p.focusMonH;
      }
      cursorMon.valid = p.cursorMonW > 0 && p.cursorMonH > 0;
      if (cursorMon.valid) {
        cursorMon.x = p.cursorMonX;
        cursorMon.y = p.cursorMonY;
        cursorMon.w = p.cursorMonW;
        cursorMon.h = p.cursorMonH;
      }
      // 批④逐屏 UI 补偿基准：各屏物理矩形 + 缩放比（空数组 = 旧后端/降级，
      // uiScaleAt 恒返 1 不补偿，功能不崩）
      monitors.value = Array.isArray(p.monitors) ? p.monitors : [];
      // B4 会话状态（后端每次唤起重置 mode=region/shape=rect 并广播，
      // 快照事件为最终态）：全屏模式直接自动完成（目标=顶部功能条所在屏，
      // 即唤起时焦点屏）；窗口模式 hover 高亮交互；形状作为区域编辑态初始值
      captureMode.value =
        p.mode === "fullscreen" || p.mode === "window" ? p.mode : "region";
      if (captureMode.value === "fullscreen") {
        void enterFullscreenAuto();
      } else {
        if (p.shape === "ellipse" || p.shape === "free") sel.shape = p.shape;
        else sel.shape = "rect";
      }
      flog(
        `[overlay] 快照就绪 ${p.w}x${p.h} 捕获 ${p.capMs}ms + 编码 ${p.encodeMs}ms（模式 ${captureMode.value}，形状 ${sel.shape}）`
      );
    }
  );
  // S7 事件注册随域迁（原顶层监听照搬·独立事件通道无顺序敏感）：
  // ① hdr-layer-ready/unavailable → env/useHdrProbe（真实握手/失败上报）；
  // ② overlay-shown → env/useViewportGeom（show 后视口同步直读+双 rAF 复核）；
  // ③ hdr-result-rect → session/useResultView（done 态移动视图几何反算）。
  // 渐进清晰已退役（2026-09-02 唤起即清晰裁定）：半分辨率首帧 + 后台 HD
  // 替换被用户否定（「从清晰度底下逐渐变清晰，很奇怪」），overlay-snapshot-hd
  // 事件与前端监听已删——后端 show 前同步编码全分辨率 JPEG，首帧即清晰。
  // 双阶段背景第一段已退役（2026-09-02）：overlay-snapshot-fast 移除——
  // fast GDI SDR → ready WGC FP16 双快照替换是「唤起反过来+错位跳变」根源，
  // 统一 FP16 前置单快照序（show 前 emit ready，页面已就绪即收到）。
  // B4 双端同步（capture-mode-changed / region-shape-changed）已随域迁入
  // capture/useSelection（S7）——模式切换/形状下拉广播监听由选区域自持。
  // Shift 锁定已改页面 keydown/keyup 直收（去钩子化：钩子广播链路退役，
  // 见 useHotkeys）——overlay 激活持焦后无需后端转发。快照未达换算兜底已
  // 随域迁入 env/useViewportGeom（S7：overlay-shown 监听 + outerSize 兑底）。
  // 页面就绪握手（2026-09-01 批 C）：后端 present 链路等待本信号（reload 后
  // 页面重载期间防事件落空白屏/丢失）——必须放 onMounted 最末：所有监听
  // 注册完成后才宣告就绪，后端随后 show + emit 不会落空（Alt 轮询已随域迁
  // useSelection onMounted 启动）
  window.addEventListener("blur", hideTip);
  flog(`[boot] 握手 overlay_page_ready +${(performance.now() - tNav).toFixed(0)}ms`);
  void invoke("overlay_page_ready").catch((e) => flog(`[boot] 握手失败: ${String(e)}`, "warn"));
  // （2026-11-29）心跳已删除：页面通道改为纯事件驱动，Esc 兜底只看 phase。
});

onUnmounted(() => {
  // S7 事件注册随域迁后：keydown/keyup（useHotkeys）/blur（useSessionFlow）/
  // 各域 listen（自持 unlisten）/Alt 轮询（useSelection）已随各域 onUnmounted
  // 自行反注册——顶层只余跨域编排
  // 与顶层事件（wheel/error/unhandledrejection）的反注册
  window.removeEventListener("wheel", onWinWheelCapture, { capture: true });
  window.removeEventListener("error", onGlobalError);
  window.removeEventListener("unhandledrejection", onUnhandledRejection);
  document.removeEventListener("mouseover", onTipOver, true);
  document.removeEventListener("mouseout", hideTip, true);
  window.removeEventListener("blur", hideTip);
  tipEl?.remove();
  subReady?.dispose();
  subReset?.dispose();
  subSettings?.dispose();

});

// ---------- 样式派生 ----------

// 压暗/虚化挖洞函数族（rectRegionPolygon / holeInRectPolygon /
// ellipseHoleInPolygon / freeHoleInPolygon / intersectRect / maskStyle /
// blurStyle）已整体删除（2026-09-04 阶段 1 去压暗）：CSS clip-path polygon()
// 是单一 subpath，「外框+洞直连」必自交 → nonzero 缠绕混乱（实机 X 形
// 蝴蝶结根因之二）。阶段 2 分屏回归：SDR 屏用 SVG path fill-rule="evenodd"
// 双子路径（天然支持洞），HDR 屏绝不画 SDR 遮罩——走 hdr_layer 内容衰减
//（set_dim，DWM 对顶层窗口 alpha 混合按 SDR 域合成，SDR 遮罩盖 HDR 内容
// 会把高光截断成灰蒙），方案见计划。

/** 任意形状框线 path 缓存与重算（freePathBuf/scheduleFreePath/computeFreePath）
 * 已迁入 capture/useSelection（S2 拆解）：绘制中 rAF 节流合并、闭环/整体替换后
 * 立即重算——顶层经解构同名装配（L582 装配块），模板消费点零改动。 */
// [DEV 专用] 自动化自检入口（scripts/e2e-smoke.ps1 / NAHIDA_E2E_PARTIAL）：
// 直接驱动选区与部分映射编排，绕开合成指针事件（HDR 透明层下不可靠）。
if (import.meta.env.DEV) {
  (window as unknown as { __nahidaE2E?: unknown }).__nahidaE2E = {
    select(x: number, y: number, w: number, h: number) {
      sel.active = true;
      sel.x = x;
      sel.y = y;
      sel.w = w;
      sel.h = h;
      sel.shape = "rect";
    },
    // S2 验收（DEV 专用）：椭圆/自由形状亮区截图——绕过指针事件，直接写选区
    // 状态并走与真实交互一致的边界路径（flushHdrDim → set_hdr_dim）。
    selectEllipse(x: number, y: number, w: number, h: number) {
      sel.shape = "ellipse";
      sel.active = true;
      sel.x = x;
      sel.y = y;
      sel.w = w;
      sel.h = h;
      sel.freePts = [];
      flushHdrDim();
    },
    selectFree(pts: Array<[number, number]>) {
      sel.shape = "free";
      sel.active = true;
      sel.freePts = pts.map(([x, y]) => ({ x, y }));
      freeClosed.value = true;
      // 与真实绘制同口径：点列 → 外接盒（syncFreeBounds 未被导出，这里按同式重算）
      let minX = Infinity;
      let minY = Infinity;
      let maxX = -Infinity;
      let maxY = -Infinity;
      for (const p of sel.freePts) {
        minX = Math.min(minX, p.x);
        minY = Math.min(minY, p.y);
        maxX = Math.max(maxX, p.x);
        maxY = Math.max(maxY, p.y);
      }
      sel.x = minX;
      sel.y = minY;
      sel.w = maxX - minX;
      sel.h = maxY - minY;
      // 与真实绘制同口径：闭环后立即重算绿框 path（否则 E2E free 无 DOM 绿框）
      freePathBuf.value = computeFreePath();
      flushHdrDim();
    },
    confirm: () => sessionFlow.confirmSelection(),
    windowCapture: async (_px: number, _py: number) => {
      captureMode.value = "window";
      await sessionFlow.confirmSelection("window");
    },
    canPartial: () => mappingAvailable.value && partialAllowed.value,
    save: () => sessionFlow.onSave(),
    copy: () => sessionFlow.onCopy(),
    settings: () => sessionFlow.onSettings(),
    closeSettings: () =>
      (window as unknown as { __TAURI_INTERNALS__: { invoke: (c: string) => Promise<unknown> } })
        .__TAURI_INTERNALS__.invoke("close_settings"),
    fullscreen: () => sessionFlow.enterFullscreenAuto(),
    partial: async () => {
      partial.enter();
      partial.enterReplaceAreas([
        { op: "add", kind: "rect", x: 20, y: 20, w: 120, h: 80, pts: [] },
      ]);
      await onPartialFinish();
    },
  };
}
</script>

<template>
  <div
    class="overlay-root"
    :style="{ cursor: rootCursor }"
    @pointerdown.capture="onRootPointerdown"
    @pointerdown="onPointerDown"
    @pointermove="onPointerMove"
    @pointerup="onPointerUp"
    @pointercancel="onPointerCancel"
    @lostpointercapture="onPointerCancel"
    @wheel="onWheel"
    @mousedown="onOverlayMouseDown"
    @auxclick="onOverlayAuxClick"
    @contextmenu="onContextMenu"
    @dblclick="onResultDblClick"
  >
    <!-- 顶部功能条（S8 组件化 → components/TopBar.vue：#0 整迁·逻辑+模板+样式；
         门控/事件透传/定位样式（topBarStyle）留装配层。@pointerdown.stop 防冒泡
         到根层误触发框选/重画；@wheel=onToolbarWheel（Alt 放行冒泡切层、其余
         消费防误缩放，2026-10-06）；@dblclick.stop 防双击按钮（如设置入口）
         冒泡到根层误触发双击复位缩放（r15 用户反馈）；z-index 恒在最顶，无
         跨窗口 z 序竞争。显示条件（2026-09-06 HDR 修复）：SDR = 快照 JPEG 就绪；
         HDR = JPEG 0 KiB（快照空）但 hdr_layer 真实 ready（hdr-layer-ready 事件）
         ——此前只认 snapshotSrc 致 HDR 路径功能条永不渲染（用户反馈：顶部工具
         栏没有） -->
    <Motion
      :show="monitorsSeen && windowRevealed"
      mode="axisY"
      :instant-hide="!closing"
      :enter-ms="CHROME_WAKE.enterMs"
      :enter-ease="CHROME_WAKE.ease"
    >
    <TopBar
      :capture-mode="captureMode"
      :shape="topbarShape"
      :bar-style="topBarStyle"
      :open-settings="openSettings"
      :cancel="cancelToAwake"
      @pointerdown.stop
      @wheel="onToolbarWheel"
      @dblclick.stop
    />
    </Motion>
    <!-- SDR 屏垫底（2026-09-04 显示链根治）：逐 SDR 屏 clip-path inset() 裁剪，
         HDR 屏区域零像素——透出下层原生 HDR 层真 HDR 直出（hdr_layer.rs）；
         全 HDR 屏时空数组零渲染；monitors 未下发回退单张全并集垫底 -->
    <!-- 完成态虚化层（blur-bg）与压暗蒙版（dim-mask）已移除（阶段 1 彻底去
         压暗）：压暗/虚化属同族遮罩，旧 polygon 挖洞自交产生 X 形蝴蝶结 +
         SDR 遮罩盖 HDR 内容灰蒙。阶段 2 分屏回归（SDR 屏 SVG evenodd 遮罩 /
         HDR 屏 hdr_layer 内容衰减 set_dim），方案见计划。编辑态选区辨识度
         由后端选区框 + 尺寸标签 + 工具条承担。 -->
    <!-- S1：选区装饰框（矩形/椭圆/自由）统一由后端 hdr_layer 唯一合成路径绘制
         （S2 遮罩距离场 → 1px 实线主色绿），前端不再保留任何形状框 DOM/SVG。 -->
    <!-- 尺寸标签：物理像素（三个形状共用；自由形状无边框 div，独立渲染）；
         left 视口钳制（任意形状贴屏幕右缘时标签不再出屏，同工具条根因） -->
    <div
      v-if="sel.active && !confirmed"
      class="size-label"
      :style="sizeLabelStyle"
    >
      {{ physW }} × {{ physH }} px
    </div>
    <!-- D41：窗口模式 hover 完整框+标题已由后端原生绘制（hdr_layer / hdr_chrome） -->
    <!-- 选区工具条：✓ 确认进入完成态预览 / ✕ 取消选区返回唤醒层重选（cancelToAwake，
         非退出会话；退出走 Esc / 右键）。形状在顶部功能条下拉选取，框选前想好——工具条只放确认/取消。
         仅拖拽中隐藏防遮挡；@pointerdown.stop 阻止事件冒泡到根层拖拽处理——
         此前点按钮会被误判为重画起点，清掉选区导致工具条莫名消失。 -->
    <Motion :show="sel.active && dragState === 'none' && !confirmed" mode="scale">
    <div
      class="sel-toolbar nahida-surface"
      :style="toolbarStyle"
      @pointerdown.stop
      @dblclick.stop
    >
      <button
        class="tb-btn primary"
        title="确认选区"
        @click="onSelToolbarConfirm"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M20 6 9 17l-5-5" /></svg>
      </button>
      <button class="tb-btn" title="取消选区 · 返回重选" @click="cancelToAwake">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M18 6 6 18" /><path d="m6 6 12 12" /></svg>
      </button>
    </div>
    </Motion>
    <!-- 成品图：确认后窗口常驻并集（不收缩，2026-08-31 定稿），背景虚化落焦点屏，
         成品图从选区位置过渡到焦点屏中心（v12.4 §四 截图内容层：居中、圆角、大阴影）。
         完成态滚轮任意位置放大缩小（光标锚定，双击复位 100%），放大缩小时刻
         清晰——区域/全屏 = 原始帧无损 PNG（1:1 像素级），窗口 = 后端重抓 PNG。
         退出走功能条 ✕ / Esc / 右键。 -->
    <div
      v-if="confirmed"
      ref="resultWrapEl"
      class="result-wrap"
      :class="{ done: phase === 'done', ellipse: sel.shape === 'ellipse', free: sel.shape === 'free', hdr: hdrPlaceActive }"
      :style="resultStyle"
    >
      <!-- 快照直绘垫底（PNG 精修到达前选区内容立即可见，确认即反馈）；
           PNG 到后 setResultSrc → img 显示、canvas 销毁（释放画布内存）；
           HDR 放置路径（阶段 2）：<img>/canvas 均隐藏透出 hdr_layer 前景——
           resultSrc 照常设置（标注马赛克采样/保存共用） -->
      <!-- 完成态统一显示后端 tonemap 原图（r8 删 boost 链：r6 brightness
           烘焙在正确 tonemap 之上再放大导致过曝，已退役）。真 HDR 体验保留
           在唤起态的原生 HDR 层。HDR 放置路径（阶段 2）v-show 隐藏（透出
           hdr_layer 前景），元素保留供标注马赛克采样。2.5 Canvas 退役 + anno
           门控退役：hdrPlaceActive 时 <img> 恒隐藏（成品图+标注统一由
           hdr_layer/compose 承载·若显示 <img> 会盖住 hdr_layer 标注层）；仅
           HDR 放置失败回退路径（hdrPlaceActive=false）显示 <img> 兜底。 -->
      <img
        ref="resultImgEl"
        v-show="!hdrPlaceActive"
        :src="resultSrc"
        alt=""
        draggable="false"
      />
      <!-- S1：完成态成品图绿框统一由后端 PSMain 绘制（矩形/椭圆解析 SDF，
           自由形 = 结果纹理 alpha 派生的距离场），前端不再保留自由形 SVG 框。 -->
      <!-- D1 标注层：覆盖成品图（透明 div 纯指针捕获层·2.5 Canvas 2D 退役），接管
           绘制/选中/控制点二次调整；坐标 = 成品图物理像素（annoPhys，与后端合成同空间） -->
      <AnnotateCanvas
        v-if="annoPhys.w > 0"
        :class="{ 'anno-disabled': partialActive }"
        :width="annoPhys.w"
        :height="annoPhys.h"
        :elements="annoEls"
        :selected-id="selectedId"
        :tool="annoTool"
        :shift-held="shiftHeld"
        :style-panel="currentToolStyle()"
        :hidden-text-id="textDraft.visible ? textDraft.editingId : null"
        :draft-text-el="draftTextEl"
        :caret="caretRect"
        @commit-begin="onCommitBegin"
        @commit="onCommit"
        @select="onSelect"
        @text-at="onTextAt"
        @dbl-el="onDblEl"
        @eraser-size="onEraserSize"
        @anno-place="onAnnoPlace"
      />
      <!-- 部分映射区域标定层（定稿 10.3 选择期视觉）：与 AnnotateCanvas 同
           几何（annoPhys 物理空间）；部分映射激活时接管指针（框选区域），
           压暗遮罩 + 映射区挖洞恢复亮度 + 草绿虚线描边（renderPartialVisual）；
           AnnotateCanvas 同步禁用（.anno-disabled pointer-events none） -->
      <canvas
        v-if="annoPhys.w > 0 && partialActive"
        :ref="setPartialVisualEl"
        class="partial-visual"
        :width="annoPhys.w"
        :height="annoPhys.h"
        @pointerdown="onPartialPointerDown"
        @pointermove="onPartialPointerMove"
        @pointerup="onPartialPointerUp"
        @dblclick.stop
      ></canvas>
      <!-- 文字输入弹层（批A 归位：DOM 生命周期归 TextPop，数据流归 useTextAnnotate） -->
      <Motion :show="textDraft.visible" mode="scale">
    <TextPop
          :draft="textDraft"
        :text-style="textInputStyle"
        :phys-w="annoPhys.w"
        :phys-h="annoPhys.h"
        @measure="onTextInput"
        @composition-end="onTextCompositionEnd"
        @keydown="onTextKeydown"
      />
      </Motion>
    </div>
    <!-- 完成态缩放百分比标签：视口右上角固定（不随成品图 transform 移动），
         滚轮缩放即时反馈；缩放归 100% 时隐藏（无缩放无干扰） -->
    <div
      v-if="confirmed && phase === 'done' && resultZoom !== 1"
      class="zoom-label"
      :style="zoomLabelStyle"
    >
      {{ Math.round(resultZoom * 100) }}%
    </div>
    <!-- D2 标注工具栏：完成态底部居中（对齐 Windows 截屏工具栏位置）；保存/
         复制不退出、设置放弃截图、关闭退出（操作语义，用户裁定） -->
    <Motion :show="confirmed && (phase === 'done' || morphing)" mode="axisY">
    <Toolbar
      class="anno-toolbar-fixed"
      :style="annoToolbarStyle"
      :tool="annoTool"
      :can-undo="canUndo"
      :can-redo="canRedo"
      :busy="busy || phase === 'placing'"
      :style-panel-open="stylePanelOpen"
      :mapping-choice="mappingChoice"
      :view-mode="viewMode"
      :view-switchable="hdrAvailable && hdrPlaceActive"
      :hdr-preview-selectable="hdrAvailable"
      :mapping-visible="mappingAvailable"
      :partial-allowed="partialAllowed"
      :cross-screen="isCrossScreen"
      :screens="toolbarScreens"
      :cross-partial-active="crossPartialActive"
      :cross-partial-enabled="crossPartialEnabled"
      @tool="onToolSelect"
      @undo="onUndo"
      @redo="onRedo"
      @save="onSave"
      @copy="onCopy"
      @settings="onSettings"
      @style-panel="stylePanelOpen = !stylePanelOpen"
      @mapping-change="onMappingChange"
      @screen-mapping-change="onScreenMappingChange"
      @view-change="onViewChange"
      @close="cancelToAwake"
    />
    </Motion>
    <!-- 部分映射子工具栏（定稿 10.3）：主工具栏保持显示，子工具栏在下方展开
         （贴屏底，主工具栏上移让位——「下方展开，不隐藏主工具栏」） -->
    <Motion :show="confirmed && phase === 'done' && partialActive" mode="axisY">
    <PartialBar
      class="partial-bar-fixed"
      :style="partialBarStyle"
      :tool="partialTool"
      :mode="partialMode"
      :can-undo="partialHist.length > 0"
      :can-redo="partialRedo.length > 0"
      :shape-count="partialShapes.length"
      @tool="partialTool = $event"
      @mode="partialMode = $event"
      @undo="onPartialUndo"
      @redo="onPartialRedo"
      @finish="onPartialFinish"
      @cancel="onPartialCancel"
    />
    </Motion>
    <!-- 样式面板浮层（批A 归位：UI 归 StylePanel，写逻辑归父组件 onStylePatch/setStyle；
         颜色控制归 useAnnoStyle（colorCtl 值解包，四路联动）） -->
    <Motion :show="stylePanelOpen && confirmed && phase === 'done'" mode="axisY">
      <!-- 能力 C 只随落点屏 L1（06 §0 / 07 P3）：与"以 HDR 还是 SDR 看"无关——
           HDR 屏上切 SDR 看标注亮度仍可调；SDR 屏上恒不可调。 -->
      <StylePanel
        :kind="styleKind"
        :style-set="annoStyle"
        :els="annoEls"
        :selected-id="selectedId"
        :toolbar-style="annoToolbarStyle"
        :frame="toolbarFrame"
        :color="colorCtl"
        :brightness-visible="true"
        :brightness-enabled="displayPlan?.brightness ?? false"
        @patch="onStylePatch"
      />
    </Motion>
    <!-- 保存/复制反馈（3s 自动消失） -->
    <NoticeHost variant="overlay" :placement="noticePlacement" />
    <!-- 阶段3 提示条 + 白/黑选择面板（S8 组件化 → components/InvPanel.vue：
         open 真源留装配层（会话级状态，session-reset 清空），组件受控） -->
    <InvPanel
      v-if="regionApps.length"
      v-model:open="invPanelOpen"
      :apps="regionApps"
      :add="invAdd"
      :placement="regionPlacement"
    />
    <!-- 取色层（fb-picker 重构：全窗口接管——fixed 覆盖整窗，取色中任何点击
         只做取色，杜绝误触发平移/绘制等「选区」交互（2026-10-13 实机验收）；
         成品图外单击忽略不退出；2026-10-20 改设计：进入时样式面板收回，
         图内单击定色即退出并弹回面板，Esc 一口气全退） -->
    <Motion :show="colorCtl.picking" mode="fade">
    <div
      class="anno-pick-layer"
      @pointerdown="onPickDown"
      @pointermove="onPickMove"
      @contextmenu.prevent
    ></div>
    </Motion>
    <!-- 取色实时预览浮层：HDR 预览态 = 后端原生胶囊（底/边框/阴影/HDR 色块），
         这里只叠 hex 与亮度倍数文字；纯 SDR 回退时自绘 .nahida-surface 胶囊；
         pointer-events none 不挡取色点击；右/下越界翻转已在 pickCapCss 内完成 -->
    <div
      v-if="colorCtl.picking && pickerCtl.prev && pickerCtl.cap"
      ref="pickEl"
      class="anno-pick-preview"
      :class="{ 'nahida-surface': !pickerCtl.native }"
      :style="pickPreviewStyle"
    >
      <span
        v-if="!pickerCtl.native"
        class="pick-swatch"
        :style="{ background: pickerCtl.prev.hex }"
      ></span>
      <span class="pick-hex">{{ pickerCtl.prev.hex }}</span>
      <span v-if="pickerCtl.prev.brightness != null" class="pick-bright">
        {{ pickerCtl.prev.brightness.toFixed(2) }}×
      </span>
    </div>
  </div>
</template>

<style scoped>
.overlay-root {
  width: 100%;
  height: 100%;
  /* 原生 HDR 层路线（2026-09-04）：overlay 已重新透明化（tauri.conf.json
     transparent:true）——黑底会盖死下层 HDR 层，挖洞全废（r10 不透明窗口
     残留）；HDR 屏区域透出下层 hdr_layer.rs D3D11 HDR10 快照（真 HDR），
     SDR 屏区域由 snapshot-bg JPEG 垫底（sdrMonitorViews 逐屏 inset 裁剪） */
  background: transparent;
  overflow: hidden;
}

/* 全分辨率快照垫底：偏移/尺寸/逐屏 clip-path inset 由 sdrMonitorViews 内联
   控制（编辑态=并集对齐；完成态按窗口原点平移对齐）；全层保持清晰——
   完成态虚化属压暗族已移除（阶段 2 分屏回归，见模板注释） */

/* blur-bg / dim-mask 样式已删除（阶段 1 彻底去压暗，与模板层同步移除；
   阶段 2 按显示矩阵分屏回归时重新引入 SDR 屏限区遮罩样式） */

/* 成品图：从选区位置过渡到屏幕中心（v12.4 §四 截图内容层：居中、圆角 16px、大阴影突出）。
   过渡由 WAAPI element.animate 显式关键帧驱动（confirmSelection），不用 CSS
   transition：transition 起点=「元素上一次计算样式」，确认瞬间主线程繁忙时
   起点帧可能未绘制 → 位置概率错位（用户反馈）；WAAPI 起点由值定义、确定性。
   pointer-events: auto：D1 标注层（AnnotateCanvas）覆盖其上接管指针交互；
   完成态下事件冒泡到 overlay-root 不产生副作用（onPointerDown 已 return） */
.result-wrap {
  position: absolute;
  /* 2026-10-05 用户反馈 16px 圆角过大、角落内容被严重遮挡 → 6px 小圆角 */
  border-radius: 6px;
  overflow: hidden;
  /* S1：成品图描边统一由后端 PSMain 绘制（与纹理同帧），前端不再画框/投影。 */
  pointer-events: auto;
  user-select: none;
}

/* 圆形选区成品图：椭圆卡片（PNG 透明背景，透明区露出虚化背景——贴纸语义） */
.result-wrap.ellipse {
  border-radius: 50%;
}

/* 自由形状成品图：圆角/裁剪不影响透明形状；描边统一由后端承载。 */
.result-wrap.free {
  border-radius: 0;
  overflow: visible;
}

.result-wrap img {
  width: 100%;
  height: 100%;
  display: block;
}

/* 快照直绘垫底画布：与 img 同尺寸同显示（PNG 精修到达前选区内容可见，
   确认即反馈——2026-08-31；PNG 到后 canvas 销毁） */
.result-canvas {
  width: 100%;
  height: 100%;
  display: block;
}

/* 完成态滚轮缩放百分比标签：锚定落点屏工作区右上（逐屏帧输出 left/top/
   transform，不随成品图 transform 移动；不再相对并集视口 fixed），
   半透明黑底白字 + 微模糊——任何背景下可读；pointer-events none 不挡交互 */
.zoom-label {
  position: absolute;
  padding: 3px 10px;
  border-radius: 8px;
  background: rgba(0, 0, 0, 0.55);
  color: #fff;
  font-size: 13px;
  line-height: 1.6;
  pointer-events: none;
  user-select: none;
  z-index: 30;
}


/* 尺寸标签：物理像素（独立定位：自由形状无边框 div 复用同一标签） */
.size-label {
  position: absolute;
  padding: 2px 8px;
  font: 12px "Microsoft YaHei", sans-serif;
  color: #f2f8ee;
  background: rgba(38, 52, 38, 0.78);
  border-radius: 4px;
  white-space: nowrap;
  user-select: none;
  pointer-events: none;
}

/* D41：窗口模式 hover 高亮框/标题已迁后端原生渲染（无 DOM 层） */

/* 选区工具条：去模糊材质小胶囊（2026-11-06）——米白纯色底 + 渐变反光边 +
   多层阴影 + 噪点，零 backdrop-filter；深墨图标，明暗背景皆可读 */
.sel-toolbar {
  position: absolute;
  transform: translateX(-50%);
  display: flex;
  gap: 6px;
  padding: 5px;
  /* 按钮图标用 currentColor 继承环境色（浅底=深墨图标） */
  color: var(--nahida-ink);
  border-radius: 10px;
  /* 材质走全局 .nahida-surface 类（模板已加） */
}

.tb-btn {
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--nahida-ink);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
}

.tb-btn:hover {
  background: var(--nahida-hover-green);
}

.tb-btn.primary {
  background: var(--nahida-green);
  color: var(--nahida-green-deep);
}

.tb-btn.primary:hover {
  background: var(--nahida-green-soft);
}

.tb-btn svg {
  width: 16px;
  height: 16px;
  stroke: currentColor;
  stroke-width: 2;
  stroke-linecap: round;
  stroke-linejoin: round;
  fill: none;
}

/* D2 标注工具栏：屏幕底部居中、下对齐（2026-10-12 布局裁定——旧「跟随成品图
   下方/上下翻位/钉屏底」退役）——位置由 annoToolbarStyle 内联控制（焦点屏底
   边 -8 边距、横向居中 + 逐屏缩放补偿）；淡入避免过渡动画期间出现又消失的闪烁 */
.anno-toolbar-fixed {
  position: absolute;
  transform: translateX(-50%);
  z-index: 40;
}


/* 阶段3 提示条 + 白/黑面板样式已随 S8 迁入 components/InvPanel.vue */

/* 部分映射区域标定层（定稿 10.3）：与 AnnotateCanvas 同几何覆盖成品图；
   transform 缩放由 result-wrap 承载，canvas 内坐标 = 物理像素（绘制口径
   同 AnnotateCanvas.toPhys） */
.partial-visual {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  z-index: 4;
  touch-action: none;
  cursor: crosshair;
}

/* 取色层（fb-picker 重构）：全窗口接管（fixed 覆盖整窗——不再局限成品图，
   result-wrap 外点击不再穿透到根层触发平移/绘制等交互；「单点才对」
   2026-10-13 实机验收）；2026-10-20 改设计：进入取色时样式面板收回（无遮挡）
   ——z-index 44 高于工具栏(40)/result-wrap(4) 保持图区取色接管；
   光标 crosshair 提示取色中 */
.anno-pick-layer {
  position: fixed;
  inset: 0;
  z-index: 44;
  cursor: crosshair;
  touch-action: none;
}

/* 取色实时预览浮层（R2 原生胶囊）：固定几何 = 后端 bake_pick_cap 的同一基准
   （宽 176 / 高 30 / 圆角 8 / 芯片 18×18 左 9 / 文字左边距 33）；HDR 预览态
   底/边框/阴影/色块由后端绘制，这里只留文字（透明）。纯 SDR 回退时加
   .nahida-surface 自绘胶囊。pointer-events none 不挡取色点击 */
.anno-pick-preview {
  position: fixed;
  z-index: 93;
  pointer-events: none;
  display: flex;
  align-items: center;
  gap: 6px;
  box-sizing: border-box;
  /* 宽度贴合内容：渲染后由父组件量 getBoundingClientRect 回传给取色状态机，
     原生胶囊按同一尺寸绘制（固定宽会在文字右侧留一大块空白） */
  width: max-content;
  height: 30px;
  padding: 0 9px 0 33px;
  border-radius: 8px;
  color: var(--nahida-ink);
  white-space: nowrap;
}
/* 回退路径（无 HDR 层）：沿用旧的自绘胶囊外观，但**不透明**——
   取色浮层是 UI，不该被背景压暗透上来（半透明会在亮/暗背景交界处显出两截） */
.anno-pick-preview.nahida-surface {
  width: max-content;
  height: auto;
  padding: 5px 9px;
  --nahida-surface: var(--nahida-surface-solid); /* 0.9 半透明 → 实底 */
  box-shadow: none; /* 不投影：投影是唯一随背景变化的像素 */
}
.pick-swatch {
  flex: none;
  width: 18px;
  height: 18px;
  border-radius: 4px;
  border: 1px solid rgba(70, 65, 58, 0.35);
}
.pick-hex {
  font: 12px/1 "Consolas", monospace;
}
.pick-bright {
  font: 11px/1 "Consolas", monospace;
  opacity: 0.85;
}

/* 部分映射标定期禁用标注层指针（子工具栏接管的区域框选与标注互斥） */
.anno-disabled {
  pointer-events: none;
}

/* 部分映射子工具栏（定稿 10.3）：与主工具栏同源定位体系（position absolute
   + 内联 translateX 居中），z-index 与主工具栏同级（子栏贴屏底、主栏上移让位
   ——「下方展开，不隐藏主工具栏」） */
.partial-bar-fixed {
  position: absolute;
  transform: translateX(-50%);
  z-index: 40;
}


/* ---------- 顶部功能条样式已随 S8 迁入 components/TopBar.vue ---------- */
</style>
