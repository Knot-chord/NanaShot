/**
 * 部分映射区域标定编排 composable（批B 归位：自 OverlayWindow.vue 旧簇整迁——
 * 2026-10-13 定稿落地计划 1.0「第5层重构·纯净归位」部分映射簇）
 *
 * 职责边界（归位地图）：状态 / 视觉 / 框选 / 历史 / 完成全簇；
 * - 区域列表 = 物理坐标（相对选区原点，与后端 crop 同空间）；op=add（映射区）
 *   / sub（挖除）；kind=rect/ellipse/poly；
 * - 选择期视觉（达芬奇聚焦压暗式）：非映射区轻度压暗聚焦 + 映射区挖洞恢复
 *   正常亮度 + 草绿虚线描边；canvas 与 AnnotateCanvas 同几何（annoPhys 物理空间），
 *   覆盖 result-wrap 之上——partialVisualEl 由父组件模板持有，本模块只拿 ref；
 * - 选择期不重渲底图（2026-10-14 用户裁定）：底图恒为切入时的 pureSdr 直通
 *   （全不映射），选择期只画轻量 canvas 遮罩（达芬奇聚焦压暗式，见
 *   renderPartialVisual）；真正映射渲染只在点「完成」时调一次
 *   region_masked_png（~200ms 异步）→ 投 <img>。放弃「每次框选即重渲底图」
 *   （16-bit 全屏 PNG ~9.5MB，无法 30fps 跟手，且违背「完成才确定」语义）；
 * - 框选：rect/ellipse 拖拽（绝对坐标包围盒，任意方向；Shift 等比按拖拽符号
 *   从 down 点扩展）/ free 拖拽绘制轨迹、松手闭合（≥3px 去重，与截图选区
 *   free-draw 同交互——不再钢笔式点击加点/双击闭合）；
 * - 已提交区域调整（与截图选区同口径）：非 free 工具下悬停命中 rect/ellipse
 *   的边/角/内部 → 光标变化 + 框线提亮；按下拖动调整大小/位置（四边四角 8
 *   方向 + 内部移动，6px 命中带、穿越翻转归一化）；add/sub **均可调整**（减去
 *   区不再只读，2026-10-14 用户裁定）；poly（任意形状）仅支持**整体移动**（不
 *   做节点变形——用户「不用支持调整图层，太重」）；命中从后往前（按添加顺序
 *   往上堆叠，后添加=上层优先）；Shift 等比锁定（onPartialShiftChange 即时重算）；
 * - 快照式撤销/重做（区域列表深拷贝；调整会话按下 begin / 松手无变化回滚）；
 * - 完成：region_masked_png 混合渲染 → 投 <img> + 切 SDR 预览（显示管线经
 *   ctx 注入；提交时刻 claimDisplayGen 认领作废在途显示源——方案 1.6）；
 *   partialFinishing 防重入（完成按钮连点）；
 * - enter/exit（onMappingChange 编排调用）：切入记录原预览源（首次）/恢复原
 *   预览源（完成后再进——所见即标定原图）；切出区域作废、恢复原预览源（经
 *   commitResult 认领新代次）；
 * - partialPrevSrc 预留旧 Blob URL：切出/完成后恢复原源（恢复即重新显示，
 *   不 revoke——否则图裂）；clearPrev 按源判定释放（已被替换才 revoke，
 *   杜绝双 revoke 与泄漏）；prevSrc 暴露给父组件 commitResult 的 revoke
 *   保护（预留源不 revoke）。
 */
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { flog } from "../../flog";
import type { ScreenOverride } from "./useStage4";

/** 部分映射区域（物理坐标，相对选区原点） */
type PartialShape = {
  op: "add" | "sub";
  kind: "rect" | "ellipse" | "poly";
  x: number;
  y: number;
  w: number;
  h: number;
  pts: { x: number; y: number }[];
};

/** 部分映射区域 → 后端参数（四舍五入物理坐标·partialShapesArg 返回型） */
export type PartialShapeArg = {
  op: "add" | "sub";
  kind: "rect" | "ellipse" | "poly";
  x: number;
  y: number;
  w: number;
  h: number;
  pts: [number, number][];
};

