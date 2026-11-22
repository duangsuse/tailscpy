//! B 端编码器（40 §1、§4、§6、§7）：**对“A 已有的内容”求差**，不是对上一帧。
//!
//! M1 的简化（90 §M1）：一个临时页、整屏一个 `Fixed` 区域；原地变化暂直接写画布（`Overlay` 在 M2 任务 20）。
//! A 的状态 = 每行 hash 表 + 一份影子画布（源像素）。下行是一条有序流，发出去的就算 A 已有，所以不用等确认。
//!
//! 流程：push_frame（只拷变化行）→ encode：重算脏行 hash → “A 缺的行”→ 连续缺行成横带 →
//! 逐列比对定左右界 → 按条带分类编码（Fill / Palette / Residual），A11y 图片矩形经像素确认后走 JPEG。
//! **不读墙钟、不做 I/O**：时间不进来，同一输入序列产出完全相同的 Op。

use crate::dec::{LAYER_BG, LAYER_LIT};
use crate::hash::{fold, row_hash_masked, row_info, Mask};
use crate::lit::encode as le;
use crate::lit::FxMap;
use crate::params::Params;
use crate::region::column_mask;
use crate::wire::*;

pub struct Encoder {
    pub w: usize,
    pub h: usize,
    cur: Vec<u8>,
    shadow: Vec<u8>,
    cur_hash: Vec<u64>,
    cur_info: Vec<u32>,
    stale: Vec<bool>,
    a_hash: Vec<u64>,
    a_valid: Vec<bool>,
    layer: Vec<u8>,
    mask: Mask,
    mask_sb: u32,
    hints: Vec<Rect>,
    defer_since: Option<u64>,
}

/// `defer`：有“像素上像照片、但 A11y 还没确认”的条带被压后了（图片先别当无损发），调用方过一会儿要再编一次
pub struct Out { pub ops: Vec<Op>, pub rows: u32, pub defer: bool }

impl Encoder {
    pub fn new(w: usize, h: usize) -> Encoder {
        Encoder {
            w, h, cur: vec![0; w * h * 4], shadow: vec![0; w * h * 4], cur_hash: vec![0; h], cur_info: vec![0; h], stale: vec![true; h],
            a_hash: vec![0; h], a_valid: vec![false; h], layer: vec![0; w * h], mask: Mask::full(w as u32), mask_sb: 0, hints: vec![], defer_since: None,
        }
    }

    /// A 的缓存作废（新会话 / `Resync` / `Welcome{Reset}`）：之后整屏都是“缺”的。
    pub fn reset_a(&mut self) {
        self.a_valid.fill(false); self.layer.fill(0); self.shadow.fill(0);
    }

    /// A11y 给的图片矩形提案（屏幕像素）。只是提案：要过像素确认才会走 JPEG。
    pub fn set_hints(&mut self, h: Vec<Rect>) { self.hints = h }

    /// 拷入最新一帧（stride = 每行字节数）。只拷变化的行并标记 hash 过期；返回变化行数。
    pub fn push_frame(&mut self, frame: &[u8], stride: usize) -> usize {
        let rb = self.w * 4; let mut n = 0;
        for y in 0..self.h {
            let s = &frame[y * stride..y * stride + rb]; let d = &mut self.cur[y * rb..(y + 1) * rb];
            if s != d { d.copy_from_slice(s); self.stale[y] = true; n += 1 }
        }
        n
    }

    pub fn cur(&self) -> &[u8] { &self.cur }

    /// 当前帧几乎是纯色（受保护内容 / App 没拉起来 → `Fault{BlankFrame}`，40 §11）
    pub fn is_blank(&self) -> bool {
        let rb = self.w * 4; let first = &self.cur[..4];
        self.cur.chunks_exact(4).all(|p| p == first) && rb > 0
    }

    fn sync_mask(&mut self, sb: u32) {
        if sb == self.mask_sb { return }
        self.mask = column_mask(self.w as u32, sb, &[]); self.mask_sb = sb;
        // hash 定义变了：A 已有的行按影子画布重算，不用重发
        let rb = self.w * 4;
        for y in 0..self.h { if self.a_valid[y] { self.a_hash[y] = row_hash_masked(&self.shadow[y * rb..(y + 1) * rb], &self.mask) } self.stale[y] = true }
    }

