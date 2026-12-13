use super::{Base, Copy, HashMap, Patch, band, hash64};

/// 边缘带（左右各 40px，`hash::band` 之外）里「只有边缘带不同」的脏行：找一个竖直位移 t，让 cur 的边缘列 == 上一帧第 r-t 行的边缘列，
/// 把连续匹配的行段用小矩形 COPY（`sx=dx=边缘起点, cw=边缘宽`）搬过去。COPY 读上一帧，所以按 `prev` 逐像素验证；
/// 搬过的行在 `Patch` 里记下改后的整行（残差判断用），行的脏标记随之清掉。返回 (COPY 列表, 补丁)。
pub(super) fn edge_moves(base: &Base, prev: &[u32], cur: &[u32], w: usize, h: usize, dirty: &mut [bool]) -> (Vec<Copy>, Patch) {
    const MIN_ROWS: usize = 24;
    const MAX_T: i64 = 384;
    let (lo, hi) = band(w);
    let mut copies = Vec::new();
    let mut patched: HashMap<usize, Vec<u32>> = HashMap::new();
    if hi >= w {
        return (copies, Patch::default());
    }
    for (x0, x1) in [(hi, w), (0, lo)] {
        if x1 <= x0 {
            continue;
        }
        // 只有边缘带不同的脏行
        let mut rs: Vec<usize> = Vec::new();
        for r in 0..h {
            if !dirty[r] {
                continue;
            }
            let b = patched.get(&r).map_or_else(|| base.row(r), |v| &v[..]);
            let c = &cur[r * w..(r + 1) * w];
            if b[x0..x1] != c[x0..x1] && b[..x0] == c[..x0] && b[x1..] == c[x1..] {
                rs.push(r);
            }
        }
        if rs.len() < MIN_ROWS {
            continue;
        }
        let hp: Vec<u64> = (0..h).map(|r| hash64(&prev[r * w + x0..r * w + x1])).collect();
        let hc: Vec<u64> = rs.iter().map(|&r| hash64(&cur[r * w + x0..r * w + x1])).collect();
        let step = (rs.len() / 128).max(1);
        let sample: Vec<usize> = (0..rs.len()).step_by(step).collect();
        let score = |t: i64| {
            sample.iter().filter(|&&i| {
                let r0 = rs[i] as i64 - t;
                r0 >= 0 && (r0 as usize) < h && hp[r0 as usize] == hc[i]
            }).count()
        };
        let tmax = MAX_T.min(h as i64 - 1);
        let Some((best, t)) = (-tmax..=tmax).filter(|&t| t != 0).map(|t| (score(t), t)).max_by_key(|&(sc, t)| (sc, std::cmp::Reverse(t.unsigned_abs()))) else { continue };
        if best * 10 < sample.len() * 6 {
            continue;
        }
        // 逐行验证（按上一帧像素），连续通过的行段
        let ok = |r: usize| {
            let r0 = r as i64 - t;
            r0 >= 0 && (r0 as usize) < h && prev[r0 as usize * w + x0..r0 as usize * w + x1] == cur[r * w + x0..r * w + x1]
        };
        let mut in_rs = vec![false; h];
        for &r in &rs {
            in_rs[r] = true;
        }
        let (first, last) = (rs[0], *rs.last().unwrap());
        let mut r = first;
        while r <= last {
            if !ok(r) {
                r += 1;
                continue;
            }
            let a = r;
            while r <= last && ok(r) {
                r += 1;
            }
            let n_rs = (a..r).filter(|&k| in_rs[k]).count();
            if r - a < 8 || n_rs < 8 {
                continue;
            }
            copies.push([x0, (a as i64 - t) as usize, x0, a, x1 - x0, r - a]);
            // COPY 写整段，包括同时有其他脏列的行；DELTA 必须以写后像素为基准。
            for k in a..r {
                let mut row = patched.remove(&k).unwrap_or_else(|| base.row(k).to_vec());
                row[x0..x1].copy_from_slice(&cur[k * w + x0..k * w + x1]);
                dirty[k] = row != cur[k * w..(k + 1) * w];
                patched.insert(k, row);
            }
        }
    }
    let mut patch = Patch::default();
    let mut keys: Vec<usize> = patched.keys().copied().collect();
    keys.sort_unstable();
    for (i, k) in keys.into_iter().enumerate() {
        patch.px.extend_from_slice(&patched[&k]);
        patch.idx.insert(k, i);
    }
    (copies, patch)
}

