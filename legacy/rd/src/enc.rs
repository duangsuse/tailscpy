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
use crate::scroll::{ScrollEnc, Step};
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
    /// 原始整帧（Scroll 区域从这里取）；`cur` 是区域 0 看到的帧：Scroll 矩形内清零
    full: Vec<u8>,
    pub scroll: Option<ScrollEnc>,
    /// A11y 的 Scroll 区域提案（矩形、能否往回滚、能否往前滚）；编码时生效
    proposal: Option<(Rect, bool, bool)>,
    /// 被像素否决的提案：同一个矩形不再采纳（跟随模式，goal-fix R3），提案变了才重试
    vetoed: Option<Rect>,
    regions_changed: bool,
    changed_since: usize,
    last_change_ms: u64,
    /// A 的视口（Scroll 区域顶的内容 y）
    pub view_y: Option<i64>,
    move_at: Option<u64>,
    pub factor: f64,
    pub notes: Vec<String>,
}

/// `defer`：有“像素上像照片、但 A11y 还没确认”的条带被压后了（图片先别当无损发），调用方过一会儿要再编一次
pub struct Out { pub ops: Vec<Op>, pub rows: u32, pub defer: bool, pub regions: Option<Vec<Region>>, pub kick_ms: Option<u64> }

impl Encoder {
    pub fn new(w: usize, h: usize) -> Encoder {
        Encoder {
            w, h, cur: vec![0; w * h * 4], shadow: vec![0; w * h * 4], cur_hash: vec![0; h], cur_info: vec![0; h], stale: vec![true; h],
            a_hash: vec![0; h], a_valid: vec![false; h], layer: vec![0; w * h], mask: Mask::full(w as u32), mask_sb: 0, hints: vec![], defer_since: None,
            full: vec![0; w * h * 4], scroll: None, proposal: None, vetoed: None, regions_changed: false, changed_since: 0, last_change_ms: 0,
            view_y: None, move_at: None, factor: 168.0, notes: vec![],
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
            let s = &frame[y * stride..y * stride + rb]; let d = &mut self.full[y * rb..(y + 1) * rb];
            if s != d { d.copy_from_slice(s); n += 1; self.remask_row(y) }
        }
        self.changed_since += n;
        n
    }
    /// 区域 0 的帧 = 原始帧把 Scroll 矩形清零
    fn remask_row(&mut self, y: usize) {
        let rb = self.w * 4;
        let (src, dst) = (&self.full[y * rb..(y + 1) * rb], &mut self.cur[y * rb..(y + 1) * rb]);
        let r = self.scroll.as_ref().map(|s| s.rect).filter(|r| (y as u32) >= r.y && (y as u32) < r.y + r.h);
        let changed = match r {
            None => { if src != dst { dst.copy_from_slice(src); true } else { false } }
            Some(r) => {
                let (a, b) = (r.x as usize * 4, (r.x + r.w) as usize * 4);
                let ch = src[..a] != dst[..a] || src[b..] != dst[b..] || dst[a..b].iter().any(|&v| v != 0);
                if ch { dst[..a].copy_from_slice(&src[..a]); dst[b..].copy_from_slice(&src[b..]); dst[a..b].fill(0) }
                ch
            }
        };
        if changed { self.stale[y] = true }
    }
    fn remask_all(&mut self) { for y in 0..self.h { self.remask_row(y) } }

    /// A 整个作废（Resync / 重连）：区域 0 与 Scroll 长画布都从空白重来，区域保持不变
    pub fn reset_all(&mut self, p: &Params) {
        self.reset_a();
        if let Some(sc) = self.scroll.as_mut() { let (r, f) = (sc.rect, sc.factor); *sc = ScrollEnc::new(r, p, f) }
        self.regions_changed = false;
    }
    /// A11y 的 Scroll 区域提案（`None` = 没有可纵向滚动的节点）
    pub fn propose_scroll(&mut self, r: Option<(Rect, bool, bool)>) { self.proposal = r }
    /// A 的视口
    pub fn set_view(&mut self, y: i64) { self.view_y = Some(y) }

