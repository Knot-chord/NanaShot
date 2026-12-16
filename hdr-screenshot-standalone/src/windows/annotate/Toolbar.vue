<script setup lang="ts">
/**
 * 底部统一浅色亚克力工具栏（D2，r7 统一浅色亚克力；2026-10-12 阶段4 按
 * 定稿「HDR 屏幕内容处理与功能调整方案」10.3 重构）：
 * 主工具栏（常驻）[工具▾] [撤销] [重做] [样式] [全映射▾] [HDR▾] | [保存] [复制] [设置] [取消]。
 * - 工具▾：8 标注工具分组（形状 4/绘制 2/标记 3）
 * - 撤销/重做/样式：主栏独立图标钮（2026-10-26 用户裁定从工具▾下拉独立出来，
 *   沿用现有分组顺序 撤销→重做→样式；仅图标 + title 提示，不铺陈文字以控阅读负担）
 * - 全映射▾：处理方式单选（全映射/全不映射/部分映射），v9.0 绝无细分——曲线
 *   唯一，标记层（第5层）无 Auto HDR/原生 HDR 二次选择（「走判定/自动」属设置
 *   层第2层白名单细分，不下沉到标记层；2026-10-14 用户裁定）
 * - HDR▾：视图切换（HDR/SDR 预览，定稿 10.4）
 * 菜单浮层向上展开（2026-10-12 布局裁定：标记栏下拉菜单统一向上）；
 * 点击组件外关闭（document click 监听——工具栏外层 translateX(-50%) 定位，
 * fixed 遮罩包含块会坍缩到工具栏盒致拦截失效，改用 contains 判定）。
 * 图标为简洁线条 SVG，位置由父组件 style 定位。
 */
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { Motion } from "../../motion";
import { flog } from "../../flog";
import { TOOL_LABELS, type AnnoKind } from "./model";

/** 处理方式（定稿 10.2）：全映射 / 全不映射 / 部分映射 */
export type MappingChoice = "map-all" | "no-map" | "partial";
/** 视图模式（定稿 10.4）：HDR 预览 / SDR 预览 */
export type ViewMode = "hdr" | "sdr";

/** 跨屏逐屏选择器条目（2026-10-25；2026-11-07 逐屏三态）：num=显示编号（屏幕1/2 标签）；
 * mappable=逐屏映射可调性（06：映射档是一个档、不按屏拆权限，故恒 true；保留字段以防将来需要）；choice=当前逐屏处理方式（三态，
 * partial = 该屏走部分映射共享区治理）。
 * ★ 2026-10-28 口径修正：置灰由**屏幕能力**决定，不看内容判定结果。 */
export interface ScreenMappingEntry {
  num: number;
  mappable: boolean;
  choice: MappingChoice;
}

const props = defineProps<{
  tool: AnnoKind;
  canUndo: boolean;
  canRedo: boolean;
  /** 保存/复制进行中：操作按钮禁用防重入 */
  busy: boolean;
  /** 样式面板开关（选中态高亮工具菜单内样式项） */
  stylePanelOpen: boolean;
  /** 处理方式（定稿 10.2）：当前选中项 */
  mappingChoice: MappingChoice;
  /** 当前显示模式：唯一来源 = 后端 plan.view（H1；用户显式意图由后端 plan 计算）。 */
  viewMode: ViewMode;
  /** 视图切换按钮可用：装配层传入 plan 落点屏支持集（HDR 可用）且有成品图可切换。 */
  viewSwitchable?: boolean;
  /** HDR 菜单项可选：只由 plan 的落点屏支持集（`landingSupports` 含 hdr）决定
   *  （06 §1 支持集 = 落点屏 L1 能力）。false 时 HDR 项置灰（不可点），SDR 项恒可选。 */
  hdrPreviewSelectable?: boolean;
  /** 处理方式模块可用（定稿 14.1 可见性矩阵，1.4；E4 裁定 2026-10-30 改为纯屏幕维）：
   *  **选区与 HDR 屏无相交**（选区全落在 SDR 屏）→ **置灰**（可见但禁用，无 HDR
   *  语义；2026-10-25 用户裁定隐藏改置灰；会话内不变）。判据是屏幕能力，不是内容
   *  判定结果，也与主副屏角色/相交面积/唤醒屏无关。 */
  mappingVisible?: boolean;
  /** 部分映射可用（定稿 10.3）：仅矩形选区区域/全屏模式支持（窗口重抓帧
   *  与自由/椭圆形状透明与 mask 渲染空间不一致，禁用菜单项） */
  partialAllowed?: boolean;
  /** 跨屏（2026-10-25）：选区相交 ≥2 屏 → 逐屏选择器取代单值 [全映射▾]（仅支持 2 屏） */
  crossScreen?: boolean;
  /** 跨屏逐屏选择器数据（按显示编号升序 = 屏幕1/屏幕2） */
  screens?: ScreenMappingEntry[];
  /** 跨屏部分映射激活（仅驱动绘制画布态，2026-11-07 不再驱动逐屏选择器置灰） */
  crossPartialActive?: boolean;
  /** 逐屏部分映射项可用（2026-11-29 修正）：覆盖屏全 SDR / 非矩形 / 窗口模式
   *  → false 置灰（不再看唤醒屏）。 */
  crossPartialEnabled?: boolean;
}>();

