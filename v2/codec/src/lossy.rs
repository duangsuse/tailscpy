//! S2 有损图片：照片块判定、切矩形、镜像守卫。
//!
//! 只有「照片块」里的像素可以有损。判定只看像素（规则 1：像素为真）：16×16 块里颜色数够多，
//! 且相当一部分像素偏离「最常见两色之间的那条线段」——文字（前景 / 背景之间的抗锯齿渐变）、
//! 纯色、渐变底都落在一条线段上，照片 / 彩色图标不会。

pub const BLK: usize = 16;

/// (x, y, w, h)
pub type Rect = [usize; 4];

fn rgb(p: u32) -> [i32; 3] {
    [(p & 0xFF) as i32, ((p >> 8) & 0xFF) as i32, ((p >> 16) & 0xFF) as i32]
}

/// 块 (bx, by) 是不是照片块。
pub fn photo_block(cur: &[u32], w: usize, h: usize, bx: usize, by: usize) -> bool {
    let (x0, y0) = (bx * BLK, by * BLK);
    let (x1, y1) = ((x0 + BLK).min(w), (y0 + BLK).min(h));
    let n = (x1 - x0) * (y1 - y0);
    if n < BLK * BLK / 2 {
        return false;
    }
    // 排序后数游程（比 HashMap 快一个量级）：(颜色, 次数)
    let mut buf = [0u32; BLK * BLK];
    let mut k = 0;
    for y in y0..y1 {
        for &p in &cur[y * w + x0..y * w + x1] {
            buf[k] = p;
            k += 1;
        }
    }
    let px = &mut buf[..k];
    px.sort_unstable();
    let mut cnt: Vec<(u32, u32)> = Vec::with_capacity(64);
    for &p in px.iter() {
        match cnt.last_mut() {
            Some((c, n)) if *c == p => *n += 1,
            _ => cnt.push((p, 1)),
        }
    }
    if cnt.len() < 24 {
        return false;
    }
    // 最常见的两色（平局按颜色值定，结果与顺序无关）
    let (mut c0, mut n0, mut c1, mut n1) = (0u32, 0u32, 0u32, 0u32);
    for &(c, k) in &cnt {
        if (k, c) > (n0, c0) {
            (c1, n1) = (c0, n0);
            (c0, n0) = (c, k);
        } else if (k, c) > (n1, c1) {
            (c1, n1) = (c, k);
        }
    }
    let _ = n1;
    let (a, b) = (rgb(c0), rgb(c1));
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let dd = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).max(1) as i64;
    // 到线段 a-b 的距离² > 16² 的像素数
    let mut off = 0u32;
    for &(c, k) in &cnt {
        let p = rgb(c);
        let v = [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
        let t = ((v[0] * d[0] + v[1] * d[1] + v[2] * d[2]) as i64).clamp(0, dd);
        let mut e2 = 0i64;
        for i in 0..3 {
            let q = v[i] as i64 * dd - t * d[i] as i64;
            e2 += q * q;
        }
        // e2 / dd² > 256
        if e2 > 256 * dd * dd {
            off += k;
        }
    }
    off as usize * 4 >= n
}

/// 按需算照片块（缓存）。
pub struct Blocks<'a> {
    cur: &'a [u32],
    w: usize,
    h: usize,
    pub bw: usize,
    pub bh: usize,
    v: Vec<u8>, // 0 未算 1 否 2 是
    nv: Vec<u8>, // near 的缓存
}

impl<'a> Blocks<'a> {
    pub fn new(cur: &'a [u32], w: usize, h: usize) -> Self {
        let (bw, bh) = (w.div_ceil(BLK), h.div_ceil(BLK));
        Self { cur, w, h, bw, bh, v: vec![0; bw * bh], nv: vec![0; bw * bh] }
    }
    pub fn is(&mut self, bx: usize, by: usize) -> bool {
        let i = by * self.bw + bx;
        if self.v[i] == 0 {
            self.v[i] = if photo_block(self.cur, self.w, self.h, bx, by) { 2 } else { 1 };
        }
        self.v[i] == 2
    }
    /// 像素 (x, y) 在照片区里：所在块是照片块，或者紧挨着照片块（照片边缘的块常常一半是背景）。
    pub fn near(&mut self, x: usize, y: usize) -> bool {
        let (bx, by) = (x / BLK, y / BLK);
        let i = by * self.bw + bx;
        if self.nv[i] == 0 {
            self.nv[i] = if self.near_blk(bx, by) { 2 } else { 1 };
        }
        self.nv[i] == 2
    }

