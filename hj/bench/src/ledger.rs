//! cmp 基线（goal-cmp §2）：字节账（确定性，按阶段 × 操作）与耗时账（墙钟，单独输出）。
//!   hj-bench --ledger <目录> …   写 ledger.{md,json}（无墙钟）、ledger-timing.{md,json}、frames.tsv（逐帧，不入库）
//! 只读：不改编码决策与码流；每帧 Σ分项 == 17 B 帧头 + 操作流长度（不符直接 panic）。

use std::collections::HashSet;
use std::fmt::Write as _;

use hjvc::{Encoded, hash64};
use serde_json::{Value, json};

/// 字节分项。`hdr17` 是 proto 帧头；`lit_hdr` = LIT 的 tag + 矩形 + 长度 + 编码器 id；`guard` 是镜像守卫补发的整条 LIT。
pub const CATS: [&str; 13] = ["hdr17", "frame_ref", "copy", "sprite_ref", "retain", "drop", "fill", "lit_hdr", "lit_zstd", "lit_xform", "lit_delta", "lit_jpeg", "guard"];
const N: usize = CATS.len();
const HDR: usize = 0;
const C_REF: usize = 1;
const C_COPY: usize = 2;
const C_SPR: usize = 3;
const C_RETAIN: usize = 4;
const C_DROP: usize = 5;
const C_FILL: usize = 6;
const C_LITH: usize = 7;
const C_Z: usize = 8; // 8..=11 = 码流 id 1..=4
const C_GUARD: usize = 12;

pub const PHASES: [&str; 7] = ["first", "fwd", "turn", "back", "other", "page", "settle"];
const P_FIRST: usize = 0;
const P_FWD: usize = 1;
const P_TURN: usize = 2;
const P_BACK: usize = 3;
const P_OTHER: usize = 4;
const P_PAGE: usize = 5;
const P_SETTLE: usize = 6;

fn varint(b: &[u8], p: &mut usize) -> usize {
    let (mut n, mut s) = (0usize, 0);
    loop {
        let x = b[*p];
        *p += 1;
        n |= ((x & 0x7f) as usize) << s;
        s += 7;
        if x & 0x80 == 0 { return n; }
    }
}

/// LIT 矩形（含守卫标志）：用于「回看重复」估计。
struct Lit { rect: [usize; 4], bytes: u32, guard: bool, codec: usize, pay: (usize, usize) }

/// 逐操作解析操作流，把每个字节记到某个分项；返回 (分项, LIT 列表)。
enum PoolOp { Retain(u64, usize, usize), Drop(u64) }

fn walk(ops: &[u8], guard_bytes: usize) -> ([u32; N], Vec<Lit>, Vec<PoolOp>) {
    let mut c = [0u32; N];
    let mut lits = Vec::new();
    let mut pops = Vec::new();
    let (mut p, gstart) = (0usize, ops.len() - guard_bytes);
    while p < ops.len() {
        let s = p;
        let tag = ops[p];
        p += 1;
        let guard = s >= gstart;
        match tag {
            hjvc::op::FRAME_REF => { varint(ops, &mut p); c[C_REF] += (p - s) as u32; }
            hjvc::op::COPY => { for _ in 0..6 { varint(ops, &mut p); } c[C_COPY] += (p - s) as u32; }
            hjvc::op::SPRITE_REF => { p += 8; for _ in 0..3 { varint(ops, &mut p); } c[C_SPR] += (p - s) as u32; }
            hjvc::op::RETAIN => { let id = u64::from_le_bytes(ops[p..p + 8].try_into().unwrap()); p += 8; let y = varint(ops, &mut p); let n = varint(ops, &mut p); pops.push(PoolOp::Retain(id, y, n)); c[C_RETAIN] += (p - s) as u32; }
            hjvc::op::DROP => { pops.push(PoolOp::Drop(u64::from_le_bytes(ops[p..p + 8].try_into().unwrap()))); p += 8; c[C_DROP] += (p - s) as u32; }
            hjvc::op::FILL => { for _ in 0..4 { varint(ops, &mut p); } p += 3; c[C_FILL] += (p - s) as u32; }
            hjvc::op::LIT => {
                let v: Vec<usize> = (0..5).map(|_| varint(ops, &mut p)).collect();
                let codec = ops[p] as usize; // 载荷首字节 = 编码器 id
                let pay = (p + 1, v[4] - 1);
                p += v[4];
                let total = (p - s) as u32;
                if guard {
                    c[C_GUARD] += total;
                } else {
                    let hdr = (p - s - (v[4] - 1)) as u32; // tag + 5 个 varint + 编码器 id
                    c[C_LITH] += hdr;
                    c[C_Z + codec - 1] += total - hdr;
                }
                lits.push(Lit { rect: [v[0], v[1], v[2], v[3]], bytes: total, guard, codec, pay });
            }
            t => panic!("ledger: 未知操作码 {t}"),
        }
    }
    assert_eq!(p, ops.len());
    (c, lits, pops)
}

#[derive(Default, Clone)]
pub struct Tm {
    pub total: u32, pub diff: u32, pub motion: u32, pub find: u32, pub apply: u32, pub pool: u32, pub edge: u32, pub block: u32,
    pub resid: u32, pub zstd: u32, pub jpeg: u32, pub rects: u32, pub lossy: u32, pub retain: u32, pub mirror: u32, pub guard: u32, pub tb: u32, pub dl: u32,
    pub tables: u32, pub zstd_n: u32,
}

#[derive(Clone)]
pub struct Rec {
    pub i: usize,
    pub t: u32,
    pub bytes: u32,
    pub phase: usize,
    pub cats: [u32; N],
    pub origin: i64,
    pub epoch: u32,
    pub d: i64,
    pub verified: f32,
    pub copies: u32,
    pub resid_rows: u32,
    pub tm: Tm,
    /// 本帧每个字面量矩形（x, y, w, h, 字节, 是否守卫补发, 编码），只读导出 lits.tsv
    pub lits: Vec<([usize; 4], u32, bool, usize)>,
}

/// 试压候选的累计（确定性）。
#[derive(Default, Clone)]
pub struct Trial { pub tb_n: u64, pub tb_plain_wins: u64, pub tb_saved: u64, pub dl_n: u64, pub dl_wins: u64, pub dl_saved: u64, pub dl_skip: u64, pub zstd_n: u64, pub tables: u64, pub tables_frames: u64 }

