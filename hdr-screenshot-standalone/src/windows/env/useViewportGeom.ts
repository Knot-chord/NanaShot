// S1 拆解（god-file 拆解计划）：几何换算域——窗口几何状态 + css↔物理换算 +
// 锚定屏解析。自 OverlayWindow.vue 纯搬移（零行为变化）·批B 范式：装配层
// 顶层解构同名 = 全部消费点/模板零改动。S7 事件注册随域迁：overlay-shown
// 视口同步监听 + 快照未达时 phys outerSize 兜底一并迁入本域（原顶层 onMounted
// 注册照搬——独立事件通道无顺序敏感，兜底读 outerSize 为幂等安全操作）。
import { computed, onMounted, onUnmounted, reactive, ref, watch } from "vue";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { subscribeWindowEvent } from "./windowEvents";
import { cssToPhys, screenAt } from "./coords";
import { makeScreenUi, type ScreenUi } from "./screenUi";
import { flog } from "../../flog";

/** 显示器清单条目（后端随快照事件下发：并集物理矩形 + 逐屏缩放比） */
export interface MonitorInfo {
  x: number;
  y: number;
  w: number;
  h: number;
  scale: number;
  hdr: boolean;
  /** 工作区矩形（并集坐标，扣除任务栏，后端 work_rect）：贴屏边 UI 锚
   * 工作区而非全屏（穿透带根治，见 workRectOf/anchorWorkCss） */
  wx: number;
  wy: number;
  ww: number;
  wh: number;
  /** Windows 显示编号（后端 `\\.\DISPLAYn` 的 n）：跨屏逐屏映射 UI「屏幕1/
   * 屏幕2」排序键（2026-10-25 §D）。旧后端未下发时为 undefined，跨屏检测按
   * 数组序回退（不崩）。 */
  num?: number;
}

  /** 后端推送的拓扑/DPI 快照（唯一真源）：前端只读，不自算缩放。 */
export interface DpiSnapshot {
  gen: number;
  reason: string;
  union: { x: number; y: number; w: number; h: number };
  monitors: Array<{ x: number; y: number; w: number; h: number; scale: number; hdr: boolean; sdrWhite: number }>;
}

