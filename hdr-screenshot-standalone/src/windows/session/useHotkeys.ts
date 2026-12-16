// S5 拆解（god-file 拆解计划）：键盘域——全局 keydown/keyup 处理（Esc 退出/
// Shift·Alt 页面直收）+ Shift 状态变化即时重算。
// 自 OverlayWindow.vue #11 键盘区块原样搬迁（纯搬移零行为变化）·批B 范式：
// 顶层解构同名 = 全部消费点零改动。S7 事件注册随域迁：keydown/keyup 注册与
// 反注册 + 取色 Esc 弹回面板包装一并迁入本域（原顶层 onMounted/onUnmounted
// 注册——独立事件无顺序敏感，纯搬移零行为变化）。
// 2026-10-20 行为修改（S5 验收后用户三轮裁定）：取色模式 Esc = 只取消取色
// 留在会话（面板由顶层弹回）；非取色 Esc = 退出会话；文字输入中 Esc 取消
// 输入早退不变（三态区分互不撞）；长按 Esc 自动重复只处理首击（防连发全退）。
import { onMounted, onUnmounted } from "vue";
import type { Ref } from "vue";

export interface UseHotkeysCtx {
  /** 选区域（useSelection 产物）：Shift/Alt 状态 + 拖拽重算 */
  shiftHeld: Ref<boolean>;
  sel: { active: boolean };
  dragState: Ref<string>;
  dragOrigin: { px: number; py: number; x: number; y: number; w: number; h: number };
  lastPtr: { x: number; y: number };
  applyDrawMove: (px: number, py: number, shiftKey: boolean) => void;
  applyResizeMove: (
    px: number,
    py: number,
    k: string,
    o: { x: number; y: number; w: number; h: number },
    shiftKey: boolean
  ) => void;
  onKeyAltChange: (down: boolean) => void;
  /** 会话域（S6 拆）：完成态标志 + 退出会话 */
  confirmed: Ref<boolean>;
  dismiss: () => Promise<void>;
  /** Enter = 确认（2026-12-09 用户要求）：按当前捕获模式落到同一条确认入口
   * （窗口/全屏/选区由会话域派发，键盘不是第二条确认路径） */
  onConfirmKey: () => void;
  /** 文字/取色编排（useTextAnnotate/useAnnoStyle 产物）：Esc 早退/全退分支 */
  textDraftVisible: () => boolean;
  colorPicking: () => boolean;
  cancelPick: () => void;
  /** 部分映射域（usePartialMapping 产物）：Shift 即时重算 */
  onPartialShiftChange: () => void;
  /** Delete 键删除通道（2026-11-08 用户要求：两类对象点击高亮后可删）：
   * partialActive 裁决互斥——标定选择期删选中的部分映射区域，否则删选中的
   * 标注元素（无选中时两侧自身 no-op） */
  partialActive: () => boolean;
  deletePartialSelected: () => void;
  deleteAnnoSelected: () => void;
  /** 顶层装配状态（样式面板开关 ref）：取色 Esc 取消后弹回面板（S7 事件注册
   * 随域迁：包装与注册一并迁入本域，面板弹回逻辑照搬顶层 onKeydown 包装） */
  stylePanelOpen: Ref<boolean>;
}

