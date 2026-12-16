/**
 * 文字标注编排 composable（批A 归位：自 OverlayWindow.vue 旧簇整迁——2026-10-13 定稿落地计划 1.0）
 *
 * 职责边界（归位地图）：
 * - 文字输入草稿状态 + 测量/确认/取消/键处理/弹层外提交的**数据流**；
 *   DOM 生命周期（textarea 聚焦与 3 帧重试、输入事件上报）由 TextPop.vue 持有。
 * - 标注数据写入（新建/重编辑元素 + 快照历史）经 ctx 注入的父级状态执行，
 *   本模块零私有标注状态——写口径与父组件 setStyle 同源（批B 一并归 useAnnoCore）。
 * - 弹层外按下 = 提交草稿（r7 换思路，Snipaste 同款语义）：blur 不再关弹层，
 *   点弹层外任意处提交当前文字、本次点击继续其本来目标（如画新形状）。
 *   挂在根元素 capture 相位（onRootPointerdown）。
 */
import { computed, nextTick, onUnmounted, reactive, ref, watch, type Ref } from "vue";
import { flog } from "../../flog";
import { AnnoHistory } from "./history";
import { allocAnnoId, type AnnoEl, type AnnoStyle } from "./model";
import { ANNO_FONT_STACK, recomputeTextRect, type CaretRect } from "./render";

/** 文字输入草稿（锚点 = 成品图物理坐标；editingId 非空 = 重编辑） */
export interface TextDraft {
  visible: boolean;
  x: number;
  y: number;
  editingId: number | null;
  text: string;
  /** 2.3 显示文本 = DOM 实际值（IME 组词期含拼音字母·textDraft.text 滞后）——
   *  草稿由后端 HDR 渲染·此值即下发文本（与 v-model 隔离·不干扰 IME 语义） */
  dispText: string;
  /** 2.3 测量物理尺寸（onTextInput 同 recomputeTextRect 公式·后端草稿元素几何源） */
  wPhys: number;
  hPhys: number;
  twPhys: number;
  /** popW/popH/popLh（r14 弹层统一）：弹层外框显示尺寸（css px）与行高——
   *  按 recomputeTextRect 同公式（物理外框 + 画布绿框外扩 pad）换算，输入期
   *  绿框与确认后画布绿框严格同几何，长文本宽度随测量增长无上限截断 */
  popW: number;
  popH: number;
  popLh: number;
}

/** 文字编排依赖注入（父组件状态与工具函数） */
export interface TextAnnotateCtx {
  /** 标注元素列表（新建/重编辑写入） */
  els: Ref<AnnoEl[]>;
  /** 当前文字默认样式（text 工具分键；新建元素样式源） */
  textStyle: () => AnnoStyle;
  /** 快照式历史栈 */
  history: AnnoHistory;
  /** 历史版本戳（begin/commit 后自增恢复响应式） */
  historyVer: Ref<number>;
  /** 当前选中元素 id（新建文字选中） */
  selectedId: Ref<number | null>;
  /** 画布显示比例（输入框字号视觉换算，父组件 annoCanvasDispScale） */
  dispScale: () => number;
  /** blur 退出豁免（输入焦点切换/IME 窗口期不得误触失焦退出） */
  armBlurExempt: (ms: number) => void;
}

/** 文字测量 canvas 上下文（模块级单例：measureText 无状态，免每次输入重建） */
let mctx: CanvasRenderingContext2D | null = null;
function measureCtx(): CanvasRenderingContext2D | null {
  if (!mctx) mctx = document.createElement("canvas").getContext("2d");
  return mctx;
}

