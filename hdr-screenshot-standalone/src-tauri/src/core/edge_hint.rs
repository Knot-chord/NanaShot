//! S3 选区边框直觉提示的**纯几何/状态逻辑**（零 Tauri、零 Win32、零 GPU）：
//!
//! - 命中带：`MaskSpec` 有符号距离场，指针距边界 `|sd| ≤ HIT_BAND_PX` 即命中；
//! - 区归属（**仅矩形/椭圆**）：矩形按四边近距（两边同近=角），椭圆按
//!   **最近边界点**相对外接框中心的 8 扇区归属；
//! - 自由形不参与 S3 命中/悬停/光标（用户裁定：自由形不可二次调整，只画静态
//!   虚线选区框）→ `hit_zone` 返回 `Zone::None`；
//! - 光标映射：边/角/内/外 → `CursorKind`（D19 起后端只算 zone；后端经
//!   `selection-zone` 把 zone 枚举发给前端，前端映射为 CSS cursor——单一写者；
//!   后端不再 `SetCursor`/`AttachThreadInput` 与 WebView 竞争）；
//! - 置脏/事件判据：仅当 zone（或由其唯一决定的光标形状）变化才重绘/发事件。
//!
//! 坐标系与 `core::mask::MaskSpec` 相同：调用方给定（显示层 = 并集局部物理像素），
//! 1:1 无缩放；本模块不做任何坐标换算。

use crate::core::mask::{MaskSpec, SHAPE_ELLIPSE, SHAPE_RECT};

/// 命中带半宽（px）：指针距选区边界的距离 ≤ 此值即进入"边/角"命中带。
/// 与前端既有 `EDGE = 6` 语义对齐，也是 shader 悬停高亮区域划分的同源值。
pub const HIT_BAND_PX: f32 = 6.0;
/// 选区框与成品图框共用的基础线宽（px）。D25：2 → 3（用户实测仍太细；两框同值）。
pub const BORDER_WIDTH_PX: f32 = 3.0;
/// 选区框与成品图框共用的颜色（线性 scRGB，#bfd2ac，与前端 `--nahida-green-soft`
/// 同色）。D25：成品图底色收敛到与选区同色；D27：由 #c8f0a0 调为工具栏 hover 提亮
/// 绿 #bfd2ac（线性 0.521/0.644/0.413）。**亮度还须按所在屏 SDR 白锚定**（见
/// hdr_layer 边框 HintCfg.y；WebView SDR UI 由 DWM 按 SDR 白合成，scRGB 1.0=80nit）。
pub const BORDER_COLOR_LINEAR: [f32; 3] = [0.3419, 0.5271, 0.2016];
/// 选区框与成品图框共用的 alpha。D25：不再保留成品图历史 0.6——同色同宽下
/// 0.6 的 over 结果只有 60% 亮度，与"亮度同步"矛盾；且两框互斥显示（成品图在
/// 位时不画选区框），无需靠透明度区分。
pub const BORDER_ALPHA: f32 = 1.0;
/// 悬停高亮线宽（px）：命中带内该区加粗到至少此值。
/// D25：保持"悬停比基础线宽粗一档"（基础 3 → 悬停 4），不因基础加粗而失去加粗差异。
pub const HOVER_WIDTH_PX: f32 = 4.0;
/// 静态虚线实段长度（px）。D21：4 → 6（太密集）。
pub const DASH_ON_PX: f32 = 6.0;
/// 静态虚线周期（px；间隔 = 周期 − 实段 = 6px）。D21：8 → 12（4/8 → 6/6）。
pub const DASH_PERIOD_PX: f32 = 12.0;

/// S3 是否对该形状启用命中带/悬停高亮/光标（用户裁定：仅矩形与椭圆；
/// 自由形"可创建、不可二次调整"，只保留静态虚线框）。
pub fn supports_hint(shape: u8) -> bool {
    matches!(shape, SHAPE_RECT | SHAPE_ELLIPSE)
}

/// 命中区。判别值前 9 个（0..=8）同时是 shader `Hint.x` 的编码
/// （0=无悬停区；1..=8=四边/四角）；`Inside`/`Outside` 仅用于光标与状态比较。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Zone {
    /// 未采样 / 无悬停区（不是几何区域）
    None = 0,
    Left = 1,
    Right = 2,
    Top = 3,
    Bottom = 4,
    TopLeft = 5,
    TopRight = 6,
    BottomLeft = 7,
    BottomRight = 8,
    Inside = 9,
    Outside = 10,
}

