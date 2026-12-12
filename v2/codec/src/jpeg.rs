//! 有损图片字面量（S2）：JPEG 编 / 解。解码走 jpeg-decoder 的标量路径，B 与 A 逐位相同。
//!
//! 线上格式（`LIT` 编码器 id 4 的载荷）：`[质量 q][JPEG 去掉 SOI / APP0 / DQT / DHT]`。量化表与哈夫曼表只取决于 q
//! （jpeg-encoder 0.7 的标准表、4:2:0、不做哈夫曼优化），两端用同一个 crate 现场生成：滚动时每帧每张缩略图露出一条，
//! 每条省约 600 字节表头。

use std::cell::RefCell;
use std::collections::HashMap;

use crate::ops::DecodeError;

/// 编码一张图（RGB 每像素 3 字节），返回 (完整 JPEG)。
fn encode_full(rgb: &[u8], w: usize, h: usize, q: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = jpeg_encoder::Encoder::new(&mut out, q);
    e.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_2_0);
    e.encode(rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb).expect("jpeg 编码");
    out
}

/// 把 SOS 之前的标记段切开：返回 (段列表 (标记, 整段字节), SOS 起的剩余字节)。
fn segments(j: &[u8]) -> Option<(Vec<(u8, &[u8])>, &[u8])> {
    if j.len() < 4 || j[0] != 0xFF || j[1] != 0xD8 {
        return None;
    }
    let mut p = 2;
    let mut segs = Vec::new();
    while p + 4 <= j.len() {
        if j[p] != 0xFF {
            return None;
        }
        let m = j[p + 1];
        if m == 0xDA {
            return Some((segs, &j[p..]));
        }
        let len = u16::from_be_bytes([j[p + 2], j[p + 3]]) as usize;
        let end = p + 2 + len;
        if end > j.len() {
            return None;
        }
        segs.push((m, &j[p..end]));
        p = end;
    }
    None
}

const DQT: u8 = 0xDB;
const DHT: u8 = 0xC4;
const APP0: u8 = 0xE0;

thread_local! {
    static TABLES: RefCell<HashMap<u8, Vec<u8>>> = RefCell::new(HashMap::new());
}

/// 质量 q 的 DQT + DHT 段（按原顺序拼接）。
fn tables(q: u8) -> Vec<u8> {
    TABLES.with(|t| {
        t.borrow_mut()
            .entry(q)
            .or_insert_with(|| {
                let j = encode_full(&[128u8; 16 * 16 * 3], 16, 16, q);
                let (segs, _) = segments(&j).expect("模板 JPEG");
                segs.iter().filter(|(m, _)| *m == DQT || *m == DHT).flat_map(|(_, b)| b.iter().copied()).collect()
            })
            .clone()
    })
}

/// 编码为线上载荷（不含 LIT 编码器 id 字节）。
pub fn encode(rgb: &[u8], w: usize, h: usize, q: u8) -> Vec<u8> {
    let j = encode_full(rgb, w, h, q);
    let (segs, rest) = segments(&j).expect("jpeg-encoder 输出");
    debug_assert_eq!(segs.iter().filter(|(m, _)| *m == DQT || *m == DHT).flat_map(|(_, b)| b.iter().copied()).collect::<Vec<u8>>(), tables(q));
    let mut out = Vec::with_capacity(j.len());
    out.push(q);
    for (m, b) in segs {
        if m != DQT && m != DHT && m != APP0 {
            out.extend_from_slice(b);
        }
    }
    out.extend_from_slice(rest);
    out
}

/// 解出 lw×lh 的像素（alpha=255）。尺寸不符 / 格式不认识都算错误（A 请求整屏重发）。
pub fn decode(data: &[u8], lw: usize, lh: usize) -> Result<Vec<u32>, DecodeError> {
    let (&q, body) = data.split_first().ok_or(DecodeError::Truncated)?;
    if q == 0 || q > 100 {
        return Err(DecodeError::Lit(format!("jpeg 质量 {q}")));
    }
    let mut full = Vec::with_capacity(body.len() + 700);
    full.extend_from_slice(&[0xFF, 0xD8]);
    full.extend_from_slice(&tables(q));
    full.extend_from_slice(body);
    let mut d = jpeg_decoder::Decoder::new(&full[..]);
    let px = d.decode().map_err(|e| DecodeError::Lit(format!("jpeg: {e}")))?;
    let info = d.info().ok_or_else(|| DecodeError::Lit("jpeg: 没有头".into()))?;
    if info.width as usize != lw || info.height as usize != lh {
        return Err(DecodeError::Lit(format!("jpeg 尺寸 {}x{}，期望 {lw}x{lh}", info.width, info.height)));
    }
    let n = lw * lh;
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 if px.len() == n * 3 => Ok(px.chunks_exact(3).map(|c| crate::pix(c[0], c[1], c[2])).collect()),
        jpeg_decoder::PixelFormat::L8 if px.len() == n => Ok(px.iter().map(|&g| crate::pix(g, g, g)).collect()),
        f => Err(DecodeError::Lit(format!("jpeg 像素格式 {f:?}"))),
    }
}
