//! 设置页样本库 + SDR 参考缩略图。
//!
//! 设置页不创建原生 HDR 预览子窗：样本在此解码/缓存，按当前色调参数
//! 合成小尺寸 RGB10 帧，再编码成 PNG data URL 交给 DOM `<img>`。

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use tauri::{Emitter, Manager};

use crate::core::config::ConfigState;
use crate::core::hdr::sample_decode::decode_sample;
use crate::core::hdr::filmic;
use crate::core::hdr::tonemap::{
    assemble_inv_map, build_frame_calib, tone_map_pixel, FrameCalib, FrameKind, InvMap, ToneAdj,
};
use crate::core::config::ToneMapping;

pub struct Sample {
    pub w: u32,
    pub h: u32,
    pub bytes: Arc<Vec<u8>>,
    /// 源文件路径（持久化快照与前端回填共用）
    pub path: String,
}

static SAMPLES: Mutex<Vec<(i64, Arc<Sample>)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicI64 = AtomicI64::new(1);
static ADJ: Mutex<Option<ToneAdj>> = Mutex::new(None);

type CalibCache = LazyLock<Mutex<HashMap<(i64, u32), Arc<FrameCalib>>>>;
static CALIB_CACHE: CalibCache = LazyLock::new(|| Mutex::new(HashMap::new()));

type PlaneCache = LazyLock<Mutex<HashMap<(i64, u32, u32), Arc<Plane>>>>;
static PLANE_CACHE: PlaneCache = LazyLock::new(|| Mutex::new(HashMap::new()));

type MaskCache = LazyLock<Mutex<HashMap<(i64, u32, u32, u32), Arc<filmic::Masks>>>>;
static MASK_CACHE: MaskCache = LazyLock::new(|| Mutex::new(HashMap::new()));

/// 首次启动时恢复配置里的样本（异步解码，完成后 emit preview-restored）。
pub fn restore_from_config(app: &tauri::AppHandle) {
    if !SAMPLES.lock().unwrap().is_empty() {
        return;
    }
    let cfg = app.state::<ConfigState>().read();
    let paths = cfg.preview_samples.clone();
    drop(cfg);
    if paths.is_empty() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || restore_samples(app, paths));
}

fn restore_samples(app: tauri::AppHandle, paths: Vec<String>) {
    let mut restored = 0usize;
    for path in &paths {
        let img = match decode_sample(path) {
            Ok(img) => img,
            Err(e) => {
                crate::nlog_warn!("[preview] ⚠ 恢复样本失败（跳过）: {path}: {e}");
                continue;
            }
        };
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        SAMPLES.lock().unwrap().push((
            id,
            Arc::new(Sample {
                w: img.w,
                h: img.h,
                bytes: img.bytes,
                path: path.clone(),
            }),
        ));
        restored += 1;
    }
    let _ = app.emit("preview-restored", get_state());
    crate::nlog!("[preview] 样本恢复完成：{restored} 个");
}

/// 添加样本：解码（调用方已 spawn_blocking）→ 入库。
pub fn add_sample(path: &str) -> Result<i64, String> {
    let img = decode_sample(path)?;
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    SAMPLES.lock().unwrap().push((
        id,
        Arc::new(Sample {
            w: img.w,
            h: img.h,
            bytes: img.bytes,
            path: path.to_string(),
        }),
    ));
    crate::nlog!("[preview] 样本入库 id={id}（{}x{}）", img.w, img.h);
    Ok(id)
}

/// 移除样本：清帧标定/降采样缓存。
pub fn remove_sample(id: i64) {
    SAMPLES.lock().unwrap().retain(|(i, _)| *i != id);
    CALIB_CACHE.lock().unwrap().retain(|(sid, _), _| *sid != id);
    PLANE_CACHE.lock().unwrap().retain(|(sid, _, _), _| *sid != id);
    MASK_CACHE.lock().unwrap().retain(|(sid, _, _, _), _| *sid != id);
}

/// 色调映射参数包（设置页五滑杆 + 档位同步）。
pub fn set_params(adj: ToneAdj) {
    if ADJ.lock().unwrap().as_ref() == Some(&adj) {
        return;
    }
    *ADJ.lock().unwrap() = Some(adj);
}

pub fn snapshot_state() -> Vec<String> {
    let samples = SAMPLES.lock().unwrap();
    samples.iter().map(|(_, s)| s.path.clone()).collect()
}

pub fn get_state() -> serde_json::Value {
    let samples = SAMPLES.lock().unwrap();
    let items: Vec<serde_json::Value> = samples
        .iter()
        .map(|(id, s)| {
            let name = std::path::Path::new(&s.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| s.path.clone());
            serde_json::json!({
                "id": id,
                "path": s.path,
                "name": name,
                "w": s.w,
                "h": s.h,
            })
        })
        .collect();
    serde_json::json!({ "samples": items })
}

