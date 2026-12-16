// S2 拆解（god-file 拆解计划）：选区与指针交互域——选区状态/命中/拖拽
// 状态机/free 多边形/窗口 hover 探测 + hdr_layer 几何联动（内部组合
// useHdrGeomSync·同域内依赖朝下）。自 OverlayWindow.vue #5+#6 区块原样
// 搬迁（纯搬移零行为变化）·批B 范式：装配层顶层解构同名 = 全部消费点/
// 模板零改动。跨域消费经 ctx 接收（Ref 引用/函数引用·单一真源不复制）；
// 事件注册留顶层 onMounted（S7 收拢时按原顺序随域迁——注册顺序 = 事件优先级勿动）。
import { computed, onMounted, onUnmounted, reactive, ref, watch } from "vue";
import type { Ref } from "vue";
import { flog } from "../../flog";
import { invoke } from "@tauri-apps/api/core";
import { useHdrGeomSync } from "./useHdrGeomSync";
import { subscribeWindowEvent } from "../env/windowEvents";
import { nextStage, stageLabel } from "../session/sessionMachine";
import type { SessionStage } from "../session/sessionMachine";

/** 形状：rect=矩形 / ellipse=圆形（椭圆）/ free=任意形状（手绘闭合轨迹） */
export type SelShape = "rect" | "ellipse" | "free";
type CaptureModeKind = "region" | "window" | "fullscreen";

export interface UseSelectionCtx {
  /** env 域：css↔物理换算与窗口视口 */
  scaleX: Ref<number>;
  scaleY: Ref<number>;
  winOrigin: { x: number; y: number };
  viewport: { w: number; h: number };
  /** 装配层状态：捕获模式（无自然域主·留顶层） */
  captureMode: Ref<CaptureModeKind>;
  /** 会话域（S6 拆）：确认/完成态标志 */
  confirmed: Ref<boolean>;
  phase: Ref<"edit" | "placing" | "done">;
  /** 会话域函数（function 声明提升·装配期引用安全）：确认只有**一个入口**
   * （会话层 confirmSelection 内部完成"点击瞬间重抓 + 完成链"，见 useSessionFlow） */
  confirmSelection: (
    shape?: "rect" | "ellipse" | "free" | "window" | "fullscreen"
  ) => Promise<void>;
  /** 会话阶段（状态表真源，晚绑定箭头）：模式/形状切换按表决策，不各自拼条件 */
  stageNow: () => SessionStage;
  /** 会话域函数晚绑定（S7：mode/shape 事件随域迁引入——顶层箭头包装，
   * 首次求值在事件回调·装配完成后） */
  resetToEdit: (shape?: SelShape) => Promise<void>;
  enterFullscreenAuto: () => Promise<void>;
  /** 结果视图域（S4 拆）：完成态平移/缩放（晚绑定：useResultView 装配在
   * useSelection 之后——顶层以 computed get/set 双向转发传入，类型保持 Ref
   * 可写：完成态拖拽平移写 resultPan.value；resultTarget/panBy 为
   * 函数箭头包装，首次求值在事件回调·装配完成后） */
  resultPan: Ref<{ x: number; y: number }>;
  resultZoom: Ref<number>;
  resultTarget: () => { x: number; y: number; w: number; h: number };
  /** D57：平移唯一写口（增量口径，内部按当前 zoom 钳制 + 下发 HDR 放置）。
   *  拖拽手势只喂屏幕位移增量，不再自己写 resultPan/钳制（单一状态源）。 */
  panBy: (dx: number, dy: number) => void;
  /** env 域（useHdrProbe）：HDR 命令链门控（转发给 useHdrGeomSync） */
  hdrLayerReady: Ref<boolean>;
  hdrPlaceActive: Ref<boolean>;
  hdrDoneGeom: Ref<{
    left: number;
    top: number;
    width: number;
    height: number;
  } | null>;
}

