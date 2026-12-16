/**
 * 窗口事件注册（唯一入口）。
 *
 * 为什么要有这一层（根因）：
 *   1. 组件里 `onMounted(async () => { un = await win.listen(...) })` 存在竞态——
 *      await 期间组件被卸载（HMR/窗口重建）时 un 拿不到，监听器永久泄漏；
 *      泄漏后同一事件会被处理两次（reset 双执行、快照双触发、ready 等待重复起表
 *      → 假超时、工具栏概率消失）。
 *   2. 每个事件各自 listen，没有"同一事件只挂一次"的约束。
 *
 * 本模块的约束：
 *   - **同步订阅**：`subscribeWindowEvent()` 立刻登记 handler，不返回 Promise，
 *     组件代码里没有 await 窗口 → 不可能出现"注册到一半被卸载"。
 *   - **单例底层**：同一事件（同一窗口标签）只创建一次 Tauri 监听，
 *     多个订阅者共享；订阅者清零时销毁。
 *   - **卸载即退订**：组件 onUnmounted 调用 dispose()；若底层监听还在建立中，
 *     建立完成时发现订阅数为 0 会立刻销毁。
 *
 * 使用：
 *   const sub = subscribeWindowEvent<{clip?:boolean}>("hdr-layer-ready", (p) => {...});
 *   onUnmounted(() => sub.dispose());
 */
import { getCurrentWindow } from "@tauri-apps/api/window";

type Handler = (payload: unknown) => void;

interface Group {
  handlers: Set<Handler>;
  un: (() => void) | null;
  binding: boolean;
}

const groups = new Map<string, Group>();
/** 按窗口标签隔离：overlay / settings 各自独立（同名事件互不串台）。 */
function eventKey(event: string): string {
  return `${getCurrentWindow().label}::${event}`;
}

export interface Subscription {
  dispose(): void;
}

export function subscribeWindowEvent<T>(
  event: string,
  handler: (payload: T) => void
): Subscription {
  const key = eventKey(event);
  let g = groups.get(key);
  if (!g) {
    g = { handlers: new Set(), un: null, binding: false };
    groups.set(key, g);
  }
  const h = handler as Handler;
  g.handlers.add(h);

  if (!g.un && !g.binding) {
    g.binding = true;
    void bind(key, event, g);
  }

  return {
    dispose() {
      const cur = groups.get(key);
      if (!cur) return;
      cur.handlers.delete(h);
      if (cur.handlers.size === 0) {
        cur.un?.();
        cur.un = null;
        if (!cur.binding) groups.delete(key);
      }
    },
  };
}

async function bind(key: string, event: string, g: Group): Promise<void> {
  try {
    const un = await getCurrentWindow().listen(event, (e) => {
      // 拷贝一份再派发：handler 里可能 dispose（自我退订），不能边遍历边改 Set
      for (const h of [...g.handlers]) {
        try {
          h(e.payload);
        } catch (err) {
          // 单个订阅者抛错不影响其它订阅者
          // eslint-disable-next-line no-console
          console.error(`[events] ${event} 处理异常`, err);
        }
      }
    });
    g.binding = false;
    if (g.handlers.size === 0) {
      // 建立期间订阅者已全部退订：立刻销毁，不留悬空监听
      un();
      groups.delete(key);
    } else {
      g.un = un;
    }
  } catch (err) {
    g.binding = false;
    groups.delete(key);
    // eslint-disable-next-line no-console
    console.error(`[events] ${event} 注册失败`, err);
  }
}
