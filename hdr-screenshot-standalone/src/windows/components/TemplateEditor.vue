<script setup lang="ts">
// 保存命名/分类模板编辑器：模板仍是唯一存储格式（字符串，如 {日期}/{应用名}），
// 这里只把 {变量} 渲染成输入框内的代码胶囊；自由文字可直接输入、粘贴。
// 点击下方变量按钮在当前光标处插入整块胶囊（不破坏自由文本顺序）。
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";

interface TokenDef {
  key: string;
  /** 可选的说明（title 提示） */
  hint?: string;
}
const props = defineProps<{
  modelValue: string;
  tokens: TokenDef[];
  placeholder?: string;
  ariaLabel?: string;
}>();
const emit = defineEmits<{
  (e: "update:modelValue", v: string): void;
  (e: "commit", v: string): void;
}>();

const editor = ref<HTMLDivElement | null>(null);
/** 当前模板已用的变量 key：变量栏据此禁用重复项（同一模板里重复变量没有独立含义）。 */
const usedKeys = ref<string[]>([]);
let savedRange: Range | null = null;
let commitTimer: number | null = null;

function clearCommitTimer() {
  if (commitTimer !== null) {
    window.clearTimeout(commitTimer);
    commitTimer = null;
  }
}

/** 输入停顿 500ms 自动落盘；失焦/插入胶囊也会立即落盘（防点其他设置前编辑丢失）。 */
function scheduleCommit() {
  clearCommitTimer();
  commitTimer = window.setTimeout(() => {
    commitTimer = null;
    emit("commit", currentValue());
  }, 500);
}

function knownKeys(): Set<string> {
  return new Set(props.tokens.map((t) => t.key));
}

function makePill(key: string): HTMLSpanElement {
  const pill = document.createElement("span");
  pill.className = "tpl-pill";
  pill.contentEditable = "false";
  // data-token 存变量名（不含花括号）；花括号只是存储序列化语法。
  pill.dataset.token = key;
  pill.textContent = key;
  return pill;
}

function refreshUsedTokens() {
  const el = editor.value;
  if (!el) return;
  usedKeys.value = Array.from(el.querySelectorAll<HTMLElement>(".tpl-pill"))
    .map((p) => p.dataset.token || "")
    .filter(Boolean);
}

/**
 * 存储模板 → 文本节点 + 胶囊：
 * - `{{` / `}}` 解码为字面 `{` / `}`（手动输入的花括号，不产生胶囊）；
 * - 单个 `{key}` 只有 key 在变量表里才渲染为胶囊（变量只能由点击下方按钮插入）；
 * - 未知 `{xxx}` 原样作为普通文字。
 */
function render(v: string) {
  const el = editor.value;
  if (!el) return;
  el.textContent = "";
  const keys = knownKeys();
  let text = "";
  let i = 0;
  const flush = () => {
    if (text) {
      el.appendChild(document.createTextNode(text));
      text = "";
    }
  };
  while (i < v.length) {
    if (v.startsWith("{{", i)) {
      text += "{";
      i += 2;
      continue;
    }
    if (v.startsWith("}}", i)) {
      text += "}";
      i += 2;
      continue;
    }
    if (v[i] === "{") {
      const m = /^\{([^{}\s]+)\}/.exec(v.slice(i));
      if (m && keys.has(m[1])) {
        flush();
        el.appendChild(makePill(m[1]));
        i += m[0].length;
        continue;
      }
    }
    text += v[i];
    i += 1;
  }
  flush();
  refreshUsedTokens();
}

/** DOM → 存储模板：文本里的花括号双写转义；只有胶囊才是单花括号变量。 */
function serialize(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) {
    return (node.textContent || "").replace(/\{/g, "{{").replace(/\}/g, "}}");
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return "";
  const el = node as HTMLElement;
  if (el.dataset.token) return `{${el.dataset.token}}`;
  if (el.tagName === "BR") return "";
  let out = "";
  for (const child of Array.from(el.childNodes)) out += serialize(child);
  return out;
}

function currentValue(): string {
  return editor.value ? serialize(editor.value) : "";
}

function syncFromModel(v: string) {
  if (!editor.value) return;
  if (currentValue() === v) return;
  render(v);
}