impl Zone {
    /// shader `Hint.x` 编码：只有边/角有效，其余（含 Inside/Outside）为 0。
    pub fn hover_code(self) -> u8 {
        match self {
            Zone::Left
            | Zone::Right
            | Zone::Top
            | Zone::Bottom
            | Zone::TopLeft
            | Zone::TopRight
            | Zone::BottomLeft
            | Zone::BottomRight => self as u8,
            Zone::None | Zone::Inside | Zone::Outside => 0,
        }
    }

    /// 光标形状：边=WE/NS，角=NWSE/NESW，内=SizeAll，外/无=Cross（现有十字默认）。
    pub fn cursor(self) -> CursorKind {
        match self {
            Zone::Left | Zone::Right => CursorKind::SizeWE,
            Zone::Top | Zone::Bottom => CursorKind::SizeNS,
            Zone::TopLeft | Zone::BottomRight => CursorKind::SizeNWSE,
            Zone::TopRight | Zone::BottomLeft => CursorKind::SizeNESW,
            Zone::Inside => CursorKind::SizeAll,
            Zone::None | Zone::Outside => CursorKind::Cross,
        }
    }
}

/// 光标形状（zone 的唯一派生；D19 起前端把 zone 枚举映射为 CSS cursor，本枚举是
/// 该映射的权威参考/单测口径，后端不再据此调用 `SetCursor`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CursorKind {
    Cross = 0,
    SizeAll = 1,
    SizeWE = 2,
    SizeNS = 3,
    SizeNWSE = 4,
    SizeNESW = 5,
}

impl CursorKind {
    pub const COUNT: u8 = 6;

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Cross),
            1 => Some(Self::SizeAll),
            2 => Some(Self::SizeWE),
            3 => Some(Self::SizeNS),
            4 => Some(Self::SizeNWSE),
            5 => Some(Self::SizeNESW),
            _ => None,
        }
    }
}

/// 一次采样的提示态。`cursor` 由 `zone` 唯一决定（放进状态便于"只变光标形状"审计）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HintState {
    pub zone: Zone,
    pub cursor: CursorKind,
}

impl HintState {
    pub const NONE: Self = Self {
        zone: Zone::None,
        cursor: CursorKind::Cross,
    };

    pub fn from_zone(zone: Zone) -> Self {
        Self {
            zone,
            cursor: zone.cursor(),
        }
    }
}

/// 纯函数：本次采样是否**需要置脏重绘**。zone 未变（指针在区内移动）→ false；
/// 只有 zone 变化（光标形状随之变化）或首次采样才 true。**禁止按帧无条件置脏**。
pub fn needs_redraw(prev: Option<HintState>, next: HintState) -> bool {
    match prev {
        None => true,
        Some(p) => p.zone != next.zone || p.cursor != next.cursor,
    }
}

/// 纯函数：光标形状是否变化（D19 起后端不再 `SetCursor`；保留用于"zone 唯一决定
/// 光标"的语义审计与单测）。
pub fn cursor_changed(prev: Option<HintState>, next: HintState) -> bool {
    match prev {
        None => true,
        Some(p) => p.cursor != next.cursor,
    }
}

/// D19：发给交互层（前端）的 zone 事件载荷。仅当已发布的 zone 变化才返回 `Some`：
/// 指针在区内移动（zone 不变）**不产生事件**，不增加 IPC 频率；静止 0 Present 不破。
/// 载荷是 `Zone` 判别值（u8，只含枚举，不含几何/bbox）；0 表示无命中/清除。
pub fn zone_event(prev_published: u8, next: Zone) -> Option<u8> {
    let code = next as u8;
    (code != prev_published).then_some(code)
}

/// D19：失效/复位（会话结束、覆盖层隐藏、确认后、free 形）。若曾发布过非 0 zone，
/// 返回一次 0 清除事件；已清除（或从未发布）返回 `None`——不重复发、不留旧值。
pub fn zone_clear_event(prev_published: u8) -> Option<u8> {
    (prev_published != 0).then_some(0)
}

