//! D41：窗口模式 hover 的遮挡判定与可见区域——**纯函数**（零 Win32 调用，可单测）。
//!
//! 判据对齐浏览器引擎的窗口遮挡追踪器（业界权威参考）：
//! - Firefox `widget/windows/WinWindowOcclusionTracker.cpp::IsWindowVisibleAndFullyOpaque`
//! - Chromium `ui/aura/native_window_occlusion_tracker_win.cc` +
//!   `ui/gfx/win/hwnd_util.cc::IsWindowVisibleAndFullyOpaque`
//!
//! 即：按 Z 序枚举顶层窗口，只有「可见且完全不透明」的更高 Z 序窗口才构成遮挡；
//! 不确定（半透明/浮层/复杂区域/UpdateLayeredWindow 等）一律视为透明、不参与遮挡。
//! D42 修正：不照搬 Firefox 的「WS_POPUP（非任务栏）→ 透明」规则。Qt 等自绘无边框
//! 主窗口（微信等）以 WS_POPUP 作为正常顶层主窗口，真实瞬态浮层已由
//! WS_EX_TOOLWINDOW / WS_EX_TRANSPARENT / layered 透明 / cloaked / 复杂区域等过滤。
//!
//! 可见区域 = 目标完整矩形 ∩ union(显示器物理矩形) − union(遮挡矩形)，
//! 输出互不重叠的矩形并集（可多块/带洞）。整数像素、闭开区间 [x,x+w)×[y,y+h)，
//! 与 `core::mask` 的像素中心口径一致。
//!
//! D43：追加「窗口圆角」纯函数——DWM 圆角偏好（attr 33）→ 逻辑/物理半径，
//! 以及圆角矩形包含/行区间判定（供 `core::mask` 的 region 覆盖扣掉圆角外角）。
//! 圆角只影响可见部分的形状；**遮挡减法本身仍按矩形**（不改变 D41/D42 语义）。

use crate::core::types::Rect;

// ====================== D43：窗口圆角（DWM 偏好 → 半径 → 圆角区域） ======================

/// `DWMWA_WINDOW_CORNER_PREFERENCE`（33）/ `DWM_WINDOW_CORNER_PREFERENCE` 值
/// （dwmapi.h；windows crate 同值）。
pub const CORNER_PREF_DEFAULT: i32 = 0;
pub const CORNER_PREF_DONOTROUND: i32 = 1;
pub const CORNER_PREF_ROUND: i32 = 2;
pub const CORNER_PREF_ROUNDSMALL: i32 = 3;
/// Win11 顶层普通窗口默认圆角（逻辑 px）。官方：最大化/贴靠/全屏/VM/AVD/WDAG 不圆角。
pub const CORNER_RADIUS_DEFAULT_LOGICAL: f32 = 8.0;
/// 菜单等小圆角（`DWMWCP_ROUNDSMALL`，逻辑 px）。
pub const CORNER_RADIUS_SMALL_LOGICAL: f32 = 4.0;

/// D43：由 DWM 圆角偏好 + 窗口状态推导**逻辑**圆角半径。
///
/// - `DEFAULT`：系统决定 → 普通顶层窗 8；最大化/贴靠/全屏 → 0；
/// - `ROUND`：8（"if appropriate"：最大化/贴靠/全屏同样不圆角）；
/// - `ROUNDSMALL`：4（同上门控）；
/// - `DONOTROUND` / 未知值（含旧系统查询失败按不圆角传入）：0。
pub fn corner_radius_logical(pref: i32, maximized: bool, arranged: bool, fullscreen: bool) -> f32 {
    if maximized || arranged || fullscreen {
        return 0.0;
    }
    match pref {
        CORNER_PREF_ROUND => CORNER_RADIUS_DEFAULT_LOGICAL,
        CORNER_PREF_ROUNDSMALL => CORNER_RADIUS_SMALL_LOGICAL,
        CORNER_PREF_DEFAULT => CORNER_RADIUS_DEFAULT_LOGICAL,
        _ => 0.0,
    }
}

/// D43：逻辑半径 × 窗口所在屏 scale → 物理像素半径（四舍五入；非法 scale 按 1）。
pub fn corner_radius_physical(
    pref: i32,
    maximized: bool,
    arranged: bool,
    fullscreen: bool,
    scale: f64,
) -> i32 {
    let logical = corner_radius_logical(pref, maximized, arranged, fullscreen);
    if logical <= 0.0 {
        return 0;
    }
    let k = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (logical as f64 * k).round().max(0.0) as i32
}

