/**
 * 标注渲染引擎（D1，Canvas 2D）：元素数据 → 画布绘制。
 *
 * 预览与导出共用（预览 canvas / 导出 offscreen canvas 同一批函数）——
 * 所见即所得由「同模型同渲染」保证，导出图与预览零偏差。
 * 马赛克元素需采样底层图像（成品图）：预览传成品图 img，导出传同一 img
 * （导出与预览共用 resultSrc，采样结果一致）。
 */
import { SHAPE_KINDS, type AnnoEl } from "./model";

/** 选中框控制点半径（物理像素） */
export const HANDLE_R = 4.5;
/** 命中判定半宽（物理像素，约 3.5px 容差） */
export const HIT_EPS = 5;

/** 2.2-c/d/e + 2.3：已迁移后端渲染的工具集（NLS_HDR_ANNO 门控开时前端预览停画这些
 * 本体，由 HDR 层渲染——6 图形工具走 t5 D2D1 矢量层、mosaic 走 PSMain t6 uv 量化
 * 块化、text 走 D2D1 DirectWrite 文字（2.3）。选中/悬停光晕对 6 图形工具也停画
 * （t5 垫于本体下方）；mosaic/text 无本体光晕（haloKind 排除）。renderSelection
 * 选中框（text/mosaic）门控开时由后端 UI 覆盖 Pass 接管（renderAll 内跳过·见下）。 */
export const BACKEND_ANNO_KINDS: ReadonlySet<string> = new Set([
  "rectangle",
  "ellipse",
  "line",
  "arrow",
  "pen",
  "highlight",
  "mosaic",
  "text",
]);

/** 直线/箭头两端点（sx,sy→ex,ey）读取：无两点字段时回退外接矩形对角 */
export function elEndpoints(el: AnnoEl) {
  const sx = el.sx ?? el.x;
  const sy = el.sy ?? el.y;
  const ex = el.ex ?? el.x + el.w;
  const ey = el.ey ?? el.y + el.h;
  return { sx, sy, ex, ey };
}

/** 由两点同步外接矩形（保持 w/h 恒正） */
export function syncRectFromEnds(el: AnnoEl) {
  const { sx, sy, ex, ey } = elEndpoints(el);
  el.x = Math.min(sx, ex);
  el.y = Math.min(sy, ey);
  el.w = Math.abs(ex - sx);
  el.h = Math.abs(ey - sy);
}

/** 文字外接矩形重算（PS 语义统一 r10 D：fontSize 是唯一尺寸源，外框恒贴合
 * 文本测量值）。与 OverlayWindow.confirmText 新建测量公式同源——
 * w = max(60, tw + fs*0.9)、h = fs*1.5，调用方负责锚定（中心/对角/对边）。
 * fontSize 下限 8 防退化（resize 拖过锚点比例钳制后此处兜底）。 */

/** 统一字体栈（2026-09-04 r15 字体统一）：HarmonyOS Sans SC（b 站客户端同款，
 * 华为免费商用许可；捆绑字体就位/系统已装时自动生效，否则回退微软雅黑）→
 * Microsoft YaHei（画布渲染与 textarea 输入同栈，修复确认前后字形不一致——
 * 旧 textarea 继承 global.css 的 YaHei UI/Segoe UI，与画布 YaHei 中文西文皆异）
 * → Segoe UI 西文兜底。与 global.css --nahida-font-stack、textarea CSS
 * 严格同序：测量/渲染/输入显示三端同栈，任何一端改必须三端同步。 */
export const ANNO_FONT_STACK =
  '"HarmonyOS Sans SC", "Microsoft YaHei", "Segoe UI", sans-serif';

export function recomputeTextRect(el: AnnoEl, fontSize: number) {
  const fs = Math.max(8, Math.round(fontSize));
  el.fontSize = fs;
  const mctx = document.createElement("canvas").getContext("2d");
  let tw = 0;
  if (mctx) {
    mctx.font = `${fs}px ${ANNO_FONT_STACK}`;
    tw = mctx.measureText(el.text ?? "").width;
  }
  el.w = Math.max(60, Math.ceil(tw + fs * 0.9));
  el.h = Math.ceil(fs * 1.5);
}

/** 底层采样图相对成品图物理尺寸的缩放（快照位图是 2x 降采样半分辨率，
 *  马赛克源矩形必须按位图实际像素换算，否则内容错位缩小） */
function srcScale(src: CanvasImageSource, refPx: number): number {
  const iw =
    (src as HTMLImageElement).naturalWidth ||
    (src as HTMLCanvasElement).width ||
    refPx;
  return iw / Math.max(1, refPx);
}

// ---------- 马赛克块缓存（用户反馈马赛克卡顿：拖动/重绘频繁重建小画布） ----------
// 键 = 元素 id；缓存画布覆盖**块对齐矩形**（ax,ay 起 aw×ah），几何逐帧变化时：
// 新选区不越界 → 零重建直接裁剪绘制；越界 → 并集重建 + 差集条带只块化新增区
// （全量块化 = 双线性降采样整块源区域，每帧 GPU 开销是卡顿根因）。
interface MosaicEntry {
  canvas: HTMLCanvasElement;
  src: CanvasImageSource | null;
  block: number;
  ax: number;
  ay: number;
  aw: number;
  ah: number;
}
const mosaicCache = new Map<number, MosaicEntry>();
/** 缓存上限保护：撤销/删除元素后残留 entry 防无限增长（超限删最旧） */
function trimMosaicCache() {
  if (mosaicCache.size <= 64) return;
  const first = mosaicCache.keys().next().value;
  if (first !== undefined) mosaicCache.delete(first);
}
/** 会话收口时清理（父组件会话结束时调用，防跨会话脏引用） */
export function clearMosaicCache() {
  mosaicCache.clear();
}

