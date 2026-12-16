<script setup lang="ts">
/**
 * 部分映射子工具栏（定稿 10.3）：主工具栏保持显示，子工具栏在**下方展开**
 * （贴屏底，主工具栏上移让位——「下方展开，不隐藏主工具栏」）。
 * 结构：形状三选 [矩形][椭圆][任意] │ 模式 [增加][减去] │ [撤销][重做] │ [完成]。
 * 视觉与主工具栏同套浅色亚克力（--nahida-* tokens）。
 */
export type PartialTool = "rect" | "ellipse" | "free";
export type PartialMode = "add" | "sub";

defineProps<{
  tool: PartialTool;
  mode: PartialMode;
  canUndo: boolean;
  canRedo: boolean;
  shapeCount: number;
}>();

const emit = defineEmits<{
  tool: [t: PartialTool];
  mode: [m: PartialMode];
  undo: [];
  redo: [];
  finish: [];
  cancel: [];
}>();
</script>

<template>
  <!-- r15 同款镀层防护：滚轮/双击不冒泡 -->
  <div class="partial-toolbar nahida-surface" @wheel.stop @dblclick.stop>
    <div class="p-group">
      <button
        class="p-btn"
        :class="{ active: tool === 'rect' }"
        title="矩形区域（Shift 等比）"
        @click="emit('tool', 'rect')"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 6h16v12H4z" /></svg>
      </button>
      <button
        class="p-btn"
        :class="{ active: tool === 'ellipse' }"
        title="椭圆区域（Shift 等比）"
        @click="emit('tool', 'ellipse')"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 4a8 8 0 0 1 0 16 8 8 0 0 1 0-16" /></svg>
      </button>
      <button
        class="p-btn"
        :class="{ active: tool === 'free' }"
        title="任意形状（拖拽绘制，松手闭合）"
        @click="emit('tool', 'free')"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <path d="M4 14c2-6 5-9 9-8 3 1 5 3 6 5" />
        </svg>
      </button>
    </div>
    <div class="p-divider"></div>
    <div class="p-group">
      <button
        class="p-btn p-btn-text"
        :class="{ active: mode === 'add' }"
        title="增加映射区"
        @click="emit('mode', 'add')"
      >增加</button>
      <button
        class="p-btn p-btn-text"
        :class="{ active: mode === 'sub' }"
        title="减去（从映射区挖除）"
        @click="emit('mode', 'sub')"
      >减去</button>
    </div>
    <div class="p-divider"></div>
    <div class="p-group">
      <button class="p-btn" :disabled="!canUndo" title="撤销" @click="emit('undo')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M8 5 3 10l5 5M3 10h11a7 7 0 0 1 7 7" /></svg>
      </button>
      <button class="p-btn" :disabled="!canRedo" title="重做" @click="emit('redo')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m16 5 5 5-5 5M21 10H10a7 7 0 0 0-7 7" /></svg>
      </button>
    </div>
    <div class="p-divider"></div>
    <button
      class="p-btn p-btn-text p-cancel"
      title="取消 · 退出部分映射"
      @click="emit('cancel')"
    >取消</button>
    <button
      class="p-finish"
      :disabled="shapeCount === 0"
      :title="shapeCount ? `完成（${shapeCount} 个区域）` : '完成（请先框选区域）'"
      @click="emit('finish')"
    >
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12 5 5L20 7" /></svg>
      <span>完成</span>
    </button>
  </div>
</template>

<style scoped>
.partial-toolbar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 8px;
  border-radius: 12px;
  color: var(--nahida-ink);
  /* 去模糊材质走全局 .nahida-surface 类（模板已加） */
  user-select: none;
  white-space: nowrap;
}

.p-group {
  display: flex;
  gap: 2px;
}

.p-divider {
  width: 1px;
  align-self: stretch;
  margin: 2px 0;
  background: rgba(70, 65, 58, 0.18);
}

.p-btn {
  display: grid;
  place-items: center;
  width: 32px;
  height: 32px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--nahida-ink);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
}

.p-btn:hover {
  background: var(--nahida-hover-green);
}

.p-btn.active {
  background: var(--nahida-green);
  color: var(--nahida-green-deep);
}

.p-btn:disabled {
  opacity: 0.4;
  cursor: default;
}

.p-btn:disabled:hover {
  background: transparent;
}

.p-btn svg {
  width: 17px;
  height: 17px;
  stroke: currentColor;
  stroke-width: 1.9;
  stroke-linecap: round;
  stroke-linejoin: round;
  fill: none;
}

.p-btn-text {
  width: auto;
  padding: 0 12px;
  font: 13px "Microsoft YaHei", sans-serif;
}

/* 取消属退出/危险类动作：静止正文墨色、**仅悬停**才泛暗红（与顶部工具栏✕、
   清除日志同族——统一「悬停上色」，--nahida-danger）；区别于其他中性按钮的悬停绿 */
.p-btn.p-cancel:hover {
  background: var(--nahida-danger-wash);
  color: var(--nahida-danger);
}

.p-finish {
  display: flex;
  align-items: center;
  gap: 5px;
  height: 32px;
  padding: 0 12px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--nahida-ink);
  font: 13px "Microsoft YaHei", sans-serif;
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
}

/* 完成与取消/增加/减去及主工具栏保存设置取消同族：默认无底、悬停才上色
   （去常驻绿底，避免绿底被误读成「已激活/正在框选」的状态位——E5 裁定 2026-11-02） */
.p-finish:hover {
  background: var(--nahida-hover-green);
}

.p-finish:disabled {
  opacity: 0.4;
  cursor: default;
}

.p-finish:disabled:hover {
  background: transparent;
}

.p-finish svg {
  width: 16px;
  height: 16px;
  stroke: currentColor;
  stroke-width: 2.2;
  stroke-linecap: round;
  stroke-linejoin: round;
  fill: none;
}
</style>
