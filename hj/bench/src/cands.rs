//! cmp：同一批真实残差矩形上，比较「候选表示 / 候选压缩器」和现有编码的字节（goal-cmp §3B、§4 的离线第一步）。
//!   HJ_CANDS=1 hj-bench --ledger DIR …   → DIR/cands.{md,json}（只读，不改码流）
//! 对象：全无损档（`lossy_q=0`）里每个非守卫、编码器 id 为 ZSTD / ZSTD_XFORM / ZSTD_DELTA 的 LIT 矩形。
//! 现有字节 = 该 LIT 的 zstd 载荷长度（`cur`）。
//!  * 表示替换：用矩形的**源像素**重做表示（平面化、YCoCg-R、水平/纵向差分、MED 预测、调色板索引），统一 zstd3 压，
//!    和 `cur` 比；`净省` = Σ max(0, cur − 候选)，即「这个候选单独能给每个矩形挑便宜的」；`旁路` 为调色板色表等额外字节。
//!  * 压缩器替换：把现有载荷解压回编码器喂给 zstd 的那串字节（xform / delta / 原值），换压缩器重压。
//!  * 上限 = 每个矩形在所有表示候选与现有之间取最小（不计模式位 / 选择器开销，**是上界**）。
//! 注意：YCoCg-R 用模 256 回绕（真实可逆需要多 1 bit），MED 等都不计语法头，所以都是偏乐观的估计。

use std::io::Write;
use std::time::Instant;

use serde_json::{Value, json};

const REP: [&str; 7] = ["plain RGB（zstd3 对照）", "平面化 RGB", "YCoCg-R 平面（ACT）", "水平差分 DPCM（BDPCM-h）", "纵向差分 DPCM（BDPCM-v）", "MED 预测（LOCO-I）", "调色板 ≤256 色（位打包索引 + 色表）"];
const COMP: [&str; 8] = ["zstd3 重压（对照）", "zstd1", "zstd5", "zstd9", "zstd19", "LZ4 块", "deflate1", "deflate6"];

#[derive(Default, Clone)]
struct Acc { bytes: u64, side: u64, wins: u64, saved: u64, us: u128, n: u64, cur_app: u64 }

#[derive(Clone)]
pub struct Cands {
    rects: u64,
    skipped: u64,
    cur: u64,
    px: u64,
    by_codec: [[u64; 3]; 4], // [codec][矩形数, 现有字节, 上限净省]
    rep: Vec<Acc>,
    comp: Vec<Acc>,
    oracle: u64,
    cur_us: u128,
    /// IBC 上界（8×8 块）：[目标块数（非纯色、非未变）, 匹配块数, 目标像素, 匹配像素, 折算载荷字节上界, 参与帧数]
    ibc: [u64; 6],
}

impl Cands {
    pub fn new() -> Self { Cands { rects: 0, skipped: 0, cur: 0, px: 0, by_codec: [[0; 3]; 4], rep: vec![Acc::default(); REP.len()], comp: vec![Acc::default(); COMP.len()], oracle: 0, cur_us: 0, ibc: [0; 6] } }

    pub fn merge(&mut self, o: &Cands) {
        self.rects += o.rects; self.skipped += o.skipped; self.cur += o.cur; self.px += o.px; self.oracle += o.oracle; self.cur_us += o.cur_us; for i in 0..6 { self.ibc[i] += o.ibc[i]; }
        for i in 0..4 { for j in 0..3 { self.by_codec[i][j] += o.by_codec[i][j]; } }
        for (a, b) in self.rep.iter_mut().zip(&o.rep).chain(self.comp.iter_mut().zip(&o.comp)) {
            a.bytes += b.bytes; a.side += b.side; a.wins += b.wins; a.saved += b.saved; a.us += b.us; a.n += b.n; a.cur_app += b.cur_app;
        }
    }