export function useTextAnnotate(ctx: TextAnnotateCtx) {
  const textDraft = reactive<TextDraft>({
    visible: false,
    x: 0,
    y: 0,
    editingId: null,
    text: "",
    dispText: "",
    wPhys: 0,
    hPhys: 0,
    twPhys: 0,
    popW: 0,
    popH: 0,
    popLh: 0,
  });

  // ---------- 2.3 光标闪烁（后端 UI 覆盖层画·平滑波形相位源） ----------
  /** 光标相位时间戳（16ms tick 刷新·caretRect computed 依此算 alpha——渐变段
   * 60fps 平滑；全亮/全灭段 alpha 恒定·AnnoSig 去重零重绘） */
  const caretTick = ref(0);
  let caretTimer: number | null = null;
  watch(
    () => textDraft.visible,
    (v) => {
      if (v) {
        caretTick.value = performance.now();
        caretTimer = window.setInterval(() => {
          caretTick.value = performance.now();
        }, 16);
      } else {
        if (caretTimer != null) {
          clearInterval(caretTimer);
          caretTimer = null;
        }
      }
    }
  );

  // 组件卸载时清光标闪烁定时器（草稿中卸载不泄漏 16ms interval）
  onUnmounted(() => {
    if (caretTimer != null) {
      clearInterval(caretTimer);
      caretTimer = null;
    }
  });

  /** cos 缓动（0→1 平滑渐变·渐变段无阶跃）。 */
  function easeInOut(x: number): number {
    return (1 - Math.cos(Math.PI * x)) / 2;
  }

  /** 光标闪烁波形（2026-10-19 终版·深度学习 macOS/Monaco/VS Code/JetBrains 结论）：
   * 周期 1.2s 四段式——渐亮 12.5%（150ms）→ 全亮 50%（600ms）→ 渐灭 12.5%
   * （150ms）→ **全灭 25%（300ms·alpha=0 完全暗下去）**。设计要点：①点亮/熄灭均
   * cos 缓动（无硬切——旧版「突然亮了」）；②有清晰全灭段（用户要求「完全暗下
   * 去」——上一版保底 0.2 呼吸无全灭 = 幽灵诡异感）；③全亮段占一半（光标大部
   * 分时间清晰可读）；④周期 1.2s 对齐主流平滑光标（VS Code smooth 1.2s·Monaco
   * 默认 530ms 硬切·macOS on/off 分段各约 500ms·灭到 0 是各平台共识）。 */
  function caretAlpha(now: number): number {
    const T = 1200;
    const t = (now % T) / T;
    if (t < 0.125) return easeInOut(t / 0.125); // 渐亮 0→1
    if (t < 0.625) return 1; // 全亮
    if (t < 0.75) return 1 - easeInOut((t - 0.625) / 0.125); // 渐灭 1→0
    return 0; // 全灭（完全暗下去）
  }

  /** 文字输入框动态样式（跟样式面板当前字号/颜色；字号按画布显示比例换算——
   * 输入框视觉与画布文字视觉一致，所见即所得；颜色跟随消除「输入框与标注
   * 割裂」）。2.3：caretColor 不再下发——光标全后端 HDR 渲染（UI 覆盖层闪烁
   * 竖线），DOM 原生光标必须彻底隐藏（CSS caret-color: transparent），否则与
   * 后端光标双显重复（实机反馈「俩光标重复」）。 */
  const textInputStyle = computed(() => {
    const st = ctx.textStyle();
    const k = ctx.dispScale();
    return {
      fontSize: `${Math.max(8, st.textSize * k)}px`,
      color: st.textColor,
    };
  });

  /** 输入事件统一入口（TextPop @input/@compositionstart/update 上报）：
   * r14 弹层统一——测量用**物理字号**与 recomputeTextRect 同公式（外框 = 文本
   * 宽 + 字高余量；高 = 字号 ×1.5），再按画布显示比例换算 css px。弹层外框
   * 外扩 pad（画布绿框同款外扩 2 物理像素 ×2）——输入期绿框与确认后画布
   * 绿框严格同几何（用户反馈「确定前后不统一」根治）。长文本宽度随测量
   * 增长，无 640px 上限截断（用户反馈「输入多了显示不下」根治）。
   * r15 IME：组词期 Vue 3 v-model 不更新（composition 语义）——测量用 DOM
   * 实际值（含拼音字母/未上屏候选），防虚线框截断拼音；空值回退占位符。 */
  function onTextInput(domValue?: string) {
    const st = ctx.textStyle();
    const mc = measureCtx();
    if (!mc) return;
    const fs = Math.max(8, st.textSize); // 物理字号
    // 2.3：显示文本 = DOM 实际值（IME 组词期含拼音·草稿后端渲染用）；
    // textDraft.text 仍由 v-model 持有（IME 语义不干扰）。
    if (domValue != null) textDraft.dispText = domValue;
    // 与画布渲染同栈（ANNO_FONT_STACK）——测量/渲染/输入显示三端一致
    mc.font = `${fs}px ${ANNO_FONT_STACK}`;
    const tw = mc.measureText(textDraft.dispText || "…").width;
    const wPhys = Math.max(60, Math.ceil(tw + fs * 0.9)); // recomputeTextRect 同公式
    const hPhys = Math.ceil(fs * 1.5);
    // 2.3：物理尺寸入草稿（后端草稿元素几何源——与确认后 recomputeTextRect
    // 完全同公式 → 输入→确认零几何跳变）
    textDraft.wPhys = wPhys;
    textDraft.hPhys = hPhys;
    textDraft.twPhys = tw;
    const k = ctx.dispScale();
    // 弹层外框 = 物理外框 + 画布绿框同款外扩 pad 2px×2；border-box 含 1.5px 边框
    textDraft.popW = (wPhys + 4) * k;
    textDraft.popH = (hPhys + 4) * k;
    textDraft.popLh = hPhys * k; // 行高撑满高度 = 文本垂直居中（text-align center 水平居中）
  }

  /** 输入法组词结束（r15 IME）：个别输入法（如微软拼音）compositionend 先于
   * 最终 input 事件到达——以 DOM 实际值回写草稿并重测尺寸，防最后一次
   * 上屏宽度未计入弹层外框。同时修正组词期草稿与 DOM 的偏差（确认时以
   * DOM 为准，此处保证二者一致）。 */
  function onTextCompositionEnd(domValue: string) {
    textDraft.text = domValue;
    onTextInput(domValue);
  }

  /** 文字工具点击（新建）/ 双击文字（重编辑）：弹输入框。零钩子架构（2026-09-01）：
   * Esc 取消输入由 textarea @keydown.esc.prevent 自处理（页面 keydown 层
   * textDraft.visible 早退，不冲突）；同步豁免失焦——textarea 聚焦/输入法切换
   * 可能产生瞬时 blur，不得误退出。DOM 聚焦与 3 帧重试由 TextPop watch
   * visible 处理（r7 强化焦点兜底保留原语义）。 */
  async function openTextInput(
    x: number,
    y: number,
    editingId: number | null,
    text: string
  ) {
    flog(
      `[text] 打开文字输入 pos=(${x.toFixed(1)},${y.toFixed(1)}) editing=${editingId} text="${text}"`
    );
    textDraft.x = x;
    textDraft.y = y;
    textDraft.editingId = editingId;
    textDraft.text = text;
    textDraft.dispText = text; // 2.3：显示文本初始化（重编辑预填同步）
    textDraft.visible = true;
    await nextTick();
    onTextInput(textDraft.text); // r14 弹层统一：初始尺寸按同公式一次算定（重编辑预填文本）
    ctx.armBlurExempt(2000);
  }

  /** 文字输入键盘处理（r5a 根治「文字功能没用」）：中文输入法组词中按 Enter 是
   * 提交候选——旧写法 @keydown.enter.exact.prevent 无 isComposing 门控，
   * preventDefault 阻断 IME 提交且立即 confirmText（组词未入 textDraft 恒为空）
   * 弹层关闭、文字丢失，中文用户每次 Enter 都白输。组词态（isComposing /
   * keyCode 229）一律放行交 IME；仅组词外的纯 Enter 确认、Esc 取消。 */
  function onTextKeydown(e: KeyboardEvent) {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey) {
      e.preventDefault();
      void confirmText();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      void cancelText();
    }
  }

  /** 文字确认（Enter / 弹层外点击）：空文本 = 新建丢弃、重编辑保留原样。
   * r15 IME：确认以草稿文本为准（input/compositionend 已保证草稿与 DOM 一致
   * ——组词期 v-model 滞后、compositionend 回写、组词外 input 同步）。 */
  async function confirmText() {
    if (!textDraft.visible) return;
    const t = textDraft.text.trim();
    flog(`[text] 文字确认 text="${t}" editing=${textDraft.editingId}`);
    const id = textDraft.editingId;
    const ax = textDraft.x;
    const ay = textDraft.y;
    textDraft.visible = false;
    textDraft.text = "";
    textDraft.editingId = null;
    if (!t) return;
    const textStyle = ctx.textStyle();
    if (id == null) {
      // 新建：锚点为中心的文字元素——外接矩形由 recomputeTextRect 动态测量
      // （用户反馈：固定 120×48 外接矩形 + 28px 输入框与标注字号割裂；字号/颜色
      // 跟样式面板当前值，所见即所得；测量公式与 setStyle/resize 共用——PS 语义
      // 唯一尺寸源，r10 D）
      const fontSize = textStyle.textSize;
      const el: AnnoEl = {
        id: allocAnnoId(),
        kind: "text",
        x: ax,
        y: ay,
        w: 0,
        h: 0,
        color: textStyle.textColor,
        strokeWidth: textStyle.strokeWidth,
        opacity: 1,
        text: t,
        fontSize,
      };
      recomputeTextRect(el, fontSize);
      el.x = Math.max(0, ax - el.w / 2);
      el.y = Math.max(0, ay - el.h / 2);
      const next = [...ctx.els.value, el];
      ctx.history.begin(ctx.els.value);
      ctx.els.value = next;
      ctx.history.commit(next);
      ctx.historyVer.value++;
      ctx.selectedId.value = el.id;
    } else {
      const next = ctx.els.value.map((e) => {
        if (e.id !== id) return e;
        const c = { ...e, text: t };
        // PS 语义（r10 D）：文本变更后外框重测（中心锚定，与 setStyle 同款）
        const cx = c.x + c.w / 2;
        const cy = c.y + c.h / 2;
        recomputeTextRect(c, c.fontSize ?? textStyle.textSize);
        c.x = Math.max(0, cx - c.w / 2);
        c.y = Math.max(0, cy - c.h / 2);
        return c;
      });
      ctx.history.begin(ctx.els.value);
      ctx.els.value = next;
      ctx.history.commit(next);
      ctx.historyVer.value++;
    }
  }

  /** 文字取消（Esc）：不产生任何历史记录 */
  async function cancelText() {
    if (!textDraft.visible) return;
    flog("[text] 文字取消（Esc）");
    textDraft.visible = false;
    textDraft.text = "";
    textDraft.editingId = null;
  }

  /** 弹层外按下 = 提交草稿（r7 换思路，Snipaste 同款语义）：blur 不再关弹层
   * （blur 秒杀输入框的元凶，见 TextPop 焦点兜底注释），点弹层外任意处
   * 提交当前文字、本次点击继续其本来目标（如画新形状）。挂在根元素 capture
   * 相位：先于一切子级处理器执行，草稿提交后交互无缝继续。 */
  function onRootPointerdown(e: PointerEvent) {
    if (!textDraft.visible) return;
    const t = e.target as HTMLElement | null;
    if (t && t.closest(".anno-text-pop")) return; // 弹层内（输入框/容器）：继续输入
    flog("[text] 弹层外按下：提交文字草稿");
    void confirmText();
  }

  /** 文字工具点击/双击文字（AnnotateCanvas @text-at 转发） */
  function onTextAt(x: number, y: number, editingId: number | null) {
    const el =
      editingId == null ? null : ctx.els.value.find((e) => e.id === editingId);
    flog(`[text] text-at 事件到达 editing=${editingId} 弹层当前可见=${textDraft.visible}`);
    void openTextInput(x, y, editingId, el?.text ?? "");
  }

  // ---------- 2.3 草稿后端渲染源（零亮度跳变收口） ----------
  /** 草稿文字元素（固定负 id·不占持久 id 空间）：visible 期后端 compose 内容层
   * 当临时元素渲染（与确认态同一 DWrite 渲染·HDR 亮度一致——前端 8-bit DOM
   * 显示预览会致回车瞬间亮度跳变=致命）。几何 = 测量物理值（同 recomputeTextRect
   * 公式）·确认后正式元素同公式重测 → 零几何/亮度跳变。 */
  const draftTextEl = computed<AnnoEl | null>(() => {
    if (!textDraft.visible || !textDraft.wPhys || !textDraft.hPhys) return null;
    const st = ctx.textStyle();
    return {
      id: -1,
      kind: "text",
      x: Math.max(0, textDraft.x - textDraft.wPhys / 2),
      y: Math.max(0, textDraft.y - textDraft.hPhys / 2),
      w: textDraft.wPhys,
      h: textDraft.hPhys,
      color: st.textColor,
      strokeWidth: 0,
      opacity: 1,
      text: textDraft.dispText || "",
      fontSize: st.textSize,
      brightness: st.brightness ?? 1, // 2.4：输入期预览与确认后同亮度（零跳变）
    };
  });

  /** 光标矩形（成品图物理像素·w 反补偿）：文本右端外侧闪烁竖线（间隙 2px
   * 屏幕距离·实机反馈「和文字拉开一点距离」）——visible+alpha>0 相位才非空（Some/None 驱动后端闪烁重绘·alpha 逐拍变化 = 平滑闪烁；全灭段
   * caret=None·AnnoSig 去重零重绘）。颜色 = 样式面板文字色（与标注同语言·
   * 2026-10-19 用户裁定不统一草绿）。高度 = 行高 1.2em 垂直居中于锚点（实机
   * 反馈「顶格」：旧版 h=hPhys 顶满弹层上下虚线框）。 */
  const caretRect = computed<CaretRect | null>(() => {
    if (!textDraft.visible || !textDraft.hPhys) return null;
    const alpha = caretAlpha(caretTick.value);
    if (alpha <= 0.02) return null; // 全灭相位：无光标（完全暗下去 + 省重绘）
    const k = Math.max(0.05, ctx.dispScale());
    const st = ctx.textStyle();
    const fs = Math.max(8, st.textSize);
    const caretH = Math.min(textDraft.hPhys, fs * 1.2);
    const caretW = Math.max(1.5, 2 / k); // 反补偿：屏幕观感 2px 恒定（VS Code editor.cursorWidth=2 推荐值）
    const gap = 2 / k; // 光标与文本右端间隙（屏幕观感 2px·实机反馈「和文字拉开一点距离」）
    return {
      x: textDraft.x + textDraft.twPhys / 2 + gap,
      y: textDraft.y - caretH / 2,
      w: caretW,
      h: caretH,
      color: st.textColor,
      alpha,
      brightness: st.brightness ?? 1, // 2.4：光标与当前文字同亮度
    };
  });

  return {
    textDraft,
    textInputStyle,
    onTextInput,
    onTextCompositionEnd,
    onTextKeydown,
    openTextInput,
    confirmText,
    cancelText,
    onRootPointerdown,
    onTextAt,
    draftTextEl,
    caretRect,
  };
}
