//! 对照编码器：**无运动补偿**的「脏区 + 通用压缩器」（RDP / VNC 风格），和活镜用同一口径计字节
//! （17 B 帧头 + 每个矩形 tag、四个坐标 varint、长度 varint、载荷）。
//!   hj-bench --rect <压缩器> <trace 目录>     压缩器：none | zstd<级别> | lz4 | deflate<级别>
//! 每帧与上一帧比：变化的行（间隙 ≤ GAP 行并成一段）× 该段内变化像素的包围列区间 = 一个矩形；
//! 矩形按行拼成 RGB 字节流，整块交给压缩器。解码端解压后贴回，逐帧与源比对（0px）。
//! stdout 打一行 JSON：帧数、总字节、编码 / 解码 CPU 微秒、不一致帧数。

use std::io::Write;
use std::time::Instant;

use crate::trace::{Replay, Trace};

const GAP: usize = 2;

#[derive(Clone, Copy, Debug)]
pub enum Comp { None, Zstd(i32), Lz4, Deflate(u32) }

impl Comp {
    pub fn parse(s: &str) -> Option<Comp> {
        Some(match s {
            "none" => Comp::None,
            "lz4" => Comp::Lz4,
            _ if s.starts_with("zstd") => Comp::Zstd(s[4..].parse().ok()?),
            _ if s.starts_with("deflate") => Comp::Deflate(s[7..].parse().ok()?),
            _ => return None,
        })
    }
    fn pack(self, raw: &[u8]) -> Vec<u8> {
        match self {
            Comp::None => raw.to_vec(),
            Comp::Zstd(l) => zstd::bulk::compress(raw, l).unwrap(),
            Comp::Lz4 => lz4_flex::block::compress(raw),
            Comp::Deflate(l) => {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(l));
                e.write_all(raw).unwrap();
                e.finish().unwrap()
            }
        }
    }
    fn unpack(self, z: &[u8], raw_len: usize) -> Vec<u8> {
        match self {
            Comp::None => z.to_vec(),
            Comp::Zstd(_) => zstd::bulk::decompress(z, raw_len).unwrap(),
            Comp::Lz4 => lz4_flex::block::decompress(z, raw_len).unwrap(),
            Comp::Deflate(_) => {
                let mut d = flate2::read::DeflateDecoder::new(z);
                let mut o = Vec::with_capacity(raw_len);
                std::io::Read::read_to_end(&mut d, &mut o).unwrap();
                o
            }
        }
    }
}

fn varint_len(v: usize) -> usize { let mut n = 1; let mut v = v >> 7; while v > 0 { n += 1; v >>= 7; } n }

pub fn run(tr: &Trace, comp: Comp) -> String {
    let (w, h) = (tr.w, tr.h);
    let mut rep = Replay::new(tr);
    let mut cur: Vec<u32> = Vec::new();
    let mut prev = vec![0xFF00_0000u32; w * h];
    let mut dec_fb = prev.clone();
    let (mut frames, mut bytes, mut enc_us, mut dec_us, mut bad) = (0u64, 0u64, 0u128, 0u128, 0u64);
    while let Some(_) = rep.advance().expect("trace 读取失败") {
        rep.cur_px_into(&mut cur);
        let t0 = Instant::now();
        // 变化行 → 段
        let mut rects: Vec<[usize; 4]> = Vec::new();
        let mut y = 0;
        while y < h {
            let row = |yy: usize| (&cur[yy * w..(yy + 1) * w], &prev[yy * w..(yy + 1) * w]);
            let span = |yy: usize| { let (a, b) = row(yy); let l = a.iter().zip(b).position(|(p, q)| p != q); l.map(|l| (l, w - a.iter().rev().zip(b.iter().rev()).position(|(p, q)| p != q).unwrap())) };
            if let Some((mut x0, mut x1)) = span(y) {
                let (mut y1, mut gap) = (y, 0);
                let mut yy = y + 1;
                while yy < h && gap <= GAP {
                    if let Some((a, b)) = span(yy) { x0 = x0.min(a); x1 = x1.max(b); y1 = yy; gap = 0; } else { gap += 1; }
                    yy += 1;
                }
                rects.push([x0, y, x1 - x0, y1 - y + 1]);
                y = y1 + 1;
            } else { y += 1; }
        }
        let mut msgs: Vec<([usize; 4], usize, Vec<u8>)> = Vec::new();
        for r in &rects {
            let mut raw = Vec::with_capacity(r[2] * r[3] * 3);
            for yy in r[1]..r[1] + r[3] {
                for &p in &cur[yy * w + r[0]..yy * w + r[0] + r[2]] { raw.extend_from_slice(&[(p & 0xFF) as u8, (p >> 8 & 0xFF) as u8, (p >> 16 & 0xFF) as u8]); }
            }
            let n = raw.len();
            msgs.push((*r, n, comp.pack(&raw)));
        }
        enc_us += t0.elapsed().as_micros();
        if !msgs.is_empty() {
            bytes += 17 + msgs.iter().map(|(r, _, z)| 1 + r.iter().map(|&v| varint_len(v)).sum::<usize>() + varint_len(z.len()) + z.len()).sum::<usize>() as u64;
        }
        let t1 = Instant::now();
        for (r, n, z) in &msgs {
            let raw = comp.unpack(z, *n);
            let mut o = 0;
            for yy in r[1]..r[1] + r[3] {
                for x in r[0]..r[0] + r[2] { dec_fb[yy * w + x] = 0xFF00_0000 | (raw[o + 2] as u32) << 16 | (raw[o + 1] as u32) << 8 | raw[o] as u32; o += 3; }
            }
        }
        dec_us += t1.elapsed().as_micros();
        if dec_fb != cur { bad += 1; }
        frames += 1;
        std::mem::swap(&mut prev, &mut cur);
    }
    format!("{{\"codec\":\"rect+{comp:?}\",\"trace\":\"{}\",\"frames\":{frames},\"bytes\":{bytes},\"enc_us\":{enc_us},\"dec_us\":{dec_us},\"mismatch\":{bad}}}", tr.name)
}
