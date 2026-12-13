use super::{BTreeMap, HashMap, VecDeque, Entry, FrameStat, band, fold_rows, layer, op, plain, put_varint};

/// 滚动画布：内容坐标 `cy = 屏幕行 + o`。每个跨度 = 池里某条带的一段（条带第 `sr` 行起、`n` 行）放在内容坐标 `start` 起。
/// 命中靠行哈希相等，坐标错了只是不命中，不会出错像素。跨度指向的条带被淘汰后惰性清理。
#[derive(Default)]
pub(super) struct Canvas {
    pub(super) o: i64,
    /// 上一帧是「没认出滚动的整页级变化」（过度滚动的拉伸、跳变、换页）：`o` 不可信，下一个滚动帧先按内容重新找原点（`anchor`），找不到就当换了页，画布重来。
    pub(super) lost: bool,
    /// 最近一次滚动帧里滚动区域的屏幕行范围 [lo, hi)。
    pub(super) band: (usize, usize),
    pub(super) spans: BTreeMap<i64, Span>,
}

#[derive(Clone, Copy)]
pub(super) struct Span {
    pub(super) id: u64,
    pub(super) sr: u32,
    pub(super) n: u32,
}

impl Canvas {
    /// 内容坐标 cy 处的 (条带, 条带内行号)；条带已不在池里则当没有。
    pub(super) fn at(&self, cy: i64, strips: &HashMap<u64, Strip>) -> Option<(u64, u32)> {
        let (&start, sp) = self.spans.range(..=cy).next_back()?;
        let k = cy - start;
        (k < sp.n as i64 && strips.contains_key(&sp.id)).then_some((sp.id, sp.sr + k as u32))
    }

    /// 内容坐标 cy 处已经有这一行（哈希相等）。
    pub(super) fn has(&self, cy: i64, hash: u64, strips: &HashMap<u64, Strip>) -> bool {
        self.at(cy, strips).is_some_and(|(id, sr)| strips[&id].rows[sr as usize] == hash)
    }

    /// 在 [start, start+n) 放一个跨度；与旧跨度重叠的部分让给新的（旧的被截短/拆开）。
    pub(super) fn put(&mut self, start: i64, id: u64, n: u32) {
        let end = start + n as i64;
        let olds: Vec<(i64, Span)> = self.spans.range(..end).rev().take_while(|&(&s, sp)| s + sp.n as i64 > start).map(|(&s, &sp)| (s, sp)).collect();
        for (s, sp) in olds {
            let e = s + sp.n as i64;
            self.spans.remove(&s);
            if s < start {
                self.spans.insert(s, Span { n: (start - s) as u32, ..sp });
            }
            if e > end {
                let cut = (end - s) as u32;
                self.spans.insert(end, Span { id: sp.id, sr: sp.sr + cut, n: sp.n - cut });
            }
        }
        self.spans.insert(start, Span { id, sr: 0, n });
    }

    /// 按内容找原点：`prev` 屏幕上的行哈希在画布里出现的位置投票（`cy - 屏幕行`），得票最多且 ≥ 12 的当原点。
    pub(super) fn anchor(&self, pool: &Pool, prev: &Entry, w: usize) -> Option<i64> {
        let mut by_id: HashMap<u64, Vec<(i64, Span)>> = HashMap::new();
        for (&start, &sp) in &self.spans {
            by_id.entry(sp.id).or_default().push((start, sp));
        }
        let (lo, hi) = band(w);
        let mut votes: HashMap<i64, u32> = HashMap::new();
        for (r, &hv) in prev.rows.iter().enumerate() {
            if plain(&prev.px[r * w + lo..r * w + hi]) {
                continue;
            }
            for &(id, sr) in pool.index.get(&hv).into_iter().flatten() {
                for &(start, sp) in by_id.get(&id).into_iter().flatten() {
                    if sr >= sp.sr && sr < sp.sr + sp.n {
                        *votes.entry(start + (sr - sp.sr) as i64 - r as i64).or_default() += 1;
                    }
                }
            }
        }
        votes.into_iter().filter(|&(_, v)| v >= 12).max_by_key(|&(o, v)| (v, std::cmp::Reverse(o.unsigned_abs()))).map(|(o, _)| o)
    }

    /// 现有跨度覆盖的内容行范围 [最小起点, 最大终点)。
    /// 只清"内容坐标 → 条带"的索引，**保留原点**（坐标要连续，否则 A 端的地图会混坐标系）。
    pub(super) fn clear_index(&mut self) {
        self.spans.clear();
    }

    pub(super) fn extent(&self) -> Option<(i64, i64)> {
        let lo = *self.spans.keys().next()?;
        let hi = self.spans.iter().map(|(&s, sp)| s + sp.n as i64).max()?;
        Some((lo, hi))
    }
}