pub struct Ledger {
    pub name: String,
    w: usize,
    h: usize,
    pub recs: Vec<Rec>,
    // 阶段器
    first: bool,
    last_o: i64,
    last_epoch: Option<u32>,
    last_dir: i64,
    seen: (i64, i64),
    prev_px: Vec<u32>,
    // 回看重复估计
    rows_seen: HashSet<u64>,
    cells_seen: HashSet<u64>,
    /// [阶段][类: 纯色行, 夹入的未变行, 上一帧有（别处）, 更早才见过, 仅各格见过, 全新] → LIT 字节（按行数折算）
    pub dup: [[f64; 9]; 7],
    pub trial: Trial,
    pub settle_bytes: [u64; 2],
    pub fast: bool,
    /// HJ_CANDS=1：候选表示 / 压缩器对照（见 cands.rs）
    pub cands: Option<crate::cands::Cands>,
    /// 非守卫 LIT（含 JPEG 单列）按矩形内不同颜色数分桶：[≤2, ≤4, ≤16, ≤64, ≤256, >256, JPEG] × [矩形数, 字节, 像素]。
    pub colors: [[u64; 3]; 7],
    // 池镜像（只从操作流还原）：条带 id → 各行中间带哈希；行哈希引用计数；曾登记过的行哈希
    strips: std::collections::HashMap<u64, Vec<u64>>,
    pool_rows: std::collections::HashMap<u64, u32>,
    ever: HashSet<u64>,
    pub pool_peak_bytes: u64,
    pub pool_peak_strips: usize,
}

const NCELL: usize = 8;

impl Ledger {
    pub fn new(name: &str, w: usize, h: usize, fast: bool) -> Self {
        Ledger { name: name.to_string(), w, h, recs: Vec::new(), first: true, last_o: 0, last_epoch: None, last_dir: 0, seen: (0, 0), prev_px: Vec::new(),
            rows_seen: HashSet::new(), cells_seen: HashSet::new(), dup: [[0.0; 9]; 7], trial: Trial::default(), settle_bytes: [0; 2], fast, cands: std::env::var_os("HJ_CANDS").map(|_| crate::cands::Cands::new()), colors: [[0; 3]; 7], strips: Default::default(), pool_rows: Default::default(), ever: HashSet::new(), pool_peak_bytes: 0, pool_peak_strips: 0 }
    }

    fn mid(&self, r: usize) -> (usize, usize) {
        let (lo, hi) = if self.w > 144 { (40, self.w - 40) } else { (0, self.w) };
        (r * self.w + lo, r * self.w + hi)
    }

    /// 一条变化帧：`px` 是编码器输入（真值）；`dt_us` 是 `enc` 的墙钟。
    pub fn frame(&mut self, i: usize, t: u32, e: &Encoded, msg_len: usize, px: &[u32], dt_us: u32) {
        let h = self.h;
        let st = &e.stat;
        let (mut cats, lits, pops) = walk(&e.ops, st.probe.guard_bytes as usize);
        cats[HDR] = 17;
        let lits_out: Vec<([usize; 4], u32, bool, usize)> = lits.iter().map(|l| (l.rect, l.bytes, l.guard, l.codec)).collect();
        if let Some(c) = self.cands.as_mut() {
            for l in lits.iter().filter(|l| !l.guard && (1..=3).contains(&l.codec)) { c.rect(px, self.w, l.rect, l.codec, &e.ops[l.pay.0..l.pay.0 + l.pay.1]); }
            let rs: Vec<([usize; 4], u32)> = lits.iter().filter(|l| !l.guard && (1..=3).contains(&l.codec)).map(|l| (l.rect, l.pay.1 as u32)).collect();
            c.ibc_frame(px, &self.prev_px, self.w, self.h, &rs);
        }
        let sum: u32 = cats.iter().sum();
        assert_eq!(sum as usize, msg_len, "字节账不平：帧 {i}");
        // 阶段
        let (o, hh) = (e.origin, h as i64);
        let scroll = st.copies > 0;
        let mut d = 0i64;
        let phase = if self.first {
            self.seen = (o, o + hh);
            P_FIRST
        } else if st.frame_ref || self.last_epoch != Some(e.epoch) {
            self.seen = (o, o + hh);
            self.last_dir = 0;
            P_PAGE
        } else if scroll {
            d = o - self.last_o;
            let dir = d.signum();
            let turned = self.last_dir != 0 && dir != 0 && dir != self.last_dir;
            let inside = o >= self.seen.0 && o + hh <= self.seen.1;
            self.seen = (self.seen.0.min(o), self.seen.1.max(o + hh));
            if dir != 0 { self.last_dir = dir; }
            if turned { P_TURN } else if inside { P_BACK } else { P_FWD }
        } else {
            P_OTHER
        };
        self.first = false;
        self.last_o = o;
        self.last_epoch = Some(e.epoch);
        // 滚动位移核验：位移 sp = −Δ原点（>0 = 内容向下）；用上一张真值帧按 sp 平移后，中间带逐行对本帧
        let mut verified = 0f32;
        if !self.fast && scroll && d != 0 && !self.prev_px.is_empty() {
            let sp = -d;
            let mut ok = 0usize;
            for r in 0..h as i64 {
                let r0 = r - sp;
                if r0 < 0 || r0 >= hh { continue; }
                let (a0, a1) = self.mid(r as usize);
                let (b0, b1) = self.mid(r0 as usize);
                if px[a0..a1] == self.prev_px[b0..b1] && !px[a0..a1].windows(2).all(|p| p[0] == p[1]) { ok += 1; }
            }
            verified = ok as f32 / h as f32;
        }
        if !self.fast { self.dup_account(phase, px, &lits); self.pool_apply(&pops); self.color_account(px, &lits); }
        let pr = &st.probe;
        let tr = &mut self.trial;
        tr.tb_n += pr.tb_n as u64; tr.tb_plain_wins += pr.tb_plain_wins as u64; tr.tb_saved += pr.tb_saved as u64;
        tr.dl_n += pr.dl_n as u64; tr.dl_wins += pr.dl_wins as u64; tr.dl_saved += pr.dl_saved as u64; tr.dl_skip += pr.dl_skip as u64;
        tr.zstd_n += pr.zstd_n as u64; tr.tables += pr.cell_tables as u64; tr.tables_frames += (pr.cell_tables > 0) as u64;
        let tm = Tm { total: dt_us, diff: st.us_diff, motion: st.us_motion, find: st.us_find, apply: pr.us_apply, pool: pr.us_pool, edge: pr.us_edge, block: pr.us_block,
            resid: st.us_resid, zstd: pr.us_zstd, jpeg: pr.us_jpeg, rects: pr.us_rects, lossy: pr.us_lossy, retain: pr.us_retain, mirror: st.us_mirror, guard: st.us_guard, tb: pr.us_tb, dl: pr.us_dl,
            tables: pr.cell_tables, zstd_n: pr.zstd_n };
        self.recs.push(Rec { i, t, bytes: msg_len as u32, phase, cats, origin: o, epoch: e.epoch, d, verified, copies: st.copies, resid_rows: st.rows_resid, tm, lits: lits_out });
        // 更新「见过」集合与上一帧真值
        if !self.fast {
            self.remember(px);
            self.prev_px.clear();
            self.prev_px.extend_from_slice(px);
        }
    }

