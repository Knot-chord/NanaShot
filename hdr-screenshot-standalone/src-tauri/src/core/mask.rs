//! 选区形状遮罩（S2 **一次性光栅化遮罩**）——选区形状的**唯一几何真源**。
//!
//! 矩形（0）/椭圆（1）/自由多边形（2）→ 到同一张「覆盖率 masks」：
//! - 显示层（hdr_layer）：`MaskSpec::rasterize` 产出 R16_FLOAT 覆盖纹理（1px AA），
//!   一次生成、按 `MaskKey` 缓存；压暗与亮区（hole）都只读这一张纹理
//!   （CSDim：`f = lerp(DIM_FACTOR, 1.0, coverage)`），不再各自写形状分支；
//! - 保存裁剪（core::snapshot::crop_region_raw）：同一 `MaskSpec` 的
//!   `apply_binary_alpha_f16`（像素中心判定，保持保存语义的「不透明/透明」二值）。
//!
//! 另提供同一几何的**有符号距离场**（S1 装饰框/边框的唯一几何输入）：显示层
//! 把 `MaskSpec` 光栅化成 R16_FLOAT 距离纹理（边界带精确、带外钳到 ±2），
//! 边框 shader 只按距离画环，形状不再决定边框可见性/呈现路径。
//!
//! 坐标系：调用方给定（显示层 = 并集局部物理像素；保存 = 裁剪局部物理像素），
//! 单位 = 物理像素、1:1 无缩放。像素 (x,y) 的中心为 (x+0.5, y+0.5)。
//!
//! 失效条件：`MaskKey` 只由**形状 + 选区几何**构成（`mask_key_of`）；桌面内容
//! 变化、抓帧、阶段切换都不进 key → `mask_needs_rebuild` 恒为 false，遮罩不重建。

use crate::core::types::Rect;

/// 形状编码（与前端/命令契约一致：0=rect / 1=ellipse / 2=free）。
pub const SHAPE_RECT: u8 = 0;
pub const SHAPE_ELLIPSE: u8 = 1;
pub const SHAPE_FREE: u8 = 2;
/// D41：窗口模式 hover 可见区域（多矩形并集；仅后端 hover 路径产生，不画选区
/// 边框、不参与命中/SD/弧长，二值覆盖）。`rects` 为并集局部物理像素矩形。
pub const SHAPE_REGION: u8 = 3;
/// D26：边框虚线弧长坐标的精确带（px）——覆盖基础 3px/悬停 4px 的环外沿
/// (`hw + 0.5 = 4.5`) 并留 0.5px 余量；仅在带内填充弧长纹理。
const ARC_BAND_MAX: f64 = 5.0;
/// D26：椭圆弧长表分段数（每次遮罩重建一张；0.35° 步长，线性插值误差 <0.01px）。
const ELLIPSE_ARC_STEPS: usize = 1024;

/// D26：椭圆轮廓弧长表。`t` 从 0（右侧）随 y 向下递增（屏幕顺时针），
/// `s(t)` 为从 t=0 起的真实弧长（非角度×周长近似——旧实现的斜边拉伸根源）。
struct EllipseArc {
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    table: Vec<f64>,
}

impl EllipseArc {
    fn new(bbox: (f64, f64, f64, f64)) -> Self {
        let (x0, y0, x1, y1) = bbox;
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let rx = ((x1 - x0) * 0.5).max(0.5);
        let ry = ((y1 - y0) * 0.5).max(0.5);
        let dt = std::f64::consts::TAU / ELLIPSE_ARC_STEPS as f64;
        let speed = |t: f64| ((rx * t.sin()).powi(2) + (ry * t.cos()).powi(2)).sqrt();
        let mut table = Vec::with_capacity(ELLIPSE_ARC_STEPS + 1);
        table.push(0.0);
        for i in 0..ELLIPSE_ARC_STEPS {
            let t0 = i as f64 * dt;
            let t1 = t0 + dt;
            let s = table[i] + 0.5 * (speed(t0) + speed(t1)) * dt;
            table.push(s);
        }
        Self { cx, cy, rx, ry, table }
    }

    /// 像素点 → 轮廓弧长（像素）。参数 t 取该点相对 bbox 中心的归一化极角：
    /// 轮廓上的点 t 即椭圆参数角，因此**沿轮廓**的坐标严格是真实弧长；带内
    /// 像素只在小带宽上做径向投影（3px 带宽内视觉无可辨偏差）。
    fn arc_at(&self, px: f64, py: f64) -> f64 {
        let mut t = ((py - self.cy) / self.ry).atan2((px - self.cx) / self.rx);
        if !t.is_finite() {
            t = 0.0;
        }
        if t < 0.0 {
            t += std::f64::consts::TAU;
        }
        let f = t / std::f64::consts::TAU * ELLIPSE_ARC_STEPS as f64;
        let i = f.floor() as usize;
        let frac = f - i as f64;
        let i0 = i.min(ELLIPSE_ARC_STEPS);
        let i1 = (i + 1).min(ELLIPSE_ARC_STEPS);
        self.table[i0] + (self.table[i1] - self.table[i0]) * frac
    }
}

/// D26：把轮廓弧长坐标线性缩放到「整圈恰好整数个虚线周期」，使闭环接缝处相位
/// 连续（否则周长不是周期整数倍时，接缝会出现一段被切短/加长的 dash）。
/// `period<=0`（不需要虚线相位）时返回 1（保留原始弧长）。
fn contour_arc_fit_scale(perimeter: f64, period: f64) -> f64 {
    if period <= 0.0 || perimeter <= 0.0 || !period.is_finite() || !perimeter.is_finite() {
        return 1.0;
    }
    let n = (perimeter / period).round().max(1.0);
    n * period / perimeter
}

/// 遮罩几何。`bbox` 为形状外接框（同坐标系），`pts` 仅 free 使用（同坐标系）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundFrame {
    /// 目标完整窗口矩形（region 坐标系，同 `rects`）。
    pub rect: Rect,
    /// 物理像素圆角半径（≤0 = 直角）。
    pub radius: i32,
}

#[derive(Clone, Debug)]
pub struct MaskSpec {
    pub shape: u8,
    pub bbox: Rect,
    pub pts: Vec<[f32; 2]>,
    /// SHAPE_REGION：可见区域矩形并集（互不重叠；其余形状为空）。
    pub rects: Vec<Rect>,
    /// D43：SHAPE_REGION 的目标完整窗口圆角（圆角外角不覆盖；None/radius≤0 = 直角）。
    pub round: Option<RoundFrame>,
}

impl MaskSpec {
    pub fn new(shape: u8, bbox: Rect, pts: Vec<[f32; 2]>) -> Self {
        Self { shape, bbox, pts, rects: Vec::new(), round: None }
    }
    pub fn rect(bbox: Rect) -> Self {
        Self::new(SHAPE_RECT, bbox, Vec::new())
    }
    pub fn ellipse(bbox: Rect) -> Self {
        Self::new(SHAPE_ELLIPSE, bbox, Vec::new())
    }
    pub fn free(bbox: Rect, pts: Vec<[f32; 2]>) -> Self {
        Self::new(SHAPE_FREE, bbox, pts)
    }
    pub fn region(bbox: Rect, rects: Vec<Rect>) -> Self {
        Self { shape: SHAPE_REGION, bbox, pts: Vec::new(), rects, round: None }
    }
    /// D43：带目标完整窗口圆角的 region（可见块区域 = 圆角矩形区域 ∩ 遮挡/屏幕裁剪）。
    pub fn region_with_round(bbox: Rect, rects: Vec<Rect>, round: Option<RoundFrame>) -> Self {
        Self { shape: SHAPE_REGION, bbox, pts: Vec::new(), rects, round }
    }

    fn region_contains(&self, px: f64, py: f64) -> bool {
        self.rects.iter().any(|r| {
            px >= r.x as f64
                && px < (r.x + r.width) as f64
                && py >= r.y as f64
                && py < (r.y + r.height) as f64
        })
    }

    /// D43：region 像素中心是否在「矩形并集 ∩ 圆角矩形」内（圆角外角不覆盖）。
    fn region_round_contains(&self, px: f64, py: f64) -> bool {
        match self.round {
            Some(rf) => crate::core::sys::occlusion::rounded_contains(rf.rect, rf.radius, px, py),
            None => true,
        }
    }

    fn bbox_f64(&self) -> (f64, f64, f64, f64) {
        let x0 = self.bbox.x as f64;
        let y0 = self.bbox.y as f64;
        (
            x0,
            y0,
            x0 + self.bbox.width.max(0) as f64,
            y0 + self.bbox.height.max(0) as f64,
        )
    }

    /// 覆盖率（像素中心坐标 px,py；∈[0,1]，边界 1px 平滑：saturate(0.5 - 有符号距离)）。
    /// 几何与旧 `CSDim.HoleCoverage` 逐式一致（rect=四边最小距离；ellipse=隐式距离/
    /// 梯度模；free=even-odd + 最近边距离），只是把「每帧每像素重算」改为「一次生成」。
    pub fn coverage(&self, px: f32, py: f32) -> f32 {
        self.coverage_f64(px as f64, py as f64) as f32
    }

    /// 有符号距离（像素单位；形状内为负、外为正）。与 `coverage` 同一几何：
    /// 覆盖率恒等于 `saturate(0.5 - signed_distance)`。
    pub fn signed_distance(&self, px: f32, py: f32) -> f32 {
        self.signed_distance_f64(px as f64, py as f64) as f32
    }

    pub(crate) fn coverage_f64(&self, px: f64, py: f64) -> f64 {
        if self.shape == SHAPE_REGION {
            // 整数对齐可见矩形的并集：像素中心二值覆盖（精确 0/1，无 AA）
            // D43：再过目标窗口圆角（圆角外角不覆盖）。
            return if self.region_contains(px, py) && self.region_round_contains(px, py) {
                1.0
            } else {
                0.0
            };
        }
        (0.5 - self.signed_distance_f64(px, py)).clamp(0.0, 1.0)
    }