/// WebGL2 纹理包（样本/尺寸/白点变化才请求一次）：
/// magic "PVG2" + count + 每项 { id, w, h, white_scale, hdr_len,
/// shadow_w/h/len, highlight_w/h/len } + RGBA16F + 两张 R8 蒙版。
pub fn get_textures_raw() -> Vec<u8> {
    let samples = SAMPLES.lock().unwrap().clone();
    if samples.is_empty() {
        return Vec::new();
    }
    let adj = ADJ.lock().unwrap().unwrap_or_default();
    let sdr_white = any_hdr_sdr_white();
    let mut out = Vec::new();
    out.extend_from_slice(b"PVG2");
    out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    for (id, sample) in &samples {
        let (tw, th) = thumbnail_size(sample.w, sample.h);
        let plane = plane_for(sample, *id, tw, th);
        let (pw, ph) = (plane.w as usize, plane.h as usize);
        let f16v: Vec<half::f16> = plane
            .bytes
            .chunks_exact(2)
            .map(|c| half::f16::from_bits(u16::from_le_bytes([c[0], c[1]])))
            .collect();
        let map = inv_map_for(sample, *id, &adj, sdr_white);
        let key = (*id, pw as u32, ph as u32, map.white_scale.to_bits());
        let masks = {
            let mut cache = MASK_CACHE.lock().unwrap();
            cache
                .entry(key)
                .or_insert_with(|| Arc::new(filmic::build_masks(&f16v, pw, ph, map.white_scale)))
                .clone()
        };
        let (sm, sw, sh) = masks.shadow();
        let (hm, hw, hh) = masks.highlight();
        let hdr = &plane.bytes;
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&(pw as u32).to_le_bytes());
        out.extend_from_slice(&(ph as u32).to_le_bytes());
        out.extend_from_slice(&map.white_scale.to_le_bytes());
        out.extend_from_slice(&(hdr.len() as u32).to_le_bytes());
        out.extend_from_slice(&(sw as u32).to_le_bytes());
        out.extend_from_slice(&(sh as u32).to_le_bytes());
        out.extend_from_slice(&(sm.len() as u32).to_le_bytes());
        out.extend_from_slice(&(hw as u32).to_le_bytes());
        out.extend_from_slice(&(hh as u32).to_le_bytes());
        out.extend_from_slice(&(hm.len() as u32).to_le_bytes());
        out.extend_from_slice(hdr);
        out.extend(sm.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
        out.extend(hm.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
    }
    out
}

/// SDR 缩略图：当前参数合成小尺寸 RGBA8，按二进制信封返回。
/// 信封：magic "PVT1" + u32 count + 每项 { id:i64, w:u32, h:u32, len:u32 } + RGBA 数据。
/// 前端 canvas putImageData，不编码 PNG。
pub fn get_thumbnails_raw() -> Vec<u8> {
    let samples = SAMPLES.lock().unwrap().clone();
    if samples.is_empty() {
        return Vec::new();
    }
    let adj = ADJ.lock().unwrap().unwrap_or_default();
    let sdr_white = any_hdr_sdr_white();
    let mut frames = Vec::with_capacity(samples.len());
    for (id, sample) in &samples {
        let (tw, th) = thumbnail_size(sample.w, sample.h);
        let rgba = compose_frame(sample, *id, &adj, tw, th, sdr_white);
        frames.push((*id, tw, th, rgba));
    }
    let mut out = Vec::with_capacity(8 + frames.iter().map(|(_, _, _, b)| 20 + b.len()).sum::<usize>());
    out.extend_from_slice(b"PVT1");
    out.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    for (id, w, h, rgba) in frames {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&(rgba.len() as u32).to_le_bytes());
        out.extend_from_slice(&rgba);
    }
    out
}

fn thumbnail_size(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (16, 16);
    }
    let scale = (240.0 / w.max(h) as f32).min(1.0);
    (
        ((w as f32 * scale).round() as u32).max(1),
        ((h as f32 * scale).round() as u32).max(1),
    )
}
/// 预览状态落盘（关闭设置窗 / 退出程序时调用）。
pub fn persist_to_config(app: &tauri::AppHandle) {
    let paths = snapshot_state();
    crate::nlog!("[preview] 持久化预览状态：{} 个样本", paths.len());
    let patch = crate::core::config::SettingsPatch {
        preview_samples: Some(paths),
        preview_current: Some(String::new()),
        ..Default::default()
    };
    if let Err(e) = app.state::<ConfigState>().update(patch) {
        crate::nlog_warn!("[preview] ⚠ 预览状态落盘失败: {e}");
    }
}

struct Plane {
    bytes: Vec<u8>,
    w: u32,
    h: u32,
}

