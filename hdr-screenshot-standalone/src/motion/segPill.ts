// 档位滑动指示器（2026-12-09 · 切片 S8）：标注样式面板的 `.seg` 组共用。
//
// 分工（三轮返工后的定稿，逐条对应被指出的问题）：
// - **几何归 JS**：位置/宽度/高度由 `.active` 实测得出，写 `transform: translateX()`
//   与真实 `width`——**不用 scaleX**：横向缩放会把圆角一起拉扁（1px 圆角矩形放大 40 倍
//   后左右圆角变斜边，看着像"手绘四边形"）。设置页标签页也是动真实宽度，这里与它同法。
// - **外观归 CSS**：颜色/圆角/过渡/层级都在 `motion.css` 的 `.m-seg-pill`；JS 不写外观。
// - **触发归 DOM 事件**：MutationObserver（子元素 class / aria-selected 变化）+ ResizeObserver
//   （尺寸变化），不依赖 Vue 补丁时机。点击仍走各按钮自己的 handler，指令不改状态。
//
// 降级（都不隐藏问题）：找不到 `.active` → 指示器透明；尺寸为 0 → 同样透明；
// 观察器不可用 → 只在 mounted/updated 时同步一次。
import type { Directive } from "vue";

const PILL = "m-seg-pill";

type Host = HTMLElement & {
  __segPillRo?: ResizeObserver;
  __segPillMo?: MutationObserver;
};

function ensurePill(host: HTMLElement): HTMLElement {
  let pill = host.querySelector<HTMLElement>(`:scope > .${PILL}`);
  if (!pill) {
    pill = document.createElement("span");
    pill.className = PILL;
    // 只建元素、不写样式：外观由 motion.css 的 .m-seg-pill 唯一提供
    host.insertBefore(pill, host.firstChild);
  }
  // 定位基准：指示器是 absolute，需要宿主作为定位容器（几何前提，不是外观）
  if (getComputedStyle(host).position === "static") host.style.position = "relative";
  return pill;
}

function sync(host: HTMLElement, instant = false) {
  const pill = ensurePill(host);
  const active =
    host.querySelector<HTMLElement>(":scope > .active") ??
    host.querySelector<HTMLElement>(":scope > [aria-selected='true']");
  if (!active || active.offsetWidth <= 0 || active.offsetHeight <= 0) {
    pill.style.opacity = "0";
    return;
  }
  if (instant) pill.dataset.instant = "1";
  // 位置走 transform（不触发重排），宽度/高度写真实像素（圆角不会被拉扁）
  pill.style.width = `${active.offsetWidth}px`;
  pill.style.height = `${active.offsetHeight}px`;
  pill.style.transform = `translate(${active.offsetLeft}px, ${active.offsetTop}px)`;
  pill.style.opacity = "1";
  if (instant) {
    // 首帧定位不播动画（否则面板一打开就滑一下）：[data-instant] 在 CSS 里关过渡
    requestAnimationFrame(() => {
      delete pill.dataset.instant;
    });
  }
}

/** 观察容器：子元素的 class（.active 切换）与尺寸变化都立即重算 */
function observe(el: Host) {
  el.__segPillRo?.disconnect();
  el.__segPillMo?.disconnect();
  if (typeof ResizeObserver !== "undefined") {
    const ro = new ResizeObserver(() => sync(el));
    ro.observe(el);
    for (const child of Array.from(el.children)) ro.observe(child);
    el.__segPillRo = ro;
  }
  if (typeof MutationObserver !== "undefined") {
    const mo = new MutationObserver(() => sync(el));
    mo.observe(el, {
      attributes: true,
      attributeFilter: ["class", "aria-selected", "disabled"],
      subtree: true,
      childList: true,
    });
    el.__segPillMo = mo;
  }
}

/** v-seg-pill：挂在档位容器（.seg …）上；高亮块自动跟随 `.active` 子元素 */
export const vSegPill: Directive<HTMLElement> = {
  mounted(el) {
    sync(el, true);
    observe(el as Host);
  },
  updated(el) {
    sync(el);
    observe(el as Host);
  },
  unmounted(el) {
    const host = el as Host;
    host.__segPillRo?.disconnect();
    host.__segPillMo?.disconnect();
  },
};