    fn near_blk(&mut self, bx: usize, by: usize) -> bool {
        if self.is(bx, by) {
            return true;
        }
        for yy in by.saturating_sub(1)..=(by + 1).min(self.bh - 1) {
            for xx in bx.saturating_sub(1)..=(bx + 1).min(self.bw - 1) {
                if self.is(xx, yy) {
                    return true;
                }
            }
        }
        false
    }
}

/// 矩形 r 里的照片区：与 r 相交的块里照片块的 4 连通分量（至少 `min_blocks` 块），外框（块对齐）与 r 求交。
pub fn photo_rects(bl: &mut Blocks, r: Rect, min_blocks: usize) -> Vec<Rect> {
    let [x, y, rw, rh] = r;
    let (bx0, by0, bx1, by1) = (x / BLK, y / BLK, (x + rw).div_ceil(BLK), (y + rh).div_ceil(BLK));
    let (gw, gh) = (bx1 - bx0, by1 - by0);
    let mut seen = vec![false; gw * gh];
    let mut out = Vec::new();
    for gy in 0..gh {
        for gx in 0..gw {
            if seen[gy * gw + gx] || !bl.is(bx0 + gx, by0 + gy) {
                continue;
            }
            let (mut ax, mut ay, mut bx, mut by, mut n) = (gx, gy, gx, gy, 0);
            let mut st = vec![(gx, gy)];
            seen[gy * gw + gx] = true;
            while let Some((cx, cy)) = st.pop() {
                n += 1;
                (ax, ay, bx, by) = (ax.min(cx), ay.min(cy), bx.max(cx), by.max(cy));
                let nb = [(cx.wrapping_sub(1), cy), (cx + 1, cy), (cx, cy.wrapping_sub(1)), (cx, cy + 1)];
                for (nx, ny) in nb {
                    if nx < gw && ny < gh && !seen[ny * gw + nx] && bl.is(bx0 + nx, by0 + ny) {
                        seen[ny * gw + nx] = true;
                        st.push((nx, ny));
                    }
                }
            }
            if n < min_blocks {
                continue;
            }
            let px0 = ((bx0 + ax) * BLK).max(x);
            let py0 = ((by0 + ay) * BLK).max(y);
            let px1 = ((bx0 + bx + 1) * BLK).min(x + rw);
            let py1 = ((by0 + by + 1) * BLK).min(y + rh);
            if px1 > px0 && py1 > py0 {
                out.push([px0, py0, px1 - px0, py1 - py0]);
            }
        }
    }
    // 外框（不是按块游程：碎矩形每个都要 JPEG 头、压缩也差，实测字节翻倍；L 形外框带进来的文字由守卫无损补发）可能重叠：合并
    merge_overlaps(&mut out);
    out
}

/// 块网格上为真的块 → 矩形（块坐标 x, y, 宽, 高）：每个块行取连续游程，与上一块行 x 范围相同的游程向下合并。不重叠、恰好覆盖。
pub fn block_runs(g: &[bool], gw: usize, gh: usize) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    let mut open: Vec<usize> = Vec::new(); // out 里还能向下延伸的（上一块行的）
    for gy in 0..gh {
        let mut next = Vec::new();
        let mut gx = 0;
        while gx < gw {
            if !g[gy * gw + gx] {
                gx += 1;
                continue;
            }
            let s = gx;
            while gx < gw && g[gy * gw + gx] {
                gx += 1;
            }
            if let Some(&i) = open.iter().find(|&&i| out[i][0] == s && out[i][2] == gx - s) {
                out[i][3] += 1;
                next.push(i);
            } else {
                out.push([s, gy, gx - s, 1]);
                next.push(out.len() - 1);
            }
        }
        open = next;
    }
    out
}

/// r 减去（互不重叠的）若干子矩形，剩余部分切成矩形：按子矩形的上下边分横带，带内取没被盖住的 x 段。
pub fn subtract(r: Rect, holes: &[Rect]) -> Vec<Rect> {
    let [x, y, rw, rh] = r;
    let mut ys: Vec<usize> = vec![y, y + rh];
    for h in holes {
        ys.push(h[1].clamp(y, y + rh));
        ys.push((h[1] + h[3]).clamp(y, y + rh));
    }
    ys.sort_unstable();
    ys.dedup();
    let mut out = Vec::new();
    for b in ys.windows(2) {
        let (y0, y1) = (b[0], b[1]);
        if y1 <= y0 {
            continue;
        }
        let mut xs: Vec<(usize, usize)> = holes.iter().filter(|h| h[1] <= y0 && h[1] + h[3] >= y1).map(|h| (h[0], h[0] + h[2])).collect();
        xs.sort_unstable();
        let mut cx = x;
        for (a, e) in xs {
            if a > cx {
                out.push([cx, y0, a - cx, y1 - y0]);
            }
            cx = cx.max(e);
        }
        if cx < x + rw {
            out.push([cx, y0, x + rw - cx, y1 - y0]);
        }
    }
    out
}

