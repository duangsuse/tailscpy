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

/// 一行的两个哈希：(整行, 中间带)。整行哈希 = 左 / 中 / 右三段的混合，所以扫一遍就同时得到两个。
pub fn row_hash(row: &[u32], lo: usize, hi: usize) -> (u64, u64) {
    const P: u64 = 0x9E37_79B9_7F4A_7C15;
    let mid = hash64(&row[lo..hi]);
    let mut h = hash64(&row[..lo]).wrapping_mul(P);
    h = (h.rotate_left(31) ^ mid).wrapping_mul(P);
    h = (h.rotate_left(31) ^ hash64(&row[hi..])).wrapping_mul(P);
    (h ^ (h >> 32), mid)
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
    let (lo, hi) = band(w);
    fold_rows(px.chunks_exact(w).map(|r| row_hash(r, lo, hi).0))
}
