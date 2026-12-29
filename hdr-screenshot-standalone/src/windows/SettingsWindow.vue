<script setup lang="ts">
/**
 * 设置窗口（v9.0 设置系统与双管线收敛 2026-10-21）：三标签页——
 * 「截图」（全局热键 / 包含鼠标指针 / 截图完成后）、
 * 「处理」（色调映射卡片：模式四档 + 自定义档 EV/暗部/高光/对比度/饱和度五滑杆
 *   + 样本预览区（仅自定义档）；按应用映射卡片展开映射/不映射/候选清单）、
 * 「保存」（输出格式 / 图片保存（位置+文件名））、
 * 「系统」（运行权限 / 开机自启 / 统一强制退出（应急解套）热键 / 日志（位置+查看+清除））。
 * 全部设置真实生效、改即生效（无确定按钮）、即时落盘（后端 ConfigState）。
 *
 * HDR 相关项（HDR 输出 / 色调映射）在纯 SDR 环境灰色禁用（get_hdr_status）
 * ——无 HDR 屏时这些选项无意义，禁用防误导。
 * 色调映射四档（自动/明亮/自然/自定义）：自定义档五滑杆数值实时跟随拖动
 * （@input 本地 ref），松手（@change）才落盘，无说明文字（对齐 v9.0 方案线框）。
 * 样本预览：后端按当前映射合成小尺寸 SDR 缩略图，DOM `<img>` 展示
 * （图卡片[×] + ⊕ 添加）；窄容器时预览区自动落到调整区下方。
 * 名单二态（v9.0 1.1/2.2.2）：仅「映射 / 不映射」，无任何细分。
 *
 * 背景纯 CSS 去模糊面板（2026-11-06 视觉换血，对齐标注工具栏）：三层——自绘
 * 装饰渐变（.deco，极淡暖色晕）→ 面板层（.glass，米白纯色底 + 渐变反光边 +
 * 静态噪点，零 backdrop-filter）→ 内容。不抓桌面、无后端 feed、无模糊重光栅化：
 * 装饰渐变是窗口内 DOM，拖动/缩放随窗口天然同步，无相位差；失焦不变色。
 * 材质走全局 --nahida-surface / --nahida-surface-border / --nahida-noise tokens + 深墨字。
 * 头部自绘拖拽区（无边框窗口的移动手段）；Esc 或 ✕ 关闭（后端销毁窗口 + 焦点回传）。
 * 失焦自动关闭由后端兜底（仅 JS 死页心跳陈旧时关窗——失焦即关反直觉，用户反馈）。
 * 现场重建（r10）：窗口每次打开现场构建（关闭即销毁）——预创建隐藏窗口
 * 状态损坏（hwnd 不可用）由现场重建根治；onMounted invoke settings_page_ready
 * 握手（后端据此判定页面就绪）+ 30s 心跳（失焦兜底死页判据）。
 */
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import type { Ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { flog } from "../flog";
import { parseTexturePacket, PreviewGL, type PreviewTexture } from "../webglPreview";
import NoticeHost from "../components/NoticeHost.vue";
import TemplateEditor from "./components/TemplateEditor.vue";
import { notify, setNoticeReady } from "../notice";
import { createLatestSink } from "./sync/latest";
import { Motion, vSegPill } from "../motion";
import { installHoverTip } from "../hoverTip";

// 悬停提示与标记界面共用同一套自定义 tooltip（900ms、样式、上/下翻转）。
const disposeHoverTip = installHoverTip();
onUnmounted(() => disposeHoverTip());

const tab = ref<"截图" | "处理" | "保存" | "系统">("截图");

/** 标签顺序（决定滑动方向） */
const TAB_ORDER = ["截图", "处理", "保存", "系统"] as const;
/** 切换方向：next=向右推进（进入右侧内容），prev=向左推进 */
const tabDir = ref<"next" | "prev">("next");
const tabsEl = ref<HTMLElement | null>(null);
const pillStyle = ref<Record<string, string>>({ width: "0px" });

/** 指示器跟随当前标签：测量按钮相对 tabs 的位置（无硬编码像素）。
 *  2026-12-09：位移改走 **transform**——此前写 `left`，而 CSS 只过渡
 *  transform/width，等于"横向瞬跳、只有宽度在过渡"，看着不像滑动。现在位移与
 *  宽度都过渡，时长/曲线与标注档位、顶部功能条的指示器同一对令牌。 */
function syncPill() {
  const host = tabsEl.value;
  if (!host) return;
  const active = host.querySelector<HTMLElement>(".tab.active");
  if (!active) return;
  pillStyle.value = {
    transform: `translateX(${active.offsetLeft}px)`,
    width: `${active.offsetWidth}px`,
  };
}
watch(tab, (cur, prev) => {
  tabDir.value =
    TAB_ORDER.indexOf(cur) >= TAB_ORDER.indexOf(prev) ? "next" : "prev";
  void nextTick(syncPill);
});
onMounted(() => {
  void nextTick(syncPill);
  window.addEventListener("resize", syncPill);
});
onUnmounted(() => {
  window.removeEventListener("resize", syncPill);
});

/** 窗口句柄（拖拽/缩放/对话框后恢复焦点均走官方 API） */
const win = getCurrentWindow();

// r15 常驻复用保险：拦截系统关闭请求（Alt+F4 / 系统关闭链等），防窗口被
// 销毁后 label 泄漏（历史「设置窗打不开」万恶之源）——关闭一律走后端
// close_settings 的 hide 路径，窗口永不销毁（见 lib.rs open_settings r13 注释）
void win.onCloseRequested((event) => {
  event.preventDefault();
  flog("[settings] close-requested 已拦截（常驻复用，转 hide 路径）");
  void closeWindow();
});

/** 设置缓存（与后端 Settings 同构，camelCase invoke 契约）：打开时 get_settings
 * 加载；每次 update_settings 回读完整设置刷新（以后端为准，前端不做本地推测）。 */
interface SettingsShape {
  hotkey: string;
  burstHotkey: string;
  emergencyHotkey: string;
  captureCursor: boolean;
  closeAfterSave: boolean;
  /** 确认选区后：false（默认）= 进入标记界面；true = 按默认保存设置保存后直接退出 */
  confirmDirectExit: boolean;
  saveDir: string;
  logDir: string;
  pngDepth: number;
  hdrFormats: { png: boolean; jxr: boolean; tiff: boolean };
  /** 快速截屏（连拍）HDR 输出格式：独立于普通截图 hdrFormats；默认仅 PNG */
  burstFormats: { png: boolean; jxr: boolean; tiff: boolean };
  tiffDepth: "f32" | "f16";
  toneMapping: "auto" | "bright" | "natural" | "custom";
  ev: number;
  /** 对比度（仅自定义档生效；1.0 = 无调整，范围 0~2 步长 0.05） */
  contrast: number;
  /** 饱和度（仅自定义档生效；1.0 = 无调整，范围 0~2 步长 0.05） */
  saturation: number;
  /** 暗部提升（仅自定义档生效；0 = 无调整，范围 -1~1 步长 0.05，与后端 clamp_sh 对齐） */
  shadows: number;
  /** 高光压缩（仅自定义档生效；0 = 无调整，范围 -1~1 步长 0.05，与后端 clamp_sh 对齐） */
  highlights: number;
  filenameTemplate: string;
  /** 保存子目录模板：空 = 平铺；变量与文件名同一套，可含 / 分层 */
  subfolderTemplate: string;
  /** 映射名单（v9.0 二态 2026-10-21）：命中强制色调映射，无细分；
   * alias 为显示别名（null=未改名，匹配仍用 exe） */
  invWhitelist: { exe: string; alias: string | null }[];
  /** 不映射名单（v9.0 二态）：命中原样保存；alias 为显示别名（匹配仍用 exe） */
  invBlacklist: { exe: string; alias: string | null }[];
  /** 候选清单（新方案 7.4）：截图完成后自动记录，不参与判定；alias 为显示别名 */
  candidates: { exe: string; alias: string | null }[];
  /** 连拍按格式分子文件夹（Part B）：true = save_dir/{PNG,JXR,TIFF,保底}/；false（默认）= 平铺。仅连拍生效 */
  organizeByFormat: boolean;
}
/** 命名/分类模板共用变量表（与后端 render_name_template 的 14 个内置键一致）。 */
const NAME_TOKENS = [
  { key: "日期" }, { key: "时间" }, { key: "年" }, { key: "月" }, { key: "日" },
  { key: "时" }, { key: "分" }, { key: "秒" },
  { key: "应用名" }, { key: "窗口标题" }, { key: "显示器名" }, { key: "屏幕" },
  { key: "模式", hint: "区域 / 窗口 / 全屏 / 连拍兜底" },
  { key: "序号", hint: "当前为空；落盘重名时由文件系统兜底追加 _2/_3" },
];
async function commitFilenameTemplate(v: string) {
  await patchSettings({ filenameTemplate: v });
}
async function commitSubfolderTemplate(v: string) {
  await patchSettings({ subfolderTemplate: v });
}
const settings = ref<SettingsShape>({
  hotkey: "Shift+F1",
  burstHotkey: "Shift+F2",
  emergencyHotkey: "Ctrl+Alt+Esc",
  captureCursor: false,
  closeAfterSave: false,
  confirmDirectExit: false,
  saveDir: "",
  logDir: "",
  pngDepth: 16,
  hdrFormats: { png: true, jxr: true, tiff: false },
  burstFormats: { png: true, jxr: false, tiff: false },
  tiffDepth: "f32",
  toneMapping: "auto",
  ev: 0,
  contrast: 1,
  saturation: 1,
  shadows: 0,
  highlights: 0,
  filenameTemplate: "屏幕截图_{日期}_{时间}",
  subfolderTemplate: "",
  invWhitelist: [],
  invBlacklist: [],
  candidates: [],
  organizeByFormat: false,
});

/** 环境是否有 HDR 屏：无 HDR 屏时输出页 HDR 相关项灰色禁用 */
const anyHdr = ref(true);

/** 文件命名实时预览（示例上下文）：由后端同一渲染核心计算，随模板本地变化防抖刷新。
 * 输入中即时更新，不依赖失焦提交；响应序号防旧请求覆盖新值。 */
const filenamePreview = ref("…");
let filenamePreviewSeq = 0;
let filenamePreviewTimer: number | null = null;
async function refreshFilenamePreview() {
  const seq = ++filenamePreviewSeq;
  const s = settings.value;
  try {
    const p = await invoke<string>("preview_filename", { template: s.filenameTemplate });
    if (seq === filenamePreviewSeq) filenamePreview.value = p;
  } catch (e) {
    if (seq === filenamePreviewSeq) filenamePreview.value = "…";
    flog(`[settings] 文件名预览失败: ${String(e)}`, "error");
  }
}
function scheduleFilenamePreview() {
  if (filenamePreviewTimer !== null) window.clearTimeout(filenamePreviewTimer);
  filenamePreviewTimer = window.setTimeout(() => {
    filenamePreviewTimer = null;
    void refreshFilenamePreview();
  }, 120);
}
watch(
  () => settings.value.filenameTemplate,
  () => scheduleFilenamePreview(),
  { immediate: true }
);
onUnmounted(() => {
  if (filenamePreviewTimer !== null) window.clearTimeout(filenamePreviewTimer);
});

/** 当前进程是否已以管理员权限运行（后端 is_admin）：已提升则按钮禁用 +
 * 文案提示已处于该状态（幂等语义——已是管理员无需再提权重启） */
const isAdmin = ref(false);
/** 提权重启进行中（UAC 等待期间防重复点击；用户取消后复位） */
const restarting = ref(false);
async function restartAsAdmin() {
  if (isAdmin.value || restarting.value) return;
  restarting.value = true;
  try {
    await invoke("restart_as_admin");
    showNotice("已发起提权，请在 UAC 中确认后自动重启…");
  } catch (e) {
    restarting.value = false;
    flog(`[settings] 提权重启失败: ${String(e)}`, "error", { source: "settings", code: "admin.restart.failed" });
    showError("提权重启失败", String(e));
  }
}

/** HDR 内容输出多选（顺序 = 显示顺序；`.on` 仍表示多选状态） */
const HDR_FORMATS = [
  { key: "png", label: "PNG" },
  { key: "jxr", label: "JXR" },
  { key: "tiff", label: "TIFF" },
] as const;
let unlistenFocus: UnlistenFn | null = null;
/** JS 就绪心跳定时器（30s 周期；隐藏窗口 timer 节流下仍可靠） */
let hbTimer: number | null = null;

/** 右下角缩放手柄（无边框 + transparent 窗口的系统 resize 边框不可用——
 * Windows 层叠窗口限制，用户反馈“无法调整大小”）：自绘手柄走官方
 * startResizeDragging（OS 级鼠标捕获 + resize 循环，随窗口几何自适应）。 */
function startResize(e: PointerEvent) {
  e.preventDefault();
  e.stopPropagation();
  void win.startResizeDragging("SouthEast").catch((err) =>
    flog(`[settings] 调整大小失败: ${String(err)}`, "error")
  );
}

/** 关闭设置窗口（后端命令：hide + 会话焦点回传判定）。
 * 即时视觉反馈（2026-11-07 用户反馈「从处理页面关闭设置有些慢」）：点击后
 * 先本地播放淡出（pop-out 120ms），后端清理链（热键重注/预览状态清理/配置
 * 落盘）并行执行；窗口 hide 时已不可见，消除「点了 ✕ 窗口还杵着」的等待感。 */
async function closeWindow() {
  popStage.value = "closing";
  await invoke("close_settings").catch((e) => flog(`[settings] close 失败: ${String(e)}`, "error"));
}

/** Esc 全退（决策4）：关设置 + 会话收口；✕ 仅关设置（closeWindow 维持）。 */
async function exitAll() {
  popStage.value = "closing";
  await invoke("exit_all").catch((e) => flog(`[settings] exit_all 失败: ${String(e)}`, "error"));
}

/** 用户提示统一入口：队列、severity、去重、窗口 ready 后 flush。 */
function showNotice(text: string) {
  // 操作成功类反馈用 success（绿色色条），与错误（红）在视觉上直接区分
  notify({ severity: "success", message: text, durationMs: 3200 });
}
function showError(text: string, detail?: string, code?: string) {
  notify({
    severity: "error",
    message: text,
    detail,
    code,
    durationMs: 7000,
    actions: [
      {
        label: "打开日志",
        run: () => void invoke("open_logs_dir").catch(() => {}),
      },
    ],
  });
}

/** partial 更新设置（改即生效无确定按钮）：后端合并落盘并回读完整设置；
 * 回读后同步五滑杆本地值（以后端为准）。
 * 串行队列：模板失焦提交与按钮点击可能几乎同时发两个 patch；并发回读若乱序，旧的
 * 完整设置会覆盖新状态（表现为“刚改的又跳回去”）。按发送顺序串行执行 + 回读，
 * 保证最后一次修改生效。 */
let patchQueue: Promise<void> = Promise.resolve();
function patchSettings(patch: Partial<SettingsShape>): Promise<void> {
  const run = async () => {
    try {
      settings.value = await invoke<SettingsShape>("update_settings", { patch });
      syncSliders();
      // v9.0 P4 预览刷新修复：任何参数变更（模式切换/五滑杆落盘）后推预览重渲——
      // 旧实现仅 settings-shown/onMounted 推一次，滑杆/模式变更预览不跟随（用户反馈）
      pushPreviewParams();
    } catch (e) {
      flog(`[settings] 更新设置失败: ${String(e)}`, "error", { source: "settings", code: "settings.update.failed" });
      showError("保存失败", String(e), "settings.update.failed");
    }
  };
  patchQueue = patchQueue.then(run, run);
  return patchQueue;
}

/** HDR 保存多选开关（批10）：取消最后一项时钳回 PNG（至少一项，与后端
 * update 钳位同口径）；允许只勾 JXR（HDR 底片独存，不额外提示）。 */
async function toggleHdrFormat(k: "png" | "jxr" | "tiff") {
  const f = { ...settings.value.hdrFormats };
  f[k] = !f[k];
  if (!f.png && !f.jxr && !f.tiff) f.png = true;
  await patchSettings({ hdrFormats: f });
}

/** 快速截屏（连拍）HDR 输出：与普通截图 hdrFormats 独立；至少一项（钳回 PNG）。 */
async function toggleBurstFormat(k: "png" | "jxr" | "tiff") {
  const f = { ...settings.value.burstFormats };
  f[k] = !f[k];
  if (!f.png && !f.jxr && !f.tiff) f.png = true;
  await patchSettings({ burstFormats: f });
}

/** 查询环境 HDR 状态（挂载时 + 每次窗口获得焦点时——HDR 屏插拔/开关实时反映） */
async function refreshHdr() {
  try {
    anyHdr.value = await invoke<boolean>("get_hdr_status");
  } catch (e) {
    flog(`[settings] 查询 HDR 状态失败: ${String(e)}`, "error");
  }
}

/** 模板编辑器的落盘由 TemplateEditor 的 commit（失焦/插入胶囊）触发，
 * 输入过程只更新本地模型，避免每敲一个字写盘。 */

// ---------- 色调映射（四档，2026-10 恢复 UI） ----------

/** 档位列表（与后端 ToneMapping 枚举同构：自动/明亮/自然/自定义） */
const TONE_MODES = [
  { v: "auto", label: "自动" },
  { v: "bright", label: "明亮" },
  { v: "natural", label: "自然" },
  { v: "custom", label: "自定义" },
] as const;

// ---------- 自定义档五滑杆（v9.0 2026-10-21：数值实时跟随拖动） ----------
// 本地 ref 承接 @input 连续值（拖动中数值文本实时变），松手 @change 才
// patchSettings 落盘；设置回读后 syncSliders() 同步（以后端为准）。

const evLocal = ref(0);
const shadowsLocal = ref(0);
const highlightsLocal = ref(0);
const contrastLocal = ref(1);
const saturationLocal = ref(1);

/** 设置回读后同步五滑杆本地值（patch 回读 / refreshSettings 共用） */
function syncSliders() {
  evLocal.value = settings.value.ev;
  shadowsLocal.value = settings.value.shadows;
  highlightsLocal.value = settings.value.highlights;
  contrastLocal.value = settings.value.contrast;
  saturationLocal.value = settings.value.saturation;
}

/** 带符号数值文本（+0.0 / -0.35） */
function fmtSigned(v: number, digits: number) {
  return `${v >= 0 ? "+" : ""}${v.toFixed(digits)}`;
}

/** EV 滑杆：松手落盘（本地值拖动中已实时更新，仅 change 时写后端） */
async function onEvCommit() {
  if (evLocal.value !== settings.value.ev) {
    await patchSettings({ ev: evLocal.value });
  }
}

/** 对比度滑杆：松手落盘 */
async function onContrastCommit() {
  if (contrastLocal.value !== settings.value.contrast) {
    await patchSettings({ contrast: contrastLocal.value });
  }
}

/** 饱和度滑杆：松手落盘 */
async function onSaturationCommit() {
  if (saturationLocal.value !== settings.value.saturation) {
    await patchSettings({ saturation: saturationLocal.value });
  }
}

/** 暗部滑杆：松手落盘 */
async function onShadowsCommit() {
  if (shadowsLocal.value !== settings.value.shadows) {
    await patchSettings({ shadows: shadowsLocal.value });
  }
}

/** 高光滑杆：松手落盘 */
async function onHighlightsCommit() {
  if (highlightsLocal.value !== settings.value.highlights) {
    await patchSettings({ highlights: highlightsLocal.value });
  }
}

/** 双击滑杆归位（2026-10-24 用户需求「滑块双击回到 0 位置」）：设回中性
 * 默认值并立即落盘+推预览。EV/暗部/高光中性 = 0；对比度/饱和度中性 =
 * ×1.00（不变，非 0——0 会压成全灰/全黑）。复用各 commit（内部
 * patchSettings 已带 syncSliders + pushPreviewParams，预览同步刷新）。 */
async function resetSlider(
  key: "ev" | "shadows" | "highlights" | "contrast" | "saturation"
) {
  switch (key) {
    case "ev":
      evLocal.value = 0;
      await onEvCommit();
      break;
    case "shadows":
      shadowsLocal.value = 0;
      await onShadowsCommit();
      break;
    case "highlights":
      highlightsLocal.value = 0;
      await onHighlightsCommit();
      break;
    case "contrast":
      contrastLocal.value = 1;
      await onContrastCommit();
      break;
    case "saturation":
      saturationLocal.value = 1;
      await onSaturationCommit();
      break;
  }
}

// ---------- 快捷键改键（界面文案不说「录制」——用户 2026-10-30 指出该词易误解为录屏；
// 下方注释与变量名沿用 recording 指「已点按钮、正在等你按下新键」这一状态） ----------

/** 热键行内淡红提示（三键各一，渲染在对应行下方 .hk-warn；不自动消失，成功/取消才清）。
 *  2026-10-29 用户实测「热键被占用时设置页没有提示」的两处根因收口：
 *  ① 旧反馈只走顶部 .notice 条——淡绿底（不区分错误）、3.2s 自动消失、位于滚动区顶部，
 *     用户在页面中下方操作热键行时根本看不到；② 已被占用的组合（如 Ctrl+Shift+Esc =
 *     任务管理器）按键被占用方消费，**keydown 不会传到本页**（RegisterHotKey 全局热键
 *     吃掉按键），前端无任何事件即无任何反馈。故收口为：行内淡红（就地、常驻）
 *     + 录制期按键观测钩（2026-10-30 主力机制，能点名是哪一组）+ 看门狗与系统保留
 *     组合预检作退化兜底。
 *  Windows 无查询热键占用者的公开接口（PowerToys Keyboard Manager 同样只能报“已被占用”、
 *  给不出占用程序名），文案如实说明不假装能查。 */
const hkWarnEmer = ref("");
/** 主键/连拍键的行内红字已并入 toast（2026-12-06）：观测与提示共用这只不渲染的
 *  接收器，避免 `startHotkeyWatch` 需要 Ref 参数而模板又不再展示它。 */
const hkSink = ref("");

/** 录制期“无按键看门狗”催促提示已移除（2026-11-06 用户需求：不催促按键）：
 *  进入录制后不再超时弹“还在等你按键…”。占用/系统键提示改由观测钩 pollHotkey
 *  按真实捕获给出（hkOccupied / __SYSKEY__ 分支）；无捕获即安静等待，不主动催促。 */

// ---------- 录制期按键观测（PowerToys Keyboard Manager 同源做法 · 2026-10-30） ----------

/** 后端低级键盘钩（WH_KEYBOARD_LL·纯观测零吞键·仅录制期存在）能在系统消费按键**之前**
 *  看到物理按键。用户实机回报（2026-10-29）：按 Ctrl+Shift+Esc 任务管理器直接弹出、
 *  设置页毫无反应——组合已被系统/他程序的全局热键占走时 WM_KEYDOWN 不会投递到本页，
 *  页面自身完全失明，只能靠超时猜。PowerToys 的录制面板能“看见”任意组合，靠的就是
 *  这个上游观测（它并不枚举热键表，Windows 也没有公开的占用者查询）。本钩照此配方：
 *  录制期装卸 + 120ms 轮询取回，钩报出组合且页面自己没收到任何 keydown → 就地淡红点名。 */
const HK_POLL_MS = 120;
let hkObserveOn = false;
/** 本轮是否尝试过 begin_hotkey_observe（2026-11-02）：后端 Raw Input 第二源的开闸
 *  与钩成败解耦，退出时必须无条件调 end 收口（否则第二源泄漏到录制期外）。 */
let hkObserveTried = false;
let hkPollTimer: number | undefined;
let hkPollSeq = 0;
/** 本次改键的观测起点（ms）：早于此的捕获属上一轮残留，一律不认 */
let hkObserveFromMs = 0;
/** 已处理的捕获时间戳（同一捕获只提交/取消一次，不随每拍轮询重复触发）。 */
let hkDoneTs = 0;
/** 本轮已从快照处理过的组合（非空 = 已确指一次捕获，无按键看门狗不再覆写提示）。 */
const hkOccupied = ref("");
/** 当前改键行的淡红目标（三键互斥，同时只改一个；轮询回调写它，避免闭包错行）。 */
let hkWarnCur: Ref<string> | null = null;

/** 仅停轮询（使在途回调作废）：不动后端钩。 */
function stopPoll() {
  hkPollSeq += 1;
  if (hkPollTimer !== undefined) window.clearInterval(hkPollTimer);
  hkPollTimer = undefined;
}

/** 停轮询 + 请求后端卸钩/关闸（幂等；取消/提交/关窗/页面销毁均调）。
 *  只要尝试过 begin 就必须调 end：即使钩自检不可用（返回 false），后端仍开着
 *  Raw Input 观测闸（点名第二源），收口全在 end 里。 */
function stopHotkeyWatch() {
  stopPoll();
  if (hkObserveOn || hkObserveTried) {
    hkObserveOn = false;
    hkObserveTried = false;
    void invoke("end_hotkey_observe").catch((e) =>
      flog(`[settings] 卸载按键观测钩失败: ${String(e)}`, "error"),
    );
  }
}

/** 进入改键：装观测通道 + 起轮询。钩装不上（后端返回 false）不报错——后端
 *  Raw Input 第二源（2026-11-02）仍会开闸发布捕获，轮询照起，点名不挂在钩链上；
 *  吞键则随钩不可用而禁用，看门狗仍在兜底。
 *  此处**不先卸后装**（只停轮询）：begin 自身幂等重入并清零现场，而“卸+装”两异步命令
 *  到达顺序无保证（一旦 OFF 落在 ON 之后，本轮全程无观测）。 */
async function startHotkeyWatch(warn: Ref<string>) {
  stopPoll();
  hkWarnCur = warn;
  hkOccupied.value = "";
  hkObserveTried = true;
  try {
    hkObserveOn = await invoke<boolean>("begin_hotkey_observe");
  } catch (e) {
    flog(`[settings] 装按键观测钩失败: ${String(e)}`, "error");
    hkObserveTried = false;
    return;
  }
  // 观测快照有两个源（钩/Raw Input），只要尝试过装通道就起轮询：begin 返回 false
  // 仅意味着钩侧不可用（不吞键），Raw Input 第二源仍发布快照，提交/点名不挂钩链。
  // 起锚：此刻前的捕获属上一轮残留，一律不认。
  hkObserveFromMs = Date.now();
  hkDoneTs = 0;
  const seq = hkPollSeq;
  hkPollTimer = window.setInterval(() => void pollHotkey(seq), HK_POLL_MS);
}

/** 轮询一拍（快照驱动·2026-11-05 重构）：E3 吞键后可录主键的按下被拦在钩上层、DOM 收
 *  不到，故改键的提交/取消全部由观测快照（hotkey_observation 文本）驱动。旧“钩报组合 +
 *  页面没收到 keydown = 被占用”判据自相矛盾（吞键后每个键都没到页面 → 全被误报占用、
 *  且永远提交不出去），已删。新判据：快照里每条新捕获就是用户按下的那一组（钩已吞下，
 *  不会再触发系统/本软件热键）→ 直接提交 set_*，由 RegisterHotKey 成败作全系统权威占用
 *  判定：成功=改键完成；失败=后端回滚旧键并返回“「X」注册失败（可能被其他应用占用）”，
 *  就地淡红点名。text=="Esc" 为取消手势；裸键（无 Ctrl/Alt/Shift/Win 修饰）/ 命中本软件
 *  另外两键 → 就地说明并留在录制态等下一组；其余全开放（含 Win / 任意主键）直接提交。 */
async function pollHotkey(seq: number) {
  if (seq !== hkPollSeq) return;
  let ts = 0;
  let text = "";
  try {
    [ts, text] = await invoke<[number, string]>("hotkey_observation");
  } catch (e) {
    flog(`[settings] 读取按键观测失败: ${String(e)}`, "error");
    stopHotkeyWatch();
    return;
  }
  // 无捕获 / 已处理过这一条 / 早于本轮起点（上一轮残留）→ 不动，等下一拍
  if (seq !== hkPollSeq || !text || ts === hkDoneTs || ts < hkObserveFromMs) return;
  hkDoneTs = ts; // 认领：同一捕获只处理一次（提交/取消/说明均不再重复触发）
  // 系统功能键中性信号（子进程吞到注入组合，如 PrtSc→系统截图）：只提示、不提交注册。
  if (text === "__SYSKEY__") {
    const msg =
      "刚按的是系统功能键（如 PrtSc 系统截图），已被系统占用、无法设为热键；已为你拦下、不会弹出。请换一组";
    if (hkWarnCur) hkWarnCur.value = msg;
    showError(msg);
    return;
  }
  hkOccupied.value = text; // 本轮已确指组合：无按键看门狗不再覆写这条更准的提示
  flog(`[settings] 观测捕获 ${text} ts=${ts} → 快照驱动提交/取消`);

  // 裸 Esc = 取消当前录制（三键互斥，同时只录一个）
  if (text === "Esc") {
    if (emergencyRecording.value) void cancelEmergencyRecording();
    else if (burstRecording.value) void cancelBurstRecording();
    else if (recording.value) void cancelRecording();
    return;
  }
  // 命中本软件“另外两键”（改键期只注销了当前这一键，另两键仍注册着 → 提交必失败）：
  // 精确点名，避免笼统报“被其他应用占用”（对应真实的自占用，非硬编码黑名单）。
  const own = ownHotkeyOwner(text);
  if (own) {
    const msg = `${text} 正是本软件当前的${own}：按下它只会触发那一键，改不了这里——请换一组，或先改完那一键`;
    if (hkWarnCur) hkWarnCur.value = msg;
    showError(msg);
    return;
  }
  // 裸键安全门（一刀切·与后端 has_modifier 同口径）：热键须至少含一个修饰键，否则就地
  // 说明并留在录制态等下一组（裸 PrtSc/F5/字母键会系统级劫持正常输入，一律拒）。
  const hkMods = ["Ctrl", "Alt", "Shift", "Win"];
  if (!text.split("+").some((p) => hkMods.includes(p))) {
    const msg = "热键需至少包含一个修饰键（Ctrl/Alt/Shift/Win），请换一组";
    if (hkWarnCur) hkWarnCur.value = msg;
    showError(msg);
    return;
  }
  // 其余全开放直接提交（含 Win 修饰 / 任意主键）：能否设成由后端 set_* 的 RegisterHotKey
  // 成败作全系统权威占用判定——成功=改键完成；失败=回滚旧键并返回“「X」注册失败（可能被
  // 其他应用占用）”，commit* 就地淡红点名。不再前端硬编码黑名单预拦。
  if (emergencyRecording.value) void commitEmergencyRecording(text);
  else if (burstRecording.value) void commitBurstRecording(text);
  else if (recording.value) void commitRecording(text);
}

/** 命中本软件“另外两键”则返回其名称（三键文本与后端 display 同格式，直接比字）；否则 null。
 *  当前正录的那一键已被 begin_*_recording 注销，重选同一组是合法的（交给 set_* 正常注册），
 *  故排除在“占用”之外——只点名仍注册着的另外两键（提交必失败，笼统报“被其他应用占用”会误导）。 */
function ownHotkeyOwner(text: string): string | null {
  const s = settings.value;
  if (!recording.value && text === s.hotkey) return "全局截图热键";
  if (!burstRecording.value && text === s.burstHotkey) return "连拍热键";
  if (!emergencyRecording.value && text === s.emergencyHotkey) return "强制退出热键";
  return null;
}

/** Windows 保留组合预检已删（2026-11-06 全开放·纯动态判定）：能否设成不再前端硬编码
 *  黑名单预判，一律交给后端 set_* 的 RegisterHotKey 成败作权威占用判定（系统保留组合
 *  注册会失败 → 报“可能被占用”）。 */

/** 录制中标志：进入录制时旧键已注销（begin_hotkey_recording，防按下旧键
 * 自触发唤起会话），keydown 捕获新组合；Esc / 再点按钮取消（恢复旧键）。 */
const recording = ref(false);
/** 录制前旧键文本（取消录制时 set_hotkey 恢复） */
let oldHotkey = "";
/** 连拍热键录制中标志（连拍全案 §4）：与主键 recording 互斥（同时只录一个）。 */
const burstRecording = ref(false);
/** 连拍键录制前旧键文本（取消录制时 set_burst_hotkey 恢复） */
let oldBurstHotkey = "";

/** 进入录制：注销旧键（防录制期间按下旧键唤起会话——设置窗打开时热键仍在
 * 注册），观测快照驱动提交新组合。 */
async function startRecording() {
  burstRecording.value = false; // 互斥：关掉可能正在进行的连拍键录制
  emergencyRecording.value = false; // 互斥：同理（三键同时只录一个）
  oldHotkey = await invoke<string>("begin_hotkey_recording").catch((e) => {
    flog(`[settings] 进入录制失败: ${String(e)}`, "error");
    return settings.value.hotkey;
  });
  recording.value = true;
  void startHotkeyWatch(hkSink);
}

/** 进入连拍键录制：注销当前连拍键（防录制期按下连拍键触发连拍）。 */
async function startBurstRecording() {
  recording.value = false; // 互斥
  emergencyRecording.value = false; // 互斥
  oldBurstHotkey = await invoke<string>("begin_burst_recording").catch((e) => {
    flog(`[settings] 进入连拍键录制失败: ${String(e)}`, "error");
    return settings.value.burstHotkey;
  });
  burstRecording.value = true;
  void startHotkeyWatch(hkSink);
}

/** 取消连拍键录制：恢复旧连拍键。 */
async function cancelBurstRecording() {
  burstRecording.value = false;
  stopHotkeyWatch();
  try {
    await invoke("set_burst_hotkey", { hotkey: oldBurstHotkey });
    settings.value.burstHotkey = oldBurstHotkey;
  } catch (e) {
    flog(`[settings] 恢复旧连拍键失败: ${String(e)}`, "error");
    showError("恢复原连拍热键失败", String(e));
  }
}

/** 完成连拍键录制：set_burst_hotkey（后端防撞/回滚，失败行内淡红提示）。
 *  text 直接取自观测快照（pollHotkey 已过滤 Win/Esc/自有键）。 */
async function commitBurstRecording(text: string) {
  burstRecording.value = false;
  stopHotkeyWatch();
  try {
    await invoke("set_burst_hotkey", { hotkey: text });
    settings.value.burstHotkey = text;
    showNotice(`连拍热键已改为 ${text}`);
  } catch (e) {
    settings.value.burstHotkey = oldBurstHotkey;
    flog(`[settings] 连拍键改绑失败: ${String(e)}`, "error");
    showError("操作失败", String(e));
  }
}
// ---------- 强制退出（整软件强退；普通退出用 Esc） ----------

/** 强制退出热键录制中标志：与主键/连拍键 recording 互斥（同时只录一个）。 */
const emergencyRecording = ref(false);
/** 应急键录制前旧键文本（取消录制时 set_emergency_hotkey 恢复） */
let oldEmergencyHotkey = "";
/** 应急键本次注册是否成功（防坑③：启动/换绑时被系统或其他应用占用→行内淡红提示）。 */
const emergRegistered = ref(true);
/** 恢复失败已用 toast 说明时，抑制同一事件的红色行内重复。 */
const emergToastOnly = ref(false);

/** 拉取注册态（仅切入「系统」tab 时调，轻量 sync 命令）。 */
async function loadEmerStatus() {
  try {
    emergRegistered.value = await invoke<boolean>("emergency_hotkey_status");
  } catch (e) {
    flog(`[settings] 读取强制退出注册态失败: ${String(e)}`, "error");
  }
}

/** 进入应急键录制：注销当前应急键（否则录制期按下应急键会把设置窗自身藏掉、
 * 录制彻底中断）。 */
async function startEmergencyRecording() {
  recording.value = false;
  burstRecording.value = false; // 互斥
  hkWarnEmer.value = "";
  emergToastOnly.value = false;
  oldEmergencyHotkey = await invoke<string>("begin_emergency_recording").catch((e) => {
    flog(`[settings] 进入强制退出键录制失败: ${String(e)}`, "error");
    return settings.value.emergencyHotkey;
  });
  emergencyRecording.value = true;
  void startHotkeyWatch(hkWarnEmer);
}

/** 取消应急键录制：只恢复旧键，不走换绑/落盘。 */
async function cancelEmergencyRecording() {
  emergencyRecording.value = false;
  stopHotkeyWatch();
  hkWarnEmer.value = "";
  emergToastOnly.value = false;
  try {
    await invoke("restore_emergency_hotkey", { hotkey: oldEmergencyHotkey });
    settings.value.emergencyHotkey = oldEmergencyHotkey;
  } catch (e) {
    flog(`[settings] 恢复旧强制退出键失败: ${String(e)}`, "error");
    hkWarnEmer.value = "";
    emergToastOnly.value = true;
    showError("恢复原强制退出热键失败，请重新设置", String(e));
  }
  await loadEmerStatus();
}

/** 完成应急键录制：set_emergency_hotkey（后端修饰键硬门/防撞/回滚）。
 *  text 直接取自观测快照；Windows 保留组合预检已前移到 pollHotkey（命中不进入此函数）。 */
async function commitEmergencyRecording(text: string) {
  emergencyRecording.value = false;
  stopHotkeyWatch();
  emergToastOnly.value = false;
  try {
    await invoke("set_emergency_hotkey", { hotkey: text });
    settings.value.emergencyHotkey = text;
    hkWarnEmer.value = "";
    showNotice(`强制退出热键已改为 ${text}`);
  } catch (e) {
    settings.value.emergencyHotkey = oldEmergencyHotkey;
    flog(`[settings] 强制退出键改绑失败: ${String(e)}`, "error");
    hkWarnEmer.value = `${String(e)}（旧键已回滚，仍可触发）`;
    showError("操作失败", String(e));
  }
  await loadEmerStatus();
}

/** 取消录制：恢复旧键（set_hotkey 同键跳过注销直接重注册）。 */
async function cancelRecording() {
  recording.value = false;
  stopHotkeyWatch();
  try {
    await invoke("set_hotkey", { hotkey: oldHotkey });
    settings.value.hotkey = oldHotkey;
  } catch (e) {
    flog(`[settings] 恢复旧键失败: ${String(e)}`, "error");
    showError("恢复原热键失败", String(e));
  }
}

/** 完成录制：set_hotkey（后端注销旧注册新，失败回滚旧键 + 行内淡红提示冲突）。
 *  text 直接取自观测快照（pollHotkey 已过滤 Win/Esc/自有键）；set_hotkey 的
 *  RegisterHotKey 成败即权威占用判据，失败文案已含“可能被其他应用占用”。 */
async function commitRecording(text: string) {
  recording.value = false;
  stopHotkeyWatch();
  try {
    await invoke("set_hotkey", { hotkey: text });
    settings.value.hotkey = text;
    showNotice(`热键已改为 ${text}`);
  } catch (e) {
    settings.value.hotkey = oldHotkey; // 后端已回滚旧键，显示恢复
    flog(`[settings] 改键失败: ${String(e)}`, "error");
    showError("操作失败", String(e));
  }
}

function onKeydown(e: KeyboardEvent) {
  // 录制期：可录主键的按下已被观测钩吞在钩上层（E3），改由快照驱动提交/取消
  // （pollHotkey）；DOM 这里只会收到修饰键（Ctrl/Alt/Shift 不可录、不被吞），一律拦下
  // 不冒泡（防触发页面其他快捷键），不做任何提交——提交真源是观测快照，不是 DOM。
  // 钩装不上时 Raw Input 第二源仍发布快照，提交/取消照常；两源皆失效才退回无按键看门狗。
  if (recording.value || burstRecording.value || emergencyRecording.value) {
    e.preventDefault();
    e.stopPropagation();
    return;
  }
  if (e.key === "Escape") void exitAll();
}

// ---------- 应用名单（新方案 7.x：INV 白/黑名单 + 候选清单） ----------

/** 改名编辑态：null=无编辑，{list, index} 指向名单条目（点名字进入改名）；
 * index 为对应清单（白/黑/候选）在 settings 中的原始索引 */
const editing = ref<null | { list: "white" | "black" | "cand"; index: number }>(null);
const editName = ref("");
let renameInputEl: HTMLInputElement | null = null;
/** 编辑 input 元素捕获（v-if 渲染时回填，nextTick 后 focus/select） */
function setRenameInput(el: unknown) {
  renameInputEl = (el as HTMLInputElement) || null;
}

/** 候选清单搜索词 + 勾选集合（exe 名为键，后端去重保证唯一） */
const candSearch = ref("");
const selectedCandidates = ref<string[]>([]);

/** 白/黑名单勾选集合（2026-10-29 批量操作）：与候选同构，exe 名为键 */
const selectedWhite = ref<string[]>([]);
const selectedBlack = ref<string[]>([]);

/** 弹入阶段（2026-10-29 用户要求「像 Windows 官方窗口那样弹出、要缩放」）：
 *   idle    = 常态（无动画类，完整可见）
 *   pre     = prewarm 阶段就置「全透明 + 92%」——此刻窗口仍隐藏，ShowWindow 首帧
 *             画出来就是透明的，避免「先闪一帧完整内容再淡入」的诡异闪动；
 *   playing = settings-shown 时挂动画类，整窗 200ms 微缩放淡入。
 * 必须在 setup 顶层（模板要读）。 */
type PopStage = "idle" | "pre" | "playing" | "closing";
const popStage = ref<PopStage>("idle");
function onPopAnimEnd() {
  if (popStage.value === "playing") popStage.value = "idle";
}

/** 全选状态（全选作用于完整列表，不受搜索过滤影响——批量治理语义） */
const allWhiteSelected = computed(
  () =>
    settings.value.invWhitelist.length > 0 &&
    selectedWhite.value.length === settings.value.invWhitelist.length
);
const allBlackSelected = computed(
  () =>
    settings.value.invBlacklist.length > 0 &&
    selectedBlack.value.length === settings.value.invBlacklist.length
);
const allCandidatesSelected = computed(
  () =>
    settings.value.candidates.length > 0 &&
    selectedCandidates.value.length === settings.value.candidates.length
);

/** 名单条目勾选切换（白/黑名单，与候选 toggleSelectCandidate 同构） */
function toggleSelectList(list: "white" | "black", exe: string) {
  const sel = list === "white" ? selectedWhite : selectedBlack;
  sel.value = sel.value.includes(exe)
    ? sel.value.filter((c) => c !== exe)
    : [...sel.value, exe];
}

/** 全选/取消全选切换（点满即清空；白/黑名单无搜索，候选全选作用完整列表） */
function toggleAllList(list: "white" | "black" | "cand") {
  const all =
    list === "white"
      ? settings.value.invWhitelist.map((e) => e.exe)
      : list === "black"
        ? settings.value.invBlacklist.map((e) => e.exe)
        : settings.value.candidates.map((e) => e.exe);
  const sel =
    list === "white" ? selectedWhite : list === "black" ? selectedBlack : selectedCandidates;
  sel.value = sel.value.length === all.length && all.length > 0 ? [] : all;
  if (list === "cand") confirmDelete.value = false; // 候选全选/清空后二次确认复位
}

/** 批量删除二次确认（3.2s 未确认自动复位） */
const confirmDelete = ref(false);
let confirmTimer: number | undefined;

const filteredCandidates = computed(() => {
  const q = candSearch.value.trim().toLowerCase();
  if (!q) return settings.value.candidates;
  return settings.value.candidates.filter(
    (c) =>
      c.exe.toLowerCase().includes(q) || (c.alias ?? "").toLowerCase().includes(q)
  );
});

/** 候选条目在完整清单中的索引（改名定位用；搜索过滤视图下按 exe 键定位） */
function candIndexOf(c: { exe: string }): number {
  return settings.value.candidates.findIndex((x) => x.exe === c.exe);
}

/** 名单是否已含同名应用（大小写不敏感，与后端 exe_key 匹配同口径） */
function listHas(list: string[], exe: string): boolean {
  const k = exe.trim().toLowerCase();
  return list.some((e) => e.toLowerCase() === k);
}

/** 「＋ 添加」：打开系统文件选择器选应用 exe（用户裁定 2026-10-12：不手输
 * 名字防打错——exe 名与应用显示名常不一致如 launcher.exe/YuanShen.exe）。
 * 后端返回所选文件名（file_stem，与运行时进程识别 window_process_name 同
 * 口径，作为名单匹配键）。取消静默；结束恢复设置窗焦点（失焦豁免配套）。 */
async function pickExeAndAdd(kind: "white" | "black") {
  try {
    const stem = await invoke<string | null>("pick_exe_file");
    if (stem) await addExe(kind, stem);
  } catch (e) {
    flog(`[settings] 选择 exe 失败: ${String(e)}`, "error");
    showError(`选择失败`, String(e));
  } finally {
    void win.setFocus().catch(() => {});
  }
}

/** 名单添加（exe 名来自文件选择器）：走后端 inv_add_exe 原子读-改-写——映射/
 * 不映射互斥拦截 + 候选清单联动（2026-10-12 用户裁定「加到名单就把候选清除」）统一
 * 后端处理，与提示条入口同口径，消除双入口逻辑分叉。 */
async function addExe(kind: "white" | "black", name: string) {
  try {
    await invoke("inv_add_exe", { kind, exe: name });
    // inv_add_exe 不回读设置（只返回 Ok/Err）：成功后再拉一次全量设置刷新
    // 名单/候选列表 UI（与 patchSettings 同口径「以后端为准」）
    settings.value = await invoke<SettingsShape>("get_settings");
    showNotice(
      kind === "white"
        ? `已加入映射名单：${name}`
        : `已加入不映射名单：${name}`
    );
  } catch (e) {
    showError("操作失败", String(e));
  }
}

/** 候选清单项移入映射/不映射名单（2026-10-12 用户需求）：从候选移除 + 加入目标
 * 名单（继承候选里的别名）；互斥冲突拦截。 */
async function moveCandidateTo(kind: "white" | "black", exe: string) {
  const cand = settings.value.candidates.find((c) => c.exe === exe);
  if (kind === "white") {
    if (listHas(settings.value.invWhitelist.map((e) => e.exe), exe)) {
      showNotice(`${exe} 已在映射名单`);
      return;
    }
    if (listHas(settings.value.invBlacklist.map((e) => e.exe), exe)) {
      showNotice(`${exe} 已在不映射名单，不能同时加映射名单`);
      return;
    }
    await patchSettings({
      candidates: settings.value.candidates.filter((c) => c.exe !== exe),
      invWhitelist: [
        ...settings.value.invWhitelist,
        { exe, alias: cand?.alias ?? null },
      ],
    });
    selectedCandidates.value = selectedCandidates.value.filter((c) => c !== exe);
    showNotice(`已移入映射名单：${exe}`);
  } else {
    if (listHas(settings.value.invBlacklist.map((e) => e.exe), exe)) {
      showNotice(`${exe} 已在不映射名单`);
      return;
    }
    if (listHas(settings.value.invWhitelist.map((e) => e.exe), exe)) {
      showNotice(`${exe} 已在映射名单，不能同时加不映射名单`);
      return;
    }
    await patchSettings({
      candidates: settings.value.candidates.filter((c) => c.exe !== exe),
      invBlacklist: [...settings.value.invBlacklist, { exe, alias: cand?.alias ?? null }],
    });
    selectedCandidates.value = selectedCandidates.value.filter((c) => c !== exe);
    showNotice(`已移入不映射名单：${exe}`);
  }
}

/** 进入改名：编辑框预填当前显示名（别名或原名），nextTick 后 focus 全选 */
function startRename(list: "white" | "black" | "cand", i: number) {
  const entry =
    list === "white"
      ? settings.value.invWhitelist[i]
      : list === "black"
        ? settings.value.invBlacklist[i]
        : settings.value.candidates[i];
  if (!entry) return;
  editing.value = { list, index: i };
  editName.value = entry.alias || entry.exe;
  void nextTick(() => {
    renameInputEl?.focus();
    renameInputEl?.select();
  });
}

/** 提交改名：空名或改回原名 → alias 置 null（只显示原名，不弱化显示原名）。
 * 匹配恒用 exe，别名纯展示。enter/blur 双入口，editing 置 null 后二次触发
 * 直接返回（防重复提交）。 */
async function commitRename() {
  const ed = editing.value;
  if (!ed) return;
  editing.value = null; // 先复位：enter/blur 双入口二次触发直接返回（防重复提交）
  if (ed.list === "white") {
    const list = settings.value.invWhitelist;
    const entry = list[ed.index];
    if (!entry) return;
    const raw = editName.value.trim();
    const alias = raw && raw !== entry.exe ? raw : null;
    if (alias === entry.alias) return; // 无变化不 patch
    await patchSettings({
      invWhitelist: list.map((e, idx) => (idx === ed.index ? { ...e, alias } : e)),
    });
    showNotice(alias ? `已改名：${alias}` : `已恢复原名：${entry.exe}`);
  } else if (ed.list === "black") {
    const list = settings.value.invBlacklist;
    const entry = list[ed.index];
    if (!entry) return;
    const raw = editName.value.trim();
    const alias = raw && raw !== entry.exe ? raw : null;
    if (alias === entry.alias) return; // 无变化不 patch
    await patchSettings({
      invBlacklist: list.map((e, idx) => (idx === ed.index ? { ...e, alias } : e)),
    });
    showNotice(alias ? `已改名：${alias}` : `已恢复原名：${entry.exe}`);
  } else {
    const list = settings.value.candidates;
    const entry = list[ed.index];
    if (!entry) return;
    const raw = editName.value.trim();
    const alias = raw && raw !== entry.exe ? raw : null;
    if (alias === entry.alias) return; // 无变化不 patch
    await patchSettings({
      candidates: list.map((e, idx) => (idx === ed.index ? { ...e, alias } : e)),
    });
    showNotice(alias ? `已改名：${alias}` : `已恢复原名：${entry.exe}`);
  }
}

/** 移出映射名单 = 移入候选清单（2026-10-12 用户裁定：不直接消失，防丢条目）；
 * 别名保留带入候选；候选已含同名 → 不重复追加（保留候选现有条目）。 */
async function removeWhitelist(i: number) {
  const entry = settings.value.invWhitelist[i];
  if (!entry) return;
  const inCand = settings.value.candidates.some(
    (c) => c.exe.toLowerCase() === entry.exe.toLowerCase()
  );
  const patch: Partial<SettingsShape> = {
    invWhitelist: settings.value.invWhitelist.filter((_, idx) => idx !== i),
  };
  if (!inCand) {
    patch.candidates = [...settings.value.candidates, { exe: entry.exe, alias: entry.alias }];
  }
  await patchSettings(patch);
  showNotice(
    inCand
      ? `已移出映射名单（候选已有）：${entry.exe}`
      : `已移出映射名单 → 候选清单：${entry.exe}`
  );
}

/** 移出不映射名单 = 移入候选清单（同 removeWhitelist 语义：不直接消失，别名保留带入） */
async function removeBlacklist(i: number) {
  const entry = settings.value.invBlacklist[i];
  if (!entry) return;
  const inCand = settings.value.candidates.some(
    (c) => c.exe.toLowerCase() === entry.exe.toLowerCase()
  );
  const patch: Partial<SettingsShape> = {
    invBlacklist: settings.value.invBlacklist.filter((_, idx) => idx !== i),
  };
  if (!inCand) {
    patch.candidates = [...settings.value.candidates, { exe: entry.exe, alias: entry.alias }];
  }
  await patchSettings(patch);
  showNotice(
    inCand
      ? `已移出不映射名单（候选已有）：${entry.exe}`
      : `已移出不映射名单 → 候选清单：${entry.exe}`
  );
}

function toggleSelectCandidate(exe: string) {
  selectedCandidates.value = selectedCandidates.value.includes(exe)
    ? selectedCandidates.value.filter((c) => c !== exe)
    : [...selectedCandidates.value, exe];
  confirmDelete.value = false;
}

/** 候选清单单项彻底移除（仅移出清单，不碰文件——安全边界 7.5） */
async function removeCandidate(exe: string) {
  selectedCandidates.value = selectedCandidates.value.filter((c) => c !== exe);
  await patchSettings({
    candidates: settings.value.candidates.filter((c) => c.exe !== exe),
  });
  showNotice(`已从候选清单移除：${exe}（仅移出清单，未删除任何文件）`);
}

/** 批量删除选中：首次点击进入二次确认，3.2s 内再点执行 */
async function removeSelectedCandidates() {
  if (selectedCandidates.value.length === 0) return;
  if (!confirmDelete.value) {
    confirmDelete.value = true;
    window.clearTimeout(confirmTimer);
    confirmTimer = window.setTimeout(() => (confirmDelete.value = false), 3200);
    return;
  }
  const sel = selectedCandidates.value;
  confirmDelete.value = false;
  window.clearTimeout(confirmTimer);
  selectedCandidates.value = [];
  await patchSettings({
    candidates: settings.value.candidates.filter((c) => !sel.includes(c.exe)),
  });
  showNotice(`已从候选清单移除 ${sel.length} 项（仅移出清单，未删除任何文件）`);
}

/** 批量移出映射名单 → 候选（2026-10-29）：与单项 ↩ 同语义——别名保留带入，
 * 候选已有同名则跳过追加（不重复）；纯前端一次 patch 原子完成。 */
async function moveSelectedWhiteToCandidates() {
  const sel = selectedWhite.value;
  if (sel.length === 0) return;
  const entries = settings.value.invWhitelist.filter((e) => sel.includes(e.exe));
  const candKeys = settings.value.candidates.map((c) => c.exe.toLowerCase());
  const addBack = entries.filter((e) => !candKeys.includes(e.exe.toLowerCase()));
  await patchSettings({
    invWhitelist: settings.value.invWhitelist.filter((e) => !sel.includes(e.exe)),
    candidates: [
      ...settings.value.candidates,
      ...addBack.map((e) => ({ exe: e.exe, alias: e.alias })),
    ],
  });
  const dup = entries.length - addBack.length;
  selectedWhite.value = [];
  showNotice(
    dup > 0
      ? `已移出映射名单 ${entries.length} 项 → 候选（${dup} 项候选已有，跳过追加）`
      : `已移出映射名单 ${entries.length} 项 → 候选清单`
  );
}

/** 批量移出不映射名单 → 候选（同 moveSelectedWhiteToCandidates 语义） */
async function moveSelectedBlackToCandidates() {
  const sel = selectedBlack.value;
  if (sel.length === 0) return;
  const entries = settings.value.invBlacklist.filter((e) => sel.includes(e.exe));
  const candKeys = settings.value.candidates.map((c) => c.exe.toLowerCase());
  const addBack = entries.filter((e) => !candKeys.includes(e.exe.toLowerCase()));
  await patchSettings({
    invBlacklist: settings.value.invBlacklist.filter((e) => !sel.includes(e.exe)),
    candidates: [
      ...settings.value.candidates,
      ...addBack.map((e) => ({ exe: e.exe, alias: e.alias })),
    ],
  });
  const dup = entries.length - addBack.length;
  selectedBlack.value = [];
  showNotice(
    dup > 0
      ? `已移出不映射名单 ${entries.length} 项 → 候选（${dup} 项候选已有，跳过追加）`
      : `已移出不映射名单 ${entries.length} 项 → 候选清单`
  );
}

/** 候选批量移入映射/不映射名单（2026-10-29）：与单项 moveCandidateTo 同语义——
 * 已在目标名单或对方名单的条目跳过（互斥守恒），别名保留带入，一次 patch 原子完成。 */
async function moveSelectedCandidatesTo(kind: "white" | "black") {
  const sel = selectedCandidates.value;
  if (sel.length === 0) return;
  const targetList =
    kind === "white" ? settings.value.invWhitelist : settings.value.invBlacklist;
  const otherList =
    kind === "white" ? settings.value.invBlacklist : settings.value.invWhitelist;
  const targetKeys = targetList.map((e) => e.exe.toLowerCase());
  const otherKeys = otherList.map((e) => e.exe.toLowerCase());
  const ok = sel.filter(
    (exe) =>
      !targetKeys.includes(exe.toLowerCase()) && !otherKeys.includes(exe.toLowerCase())
  );
  const moved = ok.map((exe) => {
    const cand = settings.value.candidates.find((c) => c.exe === exe);
    return { exe, alias: cand?.alias ?? null };
  });
  if (moved.length === 0) {
    showNotice("所选应用均已在名单中（冲突跳过）");
    return;
  }
  if (kind === "white") {
    await patchSettings({
      candidates: settings.value.candidates.filter((c) => !ok.includes(c.exe)),
      invWhitelist: [...targetList, ...moved],
    });
  } else {
    await patchSettings({
      candidates: settings.value.candidates.filter((c) => !ok.includes(c.exe)),
      invBlacklist: [...targetList, ...moved],
    });
  }
  const skipped = sel.length - moved.length;
  selectedCandidates.value = selectedCandidates.value.filter((c) => !ok.includes(c));
  showNotice(
    `已移入${kind === "white" ? "映射" : "不映射"}名单 ${moved.length} 项` +
      (skipped > 0 ? `（${skipped} 项已在名单，跳过）` : "")
  );
}

// ---------- 存储页操作 ----------

/** 更改保存目录：系统文件夹选择器（后端前置 30s 失焦豁免防误关）——
 * 对话框关闭后 setFocus 恢复焦点（取消也恢复：豁免后焦点不回来自家，
 * 「失焦即关」语义会失效）。 */
async function pickDir() {
  try {
    const dir = await invoke<string | null>("pick_save_dir");
    if (dir) {
      await patchSettings({ saveDir: dir });
      showNotice(`保存目录已更改：${dir}`);
    }
  } catch (e) {
    flog(`[settings] 选择目录失败: ${String(e)}`, "error");
    showError(`选择目录失败`, String(e));
  } finally {
    void win.setFocus().catch(() => {});
  }
}

// ---------- 开机自启（v9.0 2.1，P3）：计划任务开关 + UAC 提权路径 ----------

/** 开机自启开关态（get_autostart 初始化；任务不存在/查询失败 = 关） */
const autostartEnabled = ref(false);

/** 回读后端计划任务状态（打开设置窗/开关操作后调用，以后端为准） */
async function refreshAutostart() {
  try {
    autostartEnabled.value = (await invoke<boolean | null>("get_autostart")) ?? false;
  } catch (e) {
    flog(`[settings] 查询开机自启状态失败: ${String(e)}`, "error");
  }
}

/** UAC 提权后轮询等状态落地（提权子进程创建/删除计划任务需数秒：UAC 交互 +
 * schtasks 子进程；500ms 周期，30 次≈15s 上限；轮询读取以后端为准） */
async function pollAutostart(target: boolean) {
  for (let i = 0; i < 30; i++) {
    await new Promise((r) => setTimeout(r, 500));
    try {
      const cur = (await invoke<boolean | null>("get_autostart")) ?? false;
      if (cur === target) {
        autostartEnabled.value = cur;
        showNotice(target ? "开机自启已开启" : "开机自启已关闭");
        return;
      }
    } catch (e) {
      flog(`[settings] 开机自启轮询失败: ${String(e)}`, "error");
    }
  }
  // 超时：以查询为准收敛 + 提示（用户可能取消了 UAC 授权）
  await refreshAutostart();
  showNotice("未检测到状态变化（可能取消了 UAC 授权）");
}

/** 开机自启开关点击：管理员直接生效；普通权限经 UAC 提权子进程（后端返回
 * "elevated"）后轮询等落地；用户取消 UAC → 后端 Err（状态不变） */
async function toggleAutostart() {
  const target = !autostartEnabled.value;
  try {
    const res = await invoke<string>("set_autostart", { enabled: target });
    if (res === "applied") {
      autostartEnabled.value = target;
      showNotice(target ? "开机自启已开启" : "开机自启已关闭");
    } else {
      showNotice("等待 UAC 授权…");
      await pollAutostart(target);
    }
  } catch (e) {
    // 用户取消 UAC（SE_ERR_ACCESSDENIED）或 schtasks 失败：回读对齐后端真态
    await refreshAutostart();
    showError(`开机自启设置失败`, String(e));
  }
}

// ---------- 样本预览：SDR 缩略图 ----------
// 后端按当前参数合成小尺寸 RGBA，canvas putImageData；无「当前/选中」概念。

/** 样本列表（preview_add_sample 协议回填） */
const samples = ref<{ id: number; path: string; name: string; w: number; h: number }[]>([]);

/** 预览：优先 WebGL2（纹理一次上传，滑块只改 uniform）；不可用时回退 CPU RGBA。 */
let thumbSeq = 0;
let useGpu = true;
let gpuRaf = 0;
const previewEpoch = ref(0);
const canvasById = new Map<number, HTMLCanvasElement>();
const frameById = new Map<number, { w: number; h: number; data: Uint8ClampedArray }>();
const glById = new Map<number, PreviewGL>();
const texById = new Map<number, PreviewTexture>();

function previewParams() {
  return {
    ev: evLocal.value,
    shadows: shadowsLocal.value,
    highlights: highlightsLocal.value,
    contrast: contrastLocal.value,
    saturation: saturationLocal.value,
  };
}

function renderGpu() {
  if (!useGpu) return;
  const p = previewParams();
  for (const gl of glById.values()) gl.render(p);
}

function schedulePreview() {
  if (useGpu) {
    if (gpuRaf) return;
    gpuRaf = requestAnimationFrame(() => {
      gpuRaf = 0;
      renderGpu();
    });
    return;
  }
  scheduleThumbs();
}

function bindCanvas(id: number, el: unknown) {
  if (!(el instanceof HTMLCanvasElement)) {
    canvasById.delete(id);
    glById.delete(id);
    return;
  }
  canvasById.set(id, el);
  if (!useGpu) {
    drawThumb(id);
    return;
  }
  try {
    let gl = glById.get(id);
    if (!gl) {
      gl = new PreviewGL(el);
      glById.set(id, gl);
    }
    const tex = texById.get(id);
    if (tex) gl.upload(tex);
    renderGpu();
  } catch (e) {
    useGpu = false;
    flog(`[settings] WebGL2 预览不可用，回退 CPU: ${String(e)}`, "warn");
    glById.clear();
    previewEpoch.value++;
    void nextTick(() => scheduleThumbs());
  }
}

async function refreshTextures() {
  if (!useGpu) return;
  try {
    const buf = await invoke<ArrayBuffer>("preview_get_textures_raw");
    const list = parseTexturePacket(buf);
    if (list.length === 0) return;
    texById.clear();
    for (const tex of list) texById.set(tex.id, tex);
    for (const [id, gl] of glById) {
      const tex = texById.get(id);
      if (tex) gl.upload(tex);
    }
    renderGpu();
  } catch (e) {
    useGpu = false;
    flog(`[settings] 纹理上传失败，回退 CPU: ${String(e)}`, "warn");
    previewEpoch.value++;
    void nextTick(() => scheduleThumbs());
  }
}

function drawThumb(id: number) {
  const canvas = canvasById.get(id);
  const frame = frameById.get(id);
  if (!canvas || !frame) return;
  if (canvas.width !== frame.w || canvas.height !== frame.h) {
    canvas.width = frame.w;
    canvas.height = frame.h;
  }
  canvas.getContext("2d")?.putImageData(new ImageData(frame.data, frame.w, frame.h), 0, 0);
}

async function refreshThumbs() {
  const seq = ++thumbSeq;
  try {
    const buf = await invoke<ArrayBuffer>("preview_get_thumbnails_raw");
    if (seq !== thumbSeq) return;
    const dv = new DataView(buf);
    if (buf.byteLength < 8 || dv.getUint32(0, true) !== 0x31545650) return;
    const count = dv.getUint32(4, true);
    const seen = new Set<number>();
    let off = 8;
    for (let i = 0; i < count; i++) {
      const id = Number(dv.getBigInt64(off, true));
      const w = dv.getUint32(off + 8, true);
      const h = dv.getUint32(off + 12, true);
      const len = dv.getUint32(off + 16, true);
      off += 20;
      if (len !== w * h * 4 || off + len > buf.byteLength) break;
      frameById.set(id, { w, h, data: new Uint8ClampedArray(buf, off, len) });
      seen.add(id);
      off += len;
    }
    for (const id of [...frameById.keys()]) {
      if (!seen.has(id)) frameById.delete(id);
    }
    for (const s of samples.value) drawThumb(s.id);
  } catch (e) {
    flog(`[settings] 缩略图刷新失败: ${String(e)}`, "error");
  }
}
/** 缩略图刷新调度（P2：一帧一次 + 单飞，零频率常量）：push 只「标脏」，
 *  合并到下一帧派发（同一帧多次标脏只刷一次）；refreshThumbs 是 async，
 *  其 Promise 即「在途」信号——在途期间再来的标脏只保留最新一份，等它
 *  返回后补发一次（latest-wins），因此刷新永不堆积、空闲期零 IPC。
 *  频率只由 rAF 帧率与后端读取耗时决定，不再用固定目标间隔自校正。 */
const thumbSink = createLatestSink<true>(() => refreshThumbs(), { mode: "frame" });

/** 标记缩略图脏 + 下一帧刷新（无参数：节奏交给帧率与在途状态） */
function scheduleThumbs() {
  thumbSink.push(true);
}

// SDR 缩略图模式：预览由 DOM <img> 承担，不再推原生子窗几何。
watch(tab, () => {
  if (tab.value === "系统") void loadEmerStatus();
}, { flush: "post" });

/** 后端预览真态回填（get_state / preview-restored 共用）：样本列表。 */
function applyPreviewState(p: {
  samples: { id: number; path: string; name: string; w: number; h: number }[];
}) {
  samples.value = p.samples.map((s) => ({
    id: s.id,
    path: s.path,
    name: s.name,
    w: s.w,
    h: s.h,

  }));
  void nextTick(() => {
    schedulePreview();
    void refreshTextures();
  });
}

/** 从后端拉取预览真态回填（设置窗打开/呈现时调用）。 */
async function syncPreviewState() {
  try {
    const st = await invoke<{
      samples: { id: number; path: string; name: string; w: number; h: number }[];
    }>("preview_get_state");
    applyPreviewState(st);
  } catch (e) {
    flog(`[settings] 预览状态回填失败: ${String(e)}`, "error");
  }
}

/** 推送色调映射参数到预览（与保存链同源；模式/滑杆变更实时重渲）。
 * override：拖动中的临时本地值（mode + 五滑杆），预览推送与 update_settings
 * 回读解耦——拖动时用本地 ref 即时跟手，不等落盘回读。 */
function pushPreviewParams(override?: {
  mode?: SettingsShape["toneMapping"];
  ev?: number;
  contrast?: number;
  saturation?: number;
  shadows?: number;
  highlights?: number;
}) {
  const s = settings.value;
  void invoke("preview_set_params", {
    mode: override?.mode ?? s.toneMapping,
    ev: override?.ev ?? s.ev,
    contrast: override?.contrast ?? s.contrast,
    saturation: override?.saturation ?? s.saturation,
    shadows: override?.shadows ?? s.shadows,
    highlights: override?.highlights ?? s.highlights,
  }).catch((e) => flog(`[settings] 预览参数推送失败: ${String(e)}`, "error"));
  schedulePreview();
}

/** 五滑杆 @input rAF 合并实时推预览（一帧 16ms）：用本地值即时跟手，不等
 * 落盘回读；松手 @change 才 patchSettings 写盘（拖动过程不写盘，避免高频
 * 磁盘 IO）。旧 setTimeout 60ms + 后端防抖 40ms 双重节流叠加致总延时 100ms+
 * （2026-10-22 用户反馈「延时这么高」）——rAF 合并 + 后端防抖 16ms，总延时
 * ~43ms（合成实测 11ms/2 张）。 */
let sliderRaf = 0;
function onSliderInput() {
  if (sliderRaf) return;
  sliderRaf = requestAnimationFrame(() => {
    sliderRaf = 0;
    pushPreviewParams({
      ev: evLocal.value,
      contrast: contrastLocal.value,
      saturation: saturationLocal.value,
      shadows: shadowsLocal.value,
      highlights: highlightsLocal.value,
    });
  });
}

/** ⊕ 添加样本：系统文件选择器（JXR/TIFF，多选——2026-10-22 用户「添加
 * 图片支持多选」）→ 后端逐个解码入库 → 前端回填卡片。加图前先推当前
 * 参数，后端以当前 ADJ 渲染。卡片平权，无选中态。 */
async function addSample() {
  try {
    const paths = await invoke<string[] | null>("preview_pick_sample");
    if (!paths || paths.length === 0) return;
    // 先推当前参数/方式（含拖动中的本地滑杆值，不等写盘回读）
    pushPreviewParams({
      ev: evLocal.value,
      contrast: contrastLocal.value,
      saturation: saturationLocal.value,
      shadows: shadowsLocal.value,
      highlights: highlightsLocal.value,
    });
    for (const path of paths) {
      await invoke<number>("preview_add_sample", { path });
    }
    // 回填真实尺寸（w/h）供槽按原图比例定高，避免原生层 contain 黑边。
    await syncPreviewState();
  } catch (e) {
    flog(`[settings] 添加样本失败: ${String(e)}`, "error");
    showError(`添加样本失败`, String(e));
  } finally {
    void win.setFocus().catch(() => {});
  }
}

/** 移除样本：后端删库 + 前端回填；重推全量几何（卡片平权，无当前概念；
 * 刷新样本缩略图）。 */
async function removeSample(id: number) {
  void invoke("preview_remove_sample", { id }).catch((e) =>
    flog(`[settings] 移除样本失败: ${String(e)}`, "error")
  );
  samples.value = samples.value.filter((s) => s.id !== id);
  canvasById.delete(id);
  frameById.delete(id);
  glById.delete(id);
  texById.delete(id);
  void nextTick(() => {
    if (useGpu) void refreshTextures();
    else scheduleThumbs();
  });
}

// ---------- 日志清除（分级保留 spec 改动6） ----------

/** 清除范围：process=WARN+INFO+DEBUG（默认，保留 ERROR 故障证据）/ debug=仅 DEBUG
 * / all=全部含 ERROR（二次确认防误删）。与后端 clear_logs(scope) 契约一致。 */
const clearScope = ref<"process" | "debug" | "all">("process");
/** 「全部」二次确认态：首次点「清除」进入待确认、再次点执行（无原生对话框，贴合自定义玻璃 UI）。 */
const clearArmed = ref(false);

/** 切换清除范围（换范围即解除「全部」待确认态，防跨范围误触发）。 */
function setClearScope(s: "process" | "debug" | "all") {
  clearScope.value = s;
  clearArmed.value = false;
}

/** 清除历史日志（后端保留今天活动文件）：all 含 ERROR 故障证据 → 二次确认。 */
async function clearLogs() {
  const scope = clearScope.value;
  if (scope === "all" && !clearArmed.value) {
    clearArmed.value = true;
    showNotice("再次点击「确认清除全部？」删除全部日志（含 ERROR 故障证据，不可恢复）");
    window.setTimeout(() => (clearArmed.value = false), 4000);
    return;
  }
  clearArmed.value = false;
  try {
    const n = await invoke<number>("clear_logs", { scope });
    showNotice(`已清除 ${n} 个历史日志文件（今天的活动日志保留）`);
  } catch (e) {
    flog(`[settings] 清除日志失败: ${String(e)}`, "error");
    showError(`清除日志失败`, String(e));
  }
}

// ---------- 日志查看（L3 merge UI 2026-10-21） ----------

/** 日志目录路径（存储 tab 展示：dev=项目根 logs/；release=exe 同目录 logs/） */
const logDirPath = ref<string>("");
/** 今天各级日志合并视图（时间线统一，后端截尾 64KB） */
const mergedToday = ref<string>("");
/** 合并加载中（spawn_blocking 多文件读，秒级） */
const mergeLoading = ref(false);

/** 合并视图展开态 */
const logViewOpen = ref(false);

/** 拉取日志目录路径（onMounted 调用一次） */
async function loadLogDir() {
  try {
    logDirPath.value = await invoke<string>("logs_dir_path");
  } catch (e) {
    flog(`[settings] 读取日志目录失败: ${String(e)}`, "error");
  }
}

/** 更改日志保存目录（Feature D·2026-10-27）：系统文件夹选择器（后端前置 30s
 * 失焦豁免防误关）——对话框关闭后 setFocus 恢复焦点（与 pickDir 完全同口径：
 * 取消/失败也恢复，否则「失焦即关」会把设置窗关掉/层级错乱）。 */
async function pickLogDir() {
  try {
    const dir = await invoke<string | null>("pick_log_dir");
    if (dir) {
      await patchSettings({ logDir: dir });
      await loadLogDir();
      showNotice(`日志目录已更改：${dir}`);
    }
  } catch (e) {
    flog(`[settings] 选择日志目录失败: ${String(e)}`, "error");
    showError(`选择日志目录失败`, String(e));
  } finally {
    void win.setFocus().catch(() => {});
  }
}

/** 打开日志文件夹（资源管理器定位到当前日志目录）——Feature D·2026-10-27。 */
async function openLogsDir() {
  try {
    const dir = await invoke<string>("open_logs_dir");
    showNotice(`已打开日志目录：${dir}`);
  } catch (e) {
    flog(`[settings] 打开日志目录失败: ${String(e)}`, "error");
    showError(`打开日志目录失败`, String(e));
  }
}

/** 打开图片保存文件夹（资源管理器定位到当前保存目录）——2026-10-27 按钮
 * 同步：与日志位置「修改+在文件夹中打开」同构（2026-10-27 语义明确化：
 * 「浏览」改名「在文件夹中打开」，消除「浏览=浏览选择」歧义）。 */
async function openSaveDir() {
  try {
    const dir = await invoke<string>("open_save_dir");
    showNotice(`已打开保存目录：${dir}`);
  } catch (e) {
    flog(`[settings] 打开保存目录失败: ${String(e)}`, "error");
    showError(`打开保存目录失败`, String(e));
  }
}

/** 展开/收起今天合并视图（首次展开时拉取） */
async function toggleMergedToday() {
  if (logViewOpen.value) {
    logViewOpen.value = false;
    return;
  }
  logViewOpen.value = true;
  mergeLoading.value = true;
  try {
    mergedToday.value = await invoke<string>("merge_logs", {
      date: "today",
      levels: [],
    });
  } catch (e) {
    flog(`[settings] 合并今日日志失败: ${String(e)}`, "error");
    showError(`合并日志失败`, String(e));
  } finally {
    mergeLoading.value = false;
  }
}

/** 重新拉取完整设置（打开呈现前 prewarm 刷新 + onMounted 初始化共用） */
async function refreshSettings() {
  try {
    settings.value = await invoke<SettingsShape>("get_settings");
    syncSliders();
    flog("[settings] 设置加载完成");
  } catch (e) {
    flog(`[settings] 读取设置失败: ${String(e)}`, "error");
  }
}

onMounted(async () => {
  setNoticeReady(await getCurrentWindow().isVisible().catch(() => false));
  flog("[settings] onMounted 开始初始化");
  // 逐步 try/catch（2026-09-02 r6 加固）：旧实现单块裸奔——任一步失败都
  // 中断后续步骤（get_settings 读不到 → 设置页全默认值空壳），且无日志
  // 无感知。每步独立容错：单步失败不阻断其余链路，全部留痕可观测。
  try {
    window.addEventListener("keydown", onKeydown);
  } catch (e) {
    flog(`[settings] keydown 监听失败: ${String(e)}`, "error");
  }
  try {
    await listen<{
      severity?: "info" | "success" | "warning" | "error";
      code?: string;
      message?: string;
      detail?: string;
    } | string>("app-notice", (e) => {
      const p = e.payload;
      if (typeof p === "string") {
        showNotice(p);
      } else {
        notify({
          severity: p.severity ?? "info",
          code: p.code,
          message: p.message ?? "",
          detail: p.detail,
          durationMs: 5000,
        });
      }
    });
  } catch (e) {
    flog(`[settings] app-notice 监听失败: ${String(e)}`, "error");
  }
  try {
    // 窗口每次获得焦点刷新 HDR 状态（HDR 屏开关/插拔实时反映到禁用态）
    unlistenFocus = await win.onFocusChanged(({ payload: focused }) => {
      if (focused) {
        void refreshHdr();
        // 第8轮「临时置顶」恢复语义：设置窗回焦即把被提 topmost 的资源管理器
        // 窗降回普通层（后端只动 explorer 窗、不动自家窗框架，无焦点自激
        // 风险·对照第2轮卡死教训）。
        void invoke("restore_explorer_layer").catch(() => {});
      }
    });
  } catch (e) {
    flog(`[settings] 焦点监听失败: ${String(e)}`, "error");
  }
  // 30s 心跳（2026-09-02 预创建常驻）：后端据此判定死页；失败留痕不吞
  // （r6：旧 .catch(() => {}) 吞掉全部失败——心跳全断无感知）。「数据刷新
  // 完成」信号已拆出（2026-10-21）：settings_data_ready 命令（见 settings-prewarm
  // 监听）——心跳 30s 一次，兼任会重复触发后端 show 序列。
  hbTimer = window.setInterval(() => {
    void invoke("settings_page_ready").catch((e) =>
      flog(`[settings] 心跳失败: ${String(e)}`, "error")
    );
  }, 30_000);
  try {
    await listen("settings-prewarm", async () => {
      // 呈现前复位热键录制现场（2026-10-29）：设置窗 hide 常驻复用、永不销毁，
      // 录制中直接关窗会把 recording 标志、无按键看门狗、行内淡红提示与按键观测钩
      // 残留到下次打开（旧提示在新现场里是误导，残留钩更是纪律违反）；后端已兜底
      // 恢复旧键并卸钩（close_settings_window），前端归位为非录制态。
      recording.value = false;
      burstRecording.value = false;
      emergencyRecording.value = false;
      stopHotkeyWatch();
      hkOccupied.value = "";
      hkWarnEmer.value = "";
      // 2026-10-12 用户需求「打开设置窗先刷新数据再弹出」：后端 present 前 emit，
      // hide 常驻期间截图保存的新候选/名单变化在呈现前刷新到位；刷新完成
      // invoke settings_data_ready → 后端消费 pending 执行 show 序列（推模式，
      // 2026-10-21 改：历史 settings_page_ready 轮询在主线程冻结 IPC 分发致
      // 2s 超时必中；后端另有 2s 定时兜底线程小概率保底）。
      // 预置弹入首帧（2026-10-29）：收到 prewarm（后端 present 前发出，常规路径），
      // 此时窗口还隐藏——先置「透明 + 92%」，ShowWindow 一画出就是透明的，再在
      // settings-shown 里开始淡入；否则会先闪一帧完整内容（历史「诡异」观感成因）。
      // 已可见时（极端：窗口开着又触发一次打开）不置 pre，免得窗口先「消失」再淡入；
      // 可见性查询失败按隐藏处理（最多多播一次动画，不会卡在不可见）。
      if (!(await win.isVisible().catch(() => false))) {
        setNoticeReady(false);
        popStage.value = "pre";
        // C3：与 pre 首帧同刻置 popHiding（任何几何推送之前）→ 弹入动画全程
        // 原生卡片保持隐藏，直到 animationend/兜底复位

      }
      // 兜底（2026-10-29）：置了首帧却收不到 settings-shown（present 序列中途失败）
      // 时不能停在全透明——3s 后自行回到完整态（下次打开仍可重播动画）
      window.setTimeout(() => {
        if (popStage.value === "pre") popStage.value = "playing";
      }, 3000);
      await refreshSettings();
      void invoke("settings_data_ready").catch((e) =>
        flog(`[settings] prewarm 就绪信号失败: ${String(e)}`, "error")
      );
    });
  } catch (e) {
    flog(`[settings] settings-prewarm 监听失败: ${String(e)}`, "error");
  }
  try {
    await listen("settings-shown", () => {
      setNoticeReady(true);
      // 弹入动画（2026-10-29）：窗口 transparent（tauri.conf.json），DOM 即窗口
      // → 根节点 scale+opacity 就是整窗微缩放淡入，框与内容同步（不会「框先出现、
      // 内容后缩放」）。仅在 prewarm 已置好首帧（pre）时播——即「隐藏 → 显示」常规
      // 路径；窗口本来就可见或 prewarm 未到（2s 兜底）则保持原样不重播，避免抽一下
      // 透明。双 rAF 保证 pre 样式已落到 DOM 再切 playing，否则 animation 不重播；
      // rAF 被节流时有 60ms 兜底，两路幂等。动画结束后刷新缩略图（transform
      // 影响 getBoundingClientRect，动画中推会拿到缩放后的中间值）。
      if (popStage.value === "pre") {
        const armPop = () => {
          if (popStage.value === "pre") popStage.value = "playing";
        };
        requestAnimationFrame(() => requestAnimationFrame(armPop));
        window.setTimeout(armPop, 60);
        // C3：动画结束后复位 popHiding + 全量重推真几何（原 300ms scheduleGeom
        // 是「动画中推会拿到缩放中间值」的延迟对齐补丁；现改为动画期隐藏、
        // animationend 再显，彻底消除错位；350ms 为 animationend 未触发的幂等兜底）。

      }
      // 录制态复位（2026-10-21 修死通知）：录制中关闭设置窗时后端已恢复旧键
      // （close_settings_window 兜底），前端 recording 残留会导致下次打开仍显示
      // 「录制中」——show 时复位对齐后端真实状态。历史后端 emit 从未被监听。
      recording.value = false;
      // v9.0 P4：后端预览状态跨会话保留（close 仅销毁窗口线程）——show 时
      // 回填后端真态（历史实现在此硬重置样本/方式并硬推 original=false，
      // 是「处理后/原图切换混乱」的源头）；设置数据在 settings-prewarm
      // 已刷新，重推参数对齐后端
      pushPreviewParams();
      void syncPreviewState();
    });
  } catch (e) {
    flog(`[settings] settings-shown 监听失败: ${String(e)}`, "error");
  }
  // 打开即加载当前设置 + 环境 HDR 状态 + 管理员状态 + 开机自启状态
  void refreshHdr();
  void loadLogDir();
  try {
    isAdmin.value = await invoke<boolean>("is_admin");
    if (isAdmin.value) showNotice("当前已以管理员权限运行");
  } catch (e) {
    flog(`[settings] 查询管理员状态失败: ${String(e)}`, "error");
  }
  void refreshAutostart();
  await refreshSettings();
  // 样本预览：初推参数 → 从后端回填样本/方式真态（后端状态
  // 跨会话保留；恢复线程解码完成后 preview-restored 事件再回填一次）——
  // 每卡片一张 SDR 缩略图
  pushPreviewParams();
  void syncPreviewState();
  // 恢复线程完成回填（进程启动首次打开设置窗时异步解码，完成后覆盖回填）
  try {
    await listen("preview-restored", (ev) => {
      applyPreviewState(
        ev.payload as Parameters<typeof applyPreviewState>[0]
      );
    });
  } catch (e) {
    flog(`[settings] preview-restored 监听失败: ${String(e)}`, "error");
  }
  watch(
    () => settings.value.toneMapping,
    () => void nextTick(() => schedulePreview())
  );
  // 数据拉取完成后发就绪信号（首次创建场景：后端 present 等数据就绪再 show）
  void invoke("settings_page_ready")
    .then(() => flog("[settings] 就绪握手完成"))
    .catch((e) => flog(`[settings] 就绪握手失败: ${String(e)}`, "error"));
});
onUnmounted(() => {
  window.removeEventListener("keydown", onKeydown);
  stopHotkeyWatch(); // 录制期按键观测钩：页面销毁必须带走（零常驻钩纪律）
  if (hbTimer !== null) window.clearInterval(hbTimer);
  thumbSink.cancel(); // 丢弃未派发的缩略图脏标记（不再为已卸载页面刷新）
  unlistenFocus?.();
});
</script>

<template>
  <div
    class="settings-root"
    :class="{ 'pop-pre': popStage === 'pre', 'pop-in': popStage === 'playing', 'pop-out': popStage === 'closing' }"
    @animationend="onPopAnimEnd"
  >
    <div class="card">
      <!-- 纯 CSS 去模糊面板三层：自绘装饰渐变（.deco，极淡暖色晕）→ 面板层
           （.glass，米白纯色底 + 渐变反光边 + 噪点，零 backdrop-filter）→ 内容。
           不抓桌面，对齐标注工具栏视觉；装饰渐变随窗口天然同步，拖动/缩放无相位差。 -->
      <div class="deco" />
      <div class="glass nahida-surface" />

      <!-- 拖拽区必须是独立空 div：Tauri v2 用 closest() 判定，
           挂在含按钮的 header 上会吞掉子元素点击（issues #9239/#11634 已知坑）。
           修复（2026-08-31，用户反馈“无法移动窗口位置”）：z-index 提到 3 盖住
           header——header 去 z-index 不建 stacking context，标题区点击落在此层
           → 拖拽；关闭按钮单独 z-index 4 提到拖拽层之上 → 点击正常。 -->
      <div class="drag-region" data-tauri-drag-region />
      <header class="header">
        <h1 class="title">设置</h1>
        <button class="btn-close" title="关闭（Esc）" @click="closeWindow">
          <svg viewBox="0 0 24 24" aria-hidden="true">
            <path d="M18 6 6 18" />
            <path d="m6 6 12 12" />
          </svg>
        </button>
      </header>
      <!-- 右下角缩放手柄（transparent 无边框窗口系统 resize 边框不可用，自绘） -->
      <div class="resize-se" title="调整大小" @pointerdown="startResize" />
      <nav ref="tabsEl" class="tabs">
        <div class="tab-pill" :style="pillStyle" aria-hidden="true" />
        <button
          v-for="name in ['截图', '处理', '保存', '系统'] as const"
          :key="name"
          class="tab"
          :class="{ active: tab === name }"
          @click="tab = name"
        >
          {{ name }}
        </button>
      </nav>
      <main ref="bodyEl" class="body">
        <NoticeHost variant="settings" />

        <!-- 截图页：触发（热键/延迟/光标/完成后）+ 开机自启（v9.0 线框分组卡片） -->
        <Motion :show="true" :mode="tabDir === 'next' ? 'axisX' : 'axisXBack'" out-in>
        <div :key="tab" class="tab-content">
        <section v-if="tab === '截图'" class="rows">
          <!-- 触发卡片：组内行间淡墨分隔线（md 线框真实落地） -->
          <div class="group">
            <div class="group-title">触发</div>
            <div class="group-row">
              <div class="row-text">
                <h2>全局热键</h2>
                <p>截图唤起快捷键。需 Ctrl / Alt / Shift / Win 修饰 + 一个主键（A-Z / 0-9 / F1-F24 / Esc / 编辑键等）；已被系统或其他程序占用的组合无法设置。改键时本软件会临时拦截键盘（含 PrtSc）避免误触系统功能，属预期</p>
                <!-- 行内淡红：被占用/拒绝/录制无反应（常驻至下次成功或取消，就地可见） -->
              </div>
              <button
                class="btn-hk"
                :class="{ recording }"
                :title="recording ? '点击取消' : '点击修改热键'"
                @click="recording ? cancelRecording() : startRecording()"
              >
                {{ recording ? "按下新组合键…（Esc 取消）" : settings.hotkey }}
              </button>
            </div>

            <div class="group-row">
              <div class="row-text">
                <h2>连拍热键</h2>
                <p>快速连拍：每按一次抓鼠标焦点屏整屏、连按连抓（不能与全局热键相同）</p>
              </div>
              <button
                class="btn-hk"
                :class="{ recording: burstRecording }"
                :title="burstRecording ? '点击取消' : '点击修改连拍热键'"
                @click="burstRecording ? cancelBurstRecording() : startBurstRecording()"
              >
                {{ burstRecording ? "按下新组合键…（Esc 取消）" : settings.burstHotkey }}
              </button>
            </div>

            <div class="group-row">
              <div class="row-text">
                <h2>包含鼠标指针</h2>
                <p>快照与成品图带光标（窗口模式恒不含——ShareX/Win11 语义）</p>
              </div>
              <button
                class="toggle"
                :class="{ on: settings.captureCursor }"
                role="switch"
                :aria-checked="settings.captureCursor"
                @click="patchSettings({ captureCursor: !settings.captureCursor })"
              >
                <i />
              </button>
            </div>

            <div class="group-row">
              <div class="row-text">
                <h2>选择确认后</h2>
                <p>进入标记界面编辑；或按当前默认保存设置保存后直接退出（不进入标记界面）</p>
              </div>
              <div class="seg" v-seg-pill>
                <button
                  :class="{ active: !settings.confirmDirectExit }"
                  @click="patchSettings({ confirmDirectExit: false })"
                >
                  进入标记界面
                </button>
                <button
                  :class="{ active: settings.confirmDirectExit }"
                  @click="patchSettings({ confirmDirectExit: true })"
                >
                  直接退出
                </button>
              </div>
            </div>

            <div class="group-row">
              <div class="row-text">
                <h2>截图完成后</h2>
                <p>保存成功后是否自动关闭截图面板</p>
              </div>
              <div class="seg" v-seg-pill>
                <button
                  :class="{ active: !settings.closeAfterSave }"
                  @click="patchSettings({ closeAfterSave: false })"
                >
                  保持面板打开
                </button>
                <button
                  :class="{ active: settings.closeAfterSave }"
                  @click="patchSettings({ closeAfterSave: true })"
                >
                  自动关闭
                </button>
              </div>
            </div>
          </div>

        </section>

        <!-- 处理页：色调映射卡片（模式四档 + 自定义档五滑杆 + 样本预览）
             + 按应用映射卡片（展开映射/不映射/候选清单；v9.0 2.2 用户裁定
             展开——二级视图折叠实测观感差） -->
        <section v-else-if="tab === '处理'" class="rows">
          <!-- 色调映射卡片：模式四档；自定义档展开五滑杆 + 样本预览 -->
          <div class="tm-card" :class="{ custom: settings.toneMapping === 'custom' }">
            <div class="tm-head">
              <h2>色调映射</h2>
              <div class="seg" v-seg-pill>
                <button
                  v-for="t in TONE_MODES"
                  :key="t.v"
                  :class="{ active: settings.toneMapping === t.v }"
                  @click="patchSettings({ toneMapping: t.v })"
                >
                  {{ t.label }}
                </button>
              </div>
            </div>
            <p class="tm-desc">将 HDR 内容转换为 SDR 的显示与保存效果</p>

            <!-- 自定义档：左调整区（五滑杆）+ 右样本预览（仅自定义档显示，
                 用户裁定「就自定义用预览，其他模式不用」） -->
            <div v-if="settings.toneMapping === 'custom'" class="tm-body">
              <div class="tm-adjust">
                

                <div class="tm-slider">
                  <span class="tm-slider-label">EV 曝光补偿</span>
                  <input
                    type="range"
                    min="-5"
                    max="5"
                    step="0.1"
                    v-model.number="evLocal"
    
                    aria-label="EV 曝光补偿"
                    title="整体亮度补偿（双击归位）"
                    @input="onSliderInput"
                    @change="onEvCommit"
                    @dblclick="resetSlider('ev')"
                  />
                  <span class="ev-val">{{ fmtSigned(evLocal, 2) }}</span>
                </div>
                <div class="tm-slider">
                  <span class="tm-slider-label">暗部</span>
                  <input
                    type="range"
                    min="-2"
                    max="2"
                    step="0.05"
                    v-model.number="shadowsLocal"
    
                    aria-label="暗部"
                    title="双击归位"
                    @input="onSliderInput"
                    @change="onShadowsCommit"
                    @dblclick="resetSlider('shadows')"
                  />
                  <span class="ev-val">{{ fmtSigned(shadowsLocal, 2) }}</span>
                </div>
                <div class="tm-slider">
                  <span class="tm-slider-label">高光</span>
                  <input
                    type="range"
                    min="-2"
                    max="2"
                    step="0.05"
                    v-model.number="highlightsLocal"
    
                    aria-label="高光"
                    title="双击归位"
                    @input="onSliderInput"
                    @change="onHighlightsCommit"
                    @dblclick="resetSlider('highlights')"
                  />
                  <span class="ev-val">{{ fmtSigned(highlightsLocal, 2) }}</span>
                </div>
                <div class="tm-slider">
                  <span class="tm-slider-label">对比度</span>
                  <input
                    type="range"
                    min="0"
                    max="3"
                    step="0.05"
                    v-model.number="contrastLocal"
    
                    aria-label="对比度"
                    title="双击归位（×1.00）"
                    @input="onSliderInput"
                    @change="onContrastCommit"
                    @dblclick="resetSlider('contrast')"
                  />
                  <span class="ev-val">×{{ contrastLocal.toFixed(2) }}</span>
                </div>
                <div class="tm-slider">
                  <span class="tm-slider-label">饱和度</span>
                  <input
                    type="range"
                    min="0"
                    max="2"
                    step="0.05"
                    v-model.number="saturationLocal"
    
                    aria-label="饱和度"
                    title="双击归位（×1.00）"
                    @input="onSliderInput"
                    @change="onSaturationCommit"
                    @dblclick="resetSlider('saturation')"
                  />
                  <span class="ev-val">×{{ saturationLocal.toFixed(2) }}</span>
                </div>
              </div>

              <!-- 右样本预览：SDR 参考缩略图，由后端按当前映射参数合成；
                   不创建原生 HDR 子窗，滚动/布局全由 DOM 承担 -->
              <div class="tm-preview">
                <div class="pv-mode">
                  <span class="pv-mode-label">SDR 参考</span>
                </div>
                <div class="pv-grid">
                  <div v-for="s in samples" :key="s.id" class="pv-card">
                    <!-- 预览槽：后端合成的小尺寸 SDR PNG，DOM 内正常滚动/裁剪 -->
                    <div class="pv-slot">
                      <canvas
                        :key="s.id + '-' + previewEpoch"
                        :ref="(el) => bindCanvas(s.id, el)"
                        class="pv-thumb"
                      />
                    </div>
                    <div class="pv-cap">
                      <span class="pv-name" :title="s.path">{{ s.name }}</span>
                      <button class="pv-x" title="移除样本" @click="removeSample(s.id)">×</button>
                    </div>
                  </div>
                  <button
                    v-if="samples.length < 6"
                    class="pv-add"
                    title="添加 HDR 原图样本（JXR/TIFF）"
                    aria-label="添加 HDR 原图样本"
                    @click="addSample"
                  >
                    <svg viewBox="0 0 24 24" aria-hidden="true">
                      <path d="M12 5v14M5 12h14" />
                    </svg>
                  </button>
                </div>
                <p v-if="samples.length === 0" class="pv-empty">
                  添加 HDR 原图（JXR/TIFF）预览映射效果
                </p>
              </div>
            </div>
          </div>

          <!-- 按应用映射卡片：展开映射/不映射/候选清单（v9.0 二态，无细分） -->
          <div class="am-card">
            <div class="am-head">
              <h2>按应用映射</h2>
            </div>

            <!-- 映射名单：命中强制色调映射 -->
            <div class="am-group">
              <div class="list-head">
                <div class="row-text">
                  <h3>映射</h3>
                  <p>列表内应用强制色调映射导出</p>
                </div>
                <div class="list-ops">
                  <button
                    class="btn btn-sm"
                    title="全选 / 取消全选映射名单"
                    @click="toggleAllList('white')"
                  >
                    {{ allWhiteSelected ? "取消全选" : "全选" }}
                  </button>
                  <button
                    class="btn btn-sm"
                    :disabled="selectedWhite.length === 0"
                    title="所选条目移出映射名单 → 候选清单（不直接消失）"
                    @click="moveSelectedWhiteToCandidates"
                  >
                    移出所选{{ selectedWhite.length ? ` (${selectedWhite.length})` : "" }}
                  </button>
                  <button class="btn btn-sm" title="打开文件选择器选应用 exe" @click="pickExeAndAdd('white')">＋ 添加</button>
                </div>
              </div>
              <p v-if="settings.invWhitelist.length === 0" class="list-empty">
                暂无条目——点击「添加」选择应用 exe 文件
              </p>
              <div v-for="(w, i) in settings.invWhitelist" :key="w.exe" class="list-item">
                <input
                  type="checkbox"
                  :checked="selectedWhite.includes(w.exe)"
                  :aria-label="`选中 ${w.exe}`"
                  @change="toggleSelectList('white', w.exe)"
                />
                <input
                  v-if="editing?.list === 'white' && editing.index === i"
                  v-model="editName"
                  class="tpl item-rename"
                  type="text"
                  spellcheck="false"
                  :ref="setRenameInput"
                  @keydown.enter="commitRename"
                  @blur="commitRename"
                />
                <span
                  v-else
                  class="item-exe clickable"
                  title="点击改名（匹配仍用原 exe 名）"
                  @click="startRename('white', i)"
                >
                  {{ w.alias || w.exe }}<span v-if="w.alias && w.alias !== w.exe" class="item-orig">{{ w.exe }}</span>
                </span>
                <button class="btn btn-sm" title="移出映射名单 → 候选清单（不直接消失）" @click="removeWhitelist(i)">↩</button>
              </div>
            </div>

            <!-- 不映射名单：命中原样保存 -->
            <div class="am-group">
              <div class="list-head">
                <div class="row-text">
                  <h3>不映射</h3>
                  <p>列表内应用原样保存</p>
                </div>
                <div class="list-ops">
                  <button
                    class="btn btn-sm"
                    title="全选 / 取消全选不映射名单"
                    @click="toggleAllList('black')"
                  >
                    {{ allBlackSelected ? "取消全选" : "全选" }}
                  </button>
                  <button
                    class="btn btn-sm"
                    :disabled="selectedBlack.length === 0"
                    title="所选条目移出不映射名单 → 候选清单（不直接消失）"
                    @click="moveSelectedBlackToCandidates"
                  >
                    移出所选{{ selectedBlack.length ? ` (${selectedBlack.length})` : "" }}
                  </button>
                  <button class="btn btn-sm" title="打开文件选择器选应用 exe" @click="pickExeAndAdd('black')">＋ 添加</button>
                </div>
              </div>
              <p v-if="settings.invBlacklist.length === 0" class="list-empty">
                暂无条目——点击「添加」选择应用 exe 文件
              </p>
              <div v-for="(b, i) in settings.invBlacklist" :key="b.exe" class="list-item">
                <input
                  type="checkbox"
                  :checked="selectedBlack.includes(b.exe)"
                  :aria-label="`选中 ${b.exe}`"
                  @change="toggleSelectList('black', b.exe)"
                />
                <input
                  v-if="editing?.list === 'black' && editing.index === i"
                  v-model="editName"
                  class="tpl item-rename"
                  type="text"
                  spellcheck="false"
                  :ref="setRenameInput"
                  @keydown.enter="commitRename"
                  @blur="commitRename"
                />
                <span
                  v-else
                  class="item-exe clickable"
                  title="点击改名（匹配仍用原 exe 名）"
                  @click="startRename('black', i)"
                >
                  {{ b.alias || b.exe }}<span v-if="b.alias && b.alias !== b.exe" class="item-orig">{{ b.exe }}</span>
                </span>
                <button class="btn btn-sm" title="移出不映射名单 → 候选清单（不直接消失）" @click="removeBlacklist(i)">↩</button>
              </div>
            </div>

            <!-- 候选清单：截图完成后自动记录，不参与判定；搜索 + 勾选批量删除 + 移入名单 -->
            <div class="am-group">
              <div class="list-head">
                <div class="row-text">
                  <h3>候选清单</h3>
                  <p>截图完成后自动记录截图区域内的应用（不参与判定；移除不删文件）</p>
                </div>
                <div class="list-ops">
                  <button
                    class="btn btn-sm"
                    title="全选 / 取消全选候选清单"
                    @click="toggleAllList('cand')"
                  >
                    {{ allCandidatesSelected ? "取消全选" : "全选" }}
                  </button>
                  <button
                    class="btn btn-sm"
                    :disabled="selectedCandidates.length === 0"
                    title="所选候选批量移入映射名单"
                    @click="moveSelectedCandidatesTo('white')"
                  >
                    移入映射{{ selectedCandidates.length ? ` (${selectedCandidates.length})` : "" }}
                  </button>
                  <button
                    class="btn btn-sm"
                    :disabled="selectedCandidates.length === 0"
                    title="所选候选批量移入不映射名单"
                    @click="moveSelectedCandidatesTo('black')"
                  >
                    移入不映射{{ selectedCandidates.length ? ` (${selectedCandidates.length})` : "" }}
                  </button>
                  <button
                    class="btn btn-sm btn-del"
                    :disabled="selectedCandidates.length === 0"
                    @click="removeSelectedCandidates"
                  >
                    {{ confirmDelete ? `确认移除 ${selectedCandidates.length} 项？` : "删除选中" }}
                  </button>
                </div>
              </div>
              <input
                v-model="candSearch"
                class="tpl cand-search"
                type="text"
                placeholder="搜索应用名…"
                spellcheck="false"
              />
              <p v-if="settings.candidates.length === 0" class="list-empty">
                暂无候选——截图完成后自动记录
              </p>
              <div v-for="c in filteredCandidates" :key="c.exe" class="list-item">
                <input
                  type="checkbox"
                  :checked="selectedCandidates.includes(c.exe)"
                  :aria-label="`选中 ${c.exe}`"
                  @change="toggleSelectCandidate(c.exe)"
                />
                <input
                  v-if="editing?.list === 'cand' && editing.index === candIndexOf(c)"
                  v-model="editName"
                  class="tpl item-rename"
                  type="text"
                  spellcheck="false"
                  :ref="setRenameInput"
                  @keydown.enter="commitRename"
                  @blur="commitRename"
                />
                <span
                  v-else
                  class="item-exe clickable"
                  title="点击改名（匹配仍用原 exe 名）"
                  @click="startRename('cand', candIndexOf(c))"
                >
                  {{ c.alias || c.exe }}<span v-if="c.alias && c.alias !== c.exe" class="item-orig">{{ c.exe }}</span>
                </span>
                <button class="btn btn-sm" title="移入映射名单" @click="moveCandidateTo('white', c.exe)">
                  ＋映射
                </button>
                <button class="btn btn-sm" title="移入不映射名单" @click="moveCandidateTo('black', c.exe)">
                  ＋不映射
                </button>
                <button class="btn btn-sm btn-del" title="从候选清单移除（彻底移出清单，不删除任何文件）" @click="removeCandidate(c.exe)">
                  ×
                </button>
              </div>
            </div>
          </div>
        </section>



        <!-- 保存页：输出格式 / 图片保存（位置+文件名）（v9.0 线框分组卡片·2.3；
             日志卡片已携入「系统」页——运维性质设置不属保存功能栏） -->
        <section v-else-if="tab === '保存'" class="rows">
          <!-- 输出格式卡片：PNG 色深 + HDR 内容输出多选 + TIFF 位深二级项 + 生效提示 -->
          <div class="group">
            <div class="group-title">输出格式</div>
            <div class="group-row">
              <div class="row-text">
                <h2>PNG 色深</h2>
                <p>16-bit 高光渐变平滑（推荐）；8-bit 文件更小</p>
              </div>
              <div class="seg" v-seg-pill>
                <button :class="{ active: settings.pngDepth === 16 }" @click="patchSettings({ pngDepth: 16 })">
                  16-bit
                </button>
                <button :class="{ active: settings.pngDepth === 8 }" @click="patchSettings({ pngDepth: 8 })">
                  8-bit
                </button>
              </div>
            </div>

            <!-- HDR 内容输出多选：至少一项（取消最后一项钳回 PNG）；JXR 无 HDR 屏置灰 -->
            <div class="group-row">
              <div class="row-text">
                <h2>普通截图 HDR 输出</h2>
                <p>
                  {{
                    anyHdr
                      ? "普通截图使用；HDR 画面输出勾选的 JXR/TIFF + PNG，SDR 画面只 PNG"
                      : "无 HDR 屏：当前环境只会产出 PNG（JXR 不可用，TIFF 可预先配置）"
                  }}
                </p>
              </div>
              <!-- 多选（Apple 理念）：**勾号表达已选 + 淡色洗底**，不用实心填充——
                   实心绿在视觉上读作"单选且唯一"，与"可多选、可再点取消"的语义相反。
                   勾号位始终占宽（选中时才显形），切换不会让整行宽度跳动。 -->
              <div class="fmt-opts" role="group" aria-label="HDR 内容输出格式">
                <button
                  v-for="f in HDR_FORMATS"
                  :key="f.key"
                  class="fmt-chip"
                  :class="{ on: settings.hdrFormats[f.key] }"
                  :aria-pressed="settings.hdrFormats[f.key]"
                  :disabled="f.key === 'jxr' && !anyHdr"
                  @click="toggleHdrFormat(f.key)"
                >
                  <svg class="fmt-tick" viewBox="0 0 24 24" aria-hidden="true">
                    <path d="m4 12.5 5.2 5.2L20 6.5" />
                  </svg>
                  {{ f.label }}
                </button>
              </div>
            </div>

            <!-- 快速截屏（连拍）独立格式：连拍会快速放大磁盘占用（JXR 约 80MB/张），
                 不与普通截图 hdrFormats 共用；默认只 PNG（省空间），用户可按需勾 JXR/TIFF。 -->
            <div class="group-row">
              <div class="row-text">
                <h2>快速截屏 HDR 输出</h2>
                <p>
                  {{
                    anyHdr
                      ? "快速截屏（Shift+F2）使用；与普通截图格式独立，默认仅 PNG 省空间（JXR 约 80MB/张）"
                      : "无 HDR 屏：快速截屏只会产出 PNG（JXR 不可用，TIFF 可预先配置）"
                  }}
                </p>
              </div>
              <div class="fmt-opts" role="group" aria-label="快速截屏 HDR 输出格式">
                <button
                  v-for="f in HDR_FORMATS"
                  :key="f.key"
                  class="fmt-chip"
                  :class="{ on: settings.burstFormats[f.key] }"
                  :aria-pressed="settings.burstFormats[f.key]"
                  :disabled="f.key === 'jxr' && !anyHdr"
                  @click="toggleBurstFormat(f.key)"
                >
                  <svg class="fmt-tick" viewBox="0 0 24 24" aria-hidden="true">
                    <path d="m4 12.5 5.2 5.2L20 6.5" />
                  </svg>
                  {{ f.label }}
                </button>
              </div>
            </div>

            <!-- TIFF 位深二级项（HDR 内容输出勾选 TIFF 时显示） -->
            <div v-if="settings.hdrFormats.tiff || settings.burstFormats.tiff" class="group-row" :class="{ off: !anyHdr }">
              <div class="row-text">
                <h2>TIFF 位深（共用）</h2>
                <p>{{ anyHdr ? "普通截图与快速截屏共用。f32 最通用、体积大；f16 体积减半（Windows 照片可能整体提亮，Photoshop 等正常）" : "无 HDR 屏，此项不可用" }}</p>
              </div>
              <div class="seg" v-seg-pill>
                <button
                  :class="{ active: settings.tiffDepth === 'f32' }"
                  @click="patchSettings({ tiffDepth: 'f32' })"
                >
                  f32
                </button>
                <button
                  :class="{ active: settings.tiffDepth === 'f16' }"
                  @click="patchSettings({ tiffDepth: 'f16' })"
                >
                  f16
                </button>
              </div>
            </div>
            <p class="fmt-hint">
              · HDR 输出仅对 HDR 画面生效；SDR 画面始终只 PNG · TIFF 位深在任一 TIFF 勾选时显示
            </p>
          </div>

          <!-- 图片保存卡片（Feature D 重排 2026-10-27）：将「保存位置 + 文件名」
               合并为一个语义明确的框（图片存哪 + 叫什么），与下方「日志」框统一
               的多行 group 结构。 -->
          <div class="group">
            <div class="group-title">图片保存</div>
            <!-- 语义顺序：先保存位置 → 再分类规则（子文件夹） → 最后文件命名。
                 快速/连拍不单开分类入口，统一走同一套子文件夹规则。 -->
            <div class="group-row">
              <div class="row-text">
                <h2>保存位置</h2>
                <p class="dir">{{ settings.saveDir || "默认：图片\\Screenshots" }}</p>
              </div>
              <div class="clear-ctl">
                <button class="btn" @click="pickDir">修改</button>
                <button class="btn" @click="openSaveDir">在文件夹中打开</button>
              </div>
            </div>

            <div class="group-row col">
              <div class="row-text">
                <h2>分类规则</h2>
                <p class="tpl-hint">
                  留空 = 平铺；与文件名共用内置变量；/ 可分层。变量只能点下方按钮插入胶囊，手动花括号按文字保留
                </p>
              </div>
              <TemplateEditor
                :model-value="settings.subfolderTemplate"
                :tokens="NAME_TOKENS"
                aria-label="分类规则模板"
                placeholder="例如 日期/应用名"
                @update:model-value="settings.subfolderTemplate = $event"
                @commit="commitSubfolderTemplate"
              />
            </div>

            <div class="group-row col">
              <div class="row-text">
                <h2>文件命名</h2>
                <p class="tpl-hint">
                  与分类规则共用内置变量；变量只能点下方按钮插入胶囊，手动输入的花括号按文字保留；同秒重名自动加序号
                </p>
              </div>
              <TemplateEditor
                :model-value="settings.filenameTemplate"
                :tokens="NAME_TOKENS"
                aria-label="文件命名模板"
                placeholder="屏幕截图_日期_时间"
                @update:model-value="settings.filenameTemplate = $event"
                @commit="commitFilenameTemplate"
              >
                <template #preview>
                  <div class="tpl-preview" title="示例窗口：chrome／哔哩哔哩 - 某个视频 - Google Chrome；实际保存以当时窗口为准">
                    预览 <code>{{ filenamePreview || "…" }}.png</code>
                  </div>
                </template>
              </TemplateEditor>
            </div>

          </div>

        </section>

        <!-- 系统页（统一强制退出 + 日志 2026-10-28 用户裁定）：运维性质设置与
             截图/处理/保存功能栏目平级——强制退出（应急解套）热键 + 日志（位置/
             查看/清除，整块自「保存」页搬入，逻辑不动只挪容器） -->
        <section v-else class="rows">
          <!-- 运行权限：普通权限可在游戏/截图会话中途一键提权重启（UAC）；
               新实例等旧进程退出释放单实例互斥体后再启动，设置与会话状态保留。 -->
          <div class="group">
            <div class="group-title">运行权限</div>
            <div class="group-row">
              <div class="row-text">
                <h2>{{ isAdmin ? "管理员权限" : "普通权限" }}</h2>
                <p>
                  {{
                    isAdmin
                      ? "当前已以管理员权限运行。"
                      : "进游戏前建议以管理员权限运行，减少权限不足导致的捕获/热键问题。点击「提权重启」→ UAC 确认 → 旧实例退出并以管理员身份重新启动（设置保留）。"
                  }}
                </p>
              </div>
              <button
                class="btn"
                :disabled="isAdmin || restarting"
                :title="isAdmin ? '已以管理员权限运行' : '弹出 UAC，确认后以管理员身份重启软件'"
                @click="restartAsAdmin"
              >
                {{ isAdmin ? "已是管理员" : restarting ? "等待 UAC…" : "提权重启" }}
              </button>
            </div>
          </div>

          <!-- 开机自启卡片：开关 + 权限状态说明（单行卡片） -->
          <div class="group">
            <div class="group-title">开机自启</div>
            <div class="group-row">
              <div class="row-text">
                <h2>随 Windows 启动</h2>
                <p>
                  {{
                    isAdmin
                      ? "当前权限：管理员（开关直接生效）"
                      : "当前权限：普通（开启需 UAC 授权）"
                  }}
                </p>
              </div>
              <button
                class="toggle"
                :class="{ on: autostartEnabled }"
                role="switch"
                :aria-checked="autostartEnabled"
                :title="isAdmin ? '开机自启开关' : '开机自启（开启需 UAC 授权）'"
                @click="toggleAutostart"
              >
                <i />
              </button>
            </div>
          </div>

          <!-- 强制退出卡片：常驻应急键换绑（与其他热键同录制机制）+ 作用范围
               文案（用户定稿）；注册失败/被占用时行内淡红提示（防坑③） -->
          <div class="group">
            <div class="group-title">强制退出</div>
            <div class="group-row">
              <div class="row-text">
                <h2>强制退出热键</h2>
                <p>
                  画面被本软件窗口盖住、或界面已卡死时的最后手段：按下即结束整个软件（进程退出，托盘图标消失），需重新启动才能继续使用。须带 Ctrl / Alt / Shift / Win 修饰键，不能与全局热键、连拍热键相同
                </p>
                <p>
                  普通退出用 Esc（只关截图会话，软件继续常驻）。本键是「整个软件都没」的强制退出，仅在窗口退不出去时使用
                </p>
                <p v-if="(hkWarnEmer || !emergRegistered) && !emergToastOnly" class="hk-warn">
                  {{
                    hkWarnEmer ||
                    "快捷键被系统或其他应用占用，强制退出可能无法触发（请先关闭占用该键的程序，或从系统托盘退出）"
                  }}
                </p>
              </div>
              <button
                class="btn-hk"
                :class="{ recording: emergencyRecording }"
                :title="emergencyRecording ? '点击取消' : '点击修改强制退出热键'"
                @click="emergencyRecording ? cancelEmergencyRecording() : startEmergencyRecording()"
              >
                {{ emergencyRecording ? "按下新组合键…（Esc 取消）" : settings.emergencyHotkey }}
              </button>
            </div>
          </div>

          <!-- 日志卡片（v9.0 2.3 统一重设计 2026-10-22 · 2026-10-28 搬入系统页）：组内行与
               其他设置项同一设计语言——标题/说明/控件三段对齐 + 行间分隔线 + 不透明材质；
               「打开日志文件夹」按钮已删（排障走合并视图 + 上方目录路径） -->
          <div class="group">
            <div class="group-title">日志</div>
            <!-- 行 0：日志位置（Feature D 2026-10-27）——自定义目录 + 打开文件夹 -->
            <div class="group-row">
              <div class="row-text">
                <h2>日志位置</h2>
                <p class="dir">{{ logDirPath || "默认目录" }}</p>
              </div>
              <div class="clear-ctl">
                <button class="btn" @click="pickLogDir">修改</button>
                <button class="btn" @click="openLogsDir">在文件夹中打开</button>
              </div>
            </div>
            <!-- 行 1：日志查看——展开时下方 log-view 等宽 textarea 定高滚动 -->
            <div class="group-row">
              <div class="row-text">
                <h2>日志查看</h2>
                <p>合并今天各级日志为统一时间线视图（最多显示末尾 64KB）</p>
              </div>
              <button class="btn" @click="toggleMergedToday">
                {{ logViewOpen ? "收起今天日志" : "合并今天日志" }}
              </button>
            </div>
            <div v-if="logViewOpen" class="log-expand">
              <textarea
                class="log-view"
                readonly
                :value="mergeLoading ? '合并中…' : mergedToday"
                spellcheck="false"
              />
            </div>
            <!-- 行 2：清除日志——seg 范围选择 + 清除按钮（危险确认态沿用） -->
            <div class="group-row">
              <div class="row-text">
                <h2>清除日志</h2>
                <p>
                  日志按级自动保留（ERROR 永久 / WARN 30 天 / INFO 7 天 / DEBUG 1 天），此处手动清除历史文件；今天的活动日志保留。「全部」含 ERROR 故障证据，需点两次确认。
                </p>
              </div>
              <div class="clear-ctl">
                <div class="seg" v-seg-pill>
                  <button :class="{ active: clearScope === 'process' }" @click="setClearScope('process')">过程日志</button>
                  <button :class="{ active: clearScope === 'debug' }" @click="setClearScope('debug')">仅 DEBUG</button>
                  <button :class="{ active: clearScope === 'all' }" @click="setClearScope('all')">全部</button>
                </div>
                <button class="btn btn-danger" @click="clearLogs">{{ clearArmed ? "确认清除全部？" : "清除" }}</button>
              </div>
            </div>
          </div>
        </section>
        </div>
        </Motion>
      </main>
      <!-- 字体许可显著声明（2026-09-04 字体收尾）：HarmonyOS Sans Fonts
           License Agreement 要求随软件显著声明字体使用；固定在窗口底部，
           四个标签页均可见。LICENSE 全文随包保留（见 tauri.conf.json）。 -->
      <footer class="font-credit">
        本软件使用 HarmonyOS Sans 字体：© 2021 Huawei Device Co., Ltd.，
        依据 HarmonyOS Sans Fonts License Agreement 免费商用授权（未经修改）
      </footer>
    </div>
  </div>
</template>

<style scoped>
.settings-root {
  width: 100%;
  height: 100%;
  /* 根节点必须透明（2026-10-29，用户要求「像 Windows 官方窗口那样弹出、要缩放」）：
     窗口配置 transparent=true（tauri.conf.json），DOM 与窗口像素一一对应，于是根
     节点上的 scale+opacity 就是整窗动画（框与内容同步，不会出现「框先出现、内容后
     缩放」的割裂）。衬底交给 .card（.deco/.glass 两层铺满），根节点不留任何底色，
     否则会盖住 .card 的圆角、把窗口补成直角。 */
  box-sizing: border-box;
  background: transparent;
  /* 弹入（200ms 微缩放淡入，曲线起手即动、末段缓停）：对标 Win11 窗口出现的观感，
     不做大幅展开（AW_CENTER 那种拉伸廉价感已否决），也不只是淡入（无缩放已否决） */
}

.settings-root.pop-pre {
  /* 预置首帧：窗口 show 前就处于「全透明 + 92%」，使 ShowWindow 画出的第一帧不可见，
     后续淡入从干净的空白开始（无「先完整后淡入」的一帧跳跃） */
  opacity: 0;
  transform: scale(0.92);
  /* 弹入卡顿根治（2026-11-07）：重型 DOM + 原生 WS_CHILD 卡的整窗 scale 动画，若不提
     升合成层则每帧重绘全树；will-change 触发 GPU 合成层，动画期间仅变换已合成的纹理。
     动画结束（endPopHide 复位 idle 去掉本类）后随类移除自动释放，不留常驻层开销。 */
  will-change: transform, opacity;
}

.settings-root.pop-in {
  animation: m-settings-pop var(--m-dur-window) var(--m-ease-window);
  will-change: transform, opacity;
}

/* 关闭即时淡出反馈（2026-11-07）：点 ✕ 后端清理链未返回前、窗口仍可见时，
   本地先播放 120ms 缩出。后端最终 hide() 到达时已不可见，消除等待感。 */
.settings-root.pop-out {
  opacity: 0;
  transform: scale(0.95);
  transition: opacity var(--m-dur-out) var(--m-ease-out), transform var(--m-dur-out) var(--m-ease-out);
}

.card {
  position: relative;
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  /* 圆角自绘（2026-10-29）：窗口为 transparent（每像素 alpha 分层），官方《在桌面
     应用中应用圆角》明确这类窗口「即使调用选择加入 API 也无法采用 DWM 圆角」
     （分层/窗口区域两条都命中本窗），故圆角只能由 CSS 自绘——.card 圆角 +
     overflow:hidden 裁剪 .deco/.glass/内容，等价于系统圆角的观感。 */
  border-radius: 10px;
  /* 浅色面板风（2026-11-06 去模糊重构；2026-11 冷调浅草绿重构）：.card 仅作定位容器
     不设背景（.deco/.glass 两层铺满）；材质由 .glass 的「冷近白纯色底 + 渐变反光边」
     营造（噪点层已去），不再用 backdrop-filter。局部保留 --nahida-glass-border 冷墨
     覆写：供窗内控件描边/分隔线取用（浅底上白描边不可见）。 */
  --nahida-glass-border: rgba(52, 64, 58, 0.12);
  /* 面板/控件不透明浅底（2026-11 冷调：冷近白 #fbfdfc；全窗面板底统一收敛此令牌）*/
  --panel-bg: #fbfdfc;
  color: var(--nahida-ink);
}

/* 装饰层（z0）：柔和草绿/teal 径向渐变光晕（冷调·去旧淡紫暖底）——去模糊后不再作
   backdrop-filter 模糊对象，改为 .glass 半透冷近白底下的极淡冷色晕（透出一点点颜色
   层次即可，不参与任何模糊重光栅化）。是窗口内 DOM，拖动/缩放随窗口天然同步、无相位差 */
.deco {
  position: absolute;
  inset: 0;
  z-index: 0;
  background:
    radial-gradient(circle at 15% 20%, rgba(191, 210, 172, 0.22), transparent 45%),
    radial-gradient(circle at 85% 92%, rgba(47, 125, 116, 0.14), transparent 48%),
    linear-gradient(135deg, #f7faf7, #eef5ef);
}

/* 面板层（z1）：去模糊材质（2026-11-06 视觉换血；2026-11 冷调重构：去暖米白→冷近白、
   去静态噪点）——高不透明冷近白纯色底 + 极细渐变反光边（padding-box/border-box 双背景
   技巧），零 backdrop-filter。内容层 z-index ≥ 2 恒在其上（见 .header/.tabs/.body） */
.glass {
  position: absolute;
  inset: 0;
  z-index: 1;
  /* 跟随 .card 圆角：绝对定位子元素不继承父级圆角裁剪的描边边缘，
     不设此条时四角会残留 1px 直边白线（2026-10-29 透明窗圆角配套） */
  border-radius: inherit;
  /* 材质（冷近白纯色底 + 渐变反光边）走全局 .nahida-surface 类（模板已加），
     本处只留定位/圆角 */
}

.drag-region {
  position: absolute;
  top: 0;
  left: 0;
  /* 右端让出关闭按钮区（18px 内边距 + 28px 按钮 = 46px）。浅色玻璃重构后
     header 为盖过玻璃层而设 z-index:2 → 建了层叠上下文，.btn-close 的 z4 被
     锁死在 header 上下文内，无法再提到本拖拽层（z3）之上（旧实现靠 header
     无 z-index 不建上下文才成立）→ 点击被拖拽层吞掉、X 失效。按钮区从拖拽
     区排除：标题区拖拽不受影响，关闭按钮点击恢复 */
  right: 46px;
  height: 48px;
  z-index: 3;
}

/* 内容层 z-index:2：恒在玻璃层（.glass z1）之上——浅色玻璃下内容必须盖过玻璃，
   否则深墨字被 0.78 白玻璃洗淡。标题区（header z2）仍落在拖拽层（drag-region z3）
   之下 = 可拖拽；关闭按钮单独提到 z4（拖拽层之上）= 可点击 */
.header,
.tabs,
.body {
  position: relative;
  z-index: 2;
}

.header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 14px 18px 10px;
}

.title {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
}

.btn-close {
  position: relative;
  /* 拖拽层（z3）之上：点击正常，不被 drag-region 吞掉 */
  z-index: 4;
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--nahida-ink);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
}

