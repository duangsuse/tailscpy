//! 任务 12c：Lit 往返逐像素一致；真机设置首屏上 Palette 明显小于 Residual。
use rd::lit::{self, encode as le};

fn decode_png(path: &str) -> (Vec<u8>, usize, usize) {
    let d = png::Decoder::new(std::fs::File::open(path).unwrap());
    let mut r = d.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    let (w, h) = (info.width as usize, info.height as usize);
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..w * h * 4].to_vec(),
        png::ColorType::Rgb => buf[..w * h * 3].chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        t => panic!("不支持的 PNG 颜色类型 {t:?}"),
    };
    (rgba, w, h)
}

fn roundtrip_palette(src: &[u8], w: usize, h: usize, max_esc: f64) -> Option<usize> {
    let hist = le::histogram(src, w * 4, 0, 0, w, h, usize::MAX).unwrap();
    let raw = le::palette_raw(src, w * 4, 0, 0, w, h, &hist, max_esc)?;
    let z = le::zstd_encode(&raw, 3);
    let back = lit::palette_decode(&lit::zstd_decode(&z).unwrap(), w, h).unwrap();
    for i in 0..w * h { assert_eq!(&back[i * 4..i * 4 + 3], &src[i * 4..i * 4 + 3], "像素 {i} 不一致") }
    Some(z.len())
}
fn roundtrip_residual(src: &[u8], w: usize, h: usize) -> usize {
    let z = le::zstd_encode(&le::residual_raw(src, w * 4, 0, 0, w, h), 3);
    let back = lit::residual_decode(&lit::zstd_decode(&z).unwrap(), w, h).unwrap();
    for i in 0..w * h { assert_eq!(&back[i * 4..i * 4 + 3], &src[i * 4..i * 4 + 3]) }
    z.len()
}

fn lcg(seed: &mut u32) -> u32 { *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223); *seed >> 8 }

#[test] fn palette_roundtrip_synthetic_with_runs_copies_and_escapes() {
    let (w, h) = (97, 61);
    let mut s = 7u32;
    // 300 种颜色：前 40 种高频（文字 / 底色），其余低频 → 触发转义
    let cols: Vec<[u8; 3]> = (0..300).map(|_| { let v = lcg(&mut s); [v as u8, (v >> 8) as u8, (v >> 16) as u8] }).collect();
    let mut img = vec![255u8; w * h * 4];
    for y in 0..h { for x in 0..w {
        let k = if y % 7 == 3 && x > 0 { 0 } else if lcg(&mut s) % 50 == 0 { 40 + lcg(&mut s) as usize % 260 } else { (x / 9 + y / 5) % 40 };
        img[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&cols[k]);
    } }
    for y in 20..30 { let (a, b) = img.split_at_mut(y * w * 4); b[..w * 4].copy_from_slice(&a[(y - 1) * w * 4..y * w * 4]) }   // 整行复制上一行
    assert!(roundtrip_palette(&img, w, h, 0.2).is_some());
    roundtrip_residual(&img, w, h);
    // 纯色、单列、单行
    assert!(roundtrip_palette(&vec![9u8; 4 * 5 * 4], 4, 5, 0.0).is_some());
    assert!(roundtrip_palette(&img[..w * 4], w, 1, 0.2).is_some());
}

#[test] fn settings_home_palette_beats_residual() {
    let (img, w, h) = decode_png(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/settings-home.png"));
    let (mut pal, mut res) = (0usize, 0usize);
    // 按 64 行条带分别编码（与编码器的 strip_rows 一致）
    for y0 in (0..h).step_by(64) {
        let hh = 64.min(h - y0); let s = &img[y0 * w * 4..(y0 + hh) * w * 4];
        res += roundtrip_residual(s, w, hh);
        pal += roundtrip_palette(s, w, hh, 0.05).unwrap_or(usize::MAX / 1000);
    }
    println!("设置首屏 {w}x{h}：Palette {pal} B，Residual {res} B（{:.1}×）", res as f64 / pal as f64);
    assert!(pal * 4 < res * 3, "Palette {pal} 不明显小于 Residual {res}");   // 实测 81 KB vs 141 KB（1.7×），文字抗锯齿边缘占大头
}

#[test] #[ignore] fn palette_stats() {
    let (img, w, h) = decode_png(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/settings-home.png"));
    let (mut tok, mut plain, mut fail, mut res) = (0, 0, 0, 0);
    for y0 in (0..h).step_by(64) {
        let hh = 64.min(h - y0); let s = &img[y0 * w * 4..(y0 + hh) * w * 4];
        let hist = le::histogram(s, w * 4, 0, 0, w, hh, usize::MAX).unwrap();
        let r = roundtrip_residual(s, w, hh); res += r;
        match le::palette_raw(s, w * 4, 0, 0, w, hh, &hist, 0.05) {
            None => { fail += 1; tok += r; plain += r; println!("y0={y0} colors={} 回退", hist.len()) }
            Some(raw) => {
                tok += le::zstd_encode(&raw, 3).len();
                // 旧格式：索引平面原样
                let mut cols: Vec<_> = hist.iter().map(|(&c, &n)| (c, n)).collect(); cols.sort_by(|a, b| b.1.cmp(&a.1)); cols.truncate(255);
                let m: std::collections::HashMap<u32, u8> = cols.iter().enumerate().map(|(i, c)| (c.0, i as u8)).collect();
                let idx: Vec<u8> = s.chunks(4).map(|p| *m.get(&((p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32)).unwrap_or(&255)).collect();
                plain += le::zstd_encode(&idx, 3).len() + 3 * cols.len();
            }
        }
    }
    println!("token {tok}  plain {plain}  residual {res}  回退条带 {fail}");
}