const emit = defineEmits<{
  tool: [t: AnnoKind];
  undo: [];
  redo: [];
  save: [];
  copy: [];
  settings: [];
  "style-panel": [];
  close: [];
  "mapping-change": [c: MappingChoice];
  "screen-mapping-change": [num: number, choice: MappingChoice];
  "view-change": [m: ViewMode];
}>();

/** 工具入口分组（形状 4 | 绘制 2 | 标记 3，组间分隔线） */
const TOOL_GROUPS: AnnoKind[][] = [
  ["rectangle", "ellipse", "arrow", "line"],
  ["pen", "eraser"],
  ["text", "highlight", "mosaic"],
];

const MAPPING_LABEL: Record<MappingChoice, string> = {
  "map-all": "全映射",
  "no-map": "全不映射",
  partial: "部分映射",
};

/** 映射方式飞出的子菜单：当前悬停的屏（2026-11-29 子菜单化） */
const hoveredScreen = ref<number | null>(null);
/** 三个下拉互斥开关 */
const toolMenuOpen = ref(false);
const screensRef = computed(() => props.screens ?? []);
const mappingMenuOpen = ref(false);
const viewMenuOpen = ref(false);
/** 当前 hover 屏条目/行号：二级菜单作为 mapping-menu 兄弟层定位。 */
const hoveredEntry = computed(() => screensRef.value.find((s) => s.num === hoveredScreen.value) ?? null);

// 二级菜单垂直定位：= 悬停行顶边相对菜单容器的偏移。
// 旧实现用 CSS `bottom: 0` 对齐整个菜单底边 → 菜单出现在鼠标下方（观感"错位"）。
// 编号统一用 Windows 的显示器编号（screens.num 由后端 monitors 顺序给出）。
const mappingMenuEl = ref<HTMLElement | null>(null);
const flyoutRowEls: Record<number, HTMLElement> = {};
function setRowEl(num: number, el: unknown) {
  if (el instanceof HTMLElement) flyoutRowEls[num] = el;
  else delete flyoutRowEls[num];
}
/** 子菜单**底边**对齐悬停行底边（向上生长）：
 *  - 不再向下越过菜单底边压到主工具栏（遮挡 = bug）；
 *  - 距离 = 菜单底 - 行底，随行移动，鼠标与菜单始终贴合。 */
const submenuBottom = computed(() => {
  const num = hoveredScreen.value;
  const menu = mappingMenuEl.value;
  const row = num == null ? undefined : flyoutRowEls[num];
  if (!menu || !row) return 0;
  return Math.max(
    0,
    Math.round(menu.getBoundingClientRect().bottom - row.getBoundingClientRect().bottom)
  );
});

/** 悬停意图：行与子菜单之间不留空隙，但仍给 120ms 容错，
 *  避免鼠标在缝隙/边界抖动时子菜单闪没（"有概率消失" = bug）。 */
let closeTimer: ReturnType<typeof setTimeout> | null = null;
function cancelClose() {
  if (closeTimer !== null) {
    clearTimeout(closeTimer);
    closeTimer = null;
  }
}
function openRow(num: number) {
  cancelClose();
  hoveredScreen.value = num;
}