    /// 采集头调度（30 §4，M2 只有 ① 之外的 ② 与 ⑥；① 点击由 `tap_target` 走同一入口）：要不要动、动多少像素（内容上移为正）。
    /// 上一步还没被帧验证（或超时）前不发下一步。
    pub fn want_move(&mut self, p: &Params, now_ms: u64, target: Option<i64>) -> Option<(i64, f64, u32, u32)> {
        let sc = self.scroll.as_mut()?;
        if sc.expect.is_some() {
            if self.move_at.is_some_and(|t| now_ms.saturating_sub(t) < 700) { return None }
            // 注入后 700 ms 内一直没滚：到头（30 §4：注入滚动后位移为 0）
            // 但 A11y 说这个方向还能滚 = 容器不响应滚轮（24a）→ 下一帧退回跟随模式
            if let Some(e) = sc.expect.take() {
                let can = if e < 0 { sc.can.0 } else { sc.can.1 };
                if can && sc.stats.aligned > 0 && !sc.moved_once() { sc.wheel_dead = true; self.regions_changed = true; return None }
                if e < 0 { sc.at_top = true } else { sc.at_bottom = true }
            }
        }
        let h = sc.rect.h as i64;
        let want = target.or(self.view_y)?;
        let (mut lo, mut hi) = (i64::MIN, i64::MAX);
        if let Some((mn, mx)) = sc.extent() { if sc.at_top { lo = mn } if sc.at_bottom { hi = mx - h } }
        let want = want.clamp(lo, hi.max(lo));
        if want == sc.head { return None }
        // ② 视口内有缺行 → 去补；⑥ 否则停回视口（同一个目标）
        let step = ((p.get("head_step") * h as f64) as i64).max(1);
        let mv = (want - sc.head).clamp(-step, step);
        if (sc.at_top && mv < 0 && sc.extent().is_some_and(|(mn, _)| sc.head <= mn)) || (sc.at_bottom && mv > 0 && sc.extent().is_some_and(|(_, mx)| sc.head + h >= mx)) { return None }
        sc.expect = Some(mv); self.move_at = Some(now_ms);
        let (x, y) = (sc.rect.x + sc.rect.w / 2, sc.rect.y + sc.rect.h / 2);
        Some((mv, crate::heuristics::wheel_axis(mv, sc.factor), x, y))
    }

    /// 点击换算（30 §6）：内容 y → 屏幕 y。不在采集范围 → Err(需要的采集头目标)；点前校验不过 → Err(None)
    pub fn tap_target(&self, cy: i64) -> Result<u32, Option<i64>> {
        let Some(sc) = self.scroll.as_ref() else { return Ok(cy as u32) };
        let h = sc.rect.h as i64; let r = cy - sc.head;
        if r < 8 || r >= h - 8 { return Err(Some(cy - h / 2)) }
        // 点前校验：点击点上下 6 行，A 有的行必须和 B 当前帧一致
        let rb = self.w * 4;
        for rr in (r - 6).max(0)..(r + 7).min(h) {
            if let Some(kh) = sc.known_hash(sc.head + rr) { if sc.sig(&self.full, rb, rr as usize).hash != kh { return Err(None) } }
        }
        Ok((sc.rect.y as i64 + r) as u32)
    }

    fn apply_proposal(&mut self, p: &Params) {
        if p.get("scroll_on") < 0.5 { if self.scroll.is_some() { self.scroll = None; self.regions_changed = true } return }
        let mut want = self.proposal.map(|x| x.0).filter(|r| r.h as usize >= self.h / 4 && r.w >= self.w as u32 / 2 && Some(*r) != self.vetoed);
        if self.scroll.as_ref().is_some_and(|s| s.wheel_dead) {
            self.vetoed = self.scroll.as_ref().map(|s| s.rect); self.scroll = None; self.regions_changed = true;
            self.notes.push("跟随模式：容器不响应滚轮".into()); return
        }
        let cur = self.scroll.as_ref().map(|s| s.rect);
        // 同一个滚动节点的矩形小幅变化（底栏滑出 / 滑入改了浮层裁剪）不换区域：换区域 = 整页重发
        if let (Some(c), Some(w)) = (cur, want) { if c.x == w.x && c.y == w.y && c.w == w.w && (c.h as i64 - w.h as i64).unsigned_abs() * 4 <= c.h as u64 { want = Some(c) } }
        if want != cur {
            self.scroll = want.map(|r| ScrollEnc::new(r, p, self.factor));
            self.regions_changed = true;
            if want.is_none() { self.vetoed = self.vetoed.filter(|v| Some(*v) == self.proposal.map(|x| x.0)) }
        }
        if let (Some(sc), Some((_, b, f))) = (self.scroll.as_mut(), self.proposal) { sc.set_edges(b, f) }
    }