    /// 像素确认：A11y 说是图片，像素上也要“颜色多、几乎没有长游程”。
    fn is_photo(&self, r: &Rect, p: &Params) -> bool {
        let rb = self.w * 4; let (w, h) = (r.w as usize, r.h as usize);
        let step = (((w * h) as f64 / 4096.0).sqrt().ceil() as usize).max(1);
        let mut set: FxMap<u32, ()> = FxMap::default(); let (mut n, mut eq) = (0u32, 0u32);
        let mut y = 0;
        while y < h {
            let mut x = 0;
            while x + 1 < w {
                let o = (r.y as usize + y) * rb + (r.x as usize + x) * 4;
                let c = u32::from_le_bytes([self.cur[o], self.cur[o + 1], self.cur[o + 2], 0]);
                let c2 = u32::from_le_bytes([self.cur[o + 4], self.cur[o + 5], self.cur[o + 6], 0]);
                set.insert(c, ()); n += 1; if c == c2 { eq += 1 }
                x += step;
            }
            y += step;
        }
        n >= 16 && set.len() as f64 >= p.get("img_min_colors") * (n as f64 / 4096.0).min(1.0) && (eq as f64) < 0.5 * n as f64
    }

    fn rect_differs(&self, r: &Rect) -> bool {
        let rb = self.w * 4;
        (r.y..r.y + r.h).any(|y| {
            let y = y as usize;
            !self.a_valid[y] || self.cur[y * rb + r.x as usize * 4..y * rb + (r.x + r.w) as usize * 4] != self.shadow[y * rb + r.x as usize * 4..y * rb + (r.x + r.w) as usize * 4]
        })
    }

