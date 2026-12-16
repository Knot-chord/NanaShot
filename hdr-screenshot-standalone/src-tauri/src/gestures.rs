//! 手势自驱（P3 车道，2026-12-05）：
//!
//! **问题**：选区洞过去由前端逐 `pointermove` 推 `set_hdr_dim`。DOM 事件与原生层
//! 是两套合成器（WebView2 由 Chromium 合成，HDR 层由 D3D11 交换链合成，DWM 再合），
//! 前端算完再跨进程送到后端，**必然落后**——用户实测「绿框跟手、亮区不跟」。
//!
//! **做法**：拖拽期间前端只发一次 `gesture_begin(起点)`，之后**后端每帧自己
//! `GetCursorPos` 读光标**算洞并渲染；结束时前端发 `gesture_end` 收口。这样
//! "读到的光标"与"画出的洞"在**同一线程、同一帧**内成立，相位差被压到物理下限
//! （一个 present 周期），而不是由前端事件频率与 IPC 抖动决定。
//!
//! **归属原则**（见 docs/01 D4）：系统全局输入（光标、HID）→ 后端自读；
//! DOM 元素局部状态（成品图缩放/标注元素拖拽）→ 前端产生 + latest-wins。
//!
//! **不设频率值**：本模块不含任何毫秒/帧率常量。手势期的渲染节奏由
//! `Present(1)` 的垂直同步自然决定；光标没动就不重算（见 hdr_layer 的驱动段）。
//!
//! **范围**：rect / ellipse 走本机制；`free`（自由多边形）仍由前端点列驱动
//! （点列不是光标差分的简单函数，且形状语义需要前端判定）。

/// 手势种类：决定后端拿光标算什么几何（后续阶段逐个接入）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 选区洞：起点 → 当前光标 = 矩形/椭圆 hole（本轮唯一接入的）
    SelectHole,
    /// 窗口 hover：光标所在窗口高亮（后续接入）
    WindowHover,
    /// 取色色块：光标处画色块 + 采样（后续接入）
    PickSwatch,
}

impl Kind {
    /// 前端字符串 → 种类（未知一律 None：不猜、不默认，避免"错误的手势跑起来"）
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "select-hole" => Some(Self::SelectHole),
            "window-hover" => Some(Self::WindowHover),
            "pick-swatch" => Some(Self::PickSwatch),
            _ => None,
        }
    }
}

/// 一次手势的规格（屏幕物理坐标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub kind: Kind,
    /// 起点（屏幕物理坐标）：鼠标按下的位置
    pub origin: (i32, i32),
    /// 形状：0=rect / 1=ellipse（与 `Cmd::Dim` 的 mode 同口径；2=free 不走本机制）
    pub shape: u8,
}

/// 当前光标位置（屏幕物理坐标）。
///
/// 失败时返回 None（前端已结束会话/切走桌面等情况），调用方据此保持上一帧，
/// 不把洞吸到 (0,0) —— 那会在屏幕上闪一块错误亮区。
pub fn cursor() -> Option<(i32, i32)> {
    let mut p = windows::Win32::Foundation::POINT::default();
    // SAFETY: GetCursorPos 只写调用方提供的 POINT，无所有权转移
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.is_err() {
        return None;
    }
    Some((p.x, p.y))
}

/// 当前 Shift 物理按下态（全局实时）。D23：手势自驱期选区几何由后端每帧自读
/// 光标计算，必须同时读修饰键，否则 Shift 只能在前端 `sel` 上生效，界面上的
/// 后端选区框要等到松手 `flushHdrDim` 才变成正方形/正圆（"松手才生效"）。
/// 与 `hotkey_win::mods_down` 同一判定：GetAsyncKeyState 高位置、左右合并。
pub fn shift_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
    // SAFETY: GetAsyncKeyState 只读全局键态，无资源所有权
    unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16) & 0x8000 != 0 }
}

/// Shift 等比约束：起点固定，边长取两轴较大位移，方向跟随指针象限。
/// 与前端 `applyDrawMove`（正方形/正圆，PS 同款）逐式一致。
fn constrain_square(origin: (i32, i32), cur: (i32, i32)) -> (i32, i32) {
    let dx = cur.0 - origin.0;
    let dy = cur.1 - origin.1;
    let side = dx.abs().max(dy.abs());
    let sx = if dx >= 0 { 1 } else { -1 };
    let sy = if dy >= 0 { 1 } else { -1 };
    (origin.0 + sx * side, origin.1 + sy * side)
}

/// D23：手势自驱版的选区洞（`shift=true` 时先做正方形/正圆约束再钳制）。
/// 前端 `gesture_begin` 只发一次起点，之后每帧由本函数从光标 + Shift 现算，
/// 按 Shift 的按下/抬起当帧即反映（不再等松手后的前端终值回传）。
pub fn hole_rect_shifted(
    origin: (i32, i32),
    cur: (i32, i32),
    bounds: crate::core::types::Rect,
    shift: bool,
) -> crate::core::types::Rect {
    let cur = if shift { constrain_square(origin, cur) } else { cur };
    hole_rect(origin, cur, bounds)
}

