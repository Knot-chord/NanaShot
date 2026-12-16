<script lang="ts">
/** 捕获模式（装配层状态类型，TopBar 组件导出供装配层引用）：region=框选 /
 * fullscreen=自动完成 / window=窗口高亮。 */
export type CaptureMode = "region" | "fullscreen" | "window";
</script>

<script setup lang="ts">
/**
 * 顶部功能条（S8 组件化：god-file 拆解计划 #0 整迁——逻辑+模板+样式）。
 * 2026-08-31 单窗口化：selector 独立窗口废弃，功能条内嵌 overlay 顶部；
 * 样式移植自 SelectorWindow.vue，容器名 topbar。
 * 依赖注入纪律（计划 §3.3）：禁止内部 import 域 composable——定位样式
 * （barStyle）由装配层算好经 Props 注入；captureMode/shape 只读消费。
 */
import { defineComponent, h, onMounted, onUnmounted, ref } from "vue";
import { Motion, vSegPill } from "../../motion";
import type { StyleValue } from "vue";
import { flog } from "../../flog";
import { invoke } from "@tauri-apps/api/core";
import type { SelShape } from "../capture/useSelection";

defineProps<{
  /** 当前捕获模式（装配层状态，只读消费：按钮 active 高亮） */
  captureMode: CaptureMode;
  /** 当前选区形状（装配层状态，只读消费：按钮图标 + 菜单选中） */
  shape: SelShape;
  /** 功能条定位样式（装配层算好注入：焦点屏居中贴顶 + 逐屏缩放） */
  barStyle: StyleValue;
  /** 设置入口（打开设置窗，不退出会话） */
  openSettings: () => void;
  /** 取消 · 返回重选 */
  cancel: () => void;
}>();

/** 顶部功能条模式按钮（2026-08-31 单窗口化：selector 独立窗口废弃，功能条内嵌
 * overlay 顶部） */
const MODES: { key: CaptureMode; label: string; disabled?: boolean }[] = [
  { key: "fullscreen", label: "全屏截图" },
  { key: "window", label: "窗口截图" },
];

/** 形状菜单项（区域按钮下拉）：图标 + 标签，选中绿色高亮 */
const SHAPES: { key: SelShape; label: string }[] = [
  { key: "rect", label: "矩形" },
  { key: "ellipse", label: "圆形" },
  { key: "free", label: "任意形状" },
];

/** 形状图标（触发按钮与菜单项共用）：矩形 / 圆形 / 任意形状（移植自废弃的
 * SelectorWindow.vue） */
const ShapeIcon = defineComponent({
  props: { shape: { type: String, required: true } },
  setup(props) {
    const common = { viewBox: "0 0 24 24", "aria-hidden": "true" };
    return () => {
      if (props.shape === "rect")
        return h("svg", common, [h("rect", { x: 4, y: 6, width: 16, height: 12, rx: 1.5 })]);
      if (props.shape === "ellipse")
        return h("svg", common, [h("ellipse", { cx: 12, cy: 12, rx: 8, ry: 5.5 })]);
      return h("svg", common, [h("path", { d: "M4 19c4-9 6 2 9-4 2-4 4-1 7-7" })]);
    };
  },
});

/** 形状菜单展开态（区域按钮下拉）：窗口内浮层，无 selector_expand 窗口加高 hack */
const shapeMenuOpen = ref(false);

/** 模式切换：只 invoke 后端（广播回传驱动本地态与全屏自动完成/窗口高亮逻辑——
 * 本地先行改 captureMode 会吞掉回传导致自动完成不触发）。**重复点击当前模式也
 * 照发**（2026-12-09 用户裁定：点对应截图工具 = 重置到该模式唤醒态；后端无条件
 * 广播，前端按会话阶段表决定"重新武装"还是"刚唤醒无需重置"——意图必须发出去，
 * 防回声不能在入口把意图吃掉）。完成态切模式 = 重新开始截图（监听内处理） */
function selectMode(mode: CaptureMode) {
  // 所有模式统一走后端广播：capture-mode-changed 监听驱动本地态与
  // 全屏自动完成/窗口高亮逻辑。
  void invoke("set_capture_mode", { mode }).catch((e) =>
    flog(`[topbar] 模式切换「${mode}」失败: ${String(e)}`, "error")
  );
}

/** 选形状 = 切区域模式 + 广播形状（一次操作完成「区域+形状」）：形状生效走广播
 *  回传（applyShape 清空选区等全新开始语义），本处不本地改。**同形状也要发**——
 *  标记界面里点自己那个形状同样要退回唤醒态（用户裁定），入口不做静默丢弃。 */
