//! 字面量的可逆变换：照片类矩形用它能省三成字节，文字类反而变差，所以只对「像图片」的矩形用。
//!
//! 两步，都是模 256 的整数运算，完全可逆：
//! 1. **通道去相关**（RGBg）：`(r,g,b) → (g, r−g, b−g)`。绿色通道的细节保留，另外两个通道存差值。
//! 2. **行差分**：每行减去上一行（第一行不减）。照片竖向相邻行很像，差分后接近 0，zstd 压得动。
//!
//! 逆变换：先还原行差分（从上到下累加），再还原通道（`r = g + dr`、`b = g + db`）。

/// 正变换：RGB 交错 → 通道去相关 + 行差分。`src` 与 `dst` 长度相同（w*h*3）。
pub fn forward(src: &[u8], dst: &mut [u8], w: usize, h: usize) {
    debug_assert_eq!(src.len(), w * h * 3);
    debug_assert_eq!(dst.len(), src.len());
    // 1. 通道去相关：(r,g,b) → (g, r−g, b−g)
    for (p, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(3)) {
        let (r, g, b) = (s[0], s[1], s[2]);
        p[0] = g;
        p[1] = r.wrapping_sub(g);
        p[2] = b.wrapping_sub(g);
    }
    // 2. 行差分：d[y] = v[y] − v[y−1]（v 是通道变换后的值）。差分要减的是**上一行的原值**，
    //    所以留一份上一行（变换后、差分前）的副本。
    if h > 1 {
        let row = w * 3;
        let mut prev = vec![0u8; row];
        let mut cur = vec![0u8; row];
        for y in 0..h {
            cur.copy_from_slice(&dst[y * row..(y + 1) * row]);
            if y > 0 {
                for i in 0..row {
                    dst[y * row + i] = cur[i].wrapping_sub(prev[i]);
                }
            }
            std::mem::swap(&mut prev, &mut cur);
        }
    }
}

/// 逆变换：`forward` 的逆。就地做（从上到下累加行差分，再还原通道）。
pub fn inverse(buf: &mut [u8], w: usize, h: usize) {
    debug_assert_eq!(buf.len(), w * h * 3);
    let row = w * 3;
    // 1. 还原行差分：从上到下累加（上一行已是还原后的值）
    for y in 1..h {
        let (prev, cur) = buf.split_at_mut(y * row);
        let (prev, cur) = (&prev[(y - 1) * row..], cur);
        for (d, s) in cur.iter_mut().zip(prev.iter()) {
            *d = d.wrapping_add(*s);
        }
    }
    // 2. 还原通道：(g, r−g, b−g) → (r, g, b)
    for p in buf.chunks_exact_mut(3) {
        let (g, dr, db) = (p[0], p[1], p[2]);
        p[0] = g.wrapping_add(dr);
        p[1] = g;
        p[2] = g.wrapping_add(db);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 变换必须严格可逆（0px 的前提）。
    #[test]
    fn roundtrip_is_exact() {
        let (w, h) = (7, 5);
        let mut src = Vec::new();
        let mut x = 0x12345678u32;
        for _ in 0..w * h * 3 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            src.push((x >> 16) as u8);
        }
        let mut dst = vec![0u8; src.len()];
        forward(&src, &mut dst, w, h);
        inverse(&mut dst, w, h);
        assert_eq!(dst, src);
    }

    /// 每行相同的画面：通道变换后每行一样，差分后除第一行外全 0（照片竖向相似 → 差分小）。
    #[test]
    fn flat_rows_delta_to_zero() {
        let (w, h) = (4, 3);
        let src = [10u8, 20, 30].repeat(w * h);
        let mut dst = vec![0u8; src.len()];
        forward(&src, &mut dst, w, h);
        // 第一行 = 通道变换后的值：(g, r−g, b−g) = (20, 246, 10)
        assert_eq!(&dst[..3], &[20, 246, 10]);
        assert!(dst[w * 3..].iter().all(|&v| v == 0));
    }
}
