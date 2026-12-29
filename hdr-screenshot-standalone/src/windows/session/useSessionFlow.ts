// S6 拆解（god-file 拆解计划）：会话流程域——确认触发/保存/复制/设置窗
// 打开/退出（#7 流程 + #8 流程 + #10 + #2 设置窗）。自 OverlayWindow.vue
// 原样搬迁（纯搬移零行为变化）·批B 范式：顶层解构同名 = 全部消费点/模板/
// 事件注册零改动。会话状态（confirmed/phase/confirming/busy）S7 归属定稿：
// 真源迁入本域（§3.2），早装配域（useSelection/useResultView/
// useHotkeys）经顶层懒绑定盒子消费（getter 首次求值在事件回调/渲染期）；顶层
// let 非响应式状态（stage4Dirty/displayGen/resultAnim/
// cachedSnapImg）经 getter/setter 盒子转发（S3/S4 既有范式）。S7 事件注册
// 随域迁：blur（失焦=退出）注册与反注册迁入本域（独立事件无顺序敏感）。
import { computed, nextTick, onMounted, onUnmounted, ref } from "vue";
import { MORPH_MS, MORPH_BEZIER } from "../../motion";
import type { ComputedRef, Ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { flog } from "../../flog";
import { confirmedOf, nextStage, phaseOf, stageLabel } from "./sessionMachine";
import type { SessionEvent, SessionPhase, SessionStage } from "./sessionMachine";
import { bumpSessionEpoch, sessionEpoch } from "./sessionEpoch";
import type { AnnoEl } from "../annotate/model";
import type { MonitorInfo } from "../env/useViewportGeom";
import { partialMappingAllowed } from "../annotate/useStage4";
import type {
  MappingChoice,
  InitialKind,
  ScreenResolve,
  ScreenOverride,
} from "../annotate/useStage4";
import type { PartialShapeArg } from "../annotate/usePartialMapping";
import type { TextDraft } from "../annotate/useTextAnnotate";
import type { SelShape } from "../capture/useSelection";
import type { DisplayPlan } from "../display/useDisplayPlan";

/** 确认过渡曲线：**后端 DComp 动画与前端的兜底 WAAPI 共用同一份
 *  `MORPH_BEZIER`（= motion/tokens.ts 的 EASING_POINTS.enter，D44 起统一）。 */

export interface UseSessionFlowCtx {
  /** env 域（useViewportGeom 产物）：css↔物理换算与窗口/屏几何 */
  scaleX: Ref<number>;
  scaleY: Ref<number>;
  winOrigin: { x: number; y: number };
  snapOrigin: { vx: number; vy: number };
  phys: { w: number; h: number };
  viewport: { w: number; h: number };
  focusMon: { x: number; y: number; w: number; h: number; valid: boolean };
  cursorMon: { x: number; y: number; w: number; h: number; valid: boolean };
  shrinkMon: { x: number; y: number; w: number; h: number; valid: boolean };
  monitors: Ref<MonitorInfo[]>;
  /** env 域（useHdrProbe 产物）：HDR 命令链门控与 done 态移动几何 */
  hdrLayerReady: Ref<boolean>;
  hdrPlaceActive: Ref<boolean>;
  hdrDoneGeom: Ref<{
    left: number;
    top: number;
    width: number;
    height: number;
  } | null>;
  /** 装配层状态（§3.2 留顶层）：捕获模式。会话状态（confirmed/phase/
   * confirming/busy）S7 归属定稿：真源迁入本域（下方声明） */
  captureMode: Ref<"region" | "window" | "fullscreen">;
  /** 选区域（useSelection 产物）：选区/窗口 hover + 几何与 HDR 同步 */
  sel: {
    x: number;
    y: number;
    w: number;
    h: number;
    active: boolean;
    shape: SelShape;
    freePts: { x: number; y: number }[];
  };
  selPhysRect: () => { x: number; y: number; w: number; h: number };
  freeCropPolyline: () => [number, number][];
  flushHdrDim: () => void;
  hdrRadius: (zoom: number) => number;
  resetFreeBounds: () => void;
  freeClosed: Ref<boolean>;
  freePathBuf: Ref<string>;
  /** 标注域（useAnnoCore/useTextAnnotate 产物） */
  annoPhys: { w: number; h: number };
  annoEls: Ref<AnnoEl[]>;
  resetAnno: () => void;
  textDraft: TextDraft;
  /** 结果视图域（useResultView 产物）：显示源仲裁 + 动画目标位 + 缩放平移 */
  resultWrapEl: Ref<HTMLElement | null>;
  resultImgEl: Ref<HTMLImageElement | null>;
  resultSrc: Ref<string>;
  resultZoom: Ref<number>;
  resultPan: Ref<{ x: number; y: number }>;
  commitResult: (src: string, gen: number) => void;
  preloadAndSetResultSrc: (url: string) => Promise<boolean>;
  resultTarget: () => { x: number; y: number; w: number; h: number };
  /** 阶段4 域（useStage4/usePartialMapping 产物 + 顶层编排函数） */
  mappingChoice: Ref<MappingChoice>;
  initialKind: Ref<InitialKind>;
  kindPath: Ref<string>;
  /** 消费端唯一真相（`useDisplayPlan` 产物）：保存/复制只读它的结论（R4）。 */
  displayPlan: Ref<DisplayPlan | null>;
  /** 跨屏逐屏映射（2026-10-25）：跨屏部分映射互斥态 + 覆盖口径。
   * D6（2026-12-13）：覆盖只有逐屏列表一种形态（单屏即长度 1），不再有整帧布尔。 */
  crossPartialActive: ComputedRef<boolean>;
  screenResolve: Ref<ScreenResolve[]>;
  perScreenMapping: Ref<Record<number, MappingChoice>>;
  setScreenResolve: (list: ScreenResolve[], preserve?: Record<number, MappingChoice>) => void;
  setScreenMapping: (num: number, choice: MappingChoice) => void;
  partialActive: Ref<boolean>;
  partialShapes: Ref<PartialShapeLike[]>;
  partialShapesArg: () => PartialShapeArg[];
  partialEnter: (preserveShapes?: boolean) => void;
  /** 重进标定 + 整表替换区域列表（三裁实机修正 v2：改回时把已提交区域按
   * 操作屏边界裁剪，他屏部分保留——会话层算好新表传入，原表入历史一次
   * 可撤销，annotate/usePartialMapping.enterReplaceAreas） */
  partialEnterReplaceAreas: (next: PartialShapeLike[]) => void;
  partialExit: () => void;
  resetStage4: () => void;
  /** D5（删除优先）：映射/视图变化的**唯一**渲染入口（OverlayWindow 提供：
   * 先按完整意图重算 plan，再按 plan.screens[].target 重烘合成）。
   * 会话层不再自行拼覆盖/视图去渲染——旧的双触发（reRenderPreview 直调 +
   * 紧随其后的自动切 SDR 预览）已删，避免同一动作两套触发（闪回 / 无变化 /
   * 只闪一下的根源）。 */
  renderByPlan: () => Promise<void>;
  stage4DirtyBox: { value: boolean };
  /** 装配层 let 状态盒子（getter/setter 转发·单一真源留顶层） */
  displayGenBox: { value: number };
  resultAnimBox: { value: Animation | null };
  /** 工具与提示（顶层函数/状态） */
  showToast: (msg: string, severity?: "info" | "error", code?: string) => void;
  regionApps: Ref<string[]>;
  invPanelOpen: Ref<boolean>;
}

/** 选区屏矩形（begin_region_capture 返回：并集坐标系物理矩形 + HDR 状态）。
 * hdr 字段为后端下发的选区屏 HDR 标志（当前显示链不消费：完成态统一走 SDR
 * 成品图，真 HDR 体验保留在唤起态的原生 HDR 层）。 */
type RegionMon = { x: number; y: number; w: number; h: number; hdr?: boolean };

/** 部分映射区域结构类型（与 annotate/usePartialMapping PartialShape 逐字段
 * 一致，结构类型互相兼容） */
type PartialShapeLike = {
  op: "add" | "sub";
  kind: "rect" | "ellipse" | "poly";
  x: number;
  y: number;
  w: number;
  h: number;
  pts: { x: number; y: number }[];
};

/** 窗口重抓几何结果（window_capture_confirm 返回）：PNG 成品图（圆角透明、
 * 无光标）经 window_capture_take_png 二进制取回（两阶段：几何 + 暂存 PNG，
 * 免 base64/JSON/同步解码——与全屏 crop_region_png 同口径，2026-08-31）；
 * 矩形为裁剪所用窗口帧（并集物理像素） */
type WindowCaptureGeom = {
  x: number;
  y: number;
  w: number;
  h: number;
};

export function useSessionFlow(ctx: UseSessionFlowCtx) {
  const {
    scaleX, scaleY, winOrigin, snapOrigin, phys, viewport,
    focusMon, cursorMon, shrinkMon, monitors,
    hdrLayerReady, hdrPlaceActive, hdrDoneGeom,
    captureMode,
    sel, selPhysRect, freeCropPolyline,
    flushHdrDim, hdrRadius, resetFreeBounds, freeClosed, freePathBuf,
    annoPhys, annoEls, resetAnno, textDraft,
    resultWrapEl, resultSrc, resultZoom, resultPan,
    commitResult, preloadAndSetResultSrc, resultTarget,
    mappingChoice, initialKind, kindPath, displayPlan,
    partialActive, partialShapes, partialShapesArg,
    crossPartialActive, screenResolve, perScreenMapping, setScreenResolve,
    setScreenMapping,
    partialEnter, partialEnterReplaceAreas, partialExit, resetStage4, renderByPlan,
    stage4DirtyBox,
    displayGenBox, resultAnimBox,
    showToast, regionApps, invPanelOpen,
  } = ctx;

  /** 会话状态（S7 状态归属定稿·§3.2；**2026-12-09 第 3 步：阶段成为唯一真源**）：
   * `stage` 是唯一的可写状态，`phase / confirmed / confirming` 全部由它派生——三个
   * 旧布尔量只剩"读视图"的角色，任何模块都不能再直接写它们（写 = 走 `enterStage`）。
   * `busy` 属于操作按钮防重入，与会话阶段正交，保持独立 ref。 */
  const stage = ref<SessionStage>("ready");
  const phase = computed<SessionPhase>(() => phaseOf(stage.value));
  const confirmed = computed(() => confirmedOf(stage.value));
  /** 部分映射可用（B2 唯一判定源）：工具栏 disabled 与事件守卫同读它。 */
  const partialModeAllowed = computed(() => partialMappingAllowed(captureMode.value));
  /** 确认在途（= 阶段处于 capturing，含窗口重抓期）：派生，不再手工置位 */
  const confirming = computed(() => stage.value === "capturing");
  /** 阶段进入序号：每次 `enterStage` 自增。在途链凭它判断"自己是否仍持有会话"——
   * 比"看阶段"更严格（消掉 ABA：取消后同一时隙内立刻重新确认，旧链的号已过期）。 */
  /** 吊销在途链的认领号（不改阶段）：复位/收口/切模式时让尚未到检查点的异步链立刻失效 */
  function revokeClaims(): void {
    bumpSessionEpoch();
  }

  /** 事件 → 表 → 目标阶段（表的**驱动点**，迁移动词都走这里）。表里没有 → 忽略并留痕。
   *  **不跑任何副作用**：调用方紧接着在同一个函数里显式执行自己的效果——没有注册、
   *  没有 enter/exit 回调、没有隐式控制流（2026-12-09 用户当面提醒后的定稿）。
   *  **不自增认领号**：链自己的推进（capturing → placing → marking）必须保住自己的号，
   *  失效只由 `revokeClaims`（外部接管）或新的 `beginCapture`（新链）触发。 */

  /** 事件 → 表 → 目标阶段（表的**驱动点**，迁移动词都走这里）。表里没有 → 忽略并留痕。
   *  **不跑任何副作用**：调用方紧接着在同一个函数里显式执行自己的效果——没有注册、
   *  没有 enter/exit 回调、没有隐式控制流（2026-12-09 用户当面提醒后的定稿）。 */
  function transition(event: SessionEvent): boolean {
    const from = stage.value;
    const next = nextStage(from, event);
    if (!next) {
      flog(`[machine] 忽略 ${event.type}（stage=${stageLabel(from)}）`);
      return false;
    }
    if (next !== from) {
      flog(`[machine] ${event.type}：${stageLabel(from)} → ${stageLabel(next)}`);
      stage.value = next;
    }
    return true;
  }

  /** 开启一条确认链：吊销旧号 → 查表（confirm）→ 进 capturing → 返回本链号。
   *  许可与迁移在同一处完成（表是唯一判定源），返回 null = 当前阶段不允许确认。 */
  function beginCapture(): number | null {
    const claim = bumpSessionEpoch();
    const next = nextStage(stage.value, { type: "confirm" });
    if (!next) {
      flog(`[machine] 忽略 confirm（stage=${stageLabel(stage.value)}）`);
      return null;
    }
    flog(`[machine] confirm：${stageLabel(stage.value)} → ${stageLabel(next)}（认领 #${claim}）`);
    stage.value = next;
    return claim;
  }
  /** 收缩动画是否真的在跑（place 往返完成、第一帧 hdr_result_move 已发出）。
   *  根因（2026-12-07 实机）：工具栏按 phase==='placing' 入场，而 placing 在
   *  hdr_result_place 往返（全屏裁剪+上传 37ms+）之前就置位——全屏时工具栏
   *  先演完 320ms 入场，图才开始缩，看着"先是工具栏冒出来、然后图才动"。
   *  以本标志入场，工具栏与成品图同帧起步。 */
  const morphing = ref(false);
  /** 保存/复制进行中（操作按钮禁用防重入） */
  const busy = ref(false);

  /** 设置入口防抖截止时刻（ms）：仅挡同一次双击的第二下 */
  let settingsOpeningUntil = 0;

  /** 打开设置窗口（⚙ 入口）：后端 open_settings 命令（config 预创建窗口常驻复用、
   * hide/show 呈现，不退出会话）。
   * 失焦豁免改查询式（2026-09-02 设置重写）：本窗口失焦时 onBlur 向后端查询
   * 设置窗可见性（时间戳豁免覆盖不了 WebView2 冷启动 >3s——「进设置即退出」根因） */
  function openSettings() {
    // 防抖（2026-10-29 修正）：曾为 2s 硬门锁，理由是旧实现「打开即销毁重建」——
    // 连点会并发销毁初始化中的窗口导致 label 泄漏。该实现早已退役（现为 config
    // 预创建窗常驻复用、永不销毁），后端另有 SETTINGS_OPENING AtomicBool 重入
    // 互斥（present 进行中的重复调用直接忽略）。2s 硬锁的真实后果：关掉设置窗
    // 想立刻重开时点击被整段吞掉 → 用户「连点几次才生效」（2026-10-29 反馈，
    // 日志实证：关窗后 1.5s 的点击全部无痕迹）。现只保留 250ms 防同一次双击。
    if (settingsOpeningUntil > Date.now()) {
      flog("[settings] 设置入口连点（250ms 内），忽略本次");
      return;
    }
    settingsOpeningUntil = Date.now() + 250;
    flog("[settings] 顶部功能条设置入口点击（不退出会话）");
    // 时间戳双保险：首次创建设置窗 WebView2 冷启动可达 3-8s，期间 overlay
    // 合法失焦不得误退出；查询式豁免（onBlur settings_visible + 后端打开中
    // 标志）为第二道防线（2026-09-03 用户反馈「开个设置，截图界面没了」）
    armBlurExempt(8000);
    void invoke("open_settings").catch((e) =>
      flog(`[topbar] 打开设置失败: ${String(e)}`, "error")
    );
  }

  /** blur 退出豁免截止时间（ms 时间戳）：以下操作期间本窗口有意短暂失焦，不得误触
   * 发失焦退出——①窗口模式重抓隐藏期 + 焦点恢复缝隙 ②文字输入焦点切换/输入法（IME）
   * 窗口。设置窗口打开场景不走时间戳（查询式豁免，见 onBlur——时间戳覆盖不了
   * WebView2 冷启动 >3s）。时间戳过期自动失效（异常路径不会永久关闭失焦退出，
   * 防漏豁免卡死会话）。 */
  let blurExemptUntil = 0;
  function armBlurExempt(ms: number) {
    blurExemptUntil = Math.max(blurExemptUntil, Date.now() + ms);
  }

  /** sel-toolbar ✓（点⑦：与选取确认勾叉一致，不新增冗余功能键）：确认选区
   * 进完成态。✗ 走 cancelToAwake（返回唤醒层重选，非退出；Esc/右键才退出）。 */
  function onSelToolbarConfirm() {
    void confirmSelection();
  }


  /** 当前会话阶段（**唯一真源**：`stage`；迁移期多余的 deriveStage 已删除）。 */
  function currentStage(): SessionStage {
    return stage.value;
  }

  /** 确认链存活判定：**回到 ready（取消/切模式复位）或收口** = 本链已被会话接管，
   * 必须退场、不再落确认态；同时比对**进入序号**——取消后同一时隙内立刻重新确认
   * 时，旧链凭号过期即退场（ABA 不存在了，不再靠"看阶段"猜身份）。 */
  function chainAlive(claim: number): boolean {
    const st = currentStage();
    if (claim !== sessionEpoch() || st === "ready" || st === "closing") {
      flog(`[machine] 确认链作废（stage=${stageLabel(st)}，认领号过期=${claim !== sessionEpoch()}）`);
      return false;
    }
    return true;
  }


  /** 确认许可（纯判定，不改状态）：表里没有 confirm → 拒绝并留痕。
   * **只有 ready 能发起确认**——在途（capturing/placing）与完成态（marking）一律
   * 忽略，两个点击 / 两条异步链不会都通过。 */
  function confirmPermitted(): boolean {
    const st = currentStage();
    if (nextStage(st, { type: "confirm" })) return true;
    flog(`[machine] 忽略 confirm（stage=${stageLabel(st)}）`);
    return false;
  }

  /** Enter = 确认（2026-12-09 用户要求：框选后直接回车，省一次挪鼠标点 ✓）。
   *  **按当前捕获模式派发到同一条确认入口**，不是键盘专属的第二条确认路径：
   *  - 窗口模式必须显式带 "window"——否则 confirmSelection 会按 hover 几何当区域
   *    裁剪，丢掉「点击瞬间重抓窗口帧」；
   *  - 全屏模式没有手选框，等价于点顶栏「全屏」；
   *  - 其余（rect/ellipse/free）= 确认当前选区。
   *  在途/完成态的重复回车由状态表的 confirm 闸门直接忽略，这里不重复判条件。 */
  async function confirmKey() {
    if (captureMode.value === "window") {
      // D41：后端按光标解析目标窗口；无窗口由后端返回 None（无副作用）
      await confirmSelection("window");
      return;
    }
    if (captureMode.value === "fullscreen") {
      await enterFullscreenAuto();
      return;
    }
    if (!sel.active) {
      flog("[key] Enter：尚未框选，忽略");
      return;
    }
    await confirmSelection();
  }

  /** 全屏模式自动完成（顶部功能条点「全屏」/快照事件 mode=fullscreen 分支）：
   * 选区=**功能条所在屏**（用户裁定：全屏=截取当前工具栏所在屏幕——2026-08-31
   * 单窗口化后功能条内嵌 overlay、贴顶居中于唤起时焦点屏，故语义 = focusMon；
   * 焦点屏无效回退光标屏 → 虚拟桌面全范围。走统一完成态流程（上报 shape="fullscreen"）。
   * 窗口此刻=并集，屏 css 坐标 = (屏物理 - 快照原点)/scale。 */
  async function enterFullscreenAuto() {
    // 许可先于几何：非 ready 时不得改写 sel（完成态/过渡中的 sel 仍被结果视图消费）
    if (!confirmPermitted()) return;
    const m = focusMon.valid
      ? focusMon
      : cursorMon.valid
        ? cursorMon
        : { x: snapOrigin.vx, y: snapOrigin.vy, w: phys.w, h: phys.h };
    sel.x = (m.x - snapOrigin.vx) / scaleX.value;
    sel.y = (m.y - snapOrigin.vy) / scaleY.value;
    sel.w = m.w / scaleX.value;
    sel.h = m.h / scaleY.value;
    sel.active = true;
    sel.shape = "rect";
    await confirmSelection("fullscreen");
  }

  /** 确认后直接退出（设置项 confirmDirectExit=true）：
   * 复用与标记界面「保存」相同的默认链路——region_resolve 决定内容类型、
   * 按默认意图（HDR 内容全映射 / 纯 SDR 不映射、默认视图）拉一次 display plan，
   * 然后无标注 save_capture → dismiss。保存成功才退出；失败回退进入标记界面。
   * 返回 true = 本确认链已收口（成功或会话被外部接管）；false = 回退标记流程。 */
  async function directSaveAndExit(
    claim: number,
    shapeForBackend: "rect" | "ellipse" | "free" | "window" | "fullscreen" | undefined,
    prebuilt: string | undefined
  ): Promise<boolean> {
    const r = selPhysRect();
    const shapeArg = shapeForBackend ?? sel.shape;
    try {
      await invoke<RegionMon>("begin_region_capture", { ...r, shape: shapeArg });
    } catch (e) {
      flog(`[save] 直接退出：选区确认失败（继续按当前选区默认保存）: ${String(e)}`, "warn");
    }
    if (!chainAlive(claim)) return true;
    let plan: DisplayPlan | null = null;
    try {
      const res = await invoke<{ kind: string; path: string; screens?: ScreenResolve[] }>(
        "region_resolve",
        { x: r.x, y: r.y, w: r.w, h: r.h }
      );
      if (!chainAlive(claim)) return true;
      const contentHdr = res.kind !== "pureSdr" && res.kind !== "";
      const tier = (k: string): "all" | "none" => (k === "pureSdr" ? "none" : "all");
      const screens = res.screens ?? [];
      // 与标记界面默认初始化一致：HDR 屏默认全映射、纯 SDR 屏不映射；
      // 单屏不传逐屏意图（避免逐屏表覆盖全局档），跨屏才逐屏传。
      const screenMapping: Array<[number, number, "all" | "none"]> =
        screens.length > 1
          ? screens
              .filter((s) => s.hdr)
              .map(
                (s) =>
                  [s.mon_x, s.mon_y, tier(s.kind)] as [number, number, "all" | "none"]
              )
          : [];
      plan = await invoke<DisplayPlan>("hdr_display_plan", {
        contentHdr,
        view: null,
        mapping: tier(res.kind),
        screenMapping,
        region: [r.x, r.y, r.x + r.w, r.y + r.h],
        landing: focusMon.valid
          ? [focusMon.x, focusMon.y, focusMon.x + focusMon.w, focusMon.y + focusMon.h]
          : null,
        finalHdr: null,
      });
      flog(
        `[save] 直接退出：默认 plan 就绪（kind=${res.kind} mapping=${tier(res.kind)} 屏=${screens.length}）`
      );
    } catch (e) {
      flog(`[save] 直接退出：默认 plan 决议失败（后端按内容识别兜底）: ${String(e)}`, "warn");
    }
    if (!chainAlive(claim)) return true;
    try {
      const saved = await invoke<{
        png: string;
        jxr: string;
        tiff: string;
        region_apps: string[];
      }>("save_capture", {
        ...capturePayload(),
        mode: captureMode.value,
        annoEls: [],
        plan: planArgOf(plan),
      });
      if (!chainAlive(claim)) return true;
      const fmts = ["PNG", "JXR", "TIFF"]
        .filter((_, i) => [saved.png, saved.jxr, saved.tiff][i])
        .join(" + ");
      flog(`[save] 确认后直接退出：默认保存成功（${fmts}）→ 关闭会话`);
      if (prebuilt) URL.revokeObjectURL(prebuilt);
      await dismiss();
      return true;
    } catch (e) {
      flog(`[save] 确认后直接退出：默认保存失败 → 回退进入标记界面: ${String(e)}`, "error", {
        source: "overlay",
        code: "save.capture.failed",
      });
      showToast("默认保存失败，已进入标记界面", "error", "save.capture.failed");
      return false;
    }
  }

  /** 确认 = 会话**唯一确认入口**（选区 ✓ / 窗口点击 / 全屏自动 全走这里）。
   *
   * 许可由状态表判定（只有 ready 能发起 confirm），且在**任何 await 之前**认领
   * （confirming → capturing）：重复点击/双击的第二条链会看到 capturing 被表拒绝。
   * 旧实现是两条链各自先判 confirmed——窗口重抓链与完成链可以同时在途，后到者
   * 覆盖前者的暂存帧/完成态，正是「点一下卡一下、只剩模糊+工具栏」那类现象的入口。
   *
   * 窗口模式重抓（原 confirmWindow，2026-12-08 并回本链）：学习 ShareX/Snipaste/
   * Win11——按**点击瞬间**的窗口边界抓屏，不用唤起旧快照（窗口在 hover→点击间
   * 移动后按旧快照裁剪会错位露出背景缝隙，用户反馈「窗口截图还有缝隙」）。
   * **总是重抓**（窗口移动/内容变化都按点击瞬间最新帧），重抓失败才回退唤起快照
   * 裁剪。主路径 = 后端 WGC 窗口捕获（CreateForWindow 抓窗口自身 DWM 纹理）——
   * 不含自家窗口，**无需隐藏 overlay 内容/等渲染帧**（原 shrinkHiding 链路退役）；
   * 失败时后端回退原始帧裁剪（会话期间 overlay 恒可见不变量保持）。
   * 无需失焦豁免：全程不隐藏不抢焦点，blur 不会误触发。 */
  async function confirmSelection(
    shapeForBackend?: "rect" | "ellipse" | "free" | "window" | "fullscreen"
  ) {
    // 开启确认链：查表（confirm）决定能否进 capturing，并领取本链的认领号；
    // 链内每个 await 之后凭号自检（外部接管即退场）
    const claim = beginCapture();
    if (claim === null) return;
    try {
      // 确认后行为模式（设置页「选择确认后」）：默认 false = 进入标记界面；
      // true = 按当前默认保存设置直接保存并退出。读取失败按默认（进入标记）。
      let directExit = false;
      try {
        const cfg = await invoke<{ confirmDirectExit?: boolean }>("get_settings");
        directExit = cfg?.confirmDirectExit === true;
      } catch (e) {
        flog(`[save] 读取确认后模式设置失败（按默认进入标记界面）: ${String(e)}`, "warn");
      }
      if (!chainAlive(claim)) return;
      // 窗口模式：点击瞬间重抓（并回本链的第一步；此时已认领，不会两条重抓互踩
      // WINDOW_FRAME_TAKE 暂存帧）
      let prebuilt: string | undefined;
      if (shapeForBackend === "window") {
        // D41：前端不再持有 hover 几何——目标窗口由后端按点击瞬间光标解析并重抓帧。
        let shot: WindowCaptureGeom | null = null;
        try {
          shot = await invoke<WindowCaptureGeom | null>("window_capture_confirm");
        } catch (err) {
          flog(`[overlay] 窗口确认失败: ${String(err)}`, "warn");
        }
        if (!shot || shot.w <= 0 || shot.h <= 0) {
          flog("[overlay] 窗口模式确认：后端无目标窗口（点击空桌面/无可见窗），忽略");
          return;
        }
        // 后端返回点击瞬间窗口帧几何：选区装入 sel（完成态起点/标注坐标空间复用）
        sel.x = (shot.x - winOrigin.x) / scaleX.value;
        sel.y = (shot.y - winOrigin.y) / scaleY.value;
        sel.w = shot.w / scaleX.value;
        sel.h = shot.h / scaleY.value;
        sel.active = true;
        sel.shape = "rect";
        // 两阶段第二步：取回二进制 PNG → Blob URL（取回失败可观测降级）
        try {
          const buf = await invoke<ArrayBuffer>("window_capture_take_png");
          if (buf instanceof ArrayBuffer && buf.byteLength > 0) {
            prebuilt = URL.createObjectURL(new Blob([buf], { type: "image/png" }));
          }
        } catch (err) {
          flog(`[overlay] 窗口成品图取回失败: ${String(err)}`, "warn");
        }
      }
      // 认领期间被取消/切模式/失焦 → 本链已被会话接管，退场（不落确认态）
      if (!chainAlive(claim)) return;
      if (directExit) {
        // 确认后直接退出：按默认设置保存并关闭，不进入标记界面。
        // 保存失败时返回 false 并继续走下方现有标记流程（保留成品图，不丢截图）。
        const handled = await directSaveAndExit(claim, shapeForBackend, prebuilt);
        if (handled) return;
      }
      // 阶段4 会话覆盖复位（新确认 = 新截图 = 重新决议）：在途预览/异步决议作废，
      // 处理方式回初始（region_resolve 返回后按第2/3/4层决议初始化选中项）。
      // 重确认保留裁定（2026-11-08 判据3）：resetStage4 清空前先取逐屏快照，
      // 新选区**未覆盖**的屏沿用原模式（被覆盖屏仍按新内容判定初始化）。
      const prevModes = { ...perScreenMapping.value };
      resetStage4();
      const r = selPhysRect();
      // 标注坐标空间基准：成品图物理尺寸（PNG 精修解码后以实际尺寸精修）
      annoPhys.w = r.w;
      annoPhys.h = r.h;
      // 阶段4 初始处理方式（新方案 10.x 4.1）：确认即拉第2/3/4层决议，完成
      // 动画期间异步返回不阻塞；返回后初始化单选选中项（PureSdr → 全不映射，
      // 其余 → 全映射，强制类型不选=走判定）。
      // H1（2026-12-15 用户裁定）：窗口模式同样走 region_resolve（内容来源 =
      // 窗口/其所在屏），plan 由同一来源建立；不再有窗口模式跳过决议的分叉。
      // 默认/可用视图只由 plan 按落点屏支持集给出（06 §1/§2），前端不在这里
      // 推导或写视图——用户显式选择只经 viewIntent 传给后端 plan。
      void invoke<{ kind: string; path: string; screens?: ScreenResolve[] }>("region_resolve", {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
      })
        .then((res) => {
          // 竞态保护：完成动画期间用户已改处理方式/强制类型 → 决议不再覆盖
          // 用户选择（initialKind/kindPath 仅展示用，缺失无副作用）
          if (stage4DirtyBox.value) return;
          // 跨屏逐屏决议（2026-10-25）：填充逐屏列表 + 按各屏 content 初始化
          // 选择（pureSdr→全不映射，其余→全映射）。D6（2026-12-13）：单屏即
          // 长度 1，工具栏/覆盖不再按 isCrossScreen 分叉两条链。
          // prevModes（2026-11-08 判据3）：新选区未覆盖屏保留确认前原模式。
          setScreenResolve(res.screens ?? [], prevModes);
          initialKind.value = res.kind as typeof initialKind.value;
          kindPath.value = res.path;
          mappingChoice.value = res.kind === "pureSdr" ? "no-map" : "map-all";
          // v9.0 双管线绝无细分（kind 二值 hdr/pureSdr，曲线唯一）：决议 HDR
          // → 处理方式「全映射」；决议 pureSdr → 「全不映射」。D6 起不再另存
          // 整帧强制映射布尔——plan 的逐屏 mapping 由 mappingChoice 意图驱动。
          // 决议后统一按 plan 重渲染：确认链 crop 在决议前投的图可能与决议不符
          // （黑名单 pureSdr / 判定 HDR 两向）；D5 唯一入口 renderByPlan（首次
          // 确认时 plan 尚未建立 → 入口内先建 plan 再渲染）。
          void renderByPlan();
          flog(`[stage4] 初始处理方式：${res.kind}（${res.path}）`);
        })
        .catch((e) => {
          flog(`[stage4] region_resolve 失败（保持默认全映射）: ${e}`);
        });
      // 收缩目标：begin_region_capture 返回选区中心所在屏物理矩形（窗口模式同
      // 路径）。显示模式/可用性不从这里推导（唯一来源 = plan 的落点屏支持集）。
      // 返回值 = 选区中心所在屏物理矩形：完成态收缩目标与成品图中心基准
      // （用户反馈：唤起时焦点屏 ≠ 操作屏，收缩到焦点屏把选区甩出窗口外）。
      // 判定失败（空矩形）→ 回退焦点屏/并集，不阻断确认（可观测降级）
      const mon = await invoke<RegionMon>("begin_region_capture", {
        ...r,
        shape: shapeForBackend ?? sel.shape,
      }).catch((e) => {
        flog(`[overlay] 选区确认失败（回退焦点屏/并集）: ${String(e)}`, "error");
        return null;
      });
      if (mon && mon.w > 0 && mon.h > 0) {
        shrinkMon.x = mon.x;
        shrinkMon.y = mon.y;
        shrinkMon.w = mon.w;
        shrinkMon.h = mon.h;
        shrinkMon.valid = true;
      } else {
        shrinkMon.valid = false;
      }
      // 自由形状轨迹提前（PNG 精修与 HDR 放置共用同口径：并集物理坐标）。
      // 2026-10-05 k5 单源化：不再传原始轨迹让后端自行 simplify+细分——改传
      // 前端唯一几何源（freeSimpPhys 控制点 → Catmull-Rom 8 点/段细分折线），
      // 与绿框曲线/亮区点列同源，后端零几何算法（绿框-裁剪错位根治）。
      const freePts = freeCropPolyline();
      // HDR 放置路径判定（裁定 4，阶段 2；2026-09-21 全环境统一：压暗/虚化/预览
      // 效果与格式无关，去掉 focusMonIsHdr 门控——纯 SDR 桌面 hdr_layer 同样就绪）：
      // 统一显示层就绪 → hdr_layer 显示选区 FP16 成品图居中、背景压暗模糊；否则
      // （层开关关/初始化失败）前端 <img> 兜底。
      // 窗口模式门控已退役（2.5）：窗口重抓帧恒暂存 raw scRGB FP16 →
      // hdrLayerReady 即恒走 hdr_layer（唯一渲染路·无 <img> 兜底）。
      const hdrPath = hdrLayerReady.value;
      flog(
        `[hdrplace] 完成态路径判定: hdrPath=${hdrPath}` +
          ` (hdrLayerReady=${hdrLayerReady.value}` +
          ` shape=${shapeForBackend ?? sel.shape} sel=${r.x},${r.y} ${r.w}x${r.h})`
      );
      if (hdrPath) hdrPlaceActive.value = true;
      // 完成态先切换（result-wrap 挂载），动画与直绘图有宿主——PNG 精修（后台
      // 线程生成）与动画（前端）并行，确认到反馈的空白期归零：**确认即反馈**
      // （2026-08-31，原神「先反馈后精修」流式思想迁移——任意形状确认卡的
      // 感知根治）。
      // 完成态切换 = 阶段迁移（enterStage 是唯一写入口：confirmed/phase 都是它的读视图）
      // 统一逻辑（所有截屏模式）：确认的同一刻进入 placing —— 底部工具栏开始
      // 入场，同时成品图从选区原位过渡到目标尺寸；动画结束再转 marking。
      // 全屏模式只是"选区=整屏"，同一条路自然表现为整屏缩到合适大小。
      transition({ type: "capture.done" });
      await nextTick();
      // 显示路径统一 SDR（r8 删 boost 链）：快照直绘垫底（选区内容立即
      // 可见，零编码）+ 后台 PNG 精修（后端已按屏 HDR 状态 tonemap：内容识别 +
      // INV/PureSdr）。HDR 屏上 DWM 按 SDR 白点合成显示（SDR 预览），SDR 屏
      // 显示映射后图——两屏同一源、预览与导出一致，无屏相关提亮（r6 boost
      // 烘焙在正确 tonemap 之上再放大导致过曝，已退役）。
      // 已就绪源先显示（窗口模式两阶段重抓在本链开头已完成）：预解码
      // 完成才替换——decode 期间直绘保持，无空白顿感（全屏大 PNG 尤其明显）
      if (prebuilt) {
        const ok = await preloadAndSetResultSrc(prebuilt);
        if (!ok) {
          flog("[overlay] 窗口成品图解码失败，保持快照直绘", "warn");
        }
      }
      // 解码期间可能被取消/切模式（会话已回 ready）→ 不再起过渡动画
      if (!chainAlive(claim)) return;
      // 完成态过渡 = WAAPI 显式 from/to 关键帧（确定性动画）：起点=编辑态几何
      // （成品图在选区位置），终点=resultTarget()。动画期 fill:forwards 保留
      // 终值，onfinish 才切 done（resultStyle 终值与动画终点一致，无跳变）。
      // 见 resultAnim 声明的旧方案根因注释（rAF×2 起点帧依赖 → 概率错位）。
      // HDR 路径（阶段 2）：hdr_layer 直接放置目标位（第一阶段无缩放动画），
      // 前端跳过 WAAPI 过渡，直接 done。
      // 打点：动画目标位与屏判定状态观测（用户反馈：动画最终位置不对）——
      // shrinkMon/focusMon 任一判定失败都会让目标位回退/偏移，此处留痕
      // 世代令牌（问题②根因2）：捕获本次完成动画世代，rAF 每帧 / then / onfinish
      // 各自自检——动画中切模式（resetToEdit 递增会话代际）后旧链失效，不再
      // 重发模糊/覆盖 done。
      const gen = sessionEpoch();
      if (hdrPath) {
        // 完成态过渡（问题④/⑥）：清编辑态选区 hole 必须**先放成品图后清**——
        // 先清 hole 会在 Dim 生效到成品图纹理就位之间选区闪暗（FP16 裁剪+上传
        // 37ms+，实机日志实证「确认后闪一下」·2026-10-20 根治）；先放图则 hole
        // 亮区被成品图纹理原位盖住，清 hole 零视觉差异。清 hole 与切
        // Annotate(mix=0) 同在 place 完成后执行（见 .then），动画首帧前必已清——
        // 残留 hole（亮框）会在纹理缩小时从四周露出的风险依旧覆盖。
        const t = resultTarget();
        const tx = Math.round(t.x * scaleX.value + winOrigin.x);
        const ty = Math.round(t.y * scaleY.value + winOrigin.y);
        const tw = Math.max(1, Math.round(t.w * scaleX.value));
        const th = Math.max(1, Math.round(t.h * scaleY.value));
        flog(
          `[hdrplace] HDR 路径：选区原位 (${r.x},${r.y} ${r.w}x${r.h}) → 目标位 ${tx},${ty} ${tw}x${th}`
        );
        // D15：入场动画期 DOM 跟随——起点 = 选区原位（后端首帧 result.rect）；
        // 随后 hdr-result-rect 每拍反算 hdrDoneGeom（free 绿框与图片同帧移动）。
        hdrDoneGeom.value = {
          left: (r.x - winOrigin.x) / scaleX.value,
          top: (r.y - winOrigin.y) / scaleY.value,
          width: r.w / scaleX.value,
          height: r.h / scaleY.value,
        };
        // 阶段 2 完成态动画（2026-09-06）：hdr_result_place 先放**选区原位**
        // （成品图 1:1 盖选区，编辑态→完成态无跳变），随后按 rAF 时间基准逐帧
        // 插值 hdr_result_move 缩放到目标位（Snipaste 同款；hdr_layer 放置 rect
        // 更新天然支持缩放——uv 随 rect 归一化，rect 变化 = 整体缩放非裁切）。
        // tgt_* = 最终目标 rect（收缩/缩放后）：跨域提亮判域基准（内容最终
        // 显示在 HDR 屏；选区原位可能在 SDR 副屏——2026-09-07 判域修正）。
        // 节奏：rAF 驱动（帧率 = 刷新率，发送背压由 hdr_result_move 的在途往返
        // 决定），不设固定节拍；相位与 SDR 对齐：动画结束才 done。
        // 2.1b 放置命令条件分派：窗口模式走 hdr_window_place（读 WINDOW_FRAME_TAKE
        // 暂存帧·只需窗口原点 x/y），选区模式走 hdr_result_place（现裁剪选区·带
        // w/h/shape/freePts）。两路 .then（rAF 收缩动画）/.catch（回退 <img>）收尾
        // 完全一致 → 共享同一 Promise 链。placePromise 显式标注 Promise<unknown>
        // 规避两命令返回类型（void/bool）联合导致的 .then() 类型报错。
        const placeCommon = {
          placeX: r.x,
          placeY: r.y,
          placeW: Math.max(1, r.w),
          placeH: Math.max(1, r.h),
          tgtX: tx,
          tgtY: ty,
          tgtW: tw,
          tgtH: th,
          radius: hdrRadius(1), // 原位 1:1 放置：缩放动画阶段 radius 逐帧跟随 rect
        };
        const placePromise: Promise<unknown> =
          shapeForBackend === "window"
            ? invoke<boolean>("hdr_window_place", {
                x: r.x,
                y: r.y,
                ...placeCommon,
              })
            : invoke("hdr_result_place", {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
                shape: sel.shape,
                freePts,
                gen,
                ...placeCommon,
              });
        void placePromise
          .then(async () => {
            if (gen !== sessionEpoch()) return; // 世代令牌：place 往返期间已切模式 → 放弃收尾
            // 放图完成后清 hole（Stage(Annotate) 本身亦含 hole=None，此处幂等保险
            // 防 Stage 处理晚到）——先放图后清 hole：放图期间画面保持编辑态
            // Awake+hole（选区亮），清 hole 零闪（见 hdrPath 分支注释）
            if (hdrLayerReady.value)
              void invoke("set_hdr_dim", { hole: null, gen }).catch(() => {});
            // D8：放置成功后**立即按 plan 渲染一次**（首帧不能靠切映射才出现）。
            void renderByPlan();
            flog("[hdrplace] 已发 Result（原位），切 Annotate(blur_mix=0) 起点，开始过渡动画");
            // ③ 过渡动画起点：切 Annotate 但 blur_mix=0（清晰压暗，与 Awake hole=None
            // 逐字节同画面，无缝）——随后由后端按同一曲线逐拍把模糊推到 1，
            // 实现「随移动逐渐模糊」（旧实现末帧才一次性转模糊 = 突现）。
            if (hdrLayerReady.value)
              void invoke("hdr_stage_annotate", { mix: 0, gen }).catch(() => {});
            // ③ D10（动画归后端）：**几何（平移 + 等比缩放）由 hdr_layer 的 DComp
            // 动画对象驱动**——起点 = 选区原位（place 已按 1:1 放好）、终点 = 已完成
            // 放置矩形（与 place 同源），曲线/时长与动效令牌同源。本进程只发这一条
            // 指令并等收口：不再逐帧 rAF 插值、不再用 sel.w/sel.h 决定图片尺寸
            // （旧的逐拍 hdr_result_move 几何链与 resultStyle placing 几何均已删除）。
            // 起步要求 surface 就绪：place 已 resolve、stage_annotate 在同一 FIFO
            // 上先处理；后端若仍报未就绪会回 false —— 此时直接进完成态，
            // **不用选区矩形近似**。
            morphing.value = true;
            const animDone = await invoke<boolean>("hdr_place_animation", {
              fromX: r.x,
              fromY: r.y,
              fromW: Math.max(1, r.w),
              fromH: Math.max(1, r.h),
              toX: tx,
              toY: ty,
              toW: tw,
              toH: th,
              durationMs: MORPH_MS,
              bezier: [...MORPH_BEZIER],
              radius: placeCommon.radius,
              gen,
            }).catch((e) => {
              flog(
                `[hdrplace] ✗ hdr_place_animation 调用失败（直接进完成态）: ${String(e)}`,
                "warn"
              );
              return false;
            });
            if (gen !== sessionEpoch()) return;
            morphing.value = false;
            if (!animDone) {
              flog(
                "[hdrplace] 后端过渡动画未起步（surface 未就绪/无层）→ 直接进完成态",
                "warn"
              );
            } else {
              flog(`[hdrplace] 后端过渡动画完成 → 目标位 ${tx},${ty} ${tw}x${th}`);
            }
            // ③ 末帧 settle：后端已把 blur_mix 推到 1，此处 hdr_stage_annotate()
            // （mix 不传→None→1）作幂等收尾保证（重算模糊链得同一帧、无闪烁），
            // 并兜底动画未起步的场景。
            if (hdrLayerReady.value)
              void invoke("hdr_stage_annotate", { gen })
                .then(() =>
                  flog("[hdrplace] HDR 路径：动画末帧 settle（blur_mix=1 全模糊）")
                )
                .catch((e) => flog(`[hdrplace] ✗ hdr_stage_annotate 失败: ${e}`));
            transition({ type: "anim.done" });
          })
          .catch((e) => {
            flog(`[overlay] HDR 成品图放置失败，回退 <img> 显示: ${String(e)}`, "warn");
            flog(`[hdrplace] ✗ hdr_result_place 失败（回退 <img>）: ${e}`);
            hdrPlaceActive.value = false;
            // 放置失败无纹理：仍需收尾背景（place_impl 已不再切 Annotate），否则
            // 停留 Awake+均匀压暗。回退 <img> 直接进完成态，故补一次 Annotate。
            if (hdrLayerReady.value) void invoke("hdr_stage_annotate", { gen }).catch(() => {});
            transition({ type: "anim.done" });
          });
      } else {
        // 前端 <img> 路径（窗口模式 NLS_HDR_WINDOW 门控关 / hdr_layer 未就绪兜底）：**不在
        // 确认瞬间切 Annotate**（那会立即 hole=None + 全屏压暗模糊，亮区/虚化瞬跳，
        // 只有成品图在动——用户反馈问题④/⑥）。改为：WAAPI 缩小动画期每帧读 <img>
        // 已渲染几何（getBoundingClientRect = 唯一真值，零漂移）→ 换算并集物理矩形
        // → set_hdr_dim(hole)，使 hdr_layer 亮区精确跟随收缩的成品图/描边（stage 仍
        // Awake，hole 生效）；动画结束（onfinish）再 hdr_stage_annotate 一次性转全屏
        // 压暗模糊（收缩→定格→虚化，消除中途瞬跳）。hdr_layer 未建时全部 no-op
        // （既有门控）。
        const el = resultWrapEl.value;
        if (el) {
          const ox = (winOrigin.x - snapOrigin.vx) / scaleX.value;
          const oy = (winOrigin.y - snapOrigin.vy) / scaleY.value;
          const from = {
            left: `${sel.x - ox}px`,
            top: `${sel.y - oy}px`,
            width: `${sel.w}px`,
            height: `${sel.h}px`,
          };
          const t = resultTarget();
          const to = {
            left: `${t.x}px`,
            top: `${t.y}px`,
            width: `${t.w}px`,
            height: `${t.h}px`,
          };
          flog(
            `[overlay] 动画 from=(${sel.x - ox},${sel.y - oy},${sel.w},${sel.h}) → ` +
              `to=(${t.x.toFixed(1)},${t.y.toFixed(1)},${t.w.toFixed(1)},${t.h.toFixed(1)}) ` +
              `shrinkMon=${shrinkMon.valid} focusMon=${focusMon.valid} 视口=${viewport.w}x${viewport.h}`
          );
          morphing.value = true; // 工具条与成品图同帧起步（SDR/<img> 路径）
          // 兜底路径（后端无 HDR 层可用 = 没有可动画的 visual）：成品图在 WebView
          // 里，只能用 WAAPI 显式 from/to 关键帧；曲线与后端共用同一份 MORPH_BEZIER。
          resultAnimBox.value = el.animate([from, to], {
            duration: MORPH_MS,
            easing: `cubic-bezier(${MORPH_BEZIER.join(", ")})`,
            fill: "forwards",
          });
          // 亮区跟随（问题④）：动画期每帧把 <img> 已渲染矩形换算并集物理坐标送 hole，
          // 亮区与成品图/描边同步收缩；resultAnim 置空（onfinish）即停（单一停止口径）。
          if (hdrLayerReady.value) {
            const trackHole = () => {
              if (!resultAnimBox.value) return;
              const host = resultWrapEl.value;
              if (host) {
                const b = host.getBoundingClientRect();
                void invoke("set_hdr_dim", {
                  hole: {
                    x: Math.round(winOrigin.x + b.left * scaleX.value),
                    y: Math.round(winOrigin.y + b.top * scaleY.value),
                    width: Math.max(1, Math.round(b.width * scaleX.value)),
                    height: Math.max(1, Math.round(b.height * scaleY.value)),
                  },
                  gen,
                }).catch(() => {});
              }
              requestAnimationFrame(trackHole);
            };
            requestAnimationFrame(trackHole);
          }
          resultAnimBox.value.onfinish = () => {
            morphing.value = false;
            // 世代令牌（问题②）：陈旧动画结束不覆盖新状态——先返回，勿动 resultAnim
            // （新完成动画可能已接管该句柄）。正常无 reset 时 gen===sessionEpoch() 照常。
            if (gen !== sessionEpoch()) return;
            resultAnimBox.value = null;
            transition({ type: "anim.done" });
            // 收缩到位后一次性转虚化（问题⑥：消除确认瞬间的压暗/模糊瞬跳）
            if (hdrLayerReady.value) {
              void invoke("hdr_stage_annotate", { gen })
                .then(() =>
                  flog("[hdrplace] SDR 路径：动画结束切 Annotate（背景压暗模糊+清洞）")
                )
                .catch((e) => flog(`[hdrplace] ✗ hdr_stage_annotate 失败: ${e}`));
            }
          };
        } else {
          // 极端情况（模板未挂载）：直接进完成态，跳过过渡（不阻塞流程）——亮区/虚化
          // 仍需收尾（否则停留 Awake+hole），故补一次 hdr_stage_annotate。
          if (hdrLayerReady.value) void invoke("hdr_stage_annotate", { gen }).catch(() => {});
          transition({ type: "anim.done" });
        }
      }
      // 区域/全屏：后台无损 PNG 精修（快照直绘版的同源帧升级，内容一致无跳变）
      // ——原始帧（FP16 线性 scRGB）无损裁剪，替代快照 JPEG（有损；用户要求：
      // 放大缩小时刻保证清晰）。invoke 失败回退快照 canvas 裁剪（可观测降级）。
      // HDR 路径下照跑：resultSrc 供标注马赛克采样/保存共用（<img> 仅显示隐藏）。
      if (shapeForBackend !== "window") {
        // 完成态统一走 SDR 成品图（标注态需稳定 WYSIWYG 对齐的 DOM img）；真
        // HDR 体验保留在唤起态的原生 HDR 层（hdr_layer.rs D3D11 HDR10，POC 两轮
        // 验收）。WebView2 canvas PQ 路径（探针全过但窗口合成输出仍 SDR
        // 观感，实机验收「无任何改善」）已退役。
        let result: string | ArrayBuffer | null = null;
        result = await invoke<ArrayBuffer | string | null>("crop_region_png", {
          x: r.x,
          y: r.y,
          w: r.w,
          h: r.h,
          shape: sel.shape,
          freePts,
        }).catch((e) => {
          flog(`[overlay] 原始帧无损裁剪失败，回退快照 canvas 裁剪: ${String(e)}`, "warn");
          return null;
        });
        // 裁剪期间可能被取消/切模式（会话已回 ready）→ 丢弃这张成品图
        if (!chainAlive(claim)) return;
        if (result instanceof ArrayBuffer && result.byteLength > 0) {
          // 后端二进制 PNG（tauri::ipc::Response raw body）：Blob URL 直接喂 <img>
          // ——浏览器零拷贝解码，跳过 base64（+33% 体积 + JSON 序列化 + 同步解码）
          result = URL.createObjectURL(new Blob([result], { type: "image/png" }));
        } else if (typeof result !== "string") {
          result = null;
        }
        if (result) {
          // 单显示管线：成品图只认后端 PNG；解码失败如实留痕（无 JPEG 快照回退）
          const ok = await preloadAndSetResultSrc(result);
          if (!ok) flog("[overlay] 成品图解码失败（无回退管线）", "warn");
        } else {
          flog("[overlay] 成品图生成失败（无回退管线）", "warn");
        }
      }
      // 全链路无图（直绘/PNG/回退全失败）：回滚确认态可重试（对齐旧语义）
      if (!resultSrc.value) {
        flog("[overlay] 成品图裁剪失败（快照缺失或解码异常），已记录选区，请重试", "warn");
        resultAnimBox.value?.cancel();
        resultAnimBox.value = null;
        revokeClaims(); // 本链到此结束：吊销自己的号
        transition({ type: "capture.fail" });
        if (captureMode.value === "window") {
          void invoke("window_hover_resume").catch(() => {});
        }
        return;
      }
      // 完成态**不收缩窗口**（2026-08-31 定稿）：窗口常驻并集全屏。蒙版/虚化
      // 已整体移除（阶段 1）——阶段 2 分屏回归：SDR 屏限区 SVG 遮罩、HDR 屏走
      // hdr_layer 内容衰减（set_dim），副屏保持清晰快照零跳变——
      // 历史「收缩让出副屏」让副屏从压暗快照跳变真实桌面（用户反馈：确认时
      // 闪一下是闪副屏的画面），且对齐 Snipaste/Win11 全屏定格语义。
      // 单窗口化（2026-08-31）：功能条为 overlay 内嵌层，z-index 恒在最顶，
      // 无跨窗口 z 序竞争——「跨屏截图后工具栏消失」的架构性根源已消除
    } finally {
      // 链结束仍停在 capturing = 中途放弃（无悬停窗口/解绑等）→ 回到唤醒态。
      // 正常路径此时已在 placing/marking（阶段已由 enterStage 迁移），不再回落。
      if (stage.value === "capturing") {
        revokeClaims();
        transition({ type: "capture.fail" });
        // D41：窗口确认失败/无目标 → 恢复后端 hover 监听（悬挂态复位）
        if (captureMode.value === "window") {
          void invoke("window_hover_resume").catch(() => {});
        }
      }
    }
  }

  /** 退出截图会话（Esc / 右键 / 失焦）：功能条与 overlay 一起隐藏（统一出口
   * dismiss_session）。去钩子化（2026-08-31，Snipaste 取消语义）：右键与失焦由
   * 页面事件直收（overlay 是可激活窗口），不再使用全局鼠标钩（旧方案会话期吞
   * 所有右键 + 低级钩子静默卸载/死锁风险——用户反馈「右键 100% 鼠标失灵」的根源）。 */
  /** 会话收口幂等：一次会话只允许收口一次。
   *  根因（2026-12-06 日志）：取消路径会从「✕ 显式取消」和「失焦 /blur」两处
   *  各自调用 dismiss，后端 `dismiss_session` 被调用两次（日志里成对出现），
   *  窗口被重复停靠。收口是会话级终态，重复调用应当被忽略而不是重复执行。 */
  let sessionEnded = false;
  async function dismiss() {
    if (sessionEnded) {
      flog("[session] dismiss 已在收口中，忽略重复调用");
      return;
    }
    sessionEnded = true;
    // 收口 = 进入 closing（表里的 `exit` 终态）：在途确认链凭号过期自行退场
    revokeClaims();
    transition({ type: "exit" });
    flog("[session] dismiss 退出会话");
    await invoke("dismiss_session").catch((e) => {
      // 收口失败不重置标志：会话已结束，重试应来自下一次会话而非本次
      flog(`[overlay] 退出会话失败: ${String(e)}`, "error");
    });
  }
  /** 新会话开始：重置收口幂等标志 + 阶段回唤醒态（由 overlay-session-reset 调用）。 */
  function resetSessionEnded() {
    sessionEnded = false;
    revokeClaims();
    // 会话边界（不是状态迁移，表里没有对应事件）：唤醒前阶段归位 ready
    if (stage.value !== "ready") {
      flog(`[machine] 会话边界：${stageLabel(stage.value)} → ready`);
      stage.value = "ready";
    }
  }

  /** ✕ 取消（用户裁定 2026-09-19，五层界面取消语义·计划①-4 补入1）：返回唤醒层
   * ——清选区/完成态回全屏压暗，可重新框选（**非**退出会话）。已在唤醒层（未框选、
   * 未确认）则无处可退 → 退出会话（✕ 在底层等价 Esc）。与 Esc / 右键严格区分：
   * Esc / 右键 = 永远直接退出整个会话（「整个不要了」）；✕ = 「撤销当前层回到重选」。
   * 滚动层 overlay 隐藏无 ✕ 可点，取消只走 Esc（=退出），故后端滚动收尾路径不变。 */
  async function cancelToAwake() {
    // 状态机许可判定：表里没有的组合直接忽略（例如重复取消/收尾中）
    const st = currentStage();
    const next = nextStage(st, { type: "cancel" });
    if (!next) {
      flog(`[machine] 忽略 cancel（stage=${stageLabel(st)}）`);
      return;
    }
    // 许可通过：阶段真正迁移由 resetToEdit 收尾的 transition(cancel) 做（同一条日志，
    // 不在这里再打一遍——否则一次取消两条"cancel：marking → ready"）
    if (!sel.active && !confirmed.value && phase.value !== "done") {
      flog("[session] ✕ 取消：已在唤醒层（无选区/完成态）→ 退出会话");
      void dismiss();
      return;
    }
    flog("[session] ✕ 取消：返回唤醒层（清选区/完成态，可重新框选）");
    await resetToEdit();
    showToast("好~ 那就先不截了，要重新选吗？");
  }

  /** 失焦 = 退出（Snipaste 语义：其他程序窗口被激活即取消截图）。任务栏带点击穿透：
   * 点任务栏会让焦点落到下层窗口 → blur → 退出，与用户预期一致（穿透区不再吞点击）。
   * 查询式豁免（2026-09-02 设置重写）：设置窗打开期间本窗口合法失焦——向后端
   * 查询设置窗可见性（时间戳覆盖不了 WebView2 冷启动，见 openSettings） */
  function onBlur() {
    flog(
      `[blur] 失焦触发 exempt=${Date.now() < blurExemptUntil} textDraft=${textDraft.visible}`
    );
    if (Date.now() < blurExemptUntil) return;
    if (textDraft.visible) return; // 文字输入中：焦点可能短暂落到输入法窗口，不退出
    void invoke<boolean>("settings_visible")
      .then((visible) => {
        flog(`[blur] settings_visible=${visible} → ${visible ? "豁免（会话保持）" : "退出会话"}`);
        if (!visible) void dismiss();
      })
      .catch(() => void dismiss()); // 查询失败按最坏情况收口（不卡会话）
  }

  /** 右键 = 退出（Snipaste 取消语义；页面 contextmenu 直收，去钩子化）。文字输入中忽略
   * 右键（保留 textarea 右键菜单：粘贴等编辑操作）。始终 preventDefault 屏蔽默认菜单。 */
  function onContextMenu(e: MouseEvent) {
    e.preventDefault();
    if (textDraft.visible) return;
    void dismiss();
  }

  /** 完成态 → 编辑态（完成态下切换形状/模式时调用）：清除完成态（虚化/成品
   * 图）+ 清空选区。对齐 Win11：切形状/模式 = 重新开始截图——用户反馈：确认后
   * 切形状应退回「杠启动界面」状态以新形状重新选择；此前窗口保持缩小+模糊、
   * 点击模糊区无响应（完成态点击被忽略），状态机卡死。窗口常驻并集（完成态
   * 不收缩），无需几何操作，直接切回编辑态。 */
  /** 复位在途锁（2026-12-09）：完成态撤销是**状态迁移**，同一时刻只允许一条。
   *  典型重复来源：顶部下拉一次点击同时下发 shape 与 mode 两条广播，两条都要求
   *  "回到唤醒态"——第二条必须被吸收，否则两次淡出/两次 hdr_edit_reset 互相踩。 */
  let resetInFlight = false;
  async function resetToEdit(shape?: SelShape): Promise<void> {
    if (resetInFlight) {
      flog(`[session] resetToEdit 在途（shape=${shape ?? "不变"}），忽略重复调用`);
      return;
    }
    resetInFlight = true;
    try {
      await resetToEditInner(shape);
    } finally {
      // 异常也必须释放：否则会话永久卡在"复位中"，切模式/取消全部静默失效
      resetInFlight = false;
    }
  }
  /** 复位实际动作（**只允许经 resetToEdit 进入**，保证同一时刻只有一条在途） */
  async function resetToEditInner(shape?: SelShape) {
  morphing.value = false; // 切回编辑：收缩动画已结束/作废，标志必须回落
    // 放弃在途确认：吊销认领号（不改阶段——下面还要按"当前是否 marking"决定淡出），
    // 在途确认链到下一个检查点凭号过期自行退场
    revokeClaims();
    if (shape) sel.shape = shape;
    // 完成态 → 编辑态复位（问题②底层根治，两条根因一并处理）：
    // 根因1（确定性）：hdr_edit_reset 旧门控 hdrPlaceActive——但 window/SDR 路径切
    //   Annotate 模糊时并不设该 flag（仅 HDR 路径设，见 confirmSelection），致 SDR
    //   路径切模式永不复位、虚化残留。改为 hdrLayerReady 即发（Annotate 可来自任一
    //   路径，只要层就绪就 Reset 回 Awake）；hdrPlaceActive 仍复位（控 <img> v-show）。
    // 根因2（竞态）：旧实现是前端 rAF 时间基准链（旧代码只 cancel SDR 的
    //   resultAnim）→ 动画中切模式，reset 后 pending 末帧重发 hdr_stage_annotate
    //   重新模糊 + phase=done 覆盖编辑态。D10 起后端动画不再回调前端：复位递增
    //   会话代际让等待方自检失效，后端以 Reset 代际作废在途动画（place_anim 清空、
    //   DComp 动画对象随下一次起步被替换，成品图内容已隐藏）——不存在续帧。
    const gen = sessionEpoch();
    // 取消/重选时的虚化淡出（docs/04 S4 另一半）：完成态背景是全模糊（mix=1），
    // 直接 hdr_edit_reset 会硬切回清晰。这里用**同一条 mix 通道**把 1→0 推回去
    // （与确认时的 mix 渐显同机制，不引入第二套），再复位。
    if (hdrLayerReady.value && phase.value === "done") {
      await new Promise<void>((resolve) => {
        const t0 = performance.now();
        const DUR = 160;
        const step = (now: number) => {
          const p = Math.min(1, (now - t0) / DUR);
          const mix = (1 - p) * (1 - p); // ease-out 反向：1 → 0
          void invoke("hdr_stage_annotate", { mix, gen }).catch(() => {});
          if (p < 1) requestAnimationFrame(step);
          else resolve();
        };
        requestAnimationFrame(step);
      });
    }
    if (hdrLayerReady.value) {
      void invoke("hdr_edit_reset", { gen }).catch(() => {});
    }
    hdrPlaceActive.value = false;
    // 旧链的会话代际已在上面被新号取代，帧自检失效
    hdrDoneGeom.value = null; // done 态移动视图几何复位（2026-10-06 延时根治：回编辑态即失效）
    // 取消进行中的 WAAPI 过渡动画（SDR 路径；防残留覆盖编辑态样式）
    if (resultAnimBox.value) {
      resultAnimBox.value.cancel();
      resultAnimBox.value = null;
    }
    // 阶段回到唤醒态：cancel 事件（✕ / 底部取消 / 切模式 / 切形状共用这一条路径）
    transition({ type: "cancel" });
    commitResult("", ++displayGenBox.value);
    // 阶段4 复位（重选 = 新截图重新决议：在途预览/异步决议作废、部分映射
    // 全清、预留旧源释放——旧源已被 setResultSrc("") 换下，此处按不同源 revoke）
    resetStage4();
    // 完成态缩放复位（下次确认从 100% 开始）
    resultZoom.value = 1;
    resultPan.value = { x: 0, y: 0 };
    // 清空标注（切回编辑态 = 丢弃本次标注，对齐 Snipaste 重选语义）
    resetAnno();
    textDraft.visible = false;
    annoPhys.w = 0;
    annoPhys.h = 0;
    // 清空选区与轨迹（新形状全新开始，不做边界盒转换——用户裁定）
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

  // 部分映射「取消」用（E5 裁定 2026-11-02）：记录进入 partial 前的处理方式，
  // 取消时原样退回。仅「非 partial → partial」真实切入时刷新；partial 完成后
  // 再点 partial（重进标定）不把 "partial" 记成退回目标。
  let prevChoiceBeforePartial: "map-all" | "no-map" = "map-all";

  // 跨屏进入 partial 前的整组逐屏快照（2026-11-07 跨屏部分映射合并；2026-11-08
  // 判据2 + 二次裁定进入时刻语义）：①子工具栏「取消」跨屏整组回退；②「完成」后
  // finalizePartialCoverage 把**未被任何已提交区域波及**的 partial 屏回退到本快照
  // 模式。**每次真实进入标定画布（含完成后重进）都用操作前逐屏态刷新**——回退
  // 目标 = 进入那一刻的模式，「改到其他再改回来」不沿用更早旧样；全退/cancel/收口
  // 时清空；null = 无待回退快照（收口回退兜底全映射）。
  let prevScreensSnapshotBeforePartial: Record<number, MappingChoice> | null = null;

  /** 处理方式切换（主工具栏 [全映射▾] 下拉，定稿 10.2）：单选互斥。切入部分
   * 映射 → 记录原预览源（首次）/恢复原预览源（完成后再进——所见即标定原图）、
   * 子工具栏展开 + 选择期视觉；切出 → 区域作废、恢复原预览源；改映射方式 =
   * 图片内容重新映射（定稿 10.4「除非用户改映射方式」）→ renderByPlan 按 plan 重渲
   * SDR 预览。D6（2026-12-13）：不再有整帧“强制映射”布尔状态——用户选择即
   * mappingChoice，由 plan 的逐屏 mapping 吸收后以逐屏列表下发。
   */
  function onMappingChange(c: "map-all" | "no-map" | "partial") {
    // B2 守卫：窗口模式不可进入部分映射（即使菜单项被强点/移除 disabled）。
    if (c === "partial" && !partialModeAllowed.value) {
      flog("[stage4] 部分映射请求被拒（窗口模式不可用）");
      return;
    }
    // partial 完成后 mappingChoice 仍为 partial：再点「部分映射」= 重新进入标定
    if (c !== "partial" && c === mappingChoice.value) return;
    const wasPartial = partialActive.value || partialShapes.value.length > 0;
    // 真实切入 partial（非重进）时记住退回目标，供「取消」原样退回
    if (c === "partial" && mappingChoice.value !== "partial") {
      prevChoiceBeforePartial = mappingChoice.value === "no-map" ? "no-map" : "map-all";
    }
    mappingChoice.value = c;
    stage4DirtyBox.value = true;
    if (c === "partial") {
      // 切入部分映射：记录/恢复原预览源、子工具栏展开 + 选择期视觉（partial.enter）。
      // 定稿 10.3「部分映射 = 全不映射（默认底）+ 框选区域改走映射」——plan 对该屏
      // 给出的 target 即 raw（全不映射底），框选视觉在直通底上压暗/挖洞；
      // 框选区映射由 plan 的逐屏 mapping=partial → screens 项 `{mapped:true,partial:true}`
      // 承载，完成时 renderComposite 读取。
      partialEnter();
      // D5（删除优先）：渲染触发归一——不再自拼覆盖，唯一入口按 plan 重渲染。
      void renderByPlan();
    } else if (wasPartial) {
      // 切出部分映射：区域作废、清视觉/折叠子工具栏，恢复原预览源与视图
      // （partial.exit）；改映射方式 = 内容重新映射（定稿 10.4）→ 唯一入口重渲
      partialExit();
      void renderByPlan();
    } else {
      // map-all ↔ no-map 互切：内容按新覆盖重新映射（非部分映射切出）
      void renderByPlan();
    }
    flog(`[stage4] 处理方式切换 → ${c}`);
  }

  /** 取消部分映射（E5 裁定 2026-11-02）：子工具栏「取消」按钮 → 退出部分映射
   * 模式（放弃本次框选，partialShapes 随 partialExit 作废），退回进入 partial 前
   * 的处理方式并恢复进入前底图/视图。只退出部分映射，不关整窗、不用快捷键。 */
  function onPartialCancel() {
    if (!partialActive.value && partialShapes.value.length === 0) return;
    // 跨屏：按进入 partial 前整组逐屏快照回退（多屏可能一并置 partial，需整组退回），
    // 再退出标定画布、按退回后的逐屏覆盖重渲。
    const snap =
      screenResolve.value.length >= 2 ? prevScreensSnapshotBeforePartial : null;
    if (snap) {
      for (const s of screenResolve.value) {
        const c = snap[s.num];
        if (c !== undefined) setScreenMapping(s.num, c);
      }
      prevScreensSnapshotBeforePartial = null;
      partialExit();
      // D5（删除优先）：渲染触发归一——按退回后的逐屏意图由唯一入口重渲。
      void renderByPlan();
      flog(`[stage4] 取消跨屏部分映射 → 整组回退逐屏快照`);
      return;
    }
    onMappingChange(prevChoiceBeforePartial);
    flog(`[stage4] 取消部分映射 → 退回「${prevChoiceBeforePartial}」`);
  }

  /** 跨屏逐屏处理方式切换（屏幕1/屏幕2 三态下拉，2026-11-07 逐屏合并）：落实三条
   * 转移规则（波及 = 显示屏维：选区物理矩形 ∩ 该 HDR 屏，与 screenResolve 里的 HDR
   * 屏天然等价；**不看**内容源屏/落屏/用户先点哪块）——
   * 1. 目标 = 全映射/全不映射 → 只改操作屏；
   * 2. 目标 = 部分映射 → 所有被波及 HDR 屏中已 partial 不动、非 partial（含操作屏）一并置 partial
   *    （选择期全 partial 仅工具栏态；点「完成」后由 finalizePartialCoverage 按区域
   *    实际波及收口，2026-11-08 判据2）；
   * 3. 从 partial 改到其他 → 只改操作屏，其他屏保持。
   * 进/出标定画布以「是否有 HDR 屏 partial」的**跃迁**驱动 partialEnter/Exit；
   * 完成后（非选择期）再点 partial **恒强制重进标定**（对齐单屏 onMappingChange
   * 「再点部分映射 = 重新进入标定」，2026-11-08 用户裁定：旧「画布态不变不重复
   * enter」挡住重进 = 未波及/已波及屏想再选 partial 点了没反应）。重进标定保留/
   * 重置已提交共享区域按**三次裁定**（2026-11-08）：
   * · 原本就 partial 再点、或未波及屏新加入（二裁）→ partialEnter(true) **保留**
   *   已波及屏先前提交的共享区域，用户只补框；
   * · 操作屏自己「改走其他映射再改回来」（三裁：before[num] 非 partial 且被已
   *   提交 add 区域波及）→ 已提交区域**按操作屏边界裁剪**（实机修正 v2 终版
   *   2026-11-09：操作屏上的部分重置掉，其他屏上的部分保留不变——跨屏区域
   *   裁到屏边界而非整删/整留两态；专属区域裁空=整删→单屏波及自然全重置）；
   * · **选择期**某 partial 屏改走其他映射（且仍有其他 partial 屏）→ 该屏上的
   *   已提交选区即时按同口径裁剪取消（2026-11-09 用户裁定「只留下还在部分
   *   映射模式的选区」，同走 cropAreasOutMon）——非 partial 屏区域后端 carve
   *   门控本就不生效，移除后点击它不再选中/拖动，空白单击取消选中恢复有效。
   * 进入时刻以操作前逐屏态记回退基线（「改到其他再改回来 → 以改回来时状态为
   * 基线，不恢复更早旧样」）。 */
  function onScreenMappingChange(num: number, choice: MappingChoice) {
    // B2 守卫：跨屏窗口模式同样不可进入部分映射。
    if (choice === "partial" && !partialModeAllowed.value) {
      flog("[stage4] 部分映射请求被拒（窗口模式不可用）");
      return;
    }
    const before = { ...perScreenMapping.value };
    const wasPartial = screenResolve.value.some(
      (s) => s.hdr && before[s.num] === "partial"
    );
    if (choice === "partial") {
      // 规则2：所有被波及 HDR 屏中非 partial 的一并置 partial（含操作屏），已 partial 不动
      for (const s of screenResolve.value) {
        if (s.hdr && before[s.num] !== "partial") setScreenMapping(s.num, "partial");
      }
    } else {
      // 规则1/3：目标全映射/全不映射 → 只改操作屏（从 partial 改回也只改操作屏，其他屏保持）
      setScreenMapping(num, choice);
    }
    stage4DirtyBox.value = true;
    const nowPartial = screenResolve.value.some(
      (s) => s.hdr && perScreenMapping.value[s.num] === "partial"
    );
    // 重进标定（2026-11-08 裁定）：目标 partial 且当前不在选择期——覆盖跃迁
    // （false→true）与完成后对 partial 屏再点（true→true，旧实现落入「保持」
    // 分支 = 点了没反应）；选择期内（partialActive）点击不重进（否则中断正在
    // 框选的新区域）。
    const enterCanvas = choice === "partial" && nowPartial && !partialActive.value;
    if (enterCanvas) {
      // 进入时刻记整组回退基线（供「取消」整组回退与完成收口未波及屏回退）：
      // 每次真实进入都用操作前逐屏态刷新——改到其他再改回来时，基线 = 改回来
      // 那一刻的模式，不沿用更早旧样；首次进入 before 即进入前原始态，波及
      // 同步语义不变。
      prevScreensSnapshotBeforePartial = before;
      // 子工具栏展开 + 选择期视觉。保留/重置已提交共享区域（三次裁定
      // 实机修正 v2 终版 2026-11-09）：操作屏自己改走其他映射再改回来（置位前
      // before[num] 非 partial，且被已提交 add 区域波及）→ 已提交区域**按操作屏
      // 边界裁剪**（cropReturnedScreenAreas：操作屏部分重置，未动屏/跨屏区域的
      // 他屏部分保留不变；旧整表清空误删他屏、后一版跨屏整留又挡住重置，
      // 均为用户实机否决）；未波及屏新加入或原本就 partial 再点 → **保留**
      // （partialEnter(true)，二裁）。选择期底图恒 pureSdr 直通
      // （记忆 6bcde262），真正映射只在点「完成」时发生。
      const resetByReturn = before[num] !== "partial" && committedAreasTouchMon(num);
      if (resetByReturn) cropAreasOutMon(num);
      else partialEnter(true);
      flog(
        resetByReturn
          ? `[stage4] 重进标定：屏幕${num} 改走其他映射再改回 → 已提交区域按操作屏边界裁剪（剩 ${partialShapes.value.length} 个）`
          : `[stage4] 重进标定：保留已提交共享区域（${partialShapes.value.length} 个）`
      );
      // D5（删除优先）：标定底图由 plan 的逐屏 target 给出（partial 屏 → raw 底）。
      void renderByPlan();
    } else if (wasPartial && !nowPartial) {
      // 跃迁退出：最后一个 partial 屏也改了 → 清快照、区域作废/折叠子工具栏、按新逐屏覆盖重渲
      prevScreensSnapshotBeforePartial = null;
      partialExit();
      void renderByPlan();
    } else if (nowPartial) {
      // 选择期内部分屏改走其他映射（本屏前 partial 后非 partial，且仍有其他
      // partial 屏）→ 该屏上的已提交选区**即时取消**（2026-11-09 用户裁定：按
      // 该屏边界裁剪，跨屏区域只留还在 partial 屏上的部分；专属该屏裁空=整删）
      if (partialActive.value && before[num] === "partial" && perScreenMapping.value[num] !== "partial") {
        cropAreasOutMon(num);
      }
      // 选择期内改屏（partialActive）或模式不改仅重选非 partial 目标 → 画布态不
      // 重复 enter/exit。改了映射即由唯一入口按 plan 重渲（partial 屏 target=raw 底）。
      void renderByPlan();
    } else {
      // 前后都无 partial：纯 map-all/no-map 逐屏切换 → 内容按新逐屏覆盖重新映射
      void renderByPlan();
    }
    flog(`[stage4] 屏幕${num} 处理方式 → ${choice}（波及同步后 HDR partial=${nowPartial ? "有" : "无"}）`);
  }

  /** 区域绝对包围盒（相对选区原点物理坐标 → 并集绝对物理矩形）：rect/ellipse
   * 的 x/y/w/h 即包围盒（与 renderPartialVisual 同语义），poly 取点列范围。 */
  function shapeAbsBox(
    s: { kind: string; x: number; y: number; w: number; h: number; pts: { x: number; y: number }[] },
    r0: { x: number; y: number }
  ) {
    let bx = s.x, by = s.y, bw = s.w, bh = s.h;
    if (s.kind === "poly" && s.pts.length) {
      const xs = s.pts.map((p) => p.x), ys = s.pts.map((p) => p.y);
      bx = Math.min(...xs); by = Math.min(...ys);
      bw = Math.max(...xs) - bx; bh = Math.max(...ys) - by;
    }
    return { x: r0.x + bx, y: r0.y + by, x2: r0.x + bx + bw, y2: r0.y + by + bh };
  }
  type AbsBox = ReturnType<typeof shapeAbsBox>;
  /** 严格相交（仅边界接触不算） */
  function boxesTouch(a: AbsBox, b: AbsBox) {
    return a.x < b.x2 && b.x < a.x2 && a.y < b.y2 && b.y < a.y2;
  }
  /** 屏矩形对选区钳位（与 getPartialClipRect 同口径） */
  function clampMonBox(
    m: { x: number; y: number; w: number; h: number },
    r0: { x: number; y: number; w: number; h: number }
  ): AbsBox {
    return {
      x: Math.max(m.x, r0.x), y: Math.max(m.y, r0.y),
      x2: Math.min(m.x + m.w, r0.x + r0.w), y2: Math.min(m.y + m.h, r0.y + r0.h),
    };
  }
  /** 已提交 add 区域绝对包围盒列表。**波及判交几何单一真源**（完成收口
   * finalizePartialCoverage 与重进重置判据 committedAreasTouchMon 共用，
   * 口径勿改其一）。 */
  function committedAddAreaRects() {
    const r0 = selPhysRect();
    return partialShapes.value
      .filter((s) => s.op === "add")
      .map((s) => shapeAbsBox(s, r0));
  }
  /** 逐屏决议 → 显示器记录：**按屏幕原点**（mon_x/mon_y）匹配，与 plan 的
   * `rectUnionLocal`（屏标识 = 屏幕原点）同口径。`num` 只是「屏幕N」显示标签
   * （Windows 显示器编号，06 §5.6，与 plan 同源），**不得参与矩形换算**——
   * 几何只有一个来源（H3/H8 收口：编号同源 + R3-B2 矩形同源）。 */
  function monOfScreen(num: number) {
    const s = screenResolve.value.find((x) => x.num === num);
    if (!s) return undefined;
    return monitors.value.find((m) => m.x === s.mon_x && m.y === s.mon_y);
  }
  /** 指定屏是否被已提交 add 区域波及：屏钳位选区矩形后与区域包围盒严格
   * 相交（仅边界接触不算波及）；无屏记录 = false。重进标定重置判据（三裁）
   * 与完成收口共用同一几何口径。 */
  function committedAreasTouchMon(num: number): boolean {
    const m = monOfScreen(num);
    if (!m) return false;
    const clamped = clampMonBox(m, selPhysRect());
    return committedAddAreaRects().some((a) => boxesTouch(a, clamped));
  }
  /** 椭圆轮廓采样点（48 段，选区相对坐标，与 partialPath 同参数化） */
  function ellipseOutlinePts(s: PartialShapeLike) {
    const cx = s.x + s.w / 2, cy = s.y + s.h / 2, rx = s.w / 2, ry = s.h / 2;
    const pts: { x: number; y: number }[] = [];
    for (let i = 0; i < 48; i++) {
      const a = (Math.PI * 2 * i) / 48;
      pts.push({ x: cx + rx * Math.cos(a), y: cy + ry * Math.sin(a) });
    }
    return pts;
  }
  /** 点列按单个凸矩形裁剪（Sutherland–Hodgman 四边依次半平面裁剪，输出单环）：
   * 凹形跨窗会产连接两块的封边段——近似可接受（裁剪是兜底路径非精确编辑） */
  function clipPtsToRect(src: { x: number; y: number }[], k: AbsBox) {
    const clipEdge = (
      poly: { x: number; y: number }[],
      inside: (p: { x: number; y: number }) => boolean,
      inter: (a: { x: number; y: number }, b: { x: number; y: number }) => { x: number; y: number }
    ) => {
      if (!poly.length) return poly;
      const out: { x: number; y: number }[] = [];
      for (let i = 0; i < poly.length; i++) {
        const cur = poly[i];
        const prev = poly[(i + poly.length - 1) % poly.length];
        const ci = inside(cur);
        const pi = inside(prev);
        if (ci) {
          if (!pi) out.push(inter(prev, cur));
          out.push(cur);
        } else if (pi) out.push(inter(prev, cur));
      }
      return out;
    };
    let poly = src;
    poly = clipEdge(poly, (p) => p.x >= k.x, (a, b) => ({ x: k.x, y: a.y + ((k.x - a.x) / (b.x - a.x)) * (b.y - a.y) }));
    poly = clipEdge(poly, (p) => p.x <= k.x2, (a, b) => ({ x: k.x2, y: a.y + ((k.x2 - a.x) / (b.x - a.x)) * (b.y - a.y) }));
    poly = clipEdge(poly, (p) => p.y >= k.y, (a, b) => ({ x: a.x + ((k.y - a.y) / (b.y - a.y)) * (b.x - a.x), y: k.y }));
    poly = clipEdge(poly, (p) => p.y <= k.y2, (a, b) => ({ x: a.x + ((k.y2 - a.y) / (b.y - a.y)) * (b.x - a.x), y: k.y2 }));
    return poly;
  }
  /** 单区域按保留块裁剪（选区相对坐标，1px 阈值）：无交/退化→空；
   * rect → 交 rect（精确）；ellipse/poly → 轮廓点裁剪转 poly（椭圆采样近似，
   * 后果：非 rect 区域裁后不再支持 8 向边角调整，仅整体移动——与截图侧
   * poly 语义一致） */
  function clipShapeToKeep(s: PartialShapeLike, k: AbsBox): PartialShapeLike[] {
    const ix = Math.max(s.x, k.x), iy = Math.max(s.y, k.y);
    const ix2 = Math.min(s.x + s.w, k.x2), iy2 = Math.min(s.y + s.h, k.y2);
    if (ix2 - ix < 1 || iy2 - iy < 1) return [];
    if (s.kind === "rect") {
      return [{ op: s.op, kind: "rect", x: ix, y: iy, w: ix2 - ix, h: iy2 - iy, pts: [] }];
    }
    const outline =
      s.kind === "ellipse" ? ellipseOutlinePts(s) : s.pts.length >= 3 ? s.pts : null;
    if (!outline) return [];
    const poly = clipPtsToRect(outline, k);
    if (poly.length < 3) return [];
    let bx1 = Infinity, by1 = Infinity, bx2 = -Infinity, by2 = -Infinity;
    for (const p of poly) {
      bx1 = Math.min(bx1, p.x); by1 = Math.min(by1, p.y);
      bx2 = Math.max(bx2, p.x); by2 = Math.max(by2, p.y);
    }
    if (bx2 - bx1 < 1 || by2 - by1 < 1) return [];
    return [{ op: s.op, kind: "poly", x: bx1, y: by1, w: bx2 - bx1, h: by2 - by1, pts: poly }];
  }
  /** 三裁实机修正 v2 终版（2026-11-09 用户裁定）：把已提交区域按指定屏边界
   * 裁剪——该屏上的部分重置，其他屏上的部分保留不变；跨屏区域裁到屏边界
   * （非整删/整留两态：旧整表清空误删他屏区域、后一版跨屏整留又挡住重置，
   * 均实机否决）。两个消费方向：①改走其他映射再改回 partial 的重进标定重置；
   * ②**选择期**某 partial 屏改走其他映射 → 该屏选区
   * 即时取消（2026-11-09 用户裁定「只留下还在部分映射模式的选区」——后端 carve
   * 门控本就只认 partial 屏（screen_carves_partial），非 partial 屏上的区域无显示
   * 效果，留在列表里却仍可点选/拖动 = 「点击空白取消不了选中」的根源）。几何均
   * 在选区相对坐标：选区减操作屏钳位块 → 至多四块保留区；与操作屏相交的提交区
   * 逐块求交替换，专属操作屏区域裁空=整删（单屏波及自然全重置）。替换入历史
   * 一次可撤销（usePartialMapping.enterReplaceAreas）。 */
  function cropAreasOutMon(num: number) {
    const m = monOfScreen(num);
    if (!m) return;
    const r0 = selPhysRect();
    const selfAbs = clampMonBox(m, r0);
    const toRel = (b: AbsBox): AbsBox => ({ x: b.x - r0.x, y: b.y - r0.y, x2: b.x2 - r0.x, y2: b.y2 - r0.y });
    const selfRel = toRel(selfAbs);
    // 保留区 = 选区矩形减去操作屏块的互不相交分割（左右两条整宽/整高 +
    // 中列上下；二屏相邻时即他屏那一块）
    const rx = r0.x + r0.w, ry = r0.y + r0.h;
    const keeps: AbsBox[] = [];
    if (selfAbs.x > r0.x) keeps.push(toRel({ x: r0.x, y: r0.y, x2: selfAbs.x, y2: ry }));
    if (selfAbs.x2 < rx) keeps.push(toRel({ x: selfAbs.x2, y: r0.y, x2: rx, y2: ry }));
    if (selfAbs.y > r0.y) keeps.push(toRel({ x: selfAbs.x, y: r0.y, x2: selfAbs.x2, y2: selfAbs.y }));
    if (selfAbs.y2 < ry) keeps.push(toRel({ x: selfAbs.x, y: selfAbs.y2, x2: selfAbs.x2, y2: ry }));
    // 区域 bbox 与操作屏钳位块严格相交（仅边界接触不算波及，同 boxesTouch 口径；
    // poly 的 x/y/w/h 即包围盒，提交/调整链恒同步）
    const touchesSelf = (s: PartialShapeLike) =>
      s.x < selfRel.x2 && selfRel.x < s.x + s.w && s.y < selfRel.y2 && selfRel.y < s.y + s.h;
    if (!partialShapes.value.some(touchesSelf)) return;
    const next: PartialShapeLike[] = [];
    for (const s of partialShapes.value) {
      if (!touchesSelf(s)) {
        next.push({ ...s, pts: s.pts.map((p) => ({ x: p.x, y: p.y })) });
        continue;
      }
      const pieces: PartialShapeLike[] = [];
      for (const k of keeps) pieces.push(...clipShapeToKeep(s, k));
      if (!pieces.length) {
        flog(`[stage4] 改回裁剪：区域 ${s.op}/${s.kind} 专属屏幕${num} → 整删`);
        continue;
      }
      if (pieces.length > 1) flog(`[stage4] 改回裁剪：跨保留区分块 ${s.op}/${s.kind} → ${pieces.length} 块`);
      next.push(...pieces);
    }
    partialEnterReplaceAreas(next);
  }

  /** 跨屏部分映射「完成」收口（2026-11-08 判据2，onPartialFinish 落地后回调）：
   * 选择期一并置 partial 只是工具栏待选态；点完成后按**已提交区域的实际波及**
   * 收口逐屏模式——与任一区域相交的 HDR 屏保持 partial，未波及屏回退进入标定
   * 时刻的整组快照模式（进入时刻语义 2026-11-08 二次裁定；无快照极端兜底全
   * 映射）。收口后按新逐屏覆盖 + 共享区重渲，
   * 后端 carve 门控（screen_carves_partial）与保存/取色口径自动对齐。单屏不适用
   * （无逐屏概念，零回归）；区域为空时上游早退不进本函数。 */
  function finalizePartialCoverage() {
    if (screenResolve.value.length < 2 || !partialShapes.value.length) return;
    const snap = prevScreensSnapshotBeforePartial;
    const log: string[] = [];
    for (const s of screenResolve.value) {
      if (!s.hdr || perScreenMapping.value[s.num] !== "partial") continue;
      // 无 monitors 记录（理论不可达，screenResolve 源自 monitors）：跳过不回退
      //（旧实现 !m continue 语义保留，helper 的 false 会被误读为未波及）。
      if (!monOfScreen(s.num)) continue;
      // 屏钳位选区矩形与已提交 add 区域包围盒判交（helper 单一真源，与重进
      // 重置判据同口径；仅边界接触不算波及）。
      const touched = committedAreasTouchMon(s.num);
      if (touched) {
        log.push(`屏${s.num}:partial(波及保留)`);
        continue;
      }
      const back = snap?.[s.num] ?? "map-all";
      setScreenMapping(s.num, back);
      log.push(`屏${s.num}:partial→${back}(未波及回退)`);
    }
    // 快照一次性消费（收口/取消后旧目标不再适用；再进 partial 重新记录）。
    prevScreensSnapshotBeforePartial = null;
    if (log.length === 0) return;
    // D5（删除优先）：收口后的重渲染不再自拼覆盖，只调唯一入口（plan 给逐屏 target）。
    void renderByPlan();
    flog(`[stage4] 部分映射完成收口（按区域实际波及）：${log.join(" ")}`);
  }

  /** SDR 预览按当前覆盖重新渲染（改映射方式/强制类型后，定稿 10.4「图片内容
   * 不重新映射（除非用户改映射方式）」）：后端 crop_region_png 重跑（与确认链
   * 同源）→ 结果投 <img>。窗口模式（重抓帧无 FP16 源，无选区
   * 语义）不适用直接返回。代次仲裁（方案 1.6 单令牌）：提交时 ++displayGen
   * 取代次，落地前自检 dgen 失配即丢弃——快速连续切换/有更新提交者时旧在途
   * 结果作废，且不再创建 blob URL（无泄漏）。视图意图不动：HDR 预览中静默
   * 更新 SDR 源，切 SDR 预览时见到的即最新映射。 */
  async function reRenderPreview(
    overrideScreens?: ScreenOverride[],
    partialShapes?: PartialShapeArg[]
  ) {
    // 改映射方式重映射（2026-10-19）：显示真源 = 后端 hdr_layer result_sdr，
    // 前端 <img> 恒隐藏——旧「crop_region_png → img blob」重映射链路死路
    // （改映射方式没反应·实机反馈根治）。改走后端 hdr_result_remap：缓存原始帧
    // + override 重跑 tonemap 更新 t3（层级：后端显示管线层）。
    // D5 起触发唯一：改映射/视图只由 renderByPlan 调用本函数（先按 plan 重算 target
    // 再下发），SDR 预览下 compose 采新 t3 即时可见；不再自动切 SDR 预览。
    // D6（2026-12-13）：覆盖只有逐屏列表一种入参——单屏即长度 1；后端按屏
    // `mapped` 逐块应用，不再有整帧布尔路径。
    // partialShapes（2026-11-07 跨屏部分映射）：非空 → 统一走 hdr_result_partial
    // （screens + shapes 掩膜 carve），与完成/保存/取色同口径；否则 hdr_result_remap。
    if (hdrPlaceActive.value) {
      if (partialShapes && partialShapes.length) {
        const r = selPhysRect();
        flog(
          `[stage4] 部分映射重渲下发` +
            ` screens=${JSON.stringify(overrideScreens ?? [])} shapes=${partialShapes.length}（hdr_result_partial → t3）`
        );
        void invoke<boolean>("hdr_result_partial", {
          x: r.x,
          y: r.y,
          w: r.w,
          h: r.h,
          shapes: partialShapes,
          overrideScreens,
        })
          .then((ok) => {
            if (!ok)
              flog(
                "[stage4] 部分映射显示层混合被后端跳过（无原始帧缓存/不适用）→ 画面不会变化",
                "warn"
              );
          })
          .catch((e) => {
            flog(`[overlay] 部分映射显示层混合渲染失败: ${String(e)}`, "warn");
          });
        return;
      }
      // 下发内容全量打印（2026-10-28「跨屏改屏幕N映射没反应」可观测）：length 看不出
      // 哪屏发了什么 mapped——打印逐屏 {mon_x,mon_y,mapped}，一眼区分「发的是 null
      // 不覆盖」与「发了但后端未命中」。
      flog(
        `[stage4] 显示层重映射下发` +
          ` screens=${JSON.stringify(overrideScreens ?? [])}（hdr_result_remap → t3）`
      );
      // 返回值必须消费（2026-10-28）：false = 后端跳过（无原始帧缓存/纯 HDR 拓扑 +
      // SDR 内容无映射纹理）——旧实现 void 忽略，画面不变但用户与日志都一无所知，
      // 与「后端失败/无效覆盖」无法区分（静默失败根治）。
      void invoke<boolean>("hdr_result_remap", {
        overrideScreens,
        // 会话代际：remap 可能早于 place 到达（两条独立异步命令），后端按号把
        // "这次的覆盖"挂到"这次的放置"上；号不同即丢弃（不再是 200ms 轮询等待）。
        gen: sessionEpoch(),
      })
        .then((ok) => {
          if (!ok) {
            flog(
              "[stage4] 显示层重映射被后端跳过（无原始帧缓存 / 纯 HDR 拓扑+SDR 内容无映射纹理）→ 画面不会变化",
              "warn"
            );
          }
        })
        .catch((e) => {
          flog(`[overlay] 显示层重映射失败: ${String(e)}`, "warn");
        });
      return;
    }
    if (captureMode.value === "window") return;
    const r = selPhysRect();
    const dgen = ++displayGenBox.value; // 提交时刻：作废在途其他显示源（方案 1.6）
    const freePts = freeCropPolyline();
    const result = await invoke<ArrayBuffer | string | null>("crop_region_png", {
      x: r.x,
      y: r.y,
      w: r.w,
      h: r.h,
      shape: sel.shape,
      freePts,
      overrideScreens,
    }).catch((e) => {
      flog(`[overlay] 预览重渲染失败: ${String(e)}`, "warn");
      return null;
    });
    if (dgen !== displayGenBox.value) return; // 已被更新提交者作废 → 丢弃（不建 blob URL）
    if (result instanceof ArrayBuffer && result.byteLength > 0) {
      commitResult(URL.createObjectURL(new Blob([result], { type: "image/png" })), dgen);
    }
  }


  /** 选区上报参数（保存/复制与确认裁剪同口径：并集物理坐标 + 形状 + 轨迹）。
   * freePts = 前端唯一几何源细分折线（与确认路径同源，后端零几何算法）。 */
  function capturePayload() {
    const r = selPhysRect();
    return {
      x: r.x,
      y: r.y,
      w: r.w,
      h: r.h,
      shape: sel.shape,
      freePts: freeCropPolyline(),
    };
  }

  /** 保存/复制只读的 plan 结论（R4/D31）：**后端不再自判**「是否映射」，
   * 只消费这里下发的 `DisplayPlan` 字段——原样搬，不做二次判定、不新增第二套状态。
   * - 容器结论 F 不从这里发：命令层按设置（HDR 容器勾选）+ 保存侧最终合成帧
   *   的域判定，经 `display::plan_formats` 唯一决策后写入 `SavePlan.formats`。
   * - `pngMapped`：PNG 导出是否走映射（HDR 内容按 M 取档；SDR 内容恒不映射）。
   * - 逐屏 `target`/`mapping`：plan 的逐屏结论（屏原点键 = `rectUnionLocal[0..2]`）。
   * - `mappingEffective`：该屏 M 是否生效（仅 HDR 内容以 SDR 看 / 落 SDR 屏）。
   *   保存格式 F 只按生效映射档判定：HDR 预览不映射 → 保留 HDR 容器；全映射仅 PNG。
   * 映射结论未建立（窗口模式/决议未回）→ undefined，后端走内容识别兜底（旧行为）。 */
  function planArgOf(p: DisplayPlan | null) {
    if (!p) return undefined;
    return {
      pngMapped: p.pngMapped,
      screens: p.screens.map((s) => ({
        monX: Math.round(s.rectUnionLocal[0]),
        monY: Math.round(s.rectUnionLocal[1]),
        target: s.target,
        mapping: s.mapping,
        mappingEffective: s.mappingEffective,
      })),
    };
  }
  function planArg() {
    return planArgOf(displayPlan.value);
  }

  /** 保存（不退出，可继续标注/再保存）：PNG + JXR 双输出（色深/JXR 开关/目录
   * 由设置页配置，2026-09-02 设置重写——前端不再传 depth）。
   * 2.6 合流：单帧保存传 annoEls（标注元素列表）后端 compose 渲染——PNG 走
   * 映射后合成（标注跟随映射）、JXR/TIFF 走 raw 域恒等合成（标注全值）。
   * 剪贴板为主动点击复制（文档 v12.4 §4.3）；无「保存后自动复制」设置项。 */
  async function onSave() {
    if (busy.value || !confirmed.value) return;
    busy.value = true;
    try {
      const p = capturePayload();
      // 保存侧只读 plan（R4）：存组/映射/逐屏结论都由 `DisplayPlan` 下发，后端
      // 不再自判（旧 override_screens 逐屏覆盖参数已删除，由 plan.screens 取代）。
      // 部分映射仍带区域掩码（底整片映射、掩膜外直通）。
      const plan = planArg();
      const partialShapesPayload =
        (mappingChoice.value === "partial" || crossPartialActive.value) &&
        partialShapes.value.length
          ? partialShapesArg()
          : undefined;
      const res = await invoke<{
        png: string;
        jxr: string;
        tiff: string;
        region_apps: string[];
      }>("save_capture", {
        ...p,
        mode: captureMode.value,
        annoEls: annoEls.value,
        plan,
        partialShapes: partialShapesPayload,
      });
      showToast(`已保存（${["PNG", "JXR", "TIFF"].filter((_, i) => [res.png, res.jxr, res.tiff][i]).join(" + ")}）`);
      // 截图完成后 = 自动关闭：按配置即时查询（免跨窗口缓存同步）——保存成功
      // 即收口会话（文档第六部分「截图完成后」）
      let cfg: { closeAfterSave: boolean } | null = null;
      try {
        cfg = await invoke<{ closeAfterSave: boolean }>("get_settings");
      } catch (e) {
        flog(`[overlay] 保存后读取设置失败: ${String(e)}`, "error");
      }
      if (cfg?.closeAfterSave) {
        await dismiss();
      } else if (res.region_apps?.length) {
        // 阶段3 提示条：保存不退出会话时，区域应用列表弹提示条（点击=弹白/黑
        // 选择快捷入口；候选清单已由后端自动记录，此处纯快捷操作不重复记录）
        regionApps.value = res.region_apps;
        invPanelOpen.value = false;
      }
    } catch (e) {
      flog(`[overlay] 保存失败: ${String(e)}`, "error", { source: "overlay", code: "save.capture.failed" });
      showToast("保存失败，请查看日志", "error", "save.capture.failed");
    } finally {
      busy.value = false;
    }
  }

  /** 复制（不退出）：CF_DIBV5 + CF_PNG 双格式剪贴板。
   * 2026-12-06 统一管线：标注按**元素几何**下发，由后端用与保存相同的构建链合成
   * （不再由前端渲染标注位图）——复制与保存在门控/色调映射（含 Custom 帧级 filmic）
   * /标注合成上完全同源。 */
  async function onCopy() {
    if (busy.value || !confirmed.value) return;
    busy.value = true;
    try {
      const p = capturePayload();
      // 复制与保存同口径（R4）：只读同一份 plan 结论 + 部分映射掩码——后端
      // mask 链与保存/预览同源渲染；单屏/跨屏同一份列表，不再分叉。
      await invoke("copy_capture", {
        ...p,
        mode: captureMode.value,
        annoEls: annoEls.value,
        plan: planArg(),
        partialShapes:
          (mappingChoice.value === "partial" || crossPartialActive.value) &&
          partialShapes.value.length
            ? partialShapesArg()
            : undefined,
      });
      showToast("已复制到剪贴板");
    } catch (e) {
      flog(`[overlay] 复制失败: ${String(e)}`, "error", { source: "overlay", code: "copy.capture.failed" });
      // 批3，2026-10-06：invoke 失败转发后端落盘（消除复制失败观测盲区，
      // 批5 复制复现依赖此日志精准定位）
      flog(`[copy] 复制失败: ${String(e)}`, "error");
      showToast("复制失败，请查看日志", "error", "copy.capture.failed");
    } finally {
      busy.value = false;
    }
  }

  /** 设置：不退出会话直接打开（2026-09-02 r6 用户抱怨「标记里的设置点了
   * 直接退出去了」——旧裁定「设置=放弃截图」推翻）。失焦豁免走 onBlur 查询式
   * settings_visible（后端已支撑会话中开设置）；关闭设置窗后焦点回传 overlay
   * 回会话（后端 close_settings_window 统一收口）。 */
  async function onSettings() {
    flog("[settings] 会话中打开设置（不退出会话）");
    // 时间戳双保险（同 topbar openSettings）：首次创建 WebView2 冷启动 3-8s
    // 期间合法失焦不得误退出；onBlur 查询式豁免为第二道防线
    armBlurExempt(8000);
    await invoke("open_settings").catch((e) =>
      flog(`[overlay] 打开设置失败: ${String(e)}`, "error")
    );
  }

  // S7 事件注册随域迁：blur = 失焦退出会话（Snipaste 语义）——原顶层
  // onMounted/onUnmounted 注册照搬迁入本域（独立事件无顺序敏感）
  onMounted(() => {
    window.addEventListener("blur", onBlur);
  });
  onUnmounted(() => {
    window.removeEventListener("blur", onBlur);
    // 卸载收口：D10 起过渡动画在后端（组件销毁后无 rAF 链可续）；
    // 在途的等待方靠会话代际自检失效，后端以 Reset 作废。
  });

  return {
    confirmed,
    phase,
    morphing,
    confirming,
    busy,
    /** 当前会话阶段（迁移期派生）——供 capture 域按状态表决策模式/形状切换 */
    currentStage,
    onSelToolbarConfirm,
    openSettings,
    enterFullscreenAuto,
    confirmSelection,
    confirmKey,
    dismiss,
    resetSessionEnded,
    cancelToAwake,
    onBlur,
    onContextMenu,
    armBlurExempt,
    resetToEdit,
    onMappingChange,
    onScreenMappingChange,
    onPartialCancel,
    finalizePartialCoverage,
    reRenderPreview,
    onSave,
    onCopy,
    onSettings,
  };
}