watch(
  () => props.modelValue,
  (v) => {
    // 正在输入/聚焦时，旧 commit 的异步回读（或设置广播）绝不能重绘并吞掉刚打的文字；
    // 失去焦点后的 onBlur 会把当前 DOM 值作为最新值提交。
    if (document.activeElement === editor.value && currentValue() !== v) return;
    syncFromModel(v);
  }
);
function rememberSelection() {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !editor.value) return;
  const range = sel.getRangeAt(0);
  if (editor.value.contains(range.commonAncestorContainer)) savedRange = range.cloneRange();
}

function restoreRange(): Range {
  const el = editor.value!;
  if (savedRange && el.contains(savedRange.startContainer)) return savedRange.cloneRange();
  const r = document.createRange();
  r.selectNodeContents(el);
  r.collapse(false);
  return r;
}

function emitValue(commit = false) {
  if (commit) clearCommitTimer();
  const v = currentValue();
  emit("update:modelValue", v);
  if (commit) emit("commit", v);
  nextTick(() => rememberSelection());
}

function onInput() {
  // 输入不重渲染（保光标/IME）；只把 DOM 序列化回模板模型。
  refreshUsedTokens();
  emitValue(false);
  scheduleCommit();
}

function onBlur() {
  // 失焦立即提交（不等待防抖）；若是点设置按钮导致的失焦，按钮 patch 排在其后。
  clearCommitTimer();
  emitValue(true);
}

/** 插入模板片段（光标处；替换选区）。点击胶囊按钮时用 mousedown.prevent 保住焦点。 */
function insertText(text: string) {
  const el = editor.value;
  if (!el) return;
  el.focus();
  const range = restoreRange();
  range.deleteContents();
  // 若光标前后直接是胶囊，文本节点插在胶囊与胶囊之间可正常编辑。
  const node = document.createTextNode(text);
  range.insertNode(node);
  range.setStartAfter(node);
  range.collapse(true);
  const sel = window.getSelection();
  sel?.removeAllRanges();
  sel?.addRange(range);
  savedRange = range.cloneRange();
  refreshUsedTokens();
  emitValue(false);
  scheduleCommit();
}

function insertToken(key: string) {
  const el = editor.value;
  if (!el) return;
  // 同一模板内每个内置变量只允许出现一次：重复出现只会是同一个值再写一遍。
  if (usedKeys.value.includes(key)) return;
  el.focus();
  const range = restoreRange();
  range.deleteContents();
  const pill = makePill(key);
  range.insertNode(pill);
  // 不自动插入分隔符/空格：光标直接落在胶囊后，后续文字由用户自己输入（避免悄悄改变文件名）。
  range.setStartAfter(pill);
  range.collapse(true);
  const sel = window.getSelection();
  sel?.removeAllRanges();
  sel?.addRange(range);
  savedRange = range.cloneRange();
  refreshUsedTokens();
  // 插入胶囊后不立刻发 patch（否则异步回读可能在用户紧接着打字后把文字冲掉）；
  // 与输入一样走 500ms 防抖 / 失焦立即提交。
  emitValue(false);
  scheduleCommit();
}

/** 光标紧邻胶囊时退格/Delete 整块删除（胶囊是原子操作数）。 */
function adjacentPill(range: Range, dir: -1 | 1): HTMLElement | null {
  const c = range.startContainer;
  if (c === editor.value) {
    const kids = editor.value.childNodes;
    const idx = dir < 0 ? range.startOffset - 1 : range.startOffset;
    const sib = kids[idx];
    return sib instanceof HTMLElement && sib.classList.contains("tpl-pill") ? sib : null;
  }
  if (c.nodeType !== Node.TEXT_NODE) return null;
  const len = (c.textContent || "").length;
  if (dir < 0 && range.startOffset !== 0) return null;
  if (dir > 0 && range.startOffset !== len) return null;
  const sib = dir < 0 ? c.previousSibling : c.nextSibling;
  return sib instanceof HTMLElement && sib.classList.contains("tpl-pill") ? sib : null;
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === "Enter") {
    e.preventDefault();
    editor.value?.blur();
    return;
  }
  if ((e.key === "Backspace" || e.key === "Delete") && !e.isComposing) {
    const sel = window.getSelection();
    if (sel && sel.rangeCount && sel.isCollapsed) {
      const pill = adjacentPill(sel.getRangeAt(0), e.key === "Backspace" ? -1 : 1);
      if (pill) {
        e.preventDefault();
        const parent = pill.parentNode!;
        const at = Array.prototype.indexOf.call(parent.childNodes, pill);
        pill.remove();
        const r = document.createRange();
        r.setStart(parent, Math.min(at, parent.childNodes.length));
        r.collapse(true);
        sel.removeAllRanges();
        sel.addRange(r);
        savedRange = r.cloneRange();
        refreshUsedTokens();
        emitValue(false);
      }
    }
  }
}