.btn-close:hover {
  background: var(--nahida-hover-green);
}

.btn-close svg {
  width: 15px;
  height: 15px;
  stroke: currentColor;
  stroke-width: 1.8;
  stroke-linecap: round;
  fill: none;
}

.tabs {
  position: relative;
  display: flex;
  gap: 8px;
  padding: 0 18px 10px;
}

/* 滑动指示器：位置/宽度由脚本按当前标签测量（无硬编码像素），
   移动只动 translate 与 width，曲线/时长取动效模块的令牌。 */
.tab-pill {
  position: absolute;
  top: 0;
  left: 0;
  width: 0;
  height: 30px;
  border-radius: var(--nahida-radius);
  background: var(--nahida-green);
  pointer-events: none;
  transition:
    transform var(--m-dur-base) var(--m-ease-standard),
    width var(--m-dur-base) var(--m-ease-standard);
}

.tab {
  position: relative;
  z-index: 1;
  padding: 6px 18px;
  border: none;
  border-radius: var(--nahida-radius);
  background: transparent;
  color: var(--nahida-ink);
  font-size: var(--nahida-font-sm);
  cursor: pointer;
  transition: color var(--m-dur-base) var(--m-ease-standard);
}

.tab:hover {
  background: var(--nahida-hover-green);
}

