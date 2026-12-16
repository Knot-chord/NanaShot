/**
 * 阶段4 处理方式决策 composable（批B 归位：自 OverlayWindow.vue 旧簇整迁——
 * 2026-10-13 定稿落地计划 1.0「第5层重构·纯净归位」阶段4 决策簇）
 *
 * 职责边界（归位地图）：**纯状态 + 决策**——mappingChoice/initialKind/kindPath/
 * viewIntent + 逐屏覆盖派生；显示管线编排（reRenderPreview/onMappingChange）与
 * 预览代次令牌（previewGen/stage4Dirty）留 OverlayWindow。
 *
 * 语义（定稿 10.2/10.4；v9.0 双管线绝无细分）：
 * - mappingChoice 单选：map-all 全映射 / no-map 全不映射（SDR 直通）/
 *   partial 部分映射（区域化标定，10.3）——plan 的映射意图唯一输入源；
 * - initialKind/kindPath = 确认选区时第2/3/4层决议（初始选中项与路由归因，
 *   工具栏 title 展示）；
 * - viewIntent：用户显式选择的显示模式（hdr/sdr）；null = 未手动选择，由后端
 *   plan 按落点屏支持集给默认（H1：视图唯一来源 = plan.view，前端不再持有
 *   权威 viewMode）；
 * - 用户覆盖仅本次会话有效（不落配置），保存/复制/重渲时以**逐屏列表**
 *   `override_screens` 传后端（单屏即长度 1；D6 契约统一，无整帧布尔）。
 */
import { computed, ref } from "vue";

export type MappingChoice = "map-all" | "no-map" | "partial";
export type InitialKind = "" | "pureSdr" | "autoHdr" | "nativeHdr" | "mixed";
export type PreviewViewMode = "hdr" | "sdr";

/** 部分映射可用性的**唯一判定源**（B2）：窗口重抓帧与 mask 渲染空间不一致，
 *  窗口模式不支持部分映射（区域/全屏可用）。工具栏置灰、事件守卫、
 *  跨屏部分映射可用性都读本函数，不再各处重复写窗口判断。 */
export function partialMappingAllowed(
  captureMode: "region" | "window" | "fullscreen"
): boolean {
  return captureMode !== "window";
}

/** 跨屏逐屏决议（后端 `region_resolve.screens` → `ScreenResolve`，蛇形对齐 serde）：
 * num=**Windows 显示器编号**（`\\.\DISPLAYn` 的 n；06 §5.6，与 plan 的
 * `ScreenPlan.num` 同源，屏幕1/屏幕2 显示标签）；mon_x/mon_y=屏矩形原点
 * （override_screens 键）；
 * hdr=**该屏是否 HDR 屏**（屏幕能力）；kind=**该屏块内容**的判定结果（"hdr"/"pureSdr"）。
 * ★ 2026-10-28 口径区分（用户裁定）：**置灰可点性只看 hdr（屏幕能力）**；kind 只决定
 * 默认选中项与实际映射行为，不决定能不能调——两者不可混用。 */
export interface ScreenResolve {
  num: number;
  mon_x: number;
  mon_y: number;
  hdr: boolean;
  kind: string;
  path: string;
}

/** 逐屏覆盖协议（后端 `snapshot::ScreenOverride`）：按屏矩形原点键控；
 * mapped=true 强制映射 / false 强制直通 / null 不覆盖走判定（SDR 屏恒 null）。
 * partial=true 标记该 HDR 屏走「部分映射」（掩膜治理）：底图先按 mapped 整片映射，
 * 后端 `tonemap_partial_masked` 再把掩膜外覆写直通；全映射/全不映射屏恒 false。 */
export interface ScreenOverride {
  mon_x: number;
  mon_y: number;
  mapped: boolean | null;
  partial?: boolean;
}