/// 圆角半径钳制到窗口半宽/半高（与 PSMain `RoundBoxSdf` 的 rr 钳制同口径）。
pub fn clamped_corner_radius(rc: Rect, radius: i32) -> f64 {
    if rc.width <= 0 || rc.height <= 0 {
        return 0.0;
    }
    (radius.max(0) as f64)
        .min(rc.width as f64 * 0.5)
        .min(rc.height as f64 * 0.5)
}

/// D43：圆角矩形包含判定（像素中心 px,py；直角矩形闭开 [x0,x1)×[y0,y1)，圆角=角区
/// 距角圆心 ≤ r）。`radius<=0` 退化直角。用于 region 覆盖率扣掉圆角外角。
pub fn rounded_contains(rc: Rect, radius: i32, px: f64, py: f64) -> bool {
    if rc.width <= 0 || rc.height <= 0 {
        return false;
    }
    let x0 = rc.x as f64;
    let y0 = rc.y as f64;
    let x1 = (rc.x + rc.width) as f64;
    let y1 = (rc.y + rc.height) as f64;
    if px < x0 || px >= x1 || py < y0 || py >= y1 {
        return false;
    }
    let r = clamped_corner_radius(rc, radius);
    if r <= 0.0 {
        return true;
    }
    // 直边带（非角区）恒在形状内。
    if (px >= x0 + r && px <= x1 - r) || (py >= y0 + r && py <= y1 - r) {
        return true;
    }
    let cx = if px < x0 + r { x0 + r } else { x1 - r };
    let cy = if py < y0 + r { y0 + r } else { y1 - r };
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r
}

/// D43：圆角矩形在行中心 `py` 的列范围 `[x0, x1]`（闭区间；像素中心口径，供
/// `MaskSpec::row_spans` 与 `rounded_contains` 完全一致）。`None` = 该行不在矩形内。
pub fn rounded_row_span(rc: Rect, radius: i32, py: f64) -> Option<(f64, f64)> {
    if rc.width <= 0 || rc.height <= 0 {
        return None;
    }
    let x0 = rc.x as f64;
    let x1 = (rc.x + rc.width) as f64;
    let y0 = rc.y as f64;
    let y1 = (rc.y + rc.height) as f64;
    if py < y0 || py >= y1 {
        return None;
    }
    let r = clamped_corner_radius(rc, radius);
    if r <= 0.0 {
        return Some((x0, x1));
    }
    let dy = if py < y0 + r {
        (y0 + r) - py
    } else if py > y1 - r {
        py - (y1 - r)
    } else {
        0.0
    };
    let half = (r * r - dy * dy).max(0.0).sqrt();
    Some((x0 + r - half, x1 - r + half))
}

/// `GetLayeredWindowAttributes` flags 位（Win32 `LWA_COLORKEY` / `LWA_ALPHA`）。
pub const LWA_COLORKEY_BIT: u32 = 0x0000_0001;
pub const LWA_ALPHA_BIT: u32 = 0x0000_0002;

/// 可见区域矩形数上限：超过则不亮（保守回退，绝不误亮被遮挡区）。
pub const MAX_REGION_RECTS: usize = 128;

/// 顶层窗口的遮挡属性快照（由 Win32 采集层填充；纯函数只看这些字段）。
#[derive(Clone, Debug)]
pub struct OccluderProps {
    /// `IsWindowVisible`
    pub visible: bool,
    /// `IsIconic`（最小化）
    pub iconic: bool,
    /// `GWL_EXSTYLE & WS_EX_TRANSPARENT`
    pub ex_transparent: bool,
    /// `GWL_EXSTYLE & WS_EX_TOOLWINDOW`
    pub ex_toolwindow: bool,
    /// `GWL_EXSTYLE & WS_EX_LAYERED`
    pub ex_layered: bool,
    /// class == `Shell_TrayWnd`（任务栏例外）
    pub class_is_taskbar: bool,
    /// `GetLayeredWindowAttributes` 成功（UpdateLayeredWindow 窗会失败 → 视为透明）
    pub layered_attr_ok: bool,
    /// `GetLayeredWindowAttributes` 的 flags（LWA_ALPHA / LWA_COLORKEY）
    pub layered_flags: u32,
    /// `GetLayeredWindowAttributes` 的 alpha
    pub layered_alpha: u8,
    /// `GetWindowRgn` == COMPLEXREGION
    pub region_complex: bool,
    /// `DWMWA_CLOAKED != 0`
    pub cloaked: bool,
    /// 窗口矩形为空
    pub rect_empty: bool,
}