/// 池里的整行条带 + 每行的中间带哈希（找匹配用）。
pub(super) struct Strip {
    pub(super) px: Vec<u32>,
    pub(super) rows: Vec<u64>,
    /// 整页比滚出视口的短期条带更值得留给回看。
    pub(super) page: bool,
}

/// B 端的精灵池：条带、LRU、行哈希→(条带, 行) 索引。
#[derive(Default)]
pub(super) struct Pool {
    pub(super) strips: HashMap<u64, Strip>,
    pub(super) lru: VecDeque<u64>,
    pub(super) bytes: usize,
    pub(super) index: HashMap<u64, Vec<(u64, u32)>>,
}

/// 同一个行哈希最多记几个出处（空白行之类到处都是）。
const INDEX_WAYS: usize = 4;

impl Pool {
    pub(super) fn clear(&mut self) {
        *self = Pool::default();
    }

    pub(super) fn touch(&mut self, id: u64) {
        if let Some(i) = self.lru.iter().position(|&x| x == id) {
            self.lru.remove(i);
            self.lru.push_back(id);
        }
    }

    /// 不需要宿主的导航语义。优先淘汰短期条带，同类按 LRU。
    pub(super) fn victim(&self) -> Option<u64> {
        self.lru.iter().copied().min_by_key(|id| self.strips[id].page)
    }

    pub(super) fn insert(&mut self, id: u64, px: Vec<u32>, rows: Vec<u64>, page: bool) {
        for (r, &hv) in rows.iter().enumerate() {
            let v = self.index.entry(hv).or_default();
            if v.len() < INDEX_WAYS {
                v.push((id, r as u32));
            }
        }
        self.bytes += px.len() * 4;
        self.strips.insert(id, Strip { px, rows, page });
        self.lru.push_back(id);
    }

    pub(super) fn remove(&mut self, id: u64) {
        let Some(s) = self.strips.remove(&id) else { return };
        self.bytes -= s.px.len() * 4;
        for &hv in &s.rows {
            if let Some(v) = self.index.get_mut(&hv) {
                v.retain(|e| e.0 != id);
                if v.is_empty() {
                    self.index.remove(&hv);
                }
            }
        }
        self.lru.retain(|&x| x != id);
    }
}

/// 把 `e`（A 上现在的画面）的第 `y..y+n` 行登记进池：发 RETAIN，池满则按 `Pool::victim` 淘汰并发 DROP。
/// 条带 id = 这些行整行哈希的折叠（整屏时就是整帧哈希）；已在池里只刷新 LRU。返回条带 id（池容量放不下这一段时为 None）。
#[allow(clippy::too_many_arguments)]
pub(super) fn retain_rows(pool: &mut Pool, e: &Entry, y: usize, n: usize, ops: &mut Vec<u8>, stat: &mut FrameStat, cap: usize, w: usize, page: bool) -> Option<u64> {
    if n == 0 || n * w * 4 > cap {
        return None;
    }
    let id = if y == 0 && n == e.full.len() { e.hash } else { fold_rows(e.full[y..y + n].iter().copied()) };
    if let Some(strip) = pool.strips.get_mut(&id) {
        strip.page |= page;
        pool.touch(id);
        return Some(id);
    }
    let before = ops.len();
    // 先 DROP 再 RETAIN，否则临时峰值可能超过解码器硬限。
    while pool.bytes + n * w * 4 > cap {
        let v = pool.victim().expect("new strip fits an empty pool");
        pool.remove(v);
        ops.push(op::DROP);
        ops.extend_from_slice(&v.to_le_bytes());
    }
    ops.push(op::RETAIN);
    ops.extend_from_slice(&id.to_le_bytes());
    put_varint(ops, y as u32);
    put_varint(ops, n as u32);
    pool.insert(id, e.px[y * w..(y + n) * w].to_vec(), e.rows[y..y + n].to_vec(), page);
    stat.pool_retained += 1;
    stat.bytes[layer::POOL as usize] += (ops.len() - before) as u32;
    Some(id)
}

/// 滚动区域 [lo, hi) 里的脏行，按画布坐标（`cy = 屏幕行 + o`）在池里找行哈希相等的整行段：长度 ≥ `min_rows`、同一条带内行号连续。
/// 返回 (条带 id, 条带起始行, 行数, 目标起始行)。只是候选：贴上去之后照常按像素验证。
#[allow(clippy::too_many_arguments)]
pub(super) fn canvas_match(cv: &Canvas, pool: &Pool, hc: &[u64], dirty: &[bool], lo: usize, hi: usize, min_rows: usize, stat: &mut FrameStat) -> Vec<(u64, usize, usize, usize)> {
    let hit = |r: usize| dirty[r].then(|| cv.at(r as i64 + cv.o, &pool.strips)).flatten().filter(|&(id, sr)| pool.strips[&id].rows[sr as usize] == hc[r]);
    let mut out = Vec::new();
    let mut r = lo;
    while r < hi {
        let Some((id, sr)) = hit(r) else {
            if dirty[r] {
                if cv.at(r as i64 + cv.o, &pool.strips).is_some() {
                    stat.cv_diff += 1;
                } else {
                    stat.cv_none += 1
                }
            }
            r += 1;
            continue;
        };
        let (a, mut n) = (r, 1usize);
        r += 1;
        while r < hi && hit(r).is_some_and(|(i2, s2)| i2 == id && s2 == sr + n as u32) {
            n += 1;
            r += 1;
        }
        if n >= min_rows.max(1) {
            out.push((id, sr as usize, n, a));
        } else {
            stat.cv_short += n as u32;
        }
    }
    out
}