export function useViewportGeom() {
  /** 窗口物理尺寸（并集矩形）：css→物理换算基准，快照事件送达时更新 */
  const phys = reactive({ w: 0, h: 0 });
  /** 快照原点（并集物理坐标）= overlay 窗口原点：物理→css 换算的减数 */
  const snapOrigin = reactive({ vx: 0, vy: 0 });
  /** 落点屏（D38：唤醒时鼠标/光标所在屏；后端唤醒瞬间 GetCursorPos 解析，
   * 焦点窗口不参与。历史字段名 focusMon，与 cursorMon 同源下发） */
  const focusMon = reactive({ x: 0, y: 0, w: 0, h: 0, valid: false });
  /** 同落点屏（历史光标屏字段；D38 起与 focusMon 同源 = 光标解析结果） */
  const cursorMon = reactive({ x: 0, y: 0, w: 0, h: 0, valid: false });
  /** 显示器清单（后端随快照事件下发：并集物理矩形 + 逐屏缩放比）：批④混合
   * DPI UI 补偿——WebView2 单窗口单 DPR（窗口几何跨屏时按系统判定的一屏
   * DPR 栅格化），高缩放屏区域的 css 尺寸 UI 显小（用户反馈：副屏 200%
   * 缩放上 UI 很小），按屏补偿系数 = 屏 scale / 窗口 DPR（见 uiScaleAt） */
  const monitors = ref<MonitorInfo[]>([]);

  /** 拓扑/DPI 快照：只在真正消费它的页面（overlay）订阅一次——
   *  订阅属于组件生命周期，不能写成模块级副作用（导入即订阅会让每个窗口各收一份）。 */
  const dpiSnap = ref<DpiSnapshot | null>(null);
  const subDpi = subscribeWindowEvent<DpiSnapshot>("dpi-snapshot", (p) => {
    if (!p) return;
    if (dpiSnap.value && p.gen <= dpiSnap.value.gen) {
      flog(`[dpi] 丢弃旧快照 gen=${p.gen}（当前 ${dpiSnap.value.gen}）`);
      return;
    }
    dpiSnap.value = p;
    flog(
      `[dpi] 收到 gen=${p.gen} reason=${p.reason} union=${p.union.w}x${p.union.h} 屏=${p.monitors
        .map(
          (m) =>
            `${m.w}x${m.h}@${m.scale}${m.hdr ? "hdr" : "sdr"}(白点${m.sdrWhite})`
        )
        .join(" ")}`
    );
  });
  /** 选区屏（✓ 确认后后端 monitor_from_point 判定，begin_region_capture 返回）：
   * 仅日志观测用（2026-09-02 动画落点统一 focusMon）——成品图/虚化/动画落点
   * 一律落唤起时焦点屏（用户裁定：不要截取哪个屏就留在哪个屏上，与虚化配合）。 */
  const shrinkMon = reactive({ x: 0, y: 0, w: 0, h: 0, valid: false });
  /** overlay 窗口物理原点与尺寸：窗口常驻并集（完成态不收缩，2026-08-31 定稿），
   * 恒等于快照基准（snapOrigin/phys）；保留结构便于未来几何扩展。所有
   * css↔物理换算经此对。 */
  const winOrigin = reactive({ x: 0, y: 0 });
  const winPhys = reactive({ w: 0, h: 0 });

  // ---------- 换算基准：窗口视口（css）+ 缩放，响应式唯一事实来源 ----------
  // window.innerWidth / devicePixelRatio 不是响应式，直接引用会在窗口 resize
  // （唤起铺并集 / 完成态收缩）后留下陈旧基准——快照背景/成品图/提示胶囊全部
  // 按旧换算渲染错乱（用户反馈：主屏内容贴左上角重复、错乱扩展到副屏）。
  // 窗口 resize 必触发 resize 事件，此处同步视口状态，一切 css↔物理换算自愈。
  const viewport = reactive({
    w: window.innerWidth,
    h: window.innerHeight,
    dpr: window.devicePixelRatio || 1,
  });
  /** 视口同步：窗口 resize（唤起铺并集）后更新换算基准——完成态不收缩窗口
   * （2026-08-31 定稿），不再有几何切换的跨帧错乱窗口期，pendingShrink 机制退役 */
  function syncViewport() {
    viewport.w = window.innerWidth;
    viewport.h = window.innerHeight;
    viewport.dpr = window.devicePixelRatio || 1;
  }

  /** 双 rAF 视口复核（唤起错位根治，2026-09-02）：铺并集后浏览器异步重排——
   * fast/ready 事件到达时 innerWidth 可能仍是旧几何，换算基准失真一帧即整屏
   * 错位。事件处理先同步读一次，布局+绘制完成后（双 rAF）重读幂等覆盖：
   * 读到新值则纠正，无变化零成本，兜底任何偶发竞态。 */
  function syncViewportDeferred() {
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        syncViewport();
      });
    });
  }

  /** 换算自洽门控（2026-09-02 错位根治收口）：窗口物理几何 ÷ 视口 = dpr
   * 恒等式成立（差 <2px 容忍取整）才显示快照背景——不自洽窗口期（几何变更
   * 与 resize 事件之间的竞态）隐藏 img，resize 同步 viewport 后自愈，杜绝
   * 「唤起即错位」帧。旧 syncViewportAuthoritative（后端 dpr 直算视口）已删：
   * scale_factor 与 Chromium RasterizationScale 不一致时视口恒错，是上轮
   * 错位未解决的根因。 */
  /** 屏数据已到（单调）：chrome 挂载只需要它——顶栏定位只用「屏矩形 + 缩放系数」，
   *  不依赖 innerWidth 对齐。根因（2026-12-07 实机）：顶栏原先等 layoutReady
   *  （含 geomAligned），而 geomAligned 依赖 overlay-shown 才校准的视口，形成
   *  "显示 → 才对齐 → 才挂栏" 的环，于是压暗先出、顶栏后蹦。 */
  const monitorsSeen = ref(false);
  watch(
    () => monitors.value.length > 0,
    (ok) => {
      if (ok) monitorsSeen.value = true;
    },
    { immediate: true }
  );

  const geomAligned = computed(
    () =>
      winPhys.w > 0 &&
      winPhys.h > 0 &&
      Math.abs(viewport.w * viewport.dpr - winPhys.w) < 2 &&
      Math.abs(viewport.h * viewport.dpr - winPhys.h) < 2
  );

  /** 布局就绪（唯一判据）：几何已对齐 **且** 屏数据已到。
   *  屏数据缺失时 uiScaleAt 只能返回 1，按它渲染会出现"先大后小"（用户反馈）。 */
  const layoutReady = computed(
    () => geomAligned.value && monitors.value.length > 0
  );
  /** 单调锁存：一旦就绪保持到会话结束。复位必须**按当前就绪状态重锁存**，
   *  不能一律置 false——否则信号不再变化 → 永假 → 工具栏/面板永不出现。 */
  const layoutLatched = ref(false);
  watch(
    layoutReady,
    (ok) => {
      if (ok) layoutLatched.value = true;
    },
    { immediate: true }
  );
  /* resetLayoutLatch 已删除（2026-12-07）：它试图在会话重置时"重锁存"，但布局
   * 就绪表达的是"窗口几何 + 屏数据已在位"，这是**窗口级**事实，不随会话变化。
   * 让锁存可回落只会制造"清掉后不再翻转 → 永假"的死锁（顶栏消失就是这么来的）。
   * 需要"当前是否精确"的消费方用 layoutReady；需要"是否曾经就绪"的用 layoutLatched。 */


  /** 逐屏 UI 补偿系数（批④混合 DPI）：css 尺寸固定的浮层（功能条/工具条/
   * 提示胶囊/样式面板）落在不同屏时按此系数 CSS zoom。系数 = 屏 scale /
   * WebView 实际 DPR——WebView2 单窗口单 DPR（RasterizationScale 官方语义），
   * 主屏 100%+副屏 200% 时 DPR 取一屏值，高缩放屏区域的 css 尺寸 UI 物理占位
   * 减半显小（用户反馈：副屏上 UI 很小），×补偿系数恢复同屏观感一致。
   * 坐标换算均匀（×DPR）无错，错的是 UI 绝对尺寸——只补尺寸不动坐标。
   * **钳制 [1/3, 3]（2026-10-27 全缩放组合）**：旧下界 1 的假设是「窗口 DPR
   * 总 ≤ 各屏 scale」，但窗口 DPR 取「主所在屏」的值——窗口主体落在 200% 屏
   * 而副屏 125% 时 DPR=2.0 > scale=1.25，真实系数 0.625 被旧下界抬到 1，
   * 该屏 UI 反而偏大 60%（用户反馈：笔记本屏唤醒后 Windows 缩放异常）。下界
   * 1/3 对应「窗口 DPR 3.0 + 100% 屏」的最极端组合；上界 3 防异常屏参数放大。
   * 输入为窗口内 css 坐标。 */
  /** 契约守卫：屏数据未到就调 uiScaleAt = 有 UI 在错误时机渲染（必然按 1 画错）。
   *  这里只报一次错并继续返回 1（数值兜底防止 NaN 扩散），把"静默错位"变成
   *  可观测的契约违反；正常路径下 UI 都挂在 layoutLatched 之后，不应触发。 */
  let scaleContractWarned = false;
  function uiScaleAt(cssX: number, cssY: number): number {
    if (monitors.value.length === 0 && !dpiSnap.value) {
      if (!scaleContractWarned) {
        scaleContractWarned = true;
        flog("[ui-scale] 契约违反：屏数据未就绪就请求缩放任（本次会话只报一次）", "error");
      }
      return 1;
    }
    const ui = screenUiAt(cssX, cssY);
    if (!ui) return 1;
    // 兼容 shim（旧点查接口）：唯一消费方应为 env 内部；UI 组件一律消费
    // ScreenUi 帧（screenUiAt/anchorScreenUi），不再各自乘系数。
    return Math.min(3, Math.max(1 / 3, ui.cssScale.x));
  }

  // ---------- 逐屏独立 UI 管理（D39/D40，2026-12-15）——唯一帧来源 ----------
  // 每屏的帧只由该屏自己的物理矩形 + 工作区 + scale 构造（screenUi.ts）；
  // windowScale（winPhys/viewport）仅作为物理→CSS 的坐标桥传入，不参与尺寸设计。
  // 帧随 monitors / dpiSnap / winOrigin / scaleX / scaleY 响应式重算（不跨 DPI 缓存）。
  function snapScaleOf(rect: { x: number; y: number; w: number; h: number }, fallback: number): number {
    const snaps = dpiSnap.value?.monitors;
    const hit = snaps?.find(
      (s) => s.x === rect.x && s.y === rect.y && s.w === rect.w && s.h === rect.h
    );
    return hit ? hit.scale : fallback;
  }
  function makeUiFrame(
    screen: { x: number; y: number; w: number; h: number },
    work: { x: number; y: number; w: number; h: number } | undefined,
    scale: number
  ): ScreenUi {
    return makeScreenUi({
      screen,
      work,
      scale,
      windowOrigin: { x: winOrigin.x, y: winOrigin.y },
      windowScale: {
        x: Math.max(0.01, scaleX.value),
        y: Math.max(0.01, scaleY.value),
      },
    });
  }
  /** 给定显示器条目 → 该屏的唯一 UI 帧（含工作区/该屏 scale/坐标桥）。 */
  function screenUiOf(mon: MonitorInfo): ScreenUi {
    const work =
      mon.ww > 0 && mon.wh > 0
        ? { x: mon.wx, y: mon.wy, w: mon.ww, h: mon.wh }
        : undefined;
    // dpi-snapshot 可能先于 monitors 清单更新缩放（DPI 变化瞬间）：优先取快照
    // 中同矩形的 scale（官方：不得缓存旧 DPI；每次取当前值），无则用条目值。
    return makeUiFrame(mon, work, snapScaleOf(mon, mon.scale));
  }
  /** 按 overlay CSS 点找屏并返回该屏 UI 帧（选区/鼠标/窗口等按位置锚定的 UI 用）；
   *  屏数据未就绪返回 null（调用方给安全兜底，不按 1 硬画）。 */
  function screenUiAt(cssX: number, cssY: number): ScreenUi | null {
    if (monitors.value.length === 0 && !dpiSnap.value) return null;
    const p = cssToPhys(
      { x: cssX, y: cssY },
      { vx: winOrigin.x, vy: winOrigin.y },
      { x: scaleX.value, y: scaleY.value }
    );
    const m = screenAt(monitors.value, p) ?? screenAt(dpiSnap.value?.monitors ?? [], p);
    if (!m) return null;
    const hit = monitors.value.find(
      (mm) => mm.x === m.x && mm.y === m.y && mm.w === m.w && mm.h === m.h
    );
    if (hit) return screenUiOf(hit);
    return makeUiFrame(
      { x: m.x, y: m.y, w: m.w, h: m.h },
      undefined,
      snapScaleOf(m, m.scale)
    );
  }
  /** 落点屏 UI 帧（D38/D39/D40：resolveAnchorMon 的落点屏，与工具栏同源）。
   *  TopBar / Toolbar / StylePanel / PartialBar / NoticeHost / RegionBar /
   *  InvPanel 等 overlay 提示层统一消费此帧。 */
  function anchorScreenUi(): ScreenUi | null {
    const m = resolveAnchorMon();
    if (!m) return null;
    const hit = monitors.value.find(
      (mm) => mm.x === m.x && mm.y === m.y && mm.w === m.w && mm.h === m.h
    );
    if (hit) return screenUiOf(hit);
    return makeUiFrame(m, undefined, snapScaleOf(m, 1));
  }

  // ---------- DPR 变化监听（2026-10-27 全缩放组合） ----------
  // WebView2 单窗口单 DPR：窗口跨屏移动 / 系统缩放调整 / 唤醒到另一屏时 DPR 会变，
  // 但**不保证触发 resize**（innerWidth 与 devicePixelRatio 是同一物理窗口的两面，
  // 时序会错开）。不监听则 viewport.dpr 陈旧 → geomAligned 长时门控掉快照背景、
  // uiScaleAt 分母错 → 「唤醒后 Windows 缩放异常」。matchMedia 的 resolution 查询
  // 是 Chromium 唯一可靠的 DPR 变化信号；查询串绑定当前 DPR 值，每次变化后必须
  // 重新注册（一次性媒体查询，旧查询永不再触发）。
  let dprMedia: MediaQueryList | undefined;
  function onDprChange() {
    const before = viewport.dpr;
    syncViewport();
    flog(
      `[viewport] DPR 变化 ${before} → ${viewport.dpr}（换算基准已同步，逐屏 UI 补偿重算）`
    );
    watchDpr();
    syncViewportDeferred();
  }
  function watchDpr() {
    dprMedia?.removeEventListener("change", onDprChange);
    dprMedia = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
    dprMedia.addEventListener("change", onDprChange);
  }

  // ---------- css ↔ 物理换算（以当前窗口几何为基准：窗口常驻并集，完成态不收缩） ----------
  // winPhys/viewport 恒等于 devicePixelRatio（窗口物理 = css × dpr）；几何更新先行时
  // 短暂不匹配，resize 事件同步 viewport 后自愈，绝不残留陈旧基准（用户反馈：
  // 快照背景概率错乱——陈旧 scaleX 让快照缩小贴左上角 + 透明区透出真实桌面）。
  const scaleX = computed(() =>
    winPhys.w > 0 ? winPhys.w / viewport.w : viewport.dpr
  );
  const scaleY = computed(() =>
    winPhys.h > 0 ? winPhys.h / viewport.h : viewport.dpr
  );

  /** 锚定屏兜底留痕去重键：resolveAnchorMon 被 resultStyle/annoToolbarPos 等响应式
   * 计算频繁调用，焦点屏无效时每次都 flog 会刷屏——仅当兜底屏变化时留痕一次。 */
  let lastAnchorFallbackKey = "";

  /** 锚定屏解析（问题⑦多屏 UI 分散根治）：focusMon（D38 落点屏）有效 → focusMon；
   * 否则 cursorMon 有效 → cursorMon；否则**真实屏兜底**——取 monitors 中含「并集中心点」的那块屏，
   * 仍无（中心落屏间隙）则取面积最大屏；monitors 为空才返回 null（调用方最后兜底
   * 视口中心）。**绝不返回视口中心点本身**——那是多屏并集交界，功能条/提示/成品图
   * 会跨两屏分裂（根因：旧 focusCenterCss/resultCenterCss 回退 viewport.w/2）。
   * 返回物理坐标屏矩形（与 focusMon 同构）；命中兜底路径留痕便于实证后端下发时序。 */
  function resolveAnchorMon(): { x: number; y: number; w: number; h: number } | null {
    if (focusMon.valid) {
      lastAnchorFallbackKey = ""; // 焦点屏恢复：重置去重键（下次兜底可再留痕）
      return focusMon;
    }
    if (cursorMon.valid) {
      lastAnchorFallbackKey = "";
      return cursorMon;
    }
    const ms = monitors.value;
    if (ms.length === 0) return null;
    // 并集中心点（物理）= 快照原点 + 并集尺寸/2（winOrigin ≡ snapOrigin）
    const cx = snapOrigin.vx + phys.w / 2;
    const cy = snapOrigin.vy + phys.h / 2;
    const hit = ms.find(
      (m) => cx >= m.x && cx < m.x + m.w && cy >= m.y && cy < m.y + m.h
    );
    const mon = hit ?? ms.reduce((a, b) => (b.w * b.h > a.w * a.h ? b : a), ms[0]);
    const key = `${mon.x},${mon.y},${mon.w},${mon.h}`;
    if (key !== lastAnchorFallbackKey) {
      lastAnchorFallbackKey = key;
      flog(
        `[monitor] focusMon/cursorMon 均无效 → 锚定真实屏 {x:${mon.x},y:${mon.y},` +
          `w:${mon.w},h:${mon.h}}（${hit ? "并集中心命中" : "面积最大屏"}，防并集交界分裂）`
      );
    }
    return mon;
  }

  /** 焦点屏中心（overlay 窗口 css 坐标）：唤起提示胶囊用——主屏中心而非
   * 虚拟桌面中心（用户反馈）。锚定屏（resolveAnchorMon：focusMon→cursorMon→真实屏
   * 兜底）为并集物理坐标，先减**窗口原点**再除缩放换算成窗口内 css 坐标；
   * 无屏可锚（monitors 空）才回退视口中心。 */
  function focusCenterCss() {
    const m = resolveAnchorMon();
    if (!m) return { x: viewport.w / 2, y: viewport.h / 2 };
  return {
      x: (m.x + m.w / 2 - winOrigin.x) / scaleX.value,
      y: (m.y + m.h / 2 - winOrigin.y) / scaleY.value,
    };
  }

  /** 屏矩形 → 工作区矩形（任务栏带扣除，穿透带根治）：按矩形匹配 monitors
   * 清单的 work_rect；无匹配（旧后端未下发工作区/清单空）原样返回全屏矩形
   * （零回归）。工作区 = 后端 taskbar_strips_for 穿透带的补集——贴屏边 UI 锚
   * 工作区则恒不与穿透带重叠（落带 = 点击穿透到任务栏 → 失焦退出）。 */
  function workRectOf(m: { x: number; y: number; w: number; h: number }): {
    x: number;
    y: number;
    w: number;
    h: number;
  } {
    const hit = monitors.value.find(
      (mm) => mm.x === m.x && mm.y === m.y && mm.w === m.w && mm.h === m.h
    );
    if (hit && hit.ww > 0 && hit.wh > 0) {
      return { x: hit.wx, y: hit.wy, w: hit.ww, h: hit.wh };
    }
    return m;
  }

  /** 锚定屏**工作区** css 矩形（并集物理 → 窗口 css）：所有贴屏边交互 UI
   * （顶部功能条/标注工具栏/部分映射子栏/选区工具条）的钳制盒。根因
   * （实机「点完成闪退」）：任务栏带点击穿透（WM_NCHITTEST 返 HTTRANSPARENT，
   * 后端 taskbar_strips_for），旧定位锚全屏底——PartialBar 底部 32px 落在带内，
   * 点「完成」穿透到任务栏 → overlay 失焦 → blur → dismiss 会话瞬间消失。
   * 锚工作区 = 穿透带补集，UI 恒可点。无锚定屏返回 null（调用方兜底视口）。 */
  function anchorWorkCss(): { x: number; y: number; w: number; h: number } | null {
    const m = resolveAnchorMon();
    if (!m) return null;
    const wr = workRectOf(m);
    return {
      x: (wr.x - winOrigin.x) / scaleX.value,
      y: (wr.y - winOrigin.y) / scaleY.value,
      w: wr.w / scaleX.value,
      h: wr.h / scaleY.value,
    };
  }

  onMounted(() => {
    // resize 同步换算基准（唤起铺并集/完成态收缩后自愈，见 viewport 注释）
    window.addEventListener("resize", syncViewport);
    // DPR 变化监听（resize 不覆盖 DPI 变化：跨屏移动/缩放调整只改 DPR）
    watchDpr();
  });
  onUnmounted(() => {
    window.removeEventListener("resize", syncViewport);
    dprMedia?.removeEventListener("change", onDprChange);
    dprMedia = undefined;
  });

  // S7 事件注册随域迁：overlay-shown（窗口已可见的权威视口同步——直读一次 +
  // 双 rAF 幂等复核兑底残余竞态，原顶层监听照搬）+ 快照未达（编码失败降级）
  // 时的换算兑底：outerSize 已返回物理像素，不再乘缩放（此前 ×scaleFactor 在
  // 混合 DPI 下把基准翻倍，选区换算错 2 倍）；读取失败保持 0（scaleX/Y 回退
  // viewport.dpr，功能不崩）
  // 同步订阅（唯一入口 windowEvents）：事件通道与"未达时 outerSize 兜底"解耦，
  // 兜底属于挂载期一次性动作，不再和监听注册绑在同一个 async 里。
  /* overlay-shown：窗口已可见的权威视口同步（直读一次 + 双 rAF 复核）。
     注意：它**不**用来驱动 chrome 挂载——启动呈现要求"首帧即终态"（docs/04 §3.6/§9），
     chrome 在窗口显示前就挂好，用户看到的第一帧就是最终画面。 */
const subShown = subscribeWindowEvent("overlay-shown", () => {
    syncViewport();
    syncViewportDeferred();
  });
  onMounted(() => {
    if (phys.w !== 0) return;
    const win = getCurrentWindow();
    void win
      .outerSize()
      .then((size) => {
        if (size && phys.w === 0) {
          phys.w = size.width;
          phys.h = size.height;
        }
      })
      .catch(() => {
        /* 读取失败：保持 0，scaleX/Y 回退 viewport.dpr */
      });
  });
  onUnmounted(() => {
    subShown.dispose();
    subDpi.dispose();
  });

  return {
    dpiSnap,
    phys,
    snapOrigin,
    focusMon,
    cursorMon,
    monitors,
    shrinkMon,
    winOrigin,
    winPhys,
    viewport,
    geomAligned,
    layoutReady,
    layoutLatched,
    monitorsSeen,
    syncViewport,
    syncViewportDeferred,
    uiScaleAt,
    screenUiOf,
    screenUiAt,
    anchorScreenUi,
    scaleX,
    scaleY,
    resolveAnchorMon,
    workRectOf,
    anchorWorkCss,
    focusCenterCss,
  };
}
