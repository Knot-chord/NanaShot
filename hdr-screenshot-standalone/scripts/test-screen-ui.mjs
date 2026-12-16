// screenUi 纯函数单测（D39/D40 逐屏 UI 管理）—— node --test scripts/test-screen-ui.mjs
// 双屏 fixture 按现场：主屏 2880×1800@2.0，副屏 TCL 1920×1080@1.0（于 (487,-1080)），
// overlay 窗口物理并集 2880×2880 @ (0,-1080)、windowScale=2（单 WebView DPR=2）。
import test from "node:test";
import assert from "node:assert/strict";
import { makeScreenUi } from "../src/windows/env/screenUi.ts";
import {
  clampEraserSize,
  ERASER_WHEEL_STEP_UNITS,
  eraserWheelSteps,
} from "../src/windows/annotate/eraserWheel.ts";
import {
  isTouchpadPinchDelta,
  normalizeWheelPixels,
  zoomEffectiveDelta,
} from "../src/windows/session/zoomWheel.ts";
import {
  clampPanAt,
  panByDelta,
  zoomViewAt,
} from "../src/windows/session/resultViewMath.ts";

const near = (a, b, eps = 1e-6) => assert.ok(Math.abs(a - b) < eps, `${a} != ${b}`);

const win = {
  windowOrigin: { x: 0, y: -1080 },
  windowScale: { x: 2, y: 2 },
};
const main = makeScreenUi({
  screen: { x: 0, y: 0, w: 2880, h: 1800 },
  work: { x: 0, y: 0, w: 2880, h: 1704 },
  scale: 2,
  ...win,
});
const tv = makeScreenUi({
  screen: { x: 487, y: -1080, w: 1920, h: 1080 },
  work: { x: 487, y: -1080, w: 1920, h: 1080 },
  scale: 1,
  ...win,
});

test("双屏 fixture：各屏逻辑工作区由自己的 rect/scale 决定", () => {
  assert.deepEqual(main.logicalWork, { x: 0, y: 0, w: 1440, h: 852 });
  assert.deepEqual(tv.logicalWork, { x: 0, y: 0, w: 1920, h: 1080 });
  // cssScale 是帧输出：主屏 2/2=1，TV 1/2=0.5（不是输入基准）
  near(main.cssScale.x, 1);
  near(tv.cssScale.x, 0.5);
  assert.deepEqual(main.cssWork, { x: 0, y: 540, w: 1440, h: 852 });
  assert.deepEqual(tv.cssWork, { x: 243.5, y: 0, w: 960, h: 540 });
});

test("place 物理不变量：同一逻辑框两屏物理=逻辑×各自 scale，逻辑尺寸相等", () => {
  const box = { x: 100, y: 50, w: 200, h: 48 };
  const m = main.place(box);
  const t = tv.place(box);
  // CSS 框：主屏 = 逻辑（scale/winScale=1），TV = 逻辑/2
  near(m.x, 100);
  near(m.y, (0 + 50 * 2 - -1080) / 2); // 590
  near(m.w, 200);
  near(m.h, 48);
  near(t.x, (487 + 100 - 0) / 2); // 293.5
  near(t.y, (-1080 + 50 - -1080) / 2); // 25
  near(t.w, (200 * 1) / 2); // 100
  near(t.h, (48 * 1) / 2); // 24
  // 还原到物理（css*windowScale+windowOrigin）：两屏都 = 屏 origin + 逻辑*屏 scale
  const phys = (ui, css) => ({
    x: css.x * 2 + 0,
    y: css.y * 2 + -1080,
    w: css.w * 2,
    h: css.h * 2,
  });
  assert.deepEqual(phys(main, m), { x: 200, y: 100, w: 400, h: 96 });
  assert.deepEqual(phys(tv, t), { x: 587, y: -1030, w: 200, h: 48 });
  // 逻辑尺寸：物理/屏 scale 相等（200×48）
  near(phys(main, m).w / main.scale, phys(tv, t).w / tv.scale);
  near(phys(main, m).h / main.scale, phys(tv, t).h / tv.scale);
});