/* 选中态颜色由指示器承载；按钮本身透明，避免"两层底色"叠出深绿 */
.tab.active {
  background: transparent;
  color: var(--nahida-text-on-green);
}

.tab-content {
  will-change: translate, opacity;
}

.body {
  flex: 1;
  padding: 10px 18px 18px;
  overflow-y: auto;
  /* 禁弹性回弹（2026-10-23 用户「向上滑的处顶反弹，预览跟随不行」）：
     overscroll 弹性动画由合成器驱动，不触发 scroll 事件且 getBoundingClientRect
     感知不到视觉位移；缩略图与 DOM 同源后仍保留禁回弹，避免整页位移；
     桌面应用设置面板惯例也无回弹 */
  overscroll-behavior: none;
}

/* 设置页滚动条：参考 macOS 覆盖式滚动条——细、圆头、半透明拇指，无轨道无箭头；
   默认几乎隐形，悬停/拖动时加深（不改布局尺寸） */
.body {
  scrollbar-width: thin;
  scrollbar-color: rgba(60, 60, 67, 0.28) transparent;
}
.body::-webkit-scrollbar {
  width: 8px;
  height: 8px;
  background: transparent;
}
.body::-webkit-scrollbar-track {
  background: transparent;
}
.body::-webkit-scrollbar-thumb {
  min-height: 36px;
  border: 2px solid transparent;
  border-radius: 999px;
  background: rgba(60, 60, 67, 0.26);
  background-clip: padding-box;
}
.body::-webkit-scrollbar-thumb:hover {
  background: rgba(60, 60, 67, 0.42);
  background-clip: padding-box;
}
.body::-webkit-scrollbar-thumb:active {
  background: rgba(60, 60, 67, 0.55);
  background-clip: padding-box;
}
.body::-webkit-scrollbar-corner {
  background: transparent;
}

