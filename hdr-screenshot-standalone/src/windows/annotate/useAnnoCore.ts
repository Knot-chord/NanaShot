/**
 * 标注核心编排 composable（批B 归位：自 OverlayWindow.vue 旧簇整迁——
 * 2026-10-13 定稿落地计划 1.0「第5层重构·纯净归位」标注核心簇）
 *
 * 职责边界（归位地图）：
 * - 标注元素列表 + 选中态 + 当前工具 + 默认样式集（按工具分键）+ 样式面板开关；
 * - 快照式历史（AnnoHistory 非响应式 + historyVer 版本戳恢复响应式）与
 *   canUndo/canRedo 派生（工具栏禁用态）；
 * - D 标注事件（AnnotateCanvas 上报的父级裁决）：提交/选中/撤销/重做/工具切换；
 * - 样式读写唯一入口 setStyle（patch 字段按工具分派到元素字段；commit 完整
 *   入史 / live 只改不污历史）+ 橡皮擦大小（Ctrl+滚轮 / Alt+滚轮步进）；
 * - 会话生命周期 reset（回编辑态丢弃标注）/ resetSession（全新会话，id 计数器
 *   一并复位）。
 * - 零私有标注渲染：画布渲染归 AnnotateCanvas / render.ts；useAnnoStyle /
 *   useTextAnnotate 经 ctx 注入本模块状态（约束②：接口不变零返工）。
 */
import { computed, ref, type Ref } from "vue";
import { flog } from "../../flog";
import { AnnoHistory } from "./history";
import {
  loadAnnoStyles,
  resetAnnoIds,
  saveAnnoStyles,
  syncRectFromPts,
  type AnnoEl,
  type AnnoKind,
  type AnnoStyle,
  type AnnoStyleSet,
  type AnnoTool,
} from "./model";
import { clearMosaicCache, recomputeTextRect } from "./render";

/** 标注核心依赖注入（父组件状态与元素引用） */
export interface AnnoCoreCtx {
  /** 成品图物理尺寸（标注坐标空间基准；父持有 reactive，本模块只读） */
  phys: { w: number; h: number };
  /** 成品图容器元素（画布显示比例换算：clientWidth 不含 transform 的 layout 尺寸） */
  resultWrapEl: Ref<HTMLElement | null>;
}