test("size 逻辑长度→CSS：同逻辑长度在不同屏物理不同、逻辑相同", () => {
  near(main.size(48).h, 48);
  near(tv.size(48).h, 24);
  near(tv.size(8).w, 4);
  // 物理高 = CSS*windowScale：主屏 96（逻辑 48@2）、TV 48（逻辑 48@1）
  near(main.size(48).h * 2 / main.scale, 48);
  near(tv.size(48).h * 2 / tv.scale, 48);
});

test("toLogical 是 place 的逆", () => {
  const box = { x: 12, y: 34, w: 56, h: 78 };
  for (const ui of [main, tv]) {
    const round = ui.toLogical(ui.place(box));
    near(round.x, box.x);
    near(round.y, box.y);
    near(round.w, box.w);
    near(round.h, box.h);
  }
});

test("负坐标屏（主屏左侧/上方）坐标与钳制正确", () => {
  const left = makeScreenUi({
    screen: { x: -1920, y: -200, w: 1920, h: 1080 },
    work: { x: -1920, y: -200, w: 1920, h: 1040 },
    scale: 1.25,
    windowOrigin: { x: -1920, y: -200 },
    windowScale: { x: 1.5, y: 1.5 },
  });
  near(left.logicalWork.w, 1920 / 1.25); // 1536
  near(left.logicalWork.h, 1040 / 1.25); // 832
  const p = left.place({ x: 0, y: 0, w: 100, h: 40 });
  near(p.x, 0);
  near(p.y, 0);
  near(p.w, (100 * 1.25) / 1.5);
  near(p.h, (40 * 1.25) / 1.5);
  near(left.cssScale.x, 1.25 / 1.5);
});

test("windowScale 变化（窗口 DPR 变化）：帧重算，物理不变量保持", () => {
  const tv15 = makeScreenUi({
    screen: { x: 487, y: -1080, w: 1920, h: 1080 },
    scale: 1,
    windowOrigin: { x: 0, y: -1080 },
    windowScale: { x: 1.5, y: 1.5 },
  });
  near(tv15.cssScale.x, 1 / 1.5);
  const p = tv15.place({ x: 100, y: 50, w: 200, h: 48 });
  // 物理（css*1.5+origin）= 屏 origin + 逻辑*1
  near(p.x * 1.5 + 0, 487 + 100);
  near(p.y * 1.5 + -1080, -1080 + 50);
  near(p.w * 1.5, 200);
  near(p.h * 1.5, 48);
  // 逻辑尺寸仍=输入（与 windowScale 无关）
  near(p.w * 1.5 / tv15.scale, 200);
  near(p.h * 1.5 / tv15.scale, 48);
});

test("clampToWork：框钳制在逻辑工作区内，超尺寸压到工作区", () => {
  const small = makeScreenUi({
    screen: { x: 0, y: 0, w: 800, h: 600 },
    work: { x: 0, y: 0, w: 800, h: 560 },
    scale: 1,
    windowOrigin: { x: 0, y: 0 },
    windowScale: { x: 1, y: 1 },
  });
  assert.deepEqual(small.clampToWork({ x: -50, y: -20, w: 100, h: 50 }), {
    x: 0,
    y: 0,
    w: 100,
    h: 50,
  });
  assert.deepEqual(small.clampToWork({ x: 750, y: 540, w: 100, h: 50 }), {
    x: 700,
    y: 510,
    w: 100,
    h: 50,
  });
  assert.deepEqual(small.clampToWork({ x: 10, y: 10, w: 2000, h: 2000 }), {
    x: 0,
    y: 0,
    w: 800,
    h: 560,
  });
});

test("非法 scale/windowScale 防御：输出有限（clamp 到正数，不产生 NaN）", () => {
  const bad = makeScreenUi({
    screen: { x: 0, y: 0, w: 100, h: 100 },
    scale: 0,
    windowOrigin: { x: 0, y: 0 },
    windowScale: { x: -1, y: Number.NaN },
  });
  near(bad.scale, 1);
  near(bad.cssScale.x, 1);
  const p = bad.place({ x: 1, y: 2, w: 3, h: 4 });
  for (const v of Object.values(p)) assert.ok(Number.isFinite(v));
  near(p.x, 1);
  near(p.w, 3);
});