/* 行内提示条：淡绿底深绿字（成功/操作反馈）；淡红底赤褐字（错误/拒绝，
   与 .hk-warn 同取暖调赤褐——全局调色板无红色令牌） */
.rows {
  /* 内容切换动画由外层 <Motion mode="axisX|axisXBack"> 负责——
     这里再挂一条 fade 会变成"淡入 + 滑入"两层叠加（同一动作两套机制）。 */
  display: flex;
  flex-direction: column;
  gap: 10px;
}

/* ---------- 分组卡片（v9.0 线框落地·2026-10-22） ---------- */

/* 分组卡片：不透明浅底 + 淡墨描边（md 画的卡片外框真实落地） */
.group {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
  transition: opacity var(--nahida-dur) var(--nahida-ease);
}

/* 卡片标题：15px/600 对齐 .tm-head h2，下方淡墨标题分隔线（md 画的线真实落地） */
.group-title {
  padding: 12px 16px;
  font-size: 15px;
  font-weight: 600;
  border-bottom: 1px solid var(--nahida-glass-border);
}

/* 组内设置行：无独立边框透明背景，左文案右控件；相邻行间淡墨分隔线 */
.group-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 12px 16px;
  background: transparent;
}

.group-row + .group-row {
  border-top: 1px solid var(--nahida-glass-border);
}