/// 残差矩形（`rects` 给的）里的横向整体平移：对每个矩形找 dx（|dx| ≤ 24），让一段连续的列 == 上一帧同一行段平移 dx 之后的列
///（逐像素验证），用小矩形 COPY 搬。返回 (COPY 列表, 改过的整行：行号 → 搬完后的整行)。COPY 读上一帧，所以按 `prev` 验证。
pub(super) fn block_moves(base: &Base, prev: &[u32], cur: &[u32], w: usize, rl: &[[usize; 4]]) -> (Vec<Copy>, HashMap<usize, Vec<u32>>) {
    const MAXDX: i64 = 24;
    const MIN_RUN: usize = 12;
    const MIN_H: usize = 8;
    const P: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut copies = Vec::new();
    let mut patched: HashMap<usize, Vec<u32>> = HashMap::new();
    fn colhash<'a>(f: impl Fn(usize) -> &'a [u32], y: usize, rh: usize, c: usize) -> u64 {
        let mut hv = 0u64;
        for r in y..y + rh {
            hv = (hv.rotate_left(7) ^ f(r)[c] as u64).wrapping_mul(P);
        }
        hv
    }
    for &[x, y, rw, rh] in rl {
        if rh < MIN_H || rw < MIN_RUN {
            continue;
        }
        let lo = x.saturating_sub(MAXDX as usize);
        let hi = (x + rw + MAXDX as usize).min(w);
        let prow = |r: usize| &prev[r * w..(r + 1) * w];
        let crow = |r: usize| &cur[r * w..(r + 1) * w];
        let hp: Vec<u64> = (lo..hi).map(|c| colhash(prow, y, rh, c)).collect();
        let hc: Vec<u64> = (x..x + rw).map(|c| colhash(crow, y, rh, c)).collect();
        let brow = |r: usize| base.row(r);
        let hb: Vec<u64> = (x..x + rw).map(|c| colhash(brow, y, rh, c)).collect();
        let mut best: Option<(usize, i64)> = None;
        for dx in (-MAXDX..=MAXDX).filter(|&d| d != 0) {
            let n = (0..rw).filter(|&i| {
                let sc = (x + i) as i64 - dx;
                sc >= lo as i64 && sc < hi as i64 && hp[(sc - lo as i64) as usize] == hc[i] && hb[i] != hc[i]
            }).count();
            if best.is_none_or(|(bn, bd)| n > bn || (n == bn && dx.abs() < bd.abs())) {
                best = Some((n, dx));
            }
        }
        let Some((n, dx)) = best else { continue };
        if n < MIN_RUN {
            continue;
        }
        let ok = |i: usize| {
            let (c, sc) = (x + i, (x + i) as i64 - dx);
            sc >= lo as i64 && sc < hi as i64 && hp[(sc - lo as i64) as usize] == hc[i] && (y..y + rh).all(|r| prev[r * w + sc as usize] == cur[r * w + c])
        };
        let mut i = 0;
        while i < rw {
            if !ok(i) {
                i += 1;
                continue;
            }
            let a = i;
            while i < rw && ok(i) {
                i += 1;
            }
            let useful = (a..i).filter(|&k| hb[k] != hc[k]).count();
            if i - a < MIN_RUN || useful < 8 {
                continue;
            }
            let (c0, sc0) = (x + a, ((x + a) as i64 - dx) as usize);
            copies.push([sc0, y, c0, y, i - a, rh]);
            for r in y..y + rh {
                let row = patched.entry(r).or_insert_with(|| base.row(r).to_vec());
                row[c0..c0 + i - a].copy_from_slice(&prev[r * w + sc0..][..i - a]);
            }
        }
    }
    (copies, patched)
}

