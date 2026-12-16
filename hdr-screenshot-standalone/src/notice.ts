import { computed, ref } from "vue";

export type NoticeSeverity = "info" | "success" | "warning" | "error";

export interface NoticeAction {
  label: string;
  run: () => void;
}

export interface NoticeInput {
  severity: NoticeSeverity;
  message: string;
  title?: string;
  detail?: string;
  code?: string;
  durationMs?: number;
  dedupeKey?: string;
  actions?: NoticeAction[];
}

export interface Notice extends NoticeInput {
  id: string;
  createdAt: number;
  count: number;
}

const DEFAULT_DURATION: Record<NoticeSeverity, number> = {
  info: 3000,
  success: 3000,
  warning: 5000,
  error: 7000,
};

const MAX_QUEUE = 3;

/**
 * 提示条（notice）与日志（log）分工——2026-12-06 明确：
 *
 * - **提示 = 瞬时 UI 反馈**：只回答「此刻最该知道的那一句」，可抢占、可按 code
 *   合并、可丢弃；抢占丢掉的只是「上一条的展示时间」，不是信息。
 * - **日志（flog / nlog）= 全量记录**：不抢占、不合并、可检索。保存/复制的耗时、
 *   路径、尺寸、错误堆栈都在日志里；错误提示条只负责给「打开日志」入口。
 *
 * 所以抢占是安全的。抢占按严重级：error(2) > warning(1) > info/success(0)
 * - 同级或更高级 → 立即顶替；info/success 永远顶不掉 error；
 * - 更低级 → 进队列，等当前自然到期；
 * - 带 action 的提示有最短停留（MIN_DWELL_MS），同级抢占不打断用户点击。
 */
function rank(severity: NoticeSeverity): number {
  switch (severity) {
    case "error":
      return 2;
    case "warning":
      return 1;
    default:
      return 0;
  }
}

const MIN_DWELL_MS = 1200;

const current = ref<Notice | null>(null);
const queue = ref<Notice[]>([]);
const ready = ref(false);
let seq = 0;
let timer: number | undefined;
/** 当前提示开始显示的时刻（最短停留判定用）。 */
let shownAt = 0;

const visible = computed(() => current.value);

function clearTimer() {
  if (timer !== undefined) {
    window.clearTimeout(timer);
    timer = undefined;
  }
}

function schedule(notice: Notice) {
  clearTimer();
  shownAt = Date.now();
  const ms = notice.durationMs ?? 0;
  if (ms <= 0) return;
  timer = window.setTimeout(() => dismissNotice(notice.id), ms);
}

function showNext() {
  if (!ready.value || current.value || queue.value.length === 0) return;
  current.value = queue.value.shift() ?? null;
  if (current.value) schedule(current.value);
}

/** 新提示能否立刻顶掉当前（同级/更高级即可；带 action 的同级需过最短停留）。 */
function canPreempt(next: Notice, cur: Notice): boolean {
  const rn = rank(next.severity);
  const rc = rank(cur.severity);
  if (rn > rc) return true;
  if (rn < rc) return false;
  const hasAction = (cur.actions?.length ?? 0) > 0;
  return !hasAction || Date.now() - shownAt >= MIN_DWELL_MS;
}

function mergeInto(target: Notice, input: NoticeInput): Notice {
  return {
    ...target,
    ...input,
    id: target.id,
    createdAt: Date.now(),
    count: target.count + 1,
    actions: input.actions ?? target.actions,
  };
}

/** 入队：按严重级降序排列，队列满时挤掉最低级的一条（error 不被挤掉）。 */
function enqueue(notice: Notice) {
  queue.value.push(notice);
  queue.value.sort((a, b) => rank(b.severity) - rank(a.severity));
  while (queue.value.length > MAX_QUEUE) {
    let lowest = 0;
    for (let i = 1; i < queue.value.length; i++) {
      if (rank(queue.value[i].severity) < rank(queue.value[lowest].severity)) lowest = i;
    }
    queue.value.splice(lowest, 1);
  }
}

/** 发布一条用户可见提示。空消息返回 null。 */
export function notify(input: NoticeInput): string | null {
  if (!input.message.trim()) return null;
  const normalized: NoticeInput = {
    ...input,
    durationMs: input.durationMs ?? DEFAULT_DURATION[input.severity],
  };
  // 同 code/dedupeKey 合并计数（×N），不重复刷屏
  const key = input.dedupeKey ?? input.code;
  if (key) {
    if (current.value && (current.value.dedupeKey ?? current.value.code) === key) {
      current.value = mergeInto(current.value, normalized);
      schedule(current.value);
      return current.value.id;
    }
    const idx = queue.value.findIndex((n) => (n.dedupeKey ?? n.code) === key);
    if (idx >= 0) {
      queue.value[idx] = mergeInto(queue.value[idx], normalized);
      return queue.value[idx].id;
    }
  }
  const notice: Notice = {
    ...normalized,
    id: `n${++seq}`,
    createdAt: Date.now(),
    count: 1,
  };
  if (!ready.value) {
    enqueue(notice);
    return notice.id;
  }
  if (!current.value) {
    current.value = notice;
    schedule(notice);
    return notice.id;
  }
  if (canPreempt(notice, current.value)) {
    // 抢占：当前被顶掉（不丢信息——日志才是记录）；排队中的保留，稍后按级显示
    current.value = notice;
    schedule(notice);
    return notice.id;
  }
  enqueue(notice);
  return notice.id;
}

export function dismissNotice(id?: string) {
  if (id && current.value && current.value.id !== id) return;
  clearTimer();
  current.value = null;
  showNext();
}

/** Mark the window ready; queued notices are flushed in order. */
export function setNoticeReady(value = true) {
  ready.value = value;
  if (value) showNext();
}

/** Test/debug helper: clear all pending notices. */
export function clearNotices() {
  clearTimer();
  current.value = null;
  queue.value = [];
}

export function useNotices() {
  return { current: visible, queue, ready };
}