export function useSelection(ctx: UseSelectionCtx) {
  const {
    scaleX,
    scaleY,
    winOrigin,
    viewport,
    captureMode,
    confirmed,
    phase,
    confirmSelection,
    stageNow,
    resetToEdit,
    enterFullscreenAuto,
    resultPan,
    resultZoom,
    resultTarget,
    panBy,
    hdrLayerReady,
    hdrPlaceActive,
    hdrDoneGeom,
  } = ctx;

  // ---------- 选区状态（css 像素；x 恒为左上角，w/h 恒为正） ----------
  /** 形状：rect=矩形 / ellipse=圆形（椭圆）/ free=任意形状（手绘闭合轨迹）。
   * 矩形/圆形共用外接矩形统一交互（整边/整角拖动）；**任意形状是绘制型**：
   * 点序列驱动（freePts），外接矩形同步为边界盒（尺寸标签/工具条定位/上报
   * 复用），内部拖动=整体平移，不做点编辑（对齐 Win11 自由形式：绘制即完成）。
   * 形状只在顶部功能条下拉选取（用户裁定：形状在唤起后、框选前想好，不放
   * 框选后的工具条上），经后端广播同步到本窗口（applyShape）。 */
  const sel = reactive({
    x: 0,
    y: 0,
    w: 0,
    h: 0,
    active: false,
    shape: "rect" as SelShape,
    /** 任意形状点序列（css 视口坐标，绘制中实时追加；闭合自动首尾连线） */
    freePts: [] as { x: number; y: number }[],
  });
  type Side = "n" | "s" | "e" | "w" | "nw" | "ne" | "sw" | "se" | "inside";
  type DragState = "none" | "draw" | "free-draw" | "move" | Side;
  const dragState = ref<DragState>("none");
  /** D18/D19：命中唯一来源 = 后端 `core::edge_hint` 的 zone（经 `selection-zone`
   * 事件下发；载荷只有 u8 枚举，不含几何/bbox；仅 zone 变化才发，0=无命中/清除）。
   * 前端不再按外接框复算命中——椭圆边曾被误判为"框内=移动"。 */
  const hintZone = ref(0);
  /** 自由形（不参与 S3 命中带）本地点内命中：仍用于内部整体平移与悬停提示。 */
  const freeHoverSide = ref<Side | null>(null);
  /** zone 枚举 → 交互侧（拖拽模式与 CSS cursor 共用；与后端 CursorKind 一一对应）。
   * 1/2=左右边，3/4=上下边，5..8=四角，9=内部→inside（移动），0/10=无/框外→null。 */
  function zoneToSide(zone: number): Side | null {
    switch (zone) {
      case 1:
        return "w";
      case 2:
        return "e";
      case 3:
        return "n";
      case 4:
        return "s";
      case 5:
        return "nw";
      case 6:
        return "ne";
      case 7:
        return "sw";
      case 8:
        return "se";
      case 9:
        return "inside";
      default:
        return null;
    }
  }
  /** D19：矩形/椭圆的悬停命中侧由后端 zone 唯一派生（事件驱动，指针移动不重算）；
   * 自由形不参与 S3，沿用本地点内判定。 */
  const hoverSide = computed<Side | null>(() => {
    if (!sel.active) return null;
    if (sel.shape === "free") return freeHoverSide.value;
    return zoneToSide(hintZone.value);
  });
  let dragOrigin = { px: 0, py: 0, x: 0, y: 0, w: 0, h: 0 };
  /** 整体平移起点快照（任意形状）：点序列按「快照 + 总位移」重算而非累加增量——
   * 曾对 freePts 累加增量而 sel 每次基于按下原点重算，两者脱节导致拖动中
   * 轨迹越拖越偏、甚至飞出视口（用户反馈：一动就飞到屏幕外） */
  let dragFreePts: { x: number; y: number }[] = [];

  /** 误点保护备份（框外按下瞬间）：单击（<20px 误触）清空选择后恢复——任意
   * 形状绘制型语义下误点会把已画轨迹连工具条一起弄没（用户反馈：点击模糊
   * 区域工具栏消失）。选中区内按下（move）不备份。 */
  let misclickBackup: {
    freePts: { x: number; y: number }[];
    x: number;
    y: number;
    w: number;
    h: number;
  } | null = null;

  const physW = computed(() => Math.round(sel.w * scaleX.value));
  const physH = computed(() => Math.round(sel.h * scaleY.value));

  /** 选区换算为并集坐标系物理矩形（确认上报用，§B4 跨屏正确）。
   * css→物理必须补加窗口原点 winOrigin（唤起时=并集左上，副屏在左时坐标为负）——
   * 漏加则上报坐标整体偏移，选区中心偏出虚拟桌面 → 后端 monitor_from_point
   * 判定失败（用户反馈：⚠ 选区屏判定失败有概率发生，取决于框选位置）。 */
  function selPhysRect() {
    return {
      x: Math.round(winOrigin.x + sel.x * scaleX.value),
      y: Math.round(winOrigin.y + sel.y * scaleY.value),
      w: Math.max(1, Math.round(sel.w * scaleX.value)),
      h: Math.max(1, Math.round(sel.h * scaleY.value)),
    };
  }

  // ---------- free 轨迹几何（物理化 + 细分折线 + 平滑 path 控制点） ----------
  /** 多边形简化（2026-10-05 k5 与后端 snapshot.rs simplify_polygon 同算法同参）：
   * 迭代环形三元组近共线剔除（中间点到两端点连线距离 < eps px，含首尾跨越两组），
   * 迭代至稳定。输入/输出均为物理像素坐标、eps 物理 px——与后端
   * simplify_polygon(&raw_pts, 0.75) 逐点同源，使绿框曲线与裁剪细分折线共用
   * 同一批简化控制点（根治「非封闭自动补全/不规则封闭口」绿框与成品图错位）。 */
  function simplifyPolygonJS(pts: [number, number][], eps: number): [number, number][] {
    const n = pts.length;
    if (n < 3) return pts.slice() as [number, number][];
    const kept = new Array<boolean>(n).fill(true);
    for (;;) {
      const order: number[] = [];
      for (let i = 0; i < n; i++) if (kept[i]) order.push(i);
      if (order.length <= 2) break;
      let changed = false;
      for (let w = 0; w + 2 < order.length; w++) {
        const i = order[w];
        const j = order[w + 1];
        const k = order[w + 2];
        const [x1, y1] = pts[i];
        const [x2, y2] = pts[j];
        const [x3, y3] = pts[k];
        const cross = (x2 - x1) * (y3 - y2) - (y2 - y1) * (x3 - x2);
        const len = Math.hypot(x3 - x1, y3 - y1);
        if (Math.abs(cross) <= eps * Math.max(len, 1e-9)) {
          kept[j] = false;
          changed = true;
        }
      }
      const last = order.length - 1;
      const wrap: [number, number, number][] = [
        [order[last - 1], order[last], order[0]],
        [order[last], order[0], order[1]],
      ];
      for (const [i, j, k] of wrap) {
        const [x1, y1] = pts[i];
        const [x2, y2] = pts[j];
        const [x3, y3] = pts[k];
        const cross = (x2 - x1) * (y3 - y2) - (y2 - y1) * (x3 - x2);
        const len = Math.hypot(x3 - x1, y3 - y1);
        if (Math.abs(cross) <= eps * Math.max(len, 1e-9)) {
          kept[j] = false;
          changed = true;
        }
      }
      if (!changed) break;
    }
    const out: [number, number][] = [];
    for (let i = 0; i < n; i++) if (kept[i]) out.push(pts[i]);
    return out;
  }

  /** free 轨迹物理化 + simplify(0.75) 缓存（2026-10-05 k5）：绿框（computeFreePath）
   * 与亮区（tessellateFreePhys）共用同一批简化控制点——与后端裁剪同源的前提。
   * memo：绘制追加（ref 不变 len 变）/整体平移（ref 变）都触发重算，纯位移
   * 平移下 simplify 结果平移不变（共线性判断只用差向量），memo 命中跳过。 */
  let freeSimpCache: { ref: unknown; len: number; out: [number, number][] } | null = null;
  function freeSimpPhys(): [number, number][] {
    const pts = sel.freePts;
    const c = freeSimpCache;
    if (c && c.ref === pts && c.len === pts.length) return c.out;
    const phys = pts.map(
      (p) =>
        [
          winOrigin.x + p.x * scaleX.value,
          winOrigin.y + p.y * scaleY.value,
        ] as [number, number]
    );
    // D20 防御：连续重复点（0 长度边）会让样条出现退化段（c1/c2 各自外伸 →
    // 小环）；在控制点入口统一剔除，显示/保存/绿框共用同一批。
    const clean: [number, number][] = [];
    for (const p of phys) {
      const q = clean[clean.length - 1];
      if (!q || Math.hypot(p[0] - q[0], p[1] - q[1]) > 1e-6) clean.push(p);
    }
    const out = simplifyPolygonJS(clean, 0.75);
    freeSimpCache = { ref: pts, len: pts.length, out };
    return out;
  }

  /** 闭环控制点（D20）：E2E/恢复/历史数据可能在末点自带重复起点（或规范化前
   * 未经 simplify 的路径）；闭环样条把它当零长度段 → 起点小环。这里统一去尾。
   * 显示（tessellateFreePhys）、保存（freeCropPolyline）、绿框共用本函数。 */
  function freeClosedControls(): [number, number][] {
    const p = freeSimpPhys();
    if (p.length > 2) {
      const f = p[0];
      const l = p[p.length - 1];
      if (Math.hypot(l[0] - f[0], l[1] - f[1]) <= 1.0) return p.slice(0, -1);
    }
    return p;
  }

  const POLY_MAX = 512; // 与后端 hdr_layer.rs POLY_MAX 一致（点纹理宽上限）

  /** D20：free 样条单段的 Bezier 控制点（显示/保存/绿框共用同一公式）。
   * Catmull-Rom 的切线取自跨点向量 (p2-p0)/(p3-p1)，在**不等距/拐角**处会越出
   * 局部包络——闭合段两端正是跨形状的两个远角时，长边中段会外鼓成尖刺/越界。
   * 把两个句柄钳到 p0..p3 的包围盒内：Bezier 曲线恒在控制点凸包内 → 不越出该盒，
   * 闭合点不再拐出图形。有机小角度曲线句柄本就在盒内，观感不变。 */
  function freeSegment(
    P: [number, number][],
    closed: boolean,
    i: number
  ): { p1: [number, number]; p2: [number, number]; c1: [number, number]; c2: [number, number] } {
    const n = P.length;
    const p0 = P[closed ? (i - 1 + n) % n : Math.max(0, i - 1)];
    const p1 = P[i];
    const p2 = P[closed ? (i + 1) % n : i + 1];
    const p3 = P[closed ? (i + 2) % n : Math.min(n - 1, i + 2)];
    const minX = Math.min(p0[0], p1[0], p2[0], p3[0]);
    const maxX = Math.max(p0[0], p1[0], p2[0], p3[0]);
    const minY = Math.min(p0[1], p1[1], p2[1], p3[1]);
    const maxY = Math.max(p0[1], p1[1], p2[1], p3[1]);
    const cl = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), hi);
    const c1: [number, number] = [
      cl(p1[0] + (p2[0] - p0[0]) / 6, minX, maxX),
      cl(p1[1] + (p2[1] - p0[1]) / 6, minY, maxY),
    ];
    const c2: [number, number] = [
      cl(p2[0] - (p3[0] - p1[0]) / 6, minX, maxX),
      cl(p2[1] - (p3[1] - p1[1]) / 6, minY, maxY),
    ];
    return { p1, p2, c1, c2 };
  }

  /** free 采样（D20 合一）：**显示（tessellateFreePhys）与保存（freeCropPolyline）
   * 共用同一函数/同一控制点/同一采样数**，不再两套点列（旧：显示自适应 K、保存
   * 固定 8 点/段且各自抽稀）→ 显示遮罩与保存遮罩必然一致。控制点过密
   * （segs>POLY_MAX）先等间隔抽稀；K=clamp(floor(POLY_MAX/segs),1,8) 保证 ≤POLY_MAX。
   * 闭环循环索引、开环补终点（后端 even-odd 自动首尾相连）。 */
  function freeSampledPoints(closed: boolean): [number, number][] {
    if (sel.freePts.length < 3) return [];
    let P = closed ? freeClosedControls() : freeSimpPhys();
    if (P.length < 3) return [];
    if (P.length > POLY_MAX) {
      const stride = P.length / POLY_MAX;
      const Q: [number, number][] = [];
      for (let k = 0; k < POLY_MAX; k++) {
        Q.push(P[Math.min(P.length - 1, Math.round(k * stride))]);
      }
      P = Q;
    }
    const m = P.length;
    const segs = closed ? m : m - 1;
    const K = Math.max(1, Math.min(8, Math.floor(POLY_MAX / Math.max(1, segs))));
    const out: [number, number][] = [];
    for (let i = 0; i < segs; i++) {
      const { p1, p2, c1, c2 } = freeSegment(P, closed, i);
      for (let k = 0; k < K; k++) {
        const t = k / K;
        const mt = 1 - t;
        const a = mt * mt * mt;
        const b = 3 * mt * mt * t;
        const c = 3 * mt * t * t;
        const d = t * t * t;
        out.push([
          Math.round(a * p1[0] + b * c1[0] + c * c2[0] + d * p2[0]),
          Math.round(a * p1[1] + b * c1[1] + c * c2[1] + d * p2[1]),
        ]);
      }
    }
    if (!closed) {
      // 开环补终点（闭环 even-odd 自动首尾相连）；与采样点同口径取整
      out.push([Math.round(P[m - 1][0]), Math.round(P[m - 1][1])]);
    }
    if (out.length > POLY_MAX) out.length = POLY_MAX;
    return out;
  }

  /** 显示/亮区（后端 hole 点列）：与保存同源（freeSampledPoints）。 */
  function tessellateFreePhys(): [number, number][] {
    return freeSampledPoints(freeClosed.value);
  }

  /** 裁剪/保存点列（crop_region_png / hdr_result_place）：与显示**同一折线/同一
  * 取整**（freeSampledPoints）→ 后端零几何算法只做 scanline 填充，两套遮罩必然一致。 */
  function freeCropPolyline(): [number, number][] {
    return freeSampledPoints(true);
  }

  /** 点在多边形内判定（射线法）：任意形状选区命中用——内部=移动，外部=重画。
   * 无需预闭合（循环首尾自动连线）。 */
  function pointInPoly(pt: { x: number; y: number }, poly: { x: number; y: number }[]) {
    let inside = false;
    for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
      const xi = poly[i].x;
      const yi = poly[i].y;
      const xj = poly[j].x;
      const yj = poly[j].y;
      if (yi > pt.y !== yj > pt.y && pt.x < ((xj - xi) * (pt.y - yi)) / (yj - yi) + xi) {
        inside = !inside;
      }
    }
    return inside;
  }

  /** 命中判定（null=重画）。矩形/椭圆：**唯一来源 = 后端 edge_hint zone**（不再
   * 按外接框复算；D18 椭圆边=移动即由旧外接框命中造成）。任意形状：内部=整体平移，
   * 外部=重画（无边框拖拽——自由轨迹不可二次调整，对齐 Win11 自由形式语义）。 */
  function hitSel(px: number, py: number): Side | null {
    if (!sel.active) return null;
    if (sel.shape === "free") {
      return pointInPoly({ x: px, y: py }, sel.freePts) ? "inside" : null;
    }
    return zoneToSide(hintZone.value);
  }

  const CURSORS: Record<Side, string> = {
    nw: "nwse-resize",
    se: "nwse-resize",
    ne: "nesw-resize",
    sw: "nesw-resize",
    n: "ns-resize",
    s: "ns-resize",
    e: "ew-resize",
    w: "ew-resize",
    inside: "move",
  };

  /** 响应提示：光标随命中部位变化；拖拽中保持拖拽部位光标 */
  const rootCursor = computed(() => {
    if (phase.value === "done") return "default";
    // 窗口模式：十字准星提示「点击捕获窗口」
    if (captureMode.value === "window" && !confirmed.value) return "crosshair";
    const d = dragState.value;
    if (d === "none") {
      return hoverSide.value ? CURSORS[hoverSide.value] : "crosshair";
    }
    if (d === "draw" || d === "free-draw") return "crosshair";
    if (d === "move") return "move";
    return CURSORS[d];
  });

  // ---------- 指针交互 ----------
  /** 自由形状点序列追加：与上一点距离 ≥3px 才采样（防爆点；轨迹仍平滑） */
  const FREE_MIN_STEP = 3;
  /** 轨迹点上限（防极端巨量点拖垮渲染/JSON 序列化；形状仍精细，后端 simplify 再降） */
  const FREE_MAX_POINTS = 20000;
  /** 任意形状轨迹是否已闭合（拖拽松开后置 true）：闭合后框线用闭环 Catmull-Rom
   * 平滑曲线渲染（首尾无缝，闭合自然——用户反馈：结环的时候不连贯） */
  const freeClosed = ref(false);

  /** 最近一次指针位置（css）：Shift 键状态变化时（无指针事件伴随）作重算基准 */
  const lastPtr = { x: 0, y: 0 };
  /** 当前 Shift 按住状态（页面 keydown/keyup 直收，2026-08-31 去钩子化：
   * overlay 为可激活窗口持有键盘焦点，后端钩子广播链路退役）；
   * ref：标注层（AnnotateCanvas）也需要——画笔直线/等比/45° 吸附 */
  const shiftHeld = ref(false);
  /** 当前 Alt 按住状态（页面 keydown/keyup 直收，2026-10-09 触控板手势兑底）：
   * 触控板双指滑按 Alt 时 WebView2 合成滚轮事件丢修饰键（e.altKey=false 但
   * keydown 已到达页面、rawkb 无物理 Alt 按下记录）→ 以页面直收状态兑底。
   * altUpAt = 最近一次 Alt 松开时刻：松开后 800ms 惯性滚动宽限窗口内仍判按住
   * （手势尾部事件常落在 keyup 之后，不宽限会间歇性失效）。 */
  const altHeld = ref(false);
  let altUpAt = -1e9;
  /** 后端全局 Alt 按下态（os_alt_down 轮询，2026-10-09 冲突根治第二层）：页面
   * keydown 依赖 overlay 焦点——Alt 被系统吞（菜单激活）/WebView2 未转发 keydown
   * 时页面直收不可靠（用户实机：按住 Alt 双指滑仍间歇性退化为平移）；后端 Raw
   * Input 直投跟踪 + GetAsyncKeyState 实时查询，全局可靠无状态。40ms 轮询（invoke
   * IPC 微秒级；overlay 隐藏时 WebView2 节流计时器，成本可忽略）。 */
  let osAltDown = false;
  let osAltTimer: number | undefined;
  function startOsAltPoll() {
    if (osAltTimer !== undefined) return;
    osAltTimer = window.setInterval(() => {
      void invoke<boolean>("os_alt_down")
        .then((v) => {
          osAltDown = v;
        })
        .catch(() => {});
    }, 40);
  }
  function stopOsAltPoll() {
    if (osAltTimer !== undefined) {
      window.clearInterval(osAltTimer);
      osAltTimer = undefined;
    }
    osAltDown = false;
  }
  /** Alt 按住判定（兑底口径）：事件修饰位 || 页面直收按住态 || 后端全局态 ||
   * 松开后宽限窗口 */
  function altActive(): boolean {
    return altHeld.value || osAltDown || performance.now() - altUpAt < 800;
  }
  /** Alt 键状态页面直收（顶层 onKeydown/onKeyup 调用）：keydown 到达即置按住态
   * （onWheel 用它兑底 WebView2 丢修饰键的合成滚轮事件）；松开后保留 800ms
   * 宽限窗口（惯性滚动尾部事件仍判按住），见 altActive。 */
  function onKeyAltChange(down: boolean) {
    altHeld.value = down;
    if (!down) altUpAt = performance.now();
  }

  /** D57：完成态平移手势状态（唯一所有权）：只记录指针身份/按键掩码/上一次指针
   *  位置/捕获元素；**不记起点 pan、不累加总位移**（平移状态唯一来源 = useResultView
   *  的 resultPan，手势每次只喂增量给 panBy——并发 wheel/zoom 不会被旧起点覆盖，
   *  越界回拖也没有 overshoot 死区）。 */
  let panDrag: {
    pointerId: number;
    lastX: number;
    lastY: number;
    mask: number;
    captureEl: Element | null;
  } | null = null;

  /** D57：开始一次平移手势（唯一入口）。已有平移手势（含多指针/重复 down）时
   *  不抢占起点（避免一轮拖拽中途把基准重置/被另一指针接管）。 */
  function beginPan(e: PointerEvent, mask: number): void {
    if (panDrag) return;
    const el = (e.currentTarget as Element | null) ?? null;
    panDrag = {
      pointerId: e.pointerId,
      lastX: e.clientX,
      lastY: e.clientY,
      mask,
      captureEl: el,
    };
    try {
      el?.setPointerCapture?.(e.pointerId);
    } catch {
      // 捕获失败不致命：后续 pointermove 的 buttons 校验仍会兜底结束手势
    }
  }

  /** D57：结束平移手势（唯一收尾口径）：只清手势态并尽力释放捕获，不碰平移结果
   *  （结果已由 panBy 增量写入）。非本手势指针（笔/触控/其它键）不得调用。 */
  function endPan(): void {
    if (!panDrag) return;
    const g = panDrag;
    panDrag = null;
    try {
      g.captureEl?.releasePointerCapture?.(g.pointerId);
    } catch {
      // 捕获可能已被浏览器隐式释放（pointerup/cancel）→ 忽略
    }
  }

  /** 窗口失焦：中键可能在窗口外抬起而漏掉 pointerup → 立即结束平移手势，
   *  防止捕获丢失后残留手势继续拖或下一轮起点错。 */
  function onWindowBlurForPan(): void {
    endPan();
  }

  /** D56①：中键拖拽平移——落在 UI 上时不接管（工具栏/顶栏/样式面板/菜单/提示条/
   * 公共 .nahida-surface 浮层/取色层/文字弹层/尺标/按钮输入等）。背景空白/成品图
   * （含标注捕获层）允许中键平移。 */
  const MIDDLE_PAN_BLOCK_SELECTOR = [
    "button",
    "input",
    "textarea",
    "select",
    "a",
    "[role='button']",
    "[role='menu']",
    "[role='menuitem']",
    ".bar",
    ".menu",
    ".dd-menu",
    ".anno-toolbar",
    ".partial-toolbar",
    ".style-panel",
    ".sel-toolbar",
    ".notice-host",
    ".nahida-surface",
    ".anno-pick-layer",
    ".anno-pick-preview",
    ".anno-text-pop",
    ".inv-panel",
    ".zoom-label",
    ".size-label",
  ].join(", ");

  /** 窗口模式的「按下点」（等待抬起判定为点击；null = 无待判点击）。
   *  窗口模式只有**点一下**才算截这个窗口：按住拖 = 用户想框选/挪动，
   *  绝不能被当成点击（用户裁定）。 */
  let winClickAt: { x: number; y: number } | null = null;
  /** 点击判定的位移容差（css px）：手抖/触控板微动仍算点击 */
  const CLICK_SLOP = 4;

  async function onPointerDown(e: PointerEvent) {
    // D56①：中键按住拖动 = 预览平移（与左键标注/工具交互互斥；UI 上不接管）。
    // preventDefault 阻止浏览器中键默认行为（自动滚动/粘贴等）；不改缩放/平移边界。
    if (e.button === 1) {
      if (!(confirmed.value && phase.value === "done")) return;
      const t = e.target instanceof Element ? e.target : null;
      if (t?.closest(MIDDLE_PAN_BLOCK_SELECTOR)) return;
      e.preventDefault();
      beginPan(e, 4);
      return;
    }
    if (e.button !== 0) return;
    // UI 浮层（顶栏/标注工具栏/子工具条/样式面板/提示条/按钮输入）上的按下 = UI 意图，
    // 不是"点屏幕"：不得触发窗口确认/全屏截取/框选起点；完成态更不得把 pointer 捕获到
    // 根节点，否则 pointerup 落到 root、按钮 click 永远不触发（保存/复制失效的根因）。
    // 复用中键平移的同一组 UI 选择器，覆盖所有 .nahida-surface 浮层及其按钮。
    const tgt = e.target instanceof Element ? e.target : null;
    if (tgt?.closest(MIDDLE_PAN_BLOCK_SELECTOR)) return;
    if (confirmed.value) {
      // 完成态空白区拖拽 = 平移视图（2026-09-17：超高图高度裁切必须可导航；图上
      // 拖拽 = 标注绘制/移动，互斥由 target 判定——result-wrap 内含成品图与
      // 标注画布）；✕ 返回唤醒层重选，退出会话走 Esc / 右键。
      if (phase.value === "done" && !(e.target as HTMLElement).closest(".result-wrap")) {
        e.preventDefault();
        beginPan(e, 1);
      }
      return;
    }
    // 三条**显式**分支（不再"窗口特判 + 其余皆区域"）：模式决定按下语义。
    // ① 窗口模式：按下只记账，抬起且未移动才算点击（拖拽不得被当成点击）
    if (captureMode.value === "window") {
      winClickAt = { x: e.clientX, y: e.clientY };
      return;
    }
    // ② 全屏模式：唤醒态单击 = 再截一次当前工具栏所在屏（该模式无选区可拖）
    if (captureMode.value === "fullscreen") {
      flog("[overlay] 全屏模式：单击 → 自动截取工具栏所在屏");
      void enterFullscreenAuto();
      return;
    }
    // ③ 区域模式：拖拽框选（唯一的选区绘制入口）
    const px = e.clientX;
    const py = e.clientY;
    dragOrigin = { px, py, x: sel.x, y: sel.y, w: sel.w, h: sel.h };
    const side = hitSel(px, py);
    // 误点保护：框外按下（重画类）备份当前选择——误触清空后恢复（见 onPointerUp），
    // 防「点一下模糊区域已画选区就没了、工具栏跟着消失」（用户反馈）
    misclickBackup =
      side === null && sel.active
        ? {
            freePts: sel.freePts.map((p) => ({ x: p.x, y: p.y })),
            x: sel.x,
            y: sel.y,
            w: sel.w,
            h: sel.h,
          }
        : null;
    if (side === "inside") {
      dragState.value = "move";
      // 任意形状整体平移起点：按下瞬间的点序列快照（重算基准，见 dragFreePts 注释）
      dragFreePts = sel.freePts.map((p) => ({ x: p.x, y: p.y }));
    } else if (side) {
      dragState.value = side;
    } else if (sel.shape === "free") {
      // 任意形状：框外按下 = 开始新轨迹（绘制型，无二次调整）
      dragState.value = "free-draw";
      freeClosed.value = false; // 新轨迹：开环渲染（松开后才闭环）
      sel.freePts = [{ x: px, y: py }];
      resetFreeBounds();
      extendFreeBounds(px, py);
      freePathBuf.value = ""; // 单点无 path；后续 push 由 scheduleFreePath 接管
      sel.x = px;
      sel.y = py;
      sel.w = 0;
      sel.h = 0;
      sel.active = true;
    } else {
      dragState.value = "draw";
      sel.x = px;
      sel.y = py;
      sel.w = 0;
      sel.h = 0;
      sel.active = true;
      // 手势自驱（P3）：rect/ellipse 拖拽只发一次起点，之后由后端每帧自读光标
      // 算洞渲染——读光标与画洞在同一帧成立，消除"绿框跟手、亮区不跟"的相位差。
      // free 不走本机制（点列不是光标差分的简单函数）。
      beginHoleGesture(px, py, sel.shape === "ellipse" ? 1 : 0);
    }
    (e.currentTarget as Element | null)?.setPointerCapture?.(e.pointerId);
  }

  function clampView(v: number, max: number) {
    return Math.max(0, Math.min(max, v));
  }

  /** 自由形状边界缓存（增量维护）：free-draw push 是高速热路径（滑动可达数百
   * 次/秒），每次 push 全量遍历 O(n) 会让绘制成本随点数线性膨胀——增量只比较
   * 新点 O(1)。整体替换（平移/恢复/清空）后走 syncFreeBounds 全量重算并刷新缓存。 */
  let freeMinX = Infinity;
  let freeMinY = Infinity;
  let freeMaxX = -Infinity;
  let freeMaxY = -Infinity;

  function resetFreeBounds() {
    freeMinX = Infinity;
    freeMinY = Infinity;
    freeMaxX = -Infinity;
    freeMaxY = -Infinity;
  }

  /** 增量边界（free-draw push 后调用，O(1)）：尺寸标签/工具条定位/上报复用矩形框架 */
  function extendFreeBounds(px: number, py: number) {
    if (px < freeMinX) freeMinX = px;
    if (py < freeMinY) freeMinY = py;
    if (px > freeMaxX) freeMaxX = px;
    if (py > freeMaxY) freeMaxY = py;
    sel.x = freeMinX;
    sel.y = freeMinY;
    sel.w = freeMaxX - freeMinX;
    sel.h = freeMaxY - freeMinY;
  }

  /** 自由形状点序列 → 边界盒全量重算（整体替换后调用；同步刷新增量缓存） */
  function syncFreeBounds() {
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const p of sel.freePts) {
      minX = Math.min(minX, p.x);
      minY = Math.min(minY, p.y);
      maxX = Math.max(maxX, p.x);
      maxY = Math.max(maxY, p.y);
    }
    sel.x = minX;
    sel.y = minY;
    sel.w = maxX - minX;
    sel.h = maxY - minY;
    freeMinX = minX;
    freeMinY = minY;
    freeMaxX = maxX;
    freeMaxY = maxY;
  }

  // D41：窗口模式 hover（高亮框/标题/亮区）全部由后端原生负责；前端不再查询/
  // 持有任何 window hover 几何。指针事件只作为点击/Enter 输入。
  function onPointerMove(e: PointerEvent) {
    // 按键兜底（用户反馈：松开左键后移动仍在拖）：onPointerUp 偶发未收到（高速滑动/
    // 捕获丢失）→ panDrag/dragState 残留 → 后续 move 无按键校验会继续拖。左键未按下
    // 却仍有拖拽态即判定已松键，走与 onPointerUp 相同的统一收尾后返回（必须按住左键才拖）。
    if (panDrag) {
      // D57：平移手势只认自己的指针（多指针/笔/触控事件不得推动或结束中键平移）
      if (e.pointerId !== panDrag.pointerId) return;
      // 按当前拖拽键（左键=1 / 中键=4）校验，避免中键拖拽被左键未按误判收尾
      if ((e.buttons & panDrag.mask) === 0) {
        endPan();
        return;
      }
      // D57：增量平移（本次指针位移 → 平移唯一写口 panBy：当前 pan + 当前 zoom 钳制 +
      // 单飞下发）。不再用“按下起点 + 总位移”重算，避免越界回拖死区跳变与
      // 并发 wheel/zoom 的 pan 被旧起点覆盖。
      const dx = e.clientX - panDrag.lastX;
      const dy = e.clientY - panDrag.lastY;
      panDrag.lastX = e.clientX;
      panDrag.lastY = e.clientY;
      if (dx !== 0 || dy !== 0) panBy(dx, dy);
      return;
    }
    if ((e.buttons & 1) === 0 && dragState.value !== "none") {
      finishDrag();
      return;
    }
    // 窗口模式：hover 由后端原生负责；前端不参与框选拖拽
    if (captureMode.value === "window" && !confirmed.value) {
      return;
    }
    const px = clampView(e.clientX, viewport.w);
    const py = clampView(e.clientY, viewport.h);
    // 最近指针位置：Shift 钩子事件（无指针事件伴随）到达时作为重算基准
    lastPtr.x = px;
    lastPtr.y = py;
    // 空闲态：悬停命中反馈（光标 + 框线高亮）
    if (dragState.value === "none") {
      // D19：矩形/椭圆 hoverSide 由 computed 从后端 zone 派生（事件驱动），此处
      // 不再按指针重算（不再有第二套命中）；自由形仍本地判点内。
      if (sel.shape === "free") freeHoverSide.value = hitSel(px, py);
      return;
    }
    const o = dragOrigin;
    if (dragState.value === "free-draw") {
      // 任意形状绘制：追加轨迹点 + 增量边界 + 节流重绘（防爆点/防渲染进程崩溃）
      const last = sel.freePts[sel.freePts.length - 1];
      if (!last || Math.hypot(px - last.x, py - last.y) >= FREE_MIN_STEP) {
        // 点数上限防御极端；增量边界 O(1)；path 重算合并到 rAF（每帧最多一次，
        // 1000Hz 高速鼠标也不爆渲染进程——用户反馈：滑动太快太猛直接崩溃）
        if (sel.freePts.length < FREE_MAX_POINTS) {
          sel.freePts.push({ x: px, y: py });
          extendFreeBounds(px, py);
          scheduleFreePath();
          scheduleHdrDim(); // 选区变化 → hdr_layer hole 节流同步（阶段 2）
        }
      }
      return;
    }
    if (dragState.value === "draw") {
      applyDrawMove(px, py, e.shiftKey);
      // 手势自驱期（P3）：洞由后端自读光标驱动，前端不再逐 move 推送——这正是
      // "绿框跟手、亮区不跟"的根因所在（两套合成器 + 跨进程必然落后）。
      if (!holeGestureActive()) scheduleHdrDim();
      return;
    }
    if (dragState.value === "move") {
      sel.x = clampView(o.x + (px - o.px), viewport.w - o.w);
      sel.y = clampView(o.y + (py - o.py), viewport.h - o.h);
      if (sel.shape === "free") {
        // 任意形状整体平移：点序列 = 按下快照 + 总位移（重算而非累加——
        // sel.x 每次基于按下原点重算，点序列若累加增量会与边界盒脱节，
        // 轨迹越拖越偏飞出视口；快照重算保证两者恒同步）
        const dx = sel.x - o.x;
        const dy = sel.y - o.y;
        sel.freePts = dragFreePts.map((p) => ({ x: p.x + dx, y: p.y + dy }));
        // 平移保持边界结构：缓存同步刷新（尺寸不变，仅整体位移）+ path 节流重算
        freeMinX = sel.x;
        freeMinY = sel.y;
        freeMaxX = sel.x + sel.w;
        freeMaxY = sel.y + sel.h;
        scheduleFreePath();
      }
      // 选区平移 → hole 节流同步（2026-09-06：此前 move 分支遗漏——洞不跟手的延时源）
      scheduleHdrDim();
      return;
    }
    // 边框/角拖动（二次调整）：以按下时的矩形为基准按命中侧伸缩（允许穿越翻转）；
    // Shift 锁定等比（正方形/正圆，PS 同款）——见 applyResizeMove
    applyResizeMove(px, py, dragState.value, o, e.shiftKey);
    scheduleHdrDim(); // 选区变化 → hdr_layer hole 节流同步（阶段 2）
  }

  /** 框选（矩形/圆形）几何：起点=按下点、终点=指针。Shift 锁定等比（正方形/
   * 正圆，PS 同款）——按两轴较大位移取边长，方向跟随鼠标象限；动态判定：
   * 松开 Shift 立即还原自由比例（钩子事件到达时同样走这里，见 key-shift-changed）。 */
  function applyDrawMove(px: number, py: number, shiftKey: boolean) {
    const o = dragOrigin;
    let x2 = px;
    let y2 = py;
    if (shiftKey) {
      const side = Math.max(Math.abs(x2 - o.px), Math.abs(y2 - o.py));
      x2 = o.px + (x2 >= o.px ? 1 : -1) * side;
      y2 = o.py + (y2 >= o.py ? 1 : -1) * side;
    }
    sel.x = Math.min(o.px, x2);
    sel.y = Math.min(o.py, y2);
    sel.w = Math.abs(x2 - o.px);
    sel.h = Math.abs(y2 - o.py);
    // D23：手势自驱期由后端按 Shift 键态自行约束（此处不重复推送、不抢帧）；
    // 手势不可用（gesture_begin 失败退回前端驱动）时，Shift 键变化无 pointermove
    // 伴随，必须在这里主动推一次几何，才能按下/抬起即生效。
    if (!holeGestureActive()) scheduleHdrDim();
  }

  /** 边框/角拖动（二次调整）几何：以按下时的矩形为基准按命中侧伸缩（允许穿越翻转）。
   * Shift 锁定等比（PS 同款）：拖角=对角固定、边长取较大轴距；拖边=对边中点固定、
   * 边长同样取较大轴距（垂直方向以锚点对称展开）；松 Shift 立即还原自由比例。
   * D24：几何以**按下点位移**为基准（保留抓取偏移），不再把被拖边/角直接钉到指针
   * 绝对坐标。椭圆"角"命中点在外接椭圆的斜边上（bbox 角内侧），旧绝对坐标会在
   * 按下瞬间把 bbox 缩到指针处（200×100 的 NE 斜边点 170.7,14.6 → 框被缩成
   * 170.7×85.4）；改为位移后 0 位移即尺寸不变，四角/四边方向都跟随指针位移。 */
  function applyResizeMove(
    px: number,
    py: number,
    k: string,
    _o: { x: number; y: number; w: number; h: number },
    shiftKey: boolean
  ) {
    // 按下快照以闭包当前绑定为准（与 applyDrawMove 同）：OverlayWindow 装配
    // useHotkeys 时捕获的是本函数的对象引用，而 dragOrigin 每次按下都会换新对象
    // （ctx 里那份是首次装配时的旧对象）——Shift 即时重算若用旧对象会从 0 起算。
    const o = dragOrigin;
    // 按下点位移（capture pointerdown 记录的 o.px/o.py = 按下瞬间指针）
    const dx = px - o.px;
    const dy = py - o.py;
    const kx = k.includes("w") ? -1 : k.includes("e") ? 1 : 0;
    const ky = k.includes("n") ? -1 : k.includes("s") ? 1 : 0;
    // 未锁比例的候选矩形：被拖的边/角整体平移 (dx,dy)，其余边保持原值。
    let x1 = o.x;
    let y1 = o.y;
    let x2 = o.x + o.w;
    let y2 = o.y + o.h;
    if (kx < 0) x1 += dx;
    if (kx > 0) x2 += dx;
    if (ky < 0) y1 += dy;
    if (ky > 0) y2 += dy;
    if (!shiftKey) {
      sel.x = Math.min(x1, x2);
      sel.y = Math.min(y1, y2);
      sel.w = Math.abs(x2 - x1);
      sel.h = Math.abs(y2 - y1);
      // D23：键盘 Shift 变化（无 pointermove 伴随）也经此立即推送当前几何；
      // 与事件路径的 scheduleHdrDim 重叠由 latest sink 合并，不会多发。
      scheduleHdrDim();
      return;
    }
    // 等比锁定：锚点固定（拖角=对角；拖边=对边 + 矩形中心），边长=候选较大轴距
    const isCorner =
      kx !== 0 && ky !== 0;
    // 候选尺寸（含拖过对侧后的翻转方向）
    const side = Math.max(Math.abs(x2 - x1), Math.abs(y2 - y1));
    const ax = kx < 0 ? o.x + o.w : kx > 0 ? o.x : o.x + o.w / 2;
    const ay = ky < 0 ? o.y + o.h : ky > 0 ? o.y : o.y + o.h / 2;
    // 移动边相对锚点的方向：与未锁比例时指针所在象限一致（不反向）
    const dirX = kx === 0 ? 1 : ((kx > 0 ? x2 : x1) >= ax ? 1 : -1);
    const dirY = ky === 0 ? 1 : ((ky > 0 ? y2 : y1) >= ay ? 1 : -1);
    x1 = ax;
    y1 = ay;
    x2 = ax;
    y2 = ay;
    if (isCorner) {
      x2 = ax + dirX * side;
      y2 = ay + dirY * side;
    } else if (ky !== 0) {
      y2 = ay + dirY * side;
      x1 = ax - side / 2;
      x2 = ax + side / 2;
    } else {
      x2 = ax + dirX * side;
      y1 = ay - side / 2;
      y2 = ay + side / 2;
    }
    sel.x = Math.min(x1, x2);
    sel.y = Math.min(y1, y2);
    sel.w = Math.abs(x2 - x1);
    sel.h = Math.abs(y2 - y1);
    scheduleHdrDim();
  }

  /** 拖拽收尾统一口径（onPointerUp / onPointerCancel / onPointerMove 按键兜底共用）：
   * 复位平移与选择拖拽态、清误触备份、hole 终值立即送 hdr_layer。
   * 三处共用杜绝收尾漂移（用户反馈：松开左键后移动仍在拖 → 单一收尾口径根治）。 */
  function finishDrag() {
    endPan();
    dragState.value = "none";
    misclickBackup = null;
    // 手势自驱收口（P3）：先结束手势再 flush 终值——顺序不能反，否则后端最后一次
    // 自读光标的结果会覆盖前端 flush 的边界几何（例如松手点被钳制过的情况）。
    void endHoleGesture().then(() => flushHdrDim());
  }

  async function onPointerUp(e: PointerEvent) {
    // 窗口模式：抬起且位移在容差内 = 点击 → 截当前高亮窗口（先精确查询一次——
    // hover 结果最多滞后 33ms，确认必须准）；拖拽则整体忽略，不留任何状态。
    if (winClickAt) {
      const d = Math.hypot(e.clientX - winClickAt.x, e.clientY - winClickAt.y);
      winClickAt = null;
      if (d > CLICK_SLOP) {
        flog(`[overlay] 窗口模式：按住拖动 ${d.toFixed(1)}px → 不当作点击`);
        return;
      }
      // D41：后端按点击瞬间光标解析目标窗口；无目标由后端返回 None（前端忽略）
      await confirmSelection("window");
      return;
    }
    if (panDrag) {
      // D57：只认抬起的是平移手势自己的指针；其它指针（笔/触控）的 up 不结束中键平移
      if (e.pointerId === panDrag.pointerId) endPan();
      return;
    }
    const finishedFree =
      dragState.value === "free-draw" && sel.w >= 20 && sel.h >= 20 && sel.active;
    // 拖拽距离过小视为误触（沿用约定 >20px 才成选区）：按下瞬间有备份（点的是
    // 已有选区的框外/模糊区域）则恢复原选择——误点不能把已画选区弄丢（用户
    // 反馈：点击模糊区域工具栏消失）；无备份则清空待重画
    if (
      (dragState.value === "draw" || dragState.value === "free-draw") &&
      (sel.w < 20 || sel.h < 20)
    ) {
      if (misclickBackup) {
        sel.freePts = misclickBackup.freePts;
        sel.x = misclickBackup.x;
        sel.y = misclickBackup.y;
        sel.w = misclickBackup.w;
        sel.h = misclickBackup.h;
        sel.active = true;
        freeClosed.value = true; // 备份来自已画完的闭环轨迹
        if (sel.shape === "free" && sel.freePts.length >= 3) {
          // 恢复自由形状：全量边界（缓存失效）+ 立即重算 path（低频）
          syncFreeBounds();
          freePathBuf.value = computeFreePath();
          freePathDirty = false;
        } else {
          resetFreeBounds();
          freePathBuf.value = "";
        }
      } else {
        sel.active = false;
        sel.freePts = [];
        resetFreeBounds();
        freePathBuf.value = "";
      }
    }
    // 任意形状绘制完成（非误触）：终点吸附 + 闭环渲染（用户反馈：结环的时候
    // 不连贯——polygon 直线闭合在终点离起点近时留短线头、远时直切生硬；闭环
    // Catmull-Rom 曲线平滑回绕 + 尾部吸附起点，闭合无缝）
    if (finishedFree && sel.freePts.length >= 3) {
      const pts = sel.freePts;
      const s = pts[0];
      // 尾部吸附：连续移除距起点 <24px 的尾点（防闭环曲线在起点附近留小圈）
      while (
        pts.length > 3 &&
        Math.hypot(pts[pts.length - 1].x - s.x, pts[pts.length - 1].y - s.y) < 24
      ) {
        pts.pop();
      }
      // D20：尾部吸附改的是点列内容 → 显式失效 freeSimpCache（键是 ref+len），
      // 确保收尾控制点来自最终点列而不是绘制中的旧简化结果。
      freeSimpCache = null;
      // D20：闭环由 freeClosed 的循环索引样条完成——**不再把起点追加为末点**。
      // 追加的重复起点会改变 simplify 在收尾处的三元组/并让闭环多一段零长度样条；
      // 闭环直接循环闭合即可（真正的越界尖刺由 freeSegment 的句柄钳制根治）。
      syncFreeBounds();
      freeClosed.value = true;
      // 闭环一次性低频：立即重算 path（不等 rAF——松开瞬间框线无缝闭合）
      freePathBuf.value = computeFreePath();
      freePathDirty = false;
    }
    finishDrag(); // 统一收尾（dragState/misclickBackup 复位 + hole 终值送 hdr_layer）
  }

  /** 指针序列中断兜底（高速滑动触发 pointercancel / 捕获丢失）：拖拽状态复位——
   * 不处理则 dragState 卡死（free-draw 持续追加点、move 持续平移），事件流恢复
   * 后继续响应（用户反馈：滑动太快太猛崩溃——中断恢复是防崩一环）。未成形
   * 轨迹（<3 点）中断即清空（等价误触语义），已成形轨迹保留（可继续调整/确认）。 */
  function onPointerCancel(e?: PointerEvent) {
    if (panDrag) {
      // D57：pointercancel/lostpointercapture 只结束本手势指针（捕获真正丢失时
      // 事件指针 = 手势指针；其它元素的 lostpointercapture 冒泡上来不打断本次平移）
      if (!e || e.pointerId === panDrag.pointerId) endPan();
      return;
    }
    // 窗口模式待判点击一并作废（中断的按下不算点击）
    winClickAt = null;
    if (dragState.value === "none") return;
    const interrupted = dragState.value === "free-draw" && sel.freePts.length < 3;
    finishDrag(); // 统一收尾（与 onPointerUp/按键兜底同口径）
    if (interrupted) {
      sel.active = false;
      sel.freePts = [];
      freeClosed.value = false;
      sel.x = 0;
      sel.y = 0;
      sel.w = 0;
      sel.h = 0;
      resetFreeBounds();
      freePathBuf.value = "";
    }
  }

  /** 形状同步生效（顶部功能条下拉经广播下发——用户裁定：形状在唤起后、框选
   * 前于顶部功能条选定，工具条不放形状入口）：**任何切换 = 全新开始**
   * （用户裁定：不做边界盒转换——任意形状切矩形/圆形保留外接矩形无意义，
   * 切形状即清空选区等新轨迹，与唤起初始态一致）。 */
  function applyShape(shape: SelShape) {
    if (shape === sel.shape) return;
    sel.shape = shape;
    sel.active = false;
    freeClosed.value = false; // 全新开始：无闭环轨迹
    sel.freePts = [];
    resetFreeBounds();
    freePathBuf.value = "";
    sel.x = 0;
    sel.y = 0;
    sel.w = 0;
    sel.h = 0;
    flushHdrDim(); // 选区清空 → 全屏压暗（阶段 2）
  }

  /** 任意形状框线 path 缓存（绘制中 rAF 节流合并，闭环/整体替换后立即重算） */
  const freePathBuf = ref("");
  /** path 重算节流：绘制中 freePts push 可高达数百次/秒（高速滑动），每次全量
   * 拼接 SVG path（O(n) 字符串）+ 触发渲染进程重绘会拖垮渲染进程（用户反馈：
   * 滑动太快太猛崩溃，UI 全没且 Esc/热键无响应）——脏标记 + rAF 合并到每帧
   * 最多一次。闭环/整体替换（低频）走 computeFreePath 同步立即重算。 */
  let freePathDirty = false;
  function scheduleFreePath() {
    if (freePathDirty) return;
    freePathDirty = true;
    requestAnimationFrame(() => {
      freePathDirty = false;
      freePathBuf.value = computeFreePath();
    });
  }

  /** 任意形状框线 SVG path：Catmull-Rom → cubic bezier 平滑（点序列相对边界盒，
   * SVG 铺在边界盒位置）。闭环（freeClosed）循环索引首尾无缝 + Z 闭合；开环
   * （绘制中）首尾重复点作边界——polygon 直线闭合在终点离起点近时留短线头、
   * 远时直切生硬（用户反馈：结环的时候不连贯） */
  function computeFreePath(): string {
    const pts = sel.freePts;
    if (pts.length < 2) return "";
    if (freeClosed.value && pts.length >= 3) {
      // 闭环：控制点 = 物理化 + simplify(0.75)，循环索引 Catmull-Rom；Bezier 句柄
      // 与显示/保存共用 freeSegment（含 D20 钳制）→ 三条路径逐点同源。
      const simp = freeClosedControls();
      if (simp.length < 3) return "";
      const n = simp.length;
      const cx = (i: number) => (simp[i][0] - winOrigin.x) / scaleX.value - sel.x;
      const cy = (i: number) => (simp[i][1] - winOrigin.y) / scaleY.value - sel.y;
      let d = `M ${cx(0).toFixed(1)} ${cy(0).toFixed(1)}`;
      for (let i = 0; i < n; i++) {
        // D20：与显示/保存共用 freeSegment（含句柄钳制）→ 曲线逐点同源
        const { p2, c1, c2 } = freeSegment(simp, true, i);
        const cx1 = (c1[0] - winOrigin.x) / scaleX.value - sel.x;
        const cy1 = (c1[1] - winOrigin.y) / scaleY.value - sel.y;
        const cx2 = (c2[0] - winOrigin.x) / scaleX.value - sel.x;
        const cy2 = (c2[1] - winOrigin.y) / scaleY.value - sel.y;
        d += ` C ${cx1.toFixed(1)} ${cy1.toFixed(1)}, ${cx2.toFixed(1)} ${cy2.toFixed(1)}, ${((p2[0] - winOrigin.x) / scaleX.value - sel.x).toFixed(1)} ${((p2[1] - winOrigin.y) / scaleY.value - sel.y).toFixed(1)}`;
      }
      return d + " Z";
    }
    // 开环（绘制中）：首尾重复点作 Catmull-Rom 边界
    let d = `M ${(pts[0].x - sel.x).toFixed(1)} ${(pts[0].y - sel.y).toFixed(1)}`;
    for (let i = 0; i < pts.length - 1; i++) {
      const p0 = pts[Math.max(0, i - 1)];
      const p1 = pts[i];
      const p2 = pts[i + 1];
      const p3 = pts[Math.min(pts.length - 1, i + 2)];
      d += ` C ${(p1.x + (p2.x - p0.x) / 6 - sel.x).toFixed(1)} ${(p1.y + (p2.y - p0.y) / 6 - sel.y).toFixed(1)}, ${(p2.x - (p3.x - p1.x) / 6 - sel.x).toFixed(1)} ${(p2.y - (p3.y - p1.y) / 6 - sel.y).toFixed(1)}, ${(p2.x - sel.x).toFixed(1)} ${(p2.y - sel.y).toFixed(1)}`;
    }
    return d;
  }

  // ---------- hdr_layer 几何联动装配（同域内组合·依赖朝下） ----------
  const hdrSync = useHdrGeomSync({
    sel,
    selPhysRect,
    tessellateFreePhys,
    scaleX,
    scaleY,
    winOrigin,
    hdrLayerReady,
    hdrPlaceActive,
    hdrDoneGeom,
    phase,
    resultPan,
    resultZoom,
    resultTarget,
  });
  // 域内热路径（指针事件处理）直引：函数体内引用晚于本行声明的 const 安全
  // （闭包晚绑定·调用发生在装配完成后）
  const {
    scheduleHdrDim,
    flushHdrDim,
    beginHoleGesture,
    endHoleGesture,
    holeGestureActive,
  } = hdrSync;

  // S7 事件注册随域迁（原顶层 onMounted 监听照搬）：B4 双端同步——顶部功能条
  // （内嵌本窗口）模式切换 / 形状下拉经后端广播，本层按会话阶段表落到唤醒态。
  // 2026-12-09 用户裁定后不再有"防回声直接忽略"：**意图必须发出去**，重复点击
  // 当前模式也要生效（标记界面 → 回到唤醒态），只在"唤醒态且模式未变（刚唤醒）"
  // 时才无需重置。
  /** 进入某模式的**唤醒态**（唯一「武装」动作）：清选区/轨迹/hover，再按模式分派。
   *   - 区域：清空后等用户拖拽（无动作）
   *   - 窗口：立即查一次光标下窗口（高亮即时出现，与鼠标移动解耦）
   *   - 全屏：自动截当前工具栏所在屏（用户裁定「点击就截取」，取消后再次进入同理）
   *  完成态/过渡态的撤销不在这里（由 applyModeChange 先 resetToEdit），本函数只管
   *  "唤醒态长什么样 + 该模式下第一步做什么"。 */
  function armMode(m: CaptureModeKind): void {
    freeHoverSide.value = null;
    sel.active = false; // 模式切换=重画语义：清空编辑中选区与轨迹
    sel.freePts = [];
    resetFreeBounds();
    freePathBuf.value = "";
    // 2026-09-18 修复（模式切换亮度恢复区滞留）：清 sel 后必须 flush hole 终值——
    // 否则 hdr_layer 洞停在旧选区矩形（该处恒亮=亮度恢复区），直到新选区节流
    // 同步才纠正（用户反馈：框选后未确定切模式，亮区滞留到新选区之前）。
    flushHdrDim();
    if (m === "fullscreen") void enterFullscreenAuto();
  }

  /** 捕获模式变化的**唯一**处理点（表驱动，2026-12-09 用户裁定）：
   *  「点顶部功能条的对应截图工具 = 重置到没有选区的唤醒态」，全屏随即自动截屏、
   *  其余按各自唤醒态等用户操作——**不管当前是在标记界面还是捕获/过渡中**，也
   *  不管点的是不是当前模式（点区域=清掉已画的框重画；点全屏=再截一次）。
   *  唤醒那一刻走同一路径天然无事可做（无选区/无完成态，不跑 resetToEdit）。
   *  表的角色 = 许可与阶段迁移（mode.set 恒落回 ready）；效果 = resetToEdit（撤上
   *  一阶段）+ armMode（进新唤醒态），两段各只写一次，不再按 confirmed 分叉复制。 */
  async function applyModeChange(m: CaptureModeKind): Promise<void> {
    if (m !== "fullscreen" && m !== "window" && m !== "region") return;
    const st = stageNow();
    const next = nextStage(st, { type: "mode.set", mode: m });
    if (!next) {
      flog(`[machine] 忽略 mode.set（stage=${stageLabel(st)}）`);
      return;
    }
    // 唤醒态点击**当前模式**也照样武装（用户裁定："点对应截图功能 = 重置到没有选区的
    // 唤醒态"——区域模式点自己会清掉已画的框；全屏模式点自己会再截一次）。唤醒那一刻
    // 同一路径天然无事可做（无选区/无完成态，不跑 resetToEdit），不需要特例分支。
    flog(
      `[machine] mode.set：${stageLabel(st)} → ${stageLabel(next)}（${captureMode.value} → ${m}）`
    );
    captureMode.value = m;
    // 非唤醒态 = 上一阶段还有效果（完成态模糊/成品图、过渡动画、捕获在途）→ 先撤
    // 干净再武装；resetToEdit 同时释放捕获认领（在途确认链自行退场）
    if (st !== "ready") await resetToEdit();
    // 复位期间又切了模式：以最后一次为准（本次武装作废）
    if (captureMode.value !== m) return;
    armMode(m);
    flog(`[overlay] 捕获模式同步为 ${m}`);
  }

  /** 形状变化的**唯一**处理点（表驱动，与模式同口径）：形状是「区域截图」的子概念，
   *  选中形状 = 进入区域模式的唤醒态（顶部下拉保证随即会收到 mode.set=region）。
   *  阶段判定先于同值判定——**标记界面里点自己那个形状也要退回唤醒态**（用户裁定
   *  「不管他是不是在标记界面」），只有唤醒态的同形状才是无操作。 */
  function applyShapeChange(s: SelShape): void {
    if (s !== "rect" && s !== "ellipse" && s !== "free") return;
    const st = stageNow();
    if (st !== "ready") {
      // 非唤醒态：先落形状（幂等），再撤完成态/过渡/在途捕获，以新形状重新框选。
      // 形状必须先落：顶部下拉一次点击会同时下发 shape + mode 两条广播，若复位被
      // 两条广播中的另一条抢先在途（resetToEdit 在途锁），形状不能因此丢失。
      sel.shape = s;
      flog(`[machine] 形状切换：${stageLabel(st)} → ready（形状 → ${s}）`);
      void resetToEdit(s);
      return;
    }
    if (s === sel.shape) return; // 唤醒态同形状：不重复重置
    // 只落形状；"切到区域模式"是模式意图，由顶部下拉同时下发 mode.set=region（单一职责：
    // 形状事件只管形状，模式事件只管模式，二者都按阶段表决定是否重置）
    applyShape(s);
  }

  // 同步订阅（唯一入口 windowEvents）：注册不经过 await，卸载时不会漏掉 unlisten
  const subMode = subscribeWindowEvent<{ mode: string }>("capture-mode-changed", (p) => {
    const m = p.mode;
    if (m !== "fullscreen" && m !== "window" && m !== "region") return;
    void applyModeChange(m).catch((e) => flog(`[overlay] 模式切换处理失败: ${String(e)}`, "error"));
  });
  const subShape = subscribeWindowEvent<{ shape: string }>("region-shape-changed", (p) => {
    const s = p.shape as SelShape;
    if (s !== "rect" && s !== "ellipse" && s !== "free") return;
    applyShapeChange(s);
  });
  /** D18/D19：后端唯一命中源 zone 事件（u8 枚举；只在变化时发，0=清除）。 */
  const subZone = subscribeWindowEvent<number>("selection-zone", (z) => {
    if (typeof z !== "number" || !Number.isInteger(z) || z < 0 || z > 10) return;
    hintZone.value = z;
  });
  // D19 失效复位（双保险）：后端在会话结束/隐藏/确认/free 已发 zone=0；前端在
  // 会话重置/退场事件里同步丢弃本地命中态，杜绝残留上一次 zone。
  const resetHintZone = () => {
    hintZone.value = 0;
    freeHoverSide.value = null;
  };
  const subResetZone = subscribeWindowEvent("overlay-session-reset", resetHintZone);
  const subClosingZone = subscribeWindowEvent("overlay-closing", resetHintZone);
  // 选区清空 → 丢弃旧 zone；形状切走 → 丢弃自由形本地命中。
  watch(
    () => [sel.active, sel.shape] as const,
    ([active, shape]) => {
      if (!active) hintZone.value = 0;
      if (!active || shape !== "free") freeHoverSide.value = null;
    },
    { immediate: true }
  );
  onMounted(() => {
    startOsAltPoll(); // Alt 全局态轮询（2026-10-09 手势兑底；onUnmounted 清理）
    // D57：窗口失焦/按键丢失兜底——中键抬起可能发生在窗口外，立即结束平移手势
    window.addEventListener("blur", onWindowBlurForPan);
  });
  onUnmounted(() => {
    subMode.dispose();
    subShape.dispose();
    subZone.dispose();
    subResetZone.dispose();
    subClosingZone.dispose();
    stopOsAltPoll();
    window.removeEventListener("blur", onWindowBlurForPan);
    endPan();
  });

  return {
    // 状态（顶层/模板/其他域消费）
    sel,
    dragState,
    hoverSide,
    dragOrigin,
    shiftHeld,
    altHeld,
    altActive,
    onKeyAltChange,
    freeClosed,
    freePathBuf,
    computeFreePath,
    physW,
    physH,
    rootCursor,
    lastPtr,
    // 几何与命中
    selPhysRect,
    freeCropPolyline,
    tessellateFreePhys,
    hitSel,
    CURSORS,
    // 指针交互
    onPointerDown,
    onPointerMove,
    onPointerUp,
    onPointerCancel,
    finishDrag,
    applyDrawMove,
    applyResizeMove,
    startOsAltPoll,
    stopOsAltPoll,
    // 形状/边界（顶层 resetToEdit/session 链消费）
    applyShape,
    resetFreeBounds,
    // hdr_layer 几何联动（转发）
    ...hdrSync,
  };
}