/// 行哈希投票找竖直平移（滚动），可以找多个：每一轮取得票最多的位移，把它能匹配上的连续行段认下，
/// 这些行不再参加下一轮投票（折叠式标题栏 + 列表、分屏、视差之类各区域滚得不一样）。行哈希只用中间带（见 `hash::band`），
/// 让右边缘的滚动条/渐隐不破坏匹配；差异留给残差。返回 (位移, COPY) 列表，第一项属于第一轮的主位移；位移 s>0 表示内容向下：cur[r] == prev[r - s]。
///
/// `hp` / `hc` = 上一帧 / 当前帧的行哈希（`scan` 给的，没变的行两者相同）。
#[allow(clippy::too_many_arguments)]
pub(super) fn find_motion(hp: &[u64], hc: &[u64], cur: &[u32], w: usize, h: usize, dirty: &[bool], rounds: usize, min_votes: u32, min_seg: usize) -> Vec<(i32, Copy)> {
    const WAYS: usize = 6;
    let (lo, hi) = band(w);
    // 哈希 → 上一帧里出现这个哈希的行（最多 WAYS 个）；定长槽，免得每个哈希分配一个 Vec
    let mut where_: HashMap<u64, ([u32; WAYS], u8)> = HashMap::with_capacity(h);
    for (r, &hv) in hp.iter().enumerate() {
        let e = where_.entry(hv).or_insert(([0; WAYS], 0));
        if (e.1 as usize) < WAYS {
            e.0[e.1 as usize] = r as u32;
            e.1 += 1;
        }
    }
    // 平凡行（几乎纯色）会匹配到任意位移，不投票
    let voters: Vec<usize> = (0..h).filter(|&r| dirty[r] && !plain(&cur[r * w + lo..r * w + hi])).collect();
    let mut claimed = vec![false; h];
    let mut out: Vec<(i32, Copy)> = Vec::new();
    for _ in 0..rounds.max(1) {
        let mut votes: HashMap<i32, u32> = HashMap::new();
        for &r in voters.iter().filter(|&&r| !claimed[r]) {
            if let Some((rs, n)) = where_.get(&hc[r]) {
                for &r0 in &rs[..*n as usize] {
                    let s = r as i32 - r0 as i32;
                    if s != 0 && (s.unsigned_abs() as usize) < h {
                        *votes.entry(s).or_default() += 1;
                    }
                }
            }
        }
        // 已经认下的位移不再当候选（它剩下的行段太短，认不下）
        let best = votes.iter().filter(|&(s, _)| !out.iter().any(|o| o.0 == *s)).max_by_key(|&(&s, &v)| (v, std::cmp::Reverse(s.unsigned_abs())));
        let Some((&s, &v)) = best else { break };
        if v < min_votes {
            break;
        }
        let matches = |r: usize, claimed: &[bool]| {
            let r0 = r as i32 - s;
            !claimed[r] && r0 >= 0 && (r0 as usize) < h && hp[r0 as usize] == hc[r]
        };
        let n0 = out.len();
        let mut r = 0;
        while r < h {
            if !matches(r, &claimed) {
                r += 1;
                continue;
            }
            let a = r;
            while r < h && matches(r, &claimed) {
                r += 1;
            }
            if r - a >= min_seg && dirty[a..r].iter().filter(|&&d| d).count() >= 8 {
                out.push((s, [0, (a as i32 - s) as usize, 0, a, w, r - a]));
            }
        }
        if out.len() == n0 {
            break;
        }
        for &(_, c) in &out[n0..] {
            claimed[c[3]..c[3] + c[5]].fill(true);
        }
    }
    out
}

