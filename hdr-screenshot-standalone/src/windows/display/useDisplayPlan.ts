// 消费端显示决策的唯一读取口（R2.2）。
//
// 规则：前端**不再自己推导**"默认显示模式 / 可用性 / 亮度 / 逐屏可调"——全部读后端
// `hdr_display_plan` 返回的 `DisplayPlan`（`core/display.rs` 的唯一真相）。
//
// 调用时机（`06`）：输入事实（内容类型 L2、屏列表 L1、白点）一次算定；
// 用户意图（L3/M/逐屏映射）每次变化都重新拉取。
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";

export type ViewMode = "hdr" | "sdr";
export type MapMode = "all" | "none" | "partial";
/** 保存容器结论（06 保存格式底层模型：设置优先 → 最终域） */
export interface SaveFormats {
  png: boolean;
  jxr: boolean;
  tiff: boolean;
}

export interface ScreenPlan {
  num: number;
  hdr: boolean;
  /** 该屏支持的显示模式（UI 据此变灰/可切） */
  supports: ViewMode[];
  /** 该屏实际采用的显示模式 */
  view: ViewMode;
  /** 该屏映射档 */
  mapping: MapMode;
  /** 该屏可选映射档（UI 选项来源） */
  mappingOptions: MapMode[];
  /** 该屏 M 是否生效 */
  mappingEffective: boolean;
  target: "raw" | "mapped";
  gain: number;
  sdrWhiteNits: number;
  rectUnionLocal: [number, number, number, number];
}

export interface DisplayPlan {
  contentHdr: boolean;
  /** 落点屏（显示屏幕）的 Windows 编号；0 = 无屏 */
  landing: number;
  /** 落点屏支持集（后端按落点屏的 L1 给出；无落点屏为空数组）。
   *  HDR 可用性等只读它，不得按 `landing` 去 `screens` 反查（`screens` 只含覆盖屏）。 */
  landingSupports: ViewMode[];
  view: ViewMode;
  mapping: MapMode;
  anyScreenMapped: boolean;
  screens: ScreenPlan[];
  partial: boolean;
  brightness: boolean;
  /** 容器结论 F：设置没勾 HDR 容器 → 仅 PNG；勾了才按最终域产出 */
  formats: SaveFormats;
  pngMapped: boolean;
}

/** 意图**一次传齐**（H7）：plan 无状态，任何字段漏传都会被默认值静默覆盖——
 *  因此这里全部必填（未选择用 null 显式表达），且 refresh 不提供默认参数；
 *  新增意图字段必须同步所有调用点（编译器强制）。
 *  逐屏显示模式已按 06 §5.7 撤销（L3 全局单值），不再有逐屏显示意图。 */
export interface PlanIntent {
  /** L3 用户手动选择；null = 未手动选择 → 由 plan 给默认 */
  view: ViewMode | null;
  /** M 用户选择；null = 未选择 → 由 plan 按 L2 给默认 */
  mapping: MapMode | null;
  /** 逐屏映射：`[屏幕原点x, 屏幕原点y, 档]`（键 = 屏矩形原点，与 plan 屏标识同源） */
  screenMapping: Array<[number, number, MapMode]>;
  /** 选区并集矩形 [x0,y0,x1,y1]：只把覆盖屏纳入决策 */
  region: [number, number, number, number] | null;
  /** 唤醒时鼠标(光标)所在屏的矩形（落点屏，06 §5；D38 焦点不参与） */
  landing: [number, number, number, number] | null;
  /** 最终域判定结果（保存链会按真实最终合成帧重算；前端固定传 null） */
  finalHdr: boolean | null;
}

export function useDisplayPlan() {
  const plan = ref<DisplayPlan | null>(null);
  const error = ref<string | null>(null);

  /** 会话复位：作废上一场 plan（H2：未就绪期间不得继续读旧会话结论）。
   *  复位后所有由 plan 派生的可用性回落为 false（首帧禁交互）。 */
  function reset() {
    plan.value = null;
    error.value = null;
  }

  /**
   * 拉取一次决策。
   * `contentHdr` = L2 内容类型（识别结果；名单强制时传强制值）。
   */
  async function refresh(contentHdr: boolean, intent: PlanIntent) {
    try {
      plan.value = await invoke<DisplayPlan>("hdr_display_plan", {
        contentHdr,
        view: intent.view ?? null,
        mapping: intent.mapping ?? null,
        screenMapping: intent.screenMapping,
        region: intent.region,
        landing: intent.landing,
        finalHdr: intent.finalHdr ?? null,
      });
      error.value = null;
    } catch (e) {
      plan.value = null;
      error.value = String(e);
    }
    return plan.value;
  }

  return { plan, error, refresh, reset };
}
