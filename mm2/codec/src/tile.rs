//! 内容空间的 **tile 地图**。
//!
//! 两端共享同一套坐标：屏幕行 `r` 对应内容行 `origin + r`（`origin` 随每一帧给出）。
//! 于是：
//! - **滚动 = 原点变化**，tile 本身不动 → 不需要重发像素；
//! - **tile 的身份 = 内容哈希**（条带 id）→ 同一内容只存一份；
//! - **长截图 = 把内容空间里的 tile 拼起来** —— 这就是"导出 tile 地图的内部状态"。
//!
//! A 端（解码器）维护这张地图：每个操作执行时同步更新对应内容行的 tile。
//! 行粒度（整行）是为了简单：字面量/填充按整行快照，条带按行引用。

use std::collections::BTreeMap;

/// 内存上限（字面量行占的字节）。超了就把离当前原点最远的行丢掉。
/// 手机上别开太大：A 端还有池（96MB 硬上限）和历史环。
pub const DEFAULT_CAP: usize = 32 << 20;

/// 一个内容行对应的 tile。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tile {
    /// 池里的条带：条带 id + 条带内的行号（画的时候从池里取这一行）。
    Strip { id: u64, row: u32 },
    /// 字面量：像素放在地图自己的缓冲里（行号 = `off`）。
    Lit { off: u32 },
}

/// 内容行 → tile。
#[derive(Default)]
pub struct TileMap {
    w: usize,
    rows: BTreeMap<i64, Tile>,
    /// 字面量像素（每行 w 个 u32，连续堆放）。
    lit: Vec<u32>,
    cap: usize,
}

impl TileMap {
    pub fn new(w: usize) -> Self {
        Self { w, rows: BTreeMap::new(), lit: Vec::new(), cap: DEFAULT_CAP }
    }

    pub fn width(&self) -> usize {
        self.w
    }

    /// 改内存上限（字节）。
    pub fn set_cap_bytes(&mut self, cap: usize) {
        self.cap = cap;
    }

