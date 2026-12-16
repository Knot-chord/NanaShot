//! 就绪聚合（2026-12-06）：把"开发者认为已经能用"这件事收成一个状态。
//!
//! 之前三个信号各打各的（页面 Ready、HDR 图层 ready、布局就绪），开发要自己
//! 在时间线里对三行日志，还容易把"页面 Ready"误当成"全部就绪"。
//!
//! 本模块是**唯一聚合点**：任一信号变化都打一行 `[ready] page/hdr/layout=…`，
//! 三者同时为真时打唯一标记 `[ready] ★ ALL READY`。会话复位按真实状态归位。
//!
//! 设计约束：只做状态汇总与观测，不参与任何功能判断（不改变行为）。

use std::sync::atomic::{AtomicBool, Ordering};

static PAGE: AtomicBool = AtomicBool::new(false);
static HDR: AtomicBool = AtomicBool::new(false);
static LAYOUT: AtomicBool = AtomicBool::new(false);
/// ALL READY 只打一次（直到复位），避免重复刷屏。
static ALL_LOGGED: AtomicBool = AtomicBool::new(false);

fn all() -> bool {
    PAGE.load(Ordering::SeqCst) && HDR.load(Ordering::SeqCst) && LAYOUT.load(Ordering::SeqCst)
}

fn log_state() {
    crate::nlog_key!(
        "[ready] page={} hdr={} layout={}",
        PAGE.load(Ordering::SeqCst),
        HDR.load(Ordering::SeqCst),
        LAYOUT.load(Ordering::SeqCst)
    );
    if all() && !ALL_LOGGED.swap(true, Ordering::SeqCst) {
        crate::nlog_key!("[ready] ★ ALL READY（页面 + 图层 + 布局）");
    }
}

pub fn set_page(ready: bool) {
    if PAGE.swap(ready, Ordering::SeqCst) != ready {
        log_state();
    }
}

pub fn set_hdr(ready: bool) {
    if HDR.swap(ready, Ordering::SeqCst) != ready {
        log_state();
    }
}

pub fn set_layout(ready: bool) {
    if LAYOUT.swap(ready, Ordering::SeqCst) != ready {
        log_state();
    }
}

/// 会话边界复位：新一轮唤起从零开始计。
pub fn reset() {
    // 页面 Ready 跨会话保持（页面不重导航时仍可用）；图层会随会话重建，
    // 布局由前端在新会话重新上报——这里按**真实状态**复位，不盲目清零。
    PAGE.store(super::page::phase() == super::page::Phase::Ready, Ordering::SeqCst);
    HDR.store(false, Ordering::SeqCst);
    LAYOUT.store(false, Ordering::SeqCst);
    ALL_LOGGED.store(false, Ordering::SeqCst);
    crate::nlog_key!(
        "[ready] 会话复位（page={} 保持，hdr/layout 重新等）",
        PAGE.load(Ordering::SeqCst)
    );
}
