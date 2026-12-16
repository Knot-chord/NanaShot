// 跨层同步的"只发最新"能力（P2 车道）：
//
// 背景与铁律：跨层流量**不设频率值**——不允许用 `setTimeout(固定毫秒)` 给
// 连续量定速。频率只由合法的时钟决定：输入速率、rAF 帧率、管线背压、刷新率。
// 因此这里只提供两种"合并并派发"的时机，不含任何时间常量：
//
//   mode: "now"   —— 立刻派发（微任务），但**同一次任务内多次调用只发一次**，
//                    且发送未完成时再来的调用并入下一次（latest-wins + 单飞）。
//                    适合"跟随输入"的连续量：几何、光标位置。
//   mode: "frame" —— 合并到下一帧（rAF）派发。适合"一帧一次就够"的量：
//                    色块、缩略图。
//
// 设计要点：
// 1) **latest-wins**：只保留最新一份数据，中间的被丢弃（音频/视频流语义）。
// 2) **单飞（single-flight）**：上一发未完成时不并发再发，避免命令堆积把主线程
//    和 IPC 队列压满（这是旧实现用固定节流想解决的问题，但固定值会封顶帧率）。
// 3) **dirty**：脏标记保证"没有新数据就不发"，空闲期零 IPC。
//
// 与后端的契约：后端对同一类连续量只认最新（幂等应用），所以丢中间帧是安全的。

type Sender<T> = (value: T) => Promise<unknown> | void;

export interface LatestSink<T> {
  /** 送入一份新数据（合并 + 按 mode 派发） */
  push(value: T): void;
  /** 立即把"最新一份"发出去（拖动结束/会话复位等边界用） */
  flush(): void;
  /** 丢弃尚未派发的数据（收口时用，避免发到已死会话） */
  cancel(): void;
}

export function createLatestSink<T>(
  send: Sender<T>,
  opts: { mode?: "now" | "frame" } = {}
): LatestSink<T> {
  const mode = opts.mode ?? "now";
  let latest: { value: T } | null = null;
  let inFlight = false;
  let scheduled = false;
  let rafId: number | undefined;

  const dispatch = () => {
    scheduled = false;
    rafId = undefined;
    if (inFlight || latest === null) return;
    const value = latest.value;
    latest = null;
    inFlight = true;
    // send 允许同步返回（void）或返回 Promise；两者都按"完成即释放单飞"处理
    const done = () => {
      inFlight = false;
      if (latest !== null) schedule(); // 期间又有新值 → 立刻补发最新一份
    };
    try {
      const r = send(value);
      if (r && typeof (r as Promise<unknown>).then === "function") {
        (r as Promise<unknown>).then(done, done);
      } else {
        done();
      }
    } catch {
      done();
    }
  };

  const schedule = () => {
    if (scheduled) return;
    scheduled = true;
    if (mode === "frame") {
      rafId = window.requestAnimationFrame(dispatch);
      return;
    }
    // mode "now"：合并到当前微任务末尾——同一次事件循环内的多次 push 只发一次，
    // 且不引入任何毫秒常量。
    void Promise.resolve().then(dispatch);
  };

  return {
    push(value: T) {
      latest = { value };
      schedule();
    },
    flush() {
      if (rafId !== undefined) {
        window.cancelAnimationFrame(rafId);
        rafId = undefined;
      }
      scheduled = false;
      // flush 是边界动作：即使上一发还在飞，也把最新一份排进补发队列
      if (latest !== null && inFlight) schedule();
      else dispatch();
    },
    cancel() {
      latest = null;
      if (rafId !== undefined) {
        window.cancelAnimationFrame(rafId);
        rafId = undefined;
      }
      scheduled = false;
    },
  };
}

export interface LatestTask<T> {
  /** 用新参数发起任务；上一次未完成时只记录最新参数，完成后自动补跑 */
  run(arg: T): void;
  /** 丢弃尚未发起的请求 */
  cancel(): void;
}

/**
 * "只处理最新一次请求"的任务槽：用于**请求-响应型**的连续量（如取色采样）。
 *
 * 与 `createLatestSink` 的区别：sink 关心"发出去"，task 关心"拿回结果"；
 * 两者共用同一套 latest-wins + 单飞语义，都不含时间常量。
 */
export function createLatestTask<T, R>(
  task: (arg: T) => Promise<R>,
  onResult: (result: R) => void
): LatestTask<T> {
  let pending: { arg: T } | null = null;
  let running = false;

  const pump = () => {
    if (running || pending === null) return;
    const arg = pending.arg;
    pending = null;
    running = true;
    task(arg).then(
      (r) => {
        running = false;
        onResult(r);
        pump();
      },
      () => {
        running = false;
        pump();
      }
    );
  };

  return {
    run(arg: T) {
      pending = { arg };
      pump();
    },
    cancel() {
      pending = null;
    },
  };
}