/* 禁用行（纯 SDR 环境的 HDR 相关项）：灰色 + 不可交互 */
.group-row.off {
  opacity: 0.45;
}

.group-row.off .seg,
.group-row.off .ev {
  pointer-events: none;
}

/* 纵向行（文件名模板：文案在上、输入框在下） */
.group-row.col {
  flex-direction: column;
  align-items: stretch;
  gap: 6px;
  padding: 10px 16px;
}

.group-sub {
  margin-left: 6px;
  font-size: 11px;
  font-weight: 400;
  opacity: 0.55;
}

/* 日志展开块（日志查看展开区）：目录路径 + 等宽 textarea；与相邻行间分隔线 */
.log-expand {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 2px 14px 12px;
}

.group-row + .log-expand,
.log-expand + .group-row {
  border-top: 1px solid var(--nahida-glass-border);
}

.row-text {
  flex: 1;
  min-width: 0;
}

.row-text h2 {
  margin: 0 0 4px;
  font-size: 14px;
  font-weight: 600;
}

.row-text p {
  margin: 0;
  font-size: 12px;
  line-height: 1.4;
  opacity: 0.55;
  overflow-wrap: break-word;
}

.row-text .dir {
  font-family: Consolas, "Microsoft YaHei", monospace;
}

/* 占用/失效提示（防坑③）：全局调色板无红色令牌，取暖调赤褐（与深墨
   ink 同族低饱和，行内提示不抢主视觉、又与 0.55 透明说明文字可辨） */