/// 列格版位移投票 + COPY：单元是「行 × 列格」。投票：脏行里每个非平凡格在上一帧找同哈希的格，行对每个候选位移最多投一票（票数仍是行数，
/// `min_votes` 的含义不变）；认下位移后每个列格各自找连续匹配的行段（该格本身变了的行数 ≥ 8、段长 ≥ `min_seg`），
/// 相邻列格行段完全相同的并成一个宽 COPY。认下的 (行, 格) 不参加下一轮。猜错只是不命中：矩形仍按像素验证（见 encode 里的残差）。
#[allow(clippy::too_many_arguments)]
pub(super) fn find_motion_cells(rp: &[u64], rc: &[u64], hp: &[u64], hc: &[u64], bounds: &[usize], prev: &[u32], cur: &[u32], w: usize, h: usize, dirty: &[bool], rounds: usize, min_votes: u32, min_seg: usize, approx_milli: u32, cell_vote: bool, tables: &mut u32) -> Vec<(i32, Copy)> {
    const WAYS: usize = 6;
    let nc = bounds.len() - 1;
    let (blo, bhi) = band(w);
    // 先用整行（中间带）哈希投票找位移：便宜（一张表），大多数滚动列表里总有些行整行对得上。整行票数不够才退回逐格投票（贵：每格一张表）。
    let mut rwhere: HashMap<u64, ([u32; WAYS], u8)> = HashMap::with_capacity(h);
    for (r, &hv) in rp.iter().enumerate() {
        let e = rwhere.entry(hv).or_insert(([0; WAYS], 0));
        if (e.1 as usize) < WAYS {
            e.0[e.1 as usize] = r as u32;
            e.1 += 1;
        }
    }
    let rvoters: Vec<usize> = (0..h).filter(|&r| dirty[r] && !plain(&cur[r * w + blo..r * w + bhi])).collect();
    let mut where_: Vec<HashMap<u64, ([u32; WAYS], u8)>> = Vec::new();
    let mut voter: Vec<u32> = Vec::new();
    let mut claimed: Vec<u32> = vec![0; h];
    let full_mask: u32 = (1u32 << nc) - 1;
    let mut out: Vec<(i32, Copy)> = Vec::new();
    let mut ss: Vec<i32> = Vec::new();
    for _ in 0..rounds.max(1) {
        let mut votes: HashMap<i32, u32> = HashMap::new();
        for &r in rvoters.iter().filter(|&&r| claimed[r] != full_mask) {
            if let Some((rs, n)) = rwhere.get(&rc[r]) {
                for &r0 in &rs[..*n as usize] {
                    let s = r as i32 - r0 as i32;
                    if s != 0 && (s.unsigned_abs() as usize) < h {
                        *votes.entry(s).or_default() += 1;
                    }
                }
            }
        }
        let mut best = votes.iter().filter(|&(s, _)| !out.iter().any(|o| o.0 == *s)).max_by_key(|&(&s, &v)| (v, std::cmp::Reverse(s.unsigned_abs()))).map(|(&s, &v)| (s, v));
        // （可投票的脏行都不到 min_votes 行就不必试了：逐格索引是整个位移检测里最贵的一块）
        if best.is_none_or(|(_, v)| v < min_votes) && cell_vote && dirty.iter().filter(|&&d| d).count() >= min_votes as usize {
            // 逐格投票（懒建索引）：每行每个非平凡格在上一帧找同哈希的格，行对每个候选位移最多投一票
            if where_.is_empty() {
                *tables += 1;
                where_ = (0..nc).map(|_| HashMap::with_capacity(h)).collect();
                for r in 0..h {
                    for c in 0..nc {
                        let e = where_[c].entry(hp[r * nc + c]).or_insert(([0; WAYS], 0));
                        if (e.1 as usize) < WAYS {
                            e.0[e.1 as usize] = r as u32;
                            e.1 += 1;
                        }
                    }
                }
                voter = vec![0; h];
                for r in (0..h).filter(|&r| dirty[r]) {
                    for c in 0..nc {
                        let cw = bounds[c + 1] - bounds[c];
                        // 格很窄时（小屏）降低「非平凡」的门槛：至少 2 次颜色变化
                        if hp[r * nc + c] != hc[r * nc + c] && !plain_n(&cur[r * w + bounds[c]..r * w + bounds[c + 1]], (cw / 6).clamp(2, 8)) {
                            voter[r] |= 1 << c;
                        }
                    }
                }
            }
            votes.clear();
            for r in (0..h).filter(|&r| voter[r] & !claimed[r] != 0) {
                ss.clear();
                for c in (0..nc).filter(|&c| (voter[r] & !claimed[r]) >> c & 1 != 0) {
                    if let Some((rs, n)) = where_[c].get(&hc[r * nc + c]) {
                        for &r0 in &rs[..*n as usize] {
                            let s = r as i32 - r0 as i32;
                            if s != 0 && (s.unsigned_abs() as usize) < h {
                                ss.push(s);
                            }
                        }
                    }
                }
                ss.sort_unstable();
                ss.dedup();
                for &s in &ss {
                    *votes.entry(s).or_default() += 1;
                }
            }
            best = votes.iter().filter(|&(s, _)| !out.iter().any(|o| o.0 == *s)).max_by_key(|&(&s, &v)| (v, std::cmp::Reverse(s.unsigned_abs()))).map(|(&s, &v)| (s, v));
        }
        let Some((s, v)) = best else { break };
        if v < min_votes {
            break;
        }
        // 每格的连续匹配行段 (格, 起, 止)
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        // 本格没怎么变（< 8 行变了）但整段也能平移对上的行段：自己不值得发 COPY，但能把两侧的 COPY 连成一个整宽矩形
        let mut free: Vec<(usize, usize, usize)> = Vec::new();
        for c in 0..nc {
            let matches = |r: usize| {
                let r0 = r as i32 - s;
                claimed[r] >> c & 1 == 0 && r0 >= 0 && (r0 as usize) < h && hp[r0 as usize * nc + c] == hc[r * nc + c]
            };
            let mut r = 0;
            while r < h {
                if !matches(r) {
                    r += 1;
                    continue;
                }
                let a = r;
                while r < h && matches(r) {
                    r += 1;
                }
                if r - a >= min_seg {
                    if (a..r).filter(|&k| hp[k * nc + c] != hc[k * nc + c]).count() >= 8 {
                        runs.push((c, a, r));
                    } else {
                        free.push((c, a, r));
                    }
                }
            }
        }
        // 近似段：整格对不上，但相同像素占比够高、而且明显比「不动」更像平移后的画面（图标 / 头像平移后抗锯齿差 ±1）。
        // 搬过去之后差异由增量字面量补；猜错只是多一个没用的 COPY（残差照常按像素验证）。
        if approx_milli > 0 {
            let mut exact = vec![0u32; h];
            for &(c, a, b) in &runs {
                for r in a..b {
                    exact[r] |= 1 << c;
                }
            }
            for c in 0..nc {
                let (x0, x1) = (bounds[c], bounds[c + 1]);
                let n = (x1 - x0) as u32;
                let near = |r: usize| {
                    let r0 = r as i32 - s;
                    if claimed[r] >> c & 1 != 0 || exact[r] >> c & 1 != 0 || r0 < 0 || r0 as usize >= h || hp[r0 as usize * nc + c] == hc[r * nc + c] {
                        return false;
                    }
                    let (cr, pr, zr) = (&cur[r * w + x0..r * w + x1], &prev[r0 as usize * w + x0..r0 as usize * w + x1], &prev[r * w + x0..r * w + x1]);
                    let es = cr.iter().zip(pr).filter(|(a, b)| a == b).count() as u32;
                    let e0 = cr.iter().zip(zr).filter(|(a, b)| a == b).count() as u32;
                    es * 1000 >= n * approx_milli && es > e0 + n / 8
                };
                let mut r = 0;
                while r < h {
                    if !near(r) {
                        r += 1;
                        continue;
                    }
                    let a = r;
                    while r < h && near(r) {
                        r += 1;
                    }
                    if r - a >= min_seg && !plain(&cur[a * w + x0..a * w + x1]) {
                        runs.push((c, a, r));
                    }
                }
            }
        }
        if runs.is_empty() {
            break;
        }
        // 与真实 COPY 行段完全相同、且紧挨着的「空闲」行段并进来（反复，直到没有新的）
        loop {
            let n = runs.len();
            let mut i = 0;
            while i < free.len() {
                let (c, a, b) = free[i];
                if runs.iter().any(|&(c2, a2, b2)| (a2, b2) == (a, b) && (c2 + 1 == c || c2 == c + 1)) {
                    runs.push(free.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            if runs.len() == n {
                break;
            }
        }
        // 相邻列格行段相同 → 合并成一个宽矩形
        runs.sort_by_key(|&(c, a, b)| (a, b, c));
        let n0 = out.len();
        let mut i = 0;
        while i < runs.len() {
            let (c0, a, b) = runs[i];
            let mut c1 = c0 + 1;
            i += 1;
            while i < runs.len() && runs[i] == (c1, a, b) {
                c1 += 1;
                i += 1;
            }
            let (x0, x1) = (bounds[c0], bounds[c1]);
            out.push((s, [x0, (a as i32 - s) as usize, x0, a, x1 - x0, b - a]));
            for r in a..b {
                for c in c0..c1 {
                    claimed[r] |= 1 << c;
                }
            }
        }
        debug_assert!(out.len() > n0);
    }
    out
}

/// 几乎纯色的行：会匹配到任意位置，不拿来投票。
pub(super) fn plain(row: &[u32]) -> bool {
    plain_n(row, 8)
}

/// 颜色变化少于 `n` 次。
fn plain_n(row: &[u32], n: usize) -> bool {
    row.windows(2).filter(|p| p[0] != p[1]).take(n).count() < n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_copy_updates_delta_base_even_on_rows_with_other_edits() {
        let (w, h) = (200, 64);
        let prev: Vec<u32> = (0..w * h).map(|i| 0xff000000 | i as u32).collect();
        let mut cur = prev.clone();
        for y in 1..h {
            let end = (y + 1) * w;
            cur[end - 40..end].copy_from_slice(&prev[end - w - 40..end - w]);
        }
        let hole = 28;
        cur[hole * w + 100] ^= 1;
        let empty = Patch::default();
        let base = Base {
            patch: &empty, cpatch: &empty, prev: &prev, src: &(0..h).collect::<Vec<_>>(),
            pool: &HashMap::new(), from_pool: &[], w,
        };
        let mut dirty = vec![true; h];
        let (copies, patch) = edge_moves(&base, &prev, &cur, w, h, &mut dirty);
        assert_eq!(copies, [[160, 0, 160, 1, 40, h - 1]]);
        let row = patch.row(hole, w).expect("the decoder copied the entire interval");
        assert_eq!(&row[160..], &cur[hole*w+160..(hole+1)*w]);
        assert_eq!(row[100], prev[hole*w+100]);
        assert!(dirty[hole] && !dirty[hole+1]);
    }
}