/// 命中判定（显示层坐标：并集局部物理像素）。
///
/// 自由形直接返回 `Zone::None`（不参与 S3）。矩形/椭圆先以
/// `MaskSpec::signed_distance` 判命中带：`|sd| > band` → 内/外；带内按形状归属边/角：
/// - 矩形：四边近距（≤ band）判定；水平/垂直两边同近 = 该角；
/// - 椭圆：求**最近边界点**，按边界点相对外接框中心的 8 扇区（45° 一区，边/角交替）。
pub fn hit_zone(spec: &MaskSpec, px: f32, py: f32, band: f32) -> Zone {
    if !supports_hint(spec.shape) {
        return Zone::None;
    }
    let sd = spec.signed_distance(px, py);
    if !sd.is_finite() || sd > band {
        return Zone::Outside;
    }
    if sd < -band {
        return Zone::Inside;
    }
    classify_in_band(spec, px as f64, py as f64, band as f64)
}

fn classify_in_band(spec: &MaskSpec, px: f64, py: f64, band: f64) -> Zone {
    let (x0, y0, x1, y1) = bbox_f64(spec);
    match spec.shape {
        SHAPE_RECT => {
            // 与前端 hitSel 的"角（两边同近）优先 → 单边"语义同构，但先过距离带：
            // 只有 |sd| ≤ band（带内）才可能到达这里。
            let dl = (px - x0).abs();
            let dr = (px - x1).abs();
            let dt = (py - y0).abs();
            let db = (py - y1).abs();
            let near_x = dl.min(dr) <= band;
            let near_y = dt.min(db) <= band;
            if near_x && near_y {
                return match (dl <= dr, dt <= db) {
                    (true, true) => Zone::TopLeft,
                    (false, true) => Zone::TopRight,
                    (true, false) => Zone::BottomLeft,
                    (false, false) => Zone::BottomRight,
                };
            }
            if near_x {
                return if dl <= dr { Zone::Left } else { Zone::Right };
            }
            if near_y {
                return if dt <= db { Zone::Top } else { Zone::Bottom };
            }
            // 带内必有一边在 band 内；此处仅防御退化几何（宽高为 0 等）。
            fallback_zone(px, py, x0, y0, x1, y1)
        }
        SHAPE_ELLIPSE => {
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;
            let rx = ((x1 - x0) * 0.5).max(0.5);
            let ry = ((y1 - y0) * 0.5).max(0.5);
            let t = nearest_ellipse_angle(cx, cy, rx, ry, px, py);
            sector_zone(t.cos(), t.sin())
        }
        _ => Zone::None, // free：不参与 S3（hit_zone 入口已早退）
    }
}

fn bbox_f64(spec: &MaskSpec) -> (f64, f64, f64, f64) {
    let x0 = spec.bbox.x as f64;
    let y0 = spec.bbox.y as f64;
    (
        x0,
        y0,
        x0 + spec.bbox.width.max(0) as f64,
        y0 + spec.bbox.height.max(0) as f64,
    )
}

/// 指针相对外接框中心的 8 扇区（u 右、v 下；每 45° 一区，四边居中于 0/90/180/270°）。
/// 扇区序号 ↔ Zone：0=右、1=右下、2=下、3=左下、4=左、5=左上、6=上、7=右上。
fn sector_zone(u: f64, v: f64) -> Zone {
    if !u.is_finite() || !v.is_finite() || (u == 0.0 && v == 0.0) {
        return Zone::Right;
    }
    let a = v.atan2(u);
    let oct = ((a + std::f64::consts::FRAC_PI_8) / std::f64::consts::FRAC_PI_4).floor() as i64;
    match oct.rem_euclid(8) {
        0 => Zone::Right,
        1 => Zone::BottomRight,
        2 => Zone::Bottom,
        3 => Zone::BottomLeft,
        4 => Zone::Left,
        5 => Zone::TopLeft,
        6 => Zone::Top,
        _ => Zone::TopRight,
    }
}

fn fallback_zone(px: f64, py: f64, x0: f64, y0: f64, x1: f64, y1: f64) -> Zone {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = ((x1 - x0) * 0.5).max(1e-6);
    let hy = ((y1 - y0) * 0.5).max(1e-6);
    sector_zone((px - cx) / hx, (py - cy) / hy)
}