/// 镜像守卫：A 的画面 `fb` 与真值 `cur` 不同、又不在照片区里的像素 → 要无损补发的矩形（按行合并成横带）。
pub fn guard_rects(fb: &[u32], cur: &[u32], w: usize, h: usize, bl: &mut Blocks, rows: std::ops::Range<usize>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    let mut open: Option<(usize, usize, usize, usize)> = None; // (y0, y1, x0, x1)
    let _ = h;
    for y in rows {
        let (a, b) = (&fb[y * w..(y + 1) * w], &cur[y * w..(y + 1) * w]);
        let mut span: Option<(usize, usize)> = None;
        if a != b {
            let mut x0 = 0;
            while x0 < w {
                let x1 = (x0 - x0 % BLK + BLK).min(w);
                if a[x0..x1] != b[x0..x1] && !bl.near(x0, y) {
                    for x in x0..x1 {
                        if a[x] != b[x] {
                            span = Some(match span {
                                None => (x, x + 1),
                                Some((s, _)) => (s, x + 1),
                            });
                        }
                    }
                }
                x0 = x1;
            }
        }
        match (span, open) {
            (Some((s, e)), Some((y0, _, x0, x1))) => open = Some((y0, y + 1, x0.min(s), x1.max(e))),
            (Some((s, e)), None) => open = Some((y, y + 1, s, e)),
            (None, Some((y0, y1, x0, x1))) => {
                out.push([x0, y0, x1 - x0, y1 - y0]);
                open = None;
            }
            (None, None) => {}
        }
    }
    if let Some((y0, y1, x0, x1)) = open {
        out.push([x0, y0, x1 - x0, y1 - y0]);
    }
    out
}

/// 块网格上为真的块的 4 连通分量外框（像素坐标，裁到画面内）。重叠的外框合并。
pub fn block_components(g: &[bool], bw: usize, bh: usize, w: usize, h: usize) -> Vec<Rect> {
    let mut seen = vec![false; bw * bh];
    let mut out: Vec<Rect> = Vec::new();
    for gy in 0..bh {
        for gx in 0..bw {
            if seen[gy * bw + gx] || !g[gy * bw + gx] {
                continue;
            }
            let (mut ax, mut ay, mut bx, mut by) = (gx, gy, gx, gy);
            let mut st = vec![(gx, gy)];
            seen[gy * bw + gx] = true;
            while let Some((cx, cy)) = st.pop() {
                (ax, ay, bx, by) = (ax.min(cx), ay.min(cy), bx.max(cx), by.max(cy));
                for (nx, ny) in [(cx.wrapping_sub(1), cy), (cx + 1, cy), (cx, cy.wrapping_sub(1)), (cx, cy + 1)] {
                    if nx < bw && ny < bh && !seen[ny * bw + nx] && g[ny * bw + nx] {
                        seen[ny * bw + nx] = true;
                        st.push((nx, ny));
                    }
                }
            }
            let (x0, y0) = (ax * BLK, ay * BLK);
            let (x1, y1) = (((bx + 1) * BLK).min(w), ((by + 1) * BLK).min(h));
            out.push([x0, y0, x1 - x0, y1 - y0]);
        }
    }
    merge_overlaps(&mut out);
    out
}

fn merge_overlaps(out: &mut Vec<Rect>) {
    loop {
        let mut merged = false;
        'o: for i in 0..out.len() {
            for j in i + 1..out.len() {
                let (a, b) = (out[i], out[j]);
                if a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3] {
                    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
                    let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
                    out[i] = [x0, y0, x1 - x0, y1 - y0];
                    out.swap_remove(j);
                    merged = true;
                    break 'o;
                }
            }
        }
        if !merged {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subtract_covers_exactly() {
        let r = [10, 10, 100, 50];
        let holes = [[20, 20, 30, 10], [60, 15, 20, 40]];
        let parts = subtract(r, &holes);
        let mut cov = vec![0u8; 200 * 100];
        for p in parts.iter().chain(holes.iter().map(|h| {
            // 洞裁到 r 内
            h
        })) {
            for y in p[1]..p[1] + p[3] {
                for x in p[0]..p[0] + p[2] {
                    cov[y * 200 + x] += 1;
                }
            }
        }
        for y in 0..100 {
            for x in 0..200 {
                let inside = (10..110).contains(&x) && (10..60).contains(&y);
                let hole_out = holes.iter().any(|h| (h[0]..h[0] + h[2]).contains(&x) && (h[1]..h[1] + h[3]).contains(&y)) && !inside;
                assert_eq!(cov[y * 200 + x], if inside { 1 } else if hole_out { 1 } else { 0 }, "{x},{y}");
            }
        }
    }
}