/// 起点 + 当前光标 → 屏幕物理坐标的 hole（已钳制在 `bounds` 内、宽高至少 1px）。
///
/// 语义与前端原实现一致（`holeGesture`：min/max 归一化 + 钳制 + 最小 1px），
/// 只是把这段纯数学搬到后端，避免"前端算完再送"的相位差。
///
/// `bounds` 是**屏幕并集矩形**（物理坐标，副屏可为负）：拖到屏幕外时把洞钳回
/// 可见范围，而不是让洞跑出交换链。
pub fn hole_rect(
    origin: (i32, i32),
    cur: (i32, i32),
    bounds: crate::core::types::Rect,
) -> crate::core::types::Rect {
    let x0 = origin.0.min(cur.0);
    let y0 = origin.1.min(cur.1);
    let x1 = origin.0.max(cur.0);
    let y1 = origin.1.max(cur.1);

    // 钳制到并集范围。这里用**闭区间像素**语义：bounds 覆盖像素
    // [x, x+w-1]×[y, y+h-1]，因此宽度 = 末像素 - 首像素 + 1。
    // 拖到屏幕外时把两端各自钳回可见范围（而不是整块平移），与前端原实现同观感。
    let bx0 = bounds.x;
    let by0 = bounds.y;
    let bx1 = bounds.x + bounds.width.max(1) - 1;
    let by1 = bounds.y + bounds.height.max(1) - 1;
    let cx0 = x0.clamp(bx0, bx1);
    let cy0 = y0.clamp(by0, by1);
    let cx1 = x1.clamp(bx0, bx1);
    let cy1 = y1.clamp(by0, by1);

    crate::core::types::Rect {
        x: cx0,
        y: cy0,
        // 同一点（刚按下还没移动）也必须给 1px：0 宽高的洞会让 dim CS 的画布
        // 退化，看起来像"没有亮区"。
        width: (cx1 - cx0 + 1).max(1),
        height: (cy1 - cy0 + 1).max(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::Rect;

    fn bounds() -> Rect {
        Rect { x: 0, y: 0, width: 1920, height: 1080 }
    }

    #[test]
    fn hole_normal_drag() {
        // 闭区间像素语义：100..300 覆盖 201 个像素（含两端）
        let r = hole_rect((100, 200), (300, 400), bounds());
        assert_eq!(r, Rect { x: 100, y: 200, width: 201, height: 201 });
    }

    #[test]
    fn hole_reverse_drag_is_normalized() {
        let r = hole_rect((300, 400), (100, 200), bounds());
        assert_eq!(r, Rect { x: 100, y: 200, width: 201, height: 201 });
    }

    #[test]
    fn hole_zero_size_gives_one_pixel() {
        let r = hole_rect((50, 60), (50, 60), bounds());
        assert_eq!(r.width, 1);
        assert_eq!(r.height, 1);
        assert_eq!((r.x, r.y), (50, 60));
    }

    #[test]
    fn hole_clamped_to_union_bounds() {
        // 副屏在左侧（负坐标并集）+ 拖到屏幕外
        let b = Rect { x: -1920, y: 0, width: 3840, height: 1080 };
        let r = hole_rect((-500, -100), (5000, 5000), b);
        assert_eq!(r.x, -500);
        assert_eq!(r.y, 0);
        // 末端钳到 bx1/by1
        assert_eq!(r.x + r.width - 1, -1920 + 3840 - 1);
        assert_eq!(r.y + r.height - 1, 1080 - 1);
    }

    #[test]
    fn hole_origin_outside_bounds_is_pulled_in() {
        let r = hole_rect((-50, -50), (10, 10), bounds());
        assert_eq!((r.x, r.y), (0, 0));
        assert_eq!((r.width, r.height), (11, 11));
    }

    /// D23：Shift 在同一次自驱采样里立即把矩形/圆约束成正方形/正圆——
    /// 不依赖前端 pointerup 的终值回传（旧行为"松手才生效"）。
    #[test]
    fn shift_constrains_hole_to_square_immediately() {
        // 非 Shift：201×41；Shift：201×201（边长取两轴较大位移）
        let plain = hole_rect_shifted((100, 200), (300, 240), bounds(), false);
        assert_eq!((plain.width, plain.height), (201, 41));
        let square = hole_rect_shifted((100, 200), (300, 240), bounds(), true);
        assert_eq!(square, Rect { x: 100, y: 200, width: 201, height: 201 });
        // 同一光标位置，Shift 按下/抬起两次采样得到不同几何 → 手势循环会检测到
        // rect 变化并当帧重绘（无需等松手）。
        assert_ne!(plain, square);
    }

    #[test]
    fn shift_square_follows_pointer_quadrant() {
        // 左上：dx=-50, dy=-80 → side=80
        let r = hole_rect_shifted((100, 200), (50, 120), bounds(), true);
        assert_eq!(r, Rect { x: 20, y: 120, width: 81, height: 81 });
        // 右下：dx=30, dy=60 → side=60
        let r = hole_rect_shifted((100, 200), (130, 260), bounds(), true);
        assert_eq!(r, Rect { x: 100, y: 200, width: 61, height: 61 });
        // 单轴为 0 时方向按正向（与前端 >= 语义一致）
        let r = hole_rect_shifted((100, 200), (150, 200), bounds(), true);
        assert_eq!(r, Rect { x: 100, y: 200, width: 51, height: 51 });
    }

    #[test]
    fn kind_parse_is_strict() {
        assert_eq!(Kind::parse("select-hole"), Some(Kind::SelectHole));
        assert_eq!(Kind::parse("window-hover"), Some(Kind::WindowHover));
        assert_eq!(Kind::parse("pick-swatch"), Some(Kind::PickSwatch));
        assert_eq!(Kind::parse("select_hole"), None);
        assert_eq!(Kind::parse(""), None);
    }
}
