<script setup lang="ts">
/**
 * 动效模块 · 统一入口（独立组件，不依赖 app 任何代码）。
 *
 * 用法：<Motion :show="cond" mode="axisY"><div class="panel" /></Motion>
 *
 * 实现（2026-12-07 重做，按 Apple WWDC18《Designing Fluid Interfaces》）：
 * - **WAAPI 驱动**，不用 CSS 类：CSS transition 会被组件自身的 transition
 *   声明覆盖（scoped 选择器优先级更高），上一版正是因此"动画直接消失"；
 *   WAAPI 直接作用在元素上，不受 CSS 优先级影响。
 * - **可中断**：进场/退场用 `el.animate(...)`；中途反向时先 cancel 再起新动画，
 *   从当前值继续（不是从头重播）。
 * - **弹簧语义**：入场 320ms / 退场 140ms（tokens 里的 SPRING），曲线统一为
 *   Apple 口径：入场 Ease Out（减速落地）、退场 easeIn（加速让开）；可中断、无回弹。
 *
 * 约定：子节点必须单根元素；组件不写时长/曲线（全部来自 tokens）。
 */
import { computed } from "vue";
import { MODE_TIMING, type MotionMode } from "./tokens";

const props = withDefaults(
  defineProps<{
    show: boolean;
    mode?: MotionMode;
    /** out-in：先退场再入场（内容交接用，避免重叠交叉） */
    outIn?: boolean;
    /** 立即隐藏（不播退场）：用于窗口隐藏期间的卸载，避免半程退场被打断成闪 */
    instantHide?: boolean;
    /** 覆盖入场时长/曲线：启动场景里首帧合成晚于信号，需要更长更缓的入场 */
    enterMs?: number;
    enterEase?: string;
  }>(),
  { mode: "fade", outIn: false, instantHide: false }
);

const transitionMode = computed(() => (props.outIn ? "out-in" : undefined));

/** 每种模式在"隐藏"态的起始形态。 */
function hiddenFrame(mode: MotionMode): Keyframe {
  switch (mode) {
    case "axisY":
      return { opacity: 0, translate: "0 6px" };
    case "axisX":
      return { opacity: 0, translate: "10px 0" };
    case "axisXBack":
      return { opacity: 0, translate: "-10px 0" };
    case "scale":
      return { opacity: 0, scale: "0.97", translate: "0 4px" };
    case "fade":
    default:
      return { opacity: 0 };
  }
}

function visibleFrame(mode: MotionMode): Keyframe {
  if (mode === "axisY" || mode === "axisX" || mode === "axisXBack") {
    return { opacity: 1, translate: "0 0" };
  }
  if (mode === "scale") return { opacity: 1, scale: "1", translate: "0 0" };
  return { opacity: 1 };
}

/** 元素上正在跑的动画（同一元素同一时刻只允许一条，反向时从当前值续上）。 */
const running = new WeakMap<Element, Animation>();

function play(el: Element, from: Keyframe, to: Keyframe, durationMs: number, easing: string) {
  running.get(el)?.cancel();
  const anim = el.animate([from, to], {
    duration: durationMs,
    easing,
    fill: "both",
  });
  running.set(el, anim);
  return anim;
}

function onEnter(el: Element, done: () => void) {
  (el as HTMLElement).style.pointerEvents = "";
  const t = MODE_TIMING[props.mode];
  const dur = props.enterMs ?? t.enterMs;
  const ease = props.enterEase ?? t.easeIn;
  play(el, hiddenFrame(props.mode), visibleFrame(props.mode), dur, ease)
    .finished.catch(() => {})
    .finally(done);
}

function onLeave(el: Element, done: () => void) {
  if (props.instantHide) {
    running.get(el)?.cancel();
    done();
    return;
  }
  // 退场期间不再接受点击：元素还在 DOM 里淡出，避免误点到"幽灵菜单项"
  (el as HTMLElement).style.pointerEvents = "none";
  const t = MODE_TIMING[props.mode];
  play(el, visibleFrame(props.mode), hiddenFrame(props.mode), t.exitMs, t.easeOut)
    .finished.catch(() => {})
    .finally(done);
}
</script>

<template>
  <Transition :mode="transitionMode" :css="false" @enter="onEnter" @leave="onLeave">
    <slot v-if="props.show" />
  </Transition>
</template>