function openMenu(which: "tool" | "mapping" | "view") {
  // 无 HDR 屏（仅 SDR）时映射不可用：入口置灰且不得展开（单屏/跨屏同规则）
  if (which === "mapping" && !props.mappingVisible) {
    flog("[toolbar] 映射方式不可用（无 HDR 屏）→ 忽略");
    return;
  }
  toolMenuOpen.value = which === "tool" ? !toolMenuOpen.value : false;
  mappingMenuOpen.value = which === "mapping" ? !mappingMenuOpen.value : false;
  viewMenuOpen.value = which === "view" ? !viewMenuOpen.value : false;
  const open = toolMenuOpen.value || mappingMenuOpen.value || viewMenuOpen.value;
  flog(`[toolbar] 菜单 ${which} ${open ? "展开" : "收起"}`);
}

/** 选定某屏处理方式（三态）：上报即可——菜单保持展开，方便连续调整另一屏。 */
function pickScreen(num: number, choice: MappingChoice) {
  // B2：部分映射窗口模式禁用（即使移除 disabled 强点也被拒）。
  if (choice === "partial" && !props.crossPartialEnabled) {
    flog("[toolbar] 部分映射不可用（窗口模式/无 HDR 屏）→ 忽略");
    return;
  }
  flog(`[toolbar] 屏幕${num} 映射方式 → ${MAPPING_LABEL[choice]}`);
  emit("screen-mapping-change", num, choice);
}

function pickTool(k: AnnoKind) {
  emit("tool", k);
  toolMenuOpen.value = false;
}

function pickMapping(c: MappingChoice) {
  // B2：部分映射窗口模式禁用（即使移除 disabled 强点也被拒）。
  if (c === "partial" && !props.partialAllowed) {
    flog("[toolbar] 部分映射不可用（窗口模式）→ 忽略");
    return;
  }
  flog(`[toolbar] 映射方式 → ${MAPPING_LABEL[c]}`);
  emit("mapping-change", c);
  // 选「全映射」保持菜单展开（无绘制动作，菜单内强制类型区待选）；选「全不
  // 映射」收菜单（无细分项）；选「部分映射」收菜单（需腾出画面框选区域，强制
  // 类型已有默认曲线，可再展开下拉修改）
}

function pickView(m: ViewMode) {
  emit("view-change", m);
  viewMenuOpen.value = false;
}

/** 工具栏根元素（document click 关闭判定用） */
const rootEl = ref<HTMLElement | null>(null);

function closeMenus() {
  toolMenuOpen.value = false;
  viewMenuOpen.value = false;
}

/** 点击组件外 → 关闭全部菜单（菜单项自身点击由各 pick* 处理） */
function onDocClick(e: MouseEvent) {
  const t = e.target as HTMLElement | null;
  if (t && rootEl.value && rootEl.value.contains(t)) return;
  closeMenus();
}

onMounted(() => document.addEventListener("click", onDocClick));
onBeforeUnmount(() => document.removeEventListener("click", onDocClick));
</script>