function pickShape(s: SelShape) {
  shapeMenuOpen.value = false;
  void invoke("set_region_shape", { shape: s }).catch((e) =>
    flog(`[topbar] 形状设置失败: ${String(e)}`, "error")
  );
  // "选形状 = 进区域模式唤醒态"由 mode.set 表达（不再用 if 判当前模式——同形状/同模式
  // 点击也必须把意图发出去，前端按阶段表决定重置还是无需重置）
  selectMode("region");
}

/** 区域=形状下拉按钮：展开/收起菜单（窗口内浮层，无窗口几何操作） */
function toggleShapeMenu() {
  shapeMenuOpen.value = !shapeMenuOpen.value;
}

/** 点击外部关闭形状菜单（浮层内 @click.stop 不冒泡，document 收到即视为外部） */
function onDocClick() {
  shapeMenuOpen.value = false;
}

onMounted(() => document.addEventListener("click", onDocClick));
onUnmounted(() => document.removeEventListener("click", onDocClick));
</script>

<template>
  <div class="topbar" :style="barStyle">
    <div class="bar nahida-surface" v-seg-pill>
      <!-- 区域截图 = 形状下拉按钮（用户裁定：形状整合进第一个形状按钮——
           图标=当前形状 + 三角；点击展开菜单，选形状即切区域模式） -->
      <button
        class="mode dd"
        :class="{ active: captureMode === 'region' }"
        :title="'选区形状（当前：' + SHAPES.find((s) => s.key === shape)?.label + '）'"
        @click.stop="toggleShapeMenu"
      >
        <ShapeIcon :shape="shape" />
        <span class="caret" :class="{ up: shapeMenuOpen }" aria-hidden="true">▾</span>
      </button>
      <!-- 全屏/窗口：模式按钮（点击直接切换） -->
      <button
        v-for="mode in MODES"
        :key="mode.key"
        class="mode"
        :class="{ active: captureMode === mode.key }"
        :title="mode.label"
        :disabled="mode.disabled"
        @click="selectMode(mode.key)"
      >
        <!-- 全屏截图：四角外扩 -->
        <svg v-if="mode.key === 'fullscreen'" viewBox="0 0 24 24" aria-hidden="true">
          <path d="M15 3h6v6" />
          <path d="M9 21H3v-6" />
          <path d="M21 3l-7 7" />
          <path d="M3 21l7-7" />
        </svg>
        <!-- 窗口截图：带标题栏的窗口 -->
        <svg v-else-if="mode.key === 'window'" viewBox="0 0 24 24" aria-hidden="true">
          <rect x="2" y="4" width="20" height="16" rx="2" />
          <path d="M2 9h20" />
          <path d="M6 4v5" />
          <path d="M10 4v5" />
        </svg>
      </button>

      <span class="divider" />

      <!-- 设置入口（后端现场可见构建，不退出会话） -->
      <button class="icon" title="设置" @click="openSettings">
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <circle cx="12" cy="12" r="3" />
          <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" />
        </svg>
      </button>

      <button class="icon icon-danger" title="取消 · 返回重选" @click="cancel">
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <path d="M18 6 6 18" />
          <path d="m6 6 12 12" />
        </svg>
      </button>
    </div>
    <!-- 形状菜单：窗口内浮层（bar overflow:hidden 裁不掉——浮层在 .bar 外），
         无窗口加高 hack（WebView2 渲染窗口外内容的限制已不存在：菜单在
         overlay 全屏窗口内，任何位置都可见） -->
    <Motion :show="shapeMenuOpen" mode="scale">
    <div class="dd-menu nahida-surface" @click.stop>
      <button
        v-for="s in SHAPES"
        :key="s.key"
        class="dd-item"
        :class="{ active: captureMode === 'region' && s.key === shape }"
        @click="pickShape(s.key)"
      >
        <ShapeIcon :shape="s.key" />
        <span>{{ s.label }}</span>
      </button>
    </div>
    </Motion>
  </div>
</template>

<style scoped>
/* ---------- 顶部功能条（2026-08-31 单窗口化：selector 独立窗口废弃，
   功能条内嵌 overlay 顶部；样式移植自 SelectorWindow.vue，容器名 topbar） ---------- */
.topbar {
  position: absolute;
  z-index: 90; /* 高于标注工具栏(40)/样式面板(45)——原 selector 独立窗口恒在 overlay 上 */
}

