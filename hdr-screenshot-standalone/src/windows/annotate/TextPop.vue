<script setup lang="ts">
/**
 * 文字输入弹层 DOM 组件（批A 归位：自 OverlayWindow.vue 旧簇整迁——2026-10-13 定稿落地计划 1.0）
 *
 * 职责边界（归位地图）：
 * - 弹层 DOM 生命周期：定位（锚点中心，相对 result-wrap 百分比）+ textarea 输入
 *   事件上报 + 聚焦管理（r7 强化焦点兜底 3 帧重试）。
 * - 数据流（草稿状态/测量/确认/取消）由 useTextAnnotate 持有——本组件零业务
 *   状态，draft 为父组件 reactive 对象引用（v-model 直绑 draft.text 保留原 IME
 *   语义：组词期 Vue v-model 不更新）。
 */
import { nextTick, ref, watch } from "vue";
import { flog } from "../../flog";
import type { TextDraft } from "./useTextAnnotate";

const props = defineProps<{
  /** 文字草稿（父组件 useTextAnnotate 持有的 reactive 对象） */
  draft: TextDraft;
  /** 输入框动态样式（字号按画布显示比例换算 + 当前文字色，所见即所得）。
   * 2.3：caretColor 已移除——光标全后端 HDR 渲染（UI 覆盖层闪烁竖线），
   * DOM 原生光标必须透明（CSS caret-color: transparent）防双显。 */
  textStyle: { fontSize: string; color: string };
  /** 成品图物理宽高（定位百分比分母） */
  physW: number;
  physH: number;
}>();

const emit = defineEmits<{
  /** 输入事件（组词外 input / 组词期 compositionstart/update）：上报 DOM 实际值供测量 */
  measure: [domValue: string];
  /** 组词结束：上报 DOM 实际值（草稿回写 + 重测，r15 IME） */
  "composition-end": [domValue: string];
  /** 键盘事件（Enter 确认 / Esc 取消，组词门控在 useTextAnnotate.onTextKeydown） */
  keydown: [e: KeyboardEvent];
}>();

const taEl = ref<HTMLTextAreaElement | null>(null);

/** 可见即聚焦 + 3 帧重试（r7 强化焦点兜底）：pointerdown 打开弹层的经典陷阱
 * ——同一次点击的兼容 mousedown 随后落在非聚焦元素上，浏览器默认动作清掉
 * 刚取得的焦点（blur 秒杀输入框，用户看来「点了就关」）。弹层不再因 blur
 * 关闭（提交语义见 useTextAnnotate.onRootPointerdown），此处跨 3 帧重试把
 * 光标抢回来——焦点只在点击时被抢一次，抢回后输入即稳定。 */
watch(
  () => props.draft.visible,
  async (v) => {
    if (!v) return;
    await nextTick();
    let retry = 0;
    const retryFocus = () => {
      const ta = taEl.value;
      if (!ta || !props.draft.visible) return;
      if (document.activeElement !== ta) {
        flog(`[text] 输入框焦点丢失，重试 focus（第 ${retry + 1} 次）`);
        ta.focus();
      }
      if (++retry < 3) requestAnimationFrame(retryFocus);
    };
    requestAnimationFrame(retryFocus);
  }
);
</script>

<template>
  <!-- 文字输入弹层（锚点 = 成品图物理坐标 → wrap 百分比定位；Esc 取消
       输入不退出会话——文字输入焦点接管见 useTextAnnotate.openTextInput）。
       r14 统一：弹层外框 = recomputeTextRect 同公式 + 画布绿框同款外扩，
       输入期绿框与确认后画布绿框严格同几何；宽高随测量增长无上限截断 -->
  <div
    class="anno-text-pop"
    :style="{
      left: (draft.x / Math.max(1, physW)) * 100 + '%',
      top: (draft.y / Math.max(1, physH)) * 100 + '%',
      width: draft.popW + 'px',
      height: draft.popH + 'px',
    }"
    @pointerdown.stop
    @dblclick.stop
  >
    <textarea
      ref="taEl"
      v-model="draft.text"
      class="anno-text-input"
      :style="[textStyle, { lineHeight: draft.popLh + 'px' }]"
      rows="1"
      @input="emit('measure', ($event.target as HTMLTextAreaElement).value)"
      @keydown="emit('keydown', $event)"
      @compositionstart="emit('measure', ($event.target as HTMLTextAreaElement).value)"
      @compositionupdate="emit('measure', ($event.target as HTMLTextAreaElement).value)"
      @compositionend="emit('composition-end', ($event.target as HTMLTextAreaElement).value)"
    ></textarea>
  </div>
</template>

<style scoped>
/* D 标注文字输入弹层：锚点中心定位（相对 result-wrap，随成品图缩放）；
   r9 透明化（用户：不要白色背景框和文字引导，学 Snipaste 就地输入）——
   无框无底无 placeholder，文字直接落在画面上（透明 textarea 叠加显示，
   深描边 text-shadow 保证任意背景下可读；确认后 canvas 同描边渲染），
   输入即所见 */
.anno-text-pop {
  position: absolute;
  transform: translate(-50%, -50%);
  z-index: 5;
  /* 2.3 虚线框统一（2026-10-19 用户反馈「新建与确认后虚线框大小密度不统一」）：
     边框改由后端 UI 覆盖 Pass / Canvas renderSelection 画（草稿元素视为选中 id=-1
     → 与确认后同渲染器同参数·大小密度绝对一致）——DOM 不再画框（旧 CSS dashed
     图案/外扩 4px 与后端 [4/s,3/s]·pad 2/s 不一致）；padding 0 让内容区与
     元素外框严格对齐 */
  box-sizing: border-box;
  padding: 0;
  border: none;
  border-radius: 0;
  display: flex;
  align-items: center;
  justify-content: center;
}

.anno-text-input {
  width: 100%;
  height: 100%;
  padding: 0;
  border: none;
  border-radius: 0;
  background: transparent;
  /* r15 字体统一：输入显示与画布渲染/测量同栈（global.css --nahida-font-stack
     = render.ts ANNO_FONT_STACK），修复确认前后字形不一致 */
  font-family: var(--nahida-font-stack);
  box-shadow: none;
  /* color 由 textStyle 内联控制（跟样式面板当前颜色，
     不再固定米白——用户反馈「文字输入 UI 割裂」）；caret-color 恒透明（2.3
     光标全后端 HDR 渲染——DOM 光标隐藏防与后端绿色光标双显，实机反馈「俩
     光标重复」） */
  /* 字号由 textStyle 内联控制（跟样式面板当前字号，用户反馈：固定 28px
     与标注字号割裂）；line-height 由内联控制（撑满高度 = 垂直居中） */
  text-align: center;
  outline: none;
  resize: none;
  overflow: hidden;
  white-space: pre; /* 单行禁换行：宽度随测量增长，长文本横向延伸不折叠 */
  /* 2.3 零亮度跳变（2026-10-19）：文字与光标全部后端 HDR 渲染（草稿元素进 compose
     内容层 + UI 覆盖层闪烁光标）——textarea 彻底透明化（文字/光标/选区高亮全不可见），
     唯一作用 = 捕获键盘 + IME 组词；前端 8-bit DOM 显示预览会致回车瞬间亮度跳变=致命 */
  color: transparent;
  caret-color: transparent;
  -webkit-text-fill-color: transparent;
  text-shadow: none;
}

.anno-text-input::selection {
  background: transparent;
}

.anno-text-input::placeholder {
  color: transparent;
}
</style>