<template>
  <!-- r15：@wheel.stop / @dblclick.stop 与 topbar 同款镀层防护——工具条上
       滚轮不误缩放成品图，双击工具按钮不冒泡到根层误触发双击复位缩放 -->
  <div ref="rootEl" class="anno-toolbar nahida-surface" @wheel.stop @dblclick.stop>
    <div class="left-group">
      <!-- 工具▾（当前工具图标 + 名称；下拉收纳 8 工具 + 撤销/重做 + 样式） -->
      <div class="dropdown">
        <button
          class="op-btn"
          :class="{ active: toolMenuOpen }"
          :title="`工具：${TOOL_LABELS[tool]}（点击切换）`"
          @click="openMenu('tool')"
        >
          <svg viewBox="0 0 24 24" aria-hidden="true">
            <path v-if="tool === 'rectangle'" d="M4 6h16v12H4z" />
            <path v-else-if="tool === 'ellipse'" d="M12 4a8 8 0 0 1 0 16 8 8 0 0 1 0-16" />
            <path v-else-if="tool === 'arrow'" d="M4 18 16 6M16 6H9M16 6v7" />
            <path v-else-if="tool === 'line'" d="M4 19 20 5" />
            <path v-else-if="tool === 'pen'" d="M4 20l1.5-4.5L16 5l3 3-10.5 10.5L4 20zM13 7l4 4" />
            <path v-else-if="tool === 'eraser'" d="M4 17h9l7-7-4-4-7 7M8 21h12" />
            <path v-else-if="tool === 'text'" d="M12 4 6 20M12 4l6 16M8.3 12.5h7.4" />
            <path v-else-if="tool === 'highlight'" d="M4 18l10-10 4 4L8 22H4v-4zM6 20l3 3" />
            <template v-else-if="tool === 'mosaic'">
              <path d="M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z" />
            </template>
          </svg>
          <span>{{ TOOL_LABELS[tool] }}</span>
          <svg class="caret" viewBox="0 0 24 24" aria-hidden="true"><path d="m7 9 5 5 5-5" /></svg>
        </button>
        <Motion :show="toolMenuOpen" mode="scale">
        <div class="menu nahida-surface">
          <template v-for="(group, gi) in TOOL_GROUPS" :key="gi">
            <div v-if="gi > 0" class="menu-divider"></div>
            <button
              v-for="k in group"
              :key="k"
              class="menu-item"
              :class="{ active: tool === k }"
              @click="pickTool(k)"
            >
              <svg viewBox="0 0 24 24" aria-hidden="true">
                <path v-if="k === 'rectangle'" d="M4 6h16v12H4z" />
                <path v-else-if="k === 'ellipse'" d="M12 4a8 8 0 0 1 0 16 8 8 0 0 1 0-16" />
                <path v-else-if="k === 'arrow'" d="M4 18 16 6M16 6H9M16 6v7" />
                <path v-else-if="k === 'line'" d="M4 19 20 5" />
                <path v-else-if="k === 'pen'" d="M4 20l1.5-4.5L16 5l3 3-10.5 10.5L4 20zM13 7l4 4" />
                <path v-else-if="k === 'eraser'" d="M4 17h9l7-7-4-4-7 7M8 21h12" />
                <path v-else-if="k === 'text'" d="M12 4 6 20M12 4l6 16M8.3 12.5h7.4" />
                <path v-else-if="k === 'highlight'" d="M4 18l10-10 4 4L8 22H4v-4zM6 20l3 3" />
                <template v-else-if="k === 'mosaic'">
                  <path d="M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z" />
                </template>
              </svg>
              <span>{{ TOOL_LABELS[k] }}</span>
            </button>
          </template>
        </div>
        </Motion>
      </div>
      <!-- 撤销 / 重做 / 样式（2026-10-26 用户裁定：从工具▾下拉独立为主栏图标钮，
           沿用现有分组顺序 撤销→重做→样式；仅图标 + title，不铺陈文字控阅读负担） -->
      <button
        class="op-btn icon-only"
        :disabled="!canUndo"
        title="撤销"
        @click="closeMenus(); emit('undo')"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M8 5 3 10l5 5M3 10h11a7 7 0 0 1 7 7" /></svg>
      </button>
      <button
        class="op-btn icon-only"
        :disabled="!canRedo"
        title="重做"
        @click="closeMenus(); emit('redo')"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m16 5 5 5-5 5M21 10H10a7 7 0 0 0-7 7" /></svg>
      </button>
      <button
        class="op-btn icon-only"
        :class="{ active: stylePanelOpen }"
        title="样式（颜色 / 粗细等细节调整）"
        @click="closeMenus(); emit('style-panel')"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <path d="M12 3a9 9 0 0 0 0 18h1.5a1.5 1.5 0 0 0 0-3H12a6 6 0 1 1 6-6c0 1.2-.6 2-1.5 2H15a1 1 0 0 1 0-2h.5A.5.5 0 0 0 16 11V10a6 6 0 0 0-4-7z" />
          <path d="M7.5 10.5h.01M10.5 7.5h.01M14 7.5h.01M16.5 10h.01" />
        </svg>
      </button>
      <!-- 映射方式（2026-11-29）：一个按钮 + 两级子菜单——悬停屏幕行飞出其
           三态选项（06：不按屏拆权限，各屏均可调；部分映射受 crossPartialEnabled
           约束）。 -->
      <template v-if="crossScreen">
        <div class="dropdown">
          <button
            class="op-btn"
            :class="{ active: mappingMenuOpen, 'is-disabled': !mappingVisible }"
            :disabled="!mappingVisible"
            :title="mappingVisible ? '映射方式（各屏独立，仅本次会话有效）' : '映射方式（无 HDR 屏，不可用）'"
            @click="openMenu('mapping')"
          >
            <span>映射方式</span>
            <svg class="caret" viewBox="0 0 24 24" aria-hidden="true"><path d="m7 9 5 5 5-5" /></svg>
          </button>
          <Motion :show="mappingMenuOpen" mode="scale">
          <div
            ref="mappingMenuEl"
            class="menu nahida-surface mapping-menu"
            @mouseleave="hoveredScreen = null"
          >
            <div
              v-for="s in screens"
              :key="s.num"
              :ref="(el) => setRowEl(s.num, el)"
              class="flyout-row"
              :class="{ 'is-disabled': !s.mappable, open: hoveredScreen === s.num }"
              @mouseenter="s.mappable && openRow(s.num)"

              @click="s.mappable && openRow(s.num)"
            >
              <span>屏幕{{ s.num }}</span>
              <span class="flyout-current">{{ MAPPING_LABEL[s.choice] }}</span>
              <svg class="flyout-caret" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 6 6 6-6 6" /></svg>
            </div>
            <!-- 二级菜单作为 mapping-menu 的兄弟层：不再嵌在 flyout-row 内，
                 避免父行高度/层级裁剪；top 按当前 hover 行号计算。 -->
            <Motion :show="!!hoveredEntry" mode="scale">
            <div
              v-if="hoveredEntry"
              class="menu nahida-surface flyout-sub"
              :style="{ top: 'auto', bottom: submenuBottom + 'px' }"
              @mouseenter="cancelClose()"

            >
              <button
                class="menu-item"
                :class="{ active: hoveredEntry.choice === 'map-all' }"
                title="HDR 内容按色调映射导出"
                @click.stop="pickScreen(hoveredEntry.num, 'map-all')"
              >
                <span>全映射</span>
              </button>
              <button
                class="menu-item"
                :class="{ active: hoveredEntry.choice === 'no-map' }"
                title="SDR 直通，恒出 PNG"
                @click.stop="pickScreen(hoveredEntry.num, 'no-map')"
              >
                <span>全不映射</span>
              </button>
              <button
                class="menu-item"
                :class="{ active: hoveredEntry.choice === 'partial' }"
                :disabled="!crossPartialEnabled"
                :title="crossPartialEnabled ? '框选区域走映射，其余直通（共享一套区域，波及屏同步启用）' : '部分映射仅支持区域/全屏（窗口模式不可用）'"
                @click.stop="pickScreen(hoveredEntry.num, 'partial')"
              >
                <span>部分映射</span>
              </button>
            </div>
            </Motion>
          </div>
          </Motion>
        </div>
      </template>      <!-- 全映射▾（单屏处理方式下拉，定稿 10.2；按钮文字=当前选中项；选区与 HDR 屏
           无相交 → mappingVisible=false **置灰**（定稿 14.1；2026-10-25 隐藏改置灰）；
           判据是屏幕能力而非内容判定结果） -->
      <div v-else class="dropdown">
        <button
          class="op-btn"
          :class="{ active: mappingMenuOpen, 'is-disabled': !mappingVisible }"
          :disabled="!mappingVisible"
          :title="mappingVisible ? '处理方式（仅本次会话有效）' : '处理方式（无 HDR 屏，不可用）'"
          @click="openMenu('mapping')"
        >
          <span>{{ MAPPING_LABEL[mappingChoice] }}</span>
          <svg class="caret" viewBox="0 0 24 24" aria-hidden="true"><path d="m7 9 5 5 5-5" /></svg>
        </button>
        <Motion :show="mappingMenuOpen" mode="scale">
        <div class="menu nahida-surface">
          <button
            class="menu-item"
            :class="{ active: mappingChoice === 'map-all' }"
            title="HDR 内容按色调映射导出"
            @click="pickMapping('map-all')"
          >
            <span>全映射</span>
          </button>
          <button
            class="menu-item"
            :class="{ active: mappingChoice === 'no-map' }"
            title="SDR 直通，恒出 PNG"
            @click="pickMapping('no-map')"
          >
            <span>全不映射</span>
          </button>
          <button
            class="menu-item"
            :class="{ active: mappingChoice === 'partial' }"
            :disabled="!partialAllowed"
            :title="partialAllowed ? '框选区域走映射，其余直通（矩形/椭圆/任意形状）' : '部分映射仅支持区域/全屏（窗口模式不可用）'"
            @click="pickMapping('partial')"
          >
            <span>部分映射</span>
          </button>
        </div>
        </Motion>
      </div>
      <!-- HDR▾（视图切换下拉，定稿 10.4/14.1）：常驻显示——
           可用性只看后端 plan 的落点屏支持集（`landingSupports` 含 hdr → 可选；
           F1：不再按选区覆盖屏推导）。默认视图同样按 06 §1/§2：只由落点屏
           支持集决定（HDR 落点屏默认 HDR），内容来源屏/内容类型不参与（H1）。 -->
      <div class="dropdown">
        <button
          class="op-btn"
          :class="{ active: viewMenuOpen }"
          :disabled="!viewSwitchable"
          :title="!viewSwitchable ? '落点屏无 HDR 显示能力，无法切换预览模式' : '预览视图切换（HDR / SDR）'"
          @click="openMenu('view')"
        >
          <span>{{ viewMode === "hdr" ? "HDR" : "SDR" }}</span>
          <svg class="caret" viewBox="0 0 24 24" aria-hidden="true"><path d="m7 9 5 5 5-5" /></svg>
        </button>
        <Motion :show="viewMenuOpen" mode="scale">
        <div class="menu nahida-surface">
          <button
            class="menu-item"
            :class="{ active: viewMode === 'hdr' }"
            :disabled="!hdrPreviewSelectable"
            :title="!hdrPreviewSelectable ? '落点屏（显示屏幕）无 HDR 显示能力，HDR 预览不可用' : 'HDR 预览'"
            @click="pickView('hdr')"
          >
            <span>HDR 预览</span>
          </button>
          <button
            class="menu-item"
            :class="{ active: viewMode === 'sdr' }"
            @click="pickView('sdr')"
          >
            <span>SDR 预览</span>
          </button>
        </div>
        </Motion>
      </div>
      <div class="divider"></div>
    </div>
    <div class="actions">
      <button class="op-btn" :disabled="busy" title="保存（PNG + JXR）" @click="closeMenus(); emit('save')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 3h11l4 4v14H5V3zM8 3v6h8V3M8 21v-7h8v7" /></svg>
        <span>保存</span>
      </button>
      <button class="op-btn" :disabled="busy" title="复制到剪贴板" @click="closeMenus(); emit('copy')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M9 4h11v11H9zM5 9h11v11H5z" /></svg>
        <span>复制</span>
      </button>
      <button class="op-btn" title="设置" @click="closeMenus(); emit('settings')">
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <path d="M12 8.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7z" />
          <path d="M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M18.7 5.3l-2.1 2.1M7.4 16.6l-2.1 2.1" />
        </svg>
        <span>设置</span>
      </button>
      <button class="op-btn close" title="取消 · 返回重选（Esc 退出会话）" @click="closeMenus(); emit('close')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M18 6 6 18M6 6l12 12" /></svg>
        <span>取消</span>
      </button>
    </div>
  </div>