    /// 停稳修复（Exact / Refine）：整条算 settle 阶段；字节已经含在总额里。
    pub fn repair(&mut self, i: usize, t: u32, e: &Encoded, msg_len: usize, exact: bool) {
        let (mut cats, _, _) = walk(&e.ops, e.stat.probe.guard_bytes as usize);
        cats[HDR] = 17;
        assert_eq!(cats.iter().sum::<u32>() as usize, msg_len, "字节账不平：修复帧");
        self.settle_bytes[exact as usize] += msg_len as u64;
        self.recs.push(Rec { i, t, bytes: msg_len as u32, phase: P_SETTLE, cats, origin: e.origin, epoch: e.epoch, d: 0, verified: 0.0, copies: 0, resid_rows: 0, tm: Tm::default(), lits: Vec::new() });
    }

    /// 按本帧操作流更新池镜像：RETAIN 登记上一帧 [y, y+n) 行（编码器在本帧开始时的画面），DROP 删除。
    fn pool_apply(&mut self, pops: &[PoolOp]) {
        for op in pops {
            match *op {
                PoolOp::Retain(id, y, n) => {
                    if self.strips.contains_key(&id) || self.prev_px.is_empty() { continue; }
                    let rows: Vec<u64> = (y..y + n).map(|r| { let (a, b) = self.mid(r); hash64(&self.prev_px[a..b]) }).collect();
                    for &hh in &rows { *self.pool_rows.entry(hh).or_insert(0) += 1; self.ever.insert(hh); }
                    self.strips.insert(id, rows);
                }
                PoolOp::Drop(id) => {
                    if let Some(rows) = self.strips.remove(&id) {
                        for hh in rows { if let Some(c) = self.pool_rows.get_mut(&hh) { *c -= 1; if *c == 0 { self.pool_rows.remove(&hh); } } }
                    }
                }
            }
        }
        let bytes: u64 = self.strips.values().map(|r| (r.len() * self.w * 4) as u64).sum();
        self.pool_peak_bytes = self.pool_peak_bytes.max(bytes);
        self.pool_peak_strips = self.pool_peak_strips.max(self.strips.len());
    }

    fn color_account(&mut self, px: &[u32], lits: &[Lit]) {
        let w = self.w;
        for l in lits.iter().filter(|l| !l.guard) {
            let [x, y, rw, rh] = l.rect;
            let b = if l.codec == 4 { 6 } else {
                let mut set: HashSet<u32> = HashSet::new();
                'o: for r in y..y + rh { for &p in &px[r * w + x..r * w + x + rw] { set.insert(p); if set.len() > 256 { break 'o; } } }
                match set.len() { 0..=2 => 0, 3..=4 => 1, 5..=16 => 2, 17..=64 => 3, 65..=256 => 4, _ => 5 }
            };
            self.colors[b][0] += 1; self.colors[b][1] += l.bytes as u64; self.colors[b][2] += (rw * rh) as u64;
        }
    }

    /// 第 r 行第 k 格是否纯色（纯色格到处都有，不能算「见过」的证据）。
    fn cell_plain(&self, px: &[u32], r: usize, k: usize) -> bool {
        let (a, b) = self.mid(r);
        let n = b - a;
        px[a + n * k / NCELL..a + n * (k + 1) / NCELL].windows(2).all(|p| p[0] == p[1])
    }

    fn cell_hashes(&self, px: &[u32], r: usize, out: &mut [u64; NCELL]) {
        let (a, b) = self.mid(r);
        let n = b - a;
        for (k, o) in out.iter_mut().enumerate() { *o = hash64(&px[a + n * k / NCELL..a + n * (k + 1) / NCELL]); }
    }

    /// 本帧 LIT 里的每一行：它是否已经在更早显示过的画面里出现过（整行 / 仅各格）。只是「已出现」的上界，不代表池里一定留得住。
    fn dup_account(&mut self, phase: usize, px: &[u32], lits: &[Lit]) {
        let w = self.w;
        let mut cells = [0u64; NCELL];
        let (lo, hi) = if w > 144 { (40, w - 40) } else { (0, w) };
        let n = hi - lo;
        let prev_rows: HashSet<u64> = if self.prev_px.is_empty() || lits.iter().all(|l| l.guard) { HashSet::new() } else { (0..self.h).map(|r| { let (a, b) = self.mid(r); hash64(&self.prev_px[a..b]) }).collect() };
        for l in lits.iter().filter(|l| !l.guard) {
            let [x, y, rw, rh] = l.rect;
            let per_row = l.bytes as f64 / rh as f64;
            // 矩形覆盖：只在边缘带（滚动条 / 渐隐）/ 覆盖中间带 ≥90% / 其余局部
            let edge_only = lo > 0 && (x + rw <= lo || x >= hi);
            let full_band = x <= lo + n / 20 && x + rw + n / 20 >= hi;
            for r in y..y + rh {
                let row = &px[r * w + x..r * w + x + rw];
                if row.windows(2).all(|p| p[0] == p[1]) { self.dup[phase][0] += per_row; continue; }
                if !self.prev_px.is_empty() && row == &self.prev_px[r * w + x..r * w + x + rw] { self.dup[phase][1] += per_row; continue; }
                if edge_only { self.dup[phase][2] += per_row; continue; }
                self.cell_hashes(px, r, &mut cells);
                if !full_band {
                    // 局部矩形：只看完全落在矩形内的格；它们都见过 = 局部相同，否则算全新
                    let ks: Vec<usize> = (0..NCELL).filter(|&k| lo + n * k / NCELL >= x && lo + n * (k + 1) / NCELL <= x + rw).collect();
                    let ks: Vec<usize> = ks.into_iter().filter(|&k| !self.cell_plain(px, r, k)).collect();
                    let seen = !ks.is_empty() && ks.iter().all(|&k| self.cells_seen.contains(&cells[k]));
                    self.dup[phase][if seen { 7 } else { 8 }] += per_row;
                    continue;
                }
                let (a, b) = self.mid(r);
                let hh = hash64(&px[a..b]);
                if prev_rows.contains(&hh) { self.dup[phase][3] += per_row; continue; }
                if self.rows_seen.contains(&hh) {
                    let k = if self.pool_rows.contains_key(&hh) { 4 } else if self.ever.contains(&hh) { 5 } else { 6 };
                    self.dup[phase][k] += per_row;
                    continue;
                }
                let ks: Vec<usize> = (0..NCELL).filter(|&k| !self.cell_plain(px, r, k)).collect();
                let all = !ks.is_empty() && ks.iter().all(|&k| self.cells_seen.contains(&cells[k]));
                self.dup[phase][if all { 7 } else { 8 }] += per_row;
            }
        }
    }

    fn remember(&mut self, px: &[u32]) {
        let mut cells = [0u64; NCELL];
        for r in 0..self.h {
            let (a, b) = self.mid(r);
            // 与上一张真值相同的行早已登记
            if !self.prev_px.is_empty() && px[r * self.w..(r + 1) * self.w] == self.prev_px[r * self.w..(r + 1) * self.w] { continue; }
            self.rows_seen.insert(hash64(&px[a..b]));
            self.cell_hashes(px, r, &mut cells);
            for c in cells { self.cells_seen.insert(c); }
        }
    }
}