/// 椭圆最近点参数 t：最小化 `(rx cos t − dx)² + (ry sin t − dy)²`（牛顿迭代）。
/// 返回 t 后最近边界点 = (cx + rx cos t, cy + ry sin t)，其归一化坐标即 (cos t, sin t)。
fn nearest_ellipse_angle(cx: f64, cy: f64, rx: f64, ry: f64, px: f64, py: f64) -> f64 {
    let dx = px - cx;
    let dy = py - cy;
    let mut t = (dy / ry).atan2(dx / rx);
    if !t.is_finite() {
        t = 0.0;
    }
    for _ in 0..24 {
        let (s, c) = t.sin_cos();
        let f1 = (ry * ry - rx * rx) * s * c + rx * dx * s - ry * dy * c;
        let f2 = (ry * ry - rx * rx) * (c * c - s * s) + rx * dx * c + ry * dy * s;
        if f2.abs() < 1e-9 {
            break;
        }
        let step = f1 / f2;
        t -= step;
        if step.abs() < 1e-12 {
            break;
        }
    }
    t
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::Rect;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, width: w, height: h }
    }

    #[test]
    fn rect_edges_and_corners() {
        let s = MaskSpec::rect(rect(100, 100, 100, 80));
        // 四条边（带内：±3px；含外侧与内侧）
        assert_eq!(hit_zone(&s, 150.0, 103.0, HIT_BAND_PX), Zone::Top);
        assert_eq!(hit_zone(&s, 150.0, 98.0, HIT_BAND_PX), Zone::Top);
        assert_eq!(hit_zone(&s, 150.0, 177.0, HIT_BAND_PX), Zone::Bottom);
        assert_eq!(hit_zone(&s, 103.0, 140.0, HIT_BAND_PX), Zone::Left);
        assert_eq!(hit_zone(&s, 197.0, 140.0, HIT_BAND_PX), Zone::Right);
        // 四角（带内两侧同近）
        assert_eq!(hit_zone(&s, 103.0, 103.0, HIT_BAND_PX), Zone::TopLeft);
        assert_eq!(hit_zone(&s, 197.0, 103.0, HIT_BAND_PX), Zone::TopRight);
        assert_eq!(hit_zone(&s, 103.0, 177.0, HIT_BAND_PX), Zone::BottomLeft);
        assert_eq!(hit_zone(&s, 197.0, 177.0, HIT_BAND_PX), Zone::BottomRight);
        // 内/外
        assert_eq!(hit_zone(&s, 150.0, 140.0, HIT_BAND_PX), Zone::Inside);
        assert_eq!(hit_zone(&s, 300.0, 140.0, HIT_BAND_PX), Zone::Outside);
        assert_eq!(hit_zone(&s, 150.0, 50.0, HIT_BAND_PX), Zone::Outside);
    }

    #[test]
    fn rect_hugging_corner_and_band_boundary() {
        let s = MaskSpec::rect(rect(100, 100, 100, 80));
        // 贴角：角外对角方向上距两边均 ≤6 且 |sd|≤6 → 角；再远一步出带 → 外
        assert_eq!(hit_zone(&s, 97.0, 97.0, HIT_BAND_PX), Zone::TopLeft);
        assert_eq!(hit_zone(&s, 94.0, 94.0, HIT_BAND_PX), Zone::TopLeft);
        assert_eq!(hit_zone(&s, 93.0, 93.0, HIT_BAND_PX), Zone::Outside);
        // 贴角（内侧）：离两边都 6px 仍属角；再往内 7px 已出命中带 → 内
        assert_eq!(hit_zone(&s, 106.0, 106.0, HIT_BAND_PX), Zone::TopLeft);
        assert_eq!(hit_zone(&s, 107.0, 107.0, HIT_BAND_PX), Zone::Inside);
        // 单边贴带外沿
        assert_eq!(hit_zone(&s, 150.0, 94.0, HIT_BAND_PX), Zone::Top);
        assert_eq!(hit_zone(&s, 150.0, 93.0, HIT_BAND_PX), Zone::Outside);
    }

    #[test]
    fn rect_negative_coordinates() {
        // 副屏在左侧时并集局部/屏幕物理可为负坐标
        let s = MaskSpec::rect(rect(-300, -200, 100, 80));
        assert_eq!(hit_zone(&s, -250.0, -197.0, HIT_BAND_PX), Zone::Top);
        assert_eq!(hit_zone(&s, -203.0, -140.0, HIT_BAND_PX), Zone::Right);
        assert_eq!(hit_zone(&s, -203.0, -197.0, HIT_BAND_PX), Zone::TopRight);
        assert_eq!(hit_zone(&s, -297.0, -197.0, HIT_BAND_PX), Zone::TopLeft);
        assert_eq!(hit_zone(&s, -250.0, -140.0, HIT_BAND_PX), Zone::Inside);
        assert_eq!(hit_zone(&s, -309.0, -140.0, HIT_BAND_PX), Zone::Outside);
    }

    #[test]
    fn ellipse_edges_corners_and_sectors() {
        // 椭圆 bbox (0,0,200,100)：中心 (100,50)，rx=100, ry=50
        let s = MaskSpec::ellipse(rect(0, 0, 200, 100));
        assert_eq!(hit_zone(&s, 202.0, 50.0, HIT_BAND_PX), Zone::Right);
        assert_eq!(hit_zone(&s, -2.0, 50.0, HIT_BAND_PX), Zone::Left);
        assert_eq!(hit_zone(&s, 100.0, -2.0, HIT_BAND_PX), Zone::Top);
        assert_eq!(hit_zone(&s, 100.0, 102.0, HIT_BAND_PX), Zone::Bottom);
        // 45° 对角方向（椭圆边界上）
        let (cx, cy, rx, ry) = (100.0f64, 50.0f64, 100.0f64, 50.0f64);
        let d = std::f64::consts::FRAC_1_SQRT_2;
        let nw = (cx - rx * d, cy - ry * d);
        let ne = (cx + rx * d, cy - ry * d);
        let sw = (cx - rx * d, cy + ry * d);
        let se = (cx + rx * d, cy + ry * d);
        assert_eq!(hit_zone(&s, nw.0 as f32, nw.1 as f32, HIT_BAND_PX), Zone::TopLeft);
        assert_eq!(hit_zone(&s, ne.0 as f32, ne.1 as f32, HIT_BAND_PX), Zone::TopRight);
        assert_eq!(hit_zone(&s, sw.0 as f32, sw.1 as f32, HIT_BAND_PX), Zone::BottomLeft);
        assert_eq!(hit_zone(&s, se.0 as f32, se.1 as f32, HIT_BAND_PX), Zone::BottomRight);
        // 内/外
        assert_eq!(hit_zone(&s, 100.0, 50.0, HIT_BAND_PX), Zone::Inside);
        assert_eq!(hit_zone(&s, 400.0, 50.0, HIT_BAND_PX), Zone::Outside);
    }

    #[test]
    fn free_shape_does_not_participate_in_hint() {
        // 用户裁定（范围调整）：自由形不可二次调整，S3 命中/悬停/光标只对矩形
        // 与椭圆生效；自由形仍显示静态虚线框，但任何位置都不归属边/角/内/外。
        assert!(supports_hint(0));
        assert!(supports_hint(1));
        assert!(!supports_hint(2));
        let pts = vec![
            [100.0, 100.0],
            [200.0, 100.0],
            [200.0, 180.0],
            [100.0, 180.0],
        ];
        let s = MaskSpec::free(rect(100, 100, 100, 80), pts);
        // 路径边上（带内）、角外贴角、内部、外部 → 一律 None（不参与 S3）
        for (x, y) in [
            (150.0, 98.0),
            (98.0, 140.0),
            (150.0, 140.0),
            (98.0, 98.0),
            (300.0, 140.0),
        ] {
            assert_eq!(hit_zone(&s, x, y, HIT_BAND_PX), Zone::None);
        }
        let thin = MaskSpec::free(rect(0, 0, 10, 10), vec![[0.0, 0.0], [10.0, 10.0]]);
        assert_eq!(hit_zone(&thin, 5.0, 5.0, HIT_BAND_PX), Zone::None);
    }

    #[test]
    fn cursor_mapping_is_complete() {
        assert_eq!(Zone::Left.cursor(), CursorKind::SizeWE);
        assert_eq!(Zone::Right.cursor(), CursorKind::SizeWE);
        assert_eq!(Zone::Top.cursor(), CursorKind::SizeNS);
        assert_eq!(Zone::Bottom.cursor(), CursorKind::SizeNS);
        assert_eq!(Zone::TopLeft.cursor(), CursorKind::SizeNWSE);
        assert_eq!(Zone::BottomRight.cursor(), CursorKind::SizeNWSE);
        assert_eq!(Zone::TopRight.cursor(), CursorKind::SizeNESW);
        assert_eq!(Zone::BottomLeft.cursor(), CursorKind::SizeNESW);
        assert_eq!(Zone::Inside.cursor(), CursorKind::SizeAll);
        assert_eq!(Zone::Outside.cursor(), CursorKind::Cross);
        assert_eq!(Zone::None.cursor(), CursorKind::Cross);
        // shader 编码与光标映射的双向覆盖
        for (z, code) in [
            (Zone::Left, 1),
            (Zone::Right, 2),
            (Zone::Top, 3),
            (Zone::Bottom, 4),
            (Zone::TopLeft, 5),
            (Zone::TopRight, 6),
            (Zone::BottomLeft, 7),
            (Zone::BottomRight, 8),
            (Zone::Inside, 0),
            (Zone::Outside, 0),
            (Zone::None, 0),
        ] {
            assert_eq!(z.hover_code(), code);
        }
        for code in 0..CursorKind::COUNT {
            let k = CursorKind::from_code(code).unwrap();
            assert!((k as u8) == code);
        }
        assert_eq!(CursorKind::from_code(CursorKind::COUNT), None);
    }

    #[test]
    fn only_zone_change_marks_dirty() {
        // 同一 zone（指针在区内移动；本函数不接坐标）→ 不重绘
        let left = HintState::from_zone(Zone::Left);
        assert!(!needs_redraw(Some(left), HintState::from_zone(Zone::Left)));
        assert!(!cursor_changed(Some(left), HintState::from_zone(Zone::Left)));
        // 首次采样 → 置脏置光标
        assert!(needs_redraw(None, left));
        assert!(cursor_changed(None, left));
        // zone 变（即便光标形状相同，如左→右都是 SizeWE）→ 重绘，但不需要重设光标
        let right = HintState::from_zone(Zone::Right);
        assert!(needs_redraw(Some(left), right));
        assert!(!cursor_changed(Some(left), right));
        // 内/外切换 → zone 与光标都变
        let inside = HintState::from_zone(Zone::Inside);
        let outside = HintState::from_zone(Zone::Outside);
        assert!(needs_redraw(Some(inside), outside));
        assert!(cursor_changed(Some(inside), outside));
        // 近角贴角等带内区 → 角
        let tl = HintState::from_zone(Zone::TopLeft);
        assert!(needs_redraw(Some(left), tl));
        assert!(cursor_changed(Some(left), tl));
    }

    #[test]
    fn zone_events_only_on_change_and_clear() {
        // 首次（发布值 0）命中 → 发一次
        assert_eq!(zone_event(0, Zone::Left), Some(1));
        // 同一 zone 重复采样（指针在区内移动 / 每 tick 轮询）→ 不再发
        assert_eq!(zone_event(Zone::Left as u8, Zone::Left), None);
        assert_eq!(zone_event(Zone::Left as u8, Zone::Left), None);
        // 100 个 tick（同一 zone）→ 事件数恒为 1（不是每 tick 发）
        let mut published = 0u8;
        let mut emitted = 0u32;
        for _ in 0..100 {
            if let Some(code) = zone_event(published, Zone::Left) {
                published = code;
                emitted += 1;
            }
        }
        assert_eq!((published, emitted), (1, 1));
        // 变化 → 发
        assert_eq!(zone_event(Zone::Left as u8, Zone::Right), Some(2));
        assert_eq!(zone_event(Zone::Right as u8, Zone::Outside), Some(10));
        assert_eq!(zone_event(Zone::Outside as u8, Zone::Inside), Some(9));
        assert_eq!(zone_event(Zone::Inside as u8, Zone::None), Some(0));
        // clear 仅在曾发布非 0 时发一次 0；已清除/从未发布不重复发
        assert_eq!(zone_clear_event(0), None);
        assert_eq!(zone_clear_event(Zone::TopRight as u8), Some(0));
        assert_eq!(zone_clear_event(Zone::None as u8), None);
        // 会话结束清理：反复 clear 只发一次 0（幂等，不刷事件）
        let mut published = Zone::Inside as u8;
        let mut clears = 0u32;
        for _ in 0..100 {
            if let Some(code) = zone_clear_event(published) {
                published = code;
                clears += 1;
            }
        }
        assert_eq!((published, clears), (0, 1));
        // u8 判别值 = 前端 zone 映射契约（0=None .. 10=Outside），必须稳定
        assert_eq!(Zone::None as u8, 0);
        assert_eq!(Zone::Left as u8, 1);
        assert_eq!(Zone::Right as u8, 2);
        assert_eq!(Zone::Top as u8, 3);
        assert_eq!(Zone::Bottom as u8, 4);
        assert_eq!(Zone::TopLeft as u8, 5);
        assert_eq!(Zone::TopRight as u8, 6);
        assert_eq!(Zone::BottomLeft as u8, 7);
        assert_eq!(Zone::BottomRight as u8, 8);
        assert_eq!(Zone::Inside as u8, 9);
        assert_eq!(Zone::Outside as u8, 10);
    }
}