</template>

<style scoped>
.anno-toolbar {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 8px;
  border-radius: 12px;
  /* 去模糊材质走全局 .nahida-surface 类（模板已加）；恒浅暖调深墨图标 */
  color: var(--nahida-ink);
  user-select: none;
  white-space: nowrap;
}

.left-group {
  display: flex;
  align-items: center;
  gap: 2px;
}

.divider {
  width: 1px;
  align-self: stretch;
  margin: 2px 4px;
  background: rgba(70, 65, 58, 0.18);
}

.actions {
  display: flex;
  gap: 2px;
}

/* 下拉容器：菜单绝对定位在按钮上方（向上展开，2026-10-12 布局裁定） */
.dropdown {
  position: relative;
}

.menu {
  /* 下拉/子菜单：与顶部功能条下拉同一类效果（纯淡 120ms），复用模块预设 */
  position: absolute;
  bottom: 42px;
  left: 0;
  min-width: 168px;
  padding: 6px;
  border-radius: 10px;
  /* 材质走全局 .nahida-surface 类（模板已加） */
  color: var(--nahida-ink);
  display: flex;
  flex-direction: column;
  gap: 2px;
  z-index: 30;
}


.flyout-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 7px 12px;
  border-radius: 8px;
  cursor: default;
  white-space: nowrap;
  font: 13px "Microsoft YaHei", sans-serif;
}
.flyout-row:hover,
.flyout-row.open {
  background: rgba(255, 255, 255, 0.08);
}
.flyout-row.is-disabled {
  opacity: 0.4;
}
.flyout-current {
  margin-left: auto;
  font-size: 12px;
  opacity: 0.6;
}
.flyout-caret {
  width: 12px;
  height: 12px;
  opacity: 0.5;
  fill: none;
  stroke: currentColor;
  stroke-width: 2;
}
.flyout-sub {
  left: 100%;
  /* 二级菜单比一级菜单高时，若 top 对齐会向下溢出盖住底部工具栏；
     改为底边对齐一级菜单底边，向上生长，始终留在工具栏上方。 */
  top: auto;
  bottom: 0;
  /* 2026-12-01 修「亚克力底板塌成细条」：继承 .menu 的 bottom:42px 与 top:-6px
     会相对 flyout-row 同时上下拉伸，父行仅一行高 → 高度被压成细条。 */
  height: max-content;
  max-height: calc(100vh - 160px);
  overflow-y: auto;
    padding-left: 4px; /* 视觉间距用 padding：不产生鼠标空洞，子菜单不会被误关 */
  min-width: 132px;
}

