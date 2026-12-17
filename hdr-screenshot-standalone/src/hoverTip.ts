// 自定义悬停提示（2026-11-29 起用于标记界面；2026-12-17 抽为共享模块，设置页用同一套视觉/延时）。
// 原生 title 提示样式由浏览器决定（慢、丑、跨屏可能错位）；这里把 title 接管为 data-tip，
// 悬停 900ms 后贴着元素上方显示；上方放不下时翻到下方，并钳制在当前视口/屏内。
// 视觉真源：src/styles/global.css 的 .nahida-hover-tip。

/** 自定义定位回调：返回 true 已定位；false/不传则使用视口默认定位。 */
export type HoverTipPlace = (el: HTMLElement, tip: HTMLDivElement) => boolean | void;

export function installHoverTip(place?: HoverTipPlace): () => void {
  let tipEl: HTMLDivElement | null = null;
  let tipShowTimer: number | undefined;

  function clearTimer() {
    if (tipShowTimer !== undefined) {
      window.clearTimeout(tipShowTimer);
      tipShowTimer = undefined;
    }
  }

  function hideTip() {
    clearTimer();
    if (tipEl) tipEl.style.display = "none";
  }

  function defaultPlace(el: HTMLElement, tip: HTMLDivElement) {
    const r = el.getBoundingClientRect();
    const w = tip.offsetWidth;
    const h = tip.offsetHeight;
    let left = r.left + r.width / 2 - w / 2;
    let top = r.top - h - 8;
    if (top < 8) top = r.bottom + 8;
    left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
    top = Math.max(8, Math.min(top, window.innerHeight - h - 8));
    tip.style.left = `${Math.round(left)}px`;
    tip.style.top = `${Math.round(top)}px`;
    tip.style.transform = "";
    tip.style.transformOrigin = "top left";
  }

  function showTip(text: string, el: HTMLElement) {
    if (!text) {
      hideTip();
      return;
    }
    if (!tipEl) {
      tipEl = document.createElement("div");
      tipEl.className = "nahida-hover-tip";
      document.body.appendChild(tipEl);
    }
    tipEl.textContent = text;
    tipEl.style.display = "block";
    const handled = place ? place(el, tipEl) : false;
    if (!handled) defaultPlace(el, tipEl);
  }

  function scheduleTip(text: string, el: HTMLElement) {
    clearTimer();
    if (!text) return;
    // 悬停 900ms 才出现：扫过按钮时不闪，只有真正停留才提示（与标记界面一致）。
    tipShowTimer = window.setTimeout(() => {
      tipShowTimer = undefined;
      showTip(text, el);
    }, 900);
  }

  function onTipOver(e: MouseEvent) {
    const t = e.target as HTMLElement | null;
    if (!t || !t.closest) return;
    const withTitle = t.closest("[title]") as HTMLElement | null;
    if (withTitle) {
      // 只接管原生 title：转存 data-tip，避免浏览器再画自己的提示。
      withTitle.setAttribute("data-tip", withTitle.getAttribute("title") || "");
      withTitle.removeAttribute("title");
    }
    const hit = t.closest("[data-tip]") as HTMLElement | null;
    if (hit && !(hit as HTMLButtonElement).disabled) {
      scheduleTip(hit.getAttribute("data-tip") || "", hit);
    } else {
      hideTip();
    }
  }

  document.addEventListener("mouseover", onTipOver, true);
  document.addEventListener("mouseout", hideTip, true);
  window.addEventListener("blur", hideTip);

  return () => {
    document.removeEventListener("mouseover", onTipOver, true);
    document.removeEventListener("mouseout", hideTip, true);
    window.removeEventListener("blur", hideTip);
    hideTip();
    tipEl?.remove();
    tipEl = null;
  };
}