impl OccluderProps {
    /// 测试/调用方便捷默认：可见、非最小化、无特殊样式、无区域/遮挡。
    pub fn opaque_default() -> Self {
        Self {
            visible: true,
            iconic: false,
            ex_transparent: false,
            ex_toolwindow: false,
            ex_layered: false,
            class_is_taskbar: false,
            layered_attr_ok: true,
            layered_flags: 0,
            layered_alpha: 255,
            region_complex: false,
            cloaked: false,
            rect_empty: false,
        }
    }
}

/// 「可见且完全不透明」→ 该窗口矩形构成遮挡。逐条对齐 Firefox 实现：
/// 1. 不可见/最小化 → 否
/// 2. WS_EX_TRANSPARENT → 否
/// 3. WS_EX_TOOLWINDOW（任务栏除外）→ 否（浮动辅助窗矩形可能大于可见内容）
/// 4. WS_EX_LAYERED：GetLayeredWindowAttributes 必须成功；LWA_ALPHA 时 alpha 必须 255；
///    带 LWA_COLORKEY → 否
/// 5. GetWindowRgn 为 COMPLEXREGION → 否
/// 6. DWMWA_CLOAKED → 否
/// 7. 空矩形 → 否
///
/// 不按 WS_POPUP 排除：Qt 自绘无边框主窗口（微信）用 WS_POPUP 作正常主窗口（D42）。
pub fn is_fully_opaque(p: &OccluderProps) -> bool {
    if !p.visible || p.iconic {
        return false;
    }
    if p.ex_transparent {
        return false;
    }
    if p.ex_toolwindow && !p.class_is_taskbar {
        return false;
    }
    if p.ex_layered {
        if !p.layered_attr_ok {
            return false;
        }
        if p.layered_flags & LWA_ALPHA_BIT != 0 && p.layered_alpha < 255 {
            return false;
        }
        if p.layered_flags & LWA_COLORKEY_BIT != 0 {
            return false;
        }
    }
    if p.region_complex {
        return false;
    }
    if p.cloaked {
        return false;
    }
    if p.rect_empty {
        return false;
    }
    true
}

fn positive(r: Rect) -> Option<Rect> {
    (r.width > 0 && r.height > 0).then_some(r)
}