function onPaste(e: ClipboardEvent) {
  e.preventDefault();
  const text = (e.clipboardData?.getData("text/plain") || "").replace(/[\r\n]+/g, " ");
  insertText(text);
}

function focusEditor() {
  editor.value?.focus();
  const sel = window.getSelection();
  if (sel && sel.rangeCount && editor.value?.contains(sel.getRangeAt(0).commonAncestorContainer)) rememberSelection();
}

let onSelectionChange: (() => void) | null = null;
onMounted(() => {
  render(props.modelValue);
  onSelectionChange = () => rememberSelection();
  document.addEventListener("selectionchange", onSelectionChange);
});
onBeforeUnmount(() => {
  clearCommitTimer();
  if (onSelectionChange) document.removeEventListener("selectionchange", onSelectionChange);
});

defineExpose({ focus: focusEditor, insertToken });
</script>

<template>
  <div class="tpl-editor-wrap">
    <div
      ref="editor"
      class="tpl-editor"
      contenteditable="true"
      role="textbox"
      aria-multiline="false"
      :aria-label="ariaLabel"
      :data-placeholder="placeholder || '例如 日期/应用名'"
      spellcheck="false"
      @input="onInput"
      @blur="onBlur"
      @keydown="onKeydown"
      @paste="onPaste"
      @mouseup="rememberSelection"
      @keyup="rememberSelection"
      @focus="rememberSelection"
    />
    <slot name="preview" />
    <div class="tpl-tagbar" role="group" aria-label="插入变量">
      <span class="tpl-add-hint">变量</span>
      <button
        v-for="t in tokens"
        :key="t.key"
        type="button"
        class="tpl-tag tpl-token-btn"
        :class="{ used: usedKeys.includes(t.key) }"
        :disabled="usedKeys.includes(t.key)"
        :title="usedKeys.includes(t.key) ? `${t.key} 已插入模板` : (t.hint ? `${t.hint} · 点击插入 ${t.key}` : `插入 ${t.key}`)"
        @mousedown.prevent="focusEditor"
        @click="insertToken(t.key)"
      >{{ t.key }}</button>
    </div>
  </div>
</template>

<style scoped>
.tpl-editor-wrap { display: flex; flex-direction: column; gap: 8px; min-width: 0; }
.tpl-editor {
  min-height: 34px;
  max-width: 100%;
  box-sizing: border-box;
  padding: 5px 9px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
  color: var(--nahida-ink);
  font: 13px Consolas, "Microsoft YaHei", monospace;
  line-height: 22px;
  white-space: pre-wrap;
  word-break: break-word;
  cursor: text;
  overflow-wrap: anywhere;
}
.tpl-editor:focus { outline: none; border-color: var(--nahida-green, #9ec07c); }
.tpl-editor:empty::before {
  content: attr(data-placeholder);
  color: var(--nahida-ink-dim, #999);
  pointer-events: none;
}
.tpl-editor :deep(.tpl-pill) {
  display: inline-block;
  margin: 0 1px;
  padding: 0 6px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: 6px;
  background: color-mix(in srgb, var(--nahida-green, #9ec07c) 12%, var(--panel-bg));
  color: var(--nahida-ink);
  font: 12px/20px Consolas, "Microsoft YaHei", monospace;
  white-space: nowrap;
  vertical-align: baseline;
  user-select: all;
  cursor: default;
}
.tpl-tagbar { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
.tpl-add-hint { font-size: 10px; color: var(--nahida-ink-dim, #999); margin-right: 2px; opacity: 0.75; }
.tpl-token-btn {
  height: 21px;
  padding: 0 6px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: 6px;
  background: transparent;
  color: var(--nahida-ink);
  font: 10.5px Consolas, "Microsoft YaHei", monospace;
  cursor: pointer;
  opacity: 0.78;
}
.tpl-token-btn:hover:not(:disabled) { background: var(--nahida-hover-green); opacity: 1; }
/* 已选（已插入）变量：沿用标记界面的选中高亮——草绿底深字，而不是变灰；
   仍保持 disabled 以阻止同一模板重复插入。 */
.tpl-token-btn.used {
  opacity: 1;
  cursor: default;
  background: var(--nahida-green);
  border-color: var(--nahida-green);
  color: var(--nahida-green-deep, #40532d);
}
</style>
