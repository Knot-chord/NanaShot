//! 生成一张 HDR JXR 测试图（仅开发/测试用）：用于验证 HDR 显示下的截图与标注。
//! 运行：cargo run --example gen_hdr_jxr

use half::f16;

fn main() {
    let (w, h) = (1920usize, 1080usize);
    let mut data = vec![f16::from_f32(0.0); w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            // 基础渐变（SDR 域）
            let mut r = 0.05 + 0.35 * fx;
            let mut g = 0.05 + 0.35 * fy;
            let mut b = 0.10 + 0.30 * (1.0 - fx);
            // 三个明显超过 SDR 白点的高光块
            let blocks = [
                (200usize, 200usize, 300usize, 300usize, 4.0f32),
                (760, 200, 300, 300, 10.0),
                (1320, 200, 300, 300, 20.0),
            ];
            for (bx, by, bw, bh, v) in blocks {
                if x >= bx && x < bx + bw && y >= by && y < by + bh {
                    r = v;
                    g = v * 0.85;
                    b = v * 0.6;
                }
            }
            data[i] = f16::from_f32(r);
            data[i + 1] = f16::from_f32(g);
            data[i + 2] = f16::from_f32(b);
            data[i + 3] = f16::from_f32(1.0);
        }
    }
    let bytes = nanashot_lib::core::encode::encode_jxr(&data, w as u32, h as u32)
        .expect("JXR 编码失败");
    let out = std::env::temp_dir().join("hdr_annotation_test.jxr");
    std::fs::write(&out, &bytes).expect("写入 JXR 失败");
    println!("{} ({} bytes)", out.display(), bytes.len());
}