/** 单个元素绘制（坐标已按成品图物理像素就绪，直接绘制） */
export function renderAnnoEl(
  ctx: CanvasRenderingContext2D,
  el: AnnoEl,
  srcImg: CanvasImageSource | null
) {
  ctx.save();
  // 高亮颜色恒为 rgba(...) 合成色（highlightFill 生成，alpha 已含在颜色里）——
  // 再乘 opacity 是双重透明（0.3×0.3≈0.09 几乎不可见，自由涂抹「空心/看不见」
  // 根因之一）；马赛克同理恒不透明（打码遮罩语义，2026-10-12 用户实机裁定
  // 「马赛克怎么是半透明的，应该不透明」——旧数据/旧路径写入的半透明 opacity
  // 在此强制归 1）；其余元素用 opacity 统一透明度
  ctx.globalAlpha = el.kind === "highlight" || el.kind === "mosaic" ? 1 : el.opacity;
  // 2.4 亮度：rgb × brightness（Canvas 8-bit 域钳 [0,255]·后端 FP16 域可 >1.0——
  // 门控关 SDR 零回归路径同乘保两端视觉尽量一致；b=1 快速路径不换色）。
  const b = el.brightness ?? 1;
  ctx.strokeStyle = brightCss(el.color, b);
  ctx.fillStyle = brightCss(el.color, b);
  ctx.lineWidth = el.strokeWidth;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  if (el.dashed) ctx.setLineDash([el.strokeWidth * 2.5, el.strokeWidth * 1.8]);

  switch (el.kind) {
    case "rectangle": {
      // 封闭图形粗细极限（r14 用户裁定）：strokeWidth ≥ 短边时描边外扩会
      // 放大图形（居中描边每侧 sw/2）——极限时改为纯填充：几何保持原尺寸
      // 不变、完全填满，粗细只增不减地落到「填满」语义
      const side = Math.min(el.w, el.h);
      if (side > 0 && el.strokeWidth >= side) {
        ctx.fillRect(el.x, el.y, el.w, el.h);
      } else {
        ctx.strokeRect(el.x, el.y, el.w, el.h);
      }
      break;
    }
    case "ellipse": {
      const side = Math.min(el.w, el.h);
      ctx.beginPath();
      ctx.ellipse(el.x + el.w / 2, el.y + el.h / 2, Math.max(0, el.w / 2), Math.max(0, el.h / 2), 0, 0, Math.PI * 2);
      // 封闭图形粗细极限：同 rectangle 语义（填充不放大）
      if (side > 0 && el.strokeWidth >= side) {
        ctx.fill();
      } else {
        ctx.stroke();
      }
      break;
    }
    case "line": {
      const { sx, sy, ex, ey } = elEndpoints(el);
      ctx.beginPath();
      ctx.moveTo(sx, sy);
      ctx.lineTo(ex, ey);
      ctx.stroke();
      break;
    }
    case "arrow": {
      const { sx, sy, ex, ey } = elEndpoints(el);
      ctx.beginPath();
      ctx.moveTo(sx, sy);
      ctx.lineTo(ex, ey);
      ctx.stroke();
      // 箭头头部（沿方向向量旋转 ±150° 的两条短线，长度与描边宽成正比）
      const len = Math.max(12, el.strokeWidth * 5);
      const head = (tx: number, ty: number, ang: number) => {
        for (const off of [-1, 1]) {
          const a = ang + off * (Math.PI * 5 / 6);
          ctx.beginPath();
          ctx.moveTo(tx, ty);
          ctx.lineTo(tx + len * Math.cos(a), ty + len * Math.sin(a));
          ctx.stroke();
        }
      };
      head(ex, ey, Math.atan2(ey - sy, ex - sx));
      // 双头（2026-09-02 批 3）：起点同画箭头（方向反向）
      if (el.double) head(sx, sy, Math.atan2(sy - ey, sx - ex));
      break;
    }
    case "pen": {
      const pts = el.pts ?? [];
      ctx.setLineDash([]); // 笔迹恒实线（入口 dashed 对自由轨迹无意义且呈「空心」虚线感）
      if (pts.length < 2) break;
      // 单点降级为圆点（点击即松开的笔迹可见）
      if (pts.length === 2 && Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) < 1.5) {
        ctx.beginPath();
        ctx.arc(pts[0].x, pts[0].y, el.strokeWidth / 2, 0, Math.PI * 2);
        ctx.fill();
        break;
      }
      ctx.beginPath();
      ctx.moveTo(pts[0].x, pts[0].y);
      for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
      ctx.stroke();
      break;
    }
    case "text": {
      if (!el.text) break;
      const cx = el.x + el.w / 2;
      const cy = el.y + el.h / 2;
      ctx.font = `${el.fontSize ?? 36}px ${ANNO_FONT_STACK}`;
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      // 纯色填充（2026-09-03 用户裁定「文字的深底调整就没必要有了」——r12
      // 深底背景（textBg）废除：旧数据 textBg=true 也按纯色渲染，同源
      // 2026-09-03 裁定「文字的黑色阴影完全没必要」——深色描边阴影删除，
      // 仅保留 fillText；2.4 亮度同乘（顶部 strokeStyle/fillStyle 已乘）
      ctx.fillStyle = brightCss(el.color, b);
      ctx.fillText(el.text, cx, cy);
      break;
    }
    case "highlight": {
      ctx.fillStyle = brightCss(el.color, b);
      if (el.hlShape === "ellipse") {
        ctx.beginPath();
        ctx.ellipse(
          el.x + el.w / 2,
          el.y + el.h / 2,
          Math.max(0, el.w / 2),
          Math.max(0, el.h / 2),
          0,
          0,
          Math.PI * 2
        );
        ctx.fill();
      } else if (el.hlShape === "free") {
        // 自由高亮：闭合多边形填充（2026-09-03 用户裁定「参考绘制自由截图
        // 区域的逻辑」——轨迹未闭合时自动闭合：closePath 直线回起点 =
        // 选区自由形状「末点补起点」同款语义，并填充封闭区域；荧光笔涂抹
        // 语义退役）
        const pts = el.pts ?? [];
        ctx.setLineDash([]);
        if (pts.length < 2) break;
        if (pts.length === 2 && Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) < 1.5) {
          // 单点降级圆点
          ctx.beginPath();
          ctx.arc(pts[0].x, pts[0].y, el.strokeWidth * 2, 0, Math.PI * 2);
          ctx.fill();
          break;
        }
        ctx.beginPath();
        ctx.moveTo(pts[0].x, pts[0].y);
        for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
        ctx.closePath(); // 自动闭合：末点直连起点，填充封闭区域
        ctx.fill();
      } else {
        ctx.fillRect(el.x, el.y, el.w, el.h);
      }
      break;
    }
    case "mosaic": {
      // 像素块化：底层图区域 → 小画布（块大小降采样）→ 最近邻放大回原尺寸。
      // 双线性降采样抗锯齿（默认 imageSmoothing）→ 放大关平滑 = 硬块边缘。
      // 源矩形按 srcScale 换算（快照位图半分辨率）。
      if (srcImg) {
        const block = Math.max(4, Math.floor(el.strokeWidth));
        const s = srcScale(srcImg, ctx.canvas.width);
        // 块对齐覆盖矩形（物理坐标，block 对齐保证条带块化结果与全量一致）
        const nax = Math.floor(el.x / block) * block;
        const nay = Math.floor(el.y / block) * block;
        const naxr = Math.ceil((el.x + el.w) / block) * block;
        const nayr = Math.ceil((el.y + el.h) / block) * block;
        let cur = mosaicCache.get(el.id);
        if (cur && cur.src === srcImg && cur.block === block) {
          const contained =
            nax >= cur.ax &&
            nay >= cur.ay &&
            naxr <= cur.ax + cur.aw &&
            nayr <= cur.ay + cur.ah;
          if (!contained) {
            // 并集重建：旧内容搬移 + 差集 4 条带增量块化（条带块对齐，
            // 与新覆盖求交且与旧覆盖求差——左/右带取并集高、上/下带取并集宽）
            const ux = Math.min(nax, cur.ax);
            const uy = Math.min(nay, cur.ay);
            const uxr = Math.max(naxr, cur.ax + cur.aw);
            const uyr = Math.max(nayr, cur.ay + cur.ah);
            const bw = Math.min(32767, Math.max(1, Math.round((uxr - ux) / block)));
            const bh = Math.min(32767, Math.max(1, Math.round((uyr - uy) / block)));
            const small = document.createElement("canvas");
            small.width = bw;
            small.height = bh;
            const sctx = small.getContext("2d");
            if (sctx) {
              sctx.drawImage(cur.canvas, (cur.ax - ux) / block, (cur.ay - uy) / block);
              const strip = (cx: number, cy: number, cw: number, ch: number) => {
                if (cw <= 0 || ch <= 0) return;
                sctx.drawImage(
                  srcImg,
                  cx * s,
                  cy * s,
                  cw * s,
                  ch * s,
                  (cx - ux) / block,
                  (cy - uy) / block,
                  cw / block,
                  ch / block
                );
              };
              strip(nax, nay, Math.min(naxr, cur.ax) - nax, nayr - nay); // 左带
              strip(Math.max(nax, cur.ax + cur.aw), nay, naxr - Math.max(nax, cur.ax + cur.aw), nayr - nay); // 右带
              strip(nax, nay, naxr - nax, Math.min(nayr, cur.ay) - nay); // 上带
              strip(nax, Math.max(nay, cur.ay + cur.ah), naxr - nax, nayr - Math.max(nay, cur.ay + cur.ah)); // 下带
              cur = { canvas: small, src: srcImg, block, ax: ux, ay: uy, aw: uxr - ux, ah: uyr - uy };
              mosaicCache.set(el.id, cur);
              trimMosaicCache();
            }
          }
        } else {
          // 新建缓存画布（全量块化）
          const bw = Math.min(32767, Math.max(1, Math.round((naxr - nax) / block)));
          const bh = Math.min(32767, Math.max(1, Math.round((nayr - nay) / block)));
          const small = document.createElement("canvas");
          small.width = bw;
          small.height = bh;
          const sctx = small.getContext("2d");
          if (sctx) {
            sctx.drawImage(srcImg, nax * s, nay * s, (naxr - nax) * s, (nayr - nay) * s, 0, 0, bw, bh);
            cur = { canvas: small, src: srcImg, block, ax: nax, ay: nay, aw: naxr - nax, ah: nayr - nay };
            mosaicCache.set(el.id, cur);
            trimMosaicCache();
          }
        }
        if (cur) {
          // 当前矩形从缓存画布裁剪绘制（源 = 相对覆盖矩形的块坐标）
          ctx.imageSmoothingEnabled = false;
          ctx.drawImage(
            cur.canvas,
            (el.x - cur.ax) / block,
            (el.y - cur.ay) / block,
            el.w / block,
            el.h / block,
            el.x,
            el.y,
            el.w,
            el.h
          );
          ctx.imageSmoothingEnabled = true;
        } else {
          // 降级灰块（理论不可达：缓存画布创建失败）
          ctx.fillStyle = "rgba(120, 120, 120, 0.6)";
          ctx.fillRect(el.x, el.y, el.w, el.h);
        }
      } else {
        // 无底层图（理论不可达：成品图先于标注层就绪）：灰块占位降级
        ctx.fillStyle = "rgba(120, 120, 120, 0.6)";
        ctx.fillRect(el.x, el.y, el.w, el.h);
      }
      break;
    }
  }
  ctx.restore();
}

