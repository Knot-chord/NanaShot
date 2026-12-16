/**
 * 快照式撤销/重做历史（D1）：全量深拷贝快照（正式开发记录裁定——标注元素
 * 为有限集，简单可靠；实测暴露性能问题再评估增量方案，铁律 10.8 先验证再
 * 优化）。操作模式：commit() 在每次变更**开始**时快照当前态，变更完成后
 * push 新态——撤销回到变更前，重做回到变更后。
 */
import { cloneEls, type AnnoEl } from "./model";

const MAX_STEPS = 50;

export class AnnoHistory {
  private stack: AnnoEl[][] = [];
  private idx = -1;

  /** 变更开始：快照当前态（撤销目标）。重复调用只保留首个（连续拖拽一次入栈） */
  begin(els: AnnoEl[]) {
    if (this.idx < this.stack.length - 1) {
      // 新分支：清掉重做侧（撤销后新操作丢弃 redo 栈——标准语义）
      this.stack.length = this.idx + 1;
    }
    this.stack.push(cloneEls(els));
    if (this.stack.length > MAX_STEPS) this.stack.shift();
    this.idx = this.stack.length - 1;
  }

  /** 变更完成：push 新态 */
  commit(els: AnnoEl[]) {
    if (this.idx >= this.stack.length - 1) {
      this.stack.push(cloneEls(els));
      if (this.stack.length > MAX_STEPS) this.stack.shift();
    }
    this.idx = this.stack.length - 1;
  }

  /** 撤销：返回撤销后的列表（无历史返回 null） */
  undo(): AnnoEl[] | null {
    if (this.idx <= 0) return null;
    this.idx--;
    return cloneEls(this.stack[this.idx]);
  }

  /** 重做：返回重做后的列表（无前进历史返回 null） */
  redo(): AnnoEl[] | null {
    if (this.idx >= this.stack.length - 1) return null;
    this.idx++;
    return cloneEls(this.stack[this.idx]);
  }

  canUndo() {
    return this.idx > 0;
  }
  canRedo() {
    return this.idx < this.stack.length - 1;
  }

  /** 会话重置：清空全部历史 */
  reset() {
    this.stack = [];
    this.idx = -1;
  }
}
