// S2 拆解（god-file 拆解计划）：hdr_layer 几何联动域——选区 hole 同步
// （set_hdr_dim 链）+ 成品图放置移动同步（hdr_result_move 链）。
// 自 OverlayWindow.vue #5 区块原样搬迁（纯搬移零行为变化）。装配关系：
// useSelection 内部组合本域（同域内依赖朝下），公开面经 useSelection
// 转发给装配层（顶层解构同名 = 全部消费点零改动）。
import { invoke } from "@tauri-apps/api/core";
import type { Ref } from "vue";
import { createLatestSink } from "../sync/latest";
import { flog } from "../../flog";
import { sessionEpoch } from "../session/sessionEpoch";

type HoleRect = { x: number; y: number; width: number; height: number };

export interface UseHdrGeomSyncCtx {
  /** 选区状态（useSelection 持有·引用传入）：hole 形状判定的唯一输入 */
  sel: {
    active: boolean;
    shape: string;
    w: number;
    h: number;
  };
  /** free 轨迹闭环标志已在 useSelection 内部消化（tessellateFreePhys 捕获），
   * 本域不再直读 */
  /** 选区物理矩形换算（useSelection 提供） */
  selPhysRect: () => { x: number; y: number; w: number; h: number };
  /** free 轨迹细分点列（useSelection 提供·物理坐标） */
  tessellateFreePhys: () => [number, number][];
  /** env 域：css→物理缩放比与窗口原点 */
  scaleX: Ref<number>;
  scaleY: Ref<number>;
  winOrigin: { x: number; y: number };
  /** env 域（useHdrProbe）：命令链门控与放置态标志 */
  hdrLayerReady: Ref<boolean>;
  hdrPlaceActive: Ref<boolean>;
  hdrDoneGeom: Ref<{
    left: number;
    top: number;
    width: number;
    height: number;
  } | null>;
  /** 会话域（S6 拆）：done 态判定 */
  phase: Ref<"edit" | "placing" | "done">;
  /** 结果视图域（S4 拆）：放置 rect 的 pan/zoom/目标位 */
  resultPan: Ref<{ x: number; y: number }>;
  resultZoom: Ref<number>;
  resultTarget: () => { x: number; y: number; w: number; h: number };
}