.flyout-sub .menu-item {
  flex: 0 0 auto;
}
.mapping-menu {
  min-width: 168px;
  /* 2026-11-29 修「子菜单带滚动条」：飞出式菜单不能被裁剪/滚动，
     绝对定位的二级菜单需要溢出到面板外显示。 */
  overflow: visible;
}
.menu-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--nahida-ink);
  font: 13px "Microsoft YaHei", sans-serif;
  cursor: pointer;
  text-align: left;
  white-space: nowrap;
}

.menu-item:hover {
  background: var(--nahida-hover-green);
}

.menu-item.active {
  background: var(--nahida-green);
  color: var(--nahida-green-deep);
}

.menu-item:disabled {
  opacity: 0.4;
  cursor: default;
}

.menu-item:disabled:hover {
  background: transparent;
}

.menu-divider {
  height: 1px;
  margin: 3px 6px;
  background: rgba(70, 65, 58, 0.14);
}

.op-btn {
  display: flex;
  align-items: center;
  gap: 5px;
  height: 32px;
  padding: 0 10px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--nahida-ink);
  font: 13px "Microsoft YaHei", sans-serif;
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease), opacity var(--nahida-dur) var(--nahida-ease);
}

.op-btn:hover {
  background: var(--nahida-hover-green);
}

