//! HDR 管线（阶段 C 落地）：检测 / 内容识别 / 色调映射 + 样本预览（v9.0 P4）。
//!
//! - `detect`：`query_display_hdr(hmon) -> HdrInfo`（DXGI_OUTPUT_DESC1 + DisplayConfig SDR 白点）
//! - `tonemap`：`detect_frame_kind`（Hdr/PureSdr 二值）+ `tonemap_auto`
//!   （INV 主链路 + PureSdr 直通；G2/G3 为 cargo feature 包裹的显式回退，默认不编译）
//! - `route`：INV 名单查询链（v9.0：设置层二态语义——映射强制 HDR / 不映射直通 / 判定层兜底 + 候选清单记录）
//! - `sample_decode`：样本解码（WIC JXR / tiff crate TIFF → RGBA f16 字节流）

//!
//! 主链路移植自 POC（poc/scripts/src/tonemap.rs #73/#75 定稿）：INV 145 点对数域
//! LUT 还原 Auto HDR 逆变换，内容识别按信号结构特征分类后自动选路径。性能路径
//! 相对 POC 增强：f16 全域 s 表（INV 每像素查表替代对数插值）+ par_threads 动态
//! 并行度（小图串行、留 1 核给前台应用）。

pub mod detect;
pub mod filmic;
pub mod route;
pub mod sample_decode;
pub mod tonemap;