.row-text .hk-warn {
  margin-top: 4px;
  color: #a85a4f;
  opacity: 1;
}

/* 通用按钮（更改目录/提权重启）：不透明浅底控件（材质收敛 --panel-bg） */
.btn {
  flex-shrink: 0;
  padding: 7px 16px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
  color: var(--nahida-ink);
  font-size: var(--nahida-font-sm);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
  white-space: nowrap;
}

.btn:hover {
  background: var(--nahida-hover-green);
}

/* 清除日志属删除/危险类动作：静止正文墨色、**仅悬停**才泛暗红（与顶部工具栏✕、
   部分映射取消同族——统一「悬停上色」，--nahida-danger）；不动通用 .btn（否则误伤更改目录/提权重启） */
.btn.btn-danger:hover {
  background: var(--nahida-danger-wash);
  color: var(--nahida-danger);
}

/* 禁用态（管理员权限已提升）：灰显 + 不可点，文案已提示处于该状态 */
.btn:disabled {
  opacity: 0.55;
  cursor: default;
  background: var(--panel-bg);
}

/* 热键按钮：常态显示当前键；录制态绿底提示「按下新组合键」 */
.btn-hk {
  flex-shrink: 0;
  min-width: 120px;
  padding: 7px 16px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
  color: var(--nahida-ink);
  font-size: var(--nahida-font-sm);
  font-weight: 600;
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
  white-space: nowrap;
}