/// 把贴池段写进操作流并更新「平移/贴池之后的画面」的映射与残差脏行。返回贴了多少行。
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_segs(segs: &[(u64, usize, usize, usize)], pool: &mut Pool, ops: &mut Vec<u8>, own: &mut [u8], dirty: &mut [bool], from_pool: &mut Vec<Option<(u64, u32)>>, cur: &[u32], w: usize, h: usize, stat: &mut FrameStat) -> u32 {
    if segs.is_empty() {
        return 0;
    }
    if from_pool.is_empty() {
        *from_pool = vec![None; h];
    }
    let before = ops.len();
    let mut rows = 0;
    for &(id, sy, n, dy) in segs {
        ops.push(op::SPRITE_REF);
        ops.extend_from_slice(&id.to_le_bytes());
        for v in [sy, n, dy] {
            put_varint(ops, v as u32);
        }
        let strip = &pool.strips[&id];
        for r in 0..n {
            from_pool[dy + r] = Some((id, (sy + r) as u32));
            dirty[dy + r] = strip.px[(sy + r) * w..(sy + r + 1) * w] != cur[(dy + r) * w..(dy + r + 1) * w];
            own[(dy + r) * w..(dy + r + 1) * w].fill(layer::POOL);
        }
        rows += n as u32;
    }
    stat.pool_rows += rows;
    for &(id, ..) in segs {
        pool.touch(id);
    }
    stat.bytes[layer::POOL as usize] += (ops.len() - before) as u32;
    rows
}

/// 贴池的最短段（行）。
pub(super) const POOL_MIN_SEG: usize = 16;
/// 一个（条带, 偏移）至少有这么多非平凡行投票才考虑。
const POOL_MIN_VOTES: u32 = 12;

/// 在池里找「当前画面残差行」的整行段：按（条带, 偏移）对非平凡脏行投票，取票多的几个，
/// 在每个里找连续的脏行且行哈希相等的最长段（≥ POOL_MIN_SEG），长的优先、互不重叠。返回 (id, 条带起始行, 行数, 目标起始行)。
/// 只是候选：贴上去之后的残差照常按像素验证。
pub(super) fn pool_match(pool: &Pool, hc: &[u64], cur: &[u32], w: usize, h: usize, dirty: &[bool]) -> Vec<(u64, usize, usize, usize)> {
    let (lo, hi) = band(w);
    let mut votes: HashMap<(u64, i32), u32> = HashMap::new();
    for r in (0..h).filter(|&r| dirty[r]) {
        if plain(&cur[r * w + lo..r * w + hi]) {
            continue;
        }
        for &(id, sr) in pool.index.get(&hc[r]).into_iter().flatten() {
            *votes.entry((id, sr as i32 - r as i32)).or_default() += 1;
        }
    }
    let mut top: Vec<_> = votes.into_iter().filter(|&(_, v)| v >= POOL_MIN_VOTES).collect();
    top.sort_by_key(|&((id, off), v)| (std::cmp::Reverse(v), id, off));
    top.truncate(8);
    let mut cand = Vec::new();
    for ((id, off), _) in top {
        let strip = &pool.strips[&id];
        let sh = strip.rows.len() as i32;
        let ok = |r: usize| dirty[r] && (0..sh).contains(&(r as i32 + off)) && strip.rows[(r as i32 + off) as usize] == hc[r];
        let mut r = 0;
        while r < h {
            if !ok(r) {
                r += 1;
                continue;
            }
            let a = r;
            while r < h && ok(r) {
                r += 1;
            }
            if r - a >= POOL_MIN_SEG {
                cand.push((r - a, id, (a as i32 + off) as usize, a));
            }
        }
    }
    cand.sort_by_key(|&(n, id, sy, dy)| (std::cmp::Reverse(n), id, sy, dy));
    let mut taken = vec![false; h];
    let mut out = Vec::new();
    for (n, id, sy, dy) in cand {
        if taken[dy..dy + n].iter().any(|&t| t) {
            continue;
        }
        taken[dy..dy + n].fill(true);
        out.push((id, sy, n, dy));
    }
    out
}