/** #RRGGBB → rgba(半透明)（光晕本色化用）：非法/非六位 hex 回退选区绿
 * （r8 绿规范：主色草绿——与选中态视觉同族，可观测降级不隐身）*/
function hexA(hex: string, a: number): string {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  if (!m) return `rgba(158, 192, 124, ${a})`;
  const n = parseInt(m[1], 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${a})`;
}

/** 2.4 亮度消费（Canvas 门控关路径·SDR 8-bit 域）：颜色 rgb 分量 × min(b,1)
 * ——b>1 饱和到 1（保原色·不发白）。旧实现 ×b 后 clamp255：b=2~4 时非纯色
 * 的 G/B 通道随 R 一起被放大饱和 → 红线保存后变白线（实机缺陷 2026-10-19）。
 * SDR 域语义：>1.0 的 HDR 亮度由后端 FP16 域表达（门控开显示·真 HDR）；
 * Canvas 位图 / SDR 预览 / PNG 保存 / 复制均钳 ≤1（与 PSMain min(rgb,a) 钳制
 * 同口径·所见即所得）。b<1 正常调暗。解析 #hex/rgb()/rgba()；其他色名
 * 原样返回（亮度对罕见色名不生效·降级不隐身）。 */
function brightCss(color: string, b: number): string {
  if (Math.abs(b - 1) < 1e-4) return color;
  const bs = Math.min(b, 1);
  const clamp255 = (v: number) => Math.min(255, Math.max(0, Math.round(v)));
  const hex = /^#?([0-9a-f]{6})$/i.exec(color.trim());
  const fn = /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)\s*(?:,\s*([\d.]+)\s*)?\)$/i.exec(
    color.trim()
  );
  if (hex) {
    const n = parseInt(hex[1], 16);
    return `rgba(${clamp255(((n >> 16) & 255) * bs)}, ${clamp255(((n >> 8) & 255) * bs)}, ${clamp255((n & 255) * bs)}, 1)`;
  }
  if (fn) {
    const a = fn[4] != null ? +fn[4] : 1;
    return `rgba(${clamp255(+fn[1] * bs)}, ${clamp255(+fn[2] * bs)}, ${clamp255(+fn[3] * bs)}, ${a})`;
  }
  return color; // 名字色等：不解析·原样
}

/** 全量重绘：清屏 → 逐元素绘制（选中形状先垫高亮光晕）→ 选中框（仅文字/马赛克）。
 * hoverId：悬停候选光晕（重叠循环选择的滚轮候选项，低强度版本，2026-09-03）
 * skipBodyKinds（2.2-c/d/e+2.3）：已迁后端的 kind 集——命中者跳过本体 renderAnnoEl
 * **与选中/悬停光晕 renderShapeHalo**（图形由 HDR 层 t5 渲染、mosaic 由 PSMain t6
 * 块化、text 由 DirectWrite），renderSelection 选中框（仅 text/mosaic）门控开时
 * 后端 UI 覆盖 Pass 接管——门控开（skipBodyKinds 非空）时 Canvas 2D 零绘制清屏早退
 * （2026-10-19 缩放卡顿优化：省遍历；门控切换瞬间旧帧被清空·后端帧透出无叠影）；
 * 导出路径恒传 null（离屏 canvas 不走 HDR 层，须画全）。 */
export function renderAll(
  ctx: CanvasRenderingContext2D,
  els: AnnoEl[],
  selectedId: number | null,
  srcImg: CanvasImageSource | null,
  hoverId: number | null = null,
  skipBodyKinds: ReadonlySet<string> | null = null,
  caret: CaretRect | null = null
) {
  ctx.clearRect(0, 0, ctx.canvas.width, ctx.canvas.height);
  // 2.3 性能（2026-10-19 用户反馈缩放卡顿）：门控开时 9 工具本体/光晕/选中框
  // 全由后端渲染——Canvas 2D 零绘制，清屏后直接返回（每帧省遍历 + 绘制分支）。
  if (skipBodyKinds) return;
  for (const el of els) {
    // r5c：选中形状用高亮光晕代替选中框（画在元素下方垫底）。光晕能力由
    // renderShapeHalo 的 kind 分支单一裁决，此处不重复门控（r8 根治：pen 曾因
    // 门控 SHAPE_KINDS 遗漏而无选中反馈；无分支 kind 空转，选中框走 renderSelection）
    // 文字/马赛克不画本体光晕（2026-09-03 r11）：选中反馈 = 绿色虚线调整框
    // （renderSelection）——框 + 光晕视觉叠加会杂乱，框本身即调整目标锚点
    const haloKind = el.kind !== "text" && el.kind !== "mosaic";
    // 2.2-d/e：门控开已在函数入口早退——此处恒门控关路径：光晕/本体全由
    // Canvas 画（导出同路径·离屏 canvas 画全）。
    if (el.id === selectedId && haloKind) renderShapeHalo(ctx, el);
    else if (el.id === hoverId && haloKind) renderShapeHalo(ctx, el, 0.3);
    renderAnnoEl(ctx, el, srcImg);
  }
  const sel = selectedId == null ? null : els.find((e) => e.id === selectedId);
  // 门控开时选中虚线框由后端 UI 覆盖 Pass 画（render_ui_overlay·同 dispScale
  // 反补偿·r12 无控制点）——前端停画避免双画（叠加变实/变深）；门控关（含导出）
  // 仍前端画（零回归）。shape 类 renderSelection 本就 no-op·无需分支。
  if (sel) renderSelection(ctx, sel);
  // 2.3 文字输入光标：门控关 Canvas 路径（门控开已在入口早退·后端 UI 覆盖层画·
  // 同 color/alpha 同波形）——颜色跟样式面板文字色·alpha = 平滑闪烁相位。
  if (caret) {
    ctx.save();
    ctx.globalAlpha = Math.min(1, Math.max(0, caret.alpha));
    ctx.fillStyle = brightCss(caret.color, caret.brightness ?? 1);
    ctx.fillRect(caret.x, caret.y, caret.w, caret.h);
    ctx.restore();
  }
}

/** 2.3 文字输入光标矩形（成品图物理像素·w 已反补偿）：后端 CaretRect 镜像。
 * x = 文本右端（measureText 定位）·y = 文本顶·h = 行高——闪烁竖线。
 * color = 样式面板文字色（与标注同语言）；alpha = 闪烁相位（0..1 平滑波形）。 */
export interface CaretRect {
  x: number;
  y: number;
  w: number;
  h: number;
  color: string;
  alpha: number;
  /** 2.4 亮度（与当前文字元素同乘·相对 SDR 白倍数；缺省 1.0） */
  brightness?: number;
}

/** canvas 显示比例（显示尺寸 / 物理尺寸）：result-wrap transform 缩放后 <1。
 * 控制点按显示比例反补偿——wrap 缩小时控制点保持屏幕恒定大小，不再缩成
 * 针尖（用户反馈「圆形/矩形调整 UI 割裂、无法调整大小」的根因）。
 * 2.2(e)：后端 compose UI 覆盖 Pass 的 disp_scale 同源真值（AnnotateCanvas
 * emit 下发）——与 renderSelection 逐像素同口径。 */
export function dispScale(ctx: CanvasRenderingContext2D): number {
  const r = ctx.canvas.getBoundingClientRect();
  const s = r.width / ctx.canvas.width;
  // 量化 3 位小数（2026-10-19 用户反馈虚线框抽搐）：getBoundingClientRect 浮点
  // 尾位微抖 → 后端 disp_scale 反补偿的 dash/线宽每帧微变 → 虚线沿路径相位累积
  // 漂移（起点侧视觉稳定、远侧蠕动）——量化后同帧参数完全一致·相位零漂移。
  return s > 0 ? Math.round(s * 1000) / 1000 : 1;
}

/** 选中形状/笔迹的高亮光晕（2026-09-02 r5c 用户终裁：外接框+控制点属劣质 UI，
 * 改「点击选中 + 高亮显示」反馈——半透明光晕沿图形轮廓外扩一圈，在元素本体
 * 下方垫画（renderAll 先于 renderAnnoEl 调用）。编辑走隐形热区：边缘/端点拖拽 = 
 * hitShapeEdge，整体移动 = hitAnnoEl 命中拖动。
 * 2026-09-02 r6 本色化：光晕颜色跟标记自身颜色（用户抱怨「不要都用绿色
 * 高亮，很诡异」），hexA 半透明化；非法色回退选区绿。
 * 2026-09-03 r8：补 pen 分支（用户反馈笔迹选中无高亮——此前 switch 无分支且
 * renderAll 门控不含 pen，双重遗漏）；2026-09-03 补文字/马赛克/高亮分支
 * （用户反馈「点击标记物本身高亮」——统一全部类型的本体光晕反馈），
 * alpha 参数化供悬停候选低强度复用。文字/马赛克无描边概念（strokeWidth
 * 为 0 或块大小），光晕固定 7px 宽。 */
function renderShapeHalo(ctx: CanvasRenderingContext2D, el: AnnoEl, alpha = 0.45) {
  ctx.save();
  ctx.strokeStyle = hexA(el.color, alpha); // 标记自身颜色半透明光晕
  ctx.fillStyle = hexA(el.color, alpha);
  ctx.lineWidth =
    el.kind === "text" || el.kind === "mosaic" || el.kind === "highlight"
      ? 7
      : el.strokeWidth + 7; // 沿轮廓外扩，任意粗细恒可见
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  switch (el.kind) {
    case "rectangle":
      ctx.strokeRect(el.x, el.y, el.w, el.h);
      break;
    case "ellipse":
      ctx.beginPath();
      ctx.ellipse(
        el.x + el.w / 2,
        el.y + el.h / 2,
        Math.max(0, el.w / 2),
        Math.max(0, el.h / 2),
        0,
        0,
        Math.PI * 2
      );
      ctx.stroke();
      break;
    case "text":
    case "mosaic":
      ctx.strokeRect(el.x, el.y, el.w, el.h);
      break;
    case "highlight":
      if (el.hlShape === "ellipse") {
        ctx.beginPath();
        ctx.ellipse(
          el.x + el.w / 2,
          el.y + el.h / 2,
          Math.max(0, el.w / 2),
          Math.max(0, el.h / 2),
          0,
          0,
          Math.PI * 2
        );
        ctx.stroke();
      } else if (el.hlShape === "free") {
        // 自由高亮闭合填充：光晕 = 闭合轮廓描边（与本体自动闭合填充语义
        // 一致，2026-09-03 用户裁定「未闭合自动闭合并填充封闭区域」）
        const pts = el.pts ?? [];
        if (pts.length < 2) break;
        if (pts.length === 2 && Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) < 1.5) {
          ctx.beginPath();
          ctx.arc(pts[0].x, pts[0].y, (el.strokeWidth * 4 + 7) / 2, 0, Math.PI * 2);
          ctx.fill();
          break;
        }
        ctx.beginPath();
        ctx.moveTo(pts[0].x, pts[0].y);
        for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
        ctx.closePath();
        ctx.stroke();
      } else {
        ctx.strokeRect(el.x, el.y, el.w, el.h);
      }
      break;
    case "line":
    case "arrow": {
      const { sx, sy, ex, ey } = elEndpoints(el);
      ctx.beginPath();
      ctx.moveTo(sx, sy);
      ctx.lineTo(ex, ey);
      ctx.stroke();
      break;
    }
    case "pen": {
      // 沿轨迹描边光晕（与 renderAnnoEl 的 pen 本体绘制同构；笔迹无固定边界，
      // 光晕即选中唯一反馈，renderSelection 跳过 pen）
      const pts = el.pts ?? [];
      if (pts.length < 2) break;
      if (pts.length === 2 && Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y) < 1.5) {
        // 单点降级圆点：光晕同画放大圆（本体为 fill 圆，外扩 3.5px 与描边光晕同宽）
        ctx.beginPath();
        ctx.arc(pts[0].x, pts[0].y, (el.strokeWidth + 7) / 2, 0, Math.PI * 2);
        ctx.fill();
        break;
      }
      ctx.beginPath();
      ctx.moveTo(pts[0].x, pts[0].y);
      for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
      ctx.stroke();
      break;
    }
  }
  ctx.restore();
}

/** 选中框：外接矩形 + 控制点（拖拽二次调整入口）。
 * 仅文字/马赛克绘制（2026-09-03 r11 用户改判「文字和马赛克的绿色虚线
 * 调整框还是需要的」——r9 删除后回归：调整框 = 样式面板调整目标的可视锚点，
 * 「得让用户知道现在在调整啥」；框样式延续区域选区框 .sel-frame 草绿虚线
 * + 8 控制点）。其余一律不画框：形状类/笔迹选中反馈 = 高亮光晕（r5c 用户
 * 终裁「不要劣质选中框，点击选中+高亮即可」）；高亮全形状不画框（r11 用户
 * 裁定「高亮不用框，自由模式可以，矩形圆形同理」——高亮是填充区域，光晕
 * 即反馈，子形状调整走样式面板）。
 * 视觉（2026-09-01 用户反馈「选中框白底垫底很丑、完全没变」）：废除白底
 * 实线垫底，完全对齐区域选区框 .sel-frame 视觉语言——草绿虚线 + 1px 半透明
 * 暗色包边（box-shadow 0 0 0 1px 同款，任意底色可辨且不抢眼）。
 * r12（2026-09-03 用户裁定「调整的节点就不用了，拖动绿色虚线直接调整便好，
 * 就像选择截图区域的那个一样」）：废除 8 控制点圆点——虚线框整条边即调整
 * 热区（hitShapeEdge 边框带，悬停方向光标 + 拖动 resize，选区框同款交互）。
 * 全部尺寸按显示比例反补偿——完成态缩放后屏幕观感恒定。 */
function renderSelection(ctx: CanvasRenderingContext2D, el: AnnoEl) {
  // 文字/马赛克画框（调整框回归）；其余跳过：笔迹/自由高亮无固定边界、
  // 形状类选中反馈 = 高亮光晕、高亮全形状不画框（光晕即反馈）
  if (
    el.kind !== "text" &&
    el.kind !== "mosaic"
  )
    return;
  const { x, y, w, h } = el;
  const s = dispScale(ctx);
  const pad = 2 / s; // 外框外扩（反补偿：缩放后屏幕距离恒定）
  const L = x - pad;
  const T = y - pad;
  const R = x + w + pad;
  const B = y + h + pad;
  ctx.save();
  // 外框：半透明暗色包边（对齐选区框 box-shadow: 0 0 0 1px rgba(0,0,0,0.25)）
  ctx.lineWidth = 3 / s;
  ctx.strokeStyle = "rgba(0, 0, 0, 0.25)";
  ctx.strokeRect(L, T, R - L, B - T);
  // 外框：草绿虚线（与区域选区框同源，全应用一套视觉语言；
  // r8 绿规范：弃高饱和亮绿、改主色草绿）。
  // 2026-10-19 用户反馈「resize 调整时虚线抽搐」：整框 strokeRect 的 dash 沿
  // 周长连续排——resize 时 w/h 每帧变 → 非起点边相位每帧漂移（起点侧稳定、
  // 远侧蠕动）；改 4 边各自独立 stroke，dash 从各边固定角排——拖动中锚点边
  // 相位恒定、仅末端随长度截断，虚线静态跟手。
  ctx.lineWidth = 2 / s;
  ctx.strokeStyle = "#9EC07C";
  // dash [4/s, 3/s]（2026-10-19 密度收口：由 [6,4] 加密——用户反馈「绿色框
  // 再稍微密一些」·与后端 render_selection_frame 同参·两端逐像素一致）
  ctx.setLineDash([4 / s, 3 / s]);
  for (const [x1, y1, x2, y2] of [
    [L, T, R, T], // 上边（起点左上角）
    [L, B, R, B], // 下边（起点左下角）
    [L, T, L, B], // 左边（起点左上角）
    [R, T, R, B], // 右边（起点右上角）
  ]) {
    ctx.beginPath();
    ctx.moveTo(x1, y1);
    ctx.lineTo(x2, y2);
    ctx.stroke();
  }
  ctx.setLineDash([]);
  // r12：无控制点（用户裁定「调整的节点就不用了」）——整条虚线即拖动热区，
  // 方向光标提示由 hitShapeEdge 边框带命中驱动（选区框 .sel-frame 同款）。
  ctx.restore();
}

/** 元素命中判定（自上而下 = 后画的优先）：返回全部命中元素（顶层→底层）。
 * padOverride：命中半径覆盖（橡皮擦按半径命中，调用方传反补偿后的物理半径；
 * 默认 HIT_EPS + 半描边宽）。dispScale = canvas 显示比例——默认容差按显示
 * 比例反补偿（缩放后屏幕命中带恒定，2026-09-03 与绘制反补偿同口径）。
 * hollow：镂空命中（批3，2026-10-06）——空心描边图形内部穿透到下层
 * （点击选择/悬停候选场景）；选中元素移动/悬停判定传 false 维持实心。
 * 重叠循环选择（2026-09-03）与橡皮擦共用；单选中取 [0]。 */
export function hitAnnoEls(
  els: AnnoEl[],
  px: number,
  py: number,
  padOverride?: number,
  dispScale = 1,
  hollow = true
): AnnoEl[] {
  const out: AnnoEl[] = [];
  for (let i = els.length - 1; i >= 0; i--) {
    const el = els[i];
    if (pointInEl(el, px, py, padOverride, dispScale, hollow)) out.push(el);
  }
  return out;
}

/** 元素命中判定（自上而下 = 后画的优先）：命中返回元素，否则 null */
export function hitAnnoEl(
  els: AnnoEl[],
  px: number,
  py: number,
  padOverride?: number,
  dispScale = 1,
  hollow = true
): AnnoEl | null {
  return hitAnnoEls(els, px, py, padOverride, dispScale, hollow)[0] ?? null;
}

/** 点在元素内（pen/自由高亮用外接矩形近似 + 轨迹最近距离；其余按 kind 分派）。
 * 镂空命中（批3，2026-10-06）：空心描边图形（矩形/椭圆/线/箭头）内部穿透到
 * 下层——矩形=边框带、椭圆=环带、线/箭头=点到线段距离；实心对象
 * （text/mosaic/高亮块）维持外接矩形/椭圆内实心。
 * padOverride 覆盖默认容差（橡皮擦半径命中，恒实心——白圈内即擦除）；
 * dispScale = canvas 显示比例——默认容差反补偿（缩放后屏幕命中带恒定），
 * padOverride 存在时直接使用不反补偿；hollow=false = 实心语义（选中元素
 * 移动/悬停判定——点元素内部即拖动，与拖动交互一致）。 */
export function pointInEl(
  el: AnnoEl,
  px: number,
  py: number,
  padOverride?: number,
  dispScale = 1,
  hollow = true
): boolean {
  const pad = padOverride ?? (HIT_EPS + el.strokeWidth / 2) / Math.max(0.05, dispScale);
  const free = el.kind === "pen" || (el.kind === "highlight" && el.hlShape === "free");
  if (free && el.pts && el.pts.length > 1) {
    // 自由高亮 = 闭合填充区域：点在封闭区域内直接命中（与自动闭合填充
    // 视觉一致，2026-09-03）；否则轨迹最近距离 ≤ 容差（细长轨迹/未闭合
    // 边缘的命中带）
    if (el.kind === "highlight" && el.pts.length >= 3 && pointInPoly(px, py, el.pts)) {
      return true;
    }
    for (let i = 1; i < el.pts.length; i++) {
      const a = el.pts[i - 1];
      const b = el.pts[i];
      if (distToSeg(px, py, a.x, a.y, b.x, b.y) <= pad) return true;
    }
    return false;
  }
  // 高亮块为实心填充：ellipse 子形状按椭圆内命中（外扩 pad，消除外接矩形
  // 角部误命中），rect 子形状维持外接矩形实心（渲染 fillRect 同口径）——
  // 镂空不适用于实心对象。
  if (el.kind === "highlight") {
    return el.hlShape === "ellipse"
      ? ellipseSolid(el, px, py, pad)
      : rectSolid(el, px, py, pad);
  }
  // 镂空命中（仅点击选择/悬停候选场景；橡皮擦 padOverride 与移动/悬停判定
  // hollow=false 均走实心）：命中带贴合渲染视觉。
  if (hollow && padOverride === undefined) {
    switch (el.kind) {
      case "line":
      case "arrow": {
        // 斜线外接矩形命中面积虚大（角部误命中）→ 点到线段距离
        const { sx, sy, ex, ey } = elEndpoints(el);
        return distToSeg(px, py, sx, sy, ex, ey) <= pad;
      }
      case "rectangle":
        // 粗细极限（strokeWidth ≥ 短边）渲染为纯填充 → 实心（同渲染口径）
        if (el.strokeWidth < Math.min(el.w, el.h)) return rectBand(el, px, py, pad);
        break;
      case "ellipse":
        if (el.strokeWidth < Math.min(el.w, el.h)) return ellipseRing(el, px, py, pad);
        break;
      default:
        break;
    }
  }
  return rectSolid(el, px, py, pad);
}

/** 外接矩形实心命中（扩展容差；text/mosaic/高亮 rect/移动拖动语义共用） */
function rectSolid(el: AnnoEl, px: number, py: number, pad: number): boolean {
  return (
    px >= el.x - pad &&
    px <= el.x + el.w + pad &&
    py >= el.y - pad &&
    py <= el.y + el.h + pad
  );
}

/** 外接矩形边框带命中（内部空心穿透；与 hitShapeEdge 边框带同口径） */
function rectBand(el: AnnoEl, px: number, py: number, pad: number): boolean {
  const { x, y, w, h } = el;
  const onV =
    (Math.abs(px - x) <= pad || Math.abs(px - (x + w)) <= pad) &&
    py >= y - pad &&
    py <= y + h + pad;
  const onH =
    (Math.abs(py - y) <= pad || Math.abs(py - (y + h)) <= pad) &&
    px >= x - pad &&
    px <= x + w + pad;
  return onV || onH;
}

/** 椭圆实心命中（外扩 pad 归一化距离 ≤1；高亮 ellipse 同口径） */
function ellipseSolid(el: AnnoEl, px: number, py: number, pad: number): boolean {
  const a = Math.max(0, el.w / 2) + pad;
  const b = Math.max(0, el.h / 2) + pad;
  const dx = px - (el.x + el.w / 2);
  const dy = py - (el.y + el.h / 2);
  return (dx * dx) / (a * a) + (dy * dy) / (b * b) <= 1;
}

/** 椭圆环带命中（内部空心穿透）：外扩/内缩椭圆夹层近似（pad 远小于半径时
 * 环带厚度≈pad；极小椭圆内缩半径钳到 1e-6 → 退化为全实心，整个都是「边框」） */
function ellipseRing(el: AnnoEl, px: number, py: number, pad: number): boolean {
  const a = Math.max(0, el.w / 2);
  const b = Math.max(0, el.h / 2);
  const dx = px - (el.x + el.w / 2);
  const dy = py - (el.y + el.h / 2);
  const aOut = a + pad;
  const bOut = b + pad;
  if ((dx * dx) / (aOut * aOut) + (dy * dy) / (bOut * bOut) > 1) return false;
  const aIn = Math.max(1e-6, a - pad);
  const bIn = Math.max(1e-6, b - pad);
  return (dx * dx) / (aIn * aIn) + (dy * dy) / (bIn * bIn) >= 1;
}

/** 点在多边形内判定（射线法；pts 为物理坐标点序列）。自由高亮自动闭合
 * 填充后，封闭区域内部即命中（与渲染视觉一致——2026-09-03 用户裁定
 * 「自由图形未闭合应自动闭合并填充封闭区域」的命中配套）。 */
function pointInPoly(px: number, py: number, pts: { x: number; y: number }[]): boolean {
  let inside = false;
  for (let i = 0, j = pts.length - 1; i < pts.length; j = i++) {
    const xi = pts[i].x;
    const yi = pts[i].y;
    const xj = pts[j].x;
    const yj = pts[j].y;
    if (yi > py !== yj > py && px < ((xj - xi) * (py - yi)) / (yj - yi) + xi) {
      inside = !inside;
    }
  }
  return inside;
}

function distToSeg(px: number, py: number, ax: number, ay: number, bx: number, by: number) {
  const dx = bx - ax;
  const dy = by - ay;
  const len2 = dx * dx + dy * dy;
  if (len2 <= 0) return Math.hypot(px - ax, py - ay);
  let t = ((px - ax) * dx + (py - ay) * dy) / len2;
  t = Math.max(0, Math.min(1, t));
  return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
}

/** 控制点命中：返回控制点索引 0/1（仅直线/箭头两端点）；未命中返回 -1。
 * 文字/马赛克恒返 -1——r12 用户裁定「调整的节点就不用了，拖动绿色虚线直接
 * 调整」（控制点已从 renderSelection 废除，边框带拖动走 hitShapeEdge，
 * 选区框同款交互）；画笔（自由轨迹）、自由高亮、形状类恒返 -1（形状类无可见
 * 控制点，r5c 用户终裁）。控制点只对选中元素生效。
 * dispScale = canvas 显示比例（缩放后命中半径反补偿，与绘制半径同口径——
 * 屏幕命中面积恒定）。 */
export function hitHandle(el: AnnoEl, px: number, py: number, dispScale = 1): number {
  if (el.kind !== "line" && el.kind !== "arrow") return -1;
  const hs = (HANDLE_R + 4) / Math.max(0.05, dispScale);
  const { sx, sy, ex, ey } = elEndpoints(el);
  const spots = [
    [sx, sy],
    [ex, ey],
  ];
  for (let i = 0; i < spots.length; i++) {
    if (Math.hypot(px - spots[i][0], py - spots[i][1]) <= hs) return i;
  }
  return -1;
}

/** 边框带命中（resize 拖动热区，选区框同款交互）：
 * - 矩形/圆形/文字/马赛克：外接矩形边框 8px 带（物理像素，显示比例反补偿），
 *   返回最近控制点索引（角/边方向）作 resize 锚方向——r12 文字/马赛克调整
 *   框废除控制点后，虚线边框带即唯一调整入口（用户裁定「拖动绿色虚线直接
 *   调整便好，就像选择截图区域的那个一样」）；
 * - 直线/箭头：两端点热区（同原端点手柄命中半径），返回端点 0/1；
 * - 其余元素：-1（走 hitHandle）。
 * 命中带不绘制——形状本身即视觉参考，拖动边缘即缩放（Snipaste 语义）。 */
export function hitShapeEdge(el: AnnoEl, px: number, py: number, dispScale = 1): number {
  if (
    !SHAPE_KINDS.includes(el.kind) &&
    el.kind !== "text" &&
    el.kind !== "mosaic"
  )
    return -1;
  const eps = (HANDLE_R + 4) / Math.max(0.05, dispScale);
  if (el.kind === "line" || el.kind === "arrow") {
    // 斜线外接矩形边缘带不适用：两端点热区（拖端点 = 改长度/角度）
    const { sx, sy, ex, ey } = elEndpoints(el);
    if (Math.hypot(px - sx, py - sy) <= eps) return 0;
    if (Math.hypot(px - ex, py - ey) <= eps) return 1;
    return -1;
  }
  const { x, y, w, h } = el;
  const onV =
    (Math.abs(px - x) <= eps || Math.abs(px - (x + w)) <= eps) &&
    py >= y - eps &&
    py <= y + h + eps;
  const onH =
    (Math.abs(py - y) <= eps || Math.abs(py - (y + h)) <= eps) &&
    px >= x - eps &&
    px <= x + w + eps;
  if (!onV && !onH) return -1;
  // 最近控制点（8 点：角/边中点）作为 resize 锚方向
  const spots = [
    [x, y],
    [x + w / 2, y],
    [x + w, y],
    [x, y + h / 2],
    [x + w, y + h / 2],
    [x, y + h],
    [x + w / 2, y + h],
    [x + w, y + h],
  ];
  let best = 0;
  let bd = Infinity;
  for (let i = 0; i < spots.length; i++) {
    const d = Math.hypot(px - spots[i][0], py - spots[i][1]);
    if (d < bd) {
      bd = d;
      best = i;
    }
  }
  return best;
}