// ---------- D55：橡皮擦滚轮调大小（纯函数归一） ----------
test("D55 滚轮归一：鼠标刻度一步、触控板小增量累计到阈值才步进", () => {
  const st = { acc: 0 };
  // 鼠标滚轮（像素模式 100/刻度）：上滚一步=+4 方向、下滚=-4 方向
  assert.equal(eraserWheelSteps({ deltaY: -100, deltaMode: 0 }, st), 1);
  assert.equal(eraserWheelSteps({ deltaY: 100, deltaMode: 0 }, st), -1);
  assert.equal(st.acc, 0);
  // 触控板小增量：累计不足 100 不步进，跨越后恰好一步（不连续乱跳）
  assert.equal(eraserWheelSteps({ deltaY: -10, deltaMode: 0 }, st), 0);
  assert.equal(eraserWheelSteps({ deltaY: -10, deltaMode: 0 }, st), 0);
  assert.equal(eraserWheelSteps({ deltaY: -80, deltaMode: 0 }, st), 1);
  assert.equal(st.acc, 0);
  // 一次大增量跨多刻度 → 多步（线/页模式一次事件=一步）
  assert.equal(eraserWheelSteps({ deltaY: 250, deltaMode: 0 }, st), -2);
  assert.equal(eraserWheelSteps({ deltaY: 3, deltaMode: 1 }, st), -1);
  assert.equal(eraserWheelSteps({ deltaY: -1, deltaMode: 2 }, st), 1);
  // 反向累计清零：小增量反向抵消
  assert.equal(eraserWheelSteps({ deltaY: 60, deltaMode: 0 }, st), 0);
  assert.equal(eraserWheelSteps({ deltaY: -70, deltaMode: 0 }, st), 0);
  assert.equal(st.acc, -10);
  // 步进单位/范围沿用既有规则
  assert.equal(ERASER_WHEEL_STEP_UNITS, 4);
  assert.equal(clampEraserSize(4), 8);
  assert.equal(clampEraserSize(120), 96);
  assert.equal(clampEraserSize(24), 24);
});

// ---------- D56②：触控板捏合缩放深度归一 ----------
test("D56 缩放增量：鼠标滚轮不变、触控板小增量放大、行/页模式按像素换算", () => {
  // 鼠标滚轮刻度 100/120：不放大（保持旧手感）
  assert.equal(isTouchpadPinchDelta(100, 0), false);
  assert.equal(zoomEffectiveDelta(-100, 0), -100);
  assert.equal(zoomEffectiveDelta(120, 0), 120);
  // 触控板捏合小增量（像素模式）：放大 TP_ZOOM_GAIN
  assert.equal(isTouchpadPinchDelta(-4, 0), true);
  assert.equal(zoomEffectiveDelta(-4, 0), -20);
  assert.equal(zoomEffectiveDelta(10, 0), 50);
  // 行/页模式：当作鼠标处理（按像素换算、不放大）
  assert.equal(isTouchpadPinchDelta(3, 1), false);
  assert.equal(normalizeWheelPixels(3, 1), 48);
  assert.equal(zoomEffectiveDelta(-3, 1), -48);
  assert.equal(zoomEffectiveDelta(1, 2), 400);
});

// ---------- D57：完成态平移/缩放同源几何（中键拖拽无死区跳位、缩放钳制用新 zoom） ----------
// 与现场一致的 1000×600 成品图目标位（主屏 cssWork {0,540,1440,852}、k=1、
// 顶栏让位 44+24 / 工具栏让位 48+16+24）：t=(220,656,1000,600)，
// 边界 nearX=0 farX=1440 nearY=608 farY=1304。
const d57Target = { x: 220, y: 656, w: 1000, h: 600 };
const d57Bounds = { nearX: 0, farX: 1440, nearY: 608, farY: 1304 };