    pub fn rect(&mut self, px: &[u32], w: usize, r: [usize; 4], codec: usize, payload: &[u8]) {
        let [x, y, rw, rh] = r;
        let n = rw * rh;
        let t0 = Instant::now();
        let Ok(repr) = zstd::bulk::decompress(payload, n * 3 + 4096) else { self.skipped += 1; return };
        self.cur_us += t0.elapsed().as_micros();
        let cur = payload.len() as u64;
        self.rects += 1; self.cur += cur; self.px += n as u64;
        // 源像素分平面
        let mut pl = [vec![0u8; n], vec![0u8; n], vec![0u8; n]];
        for yy in 0..rh { for xx in 0..rw {
            let p = px[(y + yy) * w + x + xx];
            let i = yy * rw + xx;
            pl[0][i] = (p & 0xFF) as u8; pl[1][i] = (p >> 8 & 0xFF) as u8; pl[2][i] = (p >> 16 & 0xFF) as u8;
        } }
        let z3 = |d: &[u8]| zstd::bulk::compress(d, 3).unwrap().len() as u64;
        let mut best = cur;
        let put = |acc: &mut Acc, size: u64, side: u64, us: u128, best: &mut u64| {
            acc.n += 1; acc.bytes += size + side; acc.us += us; acc.side += side; acc.cur_app += cur;
            if size + side < cur { acc.wins += 1; acc.saved += cur - size - side; }
            if size + side < *best { *best = size + side; }
        };
        // ---- 表示 ----
        let timed = |f: &mut dyn FnMut() -> (u64, u64)| { let t = Instant::now(); let (a, b) = f(); (a, b, t.elapsed().as_micros()) };
        // 0 plain
        let (s, sd, us) = timed(&mut || { let mut v = Vec::with_capacity(n * 3); for i in 0..n { v.extend_from_slice(&[pl[0][i], pl[1][i], pl[2][i]]); } (z3(&v), 0) });
        put(&mut self.rep[0], s, sd, us, &mut best);
        // 1 planar
        let (s, sd, us) = timed(&mut || { let v: Vec<u8> = pl.iter().flatten().copied().collect(); (z3(&v), 0) });
        put(&mut self.rep[1], s, sd, us, &mut best);
        // 2 YCoCg-R（模 256）
        let (s, sd, us) = timed(&mut || {
            let (mut yv, mut co, mut cg) = (vec![0u8; n], vec![0u8; n], vec![0u8; n]);
            for i in 0..n { let (r_, g, b) = (pl[0][i], pl[1][i], pl[2][i]); let c = r_.wrapping_sub(b); let t = b.wrapping_add(((c as i8) >> 1) as u8); let d = g.wrapping_sub(t); yv[i] = t.wrapping_add(((d as i8) >> 1) as u8); co[i] = c; cg[i] = d; }
            let v: Vec<u8> = [yv, co, cg].concat(); (z3(&v), 0)
        });
        put(&mut self.rep[2], s, sd, us, &mut best);
        // 3 水平 DPCM / 4 纵向 DPCM / 5 MED（逐平面）
        for (k, kind) in [3usize, 4, 5].into_iter().enumerate() {
            let (s, sd, us) = timed(&mut || {
                let mut out = Vec::with_capacity(n * 3);
                for p in &pl {
                    for yy in 0..rh { for xx in 0..rw {
                        let i = yy * rw + xx;
                        let a = if xx > 0 { p[i - 1] } else { 0 };
                        let b = if yy > 0 { p[i - rw] } else { 0 };
                        let c = if xx > 0 && yy > 0 { p[i - rw - 1] } else { 0 };
                        let pred = match kind { 3 => a, 4 => b, _ => { let (mx, mn) = (a.max(b), a.min(b)); if c >= mx { mn } else if c <= mn { mx } else { (a as i32 + b as i32 - c as i32) as u8 } } };
                        out.push(p[i].wrapping_sub(pred));
                    } }
                }
                (z3(&out), 0)
            });
            let _ = k;
            put(&mut self.rep[kind], s, sd, us, &mut best);
        }
        // 6 调色板
        let t = Instant::now();
        let mut colors: Vec<u32> = Vec::new();
        let mut idx = vec![0u8; n];
        let mut ok = true;
        for i in 0..n {
            let c = (pl[0][i] as u32) | (pl[1][i] as u32) << 8 | (pl[2][i] as u32) << 16;
            let k = match colors.iter().position(|&q| q == c) { Some(k) => k, None => { if colors.len() == 256 { ok = false; break; } colors.push(c); colors.len() - 1 } };
            idx[i] = k as u8;
        }
        if ok {
            let k = colors.len();
            let bits = if k <= 2 { 1 } else if k <= 4 { 2 } else if k <= 16 { 4 } else { 8 };
            let packed: Vec<u8> = if bits == 8 { idx.clone() } else {
                let per = 8 / bits; idx.chunks(per).map(|ch| ch.iter().enumerate().fold(0u8, |a, (j, &v)| a | v << (j * bits))).collect()
            };
            let size = z3(&packed).min(z3(&idx));
            put(&mut self.rep[6], size, 1 + 3 * k as u64, t.elapsed().as_micros(), &mut best);
        }
        self.oracle += cur - best;
        let c = &mut self.by_codec[codec]; c[0] += 1; c[1] += cur; c[2] += cur - best;
        // ---- 压缩器（现有表示）----
        for (i, name) in COMP.iter().enumerate() {
            let t = Instant::now();
            let size = match i {
                0 => zstd::bulk::compress(&repr, 3).unwrap().len(),
                1 => zstd::bulk::compress(&repr, 1).unwrap().len(),
                2 => zstd::bulk::compress(&repr, 5).unwrap().len(),
                3 => zstd::bulk::compress(&repr, 9).unwrap().len(),
                4 => zstd::bulk::compress(&repr, 19).unwrap().len(),
                5 => lz4_flex::block::compress(&repr).len(),
                _ => { let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(if i == 6 { 1 } else { 6 })); e.write_all(&repr).unwrap(); e.finish().unwrap().len() }
            } as u64;
            let a = &mut self.comp[i]; a.n += 1; a.bytes += size; a.cur_app += cur; a.us += t.elapsed().as_micros();
            if size < cur { a.wins += 1; a.saved += cur - size; }
            let _ = name;
        }
    }

    /// IBC 上界：本帧所有非守卫、非 JPEG 的 LIT 矩形里，8×8 块（矩形内对齐、非纯色、与上一帧同位置不同）
    /// 在**已重建区域**（本帧所有 LIT 矩形之外的像素：COPY / 池 / FILL / 未变的部分）里有没有逐像素相同的 8×8 窗口（任意整数位置）。
    /// 匹配块的载荷按矩形载荷 × 匹配像素占比折算；不计 IBC 向量与指令的开销，所以是上界。
    pub fn ibc_frame(&mut self, px: &[u32], prev: &[u32], w: usize, h: usize, rects: &[([usize; 4], u32)]) {
        if rects.is_empty() || h < 8 || w < 8 { return; }
        const B: usize = 8;
        // LIT 覆盖掩码的二维前缀和
        let mut cov = vec![0u32; (w + 1) * (h + 1)];
        let mut mask = vec![0u8; w * h];
        for (r, _) in rects { for yy in r[1]..r[1] + r[3] { for xx in r[0]..r[0] + r[2] { mask[yy * w + xx] = 1; } } }
        for y in 0..h { let mut run = 0u32; for x in 0..w { run += mask[y * w + x] as u32; cov[(y + 1) * (w + 1) + x + 1] = cov[y * (w + 1) + x + 1] + run; } }
        let area = |x: usize, y: usize| cov[(y + B) * (w + 1) + x + B] + cov[y * (w + 1) + x] - cov[y * (w + 1) + x + B] - cov[(y + B) * (w + 1) + x];
        // 8×8 窗口哈希：先行内滚动，再纵向 8 行混合
        const P: u64 = 0x9E37_79B9_7F4A_7C15;
        let wn = w - B + 1;
        let mut rowh = vec![0u64; wn * h];
        for y in 0..h { for x in 0..wn { let mut a = 0u64; for k in 0..B { a = a.wrapping_mul(P).wrapping_add(px[y * w + x + k] as u64 + 1); } rowh[y * wn + x] = a; } }
        let win = |x: usize, y: usize| { let mut a = 0u64; for j in 0..B { a = (a ^ rowh[(y + j) * wn + x]).wrapping_mul(P).rotate_left(23); } a };
        let mut avail: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for y in 0..=h - B { for x in 0..wn { if area(x, y) == 0 { avail.insert(win(x, y)); } } }
        let mut f = [0u64; 6]; f[5] = 1;
        for (r, bytes) in rects {
            let (mut tb, mut mb) = (0u64, 0u64);
            let mut by = r[1];
            while by + B <= r[1] + r[3] {
                let mut bx = r[0];
                while bx + B <= r[0] + r[2] {
                    let first = px[by * w + bx];
                    let uniform = (0..B).all(|j| px[(by + j) * w + bx..(by + j) * w + bx + B].iter().all(|&q| q == first));
                    let clean = !prev.is_empty() && (0..B).all(|j| px[(by + j) * w + bx..(by + j) * w + bx + B] == prev[(by + j) * w + bx..(by + j) * w + bx + B]);
                    if !uniform && !clean { tb += 1; if avail.contains(&win(bx, by)) { mb += 1; } }
                    bx += B;
                }
                by += B;
            }
            f[0] += tb; f[1] += mb; f[2] += tb * 64; f[3] += mb * 64;
            let rp = (r[2] * r[3]) as f64;
            f[4] += (*bytes as f64 * (mb * 64) as f64 / rp) as u64;
        }
        for i in 0..6 { self.ibc[i] += f[i]; }
    }

    pub fn json(&self) -> Value {
        let acc = |names: &[&str], v: &[Acc]| names.iter().zip(v).map(|(n, a)| json!({"name": n, "rects": a.n, "bytes": a.bytes, "side_bytes": a.side, "wins": a.wins, "saved": a.saved, "cur_applicable": a.cur_app, "us": a.us})).collect::<Vec<_>>();
        json!({"rects": self.rects, "skipped": self.skipped, "cur_bytes": self.cur, "px": self.px, "oracle_saved": self.oracle, "cur_decompress_us": self.cur_us,
               "ibc": self.ibc, "by_codec": self.by_codec, "rep": acc(&REP, &self.rep), "comp": acc(&COMP, &self.comp)})
    }

    pub fn md(&self, total_bytes: u64) -> String {
        let mut s = String::new();
        let pc = |v: u64, d: u64| if d == 0 { "—".to_string() } else { format!("{:.1}%", v as f64 * 100.0 / d as f64) };
        s += &format!("# 候选表示 / 压缩器（同一批真实残差）\n\n对象：{} 个全无损 LIT 矩形（{:.1} MPx），现有载荷合计 **{} B**（全语料总字节 {} B 的 {}）；解压失败跳过 {} 个。\n\n", self.rects, self.px as f64 / 1e6, self.cur, total_bytes, pc(self.cur, total_bytes), self.skipped);
        s += "按现有编码器 id：\n\n| id | 矩形数 | 现有字节 | 上限净省（表示候选取最小） |\n|---|---:|---:|---:|\n";
        for (i, n) in ["", "ZSTD（原值）", "ZSTD_XFORM（通道去相关 + 纵向差）", "ZSTD_DELTA（对基准差分）"].iter().enumerate().skip(1) { let c = self.by_codec[i]; s += &format!("| {n} | {} | {} | {} ({}) |\n", c[0], c[1], c[2], pc(c[2], c[1])); }
        s += &format!("\n## 表示替换（统一 zstd3；`净省` = Σ max(0, 现有 − 候选)；`整体 Δ` = 若这些适用矩形都换成该候选的总字节差，只比较适用的矩形）\n\n| 候选表示 | 适用矩形 | 比现有小的次数 | 净省 B | 净省占现有 | 整体 Δ B | 旁路 B | 耗时 µs/矩形 |\n|---|---:|---:|---:|---:|---:|---:|---:|\n");
        for (n, a) in REP.iter().zip(&self.rep) { s += &format!("| {n} | {} | {} | {} | {} | {:+} | {} | {:.1} |\n", a.n, a.wins, a.saved, pc(a.saved, self.cur), a.bytes as i64 - a.cur_app as i64, a.side, a.us as f64 / a.n.max(1) as f64); }
        s += &format!("\n**上限**（每个矩形在现有与全部表示候选里取最小，不计选择器 / 模式位）：净省 **{} B = 现有的 {}，全语料总字节的 {}**。\n", self.oracle, pc(self.oracle, self.cur), pc(self.oracle, total_bytes));
        let i = self.ibc;
        s += &format!("\n## IBC 上界（同帧已重建区域内的精确重复，8×8 块）\n\n参与 {} 帧；矩形内对齐的 8×8 块里，非纯色且与上一帧同位置不同的有 **{}** 个（{:.1} MPx），其中在本帧已重建区域（所有 LIT 矩形之外的像素）里找得到逐像素相同窗口（任意整数位置）的 **{}** 个（{}）。按载荷折算的字节上界 **{} B = 全语料总字节的 {}**（不计 IBC 向量与指令，**是上界**；匹配只在重建区里找，没有借用同帧更早的 LIT）。\n", i[5], i[0], i[2] as f64 / 1e6, i[1], pc(i[1], i[0]), i[4], pc(i[4], total_bytes));
        s += "\n## 压缩器替换（现有表示 = 编码器喂给 zstd 的字节；`整体 Δ` 同上）\n\n| 压缩器 | 载荷合计 B | 整体 Δ B | 相对现有 | 耗时 µs/矩形 |\n|---|---:|---:|---:|---:|\n";
        for (n, a) in COMP.iter().zip(&self.comp) { s += &format!("| {n} | {} | {:+} | {:+.1}% | {:.1} |\n", a.bytes, a.bytes as i64 - self.cur as i64, (a.bytes as f64 / self.cur.max(1) as f64 - 1.0) * 100.0, a.us as f64 / a.n.max(1) as f64); }
        s
    }
}