// ───────────── 汇总 ─────────────

pub fn pctl(v: &[u32], p: f64) -> u32 {
    if v.is_empty() { return 0; }
    let mut s = v.to_vec();
    s.sort_unstable();
    s[((p * s.len() as f64).ceil() as usize).clamp(1, s.len()) - 1]
}

/// 稳定滚动段：连续 ≥6 帧、同 epoch、同方向、位移非 0、位移核验 ≥0.3。
pub struct Seg { pub scene: String, pub from: usize, pub n: usize, pub dir: i64, pub bytes: u64, pub disp: u64, pub verified_med: f32, pub speed_cv: f32 }

pub fn segments(l: &Ledger) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut cur: Vec<&Rec> = Vec::new();
    let flush = |cur: &mut Vec<&Rec>, out: &mut Vec<Seg>| {
        if cur.len() >= 6 {
            let mut vs: Vec<f32> = cur.iter().map(|r| r.verified).collect();
            vs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let ds: Vec<f64> = cur.iter().map(|r| r.d.unsigned_abs() as f64).collect();
            let mean = ds.iter().sum::<f64>() / ds.len() as f64;
            let var = ds.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / ds.len() as f64;
            out.push(Seg { scene: l.name.clone(), from: cur[0].i, n: cur.len(), dir: cur[0].d.signum(), bytes: cur.iter().map(|r| r.bytes as u64).sum(), disp: cur.iter().map(|r| r.d.unsigned_abs()).sum(),
                verified_med: vs[vs.len() / 2], speed_cv: (var.sqrt() / mean.max(1e-9)) as f32 });
        }
        cur.clear();
    };
    for r in l.recs.iter().filter(|r| r.phase != P_SETTLE) {
        let ok = r.d != 0 && r.copies > 0 && r.verified >= 0.3 && r.phase != P_PAGE && r.phase != P_FIRST;
        if !ok { flush(&mut cur, &mut out); continue; }
        if let Some(p) = cur.last() {
            if p.epoch != r.epoch || p.d.signum() != r.d.signum() || p.i + 1 != r.i { flush(&mut cur, &mut out); }
        }
        cur.push(r);
    }
    flush(&mut cur, &mut out);
    out
}

fn scene_kind(name: &str) -> &str { name.split('/').nth(1).unwrap_or("?") }
fn app_of(name: &str) -> &str { name.split('/').next().unwrap_or("?") }

fn matrix(recs: &[&Rec]) -> ([[u64; N]; 7], [u64; 7]) {
    let mut m = [[0u64; N]; 7];
    let mut n = [0u64; 7];
    for r in recs { for k in 0..N { m[r.phase][k] += r.cats[k] as u64; } n[r.phase] += 1; }
    (m, n)
}

fn mat_json(m: &[[u64; N]; 7], n: &[u64; 7]) -> Value {
    let mut o = serde_json::Map::new();
    for p in 0..7 {
        let by: serde_json::Map<String, Value> = CATS.iter().enumerate().map(|(k, c)| (c.to_string(), json!(m[p][k]))).collect();
        o.insert(PHASES[p].to_string(), json!({"frames": n[p], "bytes": m[p].iter().sum::<u64>(), "by": by}));
    }
    Value::Object(o)
}

fn top_bytes(recs: &[(&str, &Rec)], k: usize) -> Value {
    let mut v: Vec<_> = recs.to_vec();
    v.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then(a.0.cmp(b.0)).then(a.1.i.cmp(&b.1.i)));
    Value::Array(v.iter().take(k).map(|(s, r)| {
        let by: serde_json::Map<String, Value> = CATS.iter().enumerate().filter(|(i, _)| r.cats[*i] > 0).map(|(i, c)| (c.to_string(), json!(r.cats[i]))).collect();
        json!({"scene": s, "frame": r.i, "t_ms": r.t, "phase": PHASES[r.phase], "bytes": r.bytes, "by": by, "copies": r.copies, "resid_rows": r.resid_rows})
    }).collect())
}

/// 写 ledger.{md,json}（确定性）。
pub fn write_cands(dir: &str, ls: &[Ledger], total_bytes: u64) {
    let mut all = crate::cands::Cands::new();
    let mut per = Vec::new();
    for l in ls { if let Some(c) = &l.cands { all.merge(c); per.push(json!({"scene": l.name, "cands": c.json()})); } }
    if per.is_empty() { return; }
    std::fs::write(format!("{dir}/cands.md"), all.md(total_bytes)).unwrap();
    std::fs::write(format!("{dir}/cands.json"), serde_json::to_string_pretty(&json!({"all": all.json(), "scenes": per})).unwrap() + "\n").unwrap();
}

