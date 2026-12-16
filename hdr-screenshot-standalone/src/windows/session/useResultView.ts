// S4 拆解（god-file 拆解计划）：结果视图域——完成态成品图显示源仲裁/
// 快照直绘/PNG 预解码替换 + 放置目标位 + 缩放平移滚轮手势 + 工具栏定位。
// 自 OverlayWindow.vue #8 视图 + #11 缩放平移滚轮区块原样搬迁（纯搬移零行为
// 变化）·批B 范式：顶层解构同名 = 全部消费点/模板零改动。流程部分
// （confirmSelection/onMappingChange/reRenderPreview）按计划留 S6。S7 事件
// 注册随域迁：hdr-result-rect（后端每帧实际放置 rect → hdrDoneGeom 反算）
// 流注册迁入本域（P1：Tauri 事件 → tauri::ipc::Channel 两路合一次命令注册，
// 原顶层注册照搬——独立事件通道无顺序敏感）。
import { computed, onMounted, ref } from "vue";
import type { Ref } from "vue";
import { Channel, invoke } from "@tauri-apps/api/core";
import { flog } from "../../flog";
import type { ScreenUi } from "../env/screenUi";
import {
  ERASER_WHEEL_STEP_UNITS,
  eraserWheelSteps,
  type EraserWheelAccum,
} from "../annotate/eraserWheel";
import { zoomEffectiveDelta } from "./zoomWheel";
import {
  clampPanAt,
  panByDelta,
  zoomViewAt,
  type PanBounds,
} from "./resultViewMath";

export interface UseResultViewCtx {
  /** env 域（useViewportGeom）：css↔物理换算与窗口几何 */
  scaleX: Ref<number>;
  scaleY: Ref<number>;
  winOrigin: { x: number; y: number };
  snapOrigin: { vx: number; vy: number };
  viewport: { w: number; h: number };
  phys: { w: number; h: number };
  /** 落点屏 UI 帧（D39/D40 逐屏管理唯一来源）：工具栏/子栏/样式面板/提示层同源。 */
  screenUi: () => ScreenUi | null;
  /** env 域（useHdrProbe）：HDR 放置态与 done 态移动几何 */
  hdrPlaceActive: Ref<boolean>;
  hdrDoneGeom: Ref<{
    left: number;
    top: number;
    width: number;
    height: number;
  } | null>;
  /** 会话域（S6 拆）：确认/完成态标志 */
  confirmed: Ref<boolean>;
  phase: Ref<"edit" | "placing" | "done">;
  /** 选区域（useSelection 产物）：目标位/起点几何 + HDR 移动同步 */
  sel: { x: number; y: number; w: number; h: number };
  scheduleHdrMove: () => void;
  flushHdrMove: () => void;
  altActive: () => boolean;
  /** 标注域（useAnnoCore 产物）：Alt+滚轮图层循环/橡皮擦半径 */
  annoEls: Ref<{ id: number }[]>;
  selectedId: Ref<number | null>;
  annoTool: Ref<string>;
  stepEraserSize: (delta: number) => void;
  /** 部分映射域（usePartialMapping 产物）：子工具栏上移让位判定 */
  partialActive: Ref<boolean>;
  /** 显示源仲裁令牌 */
  displayGenBox: { value: number };
  claimDisplayGen: () => number;
  /** 标注域基准（装配层状态·reactive 引用单一真源）：PNG 精修写入 */
  annoPhys: { w: number; h: number };
  /** 部分映射域：显示源 revoke 保护（commitResult 消费） */
  partialPrevSrc: () => string;
}

/** 标注工具栏视觉常量（D2 定位）：32 按钮 + 6×2 padding + 2 边框 */
const ANNO_TOOLBAR_H = 48;
const ANNO_TOOLBAR_HALF_W = 280; // ~560 宽（8 工具 + 4 操作）的半宽，留缓冲

