//! `Scroll` 区域的长画布（20 §4、40 §3–§5）。内容坐标 y：区域顶对应的内容行 = 采集头 `head`。
//! 起点 `START`（2^20）留出往上滚的余量，线上 `Dst.y`（u32）就是内容 y；`Region.start_y` 告诉 A 起点。
//!
//! - B 端 [`ScrollEnc`]：记“A 有什么”（每个内容行的 hash 与像素），每帧先对齐（heuristics::align），
//!   对上了才写：没见过的行发字面量，见过的不发。对不上 → `Step::Unaligned`；像素否决（吸顶 / 吸底条带不随内容走）→ `Step::Veto`。
//!   右缘滚动条窄带（`band` 列）在运动中不写；画面静止 `sb_settle_ms` 后整行复核一次（R6），窄带此时才写。
//! - A 端 [`ScrollView`]：按 `TILE` 行分块存像素（alpha=0 表示没有内容，合成时露出占位色）。

use crate::heuristics::{self, AlignCfg, RowSig};
use crate::hash::{row_hash_masked, row_info, Mask};
use crate::lit::FxMap;
use crate::params::Params;
use crate::wire::*;

pub const START: i64 = 1 << 20;
pub const REGION: u16 = 1;
pub const TILE: usize = 1024;

/// 一帧的结果
#[derive(Debug, PartialEq)]
pub enum Step { Ok { dy: i64 }, Unaligned, Veto(&'static str) }

struct KRow { hash: u64, px: Vec<u8>, band_ok: bool }

pub struct ScrollEnc {
    pub rect: Rect,
    pub head: i64,
    band: usize,
    rows: FxMap<i64, KRow>,
    idx: FxMap<u64, i64>,
    dup: FxMap<u64, ()>,
    pub at_top: bool,
    pub at_bottom: bool,
    last_motion: Option<u64>,
    sent_known: Option<(i64, i64, bool, bool)>,
    /// 每格像素数（精确滚轮公式），按对齐结果学习
    pub factor: f64,
    /// 刚注入的滚动：请求的像素（内容上移为正）
    pub expect: Option<i64>,
    pub stats: ScrollStats,
    /// A11y 最近一次说的可滚方向（往回, 往前）
    pub can: (bool, bool),
    /// 当前在 A 上的 Overlay（id）与它们覆盖的内容签名（没变就不重发）
    ov_ids: Vec<u32>,
    ov_sig: u64,
    next_ov: u32,
    /// 容器不响应滚轮（注入后不动、A11y 却说还能滚）：调用方据此退回跟随模式
    pub wheel_dead: bool,
}

#[derive(Default, Debug, Clone)]
pub struct ScrollStats { pub aligned: u64, pub unaligned: u64, pub rows_new: u64, pub rows_changed: u64, pub band_fills: u64 }

impl ScrollEnc {
    pub fn new(rect: Rect, p: &Params, factor: f64) -> ScrollEnc {
        let band = (p.get("motion_edge_px") as usize).min(rect.w as usize / 4);
        ScrollEnc { rect, head: START, band, rows: FxMap::default(), idx: FxMap::default(), dup: FxMap::default(), at_top: false, at_bottom: false,
            last_motion: None, sent_known: None, factor, expect: None, stats: ScrollStats::default(), can: (true, true), wheel_dead: false, ov_ids: vec![], ov_sig: 0, next_ov: 1 }
    }
    pub fn region(&self) -> Region { Region { id: REGION, kind: RegionKind::Scroll, rect: self.rect, start_y: START as i32 } }
    pub fn known_rows(&self) -> usize { self.rows.len() }
    /// 这块画布上采集头是否真的动过（动过的容器响应滚轮）
    pub fn moved_once(&self) -> bool { self.last_motion.is_some() }
    pub fn is_known(&self, y: i64) -> bool { self.rows.contains_key(&y) }
    /// 内容 y 处 A 已有行的 hash（点前校验用）
    pub fn known_hash(&self, y: i64) -> Option<u64> { self.rows.get(&y).map(|k| k.hash) }
    /// [y0, y1) 里第一个 A 没有的内容行
    pub fn first_missing(&self, y0: i64, y1: i64) -> Option<i64> { (y0..y1).find(|y| !self.rows.contains_key(y)) }
    pub fn extent(&self) -> Option<(i64, i64)> { let mn = self.rows.keys().min()?; let mx = self.rows.keys().max()?; Some((*mn, *mx + 1)) }

    fn core_w(&self) -> usize { self.rect.w as usize - self.band }
    /// 当前帧区域内第 r 行（核心列，不含右缘窄带）的签名
    pub fn sig(&self, cur: &[u8], stride: usize, r: usize) -> RowSig {
        let o = (self.rect.y as usize + r) * stride + self.rect.x as usize * 4;
        let row = &cur[o..o + self.core_w() * 4]; let m = Mask::full(self.core_w() as u32);
        RowSig { hash: row_hash_masked(row, &m), info: row_info(row, &m) }
    }
    fn put_row(&mut self, y: i64, hash: u64, px: Vec<u8>, band_ok: bool) {
        if let Some(old) = self.rows.get(&y) { if self.idx.get(&old.hash) == Some(&y) { self.idx.remove(&old.hash); } }
        if !self.dup.contains_key(&hash) {
            match self.idx.get(&hash) { Some(&o) if o != y => { self.idx.remove(&hash); self.dup.insert(hash, ()); } _ => { self.idx.insert(hash, y); } }
        }
        self.rows.insert(y, KRow { hash, px, band_ok });
    }

    /// A11y 的可滚方向（没有 B = 不能再往上滚：当前就是顶）。A11y 总是晚到，只用来设到头标志。
    pub fn set_edges(&mut self, can_back: bool, can_fwd: bool) { self.can = (can_back, can_fwd); if !can_back { self.at_top = true } if !can_fwd { self.at_bottom = true } }

    /// 编一帧。`stable` = 画面已静止 `sb_settle_ms`（窄带可写、整行复核）。Op 追加进 `ops`。
    pub fn encode(&mut self, cur: &[u8], stride: usize, now_ms: u64, stable: bool, p: &Params, ops: &mut Vec<Op>,
                  lit: &dyn Fn(&[u8], usize, usize, usize, usize, usize, Dst) -> Op) -> Step {
        let h = self.rect.h as usize;
        let sigs: Vec<RowSig> = (0..h).map(|r| self.sig(cur, stride, r)).collect();
        let mut dy = 0;
        if !self.rows.is_empty() {
            let cfg = AlignCfg { min_rows: p.get("align_min_rows") as u32, ratio: p.get("align_ratio"), min_info: 4 };
            let rows = &self.rows;
            let known = |y: i64| rows.get(&y).map(|k| k.hash);
            let lim = p.get("veto_rows") as usize;
            let Some((nh, _)) = heuristics::align(&sigs, &known, &self.idx, self.head, self.expect, cfg) else {
                // 再试一次：把“和旧位置一样、没动”的行排除。若这样能对上非零位移，且没动的行在区域顶 / 底连成一段 → 像素否决
                let head = self.head;
                let still = |r: usize| known(head + r as i64) == Some(sigs[r].hash);
                let moved: Vec<RowSig> = sigs.iter().enumerate().map(|(r, s)| if still(r) { RowSig { hash: s.hash, info: 0 } } else { *s }).collect();
                if let Some((nh, _)) = heuristics::align(&moved, &known, &self.idx, head, self.expect, cfg) {
                    if nh != head {
                        let top = (0..h).take_while(|&r| still(r) || sigs[r].info < 4).filter(|&r| still(r) && sigs[r].info >= 4).count();
                        let bot = (0..h).rev().take_while(|&r| still(r) || sigs[r].info < 4).filter(|&r| still(r) && sigs[r].info >= 4).count();
                        if top >= lim { return Step::Veto("区域顶部有条带不随内容滚动（吸顶 / 折叠标题）") }
                        if bot >= lim { return Step::Veto("区域底部有条带不随内容滚动（底栏 / FAB）") }
                    }
                }
                self.stats.unaligned += 1; return Step::Unaligned
            };
            dy = nh - self.head;
            if dy != 0 {
                // 像素否决（R1：像素不新切区域，只否决）：区域顶 / 底有一段行在新位置对不上、却和旧位置一样 = 吸顶 / 吸底条带，不随内容走
                let stuck = |r: usize| { let s = sigs[r]; s.info >= 4 && known(nh + r as i64).is_some_and(|k| k != s.hash) && known(self.head + r as i64) == Some(s.hash) };
                let top = (0..h).take_while(|&r| stuck(r) || sigs[r].info < 4).filter(|&r| stuck(r)).count();
                let bot = (0..h).rev().take_while(|&r| stuck(r) || sigs[r].info < 4).filter(|&r| stuck(r)).count();
                if top >= lim || bot >= lim { return Step::Veto(if top >= lim { "区域顶部有条带不随内容滚动（吸顶 / 折叠标题）" } else { "区域底部有条带不随内容滚动（底栏 / FAB）" }) }
                if let Some(e) = self.expect { self.factor = heuristics::learn_factor(self.factor, e, dy); }
                self.last_motion = Some(now_ms);
            }
            // 注入后第一帧可能还没滚（帧比注入先到）：dy=0 时预期留着，等滚了的帧或超时（超时才判到头，见 Encoder::want_move）
            self.head = nh; if dy != 0 { self.expect = None }
            if dy < 0 { self.at_bottom = false } if dy > 0 { self.at_top = false }
            self.stats.aligned += 1;
        }
        let moving = !stable || self.last_motion.is_some_and(|t| now_ms.saturating_sub(t) < p.get("sb_settle_ms") as u64);
        let (rw, cw, rb) = (self.rect.w as usize, self.core_w(), self.rect.w as usize * 4);
        let (ry, rx) = (self.rect.y as usize, self.rect.x as usize);
        let row_px = |r: usize| { let o = (ry + r) * stride + rx * 4; cur[o..o + rb].to_vec() };
        // 每行要发什么：(列起, 列止)；None = 不发
        let mut need: Vec<Option<(usize, usize)>> = vec![None; h];
        let mut transient = vec![false; h];
        for r in 0..h {
            let y = self.head + r as i64;
            need[r] = match self.rows.get(&y) {
                None => Some((0, if moving { cw } else { rw })),
                // 见过的行原地变了：还没稳定 → 瞬态，走 Overlay，不进画布也不进账（20 §5）；稳定了才按字面量写入
                Some(k) if k.hash != sigs[r].hash && !stable => { transient[r] = true; None }
                Some(k) if k.hash != sigs[r].hash => { let px = row_px(r); col_span(&px, &k.px, if moving { cw } else { rw }) }
                Some(k) if !moving && (!k.band_ok || k.px != row_px(r)) => { let px = row_px(r); col_span(&px, &k.px, rw).or(Some((cw, rw))) }
                _ => None,
            };
        }
        // 连续需要发的行合成矩形（列界取并集）
        let mut r = 0;
        while r < h {
            let Some(_) = need[r] else { r += 1; continue };
            let r0 = r; let (mut a, mut b) = (rw, 0);
            while r < h && r - r0 < 64 { match need[r] { Some((x0, x1)) => { a = a.min(x0); b = b.max(x1); r += 1 } None => break } }
            if a < b {
                let y0 = self.head + r0 as i64;
                let dst = Dst { region: REGION, x: a as u32, y: y0 as u32, w: (b - a) as u32, h: (r - r0) as u32 };
                ops.push(lit(cur, stride, self.rect.x as usize + a, self.rect.y as usize + r0, b - a, r - r0, dst));
            }
        }
        for r in 0..h {
            let Some((a, _)) = need[r] else { continue };
            let y = self.head + r as i64; let mut px = row_px(r);
            match self.rows.get(&y) { None => self.stats.rows_new += 1, Some(_) if a >= cw => self.stats.band_fills += 1, Some(_) => self.stats.rows_changed += 1 }
            // 账要和 A 一致：运动中没发窄带 → A 那里窄带还是旧值（新行是空的，待定）
            let band_ok = if moving {
                match self.rows.get(&y) { Some(old) => { px[cw * 4..].copy_from_slice(&old.px[cw * 4..]); old.band_ok } None => { px[cw * 4..].fill(0); false } }
            } else { true };
            self.put_row(y, sigs[r].hash, px, band_ok);
        }
        // Overlay：瞬态行按连续段各发一个；与上一帧完全相同就不重发
        let mut osig: u64 = 0;
        for r in 0..h { if transient[r] { osig = osig.rotate_left(5) ^ sigs[r].hash ^ (self.head + r as i64) as u64 } }
        if osig != self.ov_sig {
            for id in self.ov_ids.drain(..) { ops.push(Op::OverlayDrop { id }) }
            let mut r = 0;
            while r < h {
                if !transient[r] { r += 1; continue }
                let r0 = r; let (mut a, mut b) = (rw, 0);
                while r < h && transient[r] && r - r0 < 128 {
                    let y = self.head + r as i64;
                    if let Some(k) = self.rows.get(&y) { if let Some((x0, x1)) = col_span(&row_px(r), &k.px, cw) { a = a.min(x0); b = b.max(x1) } }
                    r += 1
                }
                if a < b {
                    let dst = Dst { region: REGION, x: a as u32, y: (self.head + r0 as i64) as u32, w: (b - a) as u32, h: (r - r0) as u32 };
                    let id = self.next_ov; self.next_ov += 1; self.ov_ids.push(id);
                    ops.push(Op::Overlay { id, dst, ops: vec![lit(cur, stride, self.rect.x as usize + a, self.rect.y as usize + r0, b - a, r - r0, dst)] });
                }
            }
            self.ov_sig = osig;
        }
        // Known：已知范围或到头标志变了才发
        if let Some((mn, mx)) = self.extent() {
            let k = (mn, mx, self.at_top, self.at_bottom);
            if self.sent_known != Some(k) {
                ops.push(Op::Known { region: REGION, y_min: mn as i32, y_max: mx as i32, at_top: self.at_top, at_bottom: self.at_bottom, total_h: None });
                self.sent_known = Some(k);
            }
        }
        Step::Ok { dy }
    }
}

/// 两行（RGBA）在前 `w` 列里第一个与最后一个不同像素的列区间（半开）；完全相同返回 None
fn col_span(a: &[u8], b: &[u8], w: usize) -> Option<(usize, usize)> {
    let f = (0..w).find(|&x| a[x * 4..x * 4 + 3] != b[x * 4..x * 4 + 3])?;
    let l = (0..w).rev().find(|&x| a[x * 4..x * 4 + 3] != b[x * 4..x * 4 + 3]).unwrap();
    Some((f, l + 1))
}

// ───────── A 端 ─────────

pub struct Tile { pub px: Vec<u8> }

pub struct ScrollView {
    pub rect: Rect,
    pub w: usize,
    pub tiles: FxMap<i64, Tile>,
    pub known: Option<(i32, i32, bool, bool)>,
    /// Overlay 表（id → 目标与 RGBA）：独立于画布，合成时画在上面；`Commit` 才写进画布
    pub overlays: Vec<(u32, Dst, Vec<u8>)>,
}

impl ScrollView {
    pub fn new(rect: Rect) -> ScrollView { ScrollView { rect, w: rect.w as usize, tiles: FxMap::default(), known: None, overlays: vec![] } }
    pub fn clear(&mut self) { self.tiles.clear(); self.known = None; self.overlays.clear() }
    fn row_mut(&mut self, y: i64) -> &mut [u8] {
        let (t, r) = (y.div_euclid(TILE as i64), y.rem_euclid(TILE as i64) as usize); let w = self.w;
        let tile = self.tiles.entry(t).or_insert_with(|| Tile { px: vec![0; w * TILE * 4] });
        &mut tile.px[r * w * 4..(r + 1) * w * 4]
    }
    pub fn row(&self, y: i64) -> Option<&[u8]> {
        let (t, r) = (y.div_euclid(TILE as i64), y.rem_euclid(TILE as i64) as usize);
        self.tiles.get(&t).map(|tl| &tl.px[r * self.w * 4..(r + 1) * self.w * 4])
    }
    pub fn check(&self, d: &Dst) -> Result<(), String> {
        if d.w == 0 || d.h == 0 || (d.x + d.w) as usize > self.w { return Err(format!("Scroll 目标越界 {:?}", d)) }
        Ok(())
    }
    pub fn blit(&mut self, d: &Dst, rgba: &[u8]) {
        let (x, w) = (d.x as usize, d.w as usize);
        for r in 0..d.h as usize { let row = self.row_mut(d.y as i64 + r as i64); row[x * 4..(x + w) * 4].copy_from_slice(&rgba[r * w * 4..(r + 1) * w * 4]) }
    }
    pub fn fill(&mut self, d: &Dst, c: [u8; 4]) {
        let (x, w) = (d.x as usize, d.w as usize);
        for r in 0..d.h as usize { let row = self.row_mut(d.y as i64 + r as i64); for px in row[x * 4..(x + w) * 4].chunks_exact_mut(4) { px.copy_from_slice(&[c[0], c[1], c[2], 255]) } }
    }
    pub fn copy(&mut self, sx: u32, sy: u32, d: &Dst) {
        let (w, sx, dx) = (d.w as usize, sx as usize, d.x as usize);
        let rows: Vec<usize> = if d.y > sy { (0..d.h as usize).rev().collect() } else { (0..d.h as usize).collect() };
        for r in rows {
            let src = self.row(sy as i64 + r as i64).map(|s| s[sx * 4..(sx + w) * 4].to_vec()).unwrap_or_else(|| vec![0; w * 4]);
            self.row_mut(d.y as i64 + r as i64)[dx * 4..(dx + w) * 4].copy_from_slice(&src);
        }
    }
    /// 按视口 y（区域顶的内容行）合成区域画面：没有内容的行（alpha=0）由调用方的占位色兜底。测试 / 校验用
    pub fn compose(&self, view_y: i64, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; self.w * h * 4];
        for r in 0..h { if let Some(row) = self.row(view_y + r as i64) { out[r * self.w * 4..(r + 1) * self.w * 4].copy_from_slice(row) } }
        for (_, d, px) in &self.overlays {
            for rr in 0..d.h as usize { let y = d.y as i64 + rr as i64 - view_y; if y < 0 || y >= h as i64 { continue }
                let o = (y as usize * self.w + d.x as usize) * 4; out[o..o + d.w as usize * 4].copy_from_slice(&px[rr * d.w as usize * 4..(rr + 1) * d.w as usize * 4]) }
        }
        out
    }
}