pub fn write_bytes(dir: &str, ls: &[Ledger], params: &str) {
    let all: Vec<(&str, &Rec)> = ls.iter().flat_map(|l| l.recs.iter().map(move |r| (l.name.as_str(), r))).collect();
    let rec_refs: Vec<&Rec> = all.iter().map(|x| x.1).collect();
    let total: u64 = rec_refs.iter().map(|r| r.bytes as u64).sum();
    let (gm, gn) = matrix(&rec_refs);
    assert_eq!(gm.iter().flatten().sum::<u64>(), total);
    let sizes: Vec<u32> = rec_refs.iter().map(|r| r.bytes).collect();
    let mut md = String::new();
    let _ = writeln!(md, "# 字节账（cmp 基线）\n\n参数：`{params}`；口径：`msg::frame` 长度（17 B 帧头 + 操作流），不含 WS/TLS；`settle` = 静止满 1 s 的 Exact 修复消息，已在总额内。\n");
    let _ = writeln!(md, "总计 **{total} B（{:.1} KB）**，消息 {} 条；Σ分项 == 总额（逐帧断言）。\n", total as f64 / 1e3, sizes.len());
    // 阶段 × 分项
    let _ = writeln!(md, "## 全语料：阶段 × 分项（B）\n");
    let _ = write!(md, "| 阶段 | 消息 | 合计 | % |");
    for c in CATS { let _ = write!(md, " {c} |"); }
    let _ = writeln!(md);
    let _ = writeln!(md, "|---|---:|---:|---:|{}", "---:|".repeat(N));
    for p in 0..7 {
        let s: u64 = gm[p].iter().sum();
        let _ = write!(md, "| {} | {} | {} | {:.1} |", PHASES[p], gn[p], s, 100.0 * s as f64 / total as f64);
        for k in 0..N { let _ = write!(md, " {} |", gm[p][k]); }
        let _ = writeln!(md);
    }
    let _ = write!(md, "| **合计** | {} | {} | 100 |", sizes.len(), total);
    for k in 0..N { let _ = write!(md, " {} |", gm.iter().map(|r| r[k]).sum::<u64>()); }
    let _ = writeln!(md, "\n");
    // 分项占比
    let _ = writeln!(md, "分项占总额：");
    for k in 0..N { let s: u64 = gm.iter().map(|r| r[k]).sum(); let _ = write!(md, "{} {:.1}%　", CATS[k], 100.0 * s as f64 / total as f64); }
    let _ = writeln!(md, "\n");
    // 每场景
    let _ = writeln!(md, "## 每场景（B）\n\n| trace | 消息 | 总 | P50 | P95 | P99 | 最大 | first | fwd | turn | back | other | page | settle |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    let mut scenes = Vec::new();
    for l in ls {
        let rs: Vec<&Rec> = l.recs.iter().collect();
        let (m, n) = matrix(&rs);
        let sz: Vec<u32> = rs.iter().map(|r| r.bytes).collect();
        let tot: u64 = sz.iter().map(|&b| b as u64).sum();
        let _ = write!(md, "| {} | {} | {} | {} | {} | {} | {} |", l.name, sz.len(), tot, pctl(&sz, 0.5), pctl(&sz, 0.95), pctl(&sz, 0.99), sz.iter().max().unwrap_or(&0));
        for p in 0..7 { let _ = write!(md, " {} |", m[p].iter().sum::<u64>()); }
        let _ = writeln!(md);
        scenes.push(json!({"scene": l.name, "messages": sz.len(), "bytes": tot, "p50": pctl(&sz, 0.5), "p95": pctl(&sz, 0.95), "p99": pctl(&sz, 0.99), "max": sz.iter().max(), "phases": mat_json(&m, &n),
            "settle_exact_bytes": l.settle_bytes[1], "settle_refine_bytes": l.settle_bytes[0]}));
    }
    // 总体分位与最大帧
    let _ = writeln!(md, "\n## 单帧分布（全语料 {} 条消息）\n\nP50 {} / P90 {} / P95 {} / P99 {} / 最大 {} B", sizes.len(), pctl(&sizes, 0.5), pctl(&sizes, 0.9), pctl(&sizes, 0.95), pctl(&sizes, 0.99), sizes.iter().max().unwrap_or(&0));
    let tb = top_bytes(&all, 10);
    let _ = writeln!(md, "\n### 最大 10 个包\n\n| # | trace | 帧 | t ms | 阶段 | 字节 | 主要分项 |\n|---:|---|---:|---:|---|---:|---|");
    for (k, v) in tb.as_array().unwrap().iter().enumerate() {
        let mut by: Vec<(String, u64)> = v["by"].as_object().unwrap().iter().map(|(k, x)| (k.clone(), x.as_u64().unwrap())).collect();
        by.sort_by(|a, b| b.1.cmp(&a.1));
        let s: Vec<String> = by.iter().take(3).map(|(k, x)| format!("{k} {x}")).collect();
        let _ = writeln!(md, "| {} | {} | {} | {} | {} | {} | {} |", k + 1, v["scene"].as_str().unwrap(), v["frame"], v["t_ms"], v["phase"].as_str().unwrap(), v["bytes"], s.join("，"));
    }
    // 按场景类型（drag3s/wheel/fling/canvas）汇总阶段
    let _ = writeln!(md, "\n## 按场景类型 × 阶段（B）\n\n| 类型 | trace 数 | 总 | first | fwd | turn | back | other | page | settle |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    let mut kinds: Vec<&str> = ls.iter().map(|l| scene_kind(&l.name)).collect();
    kinds.sort(); kinds.dedup();
    for k in kinds {
        let rs: Vec<&Rec> = ls.iter().filter(|l| scene_kind(&l.name) == k).flat_map(|l| l.recs.iter()).collect();
        let (m, _) = matrix(&rs);
        let _ = write!(md, "| {} | {} | {} |", k, ls.iter().filter(|l| scene_kind(&l.name) == k).count(), rs.iter().map(|r| r.bytes as u64).sum::<u64>());
        for p in 0..7 { let _ = write!(md, " {} |", m[p].iter().sum::<u64>()); }
        let _ = writeln!(md);
    }
    // 稳定滚动段每千像素位移字节
    let mut seg_json = Vec::new();
    let _ = writeln!(md, "\n## 稳定滚动段：每千像素位移字节\n\n`1000 × 段内字节 / Σ|位移|`。段 = 连续 ≥6 帧、同 epoch、同向、位移≠0、带内逐行位移核验（用上一张真值帧平移后与本帧中间带比，≥30% 的行相等）。位移取编码器的内容原点差（与核验独立：核验只用真值像素）。固定栏、换页、首帧、静止、修复单列在上表，不入分母。\n");
    let _ = writeln!(md, "| trace | 段数 | 段内帧 | Σ位移 px | 段内字节 | **B/千px** | 其中 fwd 帧 B/千px | back 帧 B/千px | 非段字节 |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    let (mut tb_all, mut td_all) = (0u64, 0u64);
    for l in ls {
        let sg = segments(l);
        if sg.is_empty() { continue; }
        let (nb, nd, nf): (u64, u64, usize) = (sg.iter().map(|s| s.bytes).sum(), sg.iter().map(|s| s.disp).sum(), sg.iter().map(|s| s.n).sum());
        let (mut fb, mut fd, mut bb, mut bd) = (0u64, 0u64, 0u64, 0u64);
        for s in &sg {
            for r in l.recs.iter().filter(|r| r.i >= s.from && r.i < s.from + s.n && r.phase != P_SETTLE) {
                if r.phase == P_BACK { bb += r.bytes as u64; bd += r.d.unsigned_abs(); } else { fb += r.bytes as u64; fd += r.d.unsigned_abs(); }
            }
        }
        tb_all += nb; td_all += nd;
        let tot: u64 = l.recs.iter().map(|r| r.bytes as u64).sum();
        let f = |b: u64, d: u64| if d > 0 { format!("{:.0}", 1000.0 * b as f64 / d as f64) } else { "-".into() };
        let _ = writeln!(md, "| {} | {} | {} | {} | {} | **{}** | {} | {} | {} |", l.name, sg.len(), nf, nd, nb, f(nb, nd), f(fb, fd), f(bb, bd), tot - nb);
        for s in &sg { seg_json.push(json!({"scene": s.scene, "from": s.from, "frames": s.n, "dir": s.dir, "bytes": s.bytes, "disp_px": s.disp, "bytes_per_kpx": 1000.0 * s.bytes as f64 / s.disp as f64, "verified_median": s.verified_med, "speed_cv": s.speed_cv})); }
    }
    if td_all > 0 { let _ = writeln!(md, "\n全语料稳定段合计：{} B / {} px = **{:.0} B/千px**", tb_all, td_all, 1000.0 * tb_all as f64 / td_all as f64); }
    // 回看重复（C 的上界）
    let _ = writeln!(md, "\n## 残差里「已出现过」的内容（C / A 的上界，非可取回量）\n\n对每条非守卫 LIT，逐行归类（先到先得）：**纯色行**；**夹入的未变行**（矩形里与上一帧同一位置完全相同，delta 下近乎零成本）；**仅边缘带**（矩形完全落在左右 40 px 边缘带：滚动条 / 渐隐，池贴整行后常剩这个）；其余只对**覆盖中间带 ≥90% 的矩形**做整行判断，局部矩形只看完全落在矩形内的格；**上一帧别处有**（中间带整行哈希在上一帧出现过，只是位置不同——位移/分段没搬到，属 A 的范围）；**更早才见过**（整行在更早的帧显示过，上一帧没有——字典的潜在对象），再按池状态（由操作流 RETAIN/DROP 还原，查找用本帧开始时的池）拆成：**仍在池**（池里有这一行却没被取用：段太短 / 单行 / 查找漏）、**已淘汰**（曾登记、现已 DROP）、**从未登记**；**仅格见过**（矩形内全部非纯色格都显示过、整行没有；纯色格不算证据）；**全新**。LIT 字节按行数折算（同一矩形内各行共享压缩，折算粗糙）。**只证明内容曾显示过，不证明池里还留着或本可命中**（淘汰、未登记、位置不同都可能），做 C 前还要按 §3C 分类。\n");
    let _ = writeln!(md, "| 阶段 | LIT 字节 | 纯色 | 夹入未变 | 仅边缘带 | 上一帧别处有 | 更早·仍在池 | 更早·已淘汰 | 更早·从未登记 | 仅格见过 | 全新 |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    let mut dup_json = serde_json::Map::new();
    let names = ["solid_rows", "clean_in_rect", "edge_band_rect", "row_in_prev_elsewhere", "older_in_pool", "older_evicted", "older_never_retained", "cells_seen", "new"];
    let mut tot_v = [0f64; 9];
    for p in 0..7 {
        let v: [f64; 9] = std::array::from_fn(|k| ls.iter().map(|l| l.dup[p][k]).sum());
        let s: f64 = v.iter().sum();
        if s == 0.0 { continue; }
        for k in 0..9 { tot_v[k] += v[k]; }
        let _ = writeln!(md, "| {} | {:.0} | {} |", PHASES[p], s, v.iter().map(|x| format!("{:.0} ({:.0}%)", x, 100.0 * x / s)).collect::<Vec<_>>().join(" | "));
        let mut o = serde_json::Map::new();
        o.insert("lit_bytes".into(), json!(s.round()));
        for k in 0..9 { o.insert(names[k].into(), json!(v[k].round())); }
        dup_json.insert(PHASES[p].into(), Value::Object(o));
    }
    let ts: f64 = tot_v.iter().sum();
    let _ = writeln!(md, "| **合计** | {:.0} | {} |", ts, tot_v.iter().map(|x| format!("{:.0} ({:.0}%)", x, 100.0 * x / ts)).collect::<Vec<_>>().join(" | "));
    // 试压候选
    let t: Trial = ls.iter().fold(Trial::default(), |mut a, l| { let b = &l.trial; a.tb_n += b.tb_n; a.tb_plain_wins += b.tb_plain_wins; a.tb_saved += b.tb_saved; a.dl_n += b.dl_n; a.dl_wins += b.dl_wins; a.dl_saved += b.dl_saved; a.dl_skip += b.dl_skip; a.zstd_n += b.zstd_n; a.tables += b.tables; a.tables_frames += b.tables_frames; a });
    let _ = writeln!(md, "\n## LIT 按矩形内不同颜色数分桶（B 的少色 / Palette 候选范围）\n\n非守卫 LIT；JPEG 单列。`bpp` = 压完的字节 × 8 / 像素。只回答「哪些颜色规模占字节」，不代表 Palette 能省（对手是压完的 zstd / delta，见 §3B）。\n");
    let _ = writeln!(md, "| 颜色数 | 矩形数 | LIT 字节 | 占总额 | 像素 | bpp | 平均字节/矩形 |\n|---|---:|---:|---:|---:|---:|---:|");
    let cn = ["≤2", "3–4", "5–16", "17–64", "65–256", ">256", "JPEG"];
    let mut col_json = serde_json::Map::new();
    for k in 0..7 {
        let v: [u64; 3] = std::array::from_fn(|i| ls.iter().map(|l| l.colors[k][i]).sum());
        if v[0] == 0 { continue; }
        let _ = writeln!(md, "| {} | {} | {} | {:.1}% | {} | {:.2} | {} |", cn[k], v[0], v[1], 100.0 * v[1] as f64 / total as f64, v[2], v[1] as f64 * 8.0 / v[2].max(1) as f64, v[1] / v[0]);
        col_json.insert(cn[k].into(), json!({"rects": v[0], "bytes": v[1], "px": v[2]}));
    }
    let _ = writeln!(md, "\n池镜像峰值（操作流还原；编码器上限 64 MB）：");
    for l in ls { let _ = writeln!(md, "- {}：{} 条带，{:.1} MB", l.name, l.pool_peak_strips, l.pool_peak_bytes as f64 / 1e6); }
    let _ = writeln!(md, "\n## 试压与建表计数（确定性；B / A 的前置证据）\n");
    let _ = writeln!(md, "- 「像图片」LIT 两种都压（xform + 普通）：{} 次，普通胜出 {} 次，相对只用 xform 共省 {} B", t.tb_n, t.tb_plain_wins, t.tb_saved);
    let _ = writeln!(md, "- DELTA：扫描 {} 次（面积 ≥64），零差分过半真去压 {} 次、胜出 {} 次、省 {} B；零差分不足半数跳过 {} 次", t.dl_n + t.dl_skip, t.dl_n, t.dl_wins, t.dl_saved, t.dl_skip);
    let _ = writeln!(md, "- 主路径 zstd 压缩调用 {} 次", t.zstd_n);
    let _ = writeln!(md, "- 逐格索引（整行票数不够才建，每格一张表）：{} 帧建了表", t.tables_frames);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(format!("{dir}/ledger.md"), md).unwrap();
    let js = json!({"params": params, "total_bytes": total, "messages": sizes.len(), "phases": mat_json(&gm, &gn),
        "p50": pctl(&sizes, 0.5), "p90": pctl(&sizes, 0.9), "p95": pctl(&sizes, 0.95), "p99": pctl(&sizes, 0.99), "max": sizes.iter().max(), "scenes": scenes,
        "top10_largest": tb, "stable_segments": seg_json, "dup_lit_bytes": dup_json, "lit_by_colors": col_json,
        "trial": {"try_both": {"n": t.tb_n, "plain_wins": t.tb_plain_wins, "saved_vs_xform": t.tb_saved}, "delta": {"tried": t.dl_n, "wins": t.dl_wins, "saved": t.dl_saved, "skipped": t.dl_skip}, "zstd_calls": t.zstd_n, "cell_table_frames": t.tables_frames}});
    std::fs::write(format!("{dir}/ledger.json"), serde_json::to_string_pretty(&js).unwrap() + "\n").unwrap();
    let _ = app_of; // 保留：按 App 汇总时用
}

/// 写 ledger-timing.{md,json}、frames.tsv（墙钟，不参与确定性）。
pub fn write_timing(dir: &str, ls: &[Ledger]) {
    let all: Vec<(&str, &Rec)> = ls.iter().flat_map(|l| l.recs.iter().filter(|r| r.phase != P_SETTLE).map(move |r| (l.name.as_str(), r))).collect();
    let mut md = String::from("# 耗时账（cmp 基线，本机墙钟，不参与确定性）\n\n桌面 i7-14650HX 单线程 release 原生编码，**不是手机、WASM 或端到端**。`总` 是 `Encoder::enc` 墙钟（不含 bench 复制输入帧）。嵌套关系：`find ⊂ 位移段`，`池/边缘/块 ⊂ 位移段`，`zstd/jpeg ⊂ 残差`，`镜像`、`守卫` 与 `比较+哈希`、`位移段`、`残差` 并列；`其他 = 总 − 四段之和`。\n\n");
    let tot: Vec<u32> = all.iter().map(|x| x.1.tm.total).collect();
    let _ = writeln!(md, "全语料 {} 条编码帧：P50 {} / P90 {} / P95 {} / P99 {} / 最大 {} µs\n", tot.len(), pctl(&tot, 0.5), pctl(&tot, 0.9), pctl(&tot, 0.95), pctl(&tot, 0.99), tot.iter().max().unwrap_or(&0));
    let sum = |sel: &dyn Fn(&Tm) -> u32, rs: &[&(&str, &Rec)]| rs.iter().map(|x| sel(&x.1.tm) as u64).sum::<u64>();
    let fields: [(&str, Box<dyn Fn(&Tm) -> u32>); 17] = [
        ("比较+哈希", Box::new(|t| t.diff)), ("位移段", Box::new(|t| t.motion)), ("↳find", Box::new(|t| t.find)), ("↳认下位移后应用", Box::new(|t| t.apply)), ("↳池", Box::new(|t| t.pool)), ("↳边缘", Box::new(|t| t.edge)), ("↳块", Box::new(|t| t.block)),
        ("残差", Box::new(|t| t.resid)), ("↳矩形切分", Box::new(|t| t.rects)), ("↳照片分类+JPEG", Box::new(|t| t.lossy)), ("  其中JPEG", Box::new(|t| t.jpeg)), ("↳字面量编码", Box::new(|t| t.zstd)), ("↳池登记", Box::new(|t| t.retain)), ("镜像", Box::new(|t| t.mirror)), ("守卫", Box::new(|t| t.guard)),
        ("其他", Box::new(|t| t.total.saturating_sub(t.diff + t.motion + t.resid + t.mirror + t.guard))), ("总", Box::new(|t| t.total))];
    let groups: Vec<(String, Vec<&(&str, &Rec)>)> = {
        let mut s: Vec<&(&str, &Rec)> = all.iter().collect();
        s.sort_by_key(|x| std::cmp::Reverse(x.1.tm.total));
        let n = s.len();
        let top = |k: usize| s[..k.max(1).min(n)].to_vec();
        vec![("全部".into(), all.iter().collect()), ("最慢 5%".into(), top(n / 20)), ("最慢 1%".into(), top(n / 100)), ("最慢 10 帧".into(), top(10))]
    };
    let _ = writeln!(md, "## 平均每帧各段耗时（µs）：全部 vs 慢尾\n");
    let _ = write!(md, "| 组 | 帧 |");
    for (n, _) in &fields { let _ = write!(md, " {n} |"); }
    let _ = writeln!(md, "\n|---|---:|{}", "---:|".repeat(fields.len()));
    for (g, rs) in &groups {
        let _ = write!(md, "| {} | {} |", g, rs.len());
        for (_, f) in &fields { let _ = write!(md, " {} |", sum(&**f, rs) / rs.len().max(1) as u64); }
        let _ = writeln!(md);
    }
    // 慢帧里 find 之类的占比
    let _ = writeln!(md, "\n## 最慢 10 帧（编码总耗时）\n\n| # | trace | 帧 | 阶段 | 总 µs | 字节 | 比较 | 位移段 | find | 池 | 边缘 | 块 | 残差 | 字面量 | JPEG | 镜像 | 守卫 | 逐格表 | COPY 数 | 残差行 |\n|---:|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    let mut slow: Vec<&(&str, &Rec)> = all.iter().collect();
    slow.sort_by(|a, b| b.1.tm.total.cmp(&a.1.tm.total).then(a.0.cmp(b.0)).then(a.1.i.cmp(&b.1.i)));
    for (k, (s, r)) in slow.iter().take(10).enumerate() {
        let t = &r.tm;
        let _ = writeln!(md, "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |", k + 1, s, r.i, PHASES[r.phase], t.total, r.bytes, t.diff, t.motion, t.find, t.pool, t.edge, t.block, t.resid, t.zstd, t.jpeg, t.mirror, t.guard, t.tables, r.copies, r.resid_rows);
    }
    let mut big: Vec<&(&str, &Rec)> = all.iter().collect();
    big.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then(a.0.cmp(b.0)).then(a.1.i.cmp(&b.1.i)));
    let _ = writeln!(md, "\n## 最大 10 个包的编码耗时\n\n| # | trace | 帧 | 阶段 | 字节 | 总 µs | 位移段 | 残差 | 字面量 | JPEG | 镜像 | 守卫 | 该帧耗时排名 |\n|---:|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    for (k, (s, r)) in big.iter().take(10).enumerate() {
        let t = &r.tm;
        let rank = slow.iter().position(|x| x.0 == *s && x.1.i == r.i).unwrap() + 1;
        let _ = writeln!(md, "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |", k + 1, s, r.i, PHASES[r.phase], r.bytes, t.total, t.motion, t.resid, t.zstd, t.jpeg, t.mirror, t.guard, rank);
    }
    // 重叠与相关
    let key = |x: &&(&str, &Rec)| (x.0.to_string(), x.1.i);
    let a: HashSet<_> = slow.iter().take(10).map(key).collect();
    let b: HashSet<_> = big.iter().take(10).map(key).collect();
    let n = all.len();
    let top5 = |v: &Vec<&(&str, &Rec)>| -> HashSet<(String, usize)> { v.iter().take(n / 20).map(key).collect() };
    let (s5, b5) = (top5(&slow), top5(&big));
    // Spearman：编码耗时 vs 字节
    let rank_of = |v: &Vec<&(&str, &Rec)>| -> std::collections::HashMap<(String, usize), f64> { v.iter().enumerate().map(|(i, x)| (key(x), i as f64)).collect() };
    let (ra, rb) = (rank_of(&slow), rank_of(&big));
    let (mut sd, mut m) = (0f64, 0f64);
    for k in ra.keys() { sd += (ra[k] - rb[k]).powi(2); m += 1.0; }
    let spearman = 1.0 - 6.0 * sd / (m * (m * m - 1.0));
    let _ = writeln!(md, "\n## 重叠\n\n- 最慢 10 帧 ∩ 最大 10 包：{} 帧\n- 最慢 5% ∩ 最大 5%：{} / {} 帧\n- 编码耗时与帧字节的 Spearman ρ = {:.2}（全 {} 帧）", a.intersection(&b).count(), s5.intersection(&b5).count(), s5.len(), spearman, n);
    // 慢尾里逐格建表的占比
    let tail: Vec<_> = slow.iter().take(n / 20).collect();
    let tb_in = tail.iter().filter(|x| x.1.tm.tables > 0).count();
    let all_tb = all.iter().filter(|x| x.1.tm.tables > 0).count();
    let _ = writeln!(md, "- 逐格建表的帧：全部 {} / {}（{:.1}%）；最慢 5% 里 {} / {}（{:.1}%）", all_tb, n, 100.0 * all_tb as f64 / n as f64, tb_in, tail.len(), 100.0 * tb_in as f64 / tail.len().max(1) as f64);
    let t_tb: u64 = all.iter().filter(|x| x.1.tm.tables > 0).map(|x| x.1.tm.find as u64).sum();
    let t_ntb: (u64, u64) = all.iter().filter(|x| x.1.tm.tables == 0 && x.1.copies == 0).fold((0, 0), |a, x| (a.0 + x.1.tm.find as u64, a.1 + 1));
    let _ = writeln!(md, "- find 平均：建逐格表的帧 {} µs；未建表且未认出滚动的帧 {} µs", t_tb / all_tb.max(1) as u64, t_ntb.0 / t_ntb.1.max(1));
    // 采集间隔（trace 时间戳）
    let mut gaps: Vec<u32> = Vec::new();
    for l in ls { let rs: Vec<&Rec> = l.recs.iter().filter(|r| r.phase != P_SETTLE).collect(); for w in rs.windows(2) { gaps.push(w[1].t.saturating_sub(w[0].t)); } }
    let _ = writeln!(md, "- 编码器入口帧间隔（trace 时间戳，已丢掉槽里被覆盖的帧）：P50 {} / P95 {} / P99 {} ms", pctl(&gaps, 0.5), pctl(&gaps, 0.95), pctl(&gaps, 0.99));
    let _ = writeln!(md, "\n## 字面量试压的额外耗时（逐帧平均，仅有试压的帧）\n");
    let (tb_us, tb_n, dl_us, dl_n, zs_us): (u64, u64, u64, u64, u64) = all.iter().fold((0, 0, 0, 0, 0), |a, x| (a.0 + x.1.tm.tb as u64, a.1 + (x.1.tm.tb > 0) as u64, a.2 + x.1.tm.dl as u64, a.3 + (x.1.tm.dl > 0) as u64, a.4 + x.1.tm.zstd as u64));
    let res_us: u64 = all.iter().map(|x| x.1.tm.resid as u64).sum();
    let tot_us: u64 = all.iter().map(|x| x.1.tm.total as u64).sum();
    let _ = writeln!(md, "- 全语料总耗时 {:.2} s；残差段 {:.2} s（{:.0}%），其中字面量编码 {:.2} s", tot_us as f64 / 1e6, res_us as f64 / 1e6, 100.0 * res_us as f64 / tot_us as f64, zs_us as f64 / 1e6);
    let _ = writeln!(md, "- 「xform + 普通」双压的普通那一遍：{:.3} s（{} 帧）；DELTA 扫描+压缩：{:.3} s（{} 帧）", tb_us as f64 / 1e6, tb_n, dl_us as f64 / 1e6, dl_n);
    std::fs::write(format!("{dir}/ledger-timing.md"), &md).unwrap();
    // 逐帧 TSV
    let mut tsv = String::from("scene\tframe\tt_ms\tphase\tbytes\torigin\tepoch\td\tverified\tcopies\tresid_rows\tt_total\tt_diff\tt_motion\tt_find\tt_apply\tt_pool\tt_edge\tt_block\tt_resid\tt_rects\tt_lossy\tt_retain\tt_zstd\tt_jpeg\tt_mirror\tt_guard\tt_tb\tt_dl\ttables\tzstd_n");
    for c in CATS { let _ = write!(tsv, "\tb_{c}"); }
    tsv.push('\n');
    for l in ls { for r in &l.recs {
        let t = &r.tm;
        let _ = write!(tsv, "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.3}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", l.name, r.i, r.t, PHASES[r.phase], r.bytes, r.origin, r.epoch, r.d, r.verified, r.copies, r.resid_rows,
            t.total, t.diff, t.motion, t.find, t.apply, t.pool, t.edge, t.block, t.resid, t.rects, t.lossy, t.retain, t.zstd, t.jpeg, t.mirror, t.guard, t.tb, t.dl, t.tables, t.zstd_n);
        for k in 0..N { let _ = write!(tsv, "\t{}", r.cats[k]); }
        tsv.push('\n');
    } }
    std::fs::write(format!("{dir}/frames.tsv"), tsv).unwrap();
    // 逐字面量矩形 TSV（只读导出，供“残差落在哪”的离线核对）
    let mut lt = String::from("scene\tframe\tt_ms\tphase\tx\ty\tw\th\tbytes\tguard\tcodec\n");
    for l in ls { for r in &l.recs { for (rc, b, g, c) in &r.lits {
        let _ = writeln!(lt, "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", l.name, r.i, r.t, PHASES[r.phase], rc[0], rc[1], rc[2], rc[3], b, *g as u8, c);
    } } }
    std::fs::write(format!("{dir}/lits.tsv"), lt).unwrap();
    let js = json!({"frames": tot.len(), "p50_us": pctl(&tot, 0.5), "p90_us": pctl(&tot, 0.9), "p95_us": pctl(&tot, 0.95), "p99_us": pctl(&tot, 0.99), "max_us": tot.iter().max(), "spearman_time_bytes": spearman,
        "slowest10": slow.iter().take(10).map(|(s, r)| json!({"scene": s, "frame": r.i, "phase": PHASES[r.phase], "total_us": r.tm.total, "bytes": r.bytes, "diff": r.tm.diff, "motion": r.tm.motion, "find": r.tm.find, "pool": r.tm.pool, "edge": r.tm.edge, "block": r.tm.block, "resid": r.tm.resid, "zstd": r.tm.zstd, "jpeg": r.tm.jpeg, "mirror": r.tm.mirror, "guard": r.tm.guard, "cell_tables": r.tm.tables})).collect::<Vec<_>>(),
        "overlap_top10": a.intersection(&b).count(), "overlap_top5pct": s5.intersection(&b5).count()});
    std::fs::write(format!("{dir}/ledger-timing.json"), serde_json::to_string_pretty(&js).unwrap() + "\n").unwrap();
}