    pub fn regions(&self) -> Vec<Region> {
        let mut v = vec![Region { id: 0, kind: RegionKind::Fixed { anchor: 0, z: 0 }, rect: Rect { x: 0, y: 0, w: self.w as u32, h: self.h as u32 }, start_y: 0 }];
        if let Some(s) = &self.scroll { v.push(s.region()) }
        v
    }

    pub fn cur(&self) -> &[u8] { &self.full }

    /// 当前帧几乎是纯色（受保护内容 / App 没拉起来 → `Fault{BlankFrame}`，40 §11）
    pub fn is_blank(&self) -> bool {
        let rb = self.w * 4; let first = &self.full[..4];
        self.full.chunks_exact(4).all(|p| p == first) && rb > 0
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
        if self.changed_since > 0 { self.last_change_ms = now_ms; self.changed_since = 0 }
        self.apply_proposal(p);
        let mut regions = None;
        if self.regions_changed {
            // 区域变了 = 新的 Page{Replace}：A 整个画布作废，区域 0 按新掩码重发
            self.regions_changed = false; self.reset_a(); self.remask_all();
            regions = Some(self.regions());
            if let Some(f) = self.scroll.as_ref().map(|s| s.factor) { self.factor = f }
        }
        let mut sops: Vec<Op> = vec![];
        let mut kick_ms = None;
        if self.scroll.is_some() {
            let stable_ms = p.get("sb_settle_ms") as u64;
            let stable = now_ms.saturating_sub(self.last_change_ms) >= stable_ms;
            let level = p.get("zstd_level") as i32;
            let litf = |src: &[u8], stride: usize, x: usize, y: usize, w: usize, h: usize, dst: Dst| -> Op { encode_lit(src, stride, x, y, w, h, dst, level) };
            let full = std::mem::take(&mut self.full);
            let step = self.scroll.as_mut().unwrap().encode(&full, self.w * 4, now_ms, stable, p, &mut sops, &litf);
            match step {
                Step::Ok { .. } => {}
                Step::Unaligned => {
                    // 对不上已有内容（换页 / 大段内容变了）：这块长画布从头来（M2 简化：没有页面缓存）
                    let sc = self.scroll.as_mut().unwrap(); let (r, f) = (sc.rect, sc.factor);
                    *sc = ScrollEnc::new(r, p, f); sops.clear(); sops.push(Op::Clear { region: crate::scroll::REGION });
                    let _ = self.scroll.as_mut().unwrap().encode(&full, self.w * 4, now_ms, stable, p, &mut sops, &litf);
                    self.notes.push("Scroll 画布对不上已有内容，清空重来".into());
                }
                Step::Veto(why) => {
                    // 像素否决：退回跟随模式（整屏 Fixed + 位移 Copy），这个提案不再采纳
                    self.vetoed = self.scroll.as_ref().map(|s| s.rect); self.scroll = None; sops.clear();
                    self.reset_a(); self.full = full; self.remask_all();
                    self.notes.push(format!("跟随模式：{why}"));
                    let mut o = self.encode_fixed(p, now_ms); o.regions = Some(self.regions()); return o;
                }
            }
            self.full = full;
            if !stable { kick_ms = Some(stable_ms.saturating_sub(now_ms.saturating_sub(self.last_change_ms)) + 5) }
        }
        let mut o = self.encode_fixed(p, now_ms);
        if !sops.is_empty() { let mut all = sops; all.extend(o.ops); o.ops = all }
        o.regions = regions; o.kick_ms = kick_ms;
        o
    }