export function useResultView(ctx: UseResultViewCtx) {
  const {
    scaleX,
    scaleY,
    winOrigin,
    viewport,
    screenUi,
    hdrPlaceActive,
    hdrDoneGeom,
    confirmed,
    phase,
    sel,
    scheduleHdrMove,
    flushHdrMove,
    altActive,
    annoEls,
    selectedId,
    annoTool,
    stepEraserSize,
    partialActive,
    displayGenBox,
    claimDisplayGen,
    annoPhys,
    partialPrevSrc,
  } = ctx;

  /** 完成态滚轮缩放（用户需求：确定后滚轮任意位置放大缩小，时刻清晰）：
   * 成品图 = 原始帧无损 PNG，100% 时 1:1 像素级清晰；缩放走 CSS transform
   * （transform-origin 0 0 + translate(pan) scale(zoom)）——纯合成器属性，
   * 无布局/重绘开销，滚轮连续触发不掉帧（用户要求：注意性能）。
   * 光标锚定：缩放前后光标下的内容点保持不动（看图工具标准手感）。
   * 双击复位 100% + 平移归零。 */
  const resultZoom = ref(1);
  const resultPan = ref({ x: 0, y: 0 });

  /** 最近一次 tp-pan 流消息到达时刻（触控板双指手势活动窗，wheel 平移去重用）：
   * 后端（trackpad.rs）双指滑动期每 16ms 聚合推一次（P1 起经 ipc::Channel
   * 推送，非 Tauri 事件），此处无条件刷新——进入完成态瞬间双指已在动也能
   * 即刻去重。 */
  let tpPanLastMs = 0;
  /** 首个 tp-pan 流消息打点标志（连接实证，只一次；与后端 [tpx] 首次推送
   * 打点对照，一轮测试即可判定 IPC 链路通断）。 */
  let tpPanLogged = false;
  /** 触控板双指平移增益：设备逻辑坐标 → css 像素换算系数（初值按触控板
   * 全宽 ≈ 屏宽估计，实机微调跟手度）。 */
  const TP_PAN_GAIN = 0.5;
  /** D55：橡皮擦滚轮调大小的累计状态（根层兜底分支：画布外/空白区/工具栏外）。 */
  const eraserWheelAccum: EraserWheelAccum = { acc: 0 };
  /** 去重窗宽（ms）：≥ 后端 16ms 聚合 ×2 + 系统 wheel 合成残余；双指抬起后
   * 窗内残余合成 wheel 仍忽略，窗外恢复（鼠标滚轮无触点活动恒不被忽略）。 */
  const TP_DEDUP_MS = 150;

  // 绘制期 tp-pan 抑制已下沉后端物理门控（trackpad.rs 以左键实时状态在
  // emit 源头斩断），前端不再跟踪指针标志——消费端门控受 target/时序/
  // pointerup 抖动影响会残留轻微移动，物理门控是唯一可靠口径（2026-10-27）。

  /** 成品图源（选区裁剪的 PNG data URL：区域/全屏=原始帧无损裁剪，窗口=后端重抓） */
  const resultSrc = ref("");

  /** 唯一显示写口（方案 1.6）：gen = 提交时代次，落地前自检失配即丢弃
   * （已有更新的提交者）。revoke 保护与 partial.prevSrc 对齐不变。 */
  function commitResult(src: string, gen: number) {
    if (gen !== displayGenBox.value) {
      flog(`[display] 代次失配丢弃 gen=${gen} 当前=${displayGenBox.value}`);
      return;
    }
    const prev = resultSrc.value;
    if (prev && prev.startsWith("blob:") && prev !== partialPrevSrc()) URL.revokeObjectURL(prev);
    resultSrc.value = src;
  }


  function preloadAndSetResultSrc(url: string): Promise<boolean> {
    const gen = claimDisplayGen(); // 提交时刻：异步 decode 落地前自检（方案 1.6）
    return new Promise((resolve) => {
      const img = new Image();
      img.onload = () => {
        commitResult(url, gen);
        // 以实际位图尺寸精修标注坐标空间（窗口重抓 PNG 与选区矩形亚像素差异，
        // 导出合成必须与预览同空间——D4 对齐保证）
        annoPhys.w = img.naturalWidth;
        annoPhys.h = img.naturalHeight;
            resolve(true);
      };
      img.onerror = () => {
        flog(`[overlay] 成品图解码失败，保持快照直绘: ${String(url.slice(0, 64))}`, "warn");
        resolve(false);
      };
      img.src = url;
    });
  }

  // ---------- 完成态几何：焦点屏中心等比缩放（大选区缩至 ≤60% 焦点屏，小选区保持原大） ----------
  /** 完成态中心（overlay 窗口 css 坐标）：**唤起时焦点屏中心**（2026-09-02 动画
   * 落点统一 focusMon——用户裁定：动画过渡统一移动到唤起时聚焦的屏，与虚化
   * 配合，不要截取哪个屏就留在哪个屏；此前选区屏优先（shrinkMon）导致焦点屏
   * ≠ 选区屏时成品图与虚化不同屏、落点错乱）。锚定屏走 resolveAnchorMon（问题⑦：
   * focusMon/cursorMon 均无效时兜底真实屏而非视口中心，防成品图跨两屏分裂）。
   * 2026-10-12 布局裁定后：完成态放置不再居中（带区三态规则），本函数退役。 */

  function resultTarget() {
    // 普通图放置（2026-10-12 用户裁定 + 业界调研：Win11 编辑器 contain fit 全图
    // 可见留边 / Snipaste 1:1 优先 / 超高图宽度适应裁切，三类归一）：
    // 带区 = 顶部功能条底（44×缩放+24 空隙）与底部标注工具栏顶（48×缩放+16
    // 边距+24 空隙）之间，横向焦点屏居中、左右各 32 边距（2026-10-12 实机裁定：
    // 图与上下工具栏间隙太小，顶部/底部空隙均加到 24，工具栏底边距加到 16）。
    // ① 宽度超出可用宽（区域太大，如整屏截图）→ contain 等比缩放（只缩不放，
    //    无像素感）居中于带区，上下留视觉协调空隙；
    // ② 宽度合适（1:1 不缩放）但高度超带区（如竖长窗口）→ 滚动截屏同款逻辑：
    //    1:1 顶部对齐带区 + 超出部分滚轮翻阅（clampResultPan 让位工具栏）；
    // ③ 宽高都合适 → 1:1 居中（上下留空隙，视觉协调）。
    const ui = screenUi();
    let bandTop: number;
    let bandBottom: number;
    let centerX: number;
    let availW: number;
    if (ui) {
      // 逐屏帧：工作区 css 与呈现系数都来自落点屏帧；**24/32 内容留白保持原样**
      // （D34 呈现几何不动，仅把旧的 uiScaleAt 点查换成同源帧输出）。
      const fm3 = ui.cssWork;
      const k = ui.cssScale.x;
      bandTop = Math.max(0, fm3.y) + 44 * k + 24;
      // 带区底 = 工作区底 − 工具栏视觉高（48k·混合 DPI 与 annoToolbarPos 同源）
      // − 16 边距 − 24 空隙（穿透带根治：图底不再藏进任务栏带/工具栏后）
      bandBottom = Math.max(0, fm3.y) + fm3.h - ANNO_TOOLBAR_H * k - 16 - 24;
      centerX = fm3.x + fm3.w / 2;
      availW = fm3.w - 2 * 32;
    } else {
      bandTop = 44 + 24;
      bandBottom = viewport.h - ANNO_TOOLBAR_H - 16 - 24;
      centerX = viewport.w / 2;
      availW = viewport.w - 2 * 32;
    }
    const bandH = Math.max(1, bandBottom - bandTop);
    // 带区 = 顶栏底到工具栏顶（已含 24 呼吸间距），**不再二次压缩**：
    // 之前多乘 0.6 等于把工具栏让位算了两遍，成品图明显偏小（用户反馈）。
    const nw = sel.w;
    const nh = sel.h;
    if (nw > availW || nh > bandH) {
      // ① 超宽或超高：contain 等比缩到「可用宽 × 带区高」，居中留空隙
      const kk = Math.min(availW / Math.max(1, nw), bandH / Math.max(1, nh));
      const w = nw * kk;
      const h = nh * kk;
      return { x: centerX - w / 2, y: bandTop + (bandH - h) / 2, w, h };
    }
    // ② 宽高都合适：1:1 居中（上下留空隙，视觉协调）
    return { x: centerX - nw / 2, y: bandTop + (bandH - nh) / 2, w: nw, h: nh };
  }

  /** 完成态滚轮手势矩阵（2026-10-06 终裁，从功能需求清晰区分·全局一致）：
   * - 纯滚轮/两指滑 = 恒平移（超高图上下翻阅；deltaX 横向；无溢出时贴边钳制自然
   *   停住，旧「无溢出=缩放」分支已废——触控板滑动与捻合冲突，用户裁定：
   *   大小只由捻合控制，滑动只调位置）；
   * - Shift+滚轮 = 换轴平移（浏览器惯例：纵向增量转横向）；
   * - Ctrl+滚轮/捻合 = 光标锚定缩放（大小控制唯一手势入口，动态灵敏度）；
   * - Alt+滚轮 = 标注层循环选择（全局元素队列，任意位置一致——画布/空白/
   *   工具栏）；橡皮擦工具激活时 = 半径调节；
   * - 空白区拖拽 = 平移（见 onPointerDown）；双击 = 复位。
   * 取代 09-18/09-17/09-03 三代旧裁。Alt 层循环从 AnnotateCanvas 上移根层的根因：
   * 旧实现仅画布内生效，空白区 Alt+滚轮退化成平移（用户报「切换选中图层手势冲突」）。
   * 指数步进（动态灵敏度）：每 100px deltaY 倍率 ×stepBase，stepBase 随图像体量
   * （物理长边/视口长边）对数自适应 ∈[1.1, ~1.27]，范围 0.1~4；锚定推导：内容点
   * (cursor - pos - pan)/zoom 缩放前后不动 → pan' = cursor - pos - (cursor - pos - pan) × (z1/z0)。
   * 纯合成器属性更新（transform），连续滚轮不掉帧（用户要求：注意性能）。 */
  /** [wheel-diag] 平移诊断节流状态（2026-10-09 单轴/卡顿归因，复测后按数据收窄） */
  let wheelDiagLast = 0;
  let wheelDiagLastTs = 0;
  function onWheel(e: WheelEvent) {
    // Alt 判定兑底（触控板手势）：e.altKey 丢修饰键时用页面直收状态 + 后端
    // 全局态（osAltDown）+ 宽限窗口。

    if (!confirmed.value || phase.value !== "done") return;
    e.preventDefault();
    // D55：橡皮擦工具激活时纯滚轮 = 调大小（画布上由 AnnotateCanvas 消费并
    // stopPropagation；此处兜底画布外/空白区），不再走平移；Shift 仍换轴平移、
    // Ctrl 仍锚定缩放、Alt 仍 Alt 语义。
    const eraserPlainWheel =
      annoTool.value === "eraser" && !e.ctrlKey && !e.shiftKey && !(e.altKey || altActive());
    // 触控板双指手势期去重（2026-10-20 路线X）：双指滑动期间平移由 tp-pan
    // 流（原始触点两轴 delta，经 ipc::Channel 推送）驱动，此期间忽略 DOM wheel
    // 合成平移防双计；Ctrl 缩放（捻合）/ Alt 图层循环不受影响（仍走 wheel 语义）。
    // 鼠标滚轮无触点活动 → tp-pan 流静默 → 本门恒不触发（鼠标路径零改动）。
    if (
      !e.ctrlKey &&
      !(e.altKey || altActive()) &&
      !eraserPlainWheel &&
      performance.now() - tpPanLastMs < TP_DEDUP_MS
    ) {
      return;
    }
    if (e.altKey || altActive()) {
      // Alt+滚轮 = 标注工具语义（全局一致）：橡皮擦工具 → 半径调节（画布上的
      // Alt+滚轮已由 AnnotateCanvas 消费并即时重绘指示圈，此分支兜底空白区/
      // 工具栏）；其他工具 → 全局图层循环选择（2026-09-03 用户终裁「直接靠
      // 滚轮选择」，元素列表全量参与不依赖悬停命中，修改/移动元素后仍在队列；
      // 从当前选中开始循环，选中 UI 同步移动——canvas watch selectedId 自动重绘）。
      if (annoTool.value === "eraser") {
        const steps = eraserWheelSteps(e, eraserWheelAccum);
        if (steps !== 0) stepEraserSize(steps * ERASER_WHEEL_STEP_UNITS);
      } else {
        const els = annoEls.value;
        if (els.length > 0) {
          let idx = els.findIndex((el) => el.id === selectedId.value);
          if (idx < 0) idx = els.length - 1; // 无选中：从最顶层开始
          idx = (idx + (e.deltaY < 0 ? -1 : 1) + els.length) % els.length;
          selectedId.value = els[idx].id;
        }
      }
      return;
    }
    if (e.ctrlKey) {
      // 捏合/Ctrl+滚轮 = 光标锚定缩放（大小控制的唯一手势入口）。
      // 动态灵敏度（2026-09-18 用户裁定「按图片大小/长度动态适配」）：步进倍率随图像
      // 体量（物理长边 / 视口长边，≥1）对数自适应——大图体量大、需 traverse
      // 的缩放跨度大 → 单步大（更少手势到位，根治旧固定 1.1 对大图「灵敏度偏低」）；
      // 小图体量≤视口 → 回落基准 1.1（精细不误触）。指数封顶 2.5（≈×1.27/100px）防暴冲。
      const physW = sel.w;
      const physH = sel.h;
      const bulk = Math.max(physW, physH) / Math.max(1, Math.max(viewport.w, viewport.h));
      const stepBase = Math.pow(1.1, 1 + Math.min(1.5, 0.5 * Math.log2(Math.max(1, bulk))));
      // D56②：归一增量（行/页模式按像素换算；触控板捏合小增量放大，鼠标滚轮
      // 像素模式 ≥阈值不放大 → 鼠标手感保持；见 zoomWheel.ts 注释）。
      const effDelta = zoomEffectiveDelta(e.deltaY, e.deltaMode);
      zoomAt(
        e.clientX,
        e.clientY,
        Math.min(4, Math.max(0.1, resultZoom.value * Math.pow(stepBase, -effDelta / 100)))
      );
      return;
    }
    if (annoTool.value === "eraser" && !e.shiftKey) {
      // D55：橡皮擦纯滚轮 = 调大小（画布外/空白区兜底；与画布内同规则/同累计）。
      const steps = eraserWheelSteps(e, eraserWheelAccum);
      if (steps !== 0) stepEraserSize(steps * ERASER_WHEEL_STEP_UNITS);
      return;
    }
    // 左键按住不平移（2026-10-27，与 trackpad.rs 左键物理门控同口径·DOM 兜底）：
    // 触控板「一指按住(左键down) + 一指滑动绘制」时系统可能同时合成
    // WM_MOUSEWHEEL；此时 tp-pan 流已被后端左键门控斩断，若此处不拦，平移会借
    // wheel 接力残留（实测「仍有轻微移动」的另一路径）。绘制必然左键按住 → 不平移。
    if (e.buttons & 1) return;
    // 普通滚轮/两指滑 = 恒平移（无溢出时贴边钳制自然停住，不再缩放——手势冲突根治）
    // D57：与中键/空白拖拽同一条增量写口 panBy（钳制用当前 zoom；结果唯一写 resultPan）。
    const dy = e.deltaMode === 1 ? e.deltaY * 16 : e.deltaY;
    const dx = e.deltaMode === 1 ? e.deltaX * 16 : e.deltaX;
    const moveX = e.shiftKey ? -dy : -dx; // Shift 换轴（浏览器惯例）
    const moveY = e.shiftKey ? -dx : -dy;
    const req = {
      x: resultPan.value.x + moveX,
      y: resultPan.value.y + moveY,
    };
    panBy(moveX, moveY);
    // [wheel-diag] 平移诊断（2026-10-09 用户反馈单轴/卡顿，节流 ~400ms）：原始
    // delta、事件间隔、钳制前后 pan——判定单轴感来源（系统层 delta 单轴 vs 钳制
    // 锁轴）与事件流连续性（卡顿）。复测后按数据收窄或移除。
    const wdNow = performance.now();
    if (wdNow - wheelDiagLast > 400) {
      wheelDiagLast = wdNow;
      const iv = wheelDiagLastTs ? (wdNow - wheelDiagLastTs).toFixed(1) : "-";
      wheelDiagLastTs = wdNow;
      flog(
        `[wheel-diag] dx=${dx} dy=${dy} mode=${e.deltaMode} shift=${e.shiftKey} iv=${iv}ms ` +
          `z=${resultZoom.value.toFixed(2)} req=(${req.x.toFixed(0)},${req.y.toFixed(0)}) ` +
          `pan=(${resultPan.value.x.toFixed(0)},${resultPan.value.y.toFixed(0)})`
      );
    }
  }

  /** 工具条滚轮（2026-10-06 手势矩阵）：Alt+滚轮放行冒泡根层（全局图层循环
   * 处处一致，工具条上也能切层）；其余滚轮在工具条上消费（防完成态误平移/
   * 缩放成品图，取代旧 @wheel.stop 无条件阻泡）。 */
  function onToolbarWheel(e: WheelEvent) {
    if (!(e.altKey || altActive())) e.stopPropagation();
  }

  /** 光标锚定缩放：光标下内容点缩放前后不动（看图工具标准手感），pan 钳制
   * 防图像被推出屏幕。 */
  function zoomAt(cx: number, cy: number, z1: number) {
    const t = resultTarget();
    const z0 = resultZoom.value;
    if (z1 === z0) return;
    // D57：pan 必须用**新 zoom z1** 钳制（旧实现先按旧 zoom 钳制再改 zoom →
    // 越界 pan 被写进状态，下一次平移/缩放才被钳回 → 跳位）。纯函数与单测同源。
    const next = zoomViewAt(resultPan.value, z0, z1, cx, cy, t, panBounds());
    resultZoom.value = next.zoom;
    resultPan.value = next.pan;
    scheduleHdrMove();
  }

  /** 平移钳制（2026-09-18 用户终裁：上下界随截图渲染长度**动态变化**，「滑动多
   * 了容易找不着」不可接受；2026-10-09 双向贴边修正）：每轴范围 = 近边贴屏近边
   * （lo = 近边 - 目标位）到远边贴屏远边（hi = 远边 - 目标位 - z×尺寸），再与 0
   * 取并——pan=0 恒合法（初始态/双击复位零跳变）。旧单向区间 [min(0,end),
   * max(0,end)] 把初始位 0 放在区间端点：未溢出轴（end>0）只能往远边挪，
   * 往近边被钳回 0（实锤：区域截图「只能移右/下，左/上卡住」）；补近边后
   * 未溢出轴成 [lo, hi]（lo<0<hi）四向可挪，且图像任意边缘仍不越焦点屏
   * （近边贴屏近边即停、远边贴屏远边即停，原「图不挪出屏」语义保留）。
   * 溢出轴 lo<hi<0 区间 = [hi, 0] 与旧口径一致（零回归）。 */
  /** 钳制边界（css）：锚定屏工作区 + 顶/底工具栏让位（与 resultTarget 同源）。
   *  D57：抽为独立取值函数，平移/缩放/滚轮全部用同一份边界。 */
  function panBounds(): PanBounds {
    // 钳制边界 = 锚定屏工作区（anchorWorkCss），上下统一让位功能条/工具栏
    // （与 resultTarget bandTop/bandBottom 同源，所有截图方式一致）。
    // 超高图自然正确：t0.y = bandTop → lo=0 → 上界=0（不能向下移
    // 超过初始位置），下界=hi（允许滚到图像底部贴工具栏顶）。
    const ui = screenUi();
    const fm = ui ? ui.cssWork : null;
    const nearX = fm ? fm.x : 0;
    const farX = fm ? fm.x + fm.w : viewport.w;
    const k = ui ? ui.cssScale.x : 1;
    // 上界让位：功能条（44k + 24 间隙）——图像上边不能移入功能条区域
    const nearY = (fm ? fm.y : 0) + 44 * k + 24;
    // 下界让位：工具栏（48k + 16 边距 + 24 间隙）——图像下边不能移入工具栏区域
    const farY = (fm ? fm.y + fm.h : viewport.h) - (ANNO_TOOLBAR_H * k + 16 + 24);
    return { nearX, farX, nearY, farY };
  }

  /** 用当前 zoom 钳制平移（对外保留的旧入口口径不变；D57 起内部统一走纯函数）。 */
  function clampResultPan(p: { x: number; y: number }, z: number = resultZoom.value) {
    return clampPanAt(p, resultTarget(), z, panBounds());
  }

  /** D57：平移**唯一写口**（增量口径）。中键拖拽 / 左键空白拖拽 / 滚轮平移 /
   *  触控板双指平移全部经此：以当前 resultPan 为基准叠加屏幕位移，用当前 zoom
   *  钳制后写回，再经 latest-wins 单飞 sink 下发 hdr_result_move。
   *  这样并发 wheel/zoom 的 pan 变更不会被拖拽的旧起点覆盖，越界回拖也无死区跳回。 */
  function panBy(dx: number, dy: number) {
    resultPan.value = panByDelta(
      resultPan.value,
      dx,
      dy,
      resultTarget(),
      resultZoom.value,
      panBounds()
    );
    scheduleHdrMove();
    return resultPan.value;
  }

  /** 完成态双击复位：缩放回 100% + 平移归零（对齐看图工具双击 1:1） */
  function onResultDblClick() {
    if (!confirmed.value) return;
    resultZoom.value = 1;
    resultPan.value = { x: 0, y: 0 };
    flushHdrMove(); // HDR 路径：放置 rect 复位立即送 hdr_layer（阶段 2）
  }

  /** 成品图位置 = **单一几何来源：完成态放置位（resultTarget）**。
   *
   * D10（R3-B4）动画归后端：旧的 placing 分支（把 `<img>` 拉伸到选区
   * `sel.w/sel.h`，与完成态后端几何不同源 → 任意宽高比下动画期间被拉伸、
   * WebView 合成还易漂）已删除。现在：
   *   · 过渡动画期间的姿态（平移 + 等比缩放）由 hdr_layer 的 DComp 动画对象驱动，
   *     WebView 只发指令、不参与几何；
   *   · 本 DOM 容器只承载**指针捕获/标注层**，确认后即为完成态几何（编辑态不挂载，
   *     v-if="confirmed"）；动画期无需逐拍跟随（绿框由 hdr_layer 同帧描边）。
   * 完成态滚轮缩放：transform 叠加 translate(pan) scale(zoom)（原点 0 0）——纯
   * 合成器属性，不触发布局/重绘；left/top/width/height 恒为 target 位不动。 */
  const resultStyle = computed(() => {
    const t = resultTarget();
    let z = resultZoom.value;
    let p = resultPan.value;
    // HDR 路径 done 态移动视图（2026-10-06 延时根治）：几何来自后端每帧渲染后
    // 推送的实际放置 rect 反算（hdr-result-rect 流 → hdrDoneGeom）——绿框/标注与
    // 图片预览同帧绝对同步；SDR <img> 路径与绿框同 DOM 天然同步，仍走即时
    // transform。null=尚未移动过（基准位与后端终位一致）。
    // D15：placing 同样跟随——后端 Composite 载体动画逐拍写 result.rect 并 emit，
    // DOM 若停在目标位，free 的 DOM 绿框会消失整个动画期（且与图片错位）。
    if (
      (phase.value === "done" || phase.value === "placing") &&
      hdrPlaceActive.value &&
      hdrDoneGeom.value
    ) {
      z = hdrDoneGeom.value.width / Math.max(1, t.w);
      p = { x: hdrDoneGeom.value.left - t.x, y: hdrDoneGeom.value.top - t.y };
    }
    return {
      left: `${t.x}px`,
      top: `${t.y}px`,
      width: `${t.w}px`,
      height: `${t.h}px`,
      transform: `translate(${p.x}px, ${p.y}px) scale(${z})`,
      transformOrigin: "0 0",
    };
  });

  /** D2 标注工具栏定位（2026-10-12 布局裁定）：**屏幕底部居中、下对齐**——钉
   * 锚定屏**工作区**底边（-48 高 -16 边距，2026-10-12 实机裁定上移：底边距 8
   * 太靠下不协调）横向居中，不再跟随成品图（旧「图下方居中/翻位/钉屏底」
   * 三段式退役）。**钳制基准 = 锚定屏工作区（anchorWorkCss）而非并集视口**
   * （2026-09-18 根治多屏工具栏消失，保留同源约束）：并集底常落在焦点屏之外
   * 的死区（如焦点屏 1800 高、并集 2160 高，钉并集底 = 焦点屏下方无屏区 →
   * 工具栏隐形）。统一坐标框后钳制与放置同源，工具栏恒落焦点屏内。焦点屏
   * 无效回退视口（不崩）。
   * 2026-10-19 穿透带根治（「点完成闪退」）：锚工作区底而非全屏底——全屏底 −
   * 工作区底 = 任务栏穿透带（点击穿透到任务栏 → blur → dismiss 会话消失），
   * 旧全屏底定位让 PartialBar 底部 32px 落在带内，点「完成」即中招；锚工作区
   * 恒与穿透带零重叠（任务栏不在底部时工作区 = 全屏，零变化）。 */
  /** 标注工具栏落点（样式与亮度采样共用——两处定位逻辑单一来源） */
  function annoToolbarPos(): {
    left: number;
    top: number;
    centerX: number;
    k: number;
    frame: ScreenUi | null;
    /** 工具栏锚点在落点屏逻辑坐标中的位置（Notice/RegionBar 等锚它） */
    logical: { left: number; top: number; center: number } | null;
  } {
    // 逐屏帧：锚点/钳制全部在落点屏自己的逻辑坐标里算（逻辑 px = 物理/S.scale），
    // 再由帧 place 到 CSS；留白 16 也是逻辑 px（TV 上自动减半为 8 CSS）。
    const ui = screenUi();
    if (!ui) {
      // 屏数据未就绪的兜底（不硬乘系数）：视口底居中、k=1。
      const left = viewport.w / 2;
      const top = Math.max(16, viewport.h - ANNO_TOOLBAR_H - 16);
      return { left, top, centerX: left, k: 1, frame: null, logical: null };
    }
    const lw = ui.logicalWork;
    const topL = Math.max(lw.y + 16, lw.y + lw.h - ANNO_TOOLBAR_H - 16);
    const centerL = lw.x + lw.w / 2;
    const halfW = Math.min(ANNO_TOOLBAR_HALF_W, lw.w / 2);
    const leftL = Math.min(Math.max(centerL, lw.x + halfW), lw.x + lw.w - halfW);
    const css = ui.place({ x: leftL, y: topL, w: 0, h: 0 });
    return {
      left: css.x,
      top: css.y,
      centerX: css.x,
      k: ui.cssScale.x,
      frame: ui,
      logical: { left: leftL, top: topL, center: centerL },
    };
  }
  const annoToolbarStyle = computed(() => {
    const { left, top, k, frame } = annoToolbarPos();
    // 部分映射激活：主工具栏上移让位（子栏高 44 + 8 间隙，逻辑 px 经帧换算）
    const lift = frame ? frame.size(44 + 8).h : 44 * k + 8;
    const t = partialActive.value ? top - lift : top;
    return {
      left: `${left}px`,
      top: `${t}px`,
      transform: `translateX(-50%) scale(${k})`,
      transformOrigin: "top center",
    };
  });
  /** 部分映射子工具栏定位：主工具栏原位（锚定屏工作区底居中；子栏高 44，
   * 主工具栏高 48——top 对齐差 4px 使子栏底 = 工作区底 - 16，与主工具栏
   * 原位同源；工作区底锚定 = 穿透带根治，见 annoToolbarPos） */
  const partialBarStyle = computed(() => {
    const { left, top, k, frame } = annoToolbarPos();
    // 子栏高 44 与主栏高 48 的差 4 为逻辑 px（主屏 4px，TV 2 CSS）
    const offset = frame ? frame.size(ANNO_TOOLBAR_H - 44).h : ANNO_TOOLBAR_H - 44;
    return {
      left: `${left}px`,
      top: `${top + offset}px`,
      transform: `translateX(-50%) scale(${k})`,
      transformOrigin: "top center",
    };
  });

  // S7 事件注册随域迁（原顶层 onMounted 监听照搬，P1 改为 ipc::Channel）：
  // 后端每帧渲染后推送实际放置 rect（hdr_layer.rs 渲染循环·8ms 节流）、触控板
  // 双指 delta（trackpad.rs·16ms 聚合）。2026-10-06 延伸：done 态移动视图（拖拽
  // 平移/滚轮缩放/双击复位）同样由此流驱动（hdrDoneGeom）——标注捕获层与后端
  // 纹理同帧同步，根治「标记界面移动延时」（用户反馈）。2.5：入场动画期不再逐
  // 拍跟随 DOM——绿框已由 hdr_layer PS 描边与纹理同帧承载（BORDER 门控退役恒
  // 开）·动画期无标注交互。Channel 随 webview 销毁失效，无需 unlisten。
  onMounted(async () => {
    // 成品图实际放置 rect（屏幕物理坐标，[x, y, w, h]）→ css 几何反算
    const rect = new Channel<{ x: number; y: number; w: number; h: number }>();
    rect.onmessage = (payload) => {
      if (!hdrPlaceActive.value) return;
      // D15：入场动画期也跟随（Composite 载体逐拍 emit 实际 result.rect）——
      // free 的 DOM 绿框必须随图片同帧移动，否则动画期绿框消失/错位。
      if (phase.value !== "done" && phase.value !== "placing") return;
      const { x, y, w, h } = payload;
      // done 态移动视图：反算 css 几何驱动 resultStyle done 分支
      hdrDoneGeom.value = {
        left: (x - winOrigin.x) / scaleX.value,
        top: (y - winOrigin.y) / scaleY.value,
        width: w / scaleX.value,
        height: h / scaleY.value,
      };
    };
    // 触控板双指两轴自由平移（2026-10-20 路线X）：后端双指中心 delta 16ms
    // 聚合推送；完成态两轴平移（含斜向自由——原始触点无轴锁定概念），与
    // wheel 平移同路径（钳制 + HDR 放置同步）。活动窗刷新无条件（见 tpPanLastMs）。
    const pan = new Channel<{ dx: number; dy: number }>();
    pan.onmessage = (payload) => {
      tpPanLastMs = performance.now();
      if (!tpPanLogged) {
        tpPanLogged = true;
        flog(`[tp-pan] 首个事件到达（连接实证）dx=${payload.dx} dy=${payload.dy}`);
      }
      if (!confirmed.value || phase.value !== "done") return;
      // D55：橡皮擦工具下双指滑动/滚轮语义 = 调大小（DOM wheel 由画布/根层
      // 归一后步进），不再同时平移成品图（避免「一边调大小一边动图」冲突）。
      if (annoTool.value === "eraser") return;
      const { dx, dy } = payload;
      // D57：触控板双指平移与滚轮/拖拽共用同一增量写口（当前 zoom 钳制 + 单飞下发）。
      panBy(dx * TP_PAN_GAIN, dy * TP_PAN_GAIN);
    };
    // 绘制期 tp-pan 抑制已下沉后端物理门控（见 trackpad.rs），前端不再跟踪指针。
    try {
      await invoke("overlay_register_streams", { pan, rect });
    } catch (err) {
      // 注册失败 = 两路后→前流不通（成品图不跟手/触控板平移失效），必须可见
      flog(`[ipc] overlay_register_streams 注册失败（tp-pan/hdr-result-rect 流不可用）: ${String(err)}`, "error");
    }
  });

  return {
    resultSrc,
    resultZoom,
    resultPan,
    commitResult,
    preloadAndSetResultSrc,
    resultTarget,
    resultStyle,
    onWheel,
    onToolbarWheel,
    zoomAt,
    panBy,
    clampResultPan,
    onResultDblClick,
    annoToolbarPos,
    annoToolbarStyle,
    partialBarStyle,
  };
}