/* 选中态：草绿底深字（工具选中态同语义；r8 绿规范） */
.op-btn.active {
  background: var(--nahida-green);
  color: var(--nahida-green-deep);
}

.op-btn.active:hover {
  background: var(--nahida-green-soft);
}

.op-btn:disabled {
  opacity: 0.45;
  cursor: default;
}

.op-btn:disabled:hover {
  background: transparent;
}

.op-btn svg {
  width: 17px;
  height: 17px;
  stroke: currentColor;
  stroke-width: 1.9;
  stroke-linecap: round;
  stroke-linejoin: round;
  fill: none;
}

.op-btn .caret {
  width: 12px;
  height: 12px;
  stroke-width: 2.2;
}

/* 仅图标钮（撤销/重做/样式）：无文字标签，收窄左右内距保持紧凑一致的高度 */
.op-btn.icon-only {
  padding: 0 8px;
}

.menu-item svg {
  width: 16px;
  height: 16px;
  stroke: currentColor;
  stroke-width: 1.9;
  stroke-linecap: round;
  stroke-linejoin: round;
  fill: none;
}

/* 取消（关闭）属危险/退出类动作：静止用正文墨色、**仅悬停**才泛暗红（与部分
   映射取消、清除日志同族——统一「悬停上色」，全局 --nahida-danger 令牌） */
.op-btn.close:hover {
  background: var(--nahida-danger-wash);
  color: var(--nahida-danger);
}
</style>
