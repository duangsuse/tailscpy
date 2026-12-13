use super::{Base, op, put_varint, rgb_of};

/// 字面量矩形像素「像不像图像」：采样 ≤4096 个像素，不同颜色 ≥200 个。文字/界面的抗锯齿只有几十级灰。
/// 启发式，只影响调试用的层归属（以及关层时哪些矩形被抑制），不影响编码正确性。
pub(super) fn image_like(cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) -> bool {
    let step = ((rw * rh) / 4096).max(1);
    let mut seen = std::collections::HashSet::new();
    let mut i = 0;
    while i < rw * rh {
        seen.insert(cur[(y + i / rw) * w + x + i % rw]);
        if seen.len() >= 200 {
            return true;
        }
        i += step;
    }
    false
}

/// 矩形里每一行都是单一颜色，且整块只有 ≤ 3 段颜色连续的行：拆成这几段（每段是纯色矩形）。否则原样返回。
pub(super) fn split_uniform_rows(cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) -> Vec<[usize; 4]> {
    const MAX_RUNS: usize = 3;
    let mut runs: Vec<[usize; 4]> = Vec::new();
    let mut last = None;
    for r in 0..rh {
        let row = &cur[(y + r) * w + x..][..rw];
        let c = row[0];
        if row.iter().any(|&p| p != c) {
            return vec![[x, y, rw, rh]];
        }
        if last == Some(c) {
            runs.last_mut().unwrap()[3] += 1;
        } else {
            if runs.len() == MAX_RUNS {
                return vec![[x, y, rw, rh]];
            }
            runs.push([x, y + r, rw, 1]);
            last = Some(c);
        }
    }
    runs
}

/// 脏行 → 少量矩形 [x,y,w,h]：行间隙 ≤ ROW_GAP 的并成一带，带内按列空隙 ≥ COL_GAP 切开。
pub(super) fn rects(base: &Base, cur: &[u32], w: usize, h: usize, dirty: &[bool]) -> Vec<[usize; 4]> {
    const ROW_GAP: usize = 8;
    const COL_GAP: usize = 48;
    const MAX_PER_BAND: usize = 8;
    let mut out = Vec::new();
    let mut y = 0;
    let mut col = vec![false; w];
    while y < h {
        if !dirty[y] {
            y += 1;
            continue;
        }
        let y0 = y;
        let (mut y1, mut gap, mut yy) = (y + 1, 0, y + 1);
        while yy < h {
            if dirty[yy] {
                y1 = yy + 1;
                gap = 0;
            } else {
                gap += 1;
                if gap > ROW_GAP {
                    break;
                }
            }
            yy += 1;
        }
        y = y1;
        col.fill(false);
        for r in (y0..y1).filter(|&r| dirty[r]) {
            let (a, b) = (base.row(r), &cur[r * w..(r + 1) * w]);
            for x in 0..w {
                col[x] |= a[x] != b[x];
            }
        }
        let mut segs: Vec<(usize, usize)> = Vec::new();
        let mut x = 0;
        while x < w {
            if !col[x] {
                x += 1;
                continue;
            }
            let (x0, mut x1, mut g) = (x, x + 1, 0);
            let mut xx = x + 1;
            while xx < w {
                if col[xx] {
                    x1 = xx + 1;
                    g = 0;
                } else {
                    g += 1;
                    if g >= COL_GAP {
                        break;
                    }
                }
                xx += 1;
            }
            segs.push((x0, x1));
            x = x1;
        }
        if segs.len() > MAX_PER_BAND {
            segs = vec![(segs[0].0, segs.last().unwrap().1)];
        }
        for (x0, x1) in segs {
            let rows: Vec<usize> = (y0..y1).filter(|&r| dirty[r] && base.row(r)[x0..x1] != cur[r * w + x0..r * w + x1]).collect();
            let (ya, yb) = (rows[0], *rows.last().unwrap() + 1);
            out.push([x0, ya, x1 - x0, yb - ya]);
        }
    }
    out
}

/// 无损字面量（zstd，不做变换 / 增量）：守卫补发用。
pub(super) fn lit_lossless(ops: &mut Vec<u8>, rgb: &mut Vec<u8>, zs: &mut zstd::bulk::Compressor<'static>, cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) {
    lit_patch(ops, rgb, zs, cur, w, [x, y, rw, rh], false);
}

/// 静止修复照片时允许可逆变换；很小的守卫补丁仍用普通 zstd。
pub(super) fn lit_patch(ops: &mut Vec<u8>, rgb: &mut Vec<u8>, zs: &mut zstd::bulk::Compressor<'static>, cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4], xform: bool) {
    fill_rgb(rgb, cur, w, [x, y, rw, rh]);
    let (id, z) = if xform {
        let mut tmp = vec![0; rgb.len()];
        crate::xform::forward(rgb, &mut tmp, rw, rh);
        (op::LIT_ZSTD_XFORM, zs.compress(&tmp))
    } else {
        (op::LIT_ZSTD, zs.compress(rgb))
    };
    let z = z.expect("zstd 压缩");
    ops.push(op::LIT);
    for v in [x, y, rw, rh, z.len() + 1] {
        put_varint(ops, v as u32);
    }
    ops.push(id);
    ops.extend_from_slice(&z);
}

/// 有损字面量（JPEG）。
pub(super) fn lit_jpeg(ops: &mut Vec<u8>, rgb: &mut Vec<u8>, cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4], q: u8) {
    fill_rgb(rgb, cur, w, [x, y, rw, rh]);
    let z = crate::jpeg::encode(&rgb[..], rw, rh, q);
    ops.push(op::LIT);
    for v in [x, y, rw, rh, z.len() + 1] {
        put_varint(ops, v as u32);
    }
    ops.push(op::LIT_JPEG);
    ops.extend_from_slice(&z);
}

fn fill_rgb(rgb: &mut Vec<u8>, cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) {
    rgb.resize(rw * rh * 3, 0);
    for r in 0..rh {
        let dst = &mut rgb[r * rw * 3..(r + 1) * rw * 3];
        for (d, &p) in dst.chunks_exact_mut(3).zip(&cur[(y + r) * w + x..][..rw]) {
            d.copy_from_slice(&rgb_of(p));
        }
    }
}
