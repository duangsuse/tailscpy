//! 语料录制目录（manifest.json / events.jsonl / frames.idx / frames.bin）的读取与逐帧重放。
//! 格式见 session/src/rec.rs；与 huoj e2e 录制器（Recorder.kt）同格式。

use flate2::read::ZlibDecoder;
use serde_json::Value;
use std::io::Read;
use std::path::Path;

pub struct Rec { pub seq: u32, pub t: u32, pub kind: u8, pub raw_len: usize, pub z: Vec<u8> }

pub struct Trace {
    pub name: String,
    pub w: usize,
    pub h: usize,
    pub recs: Vec<Rec>,
}

fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }

impl Trace {
    pub fn recs_len(&self) -> usize { self.recs.len() }
    pub fn load(dir: &Path) -> Result<Trace, String> {
        let e = |what: &str, x: &dyn std::fmt::Display| format!("{}: {what}: {x}", dir.display());
        let manifest: Value = serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).map_err(|x| e("读 manifest.json", &x))?).map_err(|x| e("解析 manifest.json", &x))?;
        let dim = |k: &str| manifest[k].as_u64().filter(|&v| v > 0).map(|v| v as usize).ok_or_else(|| e("manifest 缺字段", &k));
        let (w, h) = (dim("w")?, dim("h")?);
        let idx = std::fs::read(dir.join("frames.idx")).map_err(|x| e("读 frames.idx", &x))?;
        let bin = std::fs::read(dir.join("frames.bin")).map_err(|x| e("读 frames.bin", &x))?;
        let mut recs = Vec::new();
        for c in idx.chunks_exact(16) {
            let (seq, t) = (u32le(c, 0), u32le(c, 4));
            let off = u64::from_le_bytes(c[8..16].try_into().unwrap()) as usize;
            if off + 13 > bin.len() { return Err(e("frames.idx 偏移越界", &off)); }
            let (kind, raw_len, zl) = (bin[off + 4], u32le(&bin, off + 5) as usize, u32le(&bin, off + 9) as usize);
            if u32le(&bin, off) != seq || off + 13 + zl > bin.len() { return Err(e("frames.bin 记录与索引不符 seq", &seq)); }
            recs.push(Rec { seq, t, kind, raw_len, z: bin[off + 13..off + 13 + zl].to_vec() });
        }
        // 名字 = 最后三级路径（<包>/<场景>/<批次>），便于报表辨认
        let comps: Vec<_> = dir.components().rev().take(3).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let name = comps.into_iter().rev().collect::<Vec<_>>().join("/");
        Ok(Trace { name, w, h, recs })
    }
}

/// 逐条应用，`cur` 始终是编码线程那一刻拿到的整屏 RGBA。
pub struct Replay<'a> { tr: &'a Trace, cur: Vec<u8>, next: usize, raw: Vec<u8> }

impl<'a> Replay<'a> {
    pub fn new(tr: &'a Trace) -> Self { Replay { tr, cur: vec![0; tr.w * tr.h * 4], next: 0, raw: Vec::new() } }

    /// 当前屏转成 0xAARRGGBB（复用 `out` 的容量：每帧 2.6 MB 的新分配会走 mmap + 缺页，多线程时互相抢内存锁）。
    pub fn cur_px_into(&self, out: &mut Vec<u32>) {
        out.clear();
        out.extend(self.cur.chunks_exact(4).map(|c| 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32));
    }

    pub fn advance(&mut self) -> Result<Option<(u32, u32)>, String> {
        let Some(r) = self.tr.recs.get(self.next) else { return Ok(None) };
        self.next += 1;
        let mut raw = std::mem::take(&mut self.raw);
        raw.clear();
        raw.reserve(r.raw_len);
        ZlibDecoder::new(&r.z[..]).read_to_end(&mut raw).map_err(|x| format!("seq {} 解压失败: {x}", r.seq))?;
        if raw.len() != r.raw_len { return Err(format!("seq {} 长度不符", r.seq)); }
        let rb = self.tr.w * 4;
        if r.kind == 0 {
            if raw.len() != self.cur.len() { return Err(format!("seq {} 整帧大小不符", r.seq)); }
            self.cur.copy_from_slice(&raw);
        } else {
            let mut p = 0;
            while p < raw.len() {
                if p + 4 > raw.len() { return Err(format!("seq {} 增量截断", r.seq)); }
                let y0 = u16::from_be_bytes([raw[p], raw[p + 1]]) as usize;
                let n = u16::from_be_bytes([raw[p + 2], raw[p + 3]]) as usize;
                p += 4;
                if p + n * rb > raw.len() || (y0 + n) * rb > self.cur.len() { return Err(format!("seq {} 增量越界", r.seq)); }
                self.cur[y0 * rb..(y0 + n) * rb].copy_from_slice(&raw[p..p + n * rb]);
                p += n * rb;
            }
        }
        let out = (r.seq, r.t);
        self.raw = raw;
        Ok(Some(out))
    }
}