fn plane_for(sample: &Sample, id: i64, dst_w: u32, dst_h: u32) -> Arc<Plane> {
    let (sw, sh) = (sample.w as usize, sample.h as usize);
    let scale = (dst_w as f32 / sw as f32).min(dst_h as f32 / sh as f32);
    let pw = ((sw as f32 * scale).round() as usize).clamp(1, dst_w as usize);
    let ph = ((sh as f32 * scale).round() as usize).clamp(1, dst_h as usize);
    let key = (id, pw as u32, ph as u32);
    if let Some(p) = PLANE_CACHE.lock().unwrap().get(&key) {
        return p.clone();
    }
    let src = &sample.bytes;
    let mut bytes = vec![0u8; pw * ph * 8];
    for y in 0..ph {
        let sy = (y * sh / ph).min(sh - 1);
        let srow = &src[sy * sw * 8..(sy + 1) * sw * 8];
        let drow = &mut bytes[y * pw * 8..(y + 1) * pw * 8];
        for x in 0..pw {
            let sx = (x * sw / pw).min(sw - 1);
            drow[x * 8..x * 8 + 8].copy_from_slice(&srow[sx * 8..sx * 8 + 8]);
        }
    }
    let plane = Arc::new(Plane {
        bytes,
        w: pw as u32,
        h: ph as u32,
    });
    PLANE_CACHE.lock().unwrap().insert(key, plane.clone());
    plane
}

fn compose_frame(
    sample: &Sample,
    id: i64,
    adj: &ToneAdj,
    dst_w: u32,
    dst_h: u32,
    sdr_white: f32,
) -> Vec<u8> {
    let plane = plane_for(sample, id, dst_w, dst_h);
    let (pw, ph) = (plane.w as usize, plane.h as usize);
    let src = &plane.bytes;
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; dw * dh * 4];
    let ox = (dw - pw) / 2;
    let oy = (dh - ph) / 2;
    let map = inv_map_for(sample, id, adj, sdr_white);
    if adj.mode == ToneMapping::Custom {
        let f16v: Vec<half::f16> = plane
            .bytes
            .chunks_exact(2)
            .map(|c| half::f16::from_bits(u16::from_le_bytes([c[0], c[1]])))
            .collect();
        let key = (id, pw as u32, ph as u32, map.white_scale.to_bits());
        let masks = {
            let mut cache = MASK_CACHE.lock().unwrap();
            cache
                .entry(key)
                .or_insert_with(|| Arc::new(filmic::build_masks(&f16v, pw, ph, map.white_scale)))
                .clone()
        };
        let mapped = filmic::tonemap_custom_with_masks(&f16v, pw, ph, adj, &masks);
        for y in 0..ph {
            let row_off = (y + oy) * dw * 4 + ox * 4;
            let drow = &mut out[row_off..row_off + pw * 4];
            for x in 0..pw {
                let p = (y * pw + x) * 4;
                let d = &mut drow[x * 4..x * 4 + 4];
                d[0] = (srgb(mapped[p].to_f32()) * 255.0).round() as u8;
                d[1] = (srgb(mapped[p + 1].to_f32()) * 255.0).round() as u8;
                d[2] = (srgb(mapped[p + 2].to_f32()) * 255.0).round() as u8;
                d[3] = 255;
            }
        }
        return out;
    }
    for y in 0..ph {
        let srow = &src[y * pw * 8..(y + 1) * pw * 8];
        let row_off = (y + oy) * dw * 4 + ox * 4;
        let drow = &mut out[row_off..row_off + pw * 4];
        for x in 0..pw {
            let px = &srow[x * 8..x * 8 + 8];
            let (mr, mg, mb) = tone_map_pixel(
                &map,
                f16_at(px, 0),
                f16_at(px, 2),
                f16_at(px, 4),
            );
            let d = &mut drow[x * 4..x * 4 + 4];
            d[0] = (srgb(mr) * 255.0).round() as u8;
            d[1] = (srgb(mg) * 255.0).round() as u8;
            d[2] = (srgb(mb) * 255.0).round() as u8;
            d[3] = 255;
        }
    }
    out
}

fn inv_map_for(sample: &Sample, id: i64, adj: &ToneAdj, sdr_white: f32) -> Arc<InvMap> {
    let key = (id, sdr_white.to_bits());
    {
        let cache = CALIB_CACHE.lock().unwrap();
        if let Some(calib) = cache.get(&key) {
            return Arc::new(assemble_inv_map(calib, adj));
        }
    }
    let f16v: Vec<half::f16> = sample
        .bytes
        .chunks_exact(2)
        .map(|c| half::f16::from_bits(u16::from_le_bytes([c[0], c[1]])))
        .collect();
    let calib = Arc::new(build_frame_calib(
        &f16v,
        sdr_white,
        1000.0,
        Some(FrameKind::Hdr),
    ));
    CALIB_CACHE.lock().unwrap().insert(key, calib.clone());
    Arc::new(assemble_inv_map(&calib, adj))
}

#[inline]
fn f16_at(px: &[u8], off: usize) -> f32 {
    half::f16::from_bits(u16::from_le_bytes([px[off], px[off + 1]])).to_f32()
}

#[inline]
fn srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn any_hdr_sdr_white() -> f32 {
    crate::core::sys::monitors::enumerate()
        .iter()
        .filter(|m| m.hdr.is_hdr)
        .map(|m| m.hdr.sdr_white_nits)
        .fold(80.0f32, f32::max)
}