    fn jpeg(&self, r: &Rect, q: u8) -> Vec<u8> {
        let rb = self.w * 4; let mut rgb = Vec::with_capacity((r.w * r.h * 3) as usize);
        for y in r.y..r.y + r.h { let o = y as usize * rb + r.x as usize * 4; for px in self.cur[o..o + r.w as usize * 4].chunks_exact(4) { rgb.extend_from_slice(&px[..3]) } }
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, q).encode(&rgb, r.w as u16, r.h as u16, jpeg_encoder::ColorType::Rgb).expect("jpeg 编码");
        out
    }

    /// `defer_photo`：颜色多得放弃直方图（像照片）的条带返回 None，由调用方压后
    fn lit_rect(&self, x: usize, y: usize, w: usize, h: usize, level: i32, defer_photo: bool) -> Option<Op> {
        let rb = self.w * 4; let dst = Dst { region: 0, x: x as u32, y: y as u32, w: w as u32, h: h as u32 };
        let hist = le::histogram(&self.cur, rb, x, y, w, h, 4096);
        if hist.is_none() && defer_photo { return None }
        Some(match hist {
            Some(m) if m.len() == 1 => { let c = *m.keys().next().unwrap(); Op::Fill { dst, color: [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255] } }
            Some(m) if m.len() <= 256 => {
                let raw = le::palette_raw(&self.cur, rb, x, y, w, h, &m, 1.0).expect("palette");
                Op::Lit { dst, enc: LitEnc::Palette, dict: None, data: le::zstd_encode(&raw, level) }
            }
            Some(m) => {
                // 颜色多：Palette+转义 与 Residual 两种都编，取小（40 §6）
                let res = le::zstd_encode(&le::residual_raw(&self.cur, rb, x, y, w, h), level);
                match le::palette_raw(&self.cur, rb, x, y, w, h, &m, 0.03) {
                    Some(raw) => { let pal = le::zstd_encode(&raw, level); if pal.len() <= res.len() { Op::Lit { dst, enc: LitEnc::Palette, dict: None, data: pal } } else { Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: res } } }
                    None => Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: res },
                }
            }
            None => Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: le::zstd_encode(&le::residual_raw(&self.cur, rb, x, y, w, h), level) },
        })
    }

    /// 这个矩形里 A 现在是不是全是无损内容（没有有损像素，且已经写过）：晚到的 A11y 图片提案据此决定要不要改发 JPEG
    fn rect_lossless_known(&self, r: &Rect) -> bool {
        (r.y..r.y + r.h).all(|y| { let o = y as usize * self.w + r.x as usize; self.layer[o..o + r.w as usize].iter().all(|&l| l == LAYER_BG) })
    }

    /// 条带 [y0,y1) × 列 [xa,xb) 内真正不同的像素 → 若干紧矩形（照 mm1 rects）：
    /// 逐列 OR 出差异列，按 ≥ gap 的空列切段，每段再收紧上下界。没写过的行整行算不同。
    fn tight_rects(&self, xa: usize, xb: usize, y0: usize, y1: usize, gap: usize) -> Vec<(usize, usize, usize, usize)> {
        let rb = self.w * 4;
        let mut col = vec![false; xb - xa];
        let mut rowd = vec![false; y1 - y0];
        for y in y0..y1 {
            if !self.a_valid[y] { col.fill(true); rowd[y - y0] = true; continue }
            let (c, s) = (&self.cur[y * rb + xa * 4..y * rb + xb * 4], &self.shadow[y * rb + xa * 4..y * rb + xb * 4]);
            if c == s { continue }
            rowd[y - y0] = true;
            for (i, (a, b)) in c.chunks_exact(4).zip(s.chunks_exact(4)).enumerate() { if a[..3] != b[..3] { col[i] = true } }
        }
        let mut segs: Vec<(usize, usize)> = vec![];
        let mut x = 0;
        while x < col.len() {
            if !col[x] { x += 1; continue }
            let a = x; let mut e = x; while x < col.len() && (col[x] || (x - e) < gap) { if col[x] { e = x } x += 1 }
            segs.push((xa + a, xa + e + 1));
        }
        let mut out = vec![];
        for (a, b) in segs {
            let d = |y: usize| !self.a_valid[y] || self.cur[y * rb + a * 4..y * rb + b * 4] != self.shadow[y * rb + a * 4..y * rb + b * 4];
            let Some(t) = (y0..y1).find(|&y| rowd[y - y0] && d(y)) else { continue };
            let bt = (y0..y1).rev().find(|&y| rowd[y - y0] && d(y)).unwrap() + 1;
            out.push((a, t, b, bt));
        }
        out
    }

    /// 找整屏竖直位移：缺行里有信息量的行按行 hash 到 A 已有行里投票，取票最多的 dy，再逐行精确确认。
    /// 返回 (目标 y0, 源 y0, 行数) 的连续段。
    fn find_motion(&self, missing: &[bool], p: &Params) -> Option<Vec<(usize, usize, usize)>> {
        let (w, h, rb) = (self.w, self.h, self.w * 4);
        let edge = (p.get("motion_edge_px") as usize).min(w / 4);
        let mut idx: FxMap<u64, u32> = FxMap::default();   // A 已有行的 hash → 行号（重复 hash 的行不参与：纯色 / 重复条目会伪匹配）
        let mut dup: FxMap<u64, ()> = FxMap::default();
        for y in 0..h { if self.a_valid[y] { if idx.insert(self.a_hash[y], y as u32).is_some() { dup.insert(self.a_hash[y], ()); } } }
        let mut votes: FxMap<i32, u32> = FxMap::default(); let mut informative = 0u32;
        for y in 0..h {
            if !missing[y] || self.cur_info[y] < 4 { continue }
            informative += 1;
            let hh = self.cur_hash[y];
            if dup.contains_key(&hh) { continue }
            if let Some(&sy) = idx.get(&hh) { let dy = sy as i32 - y as i32; if dy != 0 { *votes.entry(dy).or_insert(0) += 1 } }
        }
        let (&dy, &n) = votes.iter().max_by_key(|(&d, &n)| (n, -d.abs()))?;
        if n < 4 || (n as f64) < 0.15 * informative as f64 { return None }
        // 逐行精确确认：目标行 y 的内容 == A 已有的第 y+dy 行（右缘 edge 列不比）
        let ok = |y: usize| -> bool {
            let sy = y as i32 + dy; if sy < 0 || sy >= h as i32 || !self.a_valid[sy as usize] || !missing[y] { return false }
            let sy = sy as usize; self.cur[y * rb..y * rb + (w - edge) * 4] == self.shadow[sy * rb..sy * rb + (w - edge) * 4]
        };
        let min_run = (p.get("motion_min_rows") as usize).max(1);
        let mut out = vec![]; let mut y = 0;
        while y < h {
            if !ok(y) { y += 1; continue }
            let a = y; while y < h && ok(y) { y += 1 }
            if y - a >= min_run { out.push((a, (a as i32 + dy) as usize, y - a)) }
        }
        if out.is_empty() { None } else { Some(out) }
    }

    /// 把 Copy 记进 A 的状态（影子画布 / 行 hash / 层），与 A 端 `Canvas` 的 Copy 语义一致（源取应用前的内容）
    fn apply_copies(&mut self, copies: &[(usize, usize, usize)]) {
        let (w, rb) = (self.w, self.w * 4);
        // 按 Op 顺序逐个应用（与 A 一致）；每段内部 memmove
        for &(d0, s0, n) in copies {
            if d0 > s0 { for r in (0..n).rev() { self.copy_row(s0 + r, d0 + r, rb, w) } } else { for r in 0..n { self.copy_row(s0 + r, d0 + r, rb, w) } }
        }
    }
    fn copy_row(&mut self, s: usize, d: usize, rb: usize, w: usize) {
        self.shadow.copy_within(s * rb..(s + 1) * rb, d * rb);
        self.layer.copy_within(s * w..(s + 1) * w, d * w);
        self.a_hash[d] = self.a_hash[s]; self.a_valid[d] = self.a_valid[s];
    }

    /// 编一帧：返回要发的 Op（没有缺的就是空）。同时把这些 Op 记入 A 的状态。
    pub fn encode(&mut self, p: &Params, now_ms: u64) -> Out {
        self.sync_mask(p.get("sb_w") as u32);
        let (w, h, rb) = (self.w, self.h, self.w * 4);
        let level = p.get("zstd_level") as i32; let strip = (p.get("strip_rows") as usize).max(1);
        for y in 0..h { if self.stale[y] {
            let r = &self.cur[y * rb..(y + 1) * rb];
            self.cur_hash[y] = row_hash_masked(r, &self.mask); self.cur_info[y] = row_info(r, &self.mask); self.stale[y] = false } }
        let mut missing: Vec<bool> = (0..h).map(|y| !self.a_valid[y] || self.a_hash[y] != self.cur_hash[y]).collect();
        let any_missing = missing.iter().any(|&m| m);

        // 整屏竖直位移补偿（照 mm1 find_motion）：A 已有内容整体平移了 dy → 先发 Copy，剩下的差异再走字面量。
        // 只接受逐字节精确的行（右缘 motion_edge_px 列除外，那里是滚动条滑块，由后面的差分补）
        let mut ops: Vec<Op> = vec![];
        if p.get("motion_copy") > 0.5 && missing.iter().filter(|&&m| m).count() >= p.get("motion_min_rows") as usize {
            if let Some(copies) = self.find_motion(&missing, p) {
                for &(dy0, sy0, n) in &copies {
                    ops.push(Op::Copy { src: Src::Canvas { page: 1, region: 0, x: 0, y: sy0 as u32 }, dst: Dst { region: 0, x: 0, y: dy0 as u32, w: w as u32, h: n as u32 } });
                }
                self.apply_copies(&copies);
                for y in 0..h { missing[y] = !self.a_valid[y] || self.a_hash[y] != self.cur_hash[y] }
            }
        }

        // 连续缺行 → 横带（只用于行段与图片切分；列界在条带内逐段求，见 tight_rects）
        let mut bands: Vec<(usize, usize, usize, usize)> = vec![];   // y0, y1, x0, x1
        let mut y = 0;
        while y < h {
            if !missing[y] { y += 1; continue }
            let y0 = y; while y < h && missing[y] { y += 1 }
            let any = (y0..y).any(|yy| !self.a_valid[yy] || self.cur[yy * rb..(yy + 1) * rb] != self.shadow[yy * rb..(yy + 1) * rb]);
            if any { bands.push((y0, y, 0, w)) }
            else { for yy in y0..y { self.a_hash[yy] = self.cur_hash[yy]; self.a_valid[yy] = true } }   // 只有被掩掉的列变了
        }

        // 图片：A11y 提案 + 像素确认 + 确实有变化
        let mut images: Vec<Rect> = vec![];
        if p.get("img_lossy") > 0.5 {
            for hnt in self.hints.clone() {
                let r = Rect { x: hnt.x.min(w as u32), y: hnt.y.min(h as u32), w: hnt.w.min((w as u32).saturating_sub(hnt.x)), h: hnt.h.min((h as u32).saturating_sub(hnt.y)) };
                if r.w == 0 || r.h == 0 || r.w * r.h < p.get("img_min_area") as u32 { continue }
                let hit = bands.iter().any(|b| (b.0 as u32) < r.y + r.h && (b.1 as u32) > r.y) && self.rect_differs(&r);
                // A11y 晚到：这块已经按无损发过了，确认是照片就改发 JPEG（只损失省流，不出错图，50/60 规则 1）
                let late = !hit && self.rect_lossless_known(&r);
                if !(hit || late) || !self.is_photo(&r, p) { continue }
                if !images.iter().any(|i| i.x < r.x + r.w && r.x < i.x + i.w && i.y < r.y + r.h && r.y < i.y + i.h) { images.push(r) }
            }
        }

        if bands.is_empty() && images.is_empty() { return Out { ops: vec![], rows: 0, defer: false } }
        let _ = any_missing;
        let defer_ms = p.get("img_defer_ms") as u64;
        let defer_on = p.get("img_lossy") > 0.5 && defer_ms > 0 && now_ms.saturating_sub(*self.defer_since.get_or_insert(now_ms)) < defer_ms;
        let mut deferred = vec![false; h];
        let gap = p.get("rect_gap_px") as usize;
        for &(y0, y1, x0, x1) in &bands {
            let mut cuts = vec![y0, y1];
            for r in &images { for c in [r.y as usize, (r.y + r.h) as usize] { if c > y0 && c < y1 { cuts.push(c) } } }
            cuts.sort(); cuts.dedup();
            for sg in cuts.windows(2) {
                let (s0, s1) = (sg[0], sg[1]);
                let mut cover: Vec<(usize, usize)> = images.iter().filter(|r| (r.y as usize) <= s0 && ((r.y + r.h) as usize) >= s1).map(|r| (r.x as usize, (r.x + r.w) as usize)).collect();
                cover.sort();
                let mut xs = x0;
                let mut free: Vec<(usize, usize)> = vec![];
                for (a, b) in cover { if a > xs { free.push((xs, a.min(x1))) } xs = xs.max(b) }
                if xs < x1 { free.push((xs, x1)) }
                for (a, b) in free { if a >= b { continue }
                    let mut yy = s0; while yy < s1 { let hh = strip.min(s1 - yy);
                        for (rx0, ry0, rx1, ry1) in self.tight_rects(a, b, yy, yy + hh, gap) {
                            match self.lit_rect(rx0, ry0, rx1 - rx0, ry1 - ry0, level, defer_on) { Some(op) => ops.push(op), None => for r in ry0..ry1 { deferred[r] = true } }
                        }
                        yy += hh }
                }
            }
        }
        for r in &images { ops.push(Op::Image { dst: Dst { region: 0, x: r.x, y: r.y, w: r.w, h: r.h }, sprite: None, q: p.get("img_q") as u8, mask: vec![], data: self.jpeg(r, p.get("img_q") as u8) }) }

        // 记入 A 的状态
        let mut rows = 0u32;
        for &(y0, y1, _, _) in &bands { for yy in y0..y1 {
            if deferred[yy] { continue }   // 压后的行保持“缺”，下次再编
            self.shadow[yy * rb..(yy + 1) * rb].copy_from_slice(&self.cur[yy * rb..(yy + 1) * rb]);
            self.a_hash[yy] = self.cur_hash[yy]; self.a_valid[yy] = true; rows += 1;
        } }
        for op in &ops { if let Some(d) = op.dst() { let l = if matches!(op, Op::Image { .. }) { LAYER_LIT } else { LAYER_BG };
            for r in 0..d.h as usize { let o = (d.y as usize + r) * w + d.x as usize; self.layer[o..o + d.w as usize].fill(l) } } }

        // 校验：只覆盖本帧写过、且不含有损像素的连续行
        if p.get("verify") > 0.5 {
            let full = Mask::full(w as u32); let mut touched = vec![false; h];
            for &(y0, y1, _, _) in &bands { for yy in y0..y1 { touched[yy] = !deferred[yy] } }
            let clean = |yy: usize| touched[yy] && self.layer[yy * w..(yy + 1) * w].iter().all(|&l| l != LAYER_LIT);
            let mut yy = 0;
            while yy < h {
                if !clean(yy) { yy += 1; continue }
                let s = yy; while yy < h && clean(yy) { yy += 1 }
                let hs: Vec<u64> = (s..yy).map(|r| row_hash_masked(&self.shadow[r * rb..(r + 1) * rb], &full)).collect();
                ops.push(Op::Verify { region: 0, y0: s as u32, y1: yy as u32, fold: fold(&hs) });
            }
        }
        let defer = deferred.iter().any(|&d| d);
        if !defer { self.defer_since = None }
        Out { ops, rows, defer }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dec::Canvas;

    const W: usize = 120; const H: usize = 200;

    fn text_frame(seed: u32) -> Vec<u8> {
        // 白底 + 几条“文字”（少量颜色）+ 一块彩色渐变（颜色多）
        let mut f = vec![255u8; W * H * 4];
        for y in 0..H { for x in 0..W {
            let o = (y * W + x) * 4;
            if y % 20 < 10 && (x * 7 + y * 3 + seed as usize) % 5 < 2 && y < 100 { f[o..o + 3].copy_from_slice(&[30, 30, 30]) }
            if y >= 100 && y < 140 { f[o] = (x * 2) as u8; f[o + 1] = (y * 3) as u8; f[o + 2] = ((x ^ y) * 5) as u8 }
        } }
        f
    }
    fn photo(f: &mut [u8], r: Rect, seed: u32) {
        let mut s = seed.wrapping_mul(2654435761).wrapping_add(1);
        for y in r.y..r.y + r.h { for x in r.x..r.x + r.w {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            let o = (y as usize * W + x as usize) * 4; let v = (s >> 24) as u8;
            f[o] = v; f[o + 1] = v.wrapping_add((x * 3) as u8); f[o + 2] = v.wrapping_mul(3);
        } }
    }
    fn rows_equal(a: &[u8], b: &[u8], skip: &[Rect]) -> bool {
        for y in 0..H { for x in 0..W {
            if skip.iter().any(|r| (x as u32) >= r.x && (x as u32) < r.x + r.w && (y as u32) >= r.y && (y as u32) < r.y + r.h) { continue }
            let o = (y * W + x) * 4; if a[o..o + 3] != b[o..o + 3] { return false }
        } }
        true
    }
    fn run(enc: &mut Encoder, cv: &mut Canvas, p: &Params, frame: &[u8]) -> Out {
        enc.push_frame(frame, W * 4);
        let out = enc.encode(p, 0);
        let ap = cv.apply(&out.ops).unwrap();
        assert!(ap.verify_fail.is_empty(), "校验失败 {:?}", ap.verify_fail);
        out
    }
    fn size(o: &Out) -> usize { o.ops.iter().map(|op| to_postcard(op).len()).sum() }

    #[test] fn first_frame_is_lossless_and_second_identical_frame_is_empty() {
        let mut p = Params::new(); p.set("verify", 1.0);
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let f = text_frame(0);
        let o = run(&mut e, &mut c, &p, &f);
        assert!(!o.ops.is_empty()); assert!(rows_equal(&c.px, &f, &[]));
        let o2 = run(&mut e, &mut c, &p, &f);
        assert!(o2.ops.is_empty(), "画面静止时下行必须为零");
    }
    #[test] fn small_change_sends_small_tx_with_column_bounds() {
        let p = Params::new();
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let mut f = text_frame(0);
        let first = run(&mut e, &mut c, &p, &f);
        for y in 50..58 { for x in 30..40 { let o = (y * W + x) * 4; f[o..o + 3].copy_from_slice(&[200, 0, 0]) } }
        let o = run(&mut e, &mut c, &p, &f);
        assert!(rows_equal(&c.px, &f, &[]));
        assert!(size(&o) * 10 < size(&first), "{} vs {}", size(&o), size(&first));
        for op in &o.ops { let d = op.dst().unwrap(); assert!(d.x >= 30 && d.x + d.w <= 40, "列界应收窄 {:?}", d) }
    }
    #[test] fn multiple_frames_converge_regardless_of_dropped_intermediate() {
        // 中间帧丢弃不出错：只编“最新一帧对 A 已有”
        let p = Params::new();
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        run(&mut e, &mut c, &p, &text_frame(0));
        e.push_frame(&text_frame(1), W * 4); e.push_frame(&text_frame(2), W * 4);   // 两帧只编最后一次
        let f3 = text_frame(3); let out = { e.push_frame(&f3, W * 4); e.encode(&p, 0) };
        c.apply(&out.ops).unwrap();
        assert!(rows_equal(&c.px, &f3, &[]));
    }
    #[test] fn photo_hint_goes_jpeg_and_rest_stays_lossless() {
        let mut p = Params::new(); p.set("verify", 1.0);
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
        e.set_hints(vec![r]);
        let o = run(&mut e, &mut c, &p, &f);
        let imgs: Vec<_> = o.ops.iter().filter(|op| matches!(op, Op::Image { .. })).collect();
        assert_eq!(imgs.len(), 1);
        let Op::Image { data, .. } = imgs[0] else { unreachable!() };
        assert_eq!(&data[..2], &[0xff, 0xd8]);   // JPEG SOI
        // 图片矩形内的像素这里（没有 JPEG 解码）保持占位，其余逐像素一致
        assert!(rows_equal(&c.px, &f, &[r]));
    }
    #[test] fn photo_without_hint_is_deferred_then_sent_lossless_after_timeout() {
        let p = Params::new();
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
        e.push_frame(&f, W * 4);
        let o1 = e.encode(&p, 0); c.apply(&o1.ops).unwrap();
        assert!(o1.defer, "没有 A11y 提案的照片条带先压后");
        assert!(o1.ops.iter().all(|op| op.dst().map_or(true, |d| d.y + d.h <= 145 || d.y >= 192)), "文字部分照发，照片行不发");
        let o2 = e.encode(&p, 10_000); c.apply(&o2.ops).unwrap();   // 超时：照片按无损发
        assert!(!o2.defer); assert!(rows_equal(&c.px, &f, &[]));
    }
    #[test] fn deferred_photo_becomes_jpeg_when_hint_arrives() {
        let p = Params::new();
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
        e.push_frame(&f, W * 4); let o1 = e.encode(&p, 0); c.apply(&o1.ops).unwrap(); assert!(o1.defer);
        e.set_hints(vec![r]);
        let o2 = e.encode(&p, 50); c.apply(&o2.ops).unwrap();
        assert!(o2.ops.iter().any(|op| matches!(op, Op::Image { .. })) && !o2.defer);
        assert!(rows_equal(&c.px, &f, &[r]));
    }
    #[test] fn late_hint_converts_already_sent_lossless_photo_to_jpeg() {
        let mut p = Params::new(); p.set("img_defer_ms", 0.0);
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1);
        e.push_frame(&f, W * 4); let o1 = e.encode(&p, 0); c.apply(&o1.ops).unwrap();
        assert!(!o1.ops.iter().any(|op| matches!(op, Op::Image { .. })));
        e.set_hints(vec![r]);
        let o2 = e.encode(&p, 100); c.apply(&o2.ops).unwrap();
        assert_eq!(o2.ops.iter().filter(|op| matches!(op, Op::Image { .. })).count(), 1);
        let o3 = e.encode(&p, 200); assert!(o3.ops.is_empty(), "只转一次，不反复重发");
    }
    #[test] fn flat_hint_is_not_trusted() {
        // A11y 说是图片，像素却是纯色 / 少色：以像素为准，走 Lit（40 §11）
        let p = Params::new();
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let f = text_frame(0); e.set_hints(vec![Rect { x: 0, y: 0, w: 100, h: 90 }]);
        let o = run(&mut e, &mut c, &p, &f);
        assert!(o.ops.iter().all(|op| !matches!(op, Op::Image { .. })));
        assert!(rows_equal(&c.px, &f, &[]));
    }
    #[test] fn lossy_off_uses_lossless_everywhere() {
        let mut p = Params::new(); p.set("img_lossy", 0.0);
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let mut f = text_frame(0); let r = Rect { x: 10, y: 145, w: 96, h: 50 }; photo(&mut f, r, 1); e.set_hints(vec![r]);
        run(&mut e, &mut c, &p, &f);
        assert!(rows_equal(&c.px, &f, &[]));
    }
    #[test] fn reset_a_resends_everything() {
        let p = Params::new();
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let f = text_frame(0); run(&mut e, &mut c, &p, &f);
        e.reset_a(); let mut c2 = Canvas::new(W, H);
        let o = run(&mut e, &mut c2, &p, &f);
        assert!(!o.ops.is_empty()); assert!(rows_equal(&c2.px, &f, &[]));
    }
    #[test] fn deterministic_ops() {
        let p = Params::new();
        let a = { let mut e = Encoder::new(W, H); e.push_frame(&text_frame(0), W * 4); e.encode(&p, 0).ops };
        let b = { let mut e = Encoder::new(W, H); e.push_frame(&text_frame(0), W * 4); e.encode(&p, 0).ops };
        assert_eq!(a, b);
    }
    #[test] fn blank_detection() {
        let mut e = Encoder::new(W, H); e.push_frame(&vec![0u8; W * H * 4], W * 4); assert!(e.is_blank());
        e.push_frame(&text_frame(0), W * 4); assert!(!e.is_blank());
    }
    #[test] fn masked_columns_do_not_trigger_updates() {
        let mut p = Params::new(); p.set("sb_w", 8.0);
        let (mut e, mut c) = (Encoder::new(W, H), Canvas::new(W, H));
        let mut f = text_frame(0); run(&mut e, &mut c, &p, &f);
        for y in 10..30 { let o = (y * W + W - 3) * 4; f[o..o + 3].copy_from_slice(&[1, 2, 3]) }   // 右缘窄带内变化
        let o = run(&mut e, &mut c, &p, &f);
        assert!(o.ops.is_empty(), "窄带内的变化不进 hash（M2 起由多帧一致性写入）");
    }

    /// 一张高“长截屏”里取 [top, top+H) 当作一帧：模拟滚动
    fn long_page() -> Vec<u8> {
        let lh = H * 3; let mut f = vec![250u8; W * lh * 4];
        for y in 0..lh { for x in 0..W {
            let o = (y * W + x) * 4;
            if (y / 7) % 3 != 0 && (x * 13 + y * 7 + (y / 21) * 5) % 11 < 4 { f[o..o + 3].copy_from_slice(&[(y % 200) as u8, 40, (x % 90) as u8]) }
        } }
        f
    }
    fn window(page: &[u8], top: usize) -> Vec<u8> { page[top * W * 4..(top + H) * W * 4].to_vec() }

    #[test] fn scroll_uses_copy_and_sends_only_new_rows() {
        let p = Params::new(); let page = long_page();
        let mut enc = Encoder::new(W, H); let mut cv = Canvas::new(W, H);
        let first = run(&mut enc, &mut cv, &p, &window(&page, 0));
        let o = run(&mut enc, &mut cv, &p, &window(&page, 37));
        assert!(o.ops.iter().any(|op| matches!(op, Op::Copy { .. })), "应有 Copy");
        assert!(rows_equal(&cv.px, &window(&page, 37), &[]), "解码结果与帧不一致");
        let lit_rows: u32 = o.ops.iter().filter_map(|op| match op { Op::Lit { dst, .. } | Op::Fill { dst, .. } => Some(dst.h), _ => None }).sum();
        assert!(lit_rows <= 37 + 8, "滚 37 行只该发约 37 行字面量，实发 {lit_rows}");
        assert!(size(&o) * 3 < size(&first) * 2, "位移帧 {} 字节，首帧 {}", size(&o), size(&first));
        // 往回滚也一样
        let o2 = run(&mut enc, &mut cv, &p, &window(&page, 5));
        assert!(o2.ops.iter().any(|op| matches!(op, Op::Copy { .. })));
        assert!(rows_equal(&cv.px, &window(&page, 5), &[]));
    }

    #[test] fn scattered_changes_give_separate_tight_rects() {
        let p = Params::new(); let base = vec![255u8; W * H * 4];
        let mut enc = Encoder::new(W, H); let mut cv = Canvas::new(W, H);
        run(&mut enc, &mut cv, &p, &base);
        let mut f = base.clone();
        for y in 10..14 { for x in [3usize, 4, 110, 111] { let o = (y * W + x) * 4; f[o..o + 3].copy_from_slice(&[0, 0, 0]) } }
        let o = run(&mut enc, &mut cv, &p, &f);
        let rects: Vec<Dst> = o.ops.iter().filter_map(|op| op.dst()).collect();
        assert_eq!(rects.len(), 2, "两处分开的变化应是两个矩形：{rects:?}");
        assert!(rects.iter().all(|d| d.w <= 2 && d.h == 4), "矩形应收紧：{rects:?}");
        assert!(rows_equal(&cv.px, &f, &[]));
    }
}