/** 部分映射依赖注入（父组件显示管线与选区状态） */
export interface PartialMappingCtx {
  /** 选区物理矩形（完成时后端 region_masked_png 参数） */
  selPhysRect: () => { x: number; y: number; w: number; h: number };
  /** 当前显示源（切入记录原预览源） */
  getResultSrc: () => string;
  /** 显示代次认领（提交时刻 ++displayGen 作废在途显示源——方案 1.6） */
  claimDisplayGen: () => number;
  /** 代次现值判定（落地前自检：失配即弃且不建 blob URL——9.5MB 级 16-bit
   * 预览 PNG 的泄漏防护，与 reRenderPreview 同口径） */
  isDisplayGenCurrent: (gen: number) => boolean;
  /** 显示源提交（父组件 commitResult：代次失配丢弃 + revoke 旧 Blob URL） */
  commitResult: (src: string, gen: number) => void;
  /** 保存/复制反馈（完成渲染失败提示） */
  showToast: (msg: string, severity?: "info" | "error") => void;
  /** Shift 按住状态（父组件页面直收 + 钩子链路双源；Shift 变化时 uPM 用
   * 最近指针位置即时重算 draft/调整） */
  shiftHeld: () => boolean;
  /** 逐屏映射覆盖（D6 后的唯一形态；完成/重渲时读）：HDR 屏项
   * `{mapped:true, partial:true}` 表示框选区强制走 INV 映射，SDR 屏恒 null。
   * 单屏即长度 1，不再有整帧布尔；undefined 仅决议未回的过渡空态兜底。 */
  getOverrideScreens: () => ScreenOverride[] | undefined;
  /** 显示层混合渲染注入（由父组件装配 hdr_result_partial——显示真源
   * = hdr_layer result_sdr，<img> 恒隐藏，旧 region_masked_png PNG 直投链路
   * 死路 2026-10-19；未注入 → 走原 PNG 投图链路零回归）。返回值：
   * true/false = 显示层落地/失败；**null = 不适用**（place 未激活）
   * → uPM 走原 PNG 投图链路兑底。 */
  remapPartial?: (
    shapes: PartialShapeArg[],
    overrideScreens?: ScreenOverride[]
  ) => Promise<boolean | null>;
  /** 跨屏部分映射绘制裁剪区（2026-10-25 裁定5②）：返回 HDR 屏块并集包围盒
   * （annoPhys 相对选区原点物理坐标）；null = 无需裁剪（单屏 / 两屏都 HDR）。
   * 混合 HDR+SDR 跨屏时，指针坐标 clamp 到此区 → 绘制不进入 SDR 屏（部分映射
   * 对 SDR 恒直通、无意义）。未注入 → 不裁剪（零回归）。 */
  getPartialClipRect?: () => { x: number; y: number; w: number; h: number } | null;
  /** 跨屏部分映射「完成」收口回调（2026-11-08 判据2）：点完成且区域非空时
   * 触发（选择期一并置 partial 的 HDR 屏按已提交区域实际波及收口，会话层
   * finalizePartialCoverage）。未注入 → 不收口（零回归）。 */
  onPartialCommitted?: () => void;
}

