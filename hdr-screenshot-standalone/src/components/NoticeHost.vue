<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { dismissNotice, useNotices, type NoticeAction } from "../notice";
import { Motion } from "../motion";

const props = withDefaults(
  defineProps<{
    variant?: "settings" | "overlay";
    /** 覆盖层：由落点屏逐屏帧（ScreenUi）算出的统一 placement：
     *  - left/top：CSS 锚点（视觉底边中点；提示锚在该点上方居中生长）
     *  - scale：该屏帧的 cssScale（逻辑尺寸 → CSS）
     *  - maxWidth：逻辑宽上限（元素内排版单位，随 scale 缩放）
     *  覆盖层只用此 placement，不再相对并集视口 bottom/left 自算（D39）。 */
    placement?:
      | {
          left: number;
          top: number;
          scale: number;
          maxWidth: number;
        }
      | null;
  }>(),
  { variant: "settings" }
);
const { current } = useNotices();
const detailOpen = ref(false);
// 换一条提示就收起详情（否则上一条的详情会挂在新提示下面）
watch(
  () => current.value?.id,
  () => {
    detailOpen.value = false;
  }
);
const overlayStyle = computed(() => ({
  ...(props.variant === "overlay" && props.placement
    ? {
        // 布局锚在 0,0（避免绝对定位 left 靠近右缘时 shrink-to-fit 被可用宽
        // 夹窄）；视觉锚点/缩放全走 transform，由帧 place 给出的 CSS 锚点。
        left: "0px",
        top: "0px",
        maxWidth: `${props.placement.maxWidth}px`,
        // 视觉底边中点落在 (left, top)：平移到锚点 → 帧 scale → 向左上偏移自身。
        transform: `translate(${props.placement.left}px, ${props.placement.top}px) scale(${props.placement.scale}) translate(-50%, -100%)`,
        transformOrigin: "0 0",
      }
    : {}),
}));
const overlayReady = computed(
  () => props.variant !== "overlay" || !!props.placement
);

function run(action: NoticeAction) {
  try {
    action.run();
  } finally {
    dismissNotice();
  }
}

async function copyDetail() {
  const text = current.value?.detail;
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    /* 剪贴板不可用（无焦点/权限）时静默：详情仍可手动选中复制 */
  }
}
</script>

<template>
  <Motion :show="!!current" mode="fade">
    <div
      v-if="current && overlayReady"
      class="notice-host nahida-surface"
      :class="[`notice-${props.variant}`, `notice-${current.severity}`]"
      :style="overlayStyle"
      role="status"
      aria-live="polite"
    >
      <!-- 单行排版：消息 → 计数 → 动作 → 详情 → 关闭。设置页整条平铺（占满内容
           宽度），标记界面浮起贴合内容；不用色条/圆点之类装饰。 -->
      <div class="notice-main">
        <span class="notice-message">{{ current.message }}</span>
        <span v-if="current.count > 1" class="notice-count">×{{ current.count }}</span>
        <div v-if="current.actions?.length" class="notice-actions">
          <button
            v-for="(action, index) in current.actions"
            :key="index"
            type="button"
            class="notice-link"
            @click="run(action)"
          >
            {{ action.label }}
          </button>
        </div>
        <button
          v-if="current.detail"
          type="button"
          class="notice-link notice-detail-toggle"
          @click="detailOpen = !detailOpen"
        >
          {{ detailOpen ? "收起" : "详情" }}
        </button>
        <button
          v-if="current.severity === 'error'"
          type="button"
          class="notice-dismiss"
          aria-label="关闭提示"
          @click="dismissNotice()"
        >
          ×
        </button>
      </div>
      <div v-if="current.detail && detailOpen" class="notice-detail">
        <pre>{{ current.detail }}</pre>
        <button type="button" class="notice-link" @click="copyDetail">复制详情</button>
      </div>
    </div>
  </Motion>
</template>

<style scoped>
.notice-host {
  box-sizing: border-box;
  width: fit-content;
  max-width: 100%;
  padding: 7px 10px;
  border-radius: var(--nahida-radius);
  /* 材质走全局 .nahida-surface（模板已加）：与标记工具栏同源的冷近白表面
     + 极细渐变反光边 + 两级阴影栈，文字 --nahida-ink（D49 统一，不再用
     不透明纯色底 --nahida-surface-solid）。 */
  color: var(--nahida-ink);
  font-family: var(--nahida-font-stack);
  font-size: var(--nahida-font-sm);
  line-height: 1.45;
  cursor: default;
  user-select: none;
}

/* 严重级配色（D49）：在工具栏同源 .nahida-surface 材质上叠一层语义淡色
   wash + 字色，保留反光边/阴影栈，不再整块替换成旧淡色纯底；info 不叠
   wash，与工具栏完全一致。 */
.notice-error,
.notice-warning,
.notice-success {
  background-image: linear-gradient(var(--notice-wash), var(--notice-wash)),
    linear-gradient(var(--nahida-surface), var(--nahida-surface)),
    var(--nahida-surface-border);
  background-clip: padding-box, padding-box, border-box;
  background-origin: padding-box, padding-box, border-box;
  background-repeat: no-repeat, no-repeat, no-repeat;
}
.notice-error {
  --notice-wash: var(--nahida-danger-wash);
  color: var(--nahida-danger);
}
.notice-warning {
  --notice-wash: var(--nahida-warning-wash);
  color: var(--nahida-warning);
}
.notice-success {
  --notice-wash: var(--nahida-success-wash);
}

/* 设置页：内容流内的单条提示，整条平铺占满内容宽度。 */
.notice-settings {
  width: 100%;
  margin: 0 0 10px;
}

/* 标记界面：锚在落点屏工具栏上方居中（left/top/transform/maxWidth 由父级
   逐屏帧 placement 内联给出；不再 fixed 相对并集视口 bottom/left 自算）。 */
.notice-overlay {
  position: absolute;
  z-index: 80;
}

.notice-main {
  display: flex;
  align-items: center;
  gap: 8px;
}

.notice-message {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
}

.notice-count {
  flex: none;
  opacity: 0.5;
  font-size: 11px;
}

.notice-actions {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  gap: 10px;
}

.notice-link {
  padding: 0;
  border: 0;
  background: transparent;
  color: inherit;
  cursor: pointer;
  font: inherit;
  font-size: 12px;
  opacity: 0.75;
}

.notice-link:hover {
  opacity: 1;
  text-decoration: underline;
}

.notice-detail-toggle {
  flex: none;
}

.notice-dismiss {
  flex: none;
  padding: 0 2px;
  border: 0;
  background: transparent;
  color: inherit;
  cursor: pointer;
  font-size: 15px;
  line-height: 1;
  opacity: 0.6;
}

.notice-dismiss:hover {
  opacity: 1;
}

.notice-detail {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  margin-top: 6px;
  padding-top: 6px;
  border-top: 1px dashed var(--nahida-glass-border);
}

.notice-detail pre {
  flex: 1;
  margin: 0;
  max-height: 110px;
  overflow: auto;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  font: 11px/1.45 "Cascadia Mono", Consolas, monospace;
  opacity: 0.85;
  cursor: text;
  user-select: text;
}


</style>