/* 条本体（2026-11-06 去模糊材质）：高不透明米白纯色底 + 极细渐变反光边 +
   多层柔和阴影 + 静态噪点，零 backdrop-filter；恒浅暖调，明暗背景皆可读 */
.bar {
  position: relative;
  width: 200px; /* 40 形状按钮 + 32×2 模式 + 1 分隔 + 32 ⚙ 设置 + 32 ✕ + 4×5 间隙 + 5×2 padding */
  height: 44px;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 5px;
  overflow: hidden;
  border-radius: var(--nahida-radius);
  /* 材质（米白纯色底 + 渐变反光边 + 多层阴影 + 噪点）走全局 .nahida-surface 类（模板已加） */
  /* D3 面板过渡：功能条 v-if 挂载（唤醒/滚动结束）时淡入下滑——transition
     对 mount 无起点不触发，故用 keyframe animation（与 dd-in/anno-tb-fade-in 同口径）。 */
}

.mode,
.icon {
  position: relative;
  z-index: 2;
  display: grid;
  place-items: center;
  width: 32px;
  height: 32px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--nahida-ink);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease), color var(--nahida-dur) var(--nahida-ease);
}

/* 区域=形状下拉按钮：加宽容纳形状图标 + 三角（用户裁定：整合进第一个形状按钮） */
.mode.dd {
  width: 40px;
}

/* 下拉三角：按钮右下角小指示，展开时旋转 180° */
.caret {
  position: absolute;
  right: 3px;
  bottom: 2px;
  font-size: 8px;
  line-height: 1;
  opacity: 0.8;
  transition: transform var(--nahida-dur) var(--nahida-ease);
}

.caret.up {
  transform: rotate(180deg);
}

.mode:hover,
.icon:hover {
  background: var(--nahida-hover-green);
}

/* 取消 ✕ 属危险/退出类：静止中性、仅悬停泛暗红（与部分映射取消、清除日志、
   底部标注栏取消同族——统一「悬停上色」，--nahida-danger） */
.icon.icon-danger:hover {
  background: var(--nahida-danger-wash);
  color: var(--nahida-danger);
}

/* 禁用模式（2026-10-30 与样式面板同口径：用户不要禁止图标）：置灰 0.38 已足够
   传达不可用，指针保持 default（与 Toolbar/PartialBar/SettingsWindow 禁用态一致） */
.mode:disabled {
  opacity: 0.38;
  cursor: default;
}

.mode:disabled:hover {
  background: transparent;
}

/* 选中高亮由 v-seg-pill 承载（S8 统一指示器：会从"形状"滑到"全屏/窗口"）：
   按钮本身透明，避免按钮自己的绿块盖住滑动。 */
.mode.active {
  background: transparent;
  color: var(--nahida-green-deep);
}

.mode.active:hover {
  background: transparent;
}

/* 指示器外观只覆盖圆角（对齐模式按钮的 7px），其余走 motion.css 的 .m-seg-pill */
.bar :deep(.m-seg-pill) {
  border-radius: 7px;
}

.mode svg,
.icon svg {
  width: 17px;
  height: 17px;
  stroke: currentColor;
  stroke-width: 1.6;
  stroke-linecap: round;
  stroke-linejoin: round;
  fill: none;
}

.mode.dd svg {
  width: 16px;
  height: 16px;
}

.divider {
  position: relative;
  z-index: 2;
  width: 1px;
  height: 18px;
  margin: 0 3px;
  background: rgba(70, 65, 58, 0.18);
}

/* 形状菜单浮层：深色毛玻璃（亮底条下方也有对比）；窗口内浮层（全屏 overlay
   窗口内任何位置可见，无 selector_expand 窗口加高 hack）；左对齐形状按钮左缘
   （bar padding 5px） */
.dd-menu {
  position: absolute;
  top: 52px; /* bar 44 + 间距 8 */
  left: 5px;
  z-index: 20;
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 118px;
  padding: 5px;
  border-radius: 10px;
  /* 去模糊材质走全局 .nahida-surface 类（模板已加） */
}

.dd-item {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  height: 30px;
  padding: 0 8px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--nahida-ink);
  font: 13px "Microsoft YaHei", sans-serif;
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
}

.dd-item:hover {
  background: var(--nahida-hover-green);
}

.dd-item.active {
  background: var(--nahida-green);
  color: var(--nahida-green-deep);
  font-weight: 600;
}

.dd-item svg {
  width: 15px;
  height: 15px;
  stroke: currentColor;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
  fill: none;
}
</style>