    pub(crate) fn signed_distance_f64(&self, px: f64, py: f64) -> f64 {
        let (x0, y0, x1, y1) = self.bbox_f64();
        match self.shape {
            SHAPE_RECT => {
                let d = (px - x0).min(x1 - px).min(py - y0).min(y1 - py);
                -d
            }
            SHAPE_ELLIPSE => {
                let cx = (x0 + x1) * 0.5;
                let cy = (y0 + y1) * 0.5;
                let rx = ((x1 - x0) * 0.5).max(0.5);
                let ry = ((y1 - y0) * 0.5).max(0.5);
                let dx = (px - cx) / rx;
                let dy = (py - cy) / ry;
                let l = (dx * dx + dy * dy).sqrt();
                let gx = (px - cx) / (rx * rx);
                let gy = (py - cy) / (ry * ry);
                let gm = (gx * gx + gy * gy).sqrt().max(1e-4);
                (l - 1.0) / gm
            }
            SHAPE_REGION => {
                // 仅用于 SD 纹理（region 不画选区边框/不参与命中，视觉不消费）；
                // 内部给负距离、外部给到并集矩形的最小欧氏距离。覆盖由 coverage_f64
                // 的二值判定负责，不依赖本距离的精度。
                if self.region_contains(px, py) {
                    return -1.0;
                }
                let mut best = f64::INFINITY;
                for r in &self.rects {
                    let x0 = r.x as f64;
                    let y0 = r.y as f64;
                    let x1 = (r.x + r.width) as f64;
                    let y1 = (r.y + r.height) as f64;
                    let dx = if px < x0 { x0 - px } else if px > x1 { px - x1 } else { 0.0 };
                    let dy = if py < y0 { y0 - py } else if py > y1 { py - y1 } else { 0.0 };
                    best = best.min((dx * dx + dy * dy).sqrt());
                }
                best
            }
            _ => {
                // free 多边形：even-odd 射线法判内外 + 最近边距离定 AA（旧 CSDim 同式）。
                let n = self.pts.len();
                if n < 3 {
                    return 1e9;
                }
                // S3/D25：选区边框带在形状外最多 3px（基础 3px；自由形不参与悬停 4px）
                // ——早退边界必须罩住外环，否则自由形外侧距离恒 1e9 → 边框被裁薄。
                // 4px 仍为代价剪枝（远点直接 1e9，覆盖率钳到 0，语义不变）。
                if px < x0 - 4.0 || px > x1 + 4.0 || py < y0 - 4.0 || py > y1 + 4.0 {
                    return 1e9;
                }
                let mut dmin = f64::INFINITY;
                let mut cross = 0i32;
                for i in 0..n {
                    let a = self.pts[i];
                    let b = self.pts[(i + 1) % n];
                    let (ax, ay) = (a[0] as f64, a[1] as f64);
                    let (bx, by) = (b[0] as f64, b[1] as f64);
                    // even-odd：向 +x 射线跨越计数（奇数 = 内）
                    if (ay > py) != (by > py) {
                        let xint = ax + (py - ay) * (bx - ax) / (by - ay);
                        if px < xint {
                            cross += 1;
                        }
                    }
                    // 最近边：点到线段距离（沿 AABB 剪枝，边界带外的大多数边直接跳过）
                    if px < ax.min(bx) - dmin
                        || px > ax.max(bx) + dmin
                        || py < ay.min(by) - dmin
                        || py > ay.max(by) + dmin
                    {
                        continue;
                    }
                    let abx = bx - ax;
                    let aby = by - ay;
                    let den = abx * abx + aby * aby;
                    let t = if den > 1e-8 {
                        (((px - ax) * abx + (py - ay) * aby) / den).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let ddx = px - (ax + t * abx);
                    let ddy = py - (ay + t * aby);
                    dmin = dmin.min((ddx * ddx + ddy * ddy).sqrt());
                }
                if (cross % 2) == 1 { -dmin } else { dmin }
            }
        }
    }

    /// D26：自由多边形累积弧长前缀（`prefix[i]` = 第 i 条边起点处的累计边长）。
    fn free_arc_prefix(&self) -> Vec<f64> {
        let n = self.pts.len();
        let mut prefix = Vec::with_capacity(n + 1);
        prefix.push(0.0);
        for i in 0..n {
            let a = self.pts[i];
            let b = self.pts[(i + 1) % n];
            let dx = b[0] as f64 - a[0] as f64;
            let dy = b[1] as f64 - a[1] as f64;
            let next = prefix[i] + (dx * dx + dy * dy).sqrt();
            prefix.push(next);
        }
        prefix
    }

    /// D26：自由形一次遍历同时返回有符号距离与最近边界点沿轮廓的累计弧长。
    /// 距离式与 `signed_distance_f64` 的 free 分支逐式一致（同一 AABB 剪枝/最近边
    /// 取 tie 规则），保证 SD 纹理不因弧长而变；弧长从 `pts[0]` 起、沿点列方向。
    fn free_sd_and_arc_f64(&self, px: f64, py: f64, prefix: &[f64]) -> (f64, f64) {
        let (x0, y0, x1, y1) = self.bbox_f64();
        let n = self.pts.len();
        if n < 3 {
            return (1e9, 0.0);
        }
        if px < x0 - 4.0 || px > x1 + 4.0 || py < y0 - 4.0 || py > y1 + 4.0 {
            return (1e9, 0.0);
        }
        let mut dmin = f64::INFINITY;
        let mut best_arc = 0.0f64;
        let mut cross = 0i32;
        for i in 0..n {
            let a = self.pts[i];
            let b = self.pts[(i + 1) % n];
            let (ax, ay) = (a[0] as f64, a[1] as f64);
            let (bx, by) = (b[0] as f64, b[1] as f64);
            if (ay > py) != (by > py) {
                let xint = ax + (py - ay) * (bx - ax) / (by - ay);
                if px < xint {
                    cross += 1;
                }
            }
            if px < ax.min(bx) - dmin
                || px > ax.max(bx) + dmin
                || py < ay.min(by) - dmin
                || py > ay.max(by) + dmin
            {
                continue;
            }
            let abx = bx - ax;
            let aby = by - ay;
            let den = abx * abx + aby * aby;
            let t = if den > 1e-8 {
                (((px - ax) * abx + (py - ay) * aby) / den).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let ddx = px - (ax + t * abx);
            let ddy = py - (ay + t * aby);
            let dist = (ddx * ddx + ddy * ddy).sqrt();
            if dist < dmin {
                dmin = dist;
                let seg = prefix.get(i + 1).copied().unwrap_or(0.0)
                    - prefix.get(i).copied().unwrap_or(0.0);
                best_arc = prefix.get(i).copied().unwrap_or(0.0) + t * seg;
            }
        }
        let sd = if (cross % 2) == 1 { -dmin } else { dmin };
        (sd, best_arc)
    }

    /// D35：自由形最近边/弧长的**候选边**版本（与 `free_sd_and_arc_f64` 同一距离式、
    /// 同一 tie 规则，只是不再对每个像素遍历全部 n 条边）。`candidates` 由光栅化
    /// 按行预先筛出（边的 y 范围与像素行相距 ≤ 候选带），`inside` 由同一行区间
    /// `row_spans` 判定（与射线奇偶同理）。形状外远点的哨兵/SD 值与旧实现一致。
    fn free_sd_and_arc_candidates(
        &self,
        px: f64,
        py: f64,
        candidates: &[usize],
        prefix: &[f64],
        inside: bool,
    ) -> (f64, f64) {
        let n = self.pts.len();
        if n < 3 {
            return (1e9, 0.0);
        }
        let (x0, y0, x1, y1) = self.bbox_f64();
        if px < x0 - 4.0 || px > x1 + 4.0 || py < y0 - 4.0 || py > y1 + 4.0 {
            return (1e9, 0.0);
        }
        let mut dmin = f64::INFINITY;
        let mut best_arc = 0.0f64;
        for &i in candidates {
            let a = self.pts[i];
            let b = self.pts[(i + 1) % n];
            let (ax, ay) = (a[0] as f64, a[1] as f64);
            let (bx, by) = (b[0] as f64, b[1] as f64);
            if px < ax.min(bx) - dmin
                || px > ax.max(bx) + dmin
                || py < ay.min(by) - dmin
                || py > ay.max(by) + dmin
            {
                continue;
            }
            let abx = bx - ax;
            let aby = by - ay;
            let den = abx * abx + aby * aby;
            let t = if den > 1e-8 {
                (((px - ax) * abx + (py - ay) * aby) / den).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let ddx = px - (ax + t * abx);
            let ddy = py - (ay + t * aby);
            let dist = (ddx * ddx + ddy * ddy).sqrt();
            if dist < dmin {
                dmin = dist;
                let seg = prefix.get(i + 1).copied().unwrap_or(0.0)
                    - prefix.get(i).copied().unwrap_or(0.0);
                best_arc = prefix.get(i).copied().unwrap_or(0.0) + t * seg;
            }
        }
        if !dmin.is_finite() {
            return (1e9, 0.0);
        }
        let sd = if inside { -dmin } else { dmin };
        (sd, best_arc)
    }

    /// 像素中心是否在形状内（覆盖率 ≥ 0.5）。
    pub fn inside(&self, px: f32, py: f32) -> bool {
        self.coverage(px, py) >= 0.5
    }

    /// 行 `py` 的像素列区间 [lo,hi)（窗口本地列，窗口左边界 = win_x）。
    /// 规则与旧保存扫描线一致（闭端：像素中心落在区间端点算内）；显示光栅化的
    /// 边界带会再用 coverage 精确覆盖，因此区间端点的并列只影响未标记像素。
    pub(crate) fn row_spans(&self, py: f64, win_x: i32, width: usize) -> Vec<(usize, usize)> {
        let wf = width as f64;
        let wx = win_x as f64;
        let span = |a: f64, b: f64| -> Option<(usize, usize)> {
            let lo = ((a - wx) - 0.5).ceil().clamp(0.0, wf) as usize;
            let hi = ((b - wx) - 0.5).floor().clamp(0.0, wf) as usize + 1;
            if hi > lo {
                Some((lo.min(width), hi.min(width)))
            } else {
                None
            }
        };
        let (x0, y0, x1, y1) = self.bbox_f64();
        let mut out = Vec::new();
        match self.shape {
            SHAPE_RECT => {
                if py >= y0 && py <= y1 {
                    if let Some(s) = span(x0, x1) {
                        out.push(s);
                    }
                }
            }
            SHAPE_ELLIPSE => {
                let cx = (x0 + x1) * 0.5;
                let cy = (y0 + y1) * 0.5;
                let rx = ((x1 - x0) * 0.5).max(0.5);
                let ry = ((y1 - y0) * 0.5).max(0.5);
                let d = (py - cy) / ry;
                if d.abs() <= 1.0 {
                    let hw = rx * (1.0 - d * d).max(0.0).sqrt();
                    if let Some(s) = span(cx - hw, cx + hw) {
                        out.push(s);
                    }
                }
            }
            SHAPE_REGION => {
                // 矩形并集行区间：收集每个覆盖本行的矩形列区间，排序合并（供
                // rasterize_banded 的行区间填充/边界带与 spans_diff 的有序不重叠前提）。
                // D43：先把各矩形列区间钳到目标窗口圆角矩形在该行的列范围（圆角外角
                // 不被 span 的 1.0 预填；边界带仍按 coverage 精确重算）。
                let (rx0, rx1) = match self.round {
                    Some(rf) => match crate::core::sys::occlusion::rounded_row_span(
                        rf.rect,
                        rf.radius,
                        py,
                    ) {
                        Some(s) => s,
                        None => return out,
                    },
                    None => (f64::NEG_INFINITY, f64::INFINITY),
                };
                let mut spans: Vec<(usize, usize)> = Vec::new();
                for r in &self.rects {
                    let (ry0, ry1) = (r.y as f64, (r.y + r.height) as f64);
                    if py >= ry0 && py <= ry1 {
                        let a = (r.x as f64).max(rx0);
                        let b = ((r.x + r.width) as f64).min(rx1);
                        if b <= a {
                            continue;
                        }
                        if let Some(s) = span(a, b) {
                            spans.push(s);
                        }
                    }
                }
                spans.sort_unstable();
                let mut merged: Vec<(usize, usize)> = Vec::new();
                for (lo, hi) in spans {
                    if let Some(last) = merged.last_mut() {
                        if lo <= last.1 {
                            last.1 = last.1.max(hi);
                            continue;
                        }
                    }
                    merged.push((lo, hi));
                }
                out = merged;
            }
            _ => {
                let n = self.pts.len();
                if n < 3 {
                    return out;
                }
                if py < y0 - 0.5 || py > y1 + 0.5 {
                    return out;
                }
                let mut xs: Vec<f64> = Vec::with_capacity(32);
                for i in 0..n {
                    let a = self.pts[i];
                    let b = self.pts[(i + 1) % n];
                    let (ax, ay) = (a[0] as f64, a[1] as f64);
                    let (bx, by) = (b[0] as f64, b[1] as f64);
                    if (ay > py) != (by > py) {
                        let t = (py - ay) / (by - ay);
                        xs.push(ax + t * (bx - ax));
                    }
                }
                xs.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                for pair in xs.chunks_exact(2) {
                    if let Some(s) = span(pair[0], pair[1]) {
                        out.push(s);
                    }
                }
            }
        }
        out
    }

    /// 光栅化到窗口 `window`（坐标与该 MaskSpec 相同）：返回 `window.w × window.h`
    /// 的 f16 覆盖率（行主序）。用于显示层上传遮罩纹理。
    ///
    /// 行块并行：每行先按区间填 1.0，再把「区间端点 / 相邻行差异」的边界带按
    /// `coverage` 精确重算——内部与外部像素不逐像素算 SDF（自由多边形性能）。
    pub fn rasterize(&self, window: Rect) -> Vec<half::f16> {
        self.rasterize_banded(window)
    }

    /// 光栅化有符号距离场（与 `rasterize` 同一窗口/同一几何，见 `rasterize_pair`）。
    /// 矩形/椭圆解析距离逐像素精确；自由形用欧氏距离变换 + 边界带解析精修。
    /// 用于显示层选区边框（1px，只需 |sd|≤1.5）。
    pub fn rasterize_sd(&self, window: Rect) -> Vec<half::f16> {
        let (_, sd) = self.rasterize_pair(window);
        sd
    }

    /// 一次重建同时产出覆盖率与有符号距离（兼容入口：测试/不消费弧长）。
    /// 显示层 `ensure_mask` 用 `rasterize_pair_arc` 同时取 D26 弧长相位。
    pub fn rasterize_pair(&self, window: Rect) -> (Vec<half::f16>, Vec<half::f16>) {
        let (coverage, sd, _) = self.rasterize_pair_arc(window, 0.0);
        (coverage, sd)
    }

    /// D26：一次重建 = 覆盖率 + 有符号距离 + **沿轮廓弧长坐标**（px，从轮廓起点
    /// 按点列/参数方向累计）。矩形不填（shader 用轴坐标）；椭圆用真实椭圆弧长表；
    /// 自由形用多边形累积边长到最近边界点。只填边框带（|sd|≤5），带外为 0。
    /// 与 `rasterize_pair` 同一窗口/同一几何；只服务显示层虚线相位，不改覆盖率/SD。
    /// `dash_period` > 0 时把弧长线性缩放到整圈整数个周期（接缝相位连续）；
    /// 传 0 则保留原始弧长（单测/不需要虚线时）。
    pub fn rasterize_pair_arc(
        &self,
        window: Rect,
        dash_period: f32,
    ) -> (Vec<half::f16>, Vec<half::f16>, Vec<f32>) {
        if self.shape == SHAPE_FREE {
            return self.rasterize_pair_free(window, dash_period);
        }
        let coverage = self.rasterize(window);
        let w = window.width.max(0) as usize;
        let h = window.height.max(0) as usize;
        if w == 0 || h == 0 {
            return (coverage, Vec::new(), Vec::new());
        }
        // D35：SD/弧长只对边框带精确（形状外 6px / 内 4px），带宽外沿用与自由形
        // 一致的 ±32 哨兵——shader 的 ring 在 |d| ≥ hw+0.5（hw≤4）后恒 0，带外
        // 精确值与哨兵视觉等价（S2 覆盖率纹理仍由 rasterize 独立精确生成）。
        // 按行并行 + 带内逐像素解析距离：把「整 bbox 单线程 f64」从 O(包围盒面积)
        // 降到 O(周长×带宽)。矩形不需要弧长（shader 用轴坐标）→ 不分配/不上传。
        let mut sd = vec![half::f16::from_f32(32.0); w * h];
        let is_ellipse = self.shape == SHAPE_ELLIPSE;
        // D26：椭圆每次重建一张弧长表（1024 段），带内像素 O(1) 插值。
        let ellipse = is_ellipse.then(|| EllipseArc::new(self.bbox_f64()));
        let arc_scale = ellipse
            .as_ref()
            .map(|e| contour_arc_fit_scale(e.table[ELLIPSE_ARC_STEPS], dash_period as f64))
            .unwrap_or(1.0);
        let mut arc = if is_ellipse {
            vec![0.0f32; w * h]
        } else {
            Vec::new()
        };
        // 行区间缓存：每行只算一次 row_spans（矩形/椭圆 O(1)，自由形 O(n) 只做一次）。
        let spans_cache: Vec<Vec<(usize, usize)>> = (0..h)
            .map(|row| {
                let py = window.y as f64 + row as f64 + 0.5;
                self.row_spans(py, window.x, w)
            })
            .collect();
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk = h.div_ceil(threads).max(1);
        let spec = self;
        let ell_ref = ellipse.as_ref();
        std::thread::scope(|s| {
            if is_ellipse {
                for (block, (part_s, part_a)) in sd
                    .chunks_mut(chunk * w)
                    .zip(arc.chunks_mut(chunk * w))
                    .enumerate()
                {
                    let row0 = block * chunk;
                    let rows = part_s.len() / w;
                    let cache = &spans_cache;
                    s.spawn(move || {
                        spec.fill_sd_band_rows(
                            window, cache, w, h, row0, rows, part_s, Some(part_a), ell_ref,
                            arc_scale,
                        );
                    });
                }
            } else {
                for (block, part_s) in sd.chunks_mut(chunk * w).enumerate() {
                    let row0 = block * chunk;
                    let rows = part_s.len() / w;
                    let cache = &spans_cache;
                    s.spawn(move || {
                        spec.fill_sd_band_rows(
                            window, cache, w, h, row0, rows, part_s, None, None, arc_scale,
                        );
                    });
                }
            }
        });
        (coverage, sd, arc)
    }

    /// D35：矩形/椭圆 SD（及椭圆弧长）的带内光栅化。只对边框可见带（形状外 6px、
    /// 内 4px，覆盖基础 3px + 悬停 4px + AA）逐像素算精确距离；带外填 ±32 哨兵。
    /// 与自由形同策略：行区间缓存 + 行并行；覆盖纹理仍由 `rasterize` 单独按 S2 语义
    /// 生成，本函数不参与覆盖率。
    #[allow(clippy::too_many_arguments)]
    fn fill_sd_band_rows(
        &self,
        window: Rect,
        spans_cache: &[Vec<(usize, usize)>],
        w: usize,
        h: usize,
        row0: usize,
        rows: usize,
        line_sd: &mut [half::f16],
        mut line_arc: Option<&mut [f32]>,
        ellipse: Option<&EllipseArc>,
        arc_scale: f64,
    ) {
        const BAND_OUT: usize = 6;
        const BAND_IN: usize = 4;
        let row_count = h as i64;
        let mut marks: Vec<(usize, usize)> = Vec::new();
        for i in 0..rows {
            let row = row0 + i;
            let py = window.y as f64 + row as f64 + 0.5;
            let spans = &spans_cache[row];
            let line_s = &mut line_sd[i * w..(i + 1) * w];
            let mut line_a = line_arc
                .as_deref_mut()
                .map(|a| &mut a[i * w..(i + 1) * w]);
            for &(lo, hi) in spans {
                line_s[lo..hi].fill(half::f16::from_f32(-32.0));
            }
            marks.clear();
            // 竖向边界带：行±6 内各区间的端点两侧（外 6px、内 4px）。
            for dy in -(BAND_OUT as i64)..=(BAND_OUT as i64) {
                let ny = row as i64 + dy;
                if ny < 0 || ny >= row_count {
                    continue;
                }
                for &(lo, hi) in &spans_cache[ny as usize] {
                    let a = lo.saturating_sub(BAND_OUT);
                    let b = (lo + BAND_IN).min(w);
                    if a < b {
                        marks.push((a, b));
                    }
                    let a = hi.saturating_sub(BAND_IN);
                    let b = (hi + BAND_OUT).min(w);
                    if a < b {
                        marks.push((a, b));
                    }
                }
            }
            // 横向边界带：本行与邻行区间差异整段（顶/底边）。
            for dy in [-6i64, -5, -4, -3, -2, -1, 1, 2, 3, 4, 5, 6] {
                let ny = row as i64 + dy;
                if ny < 0 || ny >= row_count {
                    continue;
                }
                for (lo, hi) in spans_diff(spans, &spans_cache[ny as usize]) {
                    let a = lo.saturating_sub(1);
                    let b = (hi + 1).min(w);
                    if a < b {
                        marks.push((a, b));
                    }
                }
            }
            for &(lo, hi) in &marks {
                for c in lo..hi {
                    let px = window.x as f64 + c as f64 + 0.5;
                    let d = self.signed_distance_f64(px, py);
                    line_s[c] = half::f16::from_f64(d.clamp(-32.0, 32.0));
                    if let (Some(a), Some(e)) = (line_a.as_deref_mut(), ellipse) {
                        a[c] = if d.abs() <= ARC_BAND_MAX {
                            (e.arc_at(px, py) * arc_scale) as f32
                        } else {
                            0.0
                        };
                    }
                }
            }
        }
    }

    /// 自由形一次重建（覆盖率 + 距离）：行区间每行只算一次（缓存复用），
    /// 覆盖率与距离都只在边界带内逐像素算；距离带内精确、带外固定 ±32。
    /// D22：带外哨兵必须大于边框环的最大外沿（`hw + 0.5`）。旧哨兵 ±2 在
    /// 基础线宽 2px 时恰好让 shader 的 `ring = saturate(d+0.5)*saturate(hw+0.5-d)`
    /// 在自由形外接框内、形状外的所有像素上非零——而自由形虚线坐标按 bbox 中心
    /// 角度取相位，于是整块区域按角度出现"从中心向外放射的绿色直线"。
    /// 改为 ±32（与矩形/椭圆解析 SD 的钳位同量级）后，带外 ring 严格为 0。
    /// D26：同一次带内循环里同时算「最近边界点沿多边形轮廓的累计弧长」，供
    /// 选区虚线等弧长；与 SD 同几何、不增加一遍独立的边遍历。
    fn rasterize_pair_free(
        &self,
        window: Rect,
        dash_period: f32,
    ) -> (Vec<half::f16>, Vec<half::f16>, Vec<f32>) {
        let w = window.width.max(0) as usize;
        let h = window.height.max(0) as usize;
        let mut cov = vec![half::f16::ZERO; w * h];
        let mut sd = vec![half::f16::from_f32(32.0); w * h];
        let mut arc = vec![0.0f32; w * h];
        if w == 0 || h == 0 {
            return (cov, sd, arc);
        }
        let arc_prefix = self.free_arc_prefix();
        let perim = arc_prefix.last().copied().unwrap_or(0.0);
        let arc_scale = contour_arc_fit_scale(perim, dash_period as f64);
        // 行区间缓存（每行只调用一次 row_spans，避免多行带重复求交）
        let spans_cache: Vec<Vec<(usize, usize)>> = (0..h)
            .map(|row| {
                let py = window.y as f64 + row as f64 + 0.5;
                self.row_spans(py, window.x, w)
            })
            .collect();
        let cache = &spans_cache;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk = h.div_ceil(threads);
        let arc_prefix_ref = &arc_prefix;
        std::thread::scope(|s| {
            for (block, ((part_c, part_s), part_a)) in cov
                .chunks_mut(chunk * w)
                .zip(sd.chunks_mut(chunk * w))
                .zip(arc.chunks_mut(chunk * w))
                .enumerate()
            {
                let row0 = block * chunk;
                let rows = part_c.len() / w;
                let spec = self;
                s.spawn(move || {
                    let mut marked = vec![false; w];
                    for i in 0..rows {
                        let row = row0 + i;
                        let py = window.y as f64 + row as f64 + 0.5;
                        let spans = &cache[row];
                        let line_c = &mut part_c[i * w..(i + 1) * w];
                        for &(lo, hi) in spans {
                            line_c[lo..hi].fill(half::f16::ONE);
                        }
                        let mut marks_c: Vec<(usize, usize)> = Vec::new();
                        for &(lo, hi) in spans {
                            let a = lo.saturating_sub(2);
                            let b = (lo + 1).min(w);
                            if a < b {
                                marks_c.push((a, b));
                            }
                            let a = hi.saturating_sub(1);
                            let b = (hi + 2).min(w);
                            if a < b {
                                marks_c.push((a, b));
                            }
                        }
                        for dy in [-1i64, 1i64] {
                            let ny = row as i64 + dy;
                            if ny < 0 || ny >= h as i64 {
                                continue;
                            }
                            for (lo, hi) in spans_diff(spans, &cache[ny as usize]) {
                                let a = lo.saturating_sub(1);
                                let b = (hi + 1).min(w);
                                if a < b {
                                    marks_c.push((a, b));
                                }
                            }
                        }
                        for (lo, hi) in marks_c {
                            for (c, v) in line_c.iter_mut().enumerate().take(hi).skip(lo) {
                                let px = window.x as f64 + c as f64 + 0.5;
                                *v = half::f16::from_f64(spec.coverage_f64(px, py));
                            }
                        }

                        // 距离行：本行±3 行区间端点各扩 4px + 水平边相邻行差整段。
                        // S3/D25：选区边框基础 3px → 精确距离带需覆盖形状外 2.5px 的
                        // 像素中心（窗口 MASK_PAD=4 的最外 1px 由 +32 哨兵保证 ring=0）。
                        let line_s = &mut part_s[i * w..(i + 1) * w];
                        let line_a = &mut part_a[i * w..(i + 1) * w];
                        for &(lo, hi) in spans {
                            line_s[lo..hi].fill(half::f16::from_f32(-32.0));
                        }
                        marked.fill(false);
                        for dy in -3i64..=3i64 {
                            let ny = row as i64 + dy;
                            if ny < 0 || ny >= h as i64 {
                                continue;
                            }
                            for &(lo, hi) in &cache[ny as usize] {
                                let a = lo.saturating_sub(3);
                                let b = (lo + 2).min(w);
                                for m in marked.iter_mut().take(b).skip(a) {
                                    *m = true;
                                }
                                let a = hi.saturating_sub(1);
                                let b = (hi + 3).min(w);
                                for m in marked.iter_mut().take(b).skip(a) {
                                    *m = true;
                                }
                            }
                        }
                        for dy in [-3i64, -2, -1, 1, 2, 3] {
                            let ny = row as i64 + dy;
                            if ny < 0 || ny >= h as i64 {
                                continue;
                            }
                            for (lo, hi) in spans_diff(spans, &cache[ny as usize]) {
                                let a = lo.saturating_sub(1);
                                let b = (hi + 1).min(w);
                                for m in marked.iter_mut().take(b).skip(a) {
                                    *m = true;
                                }
                            }
                        }
                        // D35：按行筛出 y 范围可能进入带（±8px）的边——带内像素的
                        // 最近边必在其中（带内距离≤~4px）；把逐像素 O(n) 边遍历降为
                        // O(局部边数)。带外远点保守回退全量遍历，语义逐值不变。
                        let n = spec.pts.len();
                        let mut cand: Vec<usize> = Vec::with_capacity(n.min(32));
                        for ei in 0..n {
                            let a = spec.pts[ei];
                            let b = spec.pts[(ei + 1) % n];
                            let (ay, by) = (a[1] as f64, b[1] as f64);
                            if py >= ay.min(by) - 8.0 && py <= ay.max(by) + 8.0 {
                                cand.push(ei);
                            }
                        }
                        for (c, is_marked) in marked.iter().enumerate() {
                            if *is_marked {
                                let px = window.x as f64 + c as f64 + 0.5;
                                let inside =
                                    spans.iter().any(|&(lo, hi)| c >= lo && c < hi);
                                let (mut d, mut s) = spec.free_sd_and_arc_candidates(
                                    px,
                                    py,
                                    &cand,
                                    arc_prefix_ref,
                                    inside,
                                );
                                if d.abs() > 8.0 {
                                    // 保守回退（候选带外/无候选）：旧全量遍历逐值兜底。
                                    let (fd, fs) =
                                        spec.free_sd_and_arc_f64(px, py, arc_prefix_ref);
                                    d = fd;
                                    s = fs;
                                }
                                line_s[c] = half::f16::from_f64(d.clamp(-32.0, 32.0));
                                // 弧长只在带内有效；带外保持 0（SD 哨兵 → ring=0）。
                                line_a[c] = if d.abs() <= 32.0 {
                                    (s * arc_scale) as f32
                                } else {
                                    0.0
                                };
                            }
                        }
                    }
                });
            }
        });
        (cov, sd, arc)
    }

    fn rasterize_banded(&self, window: Rect) -> Vec<half::f16> {
        let w = window.width.max(0) as usize;
        let h = window.height.max(0) as usize;
        let mut out = vec![half::f16::ZERO; w * h];
        if w == 0 || h == 0 {
            return out;
        }
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk = h.div_ceil(threads);
        std::thread::scope(|s| {
            for (block, part) in out.chunks_mut(chunk * w).enumerate() {
                let row0 = block * chunk;
                let rows = part.len() / w;
                let spec = self;
                s.spawn(move || {
                    for i in 0..rows {
                        let row = row0 + i;
                        let py = window.y as f64 + row as f64 + 0.5;
                        let spans = spec.row_spans(py, window.x, w);
                        let line = &mut part[i * w..(i + 1) * w];
                        for &(lo, hi) in &spans {
                            line[lo..hi].fill(half::f16::ONE);
                        }
                        let mut marks: Vec<(usize, usize)> = Vec::new();
                        for &(lo, hi) in &spans {
                            // 区间端点（水平方向边界带）
                            let a = lo.saturating_sub(2);
                            let b = (lo + 1).min(w);
                            if a < b {
                                marks.push((a, b));
                            }
                            let a = hi.saturating_sub(1);
                            let b = (hi + 2).min(w);
                            if a < b {
                                marks.push((a, b));
                            }
                        }
                        // 相邻行区间差异（垂直方向边界带 / 顶底边）
                        for dy in [-1i64, 1i64] {
                            let ny = row as i64 + dy;
                            if ny < 0 {
                                continue;
                            }
                            let npy = window.y as f64 + ny as f64 + 0.5;
                            let nspans = spec.row_spans(npy, window.x, w);
                            for (lo, hi) in spans_diff(&spans, &nspans) {
                                let a = lo.saturating_sub(1);
                                let b = (hi + 1).min(w);
                                if a < b {
                                    marks.push((a, b));
                                }
                            }
                        }
                        for (lo, hi) in marks {
                            for (c, v) in line.iter_mut().enumerate().take(hi).skip(lo) {
                                let px = window.x as f64 + c as f64 + 0.5;
                                *v = half::f16::from_f64(spec.coverage_f64(px, py));
                            }
                        }
                    }
                });
            }
        });
        out
    }

    /// 保存裁剪：按形状把数据置透明（f16 RGBA，行主序，w×h）。
    /// 二值语义：像素中心在形状内 → 保留；外 → RGBA 清零（保持「保存语义」与
    /// 旧保存链逐像素一致）。行块并行。
    pub fn apply_binary_alpha_f16(&self, data: &mut [half::f16], w: usize, h: usize) {
        if w == 0 || h == 0 || data.len() < w * h * 4 {
            return;
        }
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk = h.div_ceil(threads);
        std::thread::scope(|s| {
            for (row0, part) in (0..h).step_by(chunk).zip(data.chunks_mut(chunk * w * 4)) {
                let rows = part.len() / (w * 4);
                let spec = self;
                s.spawn(move || {
                    for i in 0..rows {
                        let row = row0 + i;
                        let py = row as f64 + 0.5;
                        let spans = spec.row_spans(py, 0, w);
                        let line = &mut part[i * w * 4..(i + 1) * w * 4];
                        let mut col = 0usize;
                        for &(lo, hi) in &spans {
                            for c in col..lo {
                                line[c * 4..c * 4 + 4].fill(half::f16::ZERO);
                            }
                            col = hi;
                        }
                        for c in col..w {
                            line[c * 4..c * 4 + 4].fill(half::f16::ZERO);
                        }
                    }
                });
            }
        });
    }
}

/// 两行区间列表的对称差（A\B ∪ B\A）——光栅化边界带用。
fn spans_diff(a: &[(usize, usize)], b: &[(usize, usize)]) -> Vec<(usize, usize)> {
    fn sub(a: &[(usize, usize)], b: &[(usize, usize)], out: &mut Vec<(usize, usize)>) {
        for &(lo, hi) in a {
            let mut cur = lo;
            for &(blo, bhi) in b {
                if bhi <= cur {
                    continue;
                }
                if blo >= hi {
                    break;
                }
                if blo > cur {
                    out.push((cur, blo.min(hi)));
                }
                cur = cur.max(bhi);
                if cur >= hi {
                    break;
                }
            }
            if cur < hi {
                out.push((cur, hi));
            }
        }
    }
    let mut out = Vec::new();
    sub(a, b, &mut out);
    sub(b, a, &mut out);
    out
}

/// 自由多边形扫描线区间（窗口本地列，闭端规则）——供性能基准与单元测试使用；
/// 产品路径走 `MaskSpec::row_spans`（同一实现）。
pub fn polygon_spans(poly: &[(f64, f64)], y: f64, width: usize) -> Vec<(usize, usize)> {
    let mut xs: Vec<f64> = Vec::with_capacity(64);
    let n = poly.len();
    for k in 0..n {
        let (x1, y1) = poly[k];
        let (x2, y2) = poly[(k + 1) % n];
        if (y1 > y) != (y2 > y) {
            let t = (y - y1) / (y2 - y1);
            xs.push(x1 + t * (x2 - x1));
        }
    }
    xs.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut spans = Vec::with_capacity(xs.len() / 2);
    for pair in xs.chunks_exact(2) {
        let lo = (pair[0] - 0.5).ceil().clamp(0.0, width as f64) as usize;
        let hi = (pair[1] - 0.5).floor().clamp(0.0, width as f64) as usize + 1;
        if hi > lo {
            spans.push((lo.min(width), hi.min(width)));
        }
    }
    spans
}

/// 一维平方距离变换（Felzenszwalb & Huttenlocher）：`f[i]` 为源代价（0/∞），
/// 输出 `d[i] = min_j (f[j] + (i-j)^2)`。`v`/`z` 为调用方复用的工作区（长度 ≥ n+1）。
fn edt_1d(f: &[f64], d: &mut [f64], v: &mut [usize], z: &mut [f64]) {
    let n = f.len();
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f64::NEG_INFINITY;
    z[1] = f64::INFINITY;
    for q in 1..n {
        let mut s;
        loop {
            let p = v[k];
            s = ((f[q] + (q * q) as f64) - (f[p] + (p * p) as f64))
                / (2.0 * q as f64 - 2.0 * p as f64);
            if s <= z[k] && k > 0 {
                k -= 1;
            } else {
                break;
            }
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f64::INFINITY;
    }
    k = 0;
    for (q, dq) in d.iter_mut().enumerate().take(n) {
        while z[k + 1] < q as f64 {
            k += 1;
        }
        let p = v[k];
        let diff = q as f64 - p as f64;
        *dq = diff * diff + f[p];
    }
}

fn edt_squared(seed: &[bool], w: usize, h: usize) -> Vec<f64> {
    const INF: f64 = 1e12;
    let mut g: Vec<f64> = seed.iter().map(|&s| if s { 0.0 } else { INF }).collect();
    let maxn = w.max(h);
    let n = w * h;
    let threads = if n < 200_000 {
        1
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8)
    };
    if threads <= 1 {
        let mut f = vec![0.0f64; maxn];
        let mut d = vec![0.0f64; maxn];
        let mut v = vec![0usize; maxn];
        let mut z = vec![0.0f64; maxn + 1];
        for y in 0..h {
            f[..w].copy_from_slice(&g[y * w..(y + 1) * w]);
            edt_1d(&f[..w], &mut d[..w], &mut v, &mut z);
            g[y * w..(y + 1) * w].copy_from_slice(&d[..w]);
        }
        for x in 0..w {
            for y in 0..h {
                f[y] = g[y * w + x];
            }
            edt_1d(&f[..h], &mut d[..h], &mut v, &mut z);
            for y in 0..h {
                g[y * w + x] = d[y];
            }
        }
        return g;
    }
    // 行方向：按行块并行（每块写独立行）
    let rows_chunk = h.div_ceil(threads);
    std::thread::scope(|s| {
        for (row0, chunk) in (0..h)
            .step_by(rows_chunk)
            .zip(g.chunks_mut(rows_chunk * w))
        {
            let rows = chunk.len() / w;
            s.spawn(move || {
                let mut f = vec![0.0f64; w];
                let mut d = vec![0.0f64; w];
                let mut v = vec![0usize; w];
                let mut z = vec![0.0f64; w + 1];
                for r in 0..rows {
                    let line = &mut chunk[r * w..(r + 1) * w];
                    f.copy_from_slice(line);
                    edt_1d(&f, &mut d, &mut v, &mut z);
                    line.copy_from_slice(&d);
                }
            });
            let _ = row0;
        }
    });
    // 列方向：按列块并行（每线程只读/写自己那组互不重叠的列）
    let ptr = g.as_mut_ptr() as usize;
    let cols_chunk = w.div_ceil(threads);
    std::thread::scope(|s| {
        for c0 in (0..w).step_by(cols_chunk) {
            let c1 = (c0 + cols_chunk).min(w);
            s.spawn(move || {
                let base = ptr as *mut f64;
                let mut f = vec![0.0f64; h];
                let mut d = vec![0.0f64; h];
                let mut v = vec![0usize; h];
                let mut z = vec![0.0f64; h + 1];
                for x in c0..c1 {
                    // SAFETY: 每线程只访问本线程列区间内的列，行/列互不重叠。
                    for (y, fy) in f.iter_mut().enumerate().take(h) {
                        *fy = unsafe { *base.add(y * w + x) };
                    }
                    edt_1d(&f, &mut d, &mut v, &mut z);
                    for (y, dv) in d.iter().enumerate().take(h) {
                        unsafe {
                            *base.add(y * w + x) = *dv;
                        }
                    }
                }
            });
        }
    });
    g
}

/// 由二值覆盖（`inside` 行主序）求有符号欧氏距离场（像素单位，形状内负/外正）。
///
/// 图像外沿视为形状外（1px padding），因此贴着纹理边界的形状也能得到正确的
/// 外侧距离——这是自由形状成品图边框（结果纹理 alpha 已带 S2 形状透明）的
/// 距离源。距离在像素中心之间计算后减 0.5，使与 `MaskSpec::signed_distance`
/// 的像素中心口径一致（边界相邻像素 ±0.5）。结果钳到 ±32。
pub fn signed_distance_field(inside: &[bool], w: usize, h: usize) -> Vec<f32> {
    if w == 0 || h == 0 || inside.len() < w * h {
        return Vec::new();
    }
    let pw = w + 2;
    let ph = h + 2;
    // 图像外加 1px 形状外环
    let mut padded = vec![false; pw * ph];
    for y in 0..h {
        for x in 0..w {
            padded[(y + 1) * pw + x + 1] = inside[y * w + x];
        }
    }
    let d_in = edt_squared(&padded, pw, ph); // 到最近「形状内」像素
    let outside_seed: Vec<bool> = padded.iter().map(|&b| !b).collect();
    let d_out = edt_squared(&outside_seed, pw, ph); // 到最近「形状外」像素
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let gi = (y + 1) * pw + x + 1;
            let v = if padded[gi] {
                -(d_out[gi].sqrt() - 0.5)
            } else {
                d_in[gi].sqrt() - 0.5
            };
            out[y * w + x] = v.clamp(-32.0, 32.0) as f32;
        }
    }
    out
}

/// 遮罩缓存键：只由**形状 + 选区几何**构成（桌面内容 / 抓帧 / 阶段不进 key）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaskKey {
    /// 无选区（全屏压暗）
    None,
    Rect { x: i32, y: i32, w: i32, h: i32 },
    Ellipse { x: i32, y: i32, w: i32, h: i32 },
    Free {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        /// 点列按 IEEE754 位模式入键（f32 逐位比较，避免 NaN/负零歧义）
        pts: Vec<(u32, u32)>,
    },
    /// D41：可见区域（矩形并集；按序入键）
    /// D43：`round` = 目标完整窗口矩形 + 物理圆角半径（仅影响圆角外角；None = 直角）。
    Region {
        rects: Vec<(i32, i32, i32, i32)>,
        round: Option<(i32, i32, i32, i32, i32)>,
    },
}