export function useHdrGeomSync(ctx: UseHdrGeomSyncCtx) {
  const {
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
  } = ctx;

  /** 成品图圆角半径（物理 px）：矩形选区 = 6 css px × 视口比 × 当前缩放——与
   * result-wrap <img> CSS border-radius 视觉对齐（border-radius 随 transform
   * scale 等比放大）；2026-10-05 用户反馈 16px 圆角过大、成品图角落内容被裁切
   * 遮挡 → 收敛为 6px 小圆角（一点点）。ellipse/free 形状透明已烘焙在纹理
   * alpha（传 0 不裁剪）。 */
  function hdrRadius(zoom: number): number {
    if (sel.shape === "ellipse" || sel.shape === "free") return 0;
    return Math.max(1, Math.round(6 * scaleX.value * zoom));
  }

  /** 选区 hole 形状分派：按 sel.shape 产出 { hole 物理矩形, shape 模式, points 点列 }。
   * free 的物理 bbox 从细分点列实算（精确包住多边形，供后端 even-odd 早退 + 增量
   * 重写区域），不依赖 sel.w/h 的 css 取整，杜绝边界裁剪。 */
  function hdrHoleShape(): {
    hole: HoleRect | null;
    shape: number;
    points: [number, number][];
  } {
    if (!sel.active) return { hole: null, shape: 0, points: [] };
    if (sel.shape === "free") {
      const points = tessellateFreePhys();
      if (points.length < 3) return { hole: null, shape: 0, points: [] };
      let minx = Infinity,
        miny = Infinity,
        maxx = -Infinity,
        maxy = -Infinity;
      for (const [x, y] of points) {
        if (x < minx) minx = x;
        if (y < miny) miny = y;
        if (x > maxx) maxx = x;
        if (y > maxy) maxy = y;
      }
      const fx = Math.floor(minx);
      const fy = Math.floor(miny);
      return {
        hole: {
          x: fx,
          y: fy,
          width: Math.max(1, Math.ceil(maxx) - fx),
          height: Math.max(1, Math.ceil(maxy) - fy),
        },
        shape: 2,
        points,
      };
    }
    if (sel.w < 1 || sel.h < 1) return { hole: null, shape: 0, points: [] };
    const r = selPhysRect();
    return {
      hole: { x: r.x, y: r.y, width: r.w, height: r.h },
      shape: sel.shape === "ellipse" ? 1 : 0,
      points: [],
    };
  }

  function sendHdrDim(): Promise<void> {
    const { hole, shape, points } = hdrHoleShape();
    // 返回 Promise（而非 fire-and-forget）：latest sink 的单飞要能知道"上一发结束"
    return invoke<void>("set_hdr_dim", {
      hole,
      shape,
      points,
      gen: sessionEpoch(),
    }).catch(() => {});
  }

  /** 选区变化派发（latest-wins + 单飞，**不含任何频率值**）：节奏只由输入事件
   * 到达速率与上一发 set_hdr_dim 的完成时刻决定——同一次任务内的多次调用合并成
   * 一次，在途时只保留最新一份（中间值丢弃），完成后立刻补发。hdr_layer v2 命令
   * 即时唤醒渲染（无聚合窗），Present(1) vsync 锁帧；尾巴由 flushHdrDim 保证终值
   * 送达。 */
  const dimSink = createLatestSink<true>(() => sendHdrDim(), { mode: "now" });
  function scheduleHdrDim() {
    if (!hdrLayerReady.value) return;
    dimSink.push(true);
  }
  /** 立即送 hole 终值（拖拽结束/选区清空/会话复位等低频边界）。
   * sink.flush 只派发"待发的最新一份"；而清选区/切形状/切模式这些边界是**改完状态
   * 直接 flush、从不 push**（useSelection.applyShape / 模式广播 / resetToEdit）——
   * 不补一次 push 就会让 hdr_layer 洞停在旧矩形（「亮度恢复区滞留」修复即靠这里，
   * 见 useSelection 模式同步处注释）。push 只是把"当前状态"标成最新，不含时间常量，
   * 在途时仍被单飞合并成一次发送。 */
  function flushHdrDim() {
    if (!hdrLayerReady.value) {
      dimSink.cancel();
      return;
    }
    dimSink.push(true);
    dimSink.flush();
  }

  /** 成品图放置 rect（css 目标位 + pan/zoom transform → 屏幕物理坐标）：
   * 与 resultStyle 的 translate(pan) scale(zoom)（transform-origin 0 0）同几何。 */
  function hdrPlaceRect() {
    const t = resultTarget();
    return {
      x: Math.round((t.x + resultPan.value.x) * scaleX.value + winOrigin.x),
      y: Math.round((t.y + resultPan.value.y) * scaleY.value + winOrigin.y),
      w: Math.max(1, Math.round(t.w * resultZoom.value * scaleX.value)),
      h: Math.max(1, Math.round(t.h * resultZoom.value * scaleY.value)),
    };
  }

  /** done 态 HDR 路径移动视图：标注捕获层几何改由后端实际渲染 rect 驱动
   * （hdr-result-rect）——前端即时 transform
   * 领先纹理造成「标记与图片预览延时」（2026-10-06 用户反馈）。首次送
   * 放置前用当前目标值初始化 hdrDoneGeom（起点=当前显示，零跳变），此后
   * 后端每帧渲染后 emit 的实际 rect 平滑接管。 */
  function ensureHdrDoneGeom() {
    if (phase.value === "done" && hdrPlaceActive.value && !hdrDoneGeom.value) {
      const r = hdrPlaceRect();
      hdrDoneGeom.value = {
        left: (r.x - winOrigin.x) / scaleX.value,
        top: (r.y - winOrigin.y) / scaleY.value,
        width: r.w / scaleX.value,
        height: r.h / scaleY.value,
      };
    }
  }

  /** D57：结果移动的单调序号（前端每次实际派发递增）——后端 ResultMove 按此
   *  丢弃乱序/迟到的旧位置（gen=sessionEpoch 管跨会话，seq 管同会话连续移动）。
   *  moveSink 本身已是 latest-wins + 单飞（上一发完成才发下一发，FIFO）；seq 为
   *  后端侧兜底。 */
  let moveSeq = 0;
  function sendHdrMove(): Promise<void> {
    if (!hdrPlaceActive.value) return Promise.resolve();
    ensureHdrDoneGeom();
    const p = hdrPlaceRect();
    // 返回 Promise：latest sink 的单飞据此判断"上一发结束"，不再靠定时器隔开
    return invoke<void>("hdr_result_move", {
      x: p.x,
      y: p.y,
      w: p.w,
      h: p.h,
      radius: hdrRadius(resultZoom.value),
      gen: sessionEpoch(),
      seq: ++moveSeq,
    }).catch(() => {});
  }

  /** 滚轮缩放/拖拽平移的放置更新派发（latest-wins + 单飞，**不含任何频率值**）：
   * 发送节奏 = 输入速率 + 上一发 hdr_result_move 的完成时刻（在途时只留最新 rect，
   * 完成后立刻补发）。后端渲染虽即时唤醒，但是否再发由管线背压（IPC 往返）决定，
   * 不用固定毫秒把帧率封顶或催高。 */
  const moveSink = createLatestSink<true>(() => sendHdrMove(), { mode: "now" });
  function scheduleHdrMove() {
    if (!hdrPlaceActive.value) return;
    moveSink.push(true);
  }
  /** 立即送放置终值（双击复位等低频边界；同 flushHdrDim：边界是"改完状态直接
   * flush"，先 push 当前状态再派发，终值必达） */
  function flushHdrMove() {
    if (!hdrPlaceActive.value) {
      moveSink.cancel();
      return;
    }
    moveSink.push(true);
    moveSink.flush();
  }

  /** 手势自驱（P3）：rect/ellipse 拖拽期，前端只发一次起点，之后由后端每帧
   * 自读光标算洞并渲染——读光标与画洞在同一线程同一帧成立，跨合成器相位差
   * 被压到一个 present 周期。`free` 不走本机制（点列仍需前端判定）。
   *
   * 坐标：入参是 css 视图坐标，这里换成**屏幕物理坐标**（与 `set_hdr_dim` 同口径：
   * 后端在线程内减并集原点）。 */
  let holeGesture = false;
  function beginHoleGesture(cssX: number, cssY: number, shape: number) {
    if (!hdrLayerReady.value) return;
    holeGesture = true;
    const originX = Math.round(cssX * scaleX.value + winOrigin.x);
    const originY = Math.round(cssY * scaleY.value + winOrigin.y);
    void invoke("gesture_begin", { kind: "select-hole", originX, originY, shape }).catch(
      (err) => {
        // 手势没起来 = 这一拖又退回前端逐 move 推洞（不致命，但要留痕）
        holeGesture = false;
        flog(`[gesture] gesture_begin 失败，本拖拽退回前端驱动: ${String(err)}`, "warn");
      }
    );
  }

  /** 手势是否正在后端自驱（move 分支据此跳过前端逐 move 的 scheduleHdrDim） */
  function holeGestureActive(): boolean {
    return holeGesture;
  }

  /** 结束手势：**必须先结束再 flush 终值**，否则后端最后一次自读光标的结果
   * 会覆盖前端 flush 的边界几何。 */
  async function endHoleGesture() {
    if (!holeGesture) return;
    holeGesture = false;
    await invoke("gesture_end").catch(() => {});
  }

  return {
    hdrRadius,
    hdrHoleShape,
    sendHdrDim,
    scheduleHdrDim,
    flushHdrDim,
    beginHoleGesture,
    endHoleGesture,
    holeGestureActive,
    hdrPlaceRect,
    ensureHdrDoneGeom,
    sendHdrMove,
    scheduleHdrMove,
    flushHdrMove,
  };
}
