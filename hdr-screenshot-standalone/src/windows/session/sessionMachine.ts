// 截取会话状态机（2026-12-08 底座；2026-12-09 第 3 步收敛）。
//
// 设计原则（对应 XState 的 "async as state"）：把"正在异步进行"建模成状态本身，
// 任务挂在状态上——离开状态由**认领号过期**作废在途链，晚到的结果自己退场。
//
// **刻意不用"enter/exit 动作"**（2026-12-09 用户提醒后的定稿）：状态一变就隐式
// 跑一段回调，属于"隐式控制流"——执行顺序不可见、失败只能靠猜，和当年被退掉的
// 全局鼠标钩是同一类坑。本文件只做两件事：查表（许可）+ 由事件决定目标阶段；
// **副作用一律留在调用方原地**（同一个函数里，紧接在迁移之后），可读、可断点、
// 可 grep。表里的每个事件都必须有真实派发点（见下方「派发点」注释）。

export type CaptureMode = "region" | "window" | "fullscreen";

/** 会话阶段：ready 待选 / capturing 捕获中 / placing 过渡中 / marking 标记 / closing 收尾 */
export type SessionStage = "ready" | "capturing" | "placing" | "marking" | "closing";

export type SessionEvent =
  | { type: "mode.set"; mode: CaptureMode }
  | { type: "confirm" }
  | { type: "capture.done" }
  | { type: "capture.fail" }
  | { type: "anim.done" }
  | { type: "cancel" }
  | { type: "exit" };

/**
 * 状态转移表：表里有 → 允许；没有 → 忽略（记日志）。
 * 关键不变量：
 *  - 只有 ready 能发起 confirm（防止重复确认/交错）；
 *  - cancel 只在 ready 之外有意义（ready 下等于无操作）；
 *  - closing 是终态，任何事件都不再改变它。
 */
const TABLE: Record<SessionStage, Partial<Record<SessionEvent["type"], SessionStage>>> = {
  ready: {
    "mode.set": "ready",
    confirm: "capturing",
    // 唤醒层取消：**允许**，但阶段不变（无选区 → 调用方退出会话；有选区 → 清选区
    // 回到同一 ready）。此前表里缺这项，导致唤醒层按 ✕ 被当成"非法事件"忽略
    // ——✕ 在最底层等价 Esc 的语义被破坏（2026-12-08 修正）。
    cancel: "ready",
    exit: "closing",
  },
  capturing: {
    "capture.done": "placing",
    "capture.fail": "ready",
    cancel: "ready",
    // 捕获在途时切模式：同样落回 ready（用户裁定 2026-12-09：点顶部功能的对应
    // 截图工具 = 重置到该模式的唤醒态，不管当前在标记界面还是捕获/过渡中）。
    // 在途捕获由 resetToEdit 释放认领、链自身在检查点退场，不靠额外判断。
    "mode.set": "ready",
    exit: "closing",
  },
  placing: {
    "anim.done": "marking",
    cancel: "ready",
    // 过渡中才发现成品图没出来（裁剪/解码全链路失败）：等价捕获失败，回唤醒态重试。
    // 派发点 = confirmSelection 的"成品图生成失败"回滚分支。
    "capture.fail": "ready",
    // 过渡中切模式/形状 = 放弃这次完成态、回到重选（实际复位由 resetToEdit 执行）
    "mode.set": "ready",
    exit: "closing",
  },
  marking: {
    cancel: "ready",
    "mode.set": "ready",
    exit: "closing",
  },
  closing: {},
};

/** 返回下一阶段；null = 该事件在当前阶段不允许（调用方应忽略并记录）。 */
export function nextStage(
  stage: SessionStage,
  event: SessionEvent
): SessionStage | null {
  return TABLE[stage][event.type] ?? null;
}

/**
 * 表内各事件的**真实派发点**（grep 这些位置即可审计"状态是谁改的"）：
 * - `confirm`      → `useSessionFlow.beginCapture()`（选区 ✓ / Enter / 窗口单击 / 全屏自动）
 * - `capture.done` → 同一条确认链"成品图就位、开始过渡"处
 * - `capture.fail` → 链内失败回滚（无悬停窗口 / 成品图生成失败）与 `finally` 兜底
 * - `anim.done`    → 过渡动画 onfinish（SDR/HDR 两条各有一处 + 兜底两处）
 * - `cancel`       → `resetToEdit()` 收尾（✕ / 底部取消 / 切模式 / 切形状共用）
 * - `exit`         → `dismiss()`（Esc / 右键 / 失焦 / 收口）
 * - `mode.set`     → `useSelection.applyModeChange()`（顶栏工具点击 / 后端广播）
 *
 * `mode.set` 只用于**许可查询**（模式切换是否允许），实际阶段回落由随后的
 * `resetToEdit()` 以 `cancel` 完成——不是"有事件没派发"，是有意让它只读表。
 */

/** 旧 `phase` 的类型（阶段真源化后只作读视图的返回类型）。 */
export type SessionPhase = "edit" | "placing" | "done";

/** 阶段 → 旧 `phase` 读视图（第 3 步：阶段是唯一真源，phase 只读）。
 *  `capturing` 仍属于编辑态——成品图还没落定，UI 还是框选画面。 */
export function phaseOf(stage: SessionStage): SessionPhase {
  if (stage === "placing") return "placing";
  if (stage === "marking" || stage === "closing") return "done";
  return "edit";
}

/** 阶段 → 旧 `confirmed` 读视图：成品图已落定（过渡中或已标记）。 */
export function confirmedOf(stage: SessionStage): boolean {
  return stage === "placing" || stage === "marking";
}

/** 阶段语义标签（日志用）。 */
export function stageLabel(stage: SessionStage): string {
  return stage;
}