/// 由形状 + 选区几何求遮罩键（`hole` 为选区矩形；显示层为并集局部坐标）。
pub fn mask_key_of(hole: Option<Rect>, shape: u8, pts: &[[f32; 2]]) -> MaskKey {
    let Some(h) = hole else {
        return MaskKey::None;
    };
    match shape {
        SHAPE_RECT => MaskKey::Rect {
            x: h.x,
            y: h.y,
            w: h.width,
            h: h.height,
        },
        SHAPE_ELLIPSE => MaskKey::Ellipse {
            x: h.x,
            y: h.y,
            w: h.width,
            h: h.height,
        },
        _ => MaskKey::Free {
            x: h.x,
            y: h.y,
            w: h.width,
            h: h.height,
            pts: pts.iter().map(|p| (p[0].to_bits(), p[1].to_bits())).collect(),
        },
    }
}

/// 遮罩是否需要重建：唯一判据 = 键变化（形状 / 选区几何）。
/// **桌面内容变化不会改变键 → 恒 false，不重建。**
pub fn mask_needs_rebuild(prev: Option<&MaskKey>, next: &MaskKey) -> bool {
    prev != Some(next)
}

/// D41/D43：region 形状的遮罩键（矩形列表 + 目标圆角；顺序/值变化即重建）。
pub fn mask_key_of_region(rects: &[Rect], round: Option<RoundFrame>) -> MaskKey {
    MaskKey::Region {
        rects: rects.iter().map(|r| (r.x, r.y, r.width, r.height)).collect(),
        round: round.map(|r| (r.rect.x, r.rect.y, r.rect.width, r.rect.height, r.radius)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    /// 矩形：内部 1 / 外部 0；整数对齐时覆盖率恰为 {0,1}（f16 精确，矩形显示 diff=0 的前提）。
    #[test]
    fn rect_coverage_is_binary_for_integer_geometry() {
        let s = MaskSpec::rect(rect(10, 20, 30, 40));
        let mut saw_in = false;
        let mut saw_out = false;
        for y in 15..65 {
            for x in 5..45 {
                let c = s.coverage(x as f32 + 0.5, y as f32 + 0.5);
                assert!(
                    c == 0.0 || c == 1.0,
                    "整数矩形像素中心覆盖率应仅 0/1，({x},{y}) = {c}"
                );
                if c == 1.0 {
                    saw_in = true;
                } else {
                    saw_out = true;
                }
            }
        }
        assert!(saw_in && saw_out);
    }

    /// 矩形：f16 光栅化后的 1-区与「clip 判定」（x0<=px<x1 && y0<=py<y1）逐像素一致——
    /// 这是矩形覆盖率与旧 DComp `IDCompositionRectangleClip` 语义（左/上含、右/下不含）
    /// 等价的回归护栏；旧 DComp 呈现载体已随 D34 P-1 退役，矩形现同样走 CSDim 遮罩。
    #[test]
    fn rasterized_rect_matches_clip_region() {
        let (x0, y0, w, h) = (10i32, 20i32, 30i32, 40i32);
        let s = MaskSpec::rect(rect(x0, y0, w, h));
        let win = rect(x0 - 3, y0 - 3, w + 6, h + 6);
        let ras = s.rasterize(win);
        let mut ones = 0;
        for row in 0..win.height {
            for col in 0..win.width {
                let (px, py) = (win.x + col, win.y + row);
                let expect = px >= x0 && px < x0 + w && py >= y0 && py < y0 + h;
                let got = ras[row as usize * win.width as usize + col as usize].to_f32();
                assert_eq!(got, if expect { 1.0 } else { 0.0 }, "({px},{py})");
                if expect {
                    ones += 1;
                }
            }
        }
        assert_eq!(ones, w * h);
    }

    /// 椭圆：像素中心判定与旧保存规则（dx²+dy² > 1 为外）逐像素一致。
    #[test]
    fn ellipse_inside_matches_legacy_rule() {
        let (w, h) = (37usize, 23usize);
        let s = MaskSpec::ellipse(rect(0, 0, w as i32, h as i32));
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let (rx, ry) = (w as f64 / 2.0, h as f64 / 2.0);
        let mut seen_in = 0;
        let mut seen_out = 0;
        let mut data = vec![half::f16::ONE; w * h * 4];
        s.apply_binary_alpha_f16(&mut data, w, h);
        for row in 0..h {
            for col in 0..w {
                let dx = (col as f64 + 0.5 - cx) / rx;
                let dy = (row as f64 + 0.5 - cy) / ry;
                let legacy_inside = dx * dx + dy * dy <= 1.0;
                let kept = data[(row * w + col) * 4].to_f32() == 1.0;
                assert_eq!(kept, legacy_inside, "({col},{row})");
                if legacy_inside {
                    seen_in += 1;
                } else {
                    seen_out += 1;
                }
            }
        }
        assert!(seen_in > 0 && seen_out > 0);
    }

    /// 自由多边形：扫描线区间与射线法逐像素一致（凹多边形，half-open 边规则同源）。
    #[test]
    fn free_polygon_spans_match_raycast() {
        let poly = [(0.0, 0.0), (12.0, 0.0), (12.0, 9.0), (6.0, 5.0), (0.0, 9.0)];
        let s = MaskSpec::free(rect(0, 0, 12, 10), poly.iter().map(|p| [p.0 as f32, p.1 as f32]).collect());
        for row in 0..10 {
            let y = row as f64 + 0.5;
            let spans = s.row_spans(y, 0, 12);
            for col in 0..12 {
                let in_scan = spans.iter().any(|&(lo, hi)| col >= lo && col < hi);
                let mut inside = false;
                for i in 0..poly.len() {
                    let (x1, y1) = poly[i];
                    let (x2, y2) = poly[(i + 1) % poly.len()];
                    if (y1 > y) != (y2 > y) {
                        let ix = x1 + (y - y1) / (y2 - y1) * (x2 - x1);
                        if (col as f64 + 0.5) < ix {
                            inside = !inside;
                        }
                    }
                }
                assert_eq!(in_scan, inside, "row={row} col={col}");
            }
        }
    }

    /// 自由多边形：空点列 / 退化（<3 点）→ 全 0，不 panic。
    #[test]
    fn free_polygon_degenerate_is_empty() {
        let s = MaskSpec::free(rect(0, 0, 10, 10), vec![[1.0, 1.0], [9.0, 9.0]]);
        for row in 0..10 {
            for col in 0..10 {
                assert_eq!(s.coverage(col as f32 + 0.5, row as f32 + 0.5), 0.0);
            }
        }
        assert!(s.rasterize(rect(0, 0, 10, 10)).iter().all(|v| v.to_f32() == 0.0));
    }

    /// 光栅化窗口偏移：同一绝对几何在偏移窗口里的结果必须与绝对坐标 coverage 一致。
    #[test]
    fn rasterize_respects_window_origin() {
        let s = MaskSpec::ellipse(rect(100, 50, 40, 30));
        let win = rect(95, 45, 50, 40);
        let ras = s.rasterize(win);
        for row in 0..win.height {
            for col in 0..win.width {
                let px = (win.x + col) as f32 + 0.5;
                let py = (win.y + row) as f32 + 0.5;
                let expect = half::f16::from_f32(s.coverage(px, py));
                let got = ras[row as usize * win.width as usize + col as usize];
                assert_eq!(got.to_bits(), expect.to_bits(), "({col},{row})");
            }
        }
    }

    /// 矩形语义等价（S2 验收）：MaskSpec 矩形覆盖率/边界 = 旧 DComp
    /// `IDCompositionRectangleClip` 判定（历史上 `set_hole` 用 Left2=l/Top2=t/
    /// Right2=r/Bottom2=b，像素包含语义：左/上含、右/下不含；该载体已随 D34 P-1
    /// 退役，本测保留为纯语义回归护栏）逐点一致。
    /// 覆盖：整像素（产品路径的 hole 恒 i32 矩形）贴边/贴角/1px/负坐标、像素中心
    /// 采样（+0.5 亚像素偏移）、以及分数坐标查询时的 1px AA 语义。
    #[test]
    fn rect_mask_matches_dcomp_rectangle_clip() {
        // ① 整像素矩形（含负坐标、1px、贴边/贴角）：覆盖率 ∈{0,1} 且与 clip 判定逐点一致
        for &(x0, y0, x1, y1) in &[
            (0i32, 0i32, 10i32, 8i32),
            (-100, -50, -60, -20),
            (5, 5, 6, 6),
            (-3, 4, 0, 9),
        ] {
            let spec = MaskSpec::rect(rect(x0, y0, x1 - x0, y1 - y0));
            for y in (y0 - 2)..=(y1 + 2) {
                for x in (x0 - 2)..=(x1 + 2) {
                    let px = x as f32 + 0.5; // 像素中心采样（亚像素偏移）
                    let py = y as f32 + 0.5;
                    // 旧 DComp RectangleClip 语义：左/上含、右/下不含
                    let clip = px >= x0 as f32 && px < x1 as f32 && py >= y0 as f32 && py < y1 as f32;
                    let cov = spec.coverage(px, py);
                    assert_eq!(
                        cov,
                        if clip { 1.0 } else { 0.0 },
                        "rect=({x0},{y0})-({x1},{y1}) px=({px},{py}) clip={clip}"
                    );
                }
            }
            // 贴边/贴角像素中心：左/上边界像素中心在形状内，右/下边界像素中心在形状外
            assert_eq!(spec.coverage(x0 as f32 + 0.5, y0 as f32 + 0.5), 1.0);
            assert_eq!(spec.coverage(x1 as f32 - 0.5, y1 as f32 - 0.5), 1.0);
            assert_eq!(spec.coverage(x0 as f32 - 0.5, y0 as f32 + 0.5), 0.0);
            assert_eq!(spec.coverage(x1 as f32 - 0.5, y0 as f32 + 0.5), 1.0);
            assert_eq!(spec.coverage(x1 as f32 + 0.5, y1 as f32 + 0.5), 0.0);
        }
        // ② 分数坐标查询：1px AA 边缘 = 0.5 + 有符号边距（与 clip 亚像素边缘覆盖率同义），
        //    内部 1 / 外部 0（连续过渡不出现跳变）
        let s = MaskSpec::rect(rect(10, 20, 30, 40));
        assert!((s.coverage(10.25, 30.0) - 0.75).abs() < 1e-6, "左边距 0.25 → 0.75");
        assert!((s.coverage(9.75, 30.0) - 0.25).abs() < 1e-6, "左边距 -0.25 → 0.25");
        assert!((s.coverage(12.0, 30.0) - 1.0).abs() < 1e-6, "内部恒 1");
        assert!((s.coverage(7.0, 30.0) - 0.0).abs() < 1e-6, "外部恒 0");
        assert!((s.coverage(40.0, 30.0) - 0.5).abs() < 1e-6, "右边界恰好 0.5（边界值）");
        assert!(s.coverage(40.25, 30.0) < 0.5, "右边界外覆盖率 < 0.5");
    }

    /// 重建判定：只由形状 + 选区几何决定；同键（含桌面内容/帧变化——不进键）不重建。
    #[test]
    fn mask_rebuild_decision_is_geometry_only() {
        let k = mask_key_of(Some(rect(10, 10, 20, 20)), SHAPE_ELLIPSE, &[]);
        // 同几何再算一次（期间桌面内容怎么变都不进 key）→ 不重建
        let same = mask_key_of(Some(rect(10, 10, 20, 20)), SHAPE_ELLIPSE, &[]);
        assert!(!mask_needs_rebuild(Some(&k), &same));
        // 首次无缓存 → 重建
        assert!(mask_needs_rebuild(None, &k));
        // 选区移动 → 重建
        let moved = mask_key_of(Some(rect(11, 10, 20, 20)), SHAPE_ELLIPSE, &[]);
        assert!(mask_needs_rebuild(Some(&k), &moved));
        // 形状切换 → 重建
        let shape = mask_key_of(Some(rect(10, 10, 20, 20)), SHAPE_RECT, &[]);
        assert!(mask_needs_rebuild(Some(&k), &shape));
        // 自由形状点列变化 → 重建；同点列 → 不重建
        let p1 = [[0.0f32, 0.0], [10.0, 0.0], [5.0, 9.0]];
        let k1 = mask_key_of(Some(rect(0, 0, 10, 10)), SHAPE_FREE, &p1);
        let k1b = mask_key_of(Some(rect(0, 0, 10, 10)), SHAPE_FREE, &p1);
        assert!(!mask_needs_rebuild(Some(&k1), &k1b));
        let p2 = [[0.0f32, 0.0], [10.0, 0.0], [6.0, 9.0]];
        let k2 = mask_key_of(Some(rect(0, 0, 10, 10)), SHAPE_FREE, &p2);
        assert!(mask_needs_rebuild(Some(&k1), &k2));
        // 无选区 → None 键；None→None 不重建
        let none = mask_key_of(None, SHAPE_RECT, &[]);
        assert_eq!(none, MaskKey::None);
        assert!(!mask_needs_rebuild(Some(&none), &mask_key_of(None, SHAPE_RECT, &[])));
    }

    /// 保存二值透明：矩形外 RGBA 整体清零（含 RGB），内部保持原值。
    #[test]
    fn binary_alpha_zeroes_rgba_outside() {
        let s = MaskSpec::rect(rect(2, 3, 4, 5));
        let (w, h) = (10usize, 10usize);
        let mut data: Vec<half::f16> = (0..w * h * 4)
            .map(|i| half::f16::from_f32((i % 7) as f32 + 1.0))
            .collect();
        let before = data.clone();
        s.apply_binary_alpha_f16(&mut data, w, h);
        for row in 0..h {
            for col in 0..w {
                let inside = (2..6).contains(&col) && (3..8).contains(&row);
                let base = (row * w + col) * 4;
                for c in 0..4 {
                    if inside {
                        assert_eq!(data[base + c].to_bits(), before[base + c].to_bits());
                    } else {
                        assert_eq!(data[base + c].to_f32(), 0.0);
                    }
                }
            }
        }
    }

    /// S1：有符号距离与覆盖率同式（coverage == saturate(0.5 - sd)），三形状边界
    /// 相邻像素距离为 ±0.5；aabb 外矩形/椭圆仍给出距离（边框可在框外 1–2px）。
    #[test]
    fn signed_distance_sign_and_affine_match_coverage() {
        let shapes = [
            MaskSpec::rect(rect(10, 10, 20, 20)),
            MaskSpec::ellipse(rect(10, 10, 20, 20)),
            MaskSpec::free(
                rect(10, 10, 20, 20),
                vec![[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]],
            ),
        ];
        for s in &shapes {
            for y in 0..44 {
                for x in 0..44 {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let sd = s.signed_distance(px, py);
                    let cov = s.coverage(px, py);
                    let expect = (0.5 - sd).clamp(0.0, 1.0);
                    assert!(
                        (cov - expect).abs() < 1e-6,
                        "shape={} ({px},{py}) sd={sd} cov={cov} expect={expect}",
                        s.shape
                    );
                }
            }
        }
        // 矩形左边界外/内相邻像素中心距离 ±0.5
        let r = MaskSpec::rect(rect(10, 10, 20, 20));
        assert!((r.signed_distance(9.5, 20.0) - 0.5).abs() < 1e-6);
        assert!((r.signed_distance(10.5, 20.0) + 0.5).abs() < 1e-6);
        // 椭圆外侧 1px 仍为正、内侧为负
        let e = MaskSpec::ellipse(rect(10, 10, 20, 20));
        assert!(e.signed_distance(9.5, 20.0) > 0.0);
        assert!(e.signed_distance(10.5, 20.0) < 0.0);
    }

    /// S1：距离纹理光栅化——1px 框所需 |sd|≤1.4 区域与解析 signed_distance 一致
    /// （矩形/椭圆逐像素解析、自由形 EDT+边界带精修）；窗口外扩后框带像素有效。
    #[test]
    fn rasterize_sd_covers_border_band() {
        let shapes = [
            MaskSpec::rect(rect(10, 20, 30, 40)),
            MaskSpec::ellipse(rect(10, 20, 30, 40)),
            MaskSpec::free(
                rect(10, 20, 30, 40),
                vec![[10.0, 20.0], [40.0, 20.0], [40.0, 60.0], [25.0, 45.0], [10.0, 60.0]],
            ),
        ];
        let win = rect(8, 18, 34, 44); // 选区 bbox 外扩 2px
        for s in &shapes {
            let ras = s.rasterize_sd(win);
            for row in 0..win.height {
                for col in 0..win.width {
                    let px = (win.x + col) as f64 + 0.5;
                    let py = (win.y + row) as f64 + 0.5;
                    let got = ras[(row * win.width + col) as usize].to_f32();
                    let sd = s.signed_distance_f64(px, py);
                    // 1px 选区框的可见带：d<1.5（d≥1.5 时环覆盖为 0，填 ±2 与精确值等价）
                    if sd.abs() < 1.4 {
                        assert!(
                            (got - sd as f32).abs() < 1e-2,
                            "shape={} ({col},{row}) sd={sd} got={got}",
                            s.shape
                        );
                    }
                }
            }
            // bbox 外 1px 的边界带宽像素在距离纹理里必须为正（可画 1px 外框）
            let (gx, gy) = (0usize, 0usize);
            assert!(ras[gy * win.width as usize + gx].to_f32() > 0.0);
        }
        // 最终钳位：深内部固定 -2、远处固定 +2（形状外）
        let r = MaskSpec::rect(rect(10, 20, 30, 40));
        let ras = r.rasterize_sd(rect(12, 22, 20, 20));
        assert!(ras.iter().any(|v| v.to_f32() <= -2.0));
        assert!(MaskSpec::rect(rect(10, 10, 4, 4))
            .rasterize_sd(rect(0, 0, 20, 20))
            .iter()
            .any(|v| v.to_f32() > 2.0));
    }

    /// S3/D21/D25：自由形选区边框带（基础 3px）需要形状外 2.5px 的精确距离。
    /// 水平/竖直边外 1.5px、2.5px 均须与解析距离一致（旧实现只精修 ±1 行 → 水平边外
    /// 1.5/2.5px 落回 +2 哨兵，边框被裁薄/闪；改为 ±3 行 + 早退边界 4px）。
    #[test]
    fn free_sd_band_reaches_3px_border() {
        let s = MaskSpec::free(
            rect(10, 10, 20, 20),
            vec![[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]],
        );
        let win = rect(7, 7, 26, 26); // bbox 外扩 3px（与 hdr_layer MASK_PAD 同口径）
        let ras = s.rasterize_sd(win);
        for (px, py, d) in [
            (20.5_f64, 8.5_f64, 1.5_f64), // 水平边（上）外 1.5px
            (20.5, 7.5, 2.5),             // 水平边（上）外 2.5px
            (8.5, 20.5, 1.5),             // 竖直边（左）外 1.5px
            (7.5, 20.5, 2.5),             // 竖直边（左）外 2.5px
        ] {
            let row = (py - (win.y as f64 + 0.5)) as usize;
            let col = (px - (win.x as f64 + 0.5)) as usize;
            let got = ras[row * win.width as usize + col].to_f32();
            assert!(
                (got - d as f32).abs() < 1e-2,
                "free sd at ({px},{py}) 应={d}，实际 {got}"
            );
            let analytic = s.signed_distance(px as f32, py as f32);
            assert!(
                (analytic - d as f32).abs() < 1e-3,
                "free 解析距离 at ({px},{py}) 应={d}，实际 {analytic}"
            );
        }
    }

    /// D22：自由形带外哨兵要足够大，保证 shader 边框环在 bbox 内、形状外的远点
    /// 严格为 0（旧 ±2 哨兵 + 2px 线宽让整片区域 ring 非零；虚线坐标按 bbox 角度
    /// 取相位 → 从中心向外放射的绿色直线）。取顶点凹进 bbox 的 V 形多边形，
    /// 检查凹口远点：距离为哨兵值、环带为 0。
    #[test]
    fn free_sd_far_field_does_not_reach_border_ring() {
        let s = MaskSpec::free(
            rect(10, 10, 32, 32),
            vec![
                [10.0, 10.0],
                [42.0, 10.0],
                [42.0, 42.0],
                [26.0, 26.0],
                [10.0, 42.0],
            ],
        );
        let win = rect(6, 6, 40, 40); // bbox 外扩 4px（与 D25 MASK_PAD 同口径）
        let ras = s.rasterize_sd(win);
        let (px, py) = (26.5_f64, 40.5_f64); // bbox 内、凹口内（形状外约 9.9px）
        let row = (py - (win.y as f64 + 0.5)) as usize;
        let col = (px - (win.x as f64 + 0.5)) as usize;
        let got = ras[row * win.width as usize + col].to_f32();
        assert!(
            got >= 3.5,
            "自由形带外远点 ({px},{py}) 距离应 ≥3.5（超边框外沿），实际 {got}"
        );
        let ring = (got + 0.5).clamp(0.0, 1.0) * (3.0 + 0.5 - got).clamp(0.0, 1.0);
        assert_eq!(ring, 0.0, "带外远点不得落入选区边框环带（D22 放射线）");
        let analytic = s.signed_distance(px as f32, py as f32);
        assert!(
            (analytic - 9.899f32).abs() < 0.05,
            "凹口远点解析距离应≈9.9px，实际 {analytic}"
        );
    }

    /// D26：椭圆弧长坐标必须是真实弧长（ds/dt 随位置变化），不再是旧的
    /// 「角度 × bbox 外接椭圆周长 / 2π」——那会让斜边/长轴端 dash 拉伸。
    #[test]
    fn ellipse_arc_parameter_is_true_arc_length() {
        let e = EllipseArc::new((0.0, 0.0, 200.0, 100.0));
        let (cx, cy, rx, ry) = (100.0f64, 50.0f64, 100.0f64, 50.0f64);
        let arc = |t: f64| e.arc_at(cx + rx * t.cos(), cy + ry * t.sin());
        // t=0（右端，速度 = ry）附近小步进 ≈ ry·dt
        let d0 = arc(0.05) - arc(0.0);
        assert!((d0 - ry * 0.05).abs() < 0.05, "右端局部弧长应≈{d0}（ry·dt=2.5）");
        // t=π/2（下端，速度 = rx）附近小步进 ≈ rx·dt
        let d90 = arc(std::f64::consts::FRAC_PI_2)
            - arc(std::f64::consts::FRAC_PI_2 - 0.05);
        assert!((d90 - rx * 0.05).abs() < 0.1, "下端局部弧长应≈{d90}（rx·dt=5.0）");
        // 旧角度参数给等 Δt 等弧长；真实长轴端是短轴端的 ~2 倍
        assert!(d90 > d0 * 1.8, "长轴/短轴端弧长速率应有 ~2× 差：d0={d0} d90={d90}");
        // 周长与 Ramanujan 近似一致
        let ramanujan = std::f64::consts::PI
            * (3.0 * (rx + ry) - ((3.0 * rx + ry) * (rx + 3.0 * ry)).sqrt());
        let perim = e.table[ELLIPSE_ARC_STEPS];
        assert!((perim - ramanujan).abs() < 0.05, "椭圆周长 {perim} vs {ramanujan}");
    }

    /// D26：闭环弧长缩放到整圈整数个虚线周期 → 接缝相位连续（无被切短的 dash）。
    #[test]
    fn contour_arc_fit_closes_period_at_seam() {
        for (p, period) in [(484.422, 12.0), (220.0, 12.0), (63.0, 12.0), (20.0, 12.0)] {
            let scale = contour_arc_fit_scale(p, period);
            let n = (p / period).round().max(1.0);
            assert!(
                (p * scale - n * period).abs() < 1e-9,
                "P={p} period={period} scale={scale} 应整圈={} 周期",
                n * period
            );
            assert!(scale > 0.0 && scale.is_finite());
        }
        assert_eq!(contour_arc_fit_scale(220.0, 0.0), 1.0, "无虚线需求保留原始弧长");
        assert_eq!(contour_arc_fit_scale(0.0, 12.0), 1.0, "退化周长不缩放");
    }

    /// D26：光栅化集成——椭圆带内像素有弧长（右端外侧 0.5px 处 ≈ 0.25），
    /// 深内部（|sd|>带）保持 0；同时 SD 语义不变。
    #[test]
    fn rasterize_pair_arc_fills_ellipse_band() {
        let s = MaskSpec::ellipse(rect(10, 10, 200, 100));
        let win = rect(6, 6, 208, 108);
        let (_, sd, arc) = s.rasterize_pair_arc(win, 0.0);
        let at = |px: f64, py: f64| -> usize {
            let row = (py - (win.y as f64 + 0.5)) as usize;
            let col = (px - (win.x as f64 + 0.5)) as usize;
            row * win.width as usize + col
        };
        let i = at(210.5, 60.5); // 右端外侧 0.5px（像素中心）
        assert!(sd[i].to_f32() > 0.0, "右端外侧应为正距离");
        assert!(
            arc[i] > 0.0 && arc[i] < 2.0,
            "右端带内弧长应≈0.25px，实际 {}",
            arc[i]
        );
        let ic = at(110.5, 60.5); // 深内部
        assert_eq!(arc[ic], 0.0, "带外（深内部）弧长保持 0");
    }

    /// D26：自由形弧长按多边形真实边长累计（从 pts[0] 沿点列方向），
    /// 不是 bbox 角度近似；带内三边中点弧长应分别 ≈ 50.5 / 105.5 / 159.5。
    #[test]
    fn free_arc_follows_polygon_perimeter() {
        let s = MaskSpec::free(
            rect(10, 10, 100, 10),
            vec![[10.0, 10.0], [110.0, 10.0], [110.0, 20.0], [10.0, 20.0]],
        );
        let win = rect(6, 6, 108, 18);
        let (_, _, arc) = s.rasterize_pair_arc(win, 0.0);
        let at = |px: f64, py: f64| -> f32 {
            let row = (py - (win.y as f64 + 0.5)) as usize;
            let col = (px - (win.x as f64 + 0.5)) as usize;
            arc[row * win.width as usize + col]
        };
        assert!((at(60.5, 9.5) - 50.5).abs() < 0.5, "顶边中点弧长≈50.5，实际 {}", at(60.5, 9.5));
        assert!((at(110.5, 15.5) - 105.5).abs() < 0.5, "右边中点弧长≈105.5，实际 {}", at(110.5, 15.5));
        assert!((at(60.5, 20.5) - 159.5).abs() < 0.5, "底边中点弧长≈159.5，实际 {}", at(60.5, 20.5));
        assert_eq!(at(60.5, 15.5), 0.0, "深内部（带外）弧长为 0");
        // 传虚线周期时按整圈整数周期缩放（接缝相位连续）
        let (_, _, arc_fit) = s.rasterize_pair_arc(win, 12.0);
        let scale = contour_arc_fit_scale(220.0, 12.0);
        let row = (9.5 - (win.y as f64 + 0.5)) as usize;
        let col = (60.5 - (win.x as f64 + 0.5)) as usize;
        let fitted = arc_fit[row * win.width as usize + col];
        assert!(
            (fitted as f64 - 50.5 * scale).abs() < 0.5,
            "周期缩放的顶边弧长应≈{}，实际 {fitted}",
            50.5 * scale
        );
    }

    /// D26：合并计算（SD + 弧长）不得改变 S2/S1 的 SD 语义——与独立
    /// `signed_distance_f64` 在同一组点（边上/角上/内/外）逐值一致。
    #[test]
    fn free_combined_sd_matches_signed_distance() {
        let s = MaskSpec::free(
            rect(10, 10, 40, 30),
            vec![[10.0, 10.0], [50.0, 10.0], [45.0, 25.0], [30.0, 20.0], [10.0, 40.0]],
        );
        let prefix = s.free_arc_prefix();
        for (px, py) in [
            (30.5, 9.5), (40.5, 20.5), (14.5, 30.5), (30.5, 15.5),
            (50.5, 10.5), (10.5, 40.5), (25.5, 25.5), (5.5, 5.5), (60.5, 50.5),
        ] {
            let (d, a) = s.free_sd_and_arc_f64(px, py, &prefix);
            let d0 = s.signed_distance_f64(px, py);
            assert!(
                (d - d0).abs() < 1e-9 || (d == 1e9 && d0 == 1e9),
                "({px},{py}) 合并 SD={d} vs 独立 SD={d0}"
            );
            assert!(a.is_finite() && a >= 0.0, "({px},{py}) 弧长应有限非负，实际 {a}");
        }
    }

    /// S1 保持 S2 遮罩真源：一次重建（rasterize_pair）的覆盖率与独立 rasterize
    /// 逐位一致（自由形走缓存版实现，不得改变 S2 语义）。
    #[test]
    fn rasterize_pair_keeps_s2_coverage_identity() {
        let shapes = [
            MaskSpec::rect(rect(10, 20, 30, 40)),
            MaskSpec::ellipse(rect(10, 20, 30, 40)),
            MaskSpec::free(
                rect(10, 20, 30, 40),
                vec![[10.0, 20.0], [40.0, 20.0], [40.0, 60.0], [25.0, 45.0], [10.0, 60.0]],
            ),
        ];
        let win = rect(8, 18, 34, 44);
        for s in &shapes {
            let direct = s.rasterize(win);
            let (cov, sd) = s.rasterize_pair(win);
            assert_eq!(direct.len(), cov.len());
            assert_eq!(direct.len(), sd.len());
            for i in 0..direct.len() {
                assert_eq!(
                    direct[i].to_bits(),
                    cov[i].to_bits(),
                    "shape={} pixel={i}",
                    s.shape
                );
            }
        }
    }

    /// S1：成品图自由形状距离场（由 S2 形状 alpha 派生）——矩形块内负、外正，
    /// 贴纹理边界的形状外侧距离仍正确（1px padding 源）。
    #[test]
    fn signed_distance_field_from_alpha_matches_rect() {
        let (w, h) = (10usize, 8usize);
        let mut inside = vec![false; w * h];
        for y in 2..6 {
            for x in 3..8 {
                inside[y * w + x] = true;
            }
        }
        let sd = signed_distance_field(&inside, w, h);
        assert_eq!(sd.len(), w * h);
        // 内部中心为负，外部远处为正
        assert!(sd[4 * w + 5] < 0.0);
        assert!(sd[0] > 0.0);
        // 与矩形解析距离同口径：形状外紧邻像素 = +0.5、形状内紧邻像素 = -0.5
        assert!((sd[4 * w + 2] - 0.5).abs() < 1e-4);
        assert!((sd[4 * w + 3] + 0.5).abs() < 1e-4);
        // 贴边形状（内部顶到 x=0）：边界外像素（图像外）仍能得到正向外侧距离
        let mut edge = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                edge[y * w + x] = true;
            }
        }
        let sd2 = signed_distance_field(&edge, w, h);
        assert!(sd2[4 * w] < 0.0, "贴边界形状内部仍为负（外环 padding）");
        assert!(sd2.iter().all(|&v| v <= 0.0));
    }

    /// D35：带内并行光栅化的 SD 与解析距离在边框可见带逐像素等价——shader 的
    /// ring 在基础 3px 与悬停 4px 两档下都不得有差异；带外 ±32 哨兵同样给出
    /// ring=0（与旧整 bbox 精确值视觉等价）。矩形不再产出弧长表，椭圆/自由形仍有。
    #[test]
    fn rasterize_sd_band_ring_matches_analytic_for_base_and_hover() {
        let shapes = [
            MaskSpec::rect(rect(10, 20, 30, 40)),
            MaskSpec::ellipse(rect(10, 20, 30, 40)),
            MaskSpec::free(
                rect(10, 20, 30, 40),
                vec![[10.0, 20.0], [40.0, 20.0], [40.0, 60.0], [25.0, 45.0], [10.0, 60.0]],
            ),
        ];
        let win = rect(6, 16, 38, 48); // bbox 外扩 4px（与 hdr_layer MASK_PAD 同口径）
        let ring = |d: f64, hw: f64| -> f64 {
            (d + 0.5).clamp(0.0, 1.0) * (hw + 0.5 - d).clamp(0.0, 1.0)
        };
        for s in &shapes {
            let w = win.width as usize;
            let h = win.height as usize;
            let (cov, sd, arc) = s.rasterize_pair_arc(win, 12.0);
            assert_eq!(cov.len(), w * h);
            assert_eq!(sd.len(), w * h);
            if s.shape == SHAPE_RECT {
                assert!(arc.is_empty(), "矩形不使用弧长纹理（D35 按需省略）");
            } else {
                assert_eq!(arc.len(), w * h, "椭圆/自由形仍需弧长表");
            }
            // 自由形不参与悬停（S3 只给矩形/椭圆 4px 带）。
            let hws: &[f64] = if s.shape == SHAPE_FREE {
                &[3.0]
            } else {
                &[3.0, 4.0]
            };
            for row in 0..h {
                for col in 0..w {
                    let px = (win.x + col as i32) as f64 + 0.5;
                    let py = (win.y + row as i32) as f64 + 0.5;
                    let got = sd[row * w + col].to_f32() as f64;
                    let want = s.signed_distance_f64(px, py);
                    for &hw in hws {
                        let a = ring(got, hw);
                        let b = ring(want, hw);
                        assert!(
                            (a - b).abs() < 2e-2,
                            "shape={} ({col},{row}) hw={hw} sd_got={got} sd_want={want} ring_got={a} ring_want={b}",
                            s.shape
                        );
                    }
                }
            }
        }
    }

    /// D35：自由形候选边版本与全量遍历在同一组点上逐值一致（距离与弧长、同一
    /// tie 规则）；按行筛候选不改变 SD/弧长语义。
    #[test]
    fn free_candidate_sd_arc_matches_full_traversal() {
        let pts: Vec<[f32; 2]> = (0..64)
            .map(|k| {
                let a = k as f32 * std::f32::consts::TAU / 64.0;
                let r = 120.0 + 18.0 * (3.0 * a).sin();
                [300.0 + a.cos() * r, 250.0 + a.sin() * r * 0.7]
            })
            .collect();
        let s = MaskSpec::free(rect(150, 145, 300, 210), pts);
        let prefix = s.free_arc_prefix();
        let all: Vec<usize> = (0..s.pts.len()).collect();
        let mut checked = 0;
        for y in 0..24 {
            for x in 0..24 {
                let px = 140.0 + x as f64 * 12.9 + 0.37;
                let py = 130.0 + y as f64 * 11.3 + 0.41;
                let (d0, a0) = s.free_sd_and_arc_f64(px, py, &prefix);
                if d0.abs() > 1e8 {
                    continue; // bbox±4 外：两版都返回哨兵 1e9
                }
                let inside = s.signed_distance_f64(px, py) < 0.0;
                let (d1, a1) = s.free_sd_and_arc_candidates(px, py, &all, &prefix, inside);
                assert!(
                    (d0 - d1).abs() < 1e-9,
                    "({px:.2},{py:.2}) SD full={d0} cand={d1}"
                );
                assert!(
                    (a0 - a1).abs() < 1e-9,
                    "({px:.2},{py:.2}) arc full={a0} cand={a1}"
                );
                checked += 1;
            }
        }
        assert!(checked > 100, "采样点应覆盖候选带内外（checked={checked}）");
    }

    // ===== D41：region 形状（可见区域多矩形并集）=====

    #[test]
    fn region_coverage_is_binary_union_of_rects() {
        let rects = vec![rect(10, 10, 20, 20), rect(30, 10, 10, 30), rect(5, 40, 10, 5)];
        let bbox = rect(5, 10, 35, 35);
        let s = MaskSpec::region(bbox, rects.clone());
        let win = rect(0, 0, 50, 50);
        let ras = s.rasterize(win);
        let w = win.width as usize;
        for y in 0..win.height {
            for x in 0..win.width {
                let (px, py) = (win.x + x, win.y + y);
                let inside = rects.iter().any(|r| {
                    px >= r.x && px < r.x + r.width && py >= r.y && py < r.y + r.height
                });
                let got = ras[y as usize * w + x as usize].to_f32();
                assert_eq!(got, if inside { 1.0 } else { 0.0 }, "({px},{py})");
            }
        }
        // 行区间有序合并（不重叠）
        let spans = s.row_spans(20.5, 0, 50);
        assert_eq!(spans, vec![(10, 40)]);
    }

    #[test]
    fn region_key_changes_with_rect_list() {
        let a = rect(0, 0, 10, 10);
        let b = rect(20, 0, 10, 10);
        let k1 = mask_key_of_region(&[a, b], None);
        let k2 = mask_key_of_region(&[a, b], None);
        assert!(!mask_needs_rebuild(Some(&k1), &k2));
        let k3 = mask_key_of_region(&[rect(0, 0, 10, 10), rect(21, 0, 9, 10)], None);
        assert!(mask_needs_rebuild(Some(&k1), &k3), "矩形列表变化必须重建");
        assert_ne!(k1, k3);
        // D43：圆角半径/目标框变化也必须重建（即使矩形列表相同）。
        let rf8 = RoundFrame { rect: rect(0, 0, 30, 10), radius: 8 };
        let rf16 = RoundFrame { rect: rect(0, 0, 30, 10), radius: 16 };
        let k4 = mask_key_of_region(&[a, b], Some(rf8));
        let k5 = mask_key_of_region(&[a, b], Some(rf8));
        let k6 = mask_key_of_region(&[a, b], Some(rf16));
        assert!(!mask_needs_rebuild(Some(&k4), &k5));
        assert!(mask_needs_rebuild(Some(&k4), &k6), "圆角半径变化必须重建");
        assert!(mask_needs_rebuild(Some(&k1), &k4), "直角→圆角必须重建");
    }

    #[test]
    fn region_row_spans_multi_block_and_empty_row() {
        let s = MaskSpec::region(
            rect(0, 0, 100, 100),
            vec![rect(10, 10, 20, 20), rect(60, 10, 20, 20)],
        );
        assert_eq!(s.row_spans(10.5, 0, 100), vec![(10, 30), (60, 80)]);
        assert!(s.row_spans(50.5, 0, 100).is_empty());
        assert_eq!(s.row_spans(10.5, 0, 25), vec![(10, 25)]);
    }

    // ===== D43：region 圆角（圆角外角不覆盖）=====

    #[test]
    fn region_rounded_clips_corners_and_matches_pixel_test() {
        use crate::core::sys::occlusion::rounded_contains;
        // 目标完整窗 (10,10) 40×30，物理圆角 8；可见矩形并集先按遮挡切掉中间一块。
        let frame = rect(10, 10, 40, 30);
        let visible = vec![rect(10, 10, 40, 10), rect(10, 25, 40, 15)];
        let bbox = rect(10, 10, 40, 30);
        let s = MaskSpec::region_with_round(
            bbox,
            visible.clone(),
            Some(RoundFrame { rect: frame, radius: 8 }),
        );
        let win = rect(0, 0, 60, 50);
        let ras = s.rasterize(win);
        let w = win.width as usize;
        for y in 0..win.height {
            for x in 0..win.width {
                let (cx, cy) = (win.x + x, win.y + y);
                let (px, py) = (cx as f64 + 0.5, cy as f64 + 0.5);
                let in_visible = visible.iter().any(|r| {
                    px >= r.x as f64
                        && px < (r.x + r.width) as f64
                        && py >= r.y as f64
                        && py < (r.y + r.height) as f64
                });
                let want = in_visible && rounded_contains(frame, 8, px, py);
                let got = ras[y as usize * w + x as usize].to_f32();
                assert_eq!(got, if want { 1.0 } else { 0.0 }, "({cx},{cy})");
            }
        }
        // 四角最外像素不亮；直边中点与内部亮。
        assert_eq!(s.coverage(10.5, 10.5), 0.0);
        assert_eq!(s.coverage(49.5, 10.5), 0.0);
        assert_eq!(s.coverage(10.5, 39.5), 0.0);
        assert_eq!(s.coverage(49.5, 39.5), 0.0);
        assert_eq!(s.coverage(30.5, 10.5), 1.0);
        assert_eq!(s.coverage(30.5, 30.5), 1.0);
        // 圆角关 → 与矩形并集一致（角像素亮）。
        let sq = MaskSpec::region(bbox, visible.clone());
        assert_eq!(sq.coverage(10.5, 10.5), 1.0);
        // 行区间随圆角收缩：y=10.5（顶角带）不是从 x=10 整行开始。
        let spans = s.row_spans(10.5, 0, 60);
        assert_eq!(spans.len(), 1);
        assert!(spans[0].0 > 10, "顶角行应扣掉圆角外角: {spans:?}");
        // 远离圆角的行恢复整行宽。
        assert_eq!(s.row_spans(15.5, 0, 60), vec![(10, 50)]);
    }

}