.btn-hk:hover {
  background: var(--nahida-hover-green);
}

.btn-hk.recording {
  background: var(--nahida-green);
  border-color: var(--nahida-green);
  color: var(--nahida-text-on-green);
  font-weight: 400;
}

/* 档位单选组（色深/HDR输出/延迟/完成后）：贴合按钮组，选中绿底 */
/* 互斥分段条（Apple 分段控件的理念，2026-12-09 用户要求"竖线和圆角不冲突"）：
   1) **选中面是唯一的形状**：圆角胶囊浮在轨道里、与轨道边留 2px 内缩（padding），
      不贴边、不与轨道圆角抢同一个转角；
   2) **分隔线只是装饰**：落点在内缩后的按钮左边界，天生不碰轨道圆角；选中面相邻的
      两条还会让位（下方 .active 规则），所以永不会被选中面切过；
   3) **选中不改文字度量**（不加粗）：否则档位宽度跳、胶囊宽度跟着跳。 */
/* 互斥分段条（2026-12-09 重设计，Apple 分段控件理念）：
   轨道是一整块浅内凹底、**没有任何分隔线**——选中胶囊是唯一形状。"竖线与圆角
   冲突"的根因是分隔线要占用胶囊的转角；Apple 的解法是干脆不画线：档位区隔由
   胶囊表达，轨道只负责"这是一整组"。 */
