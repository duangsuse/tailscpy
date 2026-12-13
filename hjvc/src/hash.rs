/// 64 位内容哈希（非密码学）：四路并行乘法混合，帧哈希 ≈ 1 GB/s 以上。
/// B 端的验证与 A 端的 `Shown` 校验用同一份实现；FRAME_REF 命中后还会做全帧比较，所以碰撞不会造成错像素。
pub fn hash64(d: &[u32]) -> u64 {
    const P: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut a = [0x243F_6A88_85A3_08D3u64, 0x1319_8A2E_0370_7344, 0xA409_3822_299F_31D0, 0x082E_FA98_EC4E_6C89];
    let mut it = d.chunks_exact(8);
    for c in &mut it {
        for l in 0..4 {
            let v = c[2 * l] as u64 | (c[2 * l + 1] as u64) << 32;
            a[l] = (a[l].rotate_left(23) ^ v).wrapping_mul(P);
        }
    }
    for &t in it.remainder() {
        a[0] = (a[0].rotate_left(23) ^ t as u64).wrapping_mul(P);
    }
    let mut h = d.len() as u64;
    for x in a {
        h = (h.rotate_left(31) ^ x).wrapping_mul(P);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    h ^ (h >> 32)
}

/// 滚动检测与行哈希只用的中间带 [lo, hi)：让右边缘的滚动条/渐隐不破坏匹配。太窄的画面整行都算。
pub fn band(w: usize) -> (usize, usize) {
    const MARGIN: usize = 40;
    if w > 2 * MARGIN + 64 { (MARGIN, w - MARGIN) } else { (0, w) }
}

/// 中间带等分的列格数（固定：列格哈希参与整帧哈希，A、B 必须一致）。
pub const MID_CELLS: usize = 8;

/// 列格边界（长度 nc+1）：有边缘带时 = [0, lo, 中间带等分 `MID_CELLS` 格…, hi, w]（左右边缘各一格，滚动条 / 渐隐只弄脏边缘格），否则整宽等分 `MID_CELLS` 格。
pub fn cell_bounds(w: usize) -> Vec<usize> {
    let (lo, hi) = band(w);
    let mut b = Vec::new();
    if lo > 0 {
        b.push(0);
    }
    for k in 0..=MID_CELLS {
        b.push(lo + (hi - lo) * k / MID_CELLS);
    }
    if hi < w {
        b.push(w);
    }
    b
}

fn mix(it: impl IntoIterator<Item = u64>) -> u64 {
    const P: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = 0x1319_8A2E_0370_7344u64;
    for x in it {
        h = (h.rotate_left(31) ^ x).wrapping_mul(P);
    }
    h ^ (h >> 32)
}

/// 一行扫一遍，得到三样东西：各列格的哈希（追加到 `cells`）、中间带哈希（中间那 `MID_CELLS` 格折叠）、整行哈希（全部格折叠）。
/// 整行哈希和中间带哈希由列格哈希折叠而来，所以列格版位移检测不多读一遍像素。
pub fn row_hash(row: &[u32], bounds: &[usize], cells: &mut Vec<u64>) -> (u64, u64) {
    let n0 = cells.len();
    for c in bounds.windows(2) {
        cells.push(hash64(&row[c[0]..c[1]]));
    }
    let all = &cells[n0..];
    let edge = (all.len() - MID_CELLS) / 2; // 0（没有边缘带）或 1
    (mix(all.iter().copied()), mix(all[edge..edge + MID_CELLS].iter().copied()))
}

/// 整帧哈希：各行整行哈希按顺序折叠。A 端校验（`Decoder::hash`）与 B 的镜像用同一个定义；
/// B 编码时每帧本来就要算行哈希，整帧哈希不再多读一遍 10MB。
pub fn fold_rows(full: impl IntoIterator<Item = u64>) -> u64 {
    const P: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = 0x243F_6A88_85A3_08D3u64;
    for f in full {
        h = (h.rotate_left(29) ^ f).wrapping_mul(P);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    h ^ (h >> 32)
}

pub fn frame_hash(px: &[u32], w: usize) -> u64 {
    let bounds = cell_bounds(w);
    let mut cells = Vec::with_capacity(bounds.len());
    fold_rows(px.chunks_exact(w).map(|r| {
        cells.clear();
        row_hash(r, &bounds, &mut cells).0
    }))
}