test("D57 clampPanAt：1:1 时 x∈[-220,220]、y∈[-48,48]（与现场观测一致）", () => {
  assert.deepEqual(clampPanAt({ x: 999, y: 999 }, d57Target, 1, d57Bounds), {
    x: 220,
    y: 48,
  });
  assert.deepEqual(clampPanAt({ x: -999, y: -999 }, d57Target, 1, d57Bounds), {
    x: -220,
    y: -48,
  });
  // 缩放 1.9485：x 上界钳到 0、下界 -728.5（越界值立即被钳，不保留到下一步）
  near(clampPanAt({ x: 500, y: 0 }, d57Target, 1.9485, d57Bounds).x, 0);
  near(clampPanAt({ x: -9999, y: 0 }, d57Target, 1.9485, d57Bounds).x, -728.5);
});

test("D57 panByDelta：越界后立即回拖跟手（无“起点+总位移”死区跳回）", () => {
  // 下拖 300px → 钳在 +48；再上移 60px 应立刻到 -12（旧口径总位移 240 仍钳在 48）
  const atBound = panByDelta({ x: 0, y: 0 }, 0, 300, d57Target, 1, d57Bounds);
  assert.equal(atBound.y, 48);
  const back = panByDelta(atBound, 0, -60, d57Target, 1, d57Bounds);
  assert.equal(back.y, -12);
});

test("D57 panByDelta：拖拽中并发滚轮/缩放的 pan 不被旧起点覆盖", () => {
  // 起点 0 → 拖 (+50,+20) → 滚轮下移 +100（钳 +48）→ 再拖 (+50,+20)
  // 增量口径：y 保留滚轮结果后叠加 → 48；旧“起点+总位移”口径会算出 40（回跳 8）
  const a = panByDelta({ x: 0, y: 0 }, 50, 20, d57Target, 1, d57Bounds);
  const b = panByDelta(a, 0, 100, d57Target, 1, d57Bounds);
  const c = panByDelta(b, 50, 20, d57Target, 1, d57Bounds);
  assert.deepEqual(a, { x: 50, y: 20 });
  assert.deepEqual(b, { x: 50, y: 48 });
  assert.deepEqual(c, { x: 100, y: 48 });
});

test("D57 zoomViewAt：锚定缩放后的 pan 用新 zoom 钳制（旧实现遗留越界 pan → 下次平移跳 130px）", () => {
  // 现场复现：z0=1.9485 pan.x=-728.5，在 x=10 处缩小到 z1=1.7715
  // 锚定公式得 -681.5，但 z1 下界为 -551.5 → 必须当场钳到 -551.5
  const r = zoomViewAt(
    { x: -728.5, y: -226.5 },
    1.9485,
    1.7715,
    10,
    900,
    d57Target,
    d57Bounds
  );
  near(r.zoom, 1.7715);
  near(r.pan.x, -551.5);
  assert.ok(r.pan.x !== -681.5, "不得保留旧 zoom 钳制下的越界 pan");
  // 钳制结果必在当次 zoom 的合法区间内（下一步平移不再跳）
  assert.deepEqual(clampPanAt(r.pan, d57Target, r.zoom, d57Bounds), r.pan);
});

test("D57 zoomViewAt：合法范围内缩放锚定内容点不动；同 zoom 不变量", () => {
  const t = d57Target;
  const b = d57Bounds;
  const r = zoomViewAt({ x: 0, y: 0 }, 1, 2, 700, 900, t, b);
  assert.deepEqual(r.pan, { x: -480, y: -244 });
  // 光标下内容点缩放前后不动：(cursor - t - pan) / zoom 相等
  near((700 - t.x - r.pan.x) / r.zoom, (700 - t.x - 0) / 1);
  near((900 - t.y - r.pan.y) / r.zoom, (900 - t.y - 0) / 1);
  const same = zoomViewAt({ x: 12, y: -34 }, 2, 2, 700, 900, t, b);
  assert.deepEqual(same, { pan: { x: 12, y: -34 }, zoom: 2 });
});