    /// 内容行的范围（没有行时 None）。
    pub fn extent(&self) -> Option<(i64, i64)> {
        let (a, b) = (self.rows.keys().next()?, self.rows.keys().next_back()?);
        Some((*a, *b))
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 内容行的 tile（None = 空洞）。
    pub fn get(&self, row: i64) -> Option<Tile> {
        self.rows.get(&row).copied()
    }

    /// 这一行是哪个条带的第几行。
    pub fn strip(&self, row: i64) -> Option<(u64, u32)> {
        match self.rows.get(&row) {
            Some(Tile::Strip { id, row }) => Some((*id, *row)),
            _ => None,
        }
    }

    /// 记一行：引用池里的条带。
    pub fn set_strip(&mut self, row: i64, id: u64, row_in_strip: u32) {
        self.rows.insert(row, Tile::Strip { id, row: row_in_strip });
    }

    /// 记一行：自己带像素（整行快照）。
    /// 内存超上限时**先丢离 `near` 最远的行**（把它的像素还回缓冲），保证新内容进得来。
    pub fn set_literal(&mut self, row: i64, pixels: &[u32], near: i64) {
        if pixels.len() != self.w {
            return;
        }
        if (self.lit.len() + self.w) * 4 > self.cap {
            self.evict_farthest(near);
            if (self.lit.len() + self.w) * 4 > self.cap {
                return; // 实在放不下（单行就超限）→ 这一行留空洞
            }
        }
        let off = (self.lit.len() / self.w) as u32;
        self.lit.extend_from_slice(pixels);
        self.rows.insert(row, Tile::Lit { off });
    }

    /// 丢掉离 `near` 最远的一半字面量行，并把它们的像素从缓冲里收回（压缩缓冲 + 重排偏移）。
    fn evict_farthest(&mut self, near: i64) {
        // 按「离 near 的距离」从远到近收集要丢的字面量行
        let mut lits: Vec<(i64, u32)> = self
            .rows
            .iter()
            .filter_map(|(r, t)| match t {
                Tile::Lit { off } => Some((*r, *off)),
                _ => None,
            })
            .collect();
        if lits.is_empty() {
            return;
        }
        lits.sort_by_key(|(r, _)| std::cmp::Reverse(r.abs_diff(near)));
        let drop_n = (lits.len() / 2).max(1);
        let mut drop_rows: Vec<i64> = lits.into_iter().take(drop_n).map(|(r, _)| r).collect();
        drop_rows.sort_unstable();
        for r in &drop_rows {
            self.rows.remove(r);
        }
        // 压缩字面量缓冲：只保留还被引用的行，偏移重排
        let mut keep: Vec<(i64, u32)> = self
            .rows
            .iter()
            .filter_map(|(r, t)| match t {
                Tile::Lit { off } => Some((*r, *off)),
                _ => None,
            })
            .collect();
        keep.sort_by_key(|(_, off)| *off);
        let mut new_lit = Vec::with_capacity(self.lit.len() / 2);
        for (r, off) in keep {
            let s = off as usize * self.w;
            let new_off = (new_lit.len() / self.w) as u32;
            new_lit.extend_from_slice(&self.lit[s..s + self.w]);
            self.rows.insert(r, Tile::Lit { off: new_off });
        }
        self.lit = new_lit;
    }

    /// 地图占的内存（字面量像素部分，字节）。
    pub fn bytes(&self) -> usize {
        self.lit.len() * 4
    }

    /// 内容行 → 像素（洞返回 None）。
    pub fn row_pixels(&self, row: i64, pool: &std::collections::HashMap<u64, Vec<u32>>) -> Option<Vec<u32>> {
        match self.rows.get(&row) {
            Some(Tile::Strip { id, row }) => {
                let strip = pool.get(id)?;
                let s = *row as usize * self.w;
                strip.get(s..s + self.w).map(|v| v.to_vec())
            }
            Some(Tile::Lit { off }) => {
                let s = *off as usize * self.w;
                self.lit.get(s..s + self.w).map(|v| v.to_vec())
            }
            None => None,
        }
    }

    /// 把内容空间拼成一张长图（RGBA，一行 w 像素）。空洞留黑。
    /// `extra` 是要额外覆盖的范围（当前视口）——地图里没有也要占位。
    pub fn compose(&self, pool: &std::collections::HashMap<u64, Vec<u32>>, black: u32, extra: Option<(i64, i64)>) -> Option<(Vec<u32>, i64, i64)> {
        let (mut lo, mut hi) = self.extent()?;
        if let Some((a, b)) = extra {
            lo = lo.min(a);
            hi = hi.max(b);
        }
        let h = (hi - lo + 1) as usize;
        let mut out = vec![black; self.w * h];
        for (i, r) in (lo..=hi).enumerate() {
            if let Some(px) = self.row_pixels(r, pool) {
                out[i * self.w..(i + 1) * self.w].copy_from_slice(&px);
            }
        }
        Some((out, lo, hi))
    }

    /// 地图的内部状态（给调试/导出用）：按范围汇总成几段。
    pub fn summary(&self) -> Vec<(i64, i64, u64)> {
        // (起始内容行, 结束内容行, 条带 id)；字面量段用 id = u64::MAX 标记
        let mut out: Vec<(i64, i64, u64)> = Vec::new();
        let mut cur: Option<(i64, i64, u64)> = None;
        for (row, tile) in &self.rows {
            let id = match tile {
                Tile::Strip { id, .. } => *id,
                Tile::Lit { .. } => u64::MAX,
            };
            match &mut cur {
                Some(c) if c.2 == id && c.1 + 1 == *row => c.1 = *row,
                _ => {
                    if let Some(c) = cur.take() {
                        out.push(c);
                    }
                    cur = Some((*row, *row, id));
                }
            }
        }
        if let Some(c) = cur {
            out.push(c);
        }
        out
    }

    /// 丢掉引用了某个条带的所有行（条带被淘汰时用）。
    pub fn drop_strip(&mut self, id: u64) {
        self.rows.retain(|_, t| !matches!(t, Tile::Strip { id: i, .. } if *i == id));
    }
}