export function useStage4() {
  /** 处理方式单选（入口 = 主工具栏 [全映射▾] 下拉，定稿 10.3 主工具栏结构） */
  const mappingChoice = ref<MappingChoice>("map-all");
  /** 确认选区时第2/3/4层决议（初始选中项，工具栏 title 展示） */
  const initialKind = ref<InitialKind>("");
  /** 决议路由归因（工具栏 title 展示） */
  const kindPath = ref("");
  /** 用户显式选择的显示模式（H1）：null = 未手动选择 → plan 按落点屏支持集给默认。
   *  唯一用途是作为 plan 的 view 意图；实际显示模式由 `plan.view` 派生。 */
  const viewIntent = ref<PreviewViewMode | null>(null);

  // ---------- 跨屏逐屏映射（2026-10-25 计划·仅支持 2 屏） ----------
  /** 逐屏决议列表（region_resolve.screens 填充；单屏即长度 1、窗口模式同样决议）。
   * 只供跨屏 UI（逐屏选择器/裁剪区）消费；D6 起覆盖不再按 isCrossScreen 分叉——
   * 长度 1 就是单屏，同一份 plan 列表下发。 */
  const screenResolve = ref<ScreenResolve[]>([]);
  /** 逐屏处理方式（key=Windows 显示器编号 num）：三态 map-all 全映射 / no-map 全不映射 /
   * partial 部分映射。仅 HDR 屏有效（SDR 屏选择器置灰、恒直通）。逐屏同步/互斥
   * 编排与会话层跃迁驱动由上层（onScreenMappingChange/finalizePartialCoverage）
   * 负责，stage 保持纯状态。部分映射波及口径（2026-11-08 判据2）：进选择期
   * 波及 HDR 屏一并置 partial，点「完成」后按区域实际波及收口（未波及屏回退）。 */
  const perScreenMapping = ref<Record<number, MappingChoice>>({});
  /** 后端 plan 的逐屏快照（num → mapping/target/屏矩形）；R2.3d 起映射覆盖以它为准。
   * **D6**：`monX/monY` = 屏矩形原点（后端 `ScreenOverride` 键），`hdr` = 该屏能力；
   * 单屏即长度 1，前端不再按长度分叉。 */
  const planScreens = ref<
    Array<{
      num: number;
      hdr: boolean;
      mapping: string;
      target: string;
      monX: number;
      monY: number;
    }>
  >([]);
  /** 是否跨屏（选区相交 ≥2 屏；仅支持 2 屏，3+ 不做特殊 UI，按逐屏列表全渲染）。 */
  const isCrossScreen = computed(() => screenResolve.value.length >= 2);
  /** 跨屏部分映射是否激活：任一被波及 HDR 屏走 partial（供绘制画布态判定，
   * **不再驱动置灰**——逐屏选择器各屏独立可选，仅 SDR 屏 !mappable 置灰）。 */
  const crossPartialActive = computed(
    () =>
      isCrossScreen.value &&
      screenResolve.value.some(
        (s) => s.hdr && perScreenMapping.value[s.num] === "partial"
      )
  );

  /** 决议落定：填充逐屏列表并按各屏 content 决议初始化选择（pureSdr→全不映射，
   * 其余→全映射）。每次确认选区 region_resolve 回后调用；reset 清空。
   * preserve（2026-11-08 判据3 重确认保留）：提供时，本次选区**未覆盖**（不在
   * list）但存在于 preserve 的屏沿用原模式——新选区只动被覆盖屏；不提供时
   * 现行为不变（首次确认/新会话零回归）。未覆盖屏仅保留 perScreenMapping 条目
   * （不进 screenResolve → 不进 currentOverrideScreens，发后端零副作用）。 */
  function setScreenResolve(list: ScreenResolve[], preserve?: Record<number, MappingChoice>) {
    screenResolve.value = list;
    const m: Record<number, MappingChoice> = {};
    if (preserve) {
      for (const [numStr, c] of Object.entries(preserve)) {
        const num = Number(numStr);
        if (!list.some((s) => s.num === num)) m[num] = c;
      }
    }
    for (const s of list) m[s.num] = s.kind === "pureSdr" ? "no-map" : "map-all";
    perScreenMapping.value = m;
  }

  /** 改逐屏处理方式：**纯状态写入，仅改操作屏那一项**（三态）。跨屏同步规则
   * （进 partial 波及所有 HDR 屏 / 出 partial 只改操作屏）与 enter/exit 标定画布
   * 的跃迁驱动由会话层编排，stage 不越权。由调用方负责触发 reRenderPreview。 */
  function setScreenMapping(num: number, choice: MappingChoice) {
    perScreenMapping.value = { ...perScreenMapping.value, [num]: choice };
  }

  /** 逐屏映射覆盖（后端 `override_screens`，**D6 后的唯一覆盖形态**）：永远返回
   * 逐屏列表，单屏即长度 1；不再产出整帧 `mapped` 布尔。
   * 键 = 屏矩形原点（与 plan 的 `rectUnionLocal` 同源），值 = 该屏「M 取档」结论：
   * - HDR 屏：mapping=partial → mapped=true + partial（底图整片映射，掩膜外由后端
   *   carve 直通）；mapping=all → true；none → false。保存/复制/部分映射按 **M 取档**
   *   下发（`06 §1` 步骤 6：PNG 是否映射只看 M，与 L3 无关）。
   * - SDR 屏：mapped=null（归一域无 HDR 余量，后端恒直拷）。
   * plan 未建立（决议未回）→ undefined（不覆盖走第2/3/4层决议）。
   * 显示重映射不走这里：`renderByPlan` 按 plan.target（M 生效只看 L3=SDR）。 */
  function currentOverrideScreens(): ScreenOverride[] | undefined {
    if (!planScreens.value.length) return undefined;
    return planScreens.value.map((s) => {
      const base = { mon_x: s.monX, mon_y: s.monY };
      if (!s.hdr) return { ...base, mapped: null };
      if (s.mapping === "partial") return { ...base, mapped: true, partial: true };
      return { ...base, mapped: s.mapping !== "none" };
    });
  }

  /** 写入 plan 逐屏快照（OverlayWindow 在每次 plan 刷新后调用）。
   * 只搬 plan 的结论（矩形/能力/档位/target），不做二次判定。 */
  function setPlanScreens(
    list: Array<{
      num: number;
      hdr: boolean;
      mapping: string;
      target: string;
      monX: number;
      monY: number;
    }>
  ) {
    planScreens.value = list;
  }

  /** 状态复位（回编辑态/重确认/会话重置共用——新截图 = 重新决议，用户覆盖
   * 仅本次会话有效）：处理方式回初始、视图回 HDR 预览。 */
  function reset() {
    mappingChoice.value = "map-all";
    initialKind.value = "";
    kindPath.value = "";
    viewIntent.value = null;
    screenResolve.value = [];
    perScreenMapping.value = {};
  }

  return {
    mappingChoice,
    initialKind,
    kindPath,
    viewIntent,
    screenResolve,
    perScreenMapping,
    isCrossScreen,
    crossPartialActive,
    setScreenResolve,
    setScreenMapping,
    currentOverrideScreens,
    setPlanScreens,
    reset,
  };
}
