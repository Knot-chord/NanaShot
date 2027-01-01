// S1 拆解（god-file 拆解计划）：HDR 环境探测域——统一显示管线期望/就绪标志 +
// WebView2 HDR 能力探针。自 OverlayWindow.vue 纯搬移（零行为变化）·批B 范式：
// 装配层顶层解构同名 = 全部消费点/模板零改动。S7 事件注册随域迁：hdr-layer-
// ready/unavailable 监听 + hdrReadyWait 族（超时等待/失败上报）一并迁入本域
// （原顶层 onMounted 注册照搬——独立事件通道无顺序敏感）；snapshot-ready 的
// hdrExpected/等待启动仍由顶层经 return 的 startHdrReadyWait/clearHdrReadyWait
// 消费（该事件为会话级跨域编排留顶层）。
import { onMounted, onUnmounted, ref } from "vue";
import { subscribeWindowEvent } from "./windowEvents";

import { flog } from "../../flog";

export function useHdrProbe(ctx: {
  showToast: (msg: string, severity?: "info" | "error") => void;
}) {
  const { showToast } = ctx;
  /** 统一显示管线**期望**标志（2026-09-06 语义修正）：统一层开关开（后端随快照
   * 事件下发 hdrExpected，全环境含纯 SDR 桌面）期望 hdr_layer 承载显示。true 时
   * 前端隐藏 SDR 垫底 <img>（绝不降级——即使 hdr_layer 尚未 ready 也不退回垫底，
   * 而是等待/报错提示重试）。false = 统一层开关关闭，走 JPEG 垫底（兜底路径）。 */
  const hdrExpected = ref(false);
  /** hdr_layer **真正就绪**标志（2026-09-06 真实握手）：仅由后端 hdr-layer-ready
   * 事件置 true（swapchain+首帧渲染+ShowWindow 全部成功）；hdr-layer-unavailable
   * 事件/会话复位/等待超时置 false。所有 HDR 命令链（set_hdr_dim/hdr_result_place）
   * 门控于此——未 ready 时命令发给已退出线程无效，必须等真实建成。
   * ⚠ 与 hdrExpected 解耦：期望（HDR 环境）不代表已建成（线程可能崩溃）。 */
  const hdrLayerReady = ref(false);
  /** P3：后端是否处于 clip 呈现模式（ready 事件 payload）。true 时选区边框由原生绘制，
   * 前端 DOM 虚线框必须隐藏，否则两条框重影且相位不同。 */
  const hdrClipMode = ref(false);
  /** 0.1.17：原生独立亮框（含原生实时尺寸标签）是否可用（ready 事件 payload.reveal）。
   * true 时选区三种形状的尺寸标签全部由亮框小窗口原生绘制，前端不再渲染 DOM
   * `.size-label`（否则拖拽/缩放每帧更新全并集 WebView2，DWM 整窗重合成会回来）；
   * false（WinRT 分层/亮框创建失败的回退路径）时保留 DOM 标签。 */
  const hdrRevealAvailable = ref(false);
  /** 本次完成态是否走 HDR 放置路径（hdr_result_place 成功）：true 时隐藏
   * result-wrap <img>（透出 hdr_layer 前景），滚轮缩放/双击复位走
   * hdr_result_move 更新放置 rect。 */
  const hdrPlaceActive = ref(false);
  /** done 态 HDR 路径移动视图几何（视口 css，2026-10-06 延时根治）：由后端
   * 每帧渲染后 emit 的实际放置 rect 反算（hdr-result-rect）——标注捕获层
   * （AnnotateCanvas 纯 div）与后端纹理同帧绝对同步，根治前端即时 transform
   * 领先纹理的相位差（2.5 Canvas 退役后绿框已由 hdr_layer PS 描边同帧承载，
   * 本几何仅服务捕获层命中/指针映射对齐）。null=尚未移动过（resultStyle done
   * 分支回退即时基准位，与后端终位一致无跳变）。 */
  const hdrDoneGeom = ref<{
    left: number;
    top: number;
    width: number;
    height: number;
  } | null>(null);
  /** WebView2 HDR 能力探针（rec2100-pq getContext 支持度）——纯观测日志
   * （2026-09-04 原生 HDR 层路线后不再参与任何显示决策：PQ canvas 垫底与
   * 完成态 PQ 预览均已退役，真 HDR 由下层 hdr_layer.rs 直出） */
  let hdrCapable = false;
  /** 探针上下文创建成功（getContext 非空）——上下文与色彩空间只探一次，
   * 不随窗口状态变；dynamic-range 单独动态重查（见 evaluateHdr） */
  let probeCtxOk = false;
  /** 探针上下文实际色彩空间回读（getContextAttributes，标准 API） */
  let probeActualCs = "-";
  /** dynamic-range 媒体查询监听器（注销用） */
  let hdrMedia: MediaQueryList | null = null;

  /** 重评估 WebView2 canvas PQ 探针（**纯观测·非屏幕显示模式真源**）：dynamic-range
   * 跟随窗口 HDR 合成动态变化（2026-09-04 实机日志：导航自愈重建渲染进程后
   * dynamic-range 从 true 降为 false）——探针值不得缓存陈旧：boot 探一次、媒体查询
   * 变化时重探、snapshot-ready（窗口必已铺开）时再探。
   * ⚠ 单一真源（问题三 C5）：屏幕显示模式（is_hdr / SDR 白）的**权威真源是后端
   * monitors[].hdr**（源自后台轮询滞回缓存·见 core/sys/monitors.rs）；本 CSS
   * dynamic-range 探针只反映 WebView2 合成环境，**不参与任何显示/映射决策**——日志
   * 仅供诊断，勿据此判读屏幕 HDR 状态（lossy 摘要「false×24」误把副屏合法 SDR
   * 计为主屏抖动的教训）。 */
  function evaluateHdr(tag: string): boolean {
    const dynRange = window.matchMedia("(dynamic-range: high)").matches;
    hdrCapable = probeCtxOk && probeActualCs === "rec2100-pq" && dynRange;
    // 2026-09-04 原生 HDR 层路线：PQ canvas 垫底已退役（hdr_layer.rs 接管），
    // hdrCapable 仅作 WebView2 合成环境观测（**非屏幕显示模式真源**·后者以后端
    // monitors[].hdr 为准），不再决定垫底/映射。
    flog(
      `[hdrprobe][观测·非真源] WebView2 canvas PQ 探针(${tag})：dynamic-range=${dynRange} rec2100-pq合成=${hdrCapable}（屏幕显示模式以后端 monitors[].hdr 为准）`
    );
    return hdrCapable;
  }
  const onHdrMediaChange = () => evaluateHdr("media-change");

  onMounted(() => {
    // HDR 能力探针（2026-09-04 原生 HDR 层路线后纯观测）：rec2100-pq canvas
    // 支持度探测——前端 PQ canvas 路径已退役（真 HDR 由下层 hdr_layer.rs 直出），
    // 探针仅记录 WebView2 HDR 合成环境指纹（OS HDR 模式 + Chromium HDR 合成 +
    // experimental web platform flag）供实机观测，不参与任何显示决策。
    try {
      const probe = document.createElement("canvas");
      probe.width = 4;
      probe.height = 4;
      const pctx = probe.getContext("2d", { colorSpace: "rec2100-pq" }) as
        | (CanvasRenderingContext2D & { canvas: CanvasRenderingContext2D["canvas"] })
        | null;
      probeCtxOk = !!pctx;
      // 实际色彩空间标准读法：getContextAttributes()（Chromium 94+ 支持 colorSpace
      // 设置，较新版本回显）；旧读法 pctx.canvas.colorSpace 非标准属性——Edg/152
      // 下恒 undefined →「未知」→ 三重确认误败，HDR 预览全停（2026-09-04 实机）
      const attrs = pctx?.getContextAttributes();
      probeActualCs =
        attrs?.colorSpace ??
        (pctx
          ? (pctx.canvas as unknown as { colorSpace?: string }).colorSpace ?? "未知"
          : "-");
      // 环境指纹观测（原生 HDR 层路线后仅供诊断）：actualCs=未知 或
      // dynamic-range=false 时说明 WebView2 合成输出受限——原生 HDR 层绕开
      // WebView2 合成正是为此（实机验收 WebView2 canvas PQ 无改善）。
      const scr = window.screen;
      flog(
        `[hdrprobe] rec2100-pq=${probeCtxOk ? "支持" : "不支持"} 实际色彩空间=${probeActualCs} | ` +
          `colorDepth=${scr.colorDepth} pixelDepth=${scr.pixelDepth} ` +
          `inner=${window.innerWidth}x${window.innerHeight} dpr=${window.devicePixelRatio} | ` +
          `${navigator.userAgent}`
      );
      evaluateHdr("boot");
      // dynamic-range 变化监听（OS HDR 开关/窗口合成变化）：能力判定实时刷新
      hdrMedia = window.matchMedia("(dynamic-range: high)");
      hdrMedia.addEventListener("change", onHdrMediaChange);
    } catch (e) {
      hdrCapable = false;
      flog(`[overlay] HDR 探针异常: ${String(e)}`, "warn");
    }
  });
  onUnmounted(() => {
    hdrMedia?.removeEventListener("change", onHdrMediaChange);
  });

  // ---------- hdr_layer 真实握手（2026-09-06）·S7 随域迁 ----------
  // ready = 后端 swapchain+首帧渲染+ShowWindow 全部成功，HDR 层真正建成——
  // 此刻才置 hdrLayerReady=true（前端 HDR 命令链解锁）并取消等待超时。
  // unavailable = 初始化失败/渲染循环崩溃——hdrLayerReady 回 false，如实报错
  // （绝不降级 SDR）。两事件与 snapshot-ready 的 hdrExpected 解耦：期望
  // （HDR 环境）≠ 已建成（线程可能崩溃），前端不再盲目信任。
  // 同步订阅（唯一入口 windowEvents）：不存在"注册到一半被卸载"的竞态
  const subReady = subscribeWindowEvent<{ clip?: boolean; reveal?: boolean }>("hdr-layer-ready", (payload) => {
    hdrLayerReady.value = true;
    hdrClipMode.value = payload?.clip === true;
    hdrRevealAvailable.value = payload?.reveal === true;
    clearHdrReadyWait();
    flog(
      `[hdr-layer] ready：统一显示管线已建成（clip=${hdrClipMode.value}），前端解锁 HDR 命令链`,
    );
  });
  const subUnavailable = subscribeWindowEvent<string>("hdr-layer-unavailable", (payload) => {
    hdrLayerReady.value = false;
    hdrRevealAvailable.value = false;
    clearHdrReadyWait();
    flog(`[hdr-layer] ⚠ unavailable（${payload}）：不降级 SDR，提示重试`);
    notifyHdrLayerFailed(payload);
  });
  onUnmounted(() => {
    subReady.dispose();
    subUnavailable.dispose();
    clearHdrReadyWait();
  });

  /** hdr_layer ready 等待超时（2026-09-06 真实握手）：HDR 环境期望成立
   * （hdrExpected=true）后启动，超时未收到 hdr-layer-ready 视为初始化失败。
   * 预算 2500ms：覆盖 swapchain 创建+纹理上传+首帧渲染（实测 <300ms，留足余量；
   * 导航自愈/冷启动极端场景亦在预算内）。超时绝不降级 SDR（HDR 环境铁律），
   * 如实报错提示重试（再按热键 = 新会话重新 present 重建）。 */
  let hdrReadyTimer: number | undefined;
  const HDR_READY_TIMEOUT_MS = 2500;
  function startHdrReadyWait() {
    clearHdrReadyWait();
    hdrReadyTimer = window.setTimeout(() => {
      hdrReadyTimer = undefined;
      // 二次确认：超时窗口内可能已 ready 或会话已复位（hdrExpected 回 false）
      if (hdrExpected.value && !hdrLayerReady.value) {
        flog("[hdr-layer] ⚠ ready 等待超时（2500ms）：不降级 SDR，提示重试");
        notifyHdrLayerFailed("ready-timeout");
      }
    }, HDR_READY_TIMEOUT_MS);
  }
  function clearHdrReadyWait() {
    if (hdrReadyTimer !== undefined) {
      window.clearTimeout(hdrReadyTimer);
      hdrReadyTimer = undefined;
    }
  }
  /** hdr_layer 不可用统一上报（unavailable 事件 / ready 超时共用）：HDR 环境
   * 绝不降级 SDR——如实告知用户 + 提示重试（再按热键重新唤起 = 新会话重建
   * hdr_layer）。reason 透传后端归因（init:xxx / render-loop-crashed / timeout）。 */
  function notifyHdrLayerFailed(reason: string) {
    showToast("HDR 显示层初始化失败，请重新唤起重试", "error");
    flog(`[overlay] hdr_layer unavailable（${reason}）：不降级 SDR，等待重试`, "warn");
  }

  return {
    hdrExpected,
    hdrLayerReady,
    hdrClipMode,
    hdrRevealAvailable,
    hdrPlaceActive,
    hdrDoneGeom,
    evaluateHdr,
    startHdrReadyWait,
    clearHdrReadyWait,
  };
}
