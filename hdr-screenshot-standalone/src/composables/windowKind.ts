import { getCurrentWindow } from "@tauri-apps/api/window";
import { computed } from "vue";

/** 窗口类型：由 Tauri 窗口 label 决定，避免 hash 路由在透明窗口上的时序问题。
 * 2026-08-31 单窗口化：selector 已并入 overlay（内嵌功能条） */
export type WindowKind = "overlay" | "settings" | "unknown";

export function useWindowKind() {
  return computed<WindowKind>(() => {
    const label = getCurrentWindow().label;
    if (label === "overlay" || label === "settings") {
      return label;
    }
    return "unknown";
  });
}
