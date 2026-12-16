<script setup lang="ts">
import { computed } from "vue";
import { Motion } from "../../motion";
/**
 * 阶段3 提示条 + 白/黑选择面板（S8 组件化：god-file 拆解计划 template 元素分组）。
 * 受控组件：open 真源在装配层（会话级状态——session-reset 清空），组件只展示
 * 与转发交互（region-bar 点击展开 / 面板关闭 / 白黑名单写入）。
 */
const props = defineProps<{
  /** 面板展开态（装配层状态，受控） */
  open: boolean;
  /** 候选区域应用清单（装配层状态：保存后识别填充） */
  apps: string[];
  /** 写入白/黑名单（装配层会话流程函数） */
  add: (kind: "white" | "black", exe: string) => void;
  /** 逐屏帧（落点屏 ScreenUi + 工具栏逻辑位）算出的统一 placement：
   *  left/top = CSS 锚点（视觉右下角）/ scale = 帧 cssScale / maxWidth,maxHeight
   *  = 逻辑宽高上限（元素内排版单位）。与 Notice/工具栏同源（D40）。 */
  placement?:
    | {
        left: number;
        top: number;
        scale: number;
        maxWidth: number;
        maxHeight: number;
      }
    | null;
}>();
const emit = defineEmits<{ (e: "update:open", v: boolean): void }>();
/** 视觉右下角锚在 (left, top)：向左上生长，scale 绕 bottom right。 */
function anchoredStyle(
  p: NonNullable<(typeof props)["placement"]>,
  maxHeight?: number
) {
  return {
    display: "block",
    // 布局锚在 0,0（避免绝对定位 left 靠近右缘时 shrink-to-fit 被可用宽夹窄）；
    // 视觉右下角锚在 (left, top)：平移到锚点 → 帧 scale → 向左上偏移自身。
    left: "0px",
    top: "0px",
    transform: `translate(${p.left}px, ${p.top}px) scale(${p.scale}) translate(-100%, -100%)`,
    transformOrigin: "0 0",
    maxWidth: `${p.maxWidth}px`,
    ...(maxHeight !== undefined ? { maxHeight: `${maxHeight}px` } : {}),
  };
}
const barStyle = computed(() => {
  const p = props.placement;
  return p ? anchoredStyle(p) : { display: "none" };
});
const panelStyle = computed(() => {
  const p = props.placement;
  return p ? anchoredStyle(p, p.maxHeight) : { display: "none" };
});
</script>

<template>
  <!-- 阶段3 提示条（新方案 7.4）：区域应用快捷加名单入口——保存不退出会话时
       显示，点击弹白/黑选择面板（非模态常驻，会话重置清空；候选清单已自动
       记录，此为快捷操作入口） -->
  <Motion :show="!open" mode="axisY">
  <div
    class="region-bar nahida-surface nahida-surface-hover"
    :style="barStyle"
    @click="emit('update:open', true)"
  >
    <!-- 不列具体应用（2026-10-12 用户裁定：点进去面板看即可） -->
    <span class="region-bar-text">检测到 {{ apps.length }} 个区域应用</span>
    <span class="region-bar-cta">点击加入名单</span>
  </div>
  </Motion>
  <Motion :show="open" mode="axisY">
  <div class="inv-panel nahida-surface" :style="panelStyle" @click.stop>
    <div class="inv-panel-head">
      <span>快捷加入名单</span>
      <button class="inv-close" title="关闭" @click="emit('update:open', false)">×</button>
    </div>
    <div v-for="a in apps" :key="a" class="inv-row">
      <span class="inv-name">{{ a }}</span>
      <button class="inv-btn" @click="add('white', a)">白名单</button>
      <button class="inv-btn black" @click="add('black', a)">黑名单</button>
    </div>
  </div>
  </Motion>
</template>

<style scoped>
/* 阶段3 提示条：区域应用快捷加名单入口（非模态常驻可点，与工具条同款浅色
   亚克力规格 rgba(255,255,255,0.78)+blur+深墨字，允许半透明压图）。位置：
   落点屏工作区右下、工具栏上方（逐屏帧统一 placement：left/top 锚点 +
   translate(-100%,-100%) scale(cssScale)，origin bottom right）；不再相对
   并集视口 fixed right/bottom 自算（D40）；宽度限幅由帧逻辑宽换算、防跑屏外。 */
.region-bar {
  position: absolute;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 14px;
  border-radius: 10px;
  /* 材质 + 悬停提亮走全局 .nahida-surface / .nahida-surface-hover（模板已加） */
  color: var(--nahida-ink);
  font: 13px "Microsoft YaHei", sans-serif;
  cursor: pointer;
  pointer-events: auto;
  user-select: none;
  z-index: 41;
}
.region-bar-text {
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.region-bar-cta {
  color: #7a6f5e;
  font-size: 12px;
  white-space: nowrap;
}

/* 白/黑选择面板：提示条原地展开（右下锚点同源，向上/左增长；max-height
   兜底超多应用不跑屏外，内部滚动） */
.inv-panel {
  position: absolute;
  min-width: 260px;
  overflow-y: auto;
  padding: 10px;
  border-radius: 12px;
  /* 材质走全局 .nahida-surface 类（模板已加） */
  color: var(--nahida-ink);
  font: 13px "Microsoft YaHei", sans-serif;
  pointer-events: auto;
  user-select: none;
  z-index: 42;
}
.inv-panel-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 0 2px 8px;
  font-weight: 600;
}
.inv-close {
  border: none;
  background: transparent;
  color: #8a8172;
  font-size: 16px;
  line-height: 1;
  padding: 2px 6px;
  border-radius: 6px;
  cursor: pointer;
}
.inv-close:hover {
  background: rgba(70, 65, 58, 0.08);
}
.inv-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 0;
}
.inv-name {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.inv-btn {
  border: 1px solid #d8d2c4;
  background: #fff;
  color: var(--nahida-ink);
  font: 12px "Microsoft YaHei", sans-serif;
  padding: 3px 10px;
  border-radius: 6px;
  cursor: pointer;
}
.inv-btn:hover {
  background: #f6f3ec;
}
.inv-btn.black {
  color: #7a4a3a;
}
</style>