export function usePartialMapping(ctx: PartialMappingCtx) {
  // ---------- 状态 ----------
  /** 区域标定模式（子工具栏展开 + 选择期视觉） */
  const partialActive = ref(false);
  /** 标定工具：rect/ellipse 拖拽框选、free 点击加点双击闭合 */
  const partialTool = ref<"rect" | "ellipse" | "free">("rect");
  /** 标定模式：add 增加映射区 / sub 从映射区挖除 */
  const partialMode = ref<"add" | "sub">("add");
  /** 已提交区域列表 */
  const partialShapes = ref<PartialShape[]>([]);
  /** 当前框选中的形状（实时预览） */
  const partialDraft = ref<PartialShape | null>(null);
  /** 撤销/重做快照（区域列表深拷贝） */
  const partialHist = ref<PartialShape[][]>([]);
  const partialRedo = ref<PartialShape[][]>([]);
  /** free 工具轨迹点序列（拖拽绘制中积累，松手闭合成形） */
  let partialFreePts: { x: number; y: number }[] = [];
  /** 调整会话（截图选区同款边角拖动）：命中方向 / 目标形状索引 / 按下时
   * 快照 + down 点（live 增量基准；穿越翻转归一化与截图选区同口径） */
  type AdjustMode = "move" | "n" | "s" | "e" | "w" | "ne" | "nw" | "se" | "sw";
  let partialAdjust: {
    idx: number;
    mode: AdjustMode;
    base: PartialShape;
    down: { x: number; y: number };
  } | null = null;
  /** 悬停命中（光标变化 + 框线提亮）；null = 无命中 */
  let partialHover: { idx: number; mode: AdjustMode } | null = null;
  /** 点击选中的已提交区域索引（2026-11-08 用户要求：选区支持点击高亮 +
   * Delete 删除）；null = 无选中。与调整会话/框选共存：命中按下即选中，
   * 空白处单击（非新框选）取消选中；列表变更（删除/撤销重做/进出重置）
   * 一律清空防悬空索引。 */
  const partialSelected = ref<number | null>(null);
  /** 当前指针位置（**绝对坐标**，draft 包围盒 = 锚点↔当前 两端） */
  let partialDrag: { x: number; y: number } | null = null;
  /** 拖拽锚点（down 点绝对坐标：任意方向拖拽的包围盒基准——draft 以
   * 锚点↔当前两端为对角，不再锚死左上角） */
  let partialDragBase = { x: 0, y: 0 };
  /** 最近一次指针位置（Shift 状态变化即时重算基准——调整/框选会话中
   * Shift 按下/松开无 move 事件，用最后指针重算等比/自由几何） */
  let partialLastPtr = { x: 0, y: 0 };
  /** 部分映射切入前的预览源（切出/完成后恢复用） */
  let partialPrevSrc = "";
  /** 部分映射完成渲染防重入（完成按钮连点） */
  let partialFinishing = false;
  /** 标定层 canvas（父组件模板函数 ref 挂载钩子：DOM 元素生命周期由父组件
   * 持有，本模块只接收；卸载时 el 为 null → 置 undefined，视觉/框选代码以
   * falsy 判断门控） */
  const partialVisualEl = ref<HTMLCanvasElement | undefined>(undefined);
  function setPartialVisualEl(el: unknown) {
    partialVisualEl.value = el instanceof HTMLCanvasElement ? el : undefined;
  }

  // ---------- 选择期视觉（定稿 10.3） ----------
  /** 视觉重绘调度（rAF 合帧：框选高频事件不逐次直绘） */
  function schedulePartialVisual() {
    requestAnimationFrame(() => renderPartialVisual());
  }
  function partialPath(cctx: CanvasRenderingContext2D, s: PartialShape) {
    cctx.beginPath();
    if (s.kind === "rect") {
      cctx.rect(s.x, s.y, s.w, s.h);
    } else if (s.kind === "ellipse") {
      cctx.ellipse(s.x + s.w / 2, s.y + s.h / 2, Math.abs(s.w / 2), Math.abs(s.h / 2), 0, 0, Math.PI * 2);
    } else if (s.pts.length >= 3) {
      s.pts.forEach((p, i) => (i ? cctx.lineTo(p.x, p.y) : cctx.moveTo(p.x, p.y)));
      cctx.closePath();
    }
  }
  function renderPartialVisual() {
    const c = partialVisualEl.value;
    if (!c) return;
    const cctx = c.getContext("2d");
    if (!cctx) return;
    cctx.clearRect(0, 0, c.width, c.height);
    cctx.save();
    // 达芬奇聚焦压暗式（2026-10-14 用户裁定）：非映射区**轻度**压暗聚焦（0.42
    // 带极淡冷绿调中性暗，非纯黑）；映射区挖洞恢复正常亮度。压暗度集中常量。
    const DIM = "rgba(18, 22, 14, 0.42)";
    // 边框配色：add 草绿（映射区）/ sub 暖陶土红（减去区，与草绿对比一眼区分，
    // 2026-10-14 用户裁定「sub 用 contrasting 色」）；hot（悬停/调整中）各自提亮加粗。
    const ADD_EDGE = "#9ec07c";
    const ADD_EDGE_HOT = "#bfd2ac";
    const SUB_EDGE = "#cf7355";
    const SUB_EDGE_HOT = "#e2987c";
    // 1. 全图聚焦压暗（默认底 = 不映射区）
    cctx.globalCompositeOperation = "source-over";
    cctx.fillStyle = DIM;
    cctx.fillRect(0, 0, c.width, c.height);
    // 2. 按 partialShapes **顺序**单轮应用 add/sub（与后端 rasterize_mask 逐 shape
    //    覆盖语义对齐）：add = 挖洞恢复正常亮度（映射区）；sub = 把该区**砍回单层
    //    压暗基准**——先 destination-out 擦净（消除洞/历史叠加）再 source-over 填单层
    //    DIM。旧实现 sub 直接 source-over 叠 DIM：落在已压暗区变**双层更暗**、落在
    //    挖洞区是单层，一个 sub 跨两种区域时半单层半双层 → 暗度不均、边界诡异
    //    （用户「圆形减去作用区域不对」根因，2026-10-14 修复为恒单层）。
    const hole = (s: PartialShape) => {
      cctx.globalCompositeOperation = "destination-out";
      cctx.fillStyle = "#000";
      partialPath(cctx, s);
      cctx.fill();
    };
    const redim = (s: PartialShape) => {
      cctx.globalCompositeOperation = "destination-out"; // 先擦净到底图（消除双层）
      cctx.fillStyle = "#000";
      partialPath(cctx, s);
      cctx.fill();
      cctx.globalCompositeOperation = "source-over"; // 再填单层 DIM
      cctx.fillStyle = DIM;
      partialPath(cctx, s);
      cctx.fill();
    };
    for (const s of partialShapes.value) {
      if (s.op === "add") hole(s);
      else redim(s);
    }
    // 3. 当前框选 draft 实时预览（作为序列末尾，符合顺序语义）
    if (partialDraft.value) {
      if (partialMode.value === "add") hole(partialDraft.value);
      else redim(partialDraft.value);
    }
    // 4. 区域描边（add 草绿 / sub 暖红，均虚线）：所有已提交区域**始终描边**
    //    （旧实现 sub 仅 hot 时描边 → 平时看不到边界、误以为不可调整）；hot 提亮
    //    加粗；poly 也描边（支持整体移动调整）。
    cctx.globalCompositeOperation = "source-over";
    cctx.setLineDash([6, 4]);
    // hot 提亮加粗（与截图选区同视觉语言）：调整中 / **点击选中** /
    // 悬停三者任一命中均按 hot 呈现（2026-11-08 用户要求选中高亮）
    const adjIdx = partialAdjust ? partialAdjust.idx : -1;
    const hoverIdx = partialHover ? partialHover.idx : -1;
    const selIdx = partialSelected.value ?? -1;
    for (let i = 0; i < partialShapes.value.length; i++) {
      const s = partialShapes.value[i];
      const hot = i === adjIdx || i === selIdx || i === hoverIdx;
      cctx.strokeStyle =
        s.op === "sub" ? (hot ? SUB_EDGE_HOT : SUB_EDGE) : hot ? ADD_EDGE_HOT : ADD_EDGE;
      cctx.lineWidth = hot ? 3 : 2;
      partialPath(cctx, s);
      cctx.stroke();
    }
    if (partialDraft.value) {
      cctx.strokeStyle = partialMode.value === "sub" ? SUB_EDGE : ADD_EDGE;
      cctx.lineWidth = 2;
      partialPath(cctx, partialDraft.value);
      cctx.stroke();
    }
    cctx.setLineDash([]);
    cctx.restore();
  }

  // ---------- 框选 ----------
  /** 跨屏裁剪越界提示节流（2026-10-25）：拖动高频触发，2s 内只 toast 一次，
   * 避免刷屏（性能纪律 + 阅读负担控制）。 */
  let lastClampToast = 0;
  function notifySdrClamp() {
    const now = Date.now();
    if (now - lastClampToast < 2000) return;
    lastClampToast = now;
    ctx.showToast("已限制在 HDR 屏区域（SDR 内容部分映射无效）");
  }
  /** 指针 → 选区物理坐标（与 AnnotateCanvas.toPhys 同口径：视觉 rect / 物理宽）。
   * 跨屏混合 HDR+SDR 时 clamp 到 HDR 屏块（getPartialClipRect）：所有下游
   * draft/调整/free 点自动受限，绘制不进入 SDR 区（WYSIWYG）。 */
  function partialToPhys(e: PointerEvent) {
    const c = partialVisualEl.value;
    if (!c) return { x: 0, y: 0 };
    const r = c.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return { x: 0, y: 0 };
    let x = ((e.clientX - r.left) / r.width) * c.width;
    let y = ((e.clientY - r.top) / r.height) * c.height;
    const clip = ctx.getPartialClipRect?.();
    if (clip && clip.w > 0 && clip.h > 0) {
      const cx = Math.min(Math.max(x, clip.x), clip.x + clip.w);
      const cy = Math.min(Math.max(y, clip.y), clip.y + clip.h);
      if (cx !== x || cy !== y) {
        notifySdrClamp();
        x = cx;
        y = cy;
      }
    }
    return { x, y };
  }
  /** draft 形状几何（定稿 10.3 框选）：**绝对坐标包围盒**（down 锚点 ↔ 当前
   * 指针两端为对角）——任意方向拖拽均可。旧实现把偏移当绝对坐标（x/y = 相对
   * down 点偏移、且锚死 0,0），draft 与提交形状都钉在画布左上角：仅 down 在
   * 左上角时框选可见（用户反馈「只能从左上角开始」）。Shift 等比按拖拽符号
   * 从 down 点扩展；free 为点序列包围盒。 */
  function partialDraftShape(): PartialShape {
    const b = partialDragBase;
    const p = partialDrag!;
    if (partialTool.value === "free") {
      const xs = partialFreePts.map((q) => q.x);
      const ys = partialFreePts.map((q) => q.y);
      const minX = Math.min(...xs);
      const minY = Math.min(...ys);
      return {
        op: partialMode.value,
        kind: "poly",
        x: minX,
        y: minY,
        w: Math.max(...xs) - minX,
        h: Math.max(...ys) - minY,
        pts: [...partialFreePts],
      };
    }
    let dx = p.x - b.x;
    let dy = p.y - b.y;
    if (ctx.shiftHeld()) {
      // Shift 等比：边长 = 分量绝对值的较大者，方向随拖拽符号（锚定 down 点）
      const a = Math.max(Math.abs(dx), Math.abs(dy));
      dx = (dx < 0 ? -1 : 1) * a;
      dy = (dy < 0 ? -1 : 1) * a;
    }
    return {
      op: partialMode.value,
      kind: partialTool.value,
      x: Math.min(b.x, b.x + dx),
      y: Math.min(b.y, b.y + dy),
      w: Math.abs(dx),
      h: Math.abs(dy),
      pts: [],
    };
  }
  function onPartialPointerDown(e: PointerEvent) {
    const p = partialToPhys(e);
    const c = partialVisualEl.value;
    if (c) c.setPointerCapture(e.pointerId);
    if (partialTool.value === "free") {
      // 任意形状：拖拽绘制轨迹（与截图选区 free-draw 同交互——按下起笔、移动
      // 追加、松手闭合；不再钢笔式点击加点/双击闭合）。每次 down 起新轨迹。
      partialFreePts = [{ x: p.x, y: p.y }];
      partialDragBase = { x: p.x, y: p.y };
      partialDrag = { x: p.x, y: p.y };
      partialLastPtr = p;
      partialDraft.value = partialDraftShape();
      schedulePartialVisual();
      return;
    }
    // 调整优先（2026-10-13 用户反馈）：命中已提交 rect/ellipse 的边/角/内部 →
    // 调整会话（历史快照 begin）；未命中 → 空白处新框选
    const hit = partialHit(p);
    if (hit) {
      const s = partialShapes.value[hit.idx];
      partialSelected.value = hit.idx; // 命中即选中（2026-11-08 点击高亮；
      // 随后的拖动调整不改变选中，误触单击在 up 的 unchanged 路径保持选中）
      partialAdjust = {
        idx: hit.idx,
        mode: hit.mode,
        base: { ...s, pts: [...s.pts] },
        down: { x: p.x, y: p.y },
      };
      partialHist.value.push(partialShapes.value.map((q) => ({ ...q, pts: [...q.pts] })));
      partialRedo.value = [];
      updatePartialCursor();
      return;
    }
    partialDragBase = { x: p.x, y: p.y };
    partialDrag = { x: p.x, y: p.y };
    partialLastPtr = p;
    partialDraft.value = partialDraftShape();
    schedulePartialVisual();
  }
  function onPartialPointerMove(e: PointerEvent) {
    const p = partialToPhys(e);
    if (partialAdjust) {
      applyPartialAdjust(p, e.shiftKey);
      schedulePartialVisual();
      return;
    }
    if (!partialDrag) {
      // 悬停命中反馈（性能系统纪律：仅命中变化才重绘，光标变化才写 DOM）
      const hit = partialHit(p);
      const changed = hit?.idx !== partialHover?.idx || hit?.mode !== partialHover?.mode;
      partialHover = hit;
      if (changed) schedulePartialVisual();
      updatePartialCursor();
      return;
    }
    partialLastPtr = p;
    if (partialTool.value === "free") {
      // 拖拽绘制轨迹：≥3px 去重追加点（与截图选区 FREE_MIN_STEP 同口径），
      // 实时更新 draft 多边形；松手在 onPartialPointerUp 闭合提交
      const last = partialFreePts[partialFreePts.length - 1];
      if (!last || Math.hypot(p.x - last.x, p.y - last.y) >= 3) {
        partialFreePts.push({ x: p.x, y: p.y });
        partialDraft.value = partialDraftShape();
        schedulePartialVisual();
      }
      return;
    }
    partialDrag = { x: p.x, y: p.y }; // 当前绝对坐标（draft 包围盒另一端）
    partialDraft.value = partialDraftShape();
    schedulePartialVisual();
  }
  function onPartialPointerUp(e: PointerEvent) {
    // 释放 capture 前置：free 分支早退也不残留捕获（隐式释放兑底之外的显式保证）
    const c = partialVisualEl.value;
    if (c && c.hasPointerCapture(e.pointerId)) c.releasePointerCapture(e.pointerId);
    if (partialTool.value === "free") {
      // 拖拽闭合提交（与截图选区 free-draw 松手语义一致）：轨迹 ≥3 点才成形，
      // 否则视为误触清空；poly 不支持调整（与截图选区自由形状同语义）
      const s = partialFreePts.length >= 3 ? partialDraftShape() : null;
      partialDrag = null;
      partialDraft.value = null;
      partialFreePts = [];
      if (s && s.w > 0 && s.h > 0) commitPartialShape(s);
      else schedulePartialVisual();
      return;
    }
    if (partialAdjust) {
      // 调整会话收尾：无实际变化（误触单击）则回滚历史快照防污染历史栈
      const a = partialAdjust;
      partialAdjust = null;
      const s = partialShapes.value[a.idx];
      const unchanged =
        s &&
        s.x === a.base.x &&
        s.y === a.base.y &&
        s.w === a.base.w &&
        s.h === a.base.h;
      if (unchanged) {
        partialHist.value.pop();
      }
      updatePartialCursor();
      schedulePartialVisual();
      return;
    }
    if (!partialDrag) return;
    const s = partialDraft.value;
    partialDrag = null;
    partialDraft.value = null;
    if (s && s.w > 0 && s.h > 0) commitPartialShape(s);
    else partialSelected.value = null; // 空白处单击（非新框选）= 取消选中
  }
  function commitPartialShape(s: PartialShape) {
    partialHist.value.push(partialShapes.value.map((q) => ({ ...q, pts: [...q.pts] })));
    partialRedo.value = [];
    partialShapes.value.push(s);
    flog(`[stage4] 部分映射区域 ${s.op === "add" ? "增加" : "减去"} ${s.kind} (${Math.round(s.x)},${Math.round(s.y)} ${Math.round(s.w)}×${Math.round(s.h)})`);
    schedulePartialVisual();
  }
  /** 删除当前选中的已提交区域（Delete 键入口，2026-11-08 用户要求）：
   * commitPartialShape 的镜像操作——历史快照入史后 splice，可随既有
   * 撤销链恢复；删除后索引基准变化，选中一律清空。无选中/越界 no-op。 */
  function deletePartialSelected() {
    const idx = partialSelected.value;
    if (idx == null || idx >= partialShapes.value.length) return;
    partialHist.value.push(partialShapes.value.map((q) => ({ ...q, pts: [...q.pts] })));
    partialRedo.value = [];
    const [rm] = partialShapes.value.splice(idx, 1);
    partialSelected.value = null;
    flog(`[stage4] 部分映射区域删除（Delete）${rm.op === "add" ? "增加" : "减去"} ${rm.kind} (${Math.round(rm.x)},${Math.round(rm.y)} ${Math.round(rm.w)}×${Math.round(rm.h)})，剩 ${partialShapes.value.length} 个`);
    schedulePartialVisual();
  }

  // ---------- 已提交区域调整（rect/ellipse 8 方向边角拖动 + 内部移动；poly 仅整体移动；free 不检测） ----------

  /** 点在多边形内（射线法 PNPOLY）：poly 整体移动命中判定——与后端 mask_at
   * poly even-odd 同语义（无需预闭合，循环首尾自动连线）。 */
  function pointInPoly(
    p: { x: number; y: number },
    pts: { x: number; y: number }[],
  ): boolean {
    let inside = false;
    for (let i = 0, j = pts.length - 1; i < pts.length; j = i++) {
      const pi = pts[i];
      const pj = pts[j];
      if (
        pi.y > p.y !== pj.y > p.y &&
        p.x < ((pj.x - pi.x) * (p.y - pi.y)) / (pj.y - pi.y) + pi.x
      ) {
        inside = !inside;
      }
    }
    return inside;
  }
  /** 命中检测：rect/ellipse 走包围盒 band=6 物理 px 边带（角优先、内部=移动、
   * 8 方向拉伸）；poly 仅**整体移动**（内部命中=move，不做节点变形——用户裁定
   * 「不用支持调整图层，太重」）。从后往前遍历（后添加=上层优先命中，符合按
   * 添加顺序往上堆叠）。free 工具下不检测（拖拽绘制新轨迹）。add/sub 均可命中
   * 调整（用户裁定：减去区也要支持二次调整/移动）。 */
  function partialHit(p: { x: number; y: number }): { idx: number; mode: AdjustMode } | null {
    if (partialTool.value === "free") return null;
    const band = 6;
    for (let i = partialShapes.value.length - 1; i >= 0; i--) {
      const s = partialShapes.value[i];
      if (s.kind === "poly") {
        // 任意形状：仅整体移动（内部命中=move）
        if (s.pts.length >= 3 && pointInPoly(p, s.pts)) return { idx: i, mode: "move" };
        continue;
      }
      if (
        p.x < s.x - band ||
        p.x > s.x + s.w + band ||
        p.y < s.y - band ||
        p.y > s.y + s.h + band
      )
        continue;
      if (
        p.x >= s.x + band &&
        p.x <= s.x + s.w - band &&
        p.y >= s.y + band &&
        p.y <= s.y + s.h - band
      ) {
        return { idx: i, mode: "move" };
      }
      const nx = p.x < s.x + band ? 0 : p.x > s.x + s.w - band ? 2 : 1;
      const ny = p.y < s.y + band ? 0 : p.y > s.y + s.h - band ? 2 : 1;
      if (nx !== 1 && ny !== 1) {
        const m: AdjustMode[][] = [
          ["nw", "n", "ne"],
          ["w", "move", "e"],
          ["sw", "s", "se"],
        ];
        return { idx: i, mode: m[ny][nx] };
      }
      if (nx === 0) return { idx: i, mode: "w" };
      if (nx === 2) return { idx: i, mode: "e" };
      if (ny === 0) return { idx: i, mode: "n" };
      return { idx: i, mode: "s" };
    }
    return null;
  }

  /** 调整 live 应用：按下快照 + 拖拽增量（move=整体平移；其余=边/角拉伸手足，
   * 穿越翻转归一化——拖过对面边时形状翻转而非负数退化，与截图选区同口径）。
   * Shift 等比锁定（同截图选区 applyResizeMove PS 同款）：拖角=对角固定、边长
   * 取较大轴距；拖边=对边中点/矩形中心固定、边长同样取较大轴距；松 Shift 立即
   * 还原自由比例（onPartialShiftChange 用最近指针重算）。 */
  function applyPartialAdjust(p: { x: number; y: number }, shiftKey?: boolean) {
    const a = partialAdjust;
    if (!a) return;
    const s = partialShapes.value[a.idx];
    if (!s) return;
    const dx = p.x - a.down.x;
    const dy = p.y - a.down.y;
    let { x, y, w, h } = a.base;
    if (a.mode === "move") {
      x = a.base.x + dx;
      y = a.base.y + dy;
      // poly 整体移动：点列用「快照 + 总位移」重算（禁增量累加——记忆教训：
      // 派生态累加与主几何重算脱节会越拖越偏）。base.pts 为按下时快照。
      if (s.kind === "poly") {
        s.pts = a.base.pts.map((q) => ({ x: q.x + dx, y: q.y + dy }));
      }
    } else if (!shiftKey) {
      if (a.mode.includes("w")) {
        x = a.base.x + dx;
        w = a.base.w - dx;
      }
      if (a.mode.includes("e")) w = a.base.w + dx;
      if (a.mode.includes("n")) {
        y = a.base.y + dy;
        h = a.base.h - dy;
      }
      if (a.mode.includes("s")) h = a.base.h + dy;
      if (w < 0) {
        x += w;
        w = -w;
      }
      if (h < 0) {
        y += h;
        h = -h;
      }
    } else {
      // 等比锁定：锚点固定（拖角=对角；拖边=对边 + 矩形中心），边长=较大轴距
      const isCorner =
        (a.mode.includes("w") || a.mode.includes("e")) &&
        (a.mode.includes("n") || a.mode.includes("s"));
      const ax = a.mode.includes("w") ? a.base.x + a.base.w : a.mode.includes("e") ? a.base.x : a.base.x + a.base.w / 2;
      const ay = a.mode.includes("n") ? a.base.y + a.base.h : a.mode.includes("s") ? a.base.y : a.base.y + a.base.h / 2;
      const side = Math.max(Math.abs(p.x - ax), Math.abs(p.y - ay));
      let x1 = ax;
      let y1 = ay;
      let x2 = ax;
      let y2 = ay;
      if (isCorner) {
        x2 = p.x >= ax ? ax + side : ax - side;
        y2 = p.y >= ay ? ay + side : ay - side;
      } else if (a.mode.includes("n") || a.mode.includes("s")) {
        y2 = p.y >= ay ? ay + side : ay - side;
        x1 = ax - side / 2;
        x2 = ax + side / 2;
      } else {
        x2 = p.x >= ax ? ax + side : ax - side;
        y1 = ay - side / 2;
        y2 = ay + side / 2;
      }
      x = Math.min(x1, x2);
      y = Math.min(y1, y2);
      w = Math.abs(x2 - x1);
      h = Math.abs(y2 - y1);
    }
    s.x = x;
    s.y = y;
    s.w = w;
    s.h = h;
  }

  /** Shift 状态变化即时重算（与选区同口径）：Shift 按下/松开瞬间无 move 事件，
   * 用最近指针位置立即重算 draft/调整（等比锁定即时生效/还原）。无会话时
   * no-op——部分映射期选区 dragState 恒为 none，父组件选区分支不会误触。 */
  function onPartialShiftChange() {
    if (partialDrag) {
      partialDraft.value = partialDraftShape();
      schedulePartialVisual();
    }
    if (partialAdjust) {
      applyPartialAdjust(partialLastPtr, ctx.shiftHeld());
      schedulePartialVisual();
    }
  }
  /** 命中方向 → 光标（与截图选区 resize 光标同款） */
  const ADJUST_CURSORS: Record<AdjustMode, string> = {
    move: "move",
    n: "ns-resize",
    s: "ns-resize",
    e: "ew-resize",
    w: "ew-resize",
    ne: "nesw-resize",
    sw: "nesw-resize",
    nw: "nwse-resize",
    se: "nwse-resize",
  };
  function updatePartialCursor() {
    const c = partialVisualEl.value;
    if (!c) return;
    const cur = partialAdjust
      ? ADJUST_CURSORS[partialAdjust.mode]
      : partialHover
        ? ADJUST_CURSORS[partialHover.mode]
        : "crosshair";
    if (c.style.cursor !== cur) c.style.cursor = cur; // 变化才写 DOM（高频 move 零冗余）
  }

  // ---------- 历史 ----------
  function onPartialUndo() {
    const prev = partialHist.value.pop();
    if (!prev) return;
    partialRedo.value.push(partialShapes.value.map((q) => ({ ...q, pts: [...q.pts] })));
    partialShapes.value = prev;
    partialSelected.value = null; // 列表整体替换，旧索引悬空
    schedulePartialVisual();
  }
  function onPartialRedo() {
    const next = partialRedo.value.pop();
    if (!next) return;
    partialHist.value.push(partialShapes.value.map((q) => ({ ...q, pts: [...q.pts] })));
    partialShapes.value = next;
    partialSelected.value = null;
    schedulePartialVisual();
  }

  /** 部分映射区域列表 → 后端参数（四舍五入物理坐标，与保存/复制/预览同口径） */
  function partialShapesArg(): PartialShapeArg[] {
    return partialShapes.value.map((s) => ({
      op: s.op,
      kind: s.kind,
      x: Math.round(s.x),
      y: Math.round(s.y),
      w: Math.round(s.w),
      h: Math.round(s.h),
      pts: s.pts.map((p) => [Math.round(p.x), Math.round(p.y)] as [number, number]),
    }));
  }

  // ---------- 完成渲染（选择期不重渲，2026-10-14 用户裁定） ----------
  /** 混合渲染（region_masked_png）：**仅完成时调用**（onPartialFinish）——选择
   * 期不重渲底图（16-bit 全屏 PNG ~9.5MB，无法 30fps 跟手，且违背「点完成
   * 才确定映射」语义）。提交时刻认领代次（作废在途显示源，方案 1.6），落地前
   * 自检失配即弃且**不建 blob URL**（泄漏防护）。返回是否落地。 */
  async function renderComposite(): Promise<boolean> {
    // 门控开（父组件注入 remapPartial）：混合渲染走显示层命令（hdr_result_partial
    // 投 result_sdr/t3）——显示真源在后端 hdr_layer，<img> 恒隐藏，旧
    // region_masked_png PNG 直投链路死路（2026-10-19 实机「部分映射完成画面
    // 不变」根治·层级教训）。null = 门控未就绪/不适用 → 走原 PNG 投图（零回归）。
    if (ctx.remapPartial) {
      const r = await ctx.remapPartial(partialShapesArg(), ctx.getOverrideScreens());
      if (r !== null) return r;
    }
    const gen = ctx.claimDisplayGen();
    const r = ctx.selPhysRect();
    const buf = await invoke<ArrayBuffer>("region_masked_png", {
      x: r.x,
      y: r.y,
      w: r.w,
      h: r.h,
      shapes: partialShapesArg(),
      overrideScreens: ctx.getOverrideScreens(),
    });
    if (!ctx.isDisplayGenCurrent(gen)) {
      flog(`[partial] 混合图代次作废丢弃 gen=${gen}（已有更新提交）`);
      return false; // 已被更新提交者作废
    }
    if (buf instanceof ArrayBuffer && buf.byteLength > 0) {
      ctx.commitResult(URL.createObjectURL(new Blob([buf], { type: "image/png" })), gen);
      flog(`[partial] 混合图落地 gen=${gen} ${Math.round(buf.byteLength / 1024)} KB（区域 ${partialShapes.value.length} 个）`);
      return true;
    }
    // 诚实可观测（2026-10-14）：旧后端签名 Vec<u8> 被 JSON 序列化成数字数组时
    // 此处恒命中——历史上静默丢弃导致「混合图从未投上」无任何日志痕迹。
    flog(`[partial] 混合图返回形态异常丢弃：${typeof buf} ${buf instanceof ArrayBuffer ? `byteLength=${buf.byteLength}` : Array.isArray(buf) ? `array len=${(buf as unknown as number[]).length}` : ""}`.trim());
    return false;
  }
  /** 部分映射完成（定稿 10.3「完成后：清视觉 → 后端渲染 → 结果投上 → 折叠
   * 子工具栏」）：点完成 = 悬起框选确定 → 此处**首次也是唯一一次**调
   * region_masked_png 混合渲染（选择期不重渲）→ 投 <img> 并切 SDR 预览
   * （HDR 屏也切——混合结果是 SDR 域，见视图切换 10.4）；不落盘（保存链再走
   * build_gated 同掩码）。partialFinishing 防重入（完成按钮连点）；原预览源
   * 已由切入时记录（partialPrevSrc），此处不重复记录——重复记录会把混合结果
   * 自身当恢复源。 */
  async function onPartialFinish() {
    if (partialFinishing || !partialShapes.value.length) return;
    partialFinishing = true;
    try {
      let landed = false;
      try {
        landed = await renderComposite();
        // 2026-10-19 解锁：完成不再强制切 SDR 预览（预览模式与映射方式正交
        // ——用户想 HDR 预览就保持 HDR；SDR 预览随时可自行切换）
      } catch (e) {
        ctx.showToast("部分映射渲染失败，请查看日志", "error");
      }
      partialActive.value = false; // 清视觉 + 折叠子工具栏
      partialAdjust = null; // 调整/悬停会话随视觉折叠一并作废
      partialHover = null;
      // 跨屏完成收口（2026-11-08 判据2）：区域已提交，按实际波及调整逐屏
      // partial 模式（会话层编排；内部自带跨屏/非空护栏）。
      ctx.onPartialCommitted?.();
      // 诚实 flog（2026-10-14）：按实际落地与否打印——旧版无条件「投上」撒谎，
      // 掩盖了 IPC 返回形态断链的静默失败。
      flog(
        landed
          ? `[stage4] 部分映射完成：${partialShapes.value.length} 个区域 → SDR 预览投上`
          : `[stage4] 部分映射完成：${partialShapes.value.length} 个区域 → 混合图未落地（渲染失败或形态异常，见 [partial] 日志）`,
      );
    } finally {
      partialFinishing = false;
    }
  }

  // ---------- 进入/退出（onMappingChange 编排调用） ----------
  /** 切入部分映射：首次记录原预览源与视图（切出时恢复）；状态复位 +
   * 选择期视觉。定稿 10.3「部分映射 = 全不映射（默认底）+ 框选区域改走
   * 映射」——底图重渲染由外层编排 reRenderPreview("pureSdr") 统一负责
   * （完成后再进同样重渲染，不恢复旧源）。
   * preserveShapes（2026-11-08 二裁/三裁）：跨屏重进标定时由会话层按裁定传值—
   * —**保留**（true，二裁：未波及屏新加入/原本就 partial 再点）则不清共享区域，
   * 用户只在未波及屏补框；**重置**（三裁实机修正 v2 终版 2026-11-09：操作屏
   * 自己改走其他映射再改回）走 enterReplaceAreas **按操作屏边界裁剪已提交
   * 区域**（会话层算好新表：操作屏部分重置，他屏/跨屏区域的他屏部分保留），
   * 不再整表清空（本参数传 false 的单屏重进/首次进入清空重选语义不变）。 */
  function enter(preserveShapes = false) {
    if (!partialPrevSrc) partialPrevSrc = ctx.getResultSrc();
    partialActive.value = true;
    if (!preserveShapes) partialShapes.value = [];
    partialHist.value = [];
    partialRedo.value = [];
    partialDraft.value = null;
    partialFreePts = [];
    partialDrag = null;
    partialAdjust = null;
    partialHover = null;
    partialSelected.value = null;
    partialTool.value = "rect";
    partialMode.value = "add";
    schedulePartialVisual();
  }

  /** 重进标定/选择期屏改走 + 整表替换已提交区域（三裁实机修正 v2 终版
   * 2026-11-09：已提交区域按指定屏边界裁剪——该屏部分重置，其他屏部分保留
   * 不变；新表由会话层按几何算好传入（cropAreasOutMon），含专属该屏区域裁空
   * =整删）。先 enter(true) 保留进入，当前表快照入历史一次后整体替换（可撤销
   * 恢复）。 */
  function enterReplaceAreas(next: PartialShape[]) {
    enter(true);
    partialHist.value.push(partialShapes.value.map((q) => ({ ...q, pts: [...q.pts] })));
    partialRedo.value = [];
    partialShapes.value = next;
    flog(`[stage4] 区域按屏边界裁剪替换（裁后剩 ${next.length} 个）`);
    schedulePartialVisual();
  }

  /** 切出部分映射：区域作废、清视觉/折叠子工具栏，恢复原预览源与视图。
   * partialPrevSrc 恢复为当前显示源后置空（不 revoke——已换上的源继续用）。
   * 恢复经 commitResult 认领新代次（作废在途显示源，方案 1.6）。 */
  function exit() {
    partialActive.value = false;
    partialShapes.value = [];
    partialHist.value = [];
    partialRedo.value = [];
    partialDraft.value = null;
    partialFreePts = [];
    partialDrag = null;
    partialAdjust = null;
    partialHover = null;
    partialSelected.value = null;
    if (partialPrevSrc) ctx.commitResult(partialPrevSrc, ctx.claimDisplayGen());
    partialPrevSrc = ""; // 已恢复为当前显示源，不再持有（不 revoke）
    // H1：显示模式归 plan（viewIntent 由用户显式选择持有），部分映射进出不再改视图。
  }

  /** 释放部分映射预留旧源：仅当不再是当前显示源（已被替换）才 revoke——
   * 与 commitResult("") 搭配（会话重置/回编辑态），杜绝双 revoke 与泄漏。 */
  function clearPrev() {
    if (partialPrevSrc && partialPrevSrc !== ctx.getResultSrc()) URL.revokeObjectURL(partialPrevSrc);
    partialPrevSrc = "";
  }

  /** 预留旧源查询（父组件 commitResult revoke 保护：旧源若为预留源不 revoke
   * ——否则切出/完成后恢复时图裂） */
  function prevSrc(): string {
    return partialPrevSrc;
  }

  /** 状态复位（回编辑态/重确认/会话重置共用——新截图 = 重新决议，部分映射
   * 全清、预留旧源释放；不动 resultSrc——显示源由父组件 setResultSrc 管）。 */
  function reset() {
    partialActive.value = false;
    partialTool.value = "rect";
    partialMode.value = "add";
    partialShapes.value = [];
    partialDraft.value = null;
    partialHist.value = [];
    partialRedo.value = [];
    partialFreePts = [];
    partialDrag = null;
    partialAdjust = null;
    partialHover = null;
    partialSelected.value = null;
    partialFinishing = false;
    clearPrev();
  }

  return {
    // 状态
    partialActive,
    partialTool,
    partialMode,
    partialShapes,
    partialDraft,
    partialSelected,
    partialHist,
    partialRedo,
    setPartialVisualEl,
    // 视觉
    schedulePartialVisual,
    // 框选
    onPartialPointerDown,
    onPartialPointerMove,
    onPartialPointerUp,
    onPartialShiftChange,
    deletePartialSelected,
    // 历史
    onPartialUndo,
    onPartialRedo,
    // 参数
    partialShapesArg,
    // 完成
    onPartialFinish,
    // 进入/退出/复位
    enter,
    enterReplaceAreas,
    exit,
    reset,
    clearPrev,
    prevSrc,
  };
}