export function useHotkeys(ctx: UseHotkeysCtx) {
  function onKeydown(e: KeyboardEvent) {
    if (e.key === "Escape") {
      // 键盘自动重复防护：长按 Esc 只处理首击——否则第一击取消取色、紧跟的
      // 自动重复第二击即退会话 = 「esc 还是全退了」（用户反馈根因之一）
      if (e.repeat) return;
      // 文字输入中：Esc 取消输入不退出会话（textarea 自带 @keydown.esc = cancelText
      // 并 stopPropagation，页面层早退不触发全局退出）——与取色 Esc/会话退出
      // Esc 区分，互不撞
      if (ctx.textDraftVisible()) return;
      // 取色模式（2026-10-20 终裁定）：Esc 只取消取色留在会话（样式面板由
      // 顶层 onKeydown 包装弹回）——不退出会话
      if (ctx.colorPicking()) {
        e.stopPropagation();
        ctx.cancelPick();
        return;
      }
      e.stopPropagation();
      void ctx.dismiss();
    } else if (e.key === "Delete") {
      // 点击高亮对象删除（2026-11-08 用户要求）：文字输入中 Delete 是编辑
      // 按键，必须早退（本监听 capture 前置先于 textarea，不拦即误删元素）；
      // 取色中同样忽略（与 Esc 三态区分同护栏风格）
      if (ctx.textDraftVisible() || ctx.colorPicking()) return;
      if (ctx.partialActive()) ctx.deletePartialSelected();
      else ctx.deleteAnnoSelected();
    } else if (e.key === "Enter") {
      // Enter = 确认（2026-12-09 用户要求：框选完直接回车，不用挪鼠标去点 ✓）。
      // 三态护栏与 Esc/Delete 同风格：文字输入中 Enter 是换行（textarea 自带处理，
      // 不拦）；取色中忽略；长按自动重复只处理首击（防连发多确认）。
      // 其余情况交给会话域——只有 ready 能确认，在途/完成态由状态表拒绝，
      // 这里不重复判条件（否则又是一套并行口径）。
      if (ctx.textDraftVisible() || ctx.colorPicking()) return;
      if (e.repeat) return;
      e.preventDefault();
      ctx.onConfirmKey();
    } else if (e.key === "Shift") {
      // Shift 状态页面直收（去钩子化：钩子广播链路退役）——拖拽中按下/松开即时重算
      // 选区几何（等比/45° 吸附），不等指针移动（用户要求：Shift 刷新要及时）
      onShiftChange(true);
    } else if (e.key === "Alt") {
      // Alt 状态页面直收（触控板手势兑底，2026-10-09）：keydown 到达即置按住态，
      // onWheel 用它兑底 WebView2 丢修饰键的合成滚轮事件。
      ctx.onKeyAltChange(true);
    }
  }

  function onKeyup(e: KeyboardEvent) {
    if (e.key === "Shift") onShiftChange(false);
    if (e.key === "Alt") {
      // 松开后保留 800ms 宽限窗口（惯性滚动尾部事件仍判按住），见 altActive
      ctx.onKeyAltChange(false);
    }
  }

  /** Shift 状态变化：更新状态 + 拖拽中用最近一次指针位置立即重算选区（框选等比、
   * 标注层直线/45° 吸附共享 shiftHeld）。重复状态忽略（键盘自动重复） */
  function onShiftChange(down: boolean) {
    if (ctx.shiftHeld.value === down) return;
    ctx.shiftHeld.value = down;
    if (ctx.confirmed.value || !ctx.sel.active) return;
    if (ctx.dragState.value === "draw") {
      ctx.applyDrawMove(ctx.lastPtr.x, ctx.lastPtr.y, ctx.shiftHeld.value);
    } else if (
      ctx.dragState.value !== "none" &&
      ctx.dragState.value !== "move" &&
      ctx.dragState.value !== "free-draw"
    ) {
      ctx.applyResizeMove(
        ctx.lastPtr.x,
        ctx.lastPtr.y,
        ctx.dragState.value,
        ctx.dragOrigin,
        ctx.shiftHeld.value
      );
    }
    // 部分映射调整/框选会话中的 Shift 即时重算（与选区同口径；模块内自行
    // 判断会话是否活跃，无会话时 no-op——部分映射期 dragState 恒为 none，
    // 上方选区分支不会误触）
    ctx.onPartialShiftChange();
  }

  /** 键盘事件包装（2026-10-20 终裁定）：取色模式 Esc 取消取色后弹回样式面板——
   * 与 onPickDown 定色弹回同口径；S7 起 keydown 事件注册即本包装（原顶层
   * onKeydown 包装照搬） */
  function onKeydownWrapped(e: KeyboardEvent) {
    const wasPicking = ctx.colorPicking();
    onKeydown(e);
    if (wasPicking && !ctx.colorPicking()) {
      ctx.stylePanelOpen.value = true;
    }
  }

  // S7 事件注册随域迁：keydown（capture 前置拦截，与顶层注册同参）/keyup
  // 注册与反注册迁入本域（原顶层 onMounted/onUnmounted 注册照搬）
  onMounted(() => {
    window.addEventListener("keydown", onKeydownWrapped, true);
    window.addEventListener("keyup", onKeyup);
  });
  onUnmounted(() => {
    window.removeEventListener("keydown", onKeydownWrapped, true);
    window.removeEventListener("keyup", onKeyup);
  });

  return { onKeydown, onKeyup };
}