export function useAnnoCore(ctx: AnnoCoreCtx) {
  // ---------- 状态（成品图物理像素坐标，与 AnnotateCanvas 同空间） ----------
  /** 标注元素列表 */
  const annoEls = ref<AnnoEl[]>([]);
  /** 当前选中元素（null = 无选中） */
  const selectedId = ref<number | null>(null);
  /** 当前标注工具（9 工具；会话开始默认矩形——不记忆上次模式，用户裁定） */
  const annoTool = ref<AnnoKind>("rectangle");
  /** 当前绘制样式（样式面板状态：色板 + 粗细/字号/透明度/马赛克块滑块。
   * 新建元素按工具分派字段（见 AnnotateCanvas newEl）；选中元素时面板直接
   * 改元素样式（用户反馈：标记要支持不同色彩、粗细等细节调整）） */
  const annoStyle = ref<AnnoStyleSet>(loadAnnoStyles()); // 样式记忆：初始值读持久化样式集（2026-10-12 升级为按工具分键）
  /** 样式面板浮层开关（工具栏 Ⓢ 样式按钮切换，Snipaste 语义） */
  const stylePanelOpen = ref(false);
  /** 快照式撤销/重做（非响应式：能力经 computed 暴露给工具栏） */
  const annoHistory = new AnnoHistory();
  /** 历史版本戳（批3，2026-10-06）：AnnoHistory 为纯 TS 快照栈、非响应式，
   * canUndo/canRedo computed 曾永久缓存（撤回/重做按钮状态不刷新）——每次
   * begin/commit/undo/redo/reset 后自增，computed 依赖它恢复响应式。 */
  const historyVer = ref(0);

  const canUndo = computed(() => {
    historyVer.value; // 版本戳依赖：历史栈变更后重算（响应式恢复，批3）
    return annoHistory.canUndo();
  });
  const canRedo = computed(() => {
    historyVer.value;
    return annoHistory.canRedo();
  });

  // ---------- D 标注事件（快照式历史分界点，见 AnnotateCanvas 注释） ----------
  function onCommitBegin() {
    annoHistory.begin(annoEls.value);
    historyVer.value++;
  }
  function onCommit(els: AnnoEl[]) {
    annoEls.value = els;
    annoHistory.commit(els);
    historyVer.value++;
  }
  function onSelect(id: number | null) {
    selectedId.value = id;
  }
  /** Delete 键删除当前选中元素（2026-11-08 用户要求：标记工具点击高亮后可删）：
   * 走快照历史标准链 begin→改列表→commit，可随既有撤销链恢复；删后清空选中
   * 防悬空 id（同 onUndo 语义）。无选中/列表已不含该 id（外部已删）no-op。 */
  function deleteSelected() {
    const id = selectedId.value;
    if (id == null || !annoEls.value.some((e) => e.id === id)) return;
    const next = annoEls.value.filter((e) => e.id !== id);
    annoHistory.begin(annoEls.value);
    annoEls.value = next;
    annoHistory.commit(next);
    historyVer.value++;
    selectedId.value = null;
    flog(`[anno] Delete 删除选中元素 id=${id}`);
  }
  function onUndo() {
    const els = annoHistory.undo();
    if (els) {
      annoEls.value = els;
      selectedId.value = null; // 撤销后旧选中 id 已失效，清空防悬空
    }
    historyVer.value++;
  }
  function onRedo() {
    const els = annoHistory.redo();
    if (els) {
      annoEls.value = els;
      selectedId.value = null;
    }
    historyVer.value++;
  }
  function onToolSelect(t: AnnoTool) {
    if (t === "undo") return onUndo();
    if (t === "redo") return onRedo();
    annoTool.value = t;
    flog(`[anno] 工具切换 → ${t}`);
  }

  // ---------- 样式读写（面板 patch 事件 → setStyle 唯一入口） ----------
  /** 橡皮擦 Ctrl+滚轮大小（AnnotateCanvas 上报）：仅默认样式，非标注数据不入史 */
  function onEraserSize(v: number) {
    annoStyle.value.eraser.eraserSize = v;
    saveAnnoStyles(annoStyle.value);
  }
  /** Alt+滚轮橡皮擦半径步进（全局滚轮兜底分支；画布上 Alt+滚轮已由
   * AnnotateCanvas 消费并即时重绘指示圈）：仅默认样式（与 onEraserSize/
   * 样式面板档位同语义：非标注数据不入史） */
  function stepEraserSize(delta: number) {
    const cur = annoStyle.value.eraser.eraserSize;
    annoStyle.value.eraser.eraserSize = Math.min(96, Math.max(8, cur + delta));
    saveAnnoStyles(annoStyle.value);
  }

  /** 面板修改目标元素（有选中元素 → 面板修改直接作用于该元素） */
  function styleTargetEl(): AnnoEl | null {
    if (selectedId.value == null) return null;
    return annoEls.value.find((e) => e.id === selectedId.value) ?? null;
  }

  /** 面板分派目标 kind（选中元素优先，否则当前工具） */
  const styleKind = computed<AnnoKind>(() => styleTargetEl()?.kind ?? annoTool.value);

  /** 样式变更统一入口：mode=commit 完整入史（颜色点击/滑块提交）；
   * mode=live 只改（滑块拖动中——begin 已由 onSliderDown 发出，避免历史栈污染）。
   * Snipaste 语义（2026-08-31 用户反馈「画好后调整粗细，再画一个又还原回去」）：
   * 面板修改**始终同步到绘制默认样式**——选中元素时既改该元素也更新默认值，
   * 下一个新元素继承最新选择（patch 字段名与 AnnoStyle 一一对应，直接归并）。 */
  function setStyle(
    patch: Partial<AnnoStyle>,
    mode: "commit" | "live" = "commit"
  ) {
    // 面板修改恒写当前工具样式（2026-10-12 用户裁定：一个标记功能一个样式，
    // 切换工具互不干扰——不再写全局共享对象）
    annoStyle.value[styleKind.value] = { ...annoStyle.value[styleKind.value], ...patch };
    saveAnnoStyles(annoStyle.value); // 样式记忆（2026-09-02 批 3）：面板修改即写
    const el = styleTargetEl();
    if (!el) return;
    if (mode === "commit") {
      annoHistory.begin(annoEls.value);
      historyVer.value++;
    }
    const next = annoEls.value.map((e) => {
      if (e.id !== el.id) return e;
      const c = { ...e };
      // 2.4 亮度：全类型通用分派（元素级标量·同名字段·与工具无关）
      if (patch.brightness !== undefined) c.brightness = patch.brightness;
      if (c.kind === "text") {
        if (patch.textColor !== undefined) c.color = patch.textColor;
        if (patch.textSize !== undefined) {
          // PS 语义（r10 D）：字号变更 = 重算外框（字体测量公式与新建同源），
          // 中心锚定——文字渲染以中心为锚，外框中心保持不动
          const cx = c.x + c.w / 2;
          const cy = c.y + c.h / 2;
          recomputeTextRect(c, patch.textSize);
          c.x = Math.max(0, cx - c.w / 2);
          c.y = Math.max(0, cy - c.h / 2);
        }
        if (patch.opacity !== undefined) c.opacity = patch.opacity;
      } else if (c.kind === "highlight") {
        if (patch.highlightColor !== undefined) c.color = patch.highlightColor;
        if (patch.highlightOpacity !== undefined) c.opacity = patch.highlightOpacity;
        if (patch.hlShape !== undefined) {
          c.hlShape = patch.hlShape;
          // 最佳拟合（r14 用户要求「自由形状转为椭圆或方形时，取最佳拟合的
          // 大小和位置，其他的值不动」）：free → rect/ellipse 时按 pts 轨迹
          // 重算外接矩形（绘制时外框可能未同步），颜色/不透明度等其余字段不动
          if (patch.hlShape !== "free" && c.pts?.length) {
            syncRectFromPts(c);
          }
        }
      } else if (c.kind === "mosaic") {
        if (patch.mosaicBlock !== undefined) c.strokeWidth = patch.mosaicBlock;
      } else {
        if (patch.color !== undefined) c.color = patch.color;
        if (patch.strokeWidth !== undefined) c.strokeWidth = patch.strokeWidth;
        if (patch.dashed !== undefined) c.dashed = patch.dashed;
        if (patch.opacity !== undefined) c.opacity = patch.opacity;
        if (patch.arrowDouble !== undefined && c.kind === "arrow") c.double = patch.arrowDouble;
      }
      return c;
    });
    annoEls.value = next;
    if (mode === "commit") {
      annoHistory.commit(next);
      historyVer.value++;
    }
  }

  /** 样式面板 patch 事件 → setStyle（批A 归位：面板纯 UI 组件，写逻辑唯一入口在此） */
  function onStylePatch(patch: Partial<AnnoStyle>, mode: "commit" | "live") {
    setStyle(patch, mode);
  }

  /** 当前工具样式（AnnotateCanvas 新元素工厂数据源；annoStyle 按工具分键后
   * 取当前工具的一份——2026-10-12 用户裁定：一个标记功能一个样式） */
  function currentToolStyle(): AnnoStyle {
    return annoStyle.value[annoTool.value];
  }

  /** 双击元素：形状组切虚线（文字重编辑由父组件编排转发 openTextInput——
   * 跨核心/文字两簇，不在此收口） */
  function toggleDashed(el: AnnoEl) {
    const next = annoEls.value.map((e) =>
      e.id === el.id ? { ...e, dashed: !e.dashed } : e
    );
    annoHistory.begin(annoEls.value);
    annoEls.value = next;
    annoHistory.commit(next);
    historyVer.value++;
  }

  /** 画布显示比例（画布显示宽 / 物理宽）：文字输入框字号换算用——输入框
   * 视觉 = 画布文字视觉 = textSize × 比例 × zoom（2026-09-03 r11 用户反馈
   * 「文字打出来大小正常，点击其他位置后就缩的很小」根因：输入框字号按
   * CSS 像素直接取 textSize，而画布文字按物理像素绘制后再被 result-wrap
   * transform 缩放——大选区自适应缩小（resultTarget scale<1）时两者视觉
   * 不一致，确认后文字“变小”。输入框字号按画布显示比例换算后，输入所见
   * 即确认所得。clientWidth 不含 transform（layout 尺寸），正是画布 CSS
   * 宽/物理宽比值。 */
  function annoCanvasDispScale(): number {
    const w = ctx.resultWrapEl.value;
    if (!w || ctx.phys.w <= 0) return 1;
    return Math.max(0.05, w.clientWidth / ctx.phys.w);
  }

  // ---------- 会话生命周期 ----------
  /** 回编辑态丢弃标注（resetToEdit 清空段）：对齐 Snipaste 重选语义——切形状/
   * 模式 = 重新开始截图，本次标注整体作废；样式读回持久化（样式记忆不丢）。 */
  function reset() {
    annoEls.value = [];
    selectedId.value = null;
    annoTool.value = "rectangle";
    annoStyle.value = loadAnnoStyles(); // 样式记忆（2026-09-02 批 3）：会话重置读回持久化样式
    stylePanelOpen.value = false;
    clearMosaicCache();
    annoHistory.reset();
    historyVer.value++;
  }

  /** 全新会话复位（overlay-session-reset）：不记忆上次模式（用户裁定），
   * id 计数器一并复位（跨会话元素 id 从零起）。historyVer 自增由 reset
   * 统一承担——顺带修复旧实现「会话重置不刷新 canUndo 派生」的瑕疵。 */
  function resetSession() {
    reset();
    resetAnnoIds();
  }

  return {
    // 状态
    annoEls,
    selectedId,
    annoTool,
    annoStyle,
    stylePanelOpen,
    annoHistory,
    historyVer,
    canUndo,
    canRedo,
    // D 事件
    onCommitBegin,
    onCommit,
    onSelect,
    deleteSelected,
    onUndo,
    onRedo,
    onToolSelect,
    // 样式读写
    styleTargetEl,
    styleKind,
    setStyle,
    onStylePatch,
    currentToolStyle,
    onEraserSize,
    stepEraserSize,
    toggleDashed,
    annoCanvasDispScale,
    // 会话生命周期
    reset,
    resetSession,
  };
}