    /// 区域 0（整屏 Fixed，Scroll 矩形已清零）
    fn encode_fixed(&mut self, p: &Params, now_ms: u64) -> Out {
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

        if bands.is_empty() && images.is_empty() { return Out { ops, rows: 0, defer: false, regions: None, kick_ms: None } }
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
        Out { ops, rows, defer, regions: None, kick_ms: None }
    }
}

/// 一块字面量：纯色 → Fill；≤256 色 → Palette；否则 Palette+转义 与 Residual 取小（40 §6）
pub fn encode_lit(src: &[u8], stride: usize, x: usize, y: usize, w: usize, h: usize, dst: Dst, level: i32) -> Op {
    match le::histogram(src, stride, x, y, w, h, 4096) {
        Some(m) if m.len() == 1 => { let c = *m.keys().next().unwrap(); Op::Fill { dst, color: [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255] } }
        Some(m) if m.len() <= 256 => Op::Lit { dst, enc: LitEnc::Palette, dict: None, data: le::zstd_encode(&le::palette_raw(src, stride, x, y, w, h, &m, 1.0).expect("palette"), level) },
        Some(m) => {
            let res = le::zstd_encode(&le::residual_raw(src, stride, x, y, w, h), level);
            match le::palette_raw(src, stride, x, y, w, h, &m, 0.03) {
                Some(raw) => { let pal = le::zstd_encode(&raw, level); if pal.len() <= res.len() { Op::Lit { dst, enc: LitEnc::Palette, dict: None, data: pal } } else { Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: res } } }
                None => Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: res },
            }
        }
        None => Op::Lit { dst, enc: LitEnc::Residual, dict: None, data: le::zstd_encode(&le::residual_raw(src, stride, x, y, w, h), level) },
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

    // ── M2：Scroll 区域（R7：在视口 ≠ 采集头时检查 A 合成的画面）──
    const TOP: usize = 24;   // 屏幕顶部 Fixed 标题栏
    fn screen(page: &[u8], head: usize, sticky: bool) -> Vec<u8> {
        let mut f = vec![0u8; W * H * 4];
        for y in 0..TOP { for x in 0..W { let o = (y * W + x) * 4; f[o..o + 4].copy_from_slice(&[10, 120, (x * 2) as u8, 255]) } }
        let ph = page.len() / (W * 4);
        for y in TOP..H { let py = (head + y - TOP).min(ph - 1); f[y * W * 4..(y + 1) * W * 4].copy_from_slice(&page[py * W * 4..(py + 1) * W * 4]) }
        if sticky { for y in TOP..TOP + 30 { for x in 0..W { let o = (y * W + x) * 4; f[o..o + 4].copy_from_slice(&[200, (y * 7) as u8, (x * 3) as u8, 255]) } } }
        f
    }
    fn tall_page(n: usize) -> Vec<u8> {
        let mut f = vec![250u8; W * n * 4];
        for y in 0..n { for x in 0..W { let o = (y * W + x) * 4; f[o + 3] = 255;
            if (y / 5) % 4 != 0 && (x * 13 + y * 7 + (y / 17) * 5) % 11 < 4 { f[o..o + 3].copy_from_slice(&[(y % 251) as u8, (y / 251) as u8 * 40, (x % 90) as u8]) } } }
        f
    }
    fn lit_bytes(o: &Out, region: u16) -> usize { o.ops.iter().filter(|op| op.dst().is_some_and(|d| d.region == region) && !matches!(op, Op::Copy { .. })).map(|op| to_postcard(op).len()).sum() }
    fn step(enc: &mut Encoder, cv: &mut Canvas, p: &Params, f: &[u8], t: u64, expect: Option<i64>) -> Out {
        enc.push_frame(f, W * 4);
        if let (Some(e), Some(sc)) = (expect, enc.scroll.as_mut()) { sc.expect = Some(e) }
        let out = enc.encode(p, t);
        if let Some(r) = &out.regions { cv.set_regions(r) }
        cv.apply(&out.ops).unwrap(); out
    }
    /// A 在视口 vy 合成的区域画面与真值（长页）逐像素比较，只比 A 有内容的行、只比核心列（窄带可以待定）
    fn view_ok(cv: &Canvas, page: &[u8], vy: i64, band: usize) -> usize {
        let sv = cv.scroll.as_ref().unwrap(); let h = H - TOP; let img = sv.compose(vy, h); let mut rows = 0;
        for r in 0..h { let o = r * W * 4; if img[o + 3] == 0 { continue }
            let py = (vy - crate::scroll::START) as usize + r;
            assert_eq!(&img[o..o + (W - band) * 4], &page[py * W * 4..py * W * 4 + (W - band) * 4], "视口 {vy} 第 {r} 行（页面第 {py} 行）不一致"); rows += 1 }
        rows
    }

    #[test] fn scroll_region_local_canvas_matches_truth_at_any_viewport() {
        let mut p = Params::new(); p.set("motion_edge_px", 8.0); p.set("sb_settle_ms", 100.0);
        let page = tall_page(900);
        let rect = Rect { x: 0, y: TOP as u32, w: W as u32, h: (H - TOP) as u32 };
        let mut enc = Encoder::new(W, H); let mut cv = Canvas::new(W, H);
        step(&mut enc, &mut cv, &p, &screen(&page, 0, false), 0, None);
        enc.propose_scroll(Some((rect, false, true)));
        let o = step(&mut enc, &mut cv, &p, &screen(&page, 0, false), 10, None);
        assert!(o.regions.as_ref().is_some_and(|r| r.len() == 2), "应发出带 Scroll 区域的 Page");
        // 往下滚：每步已知预期位移；设置那种 N−1 也要对上
        let mut head = 0usize; let mut t = 20;
        for (i, d) in [120usize, 119, 140, 60, 133].iter().enumerate() {
            head += d; t += 30;
            let o = step(&mut enc, &mut cv, &p, &screen(&page, head, false), t, Some(*d as i64 + if i == 1 { 1 } else { 0 }));
            assert_eq!(enc.scroll.as_ref().unwrap().head, crate::scroll::START + head as i64, "第 {i} 步采集头");
            assert!(lit_bytes(&o, 1) > 0);
        }
        // 视口与采集头分离：在 A 已有的范围里任取视口，合成结果都等于真值
        let mut checked = 0;
        for vy in [0i64, 1, 37, 150, 333, head as i64 - 50, head as i64] { checked += view_ok(&cv, &page, crate::scroll::START + vy, 8) }
        assert!(checked > 500, "比较的行太少：{checked}");
        // 往回滚到见过的地方：Scroll 区域零字面量
        for back in [head - 200, 40, 0] {
            t += 30; let o = step(&mut enc, &mut cv, &p, &screen(&page, back, false), t, None);
            assert_eq!(lit_bytes(&o, 1), 0, "回滚到见过的 {back} 不应再发像素");
        }
        // 停稳之后窄带被写上，导出（compose）整行与真值一致
        t += 500; let o = step(&mut enc, &mut cv, &p, &screen(&page, 0, false), t, None);
        let _ = o; view_ok(&cv, &page, crate::scroll::START, 0);
        // 区域 0（标题栏）也对
        assert!(rows_equal_top(&cv.px, &screen(&page, 0, false)));
    }
    fn rows_equal_top(a: &[u8], b: &[u8]) -> bool { a[..TOP * W * 4] == b[..TOP * W * 4] }

    #[test] fn sticky_band_vetoes_into_follow_mode() {
        let mut p = Params::new(); p.set("motion_edge_px", 8.0);
        let page = tall_page(900); let rect = Rect { x: 0, y: TOP as u32, w: W as u32, h: (H - TOP) as u32 };
        let mut enc = Encoder::new(W, H); let mut cv = Canvas::new(W, H);
        enc.propose_scroll(Some((rect, false, true)));
        step(&mut enc, &mut cv, &p, &screen(&page, 0, true), 0, None);
        let o = step(&mut enc, &mut cv, &p, &screen(&page, 90, true), 30, Some(90));
        assert!(enc.scroll.is_none(), "吸顶条带应否决 Scroll 区域");
        assert_eq!(o.regions.as_ref().map(|r| r.len()), Some(1));
        assert!(rows_equal(&cv.px, &screen(&page, 90, true), &[]), "跟随模式下 A 画面应等于 B 当前帧");
        // 同一个提案不再采纳
        enc.propose_scroll(Some((rect, true, true)));
        step(&mut enc, &mut cv, &p, &screen(&page, 90, true), 60, None);
        assert!(enc.scroll.is_none());
    }

    #[test] fn frame_before_injected_scroll_is_not_an_edge() {
        let mut p = Params::new(); p.set("motion_edge_px", 8.0);
        let page = tall_page(900); let rect = Rect { x: 0, y: TOP as u32, w: W as u32, h: (H - TOP) as u32 };
        let mut enc = Encoder::new(W, H); let mut cv = Canvas::new(W, H);
        enc.propose_scroll(Some((rect, false, true)));
        step(&mut enc, &mut cv, &p, &screen(&page, 0, false), 0, None);
        // 注入 100 px 后先来一帧没滚的（只是别处变了一点），再来滚了的
        let mut f = screen(&page, 0, false); f[0] = 1;
        step(&mut enc, &mut cv, &p, &f, 10, Some(100));
        assert!(!enc.scroll.as_ref().unwrap().at_bottom, "没滚的帧不能当作到底");
        step(&mut enc, &mut cv, &p, &screen(&page, 100, false), 20, None);
        assert_eq!(enc.scroll.as_ref().unwrap().head, crate::scroll::START + 100);
        assert!(view_ok(&cv, &page, crate::scroll::START + 60, 8) > 100);
    }

    #[test] fn ripple_is_overlay_and_never_enters_canvas() {
        let mut p = Params::new(); p.set("motion_edge_px", 8.0); p.set("sb_settle_ms", 100.0);
        let page = tall_page(900); let rect = Rect { x: 0, y: TOP as u32, w: W as u32, h: (H - TOP) as u32 };
        let mut enc = Encoder::new(W, H); let mut cv = Canvas::new(W, H);
        enc.propose_scroll(Some((rect, false, true)));
        let base = screen(&page, 0, false);
        step(&mut enc, &mut cv, &p, &base, 0, None);
        let o = step(&mut enc, &mut cv, &p, &base, 500, None); let _ = o;   // 停稳：窄带写上
        let before = cv.scroll.as_ref().unwrap().tiles.values().next().unwrap().px.clone();
        // 涟漪：第 60–80 行中间一块变了（还没稳定）
        let mut rip = base.clone();
        for y in 60..80 { for x in 30..70 { let o = (y * W + x) * 4; rip[o..o + 3].copy_from_slice(&[90, 90, 90]) } }
        let o = step(&mut enc, &mut cv, &p, &rip, 510, None);
        assert!(o.ops.iter().any(|op| matches!(op, Op::Overlay { .. })), "瞬态变化应走 Overlay");
        assert_eq!(cv.scroll.as_ref().unwrap().tiles.values().next().unwrap().px, before, "瞬态不能写进画布");
        assert!(!cv.scroll.as_ref().unwrap().overlays.is_empty());
        // 涟漪消失、停稳：Overlay 撤掉，画布不变
        step(&mut enc, &mut cv, &p, &base, 520, None);
        let o = step(&mut enc, &mut cv, &p, &base, 700, None); let _ = o;
        assert!(cv.scroll.as_ref().unwrap().overlays.is_empty(), "变回原样后 Overlay 应撤掉");
        assert_eq!(cv.scroll.as_ref().unwrap().tiles.values().next().unwrap().px, before);
        // 永久变化：稳定后写进画布
        step(&mut enc, &mut cv, &p, &rip, 710, None);
        step(&mut enc, &mut cv, &p, &rip, 900, None);
        assert!(cv.scroll.as_ref().unwrap().overlays.is_empty());
        let sv = cv.scroll.as_ref().unwrap(); let img = sv.compose(crate::scroll::START, H - TOP);
        let r = 60 - TOP; let o = (r * W + 40) * 4; assert_eq!(&img[o..o + 3], &[90, 90, 90], "稳定后的变化应并入画布");
    }
}