/// 两矩形交集（空返回 None）。
pub fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.x.saturating_add(a.width).min(b.x.saturating_add(b.width));
    let y1 = a.y.saturating_add(a.height).min(b.y.saturating_add(b.height));
    (x1 > x0 && y1 > y0).then_some(Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

fn covers(outer: Rect, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
    outer.x <= x0
        && outer.y <= y0
        && outer.x.saturating_add(outer.width) >= x1
        && outer.y.saturating_add(outer.height) >= y1
}

/// 最大化窗口的遮挡矩形钳到所属显示器工作区（Firefox 同式）：
/// 最大化窗口的边框可能超出屏幕可见范围，会错误盖住下层全屏窗；钳到 rcWork 后
/// 与全屏窗的可见范围一致。非最大化原样返回。
pub fn maximized_occluder_rect(rect: Rect, work: Rect, maximized: bool) -> Rect {
    let Some(mut r) = positive(rect) else {
        return rect;
    };
    let Some(w) = positive(work) else {
        return rect;
    };
    if !maximized {
        return rect;
    }
    r.width = r.width.min(w.width);
    if r.x < w.x {
        r.x = w.x;
    } else {
        r.x = w.x.saturating_add(w.width).min(r.x.saturating_add(r.width)) - r.width;
    }
    r.height = r.height.min(w.height);
    if r.y < w.y {
        r.y = w.y;
    } else {
        r.y = w.y.saturating_add(w.height).min(r.y.saturating_add(r.height)) - r.height;
    }
    r
}

/// 可见区域 = target ∩ union(monitors) − union(occluders)，输出互不重叠的矩形并集。
///
/// 算法：坐标压缩（target/屏/遮挡边界）→ 网格单元判定（在某屏内且未被任何遮挡覆盖）
/// → 行内合并区间 → 相邻行同区间纵向合并 → 稳定排序。每块矩形都是精确的可见像素
/// 区域（整数对齐，无 AA/近似）。`occluders` 只需传「可见且完全不透明」窗口矩形。
/// 目标空/无屏交集/矩形数超上限 → 空（不亮）。
pub fn visible_region(target: Rect, monitors: &[Rect], occluders: &[Rect]) -> Vec<Rect> {
    let Some(t) = positive(target) else {
        return Vec::new();
    };
    let t_x1 = t.x.saturating_add(t.width);
    let t_y1 = t.y.saturating_add(t.height);
    // 屏与遮挡先裁到目标矩形内（坐标压缩只关心目标范围内边界）。
    let mons: Vec<Rect> = monitors.iter().filter_map(|m| intersect(t, *m)).collect();
    if mons.is_empty() {
        return Vec::new();
    }
    let occ: Vec<Rect> = occluders.iter().filter_map(|o| intersect(t, *o)).collect();

    let mut xs: Vec<i32> = Vec::with_capacity(2 + (mons.len() + occ.len()) * 2);
    let mut ys: Vec<i32> = Vec::with_capacity(2 + (mons.len() + occ.len()) * 2);
    xs.push(t.x);
    xs.push(t_x1);
    ys.push(t.y);
    ys.push(t_y1);
    for r in mons.iter().chain(occ.iter()) {
        xs.push(r.x);
        xs.push(r.x.saturating_add(r.width));
        ys.push(r.y);
        ys.push(r.y.saturating_add(r.height));
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    let nx = xs.len().saturating_sub(1);
    let ny = ys.len().saturating_sub(1);
    if nx == 0 || ny == 0 {
        return Vec::new();
    }

    // 单元可见判定（边界全部来自矩形边 → 单元要么整块在屏幕内/遮挡内，要么整块在外）。
    let mut vis = vec![false; nx * ny];
    for j in 0..ny {
        let (y0, y1) = (ys[j], ys[j + 1]);
        for i in 0..nx {
            let (x0, x1) = (xs[i], xs[i + 1]);
            let in_screen = mons.iter().any(|m| covers(*m, x0, y0, x1, y1));
            if !in_screen {
                continue;
            }
            let covered = occ.iter().any(|o| covers(*o, x0, y0, x1, y1));
            vis[j * nx + i] = !covered;
        }
    }

    // 行内合并 + 相邻行纵向合并。
    let mut rects: Vec<Rect> = Vec::new();
    let mut active: Vec<(i32, i32, usize)> = Vec::new();
    for j in 0..ny {
        let (y0, y1) = (ys[j], ys[j + 1]);
        let mut runs: Vec<(i32, i32)> = Vec::new();
        let mut i = 0;
        while i < nx {
            if vis[j * nx + i] {
                let x0 = xs[i];
                let mut k = i + 1;
                while k < nx && vis[j * nx + k] {
                    k += 1;
                }
                runs.push((x0, xs[k]));
                i = k;
            } else {
                i += 1;
            }
        }
        let mut next_active: Vec<(i32, i32, usize)> = Vec::new();
        for (rx0, rx1) in runs {
            if let Some(pos) = active
                .iter()
                .position(|(ax0, ax1, _)| *ax0 == rx0 && *ax1 == rx1)
            {
                let idx = active[pos].2;
                rects[idx].height = rects[idx].height.saturating_add(y1 - y0);
                next_active.push((rx0, rx1, idx));
            } else {
                let idx = rects.len();
                rects.push(Rect {
                    x: rx0,
                    y: y0,
                    width: rx1 - rx0,
                    height: y1 - y0,
                });
                next_active.push((rx0, rx1, idx));
            }
        }
        active = next_active;
    }
    rects.sort_by_key(|r| (r.y, r.x, r.width, r.height));
    if rects.len() > MAX_REGION_RECTS {
        return Vec::new();
    }
    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    fn area(rs: &[Rect]) -> i64 {
        rs.iter().map(|q| q.width as i64 * q.height as i64).sum()
    }

    /// 逐像素校验输出矩形并集 == 期望（目标内 ∧ 屏内 ∧ 不在任何遮挡内）。
    fn assert_exact(target: Rect, monitors: &[Rect], occluders: &[Rect], got: &[Rect]) {
        // 输出内部互不重叠
        for i in 0..got.len() {
            for j in (i + 1)..got.len() {
                assert!(intersect(got[i], got[j]).is_none(), "输出矩形重叠: {:?} {:?}", got[i], got[j]);
            }
        }
        // 每个输出矩形都在目标内且不碰遮挡；屏内性由下方逐像素校验（合并矩形可跨
        // 多屏并集中缝——并集内即合法，不要求落在单一显示器矩形内）
        for q in got {
            assert!(intersect(*q, target).map(|x| x == *q).unwrap_or(false), "越出目标: {q:?}");
            assert!(occluders.iter().all(|o| intersect(*q, *o).is_none()), "覆盖遮挡: {q:?}");
        }
        let inside = |q: &Rect, x: i32, y: i32| {
            x >= q.x && x < q.x + q.width && y >= q.y && y < q.y + q.height
        };
        let x0 = target.x.min(monitors.iter().map(|m| m.x).min().unwrap_or(target.x));
        let y0 = target.y.min(monitors.iter().map(|m| m.y).min().unwrap_or(target.y));
        let x1 = (target.x + target.width).max(monitors.iter().map(|m| m.x + m.width).max().unwrap_or(0));
        let y1 = (target.y + target.height).max(monitors.iter().map(|m| m.y + m.height).max().unwrap_or(0));
        for y in y0..y1 {
            for x in x0..x1 {
                let want = inside(&target, x, y)
                    && monitors.iter().any(|m| inside(m, x, y))
                    && occluders.iter().all(|o| !inside(o, x, y));
                let got_px = got.iter().any(|q| inside(q, x, y));
                assert_eq!(want, got_px, "像素 ({x},{y}) 可见性不符");
            }
        }
    }

    #[test]
    fn no_occlusion_is_whole_window() {
        let target = r(10, 20, 100, 60);
        let got = visible_region(target, &[r(0, 0, 2880, 1800)], &[]);
        assert_eq!(got, vec![target]);
    }

    #[test]
    fn single_occluder_cuts_vertical_strip() {
        let target = r(10, 20, 100, 60);
        let occ = r(40, 0, 30, 200);
        let got = visible_region(target, &[r(0, 0, 2880, 1800)], &[occ]);
        assert_eq!(got, vec![r(10, 20, 30, 60), r(70, 20, 40, 60)]);
        assert_exact(target, &[r(0, 0, 2880, 1800)], &[occ], &got);
    }

    #[test]
    fn multiple_occluders_multi_block() {
        let target = r(0, 0, 100, 100);
        let o1 = r(20, 20, 30, 30);
        let o2 = r(60, 40, 20, 40);
        let mons = [r(0, 0, 100, 100)];
        let got = visible_region(target, &mons, &[o1, o2]);
        assert_exact(target, &mons, &[o1, o2], &got);
        assert!(got.len() >= 3, "多遮挡应拆成多块: {got:?}");
        assert_eq!(area(&got), 10000 - 900 - 800);
    }

    #[test]
    fn partially_offscreen_clipped_to_monitor_union() {
        // 双屏现场：主屏 2880×1800@(0,0)，TV 1920×1080@(487,-1080)；L 形并集。
        let mons = [r(0, 0, 2880, 1800), r(487, -1080, 1920, 1080)];
        // 窗口横跨上/下两屏，但左侧 x<487、y<0 区域不在任何屏内。
        let target = r(250, -300, 700, 500);
        let got = visible_region(target, &mons, &[]);
        assert_exact(target, &mons, &[], &got);
        // 屏内面积 = 主屏部分 (250..950)×(0..200) + TV 部分 (487..950)×(-300..0)
        let expect = 700 * 200 + (950 - 487) * 300;
        assert_eq!(area(&got), expect);
    }

    #[test]
    fn empty_desktop_or_offscreen_yields_nothing() {
        let target = r(0, 0, 100, 100);
        // 无显示器（空桌面/无屏）
        assert!(visible_region(target, &[], &[]).is_empty());
        // 目标完全在屏外
        assert!(visible_region(r(3000, 0, 100, 100), &[r(0, 0, 2880, 1800)], &[]).is_empty());
        // 空矩形目标
        assert!(visible_region(r(0, 0, 0, 100), &[r(0, 0, 2880, 1800)], &[]).is_empty());
    }

    #[test]
    fn occluder_fully_covering_yields_nothing() {
        let target = r(10, 10, 50, 50);
        let got = visible_region(target, &[r(0, 0, 100, 100)], &[r(0, 0, 100, 100)]);
        assert!(got.is_empty());
    }

    #[test]
    fn occluder_outside_target_is_ignored() {
        let target = r(10, 10, 50, 50);
        let got = visible_region(target, &[r(0, 0, 200, 200)], &[r(80, 80, 30, 30)]);
        assert_eq!(got, vec![target]);
    }

    #[test]
    fn window_across_two_screens_with_occluder_on_one() {
        // 现场双屏：跨屏窗口 (810,-260) 680×510，主屏遮挡只盖下半屏部分。
        let mons = [r(0, 0, 2880, 1800), r(487, -1080, 1920, 1080)];
        let target = r(810, -260, 680, 510);
        let occ = r(1200, 0, 100, 100);
        let got = visible_region(target, &mons, &[occ]);
        assert_exact(target, &mons, &[occ], &got);
    }

    #[test]
    fn region_is_deterministic() {
        let mons = [r(0, 0, 200, 100)];
        let occ = [r(50, 20, 20, 20)];
        let a = visible_region(r(10, 10, 120, 60), &mons, &occ);
        let b = visible_region(r(10, 10, 120, 60), &mons, &occ);
        assert_eq!(a, b);
    }

    #[test]
    fn random_rectangles_exact_and_disjoint() {
        // 确定性 LCG 生成器：多组合随机目标/屏/遮挡，逐像素对照。
        let mut seed = 0x1234_5678u64;
        let mut next = |n: i32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((seed >> 33) as i32).rem_euclid(n)
        };
        for _ in 0..200 {
            let target = r(next(20), next(20), 1 + next(20), 1 + next(20));
            let m1 = r(next(10), next(10), 10 + next(20), 10 + next(20));
            let m2 = r(next(10), next(10), 10 + next(20), 10 + next(20));
            let mons = [m1, m2];
            let mut occ = Vec::new();
            for _ in 0..next(4) {
                occ.push(r(next(25), next(25), 1 + next(12), 1 + next(12)));
            }
            let got = visible_region(target, &mons, &occ);
            assert_exact(target, &mons, &occ, &got);
        }
    }

    #[test]
    fn maximized_occluder_clamped_to_work_area() {
        // 最大化窗口的不可见边框越出工作区（Firefox 同式钳制）。
        let work = r(0, 0, 2880, 1704);
        let rect = r(-8, -8, 2896, 1720);
        let clamped = maximized_occluder_rect(rect, work, true);
        assert_eq!(clamped, work);
        // 非最大化不动
        assert_eq!(maximized_occluder_rect(rect, work, false), rect);
    }

    #[test]
    fn fullscreen_window_occludes_maximized_below() {
        // 最大化窗口边界越屏 → 钳到工作区；全屏窗(整屏)应把它完全遮挡。
        let mons = [r(0, 0, 2880, 1800)];
        let work = r(0, 0, 2880, 1704);
        let max_target = r(-8, -8, 2896, 1720);
        let max_occ = maximized_occluder_rect(max_target, work, true);
        let fullscreen = r(0, 0, 2880, 1800);
        let got = visible_region(max_target, &mons, &[max_occ, fullscreen]);
        assert!(got.is_empty());
    }

    #[test]
    fn props_predicate_follows_browser_rules() {
        // 基础：可见非最小化普通窗口 → 遮挡
        assert!(is_fully_opaque(&OccluderProps::opaque_default()));
        // 不可见
        assert!(!is_fully_opaque(&OccluderProps { visible: false, ..OccluderProps::opaque_default() }));
        // 最小化
        assert!(!is_fully_opaque(&OccluderProps { iconic: true, ..OccluderProps::opaque_default() }));
        // 穿透
        assert!(!is_fully_opaque(&OccluderProps { ex_transparent: true, ..OccluderProps::opaque_default() }));
        // 工具窗（非任务栏）
        assert!(!is_fully_opaque(&OccluderProps { ex_toolwindow: true, ..OccluderProps::opaque_default() }));
        // 任务栏例外：工具窗规则不适用
        let taskbar = OccluderProps {
            ex_toolwindow: true,
            ..OccluderProps::opaque_default()
        };
        let taskbar = OccluderProps { class_is_taskbar: true, ..taskbar };
        assert!(is_fully_opaque(&taskbar));
        // 分层窗：alpha=255 无 colorkey → 遮挡
        let layered = OccluderProps {
            ex_layered: true,
            layered_flags: LWA_ALPHA_BIT,
            layered_alpha: 255,
            ..OccluderProps::opaque_default()
        };
        assert!(is_fully_opaque(&layered));
        // 分层窗：alpha<255 → 透明
        assert!(!is_fully_opaque(&OccluderProps { layered_alpha: 128, ..layered.clone() }));
        // 分层窗：带 colorkey → 透明
        assert!(!is_fully_opaque(&OccluderProps {
            layered_flags: LWA_ALPHA_BIT | LWA_COLORKEY_BIT,
            ..layered.clone()
        }));
        // 分层窗：UpdateLayeredWindow（GetLayeredWindowAttributes 失败）→ 透明
        assert!(!is_fully_opaque(&OccluderProps { layered_attr_ok: false, ..layered.clone() }));
        // 复杂区域 → 透明
        assert!(!is_fully_opaque(&OccluderProps { region_complex: true, ..OccluderProps::opaque_default() }));
        // cloaked → 透明
        assert!(!is_fully_opaque(&OccluderProps { cloaked: true, ..OccluderProps::opaque_default() }));
        // 空矩形 → 透明
        assert!(!is_fully_opaque(&OccluderProps { rect_empty: true, ..OccluderProps::opaque_default() }));
    }

    #[test]
    fn ws_popup_app_main_window_is_occluder() {
        // D42 微信式属性（style 含 WS_POPUP 但已不参与判定；ex=0x100；非 layered/
        // toolwindow/transparent；可见非最小化；无区域；非 cloaked；非空矩形）→ 遮挡。
        let wechat = OccluderProps {
            visible: true,
            iconic: false,
            ex_transparent: false,
            ex_toolwindow: false,
            ex_layered: false,
            class_is_taskbar: false,
            layered_attr_ok: false,
            layered_flags: 0,
            layered_alpha: 0,
            region_complex: false,
            cloaked: false,
            rect_empty: false,
        };
        assert!(is_fully_opaque(&wechat));
        // 同类 WS_POPUP 主窗口在下方窗口可见区域中真实参与减法（微信区域被压暗）。
        let pwsh = r(100, 100, 800, 600);
        let wechat_rect = r(300, 200, 400, 300);
        let mons = [r(0, 0, 2880, 1800)];
        let got = visible_region(pwsh, &mons, &[wechat_rect]);
        assert_exact(pwsh, &mons, &[wechat_rect], &got);
        assert_eq!(area(&got), 800 * 600 - 400 * 300);
        assert!(got.iter().all(|q| intersect(*q, wechat_rect).is_none()));
        // 真实瞬态浮层仍不算遮挡（toolwindow / 半透明 layered / colorkey）。
        assert!(!is_fully_opaque(&OccluderProps { ex_toolwindow: true, ..wechat.clone() }));
        assert!(!is_fully_opaque(&OccluderProps {
            ex_layered: true,
            layered_attr_ok: true,
            layered_flags: LWA_ALPHA_BIT,
            layered_alpha: 200,
            ..wechat.clone()
        }));
        assert!(!is_fully_opaque(&OccluderProps {
            ex_layered: true,
            layered_attr_ok: true,
            layered_flags: LWA_COLORKEY_BIT,
            layered_alpha: 255,
            ..wechat.clone()
        }));
        // 任务栏例外保持。
        assert!(is_fully_opaque(&OccluderProps {
            ex_toolwindow: true,
            class_is_taskbar: true,
            ..wechat
        }));
    }

    // ===== D43：窗口圆角推导 / 圆角区域（与遮挡裁剪）=====

    #[test]
    fn corner_radius_follows_dwm_preference_and_window_state() {
        // DEFAULT：普通顶层窗 8 逻辑；scale 2 → 16 物理，scale 1 → 8。
        assert_eq!(corner_radius_logical(CORNER_PREF_DEFAULT, false, false, false), 8.0);
        assert_eq!(corner_radius_physical(CORNER_PREF_DEFAULT, false, false, false, 2.0), 16);
        assert_eq!(corner_radius_physical(CORNER_PREF_DEFAULT, false, false, false, 1.0), 8);
        // ROUND → 8 / ROUNDSMALL → 4（1.5 倍屏 12 / 6）。
        assert_eq!(corner_radius_physical(CORNER_PREF_ROUND, false, false, false, 1.5), 12);
        assert_eq!(corner_radius_physical(CORNER_PREF_ROUNDSMALL, false, false, false, 1.5), 6);
        assert_eq!(corner_radius_physical(CORNER_PREF_ROUNDSMALL, false, false, false, 2.0), 8);
        // DONOTROUND / 未知值 → 0（查询失败按 DONOTROUND 传入）。
        assert_eq!(corner_radius_physical(CORNER_PREF_DONOTROUND, false, false, false, 2.0), 0);
        assert_eq!(corner_radius_physical(99, false, false, false, 2.0), 0);
        // 官方：最大化 / 贴靠(arranged) / 全屏 → 不圆角（显式 ROUND 同样门控）。
        for (max, arr, full) in [(true, false, false), (false, true, false), (false, false, true)] {
            assert_eq!(corner_radius_physical(CORNER_PREF_DEFAULT, max, arr, full, 2.0), 0);
            assert_eq!(corner_radius_physical(CORNER_PREF_ROUND, max, arr, full, 2.0), 0);
            assert_eq!(corner_radius_physical(CORNER_PREF_ROUNDSMALL, max, arr, full, 2.0), 0);
        }
        // 非法 scale 兜底 1。
        assert_eq!(corner_radius_physical(CORNER_PREF_DEFAULT, false, false, false, 0.0), 8);
        assert_eq!(corner_radius_physical(CORNER_PREF_DEFAULT, false, false, false, f64::NAN), 8);
    }

    #[test]
    fn rounded_rect_row_span_matches_pixel_containment() {
        let rc = r(10, 10, 40, 30);
        for radius in [0, 1, 3, 8, 15, 100] {
            for y in 0..60 {
                let py = y as f64 + 0.5;
                let span = rounded_row_span(rc, radius, py);
                for x in 0..60 {
                    let px = x as f64 + 0.5;
                    let want = rounded_contains(rc, radius, px, py);
                    let by_span = match span {
                        Some((a, b)) => px >= a && px <= b
                            && px >= rc.x as f64 && px < (rc.x + rc.width) as f64,
                        None => false,
                    };
                    assert_eq!(want, by_span, "radius={radius} ({x},{y})");
                }
            }
        }
        // 角像素：8px 圆角下外角不覆盖；直边中点覆盖。
        assert!(!rounded_contains(rc, 8, 10.5, 10.5));
        assert!(rounded_contains(rc, 8, 30.5, 10.5));
        assert!(!rounded_contains(rc, 0, 9.5, 10.5));
        assert!(rounded_contains(rc, 0, 10.5, 10.5));
    }

    #[test]
    fn rounded_region_is_rect_visibility_clipped_by_rounded_frame() {
        // 目标普通窗（默认圆角 8）主屏内；上方遮挡切掉一块。
        let target = r(100, 100, 200, 150);
        let mons = [r(0, 0, 2880, 1800)];
        let occ = [r(180, 100, 60, 60)];
        let visible = visible_region(target, &mons, &occ);
        // 遮挡判定本身仍按矩形（不受圆角影响）：可见矩形与逐像素矩形期望一致。
        assert_exact(target, &mons, &occ, &visible);
        // 圆角可见区 = 矩形可见区 ∩ 圆角矩形(target,8)；圆角外角不亮。
        let inside = |q: &Rect, x: i32, y: i32| {
            x >= q.x && x < q.x + q.width && y >= q.y && y < q.y + q.height
        };
        for y in 100..250 {
            for x in 100..300 {
                let rect_vis = visible.iter().any(|q| inside(q, x, y));
                let want = rect_vis && rounded_contains(target, 8, x as f64 + 0.5, y as f64 + 0.5);
                let got = rect_vis && rounded_row_span(target, 8, y as f64 + 0.5).map(|(a, b)| {
                    let px = x as f64 + 0.5;
                    px >= a && px <= b
                }).unwrap_or(false);
                assert_eq!(want, got, "({x},{y}) 圆角可见区不符");
            }
        }
        // 四角 1×1 像素均不亮；目标中心亮。
        for (x, y) in [(100, 100), (299, 100), (100, 249), (299, 249)] {
            assert!(!(visible.iter().any(|q| inside(q, x, y))
                && rounded_contains(target, 8, x as f64 + 0.5, y as f64 + 0.5)));
        }
    }
}
