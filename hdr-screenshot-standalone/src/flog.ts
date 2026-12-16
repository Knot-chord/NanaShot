/**
 * 前端日志桥接（2026-09 日志 v7 组 D Step 5 分级发送）：统一替代三窗口
 * 各自内联的 flog（旧实现单级别 INFO、无重试——后端签名升级后全部收编于此）。
 *
 * 分级策略：
 * - error/warn 立即发送（先捎带补发暂存队列，保证日志文件内时序）
 * - info/debug 批量发送（100ms 或 10 条先到先发，降低 IPC 频次）
 * - invoke 失败进本地暂存队列（256 条满丢最旧防内存雪崩），下次发送时补发
 *
 * 后端 frontend_log(level, line, source?, code?) 按级别路由 nlog_err!/nlog_warn!/nlog!/
 * nlog_debug!（debug 默认滤除，NAHIDA_LOG=debug 放行）。保留 console 同镜像
 * 输出（开发态可见；release 无控制台场景落盘归因——经验铁律：复现后先看日志）。
 */
import { invoke } from "@tauri-apps/api/core";

export type FlogLevel = "error" | "warn" | "info" | "debug";

export interface FlogContext {
  /** 逻辑来源：settings / overlay / session / capture / preview */
  source?: string;
  /** 稳定事件码：save.png.failed / hdr.layer.unavailable */
  code?: string;
}

interface LogItem extends FlogContext {
  level: FlogLevel;
  line: string;
}

const BATCH_MS = 100;
const BATCH_MAX = 10;
const PENDING_MAX = 256;

/** 批量暂存（info/debug 待发，条数或时限先到先发） */
let batch: LogItem[] = [];
let batchTimer: ReturnType<typeof setTimeout> | null = null;
/** 发送失败暂存（下次发送补发；满 256 丢最旧） */
let pending: LogItem[] = [];

function trySend(item: LogItem) {
  void invoke("frontend_log", {
    level: item.level,
    line: item.line,
    source: item.source ?? null,
    code: item.code ?? null,
  }).catch(() => {
    if (pending.length >= PENDING_MAX) pending.shift();
    pending.push(item);
  });
}

/** 补发暂存队列（先旧后新——失败再入队，仍按入队序） */
function flushPending() {
  if (pending.length === 0) return;
  const retry = pending;
  pending = [];
  for (const it of retry) trySend(it);
}

function flushBatch() {
  if (batchTimer !== null) {
    clearTimeout(batchTimer);
    batchTimer = null;
  }
  const items = batch;
  batch = [];
  if (items.length === 0) return;
  // 先补发暂存（更旧）再发本批，保证落盘时序
  flushPending();
  for (const it of items) trySend(it);
}

export function flog(msg: string, level: FlogLevel = "info", ctx?: FlogContext) {
  if (level === "error") console.error(msg);
  else if (level === "warn") console.warn(msg);
  else console.log(msg);
  const item: LogItem = { level, line: msg, ...ctx };
  if (level === "error" || level === "warn") {
    // 立即路径：先补发暂存再发本条
    flushPending();
    trySend(item);
    return;
  }
  batch.push(item);
  if (batch.length >= BATCH_MAX) {
    flushBatch();
  } else if (batchTimer === null) {
    batchTimer = setTimeout(flushBatch, BATCH_MS);
  }
}