.seg {
  flex-shrink: 0;
  display: flex;
  padding: 2px;
  border-radius: var(--nahida-radius);
  overflow: hidden;
  background: rgba(70, 65, 58, 0.07);
  flex-wrap: wrap;
  max-width: 100%;
}

.seg button {
  padding: 5px 12px; /* 2px 内缩后仍保持原有总高 */
  border: none;
  background: transparent;
  color: var(--nahida-ink);
  font-size: var(--nahida-font-sm);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease);
  white-space: nowrap;
}

/* 未选中档位悬停：与标记工具栏按钮一致，只叠 --nahida-hover-green 淡洗底；
   选中态由绿胶囊指示器承载，不叠两层底 */
.seg button:not(.active):not(:disabled):hover {
  background: var(--nahida-hover-green);
}

/* 选中高亮由 v-seg-pill 承载（S8 统一指示器）：按钮自身透明，绿块从旧档滑到新档。
   `.active` = **单选**语义（互斥档位）；多选（HDR 内容输出 `.fmt-chip`）仍用 `.on`，
   不挂指示器（多选没有"左右切换"的语义）。 */
.seg button.active {
  background: transparent;
  color: var(--nahida-text-on-green);
  /* 不加粗：加粗会改变文字宽度 → 档位与胶囊宽度跳变（Apple 也靠选中面表意，不靠字重） */
}

/* 指示器外观：与轨道圆角**同心**——外层 --nahida-radius 减去 2px 内缩 */
.seg :deep(.m-seg-pill) {
  border-radius: calc(var(--nahida-radius) - 2px);
}

/* 禁用档位（HDR 保存 JXR：无 HDR 屏置灰不可点） */
.seg button:disabled {
  opacity: 0.45;
  cursor: default;
}

/* HDR 输出多选：独立平按钮，不共用互斥 seg 的分隔线/内挤布局 */
.fmt-opts {
  display: flex;
  flex-shrink: 0;
  flex-wrap: wrap;
  gap: 10px;
}
/* 多选芯片（Apple 理念，2026-12-09 重设计）：**勾号表达已选 + 淡色洗底**。
   不用实心填充——实心绿在视觉上读作"单选且唯一"，与"可多选、可再点取消"相反。
   勾号位恒占宽（未选时透明），所以切换不会引起整行宽度跳动。 */
.fmt-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 30px;
  padding: 0 12px;
  border: none;
  border-radius: 8px;
  background: rgba(70, 65, 58, 0.07);
  color: var(--nahida-ink);
  font-size: var(--nahida-font-sm);
  font-weight: 400;
  cursor: pointer;
  white-space: nowrap;
  transition:
    background var(--m-dur-quick) var(--m-ease-standard),
    color var(--m-dur-quick) var(--m-ease-standard);
}
.fmt-tick {
  width: 12px;
  height: 12px;
  flex-shrink: 0;
  fill: none;
  stroke: currentColor;
  stroke-width: 2.6;
  stroke-linecap: round;
  stroke-linejoin: round;
  opacity: 0; /* 未选：占位不显形 */
  transition: opacity var(--m-dur-quick) var(--m-ease-standard);
}
.fmt-chip:hover {
  background: var(--nahida-hover-green);
}
.fmt-chip.on {
  background: var(--nahida-hover-green);
  color: var(--nahida-green-deep);
  font-weight: 600;
}
.fmt-chip.on .fmt-tick {
  opacity: 1;
}
.fmt-chip.on:hover {
  background: var(--nahida-green-soft);
}
.fmt-chip:disabled {
  opacity: 0.45;
  cursor: default;
}

/* 清除日志控件区（seg 范围选择 + 清除按钮）：右侧堆叠对齐 */
.clear-ctl {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 8px;
}

/* EV 滑杆（色调映射自定义档）：绿滑块（accent-color 系统染色），数值右对齐等宽 */
.ev {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  gap: 8px;
}

/* 滑杆统一样式（2026-11-07 用户反馈「拖动头和轨道一个绿色很诡异、悬停白底不好看」）：
   去 accent-color 系统染色，改用 -webkit-appearance:none 完全自控——
   轨道用中性浅灰绿背景、拖动头用主色草绿（两者区分明显）；
   悬停仅微放大 + 阴影加深，杜绝 Chromium 原生白色覆盖层。 */
.ev input[type="range"],
.tm-slider input[type="range"] {
  -webkit-appearance: none;
  appearance: none;
  height: 6px;
  border-radius: 3px;
  background: #d4ddd0; /* 轨道中性浅灰绿（比主色深、比背景亮，与拖动头分离） */
  outline: none;
  cursor: pointer;
}
.ev input[type="range"]::-webkit-slider-thumb,
.tm-slider input[type="range"]::-webkit-slider-thumb {
  -webkit-appearance: none;
  appearance: none;
  width: 16px;
  height: 16px;
  border-radius: 50%;
  background: var(--nahida-green);
  border: 2px solid #fff;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.18);
  cursor: grab;
  transition: transform var(--m-dur-quick) var(--m-ease-plain),
    box-shadow var(--m-dur-quick) var(--m-ease-plain);
}
.ev input[type="range"]::-webkit-slider-thumb:hover,
.tm-slider input[type="range"]::-webkit-slider-thumb:hover {
  transform: scale(1.12);
  box-shadow: 0 2px 5px rgba(0, 0, 0, 0.22);
}
.ev input[type="range"]::-webkit-slider-thumb:active,
.tm-slider input[type="range"]::-webkit-slider-thumb:active {
  cursor: grabbing;
  transform: scale(1.05);
  background: var(--nahida-green-soft);
}

.ev-val {
  flex-shrink: 0;
  min-width: 44px;
  font-size: var(--nahida-font-sm);
  font-weight: 500;
  font-variant-numeric: tabular-nums;
  text-align: right;
}

/* 文件名模板输入框：不透明浅底控件（材质收敛 --panel-bg） */
.tpl {
  width: 100%;
  box-sizing: border-box;
  padding: 7px 10px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
  color: var(--nahida-ink);
  font: 13px Consolas, "Microsoft YaHei", monospace;
  outline: none;
}

.tpl:focus {
  border-color: var(--nahida-green, #9ec07c);
}

/* 文件名实时预览（输入框正下方、变量栏之上） */
.tpl-preview {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  padding: 0 2px;
  font-size: 11px;
  color: var(--nahida-ink-dim, #888);
}
.tpl-preview code {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--nahida-ink);
  font: 11px Consolas, "Microsoft YaHei", monospace;
}

  .tpl-tags {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin-top: 8px;
  }
  .tpl-add-hint {
    font-size: 11px;
    opacity: 0.55;
    margin-right: 2px;
  }
  .tpl-tag {
    height: 26px;
    padding: 0 10px;
    border: 1px solid var(--nahida-glass-border);
    border-radius: 7px;
    background: var(--panel-bg);
    color: var(--nahida-ink);
    font: 12px "Microsoft YaHei", sans-serif;
    cursor: pointer;
  }
  .tpl-tag:hover {
    background: var(--nahida-hover-green);
  }
  .tpl-hint {
  font-size: 11px !important;
}

/* 日志合并视图（L3 merge UI 2026-10-21）：只读等宽预览，固定高度滚动 */
.log-view {
  width: 100%;
  box-sizing: border-box;
  height: 220px;
  padding: 7px 10px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
  color: var(--nahida-ink);
  font: 12px Consolas, "Microsoft YaHei", monospace;
  outline: none;
  resize: none;
  white-space: pre;
  overflow: auto;
}

/* ---------- 应用名单（新方案 7.x） ---------- */

/* 组头（标题 + 集合级 [+]）：与 row 同款浅底卡片内的横向布局 */
.list-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px 16px;
  flex-wrap: wrap;
}

/* 组头批量操作按钮组（2026-10-29）：全选/移出所选/移入/删除选中统一排布，
   窄窗时换行不挤压左侧标题；「＋ 添加」保留常规尺寸作主要动作 */
.list-ops {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
  flex-wrap: wrap;
}

/* 候选搜索框：限宽紧凑（与条目整行同宽时视觉占比过重，与批量按钮区分层级） */
.cand-search {
  width: 52%;
  min-width: 170px;
}

/* 清单条目：浅底描边行，左名右控件（白名单中间带细分 seg） */
.list-item {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
}

.list-item input[type="checkbox"] {
  flex-shrink: 0;
  width: 15px;
  height: 15px;
  margin: 0;
  accent-color: var(--nahida-green);
}

.item-exe {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  line-height: 1.5;
  overflow-wrap: break-word;
}

/* 名单条目名可点击（进入改名） */
.item-exe.clickable {
  cursor: pointer;
}

.item-exe.clickable:hover {
  text-decoration: underline;
}

/* 原名弱化显示（已改名条目）：灰小字随在别名旁，不改回/没改则不渲染 */
.item-orig {
  margin-left: 8px;
  font-size: 11px;
  opacity: 0.55;
}

/* 改名编辑框（替换条目名行内显示） */
.item-rename {
  flex: 1;
  min-width: 0;
}

/* 空清单提示 */
.list-empty {
  margin: 0;
  font-size: 12px;
  /* 与说明灰字（.row-text p）同行高：空态提示与说明同属「说明块」，
     行高不一致会产生视觉行距差（2026-10-29 用户图证不协调） */
  line-height: 1.4;
  opacity: 0.55;
}

/* 空态提示紧跟说明灰字（2026-10-29 用户图证：灰字行间距不得大于
   标题→说明间距）：.am-group 的 gap 8px 服务于条目行；空态提示与说明
   同属一个说明块，收回 4px 后与 h3→p（margin 4px）同级，视觉行距统一 */
.list-head + .list-empty {
  margin-top: -4px;
}

/* 条目级小按钮（[↩]/[×]/[＋白]/[＋黑]）：紧凑不抢视觉 */
.btn-sm {
  flex-shrink: 0;
  padding: 3px 11px;
  font-size: 12px;
}

/* 候选清单彻底移除按钮（2026-10-12 用户提醒「注意 － 和 × 的区别」）：
 * 名单条目「↩」= 移出名单回候选（软移除，条目不丢失）；候选条目「×」=
 * 彻底移出清单（硬移除）——危险语义 2026-11-02 起与顶部✕/部分映射取消/清除日志
 * 同族：静止中性（回 .btn 正文墨色）、仅悬停泛低饱和暖红，× 与 ↩ 靠图标形状区分 */
.btn-del:hover {
  background: var(--nahida-danger-wash);
  color: var(--nahida-danger);
}

/* 开关（光标）：浅底胶囊（关=淡墨轨道）+ 白滑块圆点，开=绿底 */
.toggle {
  flex-shrink: 0;
  position: relative;
  width: 42px;
  height: 23px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: 12px;
  background: rgba(70, 65, 58, 0.16);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease), box-shadow var(--nahida-dur) var(--nahida-ease);
}
/* 悬停只加淡洗光环，不改尺寸/位置（与标记界面的悬停预告同语义） */
.toggle:hover {
  box-shadow: 0 0 0 3px var(--nahida-hover-green);
}

.toggle i {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 17px;
  height: 17px;
  border-radius: 50%;
  background: var(--panel-bg);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.25);
  transition: transform var(--nahida-dur) var(--nahida-ease);
}

.toggle.on {
  background: var(--nahida-green);
  border-color: var(--nahida-green);
}

.toggle.on i {
  transform: translateX(19px);
}

/* 字体许可显著声明（2026-09-04 字体收尾）：固定窗口底部、三标签页恒可见，
   满足 HarmonyOS Sans Fonts License Agreement 第 2.1 条「显著声明」要求 */
.font-credit {
  position: relative;
  z-index: 2;
  flex-shrink: 0;
  padding: 5px 18px 8px;
  font-size: 11px;
  line-height: 1.5;
  text-align: center;
  color: var(--nahida-ink);
  opacity: 0.55;
  overflow-wrap: break-word;
}

/* 右下角缩放手柄：右下斜线指示（浅底上淡墨，低调不抢视觉） */
.resize-se {
  position: absolute;
  right: 0;
  bottom: 0;
  width: 20px;
  height: 20px;
  z-index: 5;
  cursor: nwse-resize;
}

.resize-se::after {
  content: "";
  position: absolute;
  right: 4px;
  bottom: 4px;
  width: 7px;
  height: 7px;
  border-right: 1.5px solid rgba(70, 65, 58, 0.35);
  border-bottom: 1.5px solid rgba(70, 65, 58, 0.35);
}

/* ---------- 处理页：色调映射卡片 + 样本预览（v9.0 2.2） ---------- */

/* 色调映射卡片：实线白底卡片（方案线框「实线白底卡片」），头部模式档 + 左右两栏 */
.tm-card {
  padding: 16px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
}

.tm-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
}

/* 卡片级说明（功能解释·一行不冗长）：12px / 400 / opacity 0.55 */
.tm-desc {
  margin: 6px 0 0;
  font-size: 12px;
  font-weight: 400;
  opacity: 0.55;
}

/* 仅自定义档展开主体时，说明行与主体间加分隔线 + 留白（说明归属头部块）；
   其他档仅模式行 + 说明，不留悬空分隔线（避免视觉断裂） */
.tm-card.custom .tm-head {
  padding-bottom: 2px;
}

.tm-card.custom .tm-desc {
  padding-bottom: 12px;
  margin-bottom: 12px;
  border-bottom: 1px solid var(--nahida-glass-border);
}

.tm-head h2 {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
}

/* 卡片主体：纵向布局（调整区在上、样本预览在下）——横向塞两栏实测太挤，
   预览移调整下方占全宽（2026-10-21 用户裁定） */
.tm-body {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

/* 调整区：五滑杆纵排，行间距 10px（原 4px 太挤·鸿蒙 8dp 呼吸感） */
.tm-adjust {
  min-width: 0;
  position: relative;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

/* 滑杆行：label（左固定宽对齐）+ slider（中 flex:1 自适应）+ value（右等宽） */
.tm-slider {
  display: flex;
  align-items: center;
  gap: 10px;
}

.tm-slider-label {
  flex: 0 0 72px;
  font-size: 13px;
  font-weight: 500;
  white-space: nowrap;
}

.tm-slider input[type="range"] {
  flex: 1;
  min-width: 0;
}

/* 样本预览：SDR 参考缩略图 + 名称/[×] + ⊕ 添加（纵向布局下占全宽） */
.tm-preview {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.pv-mode {
  display: flex;
  align-items: center;
  gap: 8px;
}

.pv-mode-label {
  font-size: 13px;
  font-weight: 600;
}

.pv-grid {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  align-items: stretch;
}

/* 图卡片：槽（实时缩略图）+ 名称/[×] 说明行——平权无选中态 */
.pv-card {
  width: 160px;
}

.pv-slot {
  height: 110px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
  overflow: hidden;
}

.pv-thumb {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: contain;
}

/* 缩略图槽：img contain，背景仅图片加载前可见 */

/* 槽下说明行：名称截断 + [×] 移除 */
.pv-cap {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px;
  margin-top: 3px;
}

.pv-name {
  flex: 1;
  min-width: 0;
  font-size: 11px;
  opacity: 0.55;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.pv-x {
  flex-shrink: 0;
  width: 17px;
  height: 17px;
  display: grid;
  place-items: center;
  padding: 0;
  border: 1px solid var(--nahida-glass-border);
  border-radius: 50%;
  background: var(--panel-bg);
  color: var(--nahida-ink);
  font-size: 11px;
  line-height: 1;
  cursor: pointer;
}

.pv-x:hover {
  background: var(--nahida-hover-green);
}

/* ⊕ 添加：与缩略图槽等大（160×100）·纯图形无文字·悬停区域高亮 */
.pv-add {
  width: 160px;
  height: 100px;
  display: grid;
  place-items: center;
  padding: 0;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: transparent;
  color: var(--nahida-ink);
  cursor: pointer;
  transition: background var(--nahida-dur) var(--nahida-ease), border-color var(--nahida-dur) var(--nahida-ease), color var(--nahida-dur) var(--nahida-ease);
}

.pv-add svg {
  width: 26px;
  height: 26px;
  stroke: currentColor;
  stroke-width: 1.6;
  stroke-linecap: round;
  fill: none;
}

.pv-add:hover {
  background: var(--nahida-hover-green);
}

.pv-empty {
  margin: 0;
  font-size: 12px;
  opacity: 0.55;
}

/* 按应用映射卡片（v9.0 2.2 用户裁定展开——二级视图折叠实测观感差）：
   与色调映射卡片同款白底圆角，头部标题 + 分隔线，内部三组名单纵向排列 */
.am-card {
  padding: 16px;
  border: 1px solid var(--nahida-glass-border);
  border-radius: var(--nahida-radius);
  background: var(--panel-bg);
}

.am-head {
  padding-bottom: 12px;
  margin-bottom: 4px;
  border-bottom: 1px solid var(--nahida-glass-border);
}

.am-head h2 {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
}

/* 卡片内名单分组：组间留白呼吸（鸿蒙 8dp 基准间距体系），组顶细分隔线 */
.am-group {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 14px 0;
}

.am-group + .am-group {
  border-top: 1px solid var(--nahida-glass-border);
}

/* 组内标题字重分层（Apple HIG 视觉层次）：h3 主标题 600、说明 p 弱化 */
.am-group .row-text h3 {
  margin: 0 0 4px;
  font-size: 13px;
  font-weight: 600;
}

/* 保存页输出格式小字说明（v9.0 2.3：两条生效条件·组内提示行） */
.fmt-hint {
  margin: 0;
  padding: 0 14px 10px;
  font-size: 11px;
  opacity: 0.55;
}
</style>
