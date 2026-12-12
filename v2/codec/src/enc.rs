use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::hash::{band, cell_bounds, fold_rows, hash64, row_hash};
use crate::ops::{op, put_varint};
use crate::{BLACK, layer, rgb_of};

pub struct Config {
    /// 历史环长度（含当前画面）。每帧 w×h×4 字节，A、B 两侧各存这么多帧。
    pub hist: usize,
    pub zstd_level: i32,
    pub motion: bool,
    /// 精灵池容量（字节，A、B 两侧各存一份）。0 = 不用精灵池。1080×2400 一屏 ≈ 10MB。
    pub pool_bytes: usize,
    /// 距上一次滚动帧超过这么久（毫秒，由 `Encoder::set_time` 给的时钟量）再开始滚动，才算「一次新的滚动」，登记滚动前的整屏。
    pub retain_gap_ms: u64,
    /// 整页换掉（本帧 ≥ 一半的行与上一帧不同、且不是滚动）时，上一页至少已经在屏幕上稳定显示这么久（毫秒，`set_time` 的时钟），
    /// 才把它整屏登记进精灵池——返回（或再次进入）这一页时整屏命中，不重发。过滤掉视频/动画之类每帧都在整屏变的内容。0 = 关。
    pub page_stable_ms: u64,
    /// 滚动画布：滚动时把「正在滚出/从没登记过」的行按内容坐标登记进池，滚回来时按坐标精确命中（哪怕一帧只露出几行）。
    /// 关掉则退回老办法：每次滚动开始登记一整屏，回程靠行哈希投票。
    pub canvas: bool,
    /// 画布命中的最短段（行）。
    pub canvas_min_rows: usize,
    /// 一帧里最多找几个不同的竖直位移（折叠式标题栏 + 列表、分屏之类各区域滚得不一样）。1 = 只找整屏一个。
    pub shift_rounds: usize,
    /// 位移投票的最低票数 / COPY 段的最短行数。
    pub min_votes: u32,
    pub min_seg: usize,
    /// 左右边缘带（滚动条滑块一类）里的竖直平移：整条用小矩形 COPY 搬，只补两端残差。
    pub edge_copy: bool,
    /// 图片类字面量用可逆变换（通道去相关 + 行差分）：照片省三成。客户端要支持（握手时声明 `Lit::ZstdXform`）。
    pub xform: bool,
    /// S3 列格匹配：位移投票与 COPY 的单元从「整行中间带」改为「行 × 固定列格」（边缘各一格 + 中间带等分 `cells` 格）。
    /// 图标 / 头像 / 晚到缩略图只弄脏自己那几格，其余格照常整段 COPY。false = 旧的整行匹配。
    pub cell_copy: bool,
    /// 列格 COPY 的最短行数（旧整行匹配用 `min_seg`）。
    pub cell_min_seg: usize,
    /// 图片类字面量两种编码（xform / 普通 zstd）都试，取小的。
    pub lit_try_both: bool,
    /// 残差矩形的横向位移 COPY（跑马灯、横向轮播：一块内容整体左右平移几像素）。
    pub block_copy: bool,
    /// 字面量增量编码（`op::LIT_ZSTD_DELTA`）：矩形里「目标 − 前面操作做完后的画面」几乎全 0 时，压差分，取最小的那种。客户端要支持。
    pub delta_lit: bool,
    /// 近似匹配的列格 COPY：整格哈希对不上、但与平移后的上一帧有这么多千分比的像素相同（0 = 关）的行段，也按平移搬过去，残差走增量字面量。
    pub approx_milli: u32,
    /// 整行投票找不到位移时退回逐格投票（贵：每格一张哈希表）。
    pub cell_vote: bool,
    /// S2 有损图片：查看端会解 JPEG 字面量（`Lit::Jpeg`，握手声明）。没有这个能力时 `lossy_q` 不生效。
    pub jpeg_ok: bool,
    /// 照片块用 JPEG 的质量（0 = 关，全无损）。
    pub lossy_q: u8,
    /// 停稳后对有损区补发一次高质量 JPEG 的质量（0 = 不补发）。
    pub refine_q: u8,
    /// 画面静止多久（ms）后补发高质量。
    pub refine_ms: u64,
    /// 停稳补发只补块内均方误差（每通道）超过它的块：已补发过的块误差小，不重复补。
    pub refine_mse: u32,
    /// 照片区最少几个 16×16 块（太小的不值得有损）。
    pub lossy_min_blk: usize,
    /// 只统计：图片类字面量换 JPEG 的字节估算（不改输出）。
    pub jpeg_est: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { hist: 4, zstd_level: 3, motion: true, pool_bytes: 64 << 20, retain_gap_ms: 150, page_stable_ms: 120, canvas: true, canvas_min_rows: 4, shift_rounds: 3, min_votes: 24, min_seg: 16, edge_copy: true, xform: true, cell_copy: true, cell_min_seg: 8, lit_try_both: true, block_copy: true, delta_lit: false, approx_milli: 0, cell_vote: true, jpeg_est: false, jpeg_ok: false, lossy_q: 60, refine_q: 85, refine_ms: 300, refine_mse: 20, lossy_min_blk: 12 }
    }
}

/// 运行时可调的一项（调试面板据此画控件）。
#[derive(Clone, Debug)]
pub struct Param {
    pub key: &'static str,
    pub label: &'static str,
    pub group: &'static str,
    pub val: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

/// 精灵池与滚动画布现状。
#[derive(Clone, Copy, Debug, Default)]
pub struct PoolInfo {
    pub strips: usize,
    pub bytes: usize,
    pub limit: usize,
    /// 画布跨度数 / 画布覆盖的内容行数（含空洞）/ 当前屏第 0 行的内容坐标。
    pub spans: usize,
    pub extent: usize,
    pub origin: i64,
}

#[derive(Default, Clone, Debug)]
pub struct FrameStat {
    pub frame_ref: bool,
    pub copies: u32,
    /// COPY 的竖直位移（>0 内容向下）。
    pub shift: i32,
    pub fills: u32,
    pub lits: u32,
    pub lit_px: u64,
    pub rows_dirty: u32,
    /// 平移之后残差还剩多少行。
    pub rows_resid: u32,
    /// 编码内部分段耗时（µs）：行比较+整帧哈希 / 整帧历史查找+滚动检测 / 残差（矩形切分+zstd）。
    pub us_diff: u32,
    pub us_motion: u32,
    /// 其中 `find_motion`（行哈希投票）本身。
    pub us_find: u32,
    pub us_resid: u32,
    /// 从池里贴回的行数 / 本帧登记的条带数。
    pub pool_rows: u32,
    pub pool_retained: u32,
    /// 其中按画布坐标命中的行数 / 本帧 COPY 用了几个不同的位移。
    pub canvas_rows: u32,
    pub shifts: u32,
    /// 滚动区域里没贴上画布的脏行：画布在这个坐标上没有 / 有但内容不同 / 命中段短于最短行数。
    pub cv_none: u32,
    pub cv_diff: u32,
    pub cv_short: u32,
    /// 完全落在左右边缘带（`hash::band` 之外的 40px，滚动条/渐隐所在）里的字面量矩形：像素数 / 字节数（含在 `bytes` 里）。
    /// 边缘带小矩形 COPY 搬了多少行。
    pub edge_copy_rows: u32,
    /// 残差矩形横向位移 COPY 搬了多少像素。
    pub block_copy_px: u64,
    /// 估算（`jpeg_est`）：≥32×32 的图片类字面量现在的字节、JPEG q60 / q85 的字节。
    pub est: [u64; 3],
    /// S2：JPEG 发的像素数；守卫补发（照片区以外与真值不同）的像素数；这帧是停稳后的高质量补发。
    pub lossy_px: u64,
    pub guard_px: u64,
    /// S2 计时（µs）：镜像执行本帧操作流；镜像对真值比较 + 守卫。
    pub us_mirror: u32,
    pub us_guard: u32,
    pub refine: bool,
    pub lit_edge_px: u64,
    pub lit_edge_bytes: u32,
    /// 各层写出的操作流字节数，下标 = `layer::*`（0 是 FRAME_REF）。
    pub bytes: [u32; layer::N],
}

pub struct Encoded {
    /// 帧消息的操作流，不为空。
    pub ops: Vec<u8>,
    /// 这一帧画面的整帧哈希 `frame_hash`（A 端应用后 `Decoder::hash()` 应得到同一个值）。
    pub hash: u64,
    pub stat: FrameStat,
    /// **内容坐标**：本帧屏幕第 0 行对应内容空间的第几行。两端据此维护同一张 tile 地图
    /// （长截图 = 内容空间；滚动 = 原点变化）。
    pub origin: i64,
    /// **内容空间代号**：换页（内容坐标重置）时递增。A 端发现代号变了就清掉自己的地图，
    /// 否则两个坐标系的行会混在一起，长截图就不准了。
    pub epoch: u32,
}

/// B 端：持有「A 的帧缓冲镜像 + 历史环」，每帧吐出一条操作流。
pub struct Encoder {
    w: usize,
    h: usize,
    cfg: Config,
    /// 队尾 = A 上现在显示的画面。
    hist: VecDeque<Entry>,
    /// 每个像素最后由哪一层写入（`layer::*`），只对应「A 上现在的画面」，原地更新（调试用，历史帧不需要）。
    own: Vec<u8>,
    /// 开着的层（`layer::ALL` = 全开 = 正常的 0px 模式）。关掉的层的操作不发，A 的画面保持旧像素。

    /// 有层被关时，最近一个「A 没能变成它」的真实画面；层重新打开后据此补齐。
    rgb: Vec<u8>,
    /// 字面量变换用的暂存区（图片类矩形）。
    scratch: Vec<u8>,
    zs: zstd::bulk::Compressor<'static>,
    /// 精灵池镜像（A 的池由操作流 RETAIN/DROP/SPRITE_REF 保持与它一致）。
    pool: Pool,
    now_ms: u64,
    last_move_ms: Option<u64>,
    /// 上一次「整页级」变化（换页、滚动、整帧引用）的时间（`now_ms` 时钟）。按压高亮、光标闪烁、时钟这类局部小变化不重置它——
    /// 点一下列表项会先出一帧按压高亮再换页，用「上一帧的时间」判断稳定就永远不稳定。None = 还是会话开始的黑底。
    since_ms: Option<u64>,
    /// 会话任务的 Activity 栈深度（B 查询后经 `set_depth` 告知；0 = 未知）。决定淘汰时谁是「孤儿」。
    depth: u32,
    /// 最近一次输入**开始时**的栈深度：给新登记的页面打的标签。
    /// 不能用登记那一刻的 `depth`：B 查到新深度（约 150ms）常常比换页的第一帧还早，登记时 `depth` 已经是跳转之后的值，
    /// 会把刚被换掉的那一页标成「更深」；而输入发生时屏幕上那一页的深度早已稳定。
    tag_depth: u32,
    /// 滚动画布：内容坐标 → 池里的条带。
    canvas: Canvas,
    /// 内容空间代号（换页时递增）。
    epoch: u32,
    /// 被淘汰（调小池容量）但还没告诉 A 的条带：下一帧操作流开头补 DROP。
    pending_drops: Vec<u64>,
    /// 列格边界（`cell_bounds`）。
    bounds: Vec<usize>,
    /// 上一帧认出了滚动（有 COPY）：正在滚动中才值得用逐格投票兜底。
    moving: bool,
    /// S2：A 的帧缓冲的**逐位镜像**（把自己发出的操作流再解一遍）。有损像素经 COPY / 池 / 历史帧怎么流转都不用另记：
    /// 镜像就是 A。帧哈希取镜像的；照片区以外与真值不同的像素当帧无损补发（守卫）。None = 这个会话没开有损。
    mirror: Option<crate::Decoder>,
    /// 本帧发出的 JPEG 字面量（操作流片段）：第一次用有损时据此把镜像补到本帧（懒建）。
    frame_jpeg: Vec<u8>,
    /// 有损区已按高质量补发过，画面变之前不再补。
    refined: bool,
}

/// 滚动画布：内容坐标 `cy = 屏幕行 + o`。每个跨度 = 池里某条带的一段（条带第 `sr` 行起、`n` 行）放在内容坐标 `start` 起。
/// 命中靠行哈希相等，坐标错了只是不命中，不会出错像素。跨度指向的条带被淘汰后惰性清理。
#[derive(Default)]
struct Canvas {
    o: i64,
    /// 上一帧是「没认出滚动的整页级变化」（过度滚动的拉伸、跳变、换页）：`o` 不可信，下一个滚动帧先按内容重新找原点（`anchor`），找不到就当换了页，画布重来。
    lost: bool,
    /// 最近一次滚动帧里滚动区域的屏幕行范围 [lo, hi)。
    band: (usize, usize),
    spans: BTreeMap<i64, Span>,
}

#[derive(Clone, Copy)]
struct Span {
    id: u64,
    sr: u32,
    n: u32,
}

impl Canvas {
    /// 内容坐标 cy 处的 (条带, 条带内行号)；条带已不在池里则当没有。
    fn at(&self, cy: i64, strips: &HashMap<u64, Strip>) -> Option<(u64, u32)> {
        let (&start, sp) = self.spans.range(..=cy).next_back()?;
        let k = cy - start;
        (k < sp.n as i64 && strips.contains_key(&sp.id)).then_some((sp.id, sp.sr + k as u32))
    }

    /// 内容坐标 cy 处已经有这一行（哈希相等）。
    fn has(&self, cy: i64, hash: u64, strips: &HashMap<u64, Strip>) -> bool {
        self.at(cy, strips).is_some_and(|(id, sr)| strips[&id].rows[sr as usize] == hash)
    }

    /// 在 [start, start+n) 放一个跨度；与旧跨度重叠的部分让给新的（旧的被截短/拆开）。
    fn put(&mut self, start: i64, id: u64, n: u32) {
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
    fn anchor(&self, pool: &Pool, prev: &Entry, w: usize) -> Option<i64> {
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
    fn clear_index(&mut self) {
        self.spans.clear();
    }

    fn extent(&self) -> Option<(i64, i64)> {
        let lo = *self.spans.keys().next()?;
        let hi = self.spans.iter().map(|(&s, sp)| s + sp.n as i64).max()?;
        Some((lo, hi))
    }
}

/// 池里的整行条带 + 每行的中间带哈希（找匹配用）。
struct Strip {
    px: Vec<u32>,
    rows: Vec<u64>,
    /// 登记时的栈深度（0 = 未知）。
    depth: u32,
}

/// B 端的精灵池：条带、LRU、行哈希→(条带, 行) 索引。
#[derive(Default)]
struct Pool {
    strips: HashMap<u64, Strip>,
    lru: VecDeque<u64>,
    bytes: usize,
    index: HashMap<u64, Vec<(u64, u32)>>,
}

/// 同一个行哈希最多记几个出处（空白行之类到处都是）。
const INDEX_WAYS: usize = 4;

impl Pool {
    fn clear(&mut self) {
        *self = Pool::default();
    }

    fn touch(&mut self, id: u64) {
        if let Some(i) = self.lru.iter().position(|&x| x == id) {
            self.lru.remove(i);
            self.lru.push_back(id);
        }
    }

    /// 池满时淘汰谁（`keep` = 刚登记的那个，不能淘汰）。栈深度已知时按「还有多大用」排：
    /// ① 比当前栈更深的页面——已经返回掉了，再进去多半是重新渲染的；
    /// ② 与当前同深度的——当前页自己的滚动条带，只有留在这一页里才有用；
    /// ③ 比当前更浅的最后动——它们是返回要用的页面，一屏 10MB、池只放得下几屏，不能被当前页的滚动挤掉。
    /// 同一档里最久没用的先走。深度未知（0）就是纯 LRU。
    fn victim(&self, cur_depth: u32, keep: u64) -> Option<u64> {
        let mut cand = self.lru.iter().copied().filter(|&id| id != keep);
        if cur_depth == 0 {
            return cand.next();
        }
        cand.min_by_key(|id| match self.strips[id].depth {
            d if d > cur_depth => 0,
            d if d == cur_depth || d == 0 => 1,
            _ => 2,
        })
    }

    fn insert(&mut self, id: u64, px: Vec<u32>, rows: Vec<u64>, depth: u32) {
        for (r, &hv) in rows.iter().enumerate() {
            let v = self.index.entry(hv).or_default();
            if v.len() < INDEX_WAYS {
                v.push((id, r as u32));
            }
        }
        self.bytes += px.len() * 4;
        self.strips.insert(id, Strip { px, rows, depth });
        self.lru.push_back(id);
    }

    fn remove(&mut self, id: u64) {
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
fn retain_rows(pool: &mut Pool, e: &Entry, y: usize, n: usize, ops: &mut Vec<u8>, stat: &mut FrameStat, cap: usize, w: usize, tag: u32, cur_depth: u32) -> Option<u64> {
    if n == 0 || n * w * 4 > cap {
        return None;
    }
    let id = if y == 0 && n == e.full.len() { e.hash } else { fold_rows(e.full[y..y + n].iter().copied()) };
    if pool.strips.contains_key(&id) {
        pool.touch(id);
        return Some(id);
    }
    let before = ops.len();
    ops.push(op::RETAIN);
    ops.extend_from_slice(&id.to_le_bytes());
    put_varint(ops, y as u32);
    put_varint(ops, n as u32);
    pool.insert(id, e.px[y * w..(y + n) * w].to_vec(), e.rows[y..y + n].to_vec(), tag);
    stat.pool_retained += 1;
    while pool.bytes > cap && pool.lru.len() > 1 {
        let Some(v) = pool.victim(cur_depth, id) else { break };
        pool.remove(v);
        ops.push(op::DROP);
        ops.extend_from_slice(&v.to_le_bytes());
    }
    stat.bytes[layer::POOL as usize] += (ops.len() - before) as u32;
    Some(id)
}

/// 边缘带小矩形 COPY 之后被改过的行（整行，已含改动）：行号 → `px` 里的第几行。
#[derive(Default)]
struct Patch {
    idx: HashMap<usize, usize>,
    px: Vec<u32>,
}

impl Patch {
    fn row(&self, r: usize, w: usize) -> Option<&[u32]> {
        self.idx.get(&r).map(|&i| &self.px[i * w..(i + 1) * w])
    }
}

/// 「平移/贴池之后的画面」按行取，不物化：第 r 行 = 池里的某行，或上一帧的第 `src[r]` 行。
struct Base<'a> {
    patch: &'a Patch,
    /// 列格 COPY 只搬了一部分列的行（整行已含搬来的列，其余列 = 上一帧同位置）。在贴池之后才生效：池贴整行，盖掉它。
    cpatch: &'a Patch,
    prev: &'a [u32],
    src: &'a [usize],
    pool: &'a HashMap<u64, Strip>,
    from_pool: &'a [Option<(u64, u32)>],
    w: usize,
}

impl<'a> Base<'a> {
    fn row(&self, r: usize) -> &'a [u32] {
        let w = self.w;
        if let Some(p) = self.patch.row(r, w) {
            return p;
        }
        match self.from_pool.get(r).copied().flatten() {
            Some((id, sr)) => &self.pool[&id].px[sr as usize * w..(sr as usize + 1) * w],
            None if self.cpatch.idx.contains_key(&r) => self.cpatch.row(r, w).unwrap(),
            None => &self.prev[self.src[r] * w..(self.src[r] + 1) * w],
        }
    }
}

struct Entry {
    /// 这一帧显示时的画布原点（见 `Canvas::o`）：FRAME_REF 回到某个历史帧时，画布坐标跟着回去——来回滚动经常正好回到历史环里的画面。
    o: i64,
    hash: u64,
    px: Vec<u32>,
    /// 每行的整行哈希（整帧哈希由它折叠）。
    full: Vec<u64>,
    /// 滚动检测与贴池用的行哈希（只含中间带）。
    rows: Vec<u64>,
    /// 列格哈希：第 r 行第 c 格 = `cells[r * nc + c]`（`nc` 见 `Encoder::bounds`）。
    cells: Vec<u64>,
}

/// 一遍扫描的结果：哪些行与上一帧不同，以及当前帧的行哈希（没变的行直接沿用上一帧的）。
struct Scan {
    dirty: Vec<bool>,
    nd: u32,
    full: Vec<u64>,
    rows: Vec<u64>,
    cells: Vec<u64>,
}

fn scan(prev: &Entry, cur: &[u32], w: usize, h: usize, bounds: &[usize]) -> Scan {
    let nc = bounds.len() - 1;
    let mut s = Scan { dirty: Vec::with_capacity(h), nd: 0, full: Vec::with_capacity(h), rows: Vec::with_capacity(h), cells: Vec::with_capacity(h * nc) };
    for y in 0..h {
        let (a, b) = (&prev.px[y * w..(y + 1) * w], &cur[y * w..(y + 1) * w]);
        if a == b {
            s.dirty.push(false);
            s.full.push(prev.full[y]);
            s.rows.push(prev.rows[y]);
            s.cells.extend_from_slice(&prev.cells[y * nc..(y + 1) * nc]);
        } else {
            let (f, m) = row_hash(b, bounds, &mut s.cells);
            s.dirty.push(true);
            s.nd += 1;
            s.full.push(f);
            s.rows.push(m);
        }
    }
    s
}

/// 整幅画面的 (整行哈希, 中间带哈希, 列格哈希)。
fn hash_rows(px: &[u32], w: usize, bounds: &[usize]) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
    let mut cells = Vec::new();
    let (f, m) = px.chunks_exact(w).map(|r| row_hash(r, bounds, &mut cells)).unzip();
    (f, m, cells)
}

type Copy = [usize; 6];

impl Encoder {
    pub fn new(w: usize, h: usize, cfg: Config) -> Self {
        let zs = zstd::bulk::Compressor::new(cfg.zstd_level).expect("zstd");
        let mut e = Self { w, h, cfg, hist: VecDeque::new(), own: Vec::new(), rgb: Vec::new(), scratch: Vec::new(), zs, pool: Pool::default(), now_ms: 0, last_move_ms: None, since_ms: None, depth: 0, tag_depth: 0, canvas: Canvas::default(), epoch: 0, pending_drops: Vec::new(), bounds: cell_bounds(w), moving: false, mirror: None, frame_jpeg: Vec::new(), refined: true };
        e.reset();
        e
    }

    /// A 丢了帧缓冲：镜像回到全黑，下一帧整屏重发。
    ///
    /// 注意：这里把内容坐标**清零**（canvas 回到原点 0）= 换了一个内容空间，
    /// 所以 epoch 必须递增 —— 否则 A 端会以为"还是同一个内容空间"，
    /// 把旧内容行和新内容行混在一张地图里（长截图就会错位）。
    pub fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.hist.clear();
        self.pool.clear();
        self.canvas = Canvas::default();
        self.pending_drops.clear();
        self.last_move_ms = None;
        self.moving = false;
        self.since_ms = None;
        self.mirror = None;
        self.refined = true;
        let f = vec![BLACK; self.w * self.h];
        let (full, rows, cells) = hash_rows(&f, self.w, &self.bounds);
        self.own = vec![layer::NONE; self.w * self.h];
        self.hist.push_back(Entry { o: 0, hash: fold_rows(full.iter().copied()), px: f, full, rows, cells });
    }

    /// 给编码器一个单调时钟（毫秒），用来判断「一次新的滚动开始」（`Config::retain_gap_ms`）。不调用 = 时钟恒为 0。
    pub fn set_time(&mut self, ms: u64) {
        self.now_ms = ms;
    }

    /// B 查到的 Activity 栈深度（1 = 根页面；0 = 未知）。`cur` = 现在已知的深度（淘汰时比它更深的页面是孤儿）；
    /// `at_input` = 最近一次输入开始时的深度（之后登记的页面带这个标签，见 `tag_depth`）。
    pub fn set_depth(&mut self, cur: u32, at_input: u32) {
        self.depth = cur;
        self.tag_depth = at_input;
    }

    /// 精灵池现状：(条带数, 字节)。
    pub fn pool_info(&self) -> (usize, usize) {
        (self.pool.strips.len(), self.pool.bytes)
    }

    /// 精灵池 + 滚动画布的详细现状。
    pub fn pool_stats(&self) -> PoolInfo {
        let ext = self.canvas.extent().map_or(0, |(a, b)| (b - a) as usize);
        PoolInfo { strips: self.pool.strips.len(), bytes: self.pool.bytes, limit: self.cfg.pool_bytes, spans: self.canvas.spans.len(), extent: ext, origin: self.canvas.o }
    }

    /// **tile 地图（B 端侧）**：内容空间里登记过的条带段 —— (起始内容行, 行数, 条带 id)。
    /// 这就是 B 端滚动缓存的内部状态；A 端维护同一张地图（`hj_codec::TileMap`）。
    pub fn canvas_segments(&self) -> Vec<(i64, u32, u64)> {
        self.canvas.spans.iter().map(|(&s, sp)| (s, sp.n, sp.id)).collect()
    }

    /// 运行时可调参数（调试面板）。`key` 稳定。
    pub fn params(&self) -> Vec<Param> {
        let c = &self.cfg;
        let p = |key, label, group, val: f64, min, max, step| Param { key, label, group, val, min, max, step };
        vec![
            p("pool_mb", "缓存限度 MB（0=不缓存）", "缓存", (c.pool_bytes >> 20) as f64, 0.0, 160.0, 4.0),
            p("canvas", "滚动画布（0=老办法：滚动开始存整屏）", "缓存", c.canvas as u8 as f64, 0.0, 1.0, 1.0),
            p("canvas_min_rows", "画布命中最短行数", "缓存", c.canvas_min_rows as f64, 1.0, 64.0, 1.0),
            p("page_stable_ms", "页面缓存：稳定 ms（0=关）", "缓存", c.page_stable_ms as f64, 0.0, 1000.0, 10.0),
            p("retain_gap_ms", "老办法：两次滚动间隔 ms", "缓存", c.retain_gap_ms as f64, 0.0, 1000.0, 10.0),
            p("motion", "滚动检测（COPY）", "滚动", c.motion as u8 as f64, 0.0, 1.0, 1.0),
            p("shift_rounds", "多位移：每帧最多几个", "滚动", c.shift_rounds as f64, 1.0, 6.0, 1.0),
            p("min_votes", "位移最低票数", "滚动", c.min_votes as f64, 4.0, 200.0, 1.0),
            p("min_seg", "COPY 最短行数", "滚动", c.min_seg as f64, 2.0, 128.0, 1.0),
            p("edge_copy", "边缘带（滚动条）小矩形 COPY", "滚动", c.edge_copy as u8 as f64, 0.0, 1.0, 1.0),
            p("cell_copy", "列格匹配（行×列格，0=整行）", "滚动", c.cell_copy as u8 as f64, 0.0, 1.0, 1.0),
            p("cell_min_seg", "列格 COPY 最短行数", "滚动", c.cell_min_seg as f64, 2.0, 128.0, 1.0),
            p("block_copy", "残差矩形横向位移 COPY（跑马灯）", "滚动", c.block_copy as u8 as f64, 0.0, 1.0, 1.0),
            p("delta_lit", "字面量增量编码", "编码", c.delta_lit as u8 as f64, 0.0, 1.0, 1.0),
            p("approx_milli", "近似列格 COPY：相同像素千分比（0=关）", "滚动", c.approx_milli as f64, 0.0, 1000.0, 10.0),
            p("cell_vote", "整行投票无果时逐格投票（贵）", "滚动", c.cell_vote as u8 as f64, 0.0, 1.0, 1.0),
            p("lit_try_both", "图片类字面量：两种编码取小", "编码", c.lit_try_both as u8 as f64, 0.0, 1.0, 1.0),
            p("zstd_level", "字面量 zstd 级别", "编码", c.zstd_level as f64, 1.0, 19.0, 1.0),
            p("lossy_q", "有损图片 JPEG 质量（0=关，全无损；会话开始时生效）", "有损", c.lossy_q as f64, 0.0, 95.0, 5.0),
            p("refine_q", "停稳后补发高质量（0=不补）", "有损", c.refine_q as f64, 0.0, 95.0, 5.0),
            p("refine_ms", "静止多久后补发 ms", "有损", c.refine_ms as f64, 50.0, 3000.0, 50.0),
            p("refine_mse", "补发：块均方误差超过才补", "有损", c.refine_mse as f64, 0.0, 400.0, 5.0),
            p("lossy_min_blk", "照片区最少 16×16 块数", "有损", c.lossy_min_blk as f64, 1.0, 64.0, 1.0),
        ]
    }

    /// 设置一项（越界会夹到范围内）。返回 false = 没有这个 key。
    pub fn set_param(&mut self, key: &str, v: f64) -> bool {
        if key == "jpeg_est" {
            // 调试用，不进参数表
            self.cfg.jpeg_est = v >= 0.5;
            return true;
        }
        let Some(p) = self.params().into_iter().find(|p| p.key == key) else { return false };
        let v = v.clamp(p.min, p.max);
        let c = &mut self.cfg;
        match key {
            "pool_mb" => {
                c.pool_bytes = (v as usize) << 20;
                self.shrink_pool();
            }
            "canvas" => c.canvas = v >= 0.5,
            "canvas_min_rows" => c.canvas_min_rows = v as usize,
            "page_stable_ms" => c.page_stable_ms = v as u64,
            "retain_gap_ms" => c.retain_gap_ms = v as u64,
            "motion" => c.motion = v >= 0.5,
            "shift_rounds" => c.shift_rounds = v as usize,
            "min_votes" => c.min_votes = v as u32,
            "min_seg" => c.min_seg = v as usize,
            "edge_copy" => c.edge_copy = v >= 0.5,
            "cell_copy" => c.cell_copy = v >= 0.5,
            "cell_min_seg" => c.cell_min_seg = v as usize,
            "block_copy" => c.block_copy = v >= 0.5,
            "delta_lit" => c.delta_lit = v >= 0.5,
            "approx_milli" => c.approx_milli = v as u32,
            "cell_vote" => c.cell_vote = v >= 0.5,
            "lit_try_both" => c.lit_try_both = v >= 0.5,
            "lossy_q" => c.lossy_q = v as u8,
            "refine_q" => c.refine_q = v as u8,
            "refine_ms" => c.refine_ms = v as u64,
            "lossy_min_blk" => c.lossy_min_blk = v as usize,
            "refine_mse" => c.refine_mse = v as u32,
            "zstd_level" => {
                c.zstd_level = v as i32;
                self.zs = zstd::bulk::Compressor::new(c.zstd_level).expect("zstd");
            }
            _ => return false,
        }
        true
    }

    /// 池容量调小之后立即按淘汰顺序腾出空间；A 那边的 DROP 随下一帧的操作流发出（`pending_drops`）。
    fn shrink_pool(&mut self) {
        while self.pool.bytes > self.cfg.pool_bytes {
            let Some(v) = self.pool.victim(self.depth, u64::MAX) else { break };
            self.pool.remove(v);
            self.pending_drops.push(v);
        }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// A 要求重发整屏：把镜像里的当前画面当作新帧，对着全黑重新编码。调用方给这条消息打 RESET 标志，
    /// 即使返回 None（画面本身就是全黑）也要发一条空的 RESET 帧。
    pub fn resync(&mut self) -> Option<Encoded> {
        let cur = self.hist.back().expect("历史非空").px.clone();
        self.reset();
        self.encode(cur).0
    }

    /// 编码一帧（`cur` 是 w×h 的 RGBA，alpha 必须已是 255）。A 的画面没有因它改变时返回 None。
    /// 第二个返回值是可以回收的缓冲。
    ///
    /// 全层打开时：操作流执行后 A 的画面 == cur（0px）。有层被关时：A 的画面 = 只执行开着的层的操作之后的结果，
    /// 镜像（历史环队尾）记的是这个真实结果，不是 cur；差异留在 `pending`，层重新打开后补齐。
    pub fn encode(&mut self, cur: Vec<u32>) -> (Option<Encoded>, Option<Vec<u32>>) {
        self.frame_jpeg.clear();
        let (e, rec) = self.encode_inner(cur);
        (e.map(|e| self.mirror_and_guard(e)), rec)
    }

    /// S2：把这帧的操作流在镜像上执行（= A 的画面），照片区以外与真值不同的像素补无损字面量，帧哈希换成镜像的。
    fn mirror_and_guard(&mut self, mut e: Encoded) -> Encoded {
        let (w, h) = (self.w, self.h);
        let t0 = std::time::Instant::now();
        let fresh = self.mirror.is_none();
        if self.mirror.is_none() {
            if self.frame_jpeg.is_empty() {
                return e;
            }
            // 懒建：到上一帧为止没有任何有损像素 → A == 真值。用（含本帧的）真值历史与池建镜像，再把本帧的 JPEG 贴上
            // （本帧的 JPEG 矩形与别的字面量不重叠，COPY 也搬不到有损像素——之前没有）。
            let hist = self.hist.iter().map(|e| (e.px.clone(), e.o)).collect();
            let pool = self.pool.strips.iter().map(|(&id, s)| (id, s.px.clone())).collect();
            let mut m = crate::Decoder::from_state(w, h, self.cfg.hist.max(2), hist, pool, e.epoch);
            m.patch_top(&self.frame_jpeg).expect("镜像贴 JPEG 失败");
            self.mirror = Some(m);
        } else {
            let cur = &self.hist.back().unwrap().px;
            self.mirror.as_mut().unwrap().apply_mirror(e.epoch, e.origin, &e.ops, cur).expect("镜像解自己的操作流失败");
        }
        e.stat.us_mirror = t0.elapsed().as_micros() as u32;
        let t1 = std::time::Instant::now();
        let m = self.mirror.as_mut().unwrap();
        let cur = &self.hist.back().unwrap().px;
        // 只查本帧镜像被写过的行（外扩 2 块：邻块内容变了，照片区判定可能跟着变）；没写过的像素 A 不变、真值也不变，上一帧查过了
        let rows = if fresh {
            0..h
        } else {
            match m.dirty {
                Some([_, y0, _, y1]) => (y0 as usize).saturating_sub(2 * crate::lossy::BLK)..(y1 as usize + 2 * crate::lossy::BLK).min(h),
                None => 0..0,
            }
        };
        if m.fb()[rows.start * w..rows.end * w] != cur[rows.start * w..rows.end * w] {
            let mut bl = crate::lossy::Blocks::new(cur, w, h);
            let fix = crate::lossy::guard_rects(m.fb(), cur, w, h, &mut bl, rows.clone());
            if !fix.is_empty() {
                let mut ops = Vec::new();
                for r in &fix {
                    lit_lossless(&mut ops, &mut self.rgb, &mut self.zs, cur, w, *r);
                }
                m.patch_top(&ops).expect("镜像补丁失败");
                e.stat.guard_px += fix.iter().map(|r| (r[2] * r[3]) as u64).sum::<u64>();
                e.stat.bytes[layer::LIT_UI as usize] += ops.len() as u32;
                e.ops.extend_from_slice(&ops);
                if std::env::var_os("HJ_GUARD_DBG").is_some() {
                    let again = crate::lossy::guard_rects(m.fb(), cur, w, h, &mut bl, 0..h);
                    eprintln!("guard fix {:?} again {:?}", &fix[..fix.len().min(3)], &again[..again.len().min(3)]);
                }
            }
        }
        e.stat.us_guard = t1.elapsed().as_micros() as u32;
        if e.stat.lossy_px > 0 {
            self.refined = false;
        }
        e.hash = m.hash();
        e
    }

    /// S2：画面静止 `refine_ms` 之后调用（session 的空闲定时 / bench 的帧间隔）。有损区还没补发过高质量就补一次：
    /// 镜像与真值不同的区域（都在照片区里，守卫保证）按块对齐的外框发 `refine_q` 的 JPEG。没有要发的返回 None。
    /// 有损区还没补发高质量：静止多久（ms）后该调 `refine`。None = 不用调。
    pub fn refine_due(&self) -> Option<u64> {
        (!self.refined && self.cfg.refine_q > 0 && self.mirror.is_some()).then_some(self.cfg.refine_ms)
    }

    pub fn refine(&mut self) -> Option<Encoded> {
        if self.refined || self.cfg.refine_q == 0 || self.mirror.is_none() {
            return None;
        }
        self.refined = true;
        let (w, h) = (self.w, self.h);
        let m = self.mirror.as_mut().unwrap();
        let top = self.hist.back().unwrap();
        let cur = &top.px;
        if m.fb() == &cur[..] {
            return None;
        }
        // 不同像素所在的块 → 连通分量外框
        let (bw, bh) = (w.div_ceil(crate::lossy::BLK), h.div_ceil(crate::lossy::BLK));
        // 每块的平方误差和：已经补发过高质量（只是被滚动搬了位置）的块误差小，不再补
        let mut err = vec![0u64; bw * bh];
        let fb = m.fb();
        for y in 0..h {
            let (a, b) = (&fb[y * w..(y + 1) * w], &cur[y * w..(y + 1) * w]);
            if a == b {
                continue;
            }
            for x in 0..w {
                if a[x] != b[x] {
                    let (p, q) = (rgb_of(a[x]), rgb_of(b[x]));
                    let e: i32 = (0..3).map(|k| (p[k] as i32 - q[k] as i32).pow(2)).sum();
                    err[(y / crate::lossy::BLK) * bw + x / crate::lossy::BLK] += e as u64;
                }
            }
        }
        let lim = self.cfg.refine_mse as u64 * 3 * (crate::lossy::BLK * crate::lossy::BLK) as u64;
        let diff: Vec<bool> = err.iter().map(|&e| e > lim).collect();
        let rects = crate::lossy::block_components(&diff, bw, bh, w, h);
        let mut ops = Vec::new();
        let mut stat = FrameStat::default();
        for r in rects {
            lit_jpeg(&mut ops, &mut self.rgb, cur, w, r, self.cfg.refine_q);
            stat.lossy_px += (r[2] * r[3]) as u64;
        }
        stat.bytes[layer::LOSSY as usize] = ops.len() as u32;
        stat.refine = true;
        let (o, epoch) = (top.o, self.epoch);
        // 真值没变：历史环再压一份同样的画面（A 那边也会多一帧历史），FRAME_REF 的回溯距离两边一致
        let e = Entry { o: top.o, hash: top.hash, px: top.px.clone(), full: top.full.clone(), rows: top.rows.clone(), cells: top.cells.clone() };
        self.hist.push_back(e);
        if self.hist.len() > self.cfg.hist.max(2) {
            self.hist.pop_front();
        }
        let e = Encoded { ops, hash: 0, stat, origin: o, epoch };
        let e = self.mirror_and_guard(e);
        self.refined = true;
        Some(e)
    }

    fn encode_inner(&mut self, cur: Vec<u32>) -> (Option<Encoded>, Option<Vec<u32>>) {
        let lossy_q = if self.cfg.jpeg_ok { self.cfg.lossy_q } else { 0 };
        let Self { w, h, cfg, hist, own, rgb, scratch, zs, pool, now_ms, last_move_ms, since_ms, depth, tag_depth, canvas, epoch, pending_drops, bounds, moving, frame_jpeg, .. } = self;
        let (w, h) = (*w, *h);
        assert_eq!(cur.len(), w * h, "帧尺寸不符");
        let t_start = std::time::Instant::now();
        let prev_e = hist.back().unwrap();
        let prev = &prev_e.px;
        // 一遍：与上一帧逐行比较，不同的行顺手算行哈希；整帧哈希由行哈希折叠，不再单独读一遍画面
        let Scan { mut dirty, nd, full: cur_full, rows: cur_rows, cells: cur_cells } = scan(prev_e, &cur, w, h, bounds);
        if nd == 0 {
            return (None, Some(cur));
        }
        let hash = fold_rows(cur_full.iter().copied());
        let mut stat = FrameStat { rows_dirty: nd, rows_resid: nd, us_diff: t_start.elapsed().as_micros() as u32, ..Default::default() };
        let t_motion = std::time::Instant::now();
        let mut ops = Vec::new();

        // 1. 整帧在历史里
        let len = hist.len();
        {
            for b in 2..=len {
                let e = &hist[len - b];
                if e.hash == hash && e.px[..] == cur[..] {
                    ops.push(op::FRAME_REF);
                    put_varint(&mut ops, b as u32);
                    stat.frame_ref = true;
                    stat.bytes[layer::HIST as usize] = ops.len() as u32;
                    own.fill(layer::HIST);
                    stat.us_motion = t_motion.elapsed().as_micros() as u32;
                    *since_ms = Some(*now_ms); // 整帧引用 = 换页
                    canvas.o = e.o;
                    canvas.lost = false;
                    return commit(hist, cfg.hist, canvas.o, *epoch, cur, hash, cur_full, cur_rows, cur_cells, ops, stat);
                }
            }
        }

        // 调小池容量时欠 A 的 DROP（FRAME_REF 帧必须单独成帧，所以放在它之后）
        for id in pending_drops.drain(..) {
            ops.push(op::DROP);
            ops.extend_from_slice(&id.to_le_bytes());
            stat.bytes[layer::POOL as usize] += 9;
        }

        // 2. 整行平移（滚动）：不物化「平移后的画面」（要多读写几十 MB），只记目标行←源行的映射，直接比较；残差行数没明显少就放弃
        // src[r] = 平移后第 r 行取自上一帧的哪一行（没平移 = 自己）
        let mut src: Vec<usize> = (0..h).collect();
        // 主位移（得票最多的那个）与它所在的滚动区域 [lo, hi)（源行与目标行的并集）：滚动画布只跟这一个
        let mut primary: Option<(i32, usize, usize)> = None;
        let mut o_prev = canvas.o;
        let mut cpatch = Patch::default();
        if cfg.motion && nd >= 48 {
            let t_find = std::time::Instant::now();
            let found = if cfg.cell_copy {
                find_motion_cells(&prev_e.rows, &cur_rows, &prev_e.cells, &cur_cells, bounds, prev, &cur, w, h, &dirty, cfg.shift_rounds, cfg.min_votes, cfg.cell_min_seg, cfg.approx_milli, cfg.cell_vote && *moving)
            } else {
                find_motion(&prev_e.rows, &cur_rows, &cur, w, h, &dirty, cfg.shift_rounds, cfg.min_votes, cfg.min_seg)
            };
            stat.us_find = t_find.elapsed().as_micros() as u32;
            if !found.is_empty() {
                let mut m = src.clone();
                // 每行被搬了哪些列格、从哪一行搬：整行都从同一个源行搬 → 只记 src 映射（不物化）；
                // 只搬了一部分列 / 来自不同源行的行：整行 = 上一帧同一行，再把搬来的列覆盖上去（`part`）
                let full_mask: u32 = (1u32 << (bounds.len() - 1)) - 1;
                let mut cov: HashMap<usize, (usize, u32)> = HashMap::new();
                let mut mixed: std::collections::HashSet<usize> = std::collections::HashSet::new();
                for &(_, [sx, sy, dx, _dy, cw, ch]) in &found {
                    let dy = _dy;
                    let mask = (0..bounds.len() - 1).filter(|&c| bounds[c] >= dx && bounds[c + 1] <= dx + cw).fold(0u32, |m, c| m | 1 << c);
                    let _ = sx;
                    for r in 0..ch {
                        let e = cov.entry(dy + r).or_insert((sy + r, 0));
                        if e.0 != sy + r || (cw != w && mask == 0) {
                            mixed.insert(dy + r);
                        }
                        e.1 |= mask;
                    }
                }
                let mut part: HashMap<usize, Vec<u32>> = HashMap::new();
                for &(_, [sx, sy, dx, dy, cw, ch]) in &found {
                    for r in 0..ch {
                        let row = dy + r;
                        let (src_row, mask) = cov[&row];
                        if cw == w || (!mixed.contains(&row) && mask == full_mask) {
                            m[row] = src_row;
                        } else {
                            part.entry(row).or_insert_with(|| prev[row * w..(row + 1) * w].to_vec())[dx..dx + cw].copy_from_slice(&prev[(sy + r) * w + sx..][..cw]);
                        }
                    }
                }
                // 部分搬运的行不能再有整行映射
                for r in part.keys() {
                    m[*r] = *r;
                }
                let mut keys: Vec<usize> = part.keys().copied().collect();
                keys.sort_unstable();
                let mut cp = Patch::default();
                for (i, k) in keys.iter().enumerate() {
                    cp.px.extend_from_slice(&part[k]);
                    cp.idx.insert(*k, i);
                }
                // 只有 COPY 目标行的内容变了，其余行 src[r]==r，脏不脏同上一步
                let (mut d2, mut n2) = (dirty.clone(), nd);
                let mut touched: Vec<usize> = found.iter().flat_map(|(_, c)| c[3]..c[3] + c[5]).collect();
                touched.sort_unstable();
                touched.dedup();
                for r in touched {
                    let b = cp.row(r, w).unwrap_or(&prev[m[r] * w..(m[r] + 1) * w]);
                    let ne = b != &cur[r * w..(r + 1) * w];
                    n2 = n2 - d2[r] as u32 + ne as u32;
                    d2[r] = ne;
                }
                if (n2 as usize) * 5 < (nd as usize) * 4 {
                    let before = ops.len();
                    for (_, c) in &found {
                        ops.push(op::COPY);
                        for &v in c {
                            put_varint(&mut ops, v as u32);
                        }
                        for r in 0..c[5] {
                            own[(c[3] + r) * w + c[2]..][..c[4]].fill(layer::COPY);
                        }
                    }
                    stat.bytes[layer::COPY as usize] += (ops.len() - before) as u32;
                    stat.copies = found.len() as u32;
                    stat.shift = found[0].0;
                    let mut sh: Vec<i32> = found.iter().map(|f| f.0).collect();
                    sh.sort_unstable();
                    sh.dedup();
                    stat.shifts = sh.len() as u32;
                    stat.rows_resid = n2;
                    dirty = d2;
                    src = m;
                    cpatch = cp;
                    let sp = found[0].0;
                    let (lo, hi) = found.iter().filter(|f| f.0 == sp).fold((h, 0), |(lo, hi), (_, c)| (lo.min(c[1]).min(c[3]), hi.max(c[1] + c[5]).max(c[3] + c[5])));
                    primary = Some((sp, lo, hi));
                    if canvas.lost {
                        // 上一帧没认出滚动：按内容重新找原点；找不到就是换了页，画布重来
                        canvas.lost = false;
                        match canvas.anchor(pool, prev_e, w) {
                            Some(o) => o_prev = o,
                            None => {
                                // 锚不上了：丢的是"内容坐标 → 条带"的**索引**，坐标本身保持连续
                                // （否则 A 端地图里会混两个坐标系）。真正的换页由 epoch 单独标记。
                                canvas.clear_index();
                            }
                        }
                    }
                    canvas.o = o_prev - sp as i64;
                    canvas.band = (lo, hi);
                }
            }
        }

        // 2b. 精灵池：残差行里能在池里找到的整行段，整段贴回（滚出去又滚回来的内容）。
        // 先按画布坐标（滚动中，露出的行落在哪个内容坐标是已知的，几行也能命中），再对剩下的脏行做行哈希投票
        let mut from_pool: Vec<Option<(u64, u32)>> = Vec::new();
        if cfg.pool_bytes > 0 && !pool.strips.is_empty() {
            if let (true, Some((_, lo, hi))) = (cfg.canvas, primary) {
                let segs = canvas_match(canvas, pool, &cur_rows, &dirty, lo, hi, cfg.canvas_min_rows, &mut stat);
                stat.canvas_rows = emit_segs(&segs, pool, &mut ops, own, &mut dirty, &mut from_pool, &cur, w, h, &mut stat);
            }
            if dirty.iter().filter(|&&d| d).count() >= POOL_MIN_SEG {
                let segs = pool_match(pool, &cur_rows, &cur, w, h, &dirty);
                emit_segs(&segs, pool, &mut ops, own, &mut dirty, &mut from_pool, &cur, w, h, &mut stat);
            }
        }
        // 2c. 边缘带（滚动条滑块等）自己的竖直平移：滑块不跟内容走，行 COPY 之后它还是旧位置
        let mut patch = Patch::default();
        if cfg.edge_copy {
            let base = Base { patch: &patch, cpatch: &cpatch, prev, src: &src, pool: &pool.strips, from_pool: &from_pool, w };
            let (cps, p) = edge_moves(&base, prev, &cur, w, h, &mut dirty);
            let before = ops.len();
            for c in &cps {
                ops.push(op::COPY);
                for &v in c {
                    put_varint(&mut ops, v as u32);
                }
                for r in 0..c[5] {
                    own[(c[3] + r) * w + c[2]..][..c[4]].fill(layer::COPY);
                }
                stat.edge_copy_rows += c[5] as u32;
            }
            stat.bytes[layer::COPY as usize] += (ops.len() - before) as u32;
            patch = p;
        }
        // 2d. 残差矩形的横向整体平移（跑马灯）：找 dx 让矩形里一段列 == 上一帧的列 - dx，用小矩形 COPY 搬
        if cfg.block_copy {
            let base = Base { patch: &patch, cpatch: &cpatch, prev, src: &src, pool: &pool.strips, from_pool: &from_pool, w };
            let rl = rects(&base, &cur, w, h, &dirty);
            let (cps, rows) = block_moves(&base, prev, &cur, w, &rl);
            if !cps.is_empty() {
                let before = ops.len();
                for c in &cps {
                    ops.push(op::COPY);
                    for &v in c {
                        put_varint(&mut ops, v as u32);
                    }
                    for r in 0..c[5] {
                        own[(c[3] + r) * w + c[2]..][..c[4]].fill(layer::COPY);
                    }
                    stat.block_copy_px += (c[4] * c[5]) as u64;
                }
                stat.bytes[layer::COPY as usize] += (ops.len() - before) as u32;
                let mut merged = Patch::default();
                let mut ks: Vec<usize> = rows.keys().copied().chain(patch.idx.keys().copied()).collect();
                ks.sort_unstable();
                ks.dedup();
                for (i, k) in ks.into_iter().enumerate() {
                    let row: &[u32] = rows.get(&k).map(|v| &v[..]).or_else(|| patch.row(k, w)).unwrap();
                    dirty[k] = row != &cur[k * w..(k + 1) * w];
                    merged.px.extend_from_slice(row);
                    merged.idx.insert(k, i);
                }
                patch = merged;
            }
        }
        stat.us_motion = t_motion.elapsed().as_micros() as u32;
        let t_resid = std::time::Instant::now();


        // 3. 残差：脏矩形 → FILL / LIT(zstd)
        let rect_list = rects(&Base { patch: &patch, cpatch: &cpatch, prev, src: &src, pool: &pool.strips, from_pool: &from_pool, w }, &cur, w, h, &dirty);
        // 滚动条滑块之类：矩形里每一行都是单一颜色、颜色只变几次，拆成几条纯色矩形（FILL 十几字节，比 zstd 字面量省）
        let rect_list: Vec<[usize; 4]> = rect_list.into_iter().flat_map(|r| split_uniform_rows(&cur, w, r)).collect();
        let lit_base = Base { patch: &patch, cpatch: &cpatch, prev, src: &src, pool: &pool.strips, from_pool: &from_pool, w };
        // S2：照片区切出来发 JPEG，剩下的照旧
        let rect_list = if lossy_q > 0 {
            let mut bl = crate::lossy::Blocks::new(&cur, w, h);
            let mut out = Vec::new();
            for r in rect_list {
                let ph = crate::lossy::photo_rects(&mut bl, r, cfg.lossy_min_blk);
                for p in &ph {
                    let before = ops.len();
                    lit_jpeg(&mut ops, rgb, &cur, w, *p, lossy_q);
                    frame_jpeg.extend_from_slice(&ops[before..]);
                    stat.bytes[layer::LOSSY as usize] += (ops.len() - before) as u32;
                    stat.lossy_px += (p[2] * p[3]) as u64;
                    stat.lits += 1;
                    for r in 0..p[3] {
                        own[(p[1] + r) * w + p[0]..][..p[2]].fill(layer::LOSSY);
                    }
                }
                if ph.is_empty() {
                    out.push(r);
                } else {
                    out.extend(crate::lossy::subtract(r, &ph));
                }
            }
            out
        } else {
            rect_list
        };
        for [x, y, rw, rh] in rect_list {
            let first = cur[y * w + x];
            let solid = (y..y + rh).all(|r| cur[r * w + x..][..rw].iter().all(|&p| p == first));
            let kind = if solid { layer::FILL } else if image_like(&cur, w, [x, y, rw, rh]) { layer::LIT_IMG } else { layer::LIT_UI };
            let before = ops.len();
            if solid {
                ops.push(op::FILL);
                for v in [x, y, rw, rh] {
                    put_varint(&mut ops, v as u32);
                }
                ops.extend_from_slice(&rgb_of(first));
                stat.fills += 1;
            } else {
                rgb.resize(rw * rh * 3, 0);
                for r in 0..rh {
                    let dst = &mut rgb[r * rw * 3..(r + 1) * rw * 3];
                    for (d, &p) in dst.chunks_exact_mut(3).zip(&cur[(y + r) * w + x..][..rw]) {
                        d.copy_from_slice(&rgb_of(p));
                    }
                }
                // 图片类矩形用可逆变换（通道去相关 + 行差分）：照片省三成，文字类反而变大，所以只在这里用
                let (codec_id, z): (u8, Vec<u8>) = if kind == layer::LIT_IMG && cfg.xform {
                    scratch.resize(rw * rh * 3, 0);
                    crate::xform::forward(rgb.as_slice(), &mut *scratch, rw, rh);
                    let zx = zs.compress(&*scratch).expect("zstd 压缩");
                    if cfg.lit_try_both {
                        // 「像图片」只是颜色数的启发式（渐变底上的抗锯齿文字也会中）：两种都压，取小的
                        let zp = zs.compress(&*rgb).expect("zstd 压缩");
                        if zp.len() < zx.len() { (op::LIT_ZSTD, zp) } else { (op::LIT_ZSTD_XFORM, zx) }
                    } else {
                        (op::LIT_ZSTD_XFORM, zx)
                    }
                } else {
                    (op::LIT_ZSTD, zs.compress(&*rgb).expect("zstd 压缩"))
                };
                let (codec_id, z) = if cfg.delta_lit && rw * rh >= 64 {
                    scratch.resize(rw * rh * 3, 0);
                    let mut zeros = 0usize;
                    for r in 0..rh {
                        let b = &lit_base.row(y + r)[x..x + rw];
                        for (i, (&c, &bp)) in cur[(y + r) * w + x..][..rw].iter().zip(b).enumerate() {
                            let (c, bp) = (rgb_of(c), rgb_of(bp));
                            for k in 0..3 {
                                let d = c[k].wrapping_sub(bp[k]);
                                zeros += (d == 0) as usize;
                                scratch[(r * rw + i) * 3 + k] = d;
                            }
                        }
                    }
                    // 一半以上是 0 才值得试
                    if zeros * 2 >= rw * rh * 3 {
                        let zd = zs.compress(&*scratch).expect("zstd 压缩");
                        if zd.len() < z.len() { (op::LIT_ZSTD_DELTA, zd) } else { (codec_id, z) }
                    } else {
                        (codec_id, z)
                    }
                } else {
                    (codec_id, z)
                };
                ops.push(op::LIT);
                for v in [x, y, rw, rh, z.len() + 1] {
                    put_varint(&mut ops, v as u32);
                }
                ops.push(codec_id);
                ops.extend_from_slice(&z);
                stat.lits += 1;
                stat.lit_px += (rw * rh) as u64;
            }
            stat.bytes[kind as usize] += (ops.len() - before) as u32;
            if cfg.jpeg_est && kind == layer::LIT_IMG && rw >= 32 && rh >= 32 {
                stat.est[0] += (ops.len() - before) as u64;
                for (i, q) in [(1, 60u8), (2, 85)] {
                    let mut out = Vec::new();
                    jpeg_encoder::Encoder::new(&mut out, q).encode(&rgb[..rw * rh * 3], rw as u16, rh as u16, jpeg_encoder::ColorType::Rgb).unwrap();
                    stat.est[i] += out.len() as u64 + 12;
                }
            }
            let (elo, ehi) = band(w);
            if !solid && (x + rw <= elo || x >= ehi) {
                stat.lit_edge_px += (rw * rh) as u64;
                stat.lit_edge_bytes += (ops.len() - before) as u32;
            }
            for r in 0..rh {
                own[(y + r) * w + x..][..rw].fill(kind);
            }
        }

        // 登记进精灵池（上一帧的画面，A 在执行 RETAIN 时屏幕上还是它）：
        // ① 滚动：画布开着就把滚动区域里「内容坐标上还没有」的行登记（一帧只有露出/滚出的那几十行）；老办法是一次新的滚动开始时（距上一个滚动帧够久）登记整屏；
        // ② 整页被换掉时（≥ 一半的行变了、不是滚动、上一页已稳定显示一阵）——返回/再进入这一页时整屏命中。
        // 「整页」变化按中间带的行数算：右边缘滚动条淡入淡出、边缘光效会让大半屏的行「变」，但页面没换
        let page_rows = cur_rows.iter().zip(&prev_e.rows).filter(|(a, b)| a != b).count();
        let pool_on = cfg.pool_bytes > 0;
        let mut want = false;
        if stat.copies > 0 {
            let fresh = last_move_ms.is_none_or(|t| *now_ms >= t + cfg.retain_gap_ms);
            *last_move_ms = Some(*now_ms);
            if let (true, true, Some((_, lo, hi))) = (cfg.canvas, pool_on, primary) {
                let covered = |c: &Canvas, pool: &Pool, r: usize| c.has(r as i64 + o_prev, prev_e.rows[r], &pool.strips);
                let mut r = lo;
                while r < hi {
                    if covered(canvas, pool, r) {
                        r += 1;
                        continue;
                    }
                    let a = r;
                    while r < hi && !covered(canvas, pool, r) {
                        r += 1;
                    }
                    if let Some(id) = retain_rows(pool, prev_e, a, r - a, &mut ops, &mut stat, cfg.pool_bytes, w, *tag_depth, *depth) {
                        canvas.put(a as i64 + o_prev, id, (r - a) as u32);
                    }
                }
            } else {
                want = fresh;
            }
        } else if page_rows * 2 >= h {
            canvas.lost = true;
            *epoch += 1;   // 整页换掉 = 新的内容空间
            want = cfg.page_stable_ms > 0 && since_ms.is_some_and(|t| *now_ms >= t + cfg.page_stable_ms);
        }
        if want && pool_on {
            retain_rows(pool, prev_e, 0, h, &mut ops, &mut stat, cfg.pool_bytes, w, *tag_depth, *depth);
        }
        stat.us_resid = t_resid.elapsed().as_micros() as u32;
        *moving = stat.copies > 0;
        let big = stat.copies > 0 || page_rows * 2 >= h;
        if big {
            *since_ms = Some(*now_ms);
        }
        commit(hist, cfg.hist, canvas.o, *epoch, cur, hash, cur_full, cur_rows, cur_cells, ops, stat)
    }

    /// 长截图：最近一次滚动的区域里，画布见过的全部内容（含当前屏幕）。没滚动过返回 None。
    pub fn long_shot(&self) -> Option<LongShot> {
        let (w, h) = (self.w, self.h);
        let (lo, hi) = self.canvas.band;
        if hi <= lo || self.canvas.spans.is_empty() {
            return None;
        }
        let cur = self.hist.back().unwrap();
        let o = self.canvas.o;
        let (mut a, mut b) = self.canvas.extent()?;
        a = a.min(lo as i64 + o);
        b = b.max(hi as i64 + o);
        let n = (b - a) as usize;
        let mut px = vec![BLACK; (lo + n + (h - hi)) * w];
        px[..lo * w].copy_from_slice(&cur.px[..lo * w]);
        let mut known = vec![false; n];
        for (&start, sp) in &self.canvas.spans {
            let Some(st) = self.pool.strips.get(&sp.id) else { continue };
            for k in 0..sp.n as usize {
                let i = (start - a) as usize + k;
                px[(lo + i) * w..(lo + i + 1) * w].copy_from_slice(&st.px[(sp.sr as usize + k) * w..(sp.sr as usize + k + 1) * w]);
                known[i] = true;
            }
        }
        for r in lo..hi {
            let i = (r as i64 + o - a) as usize;
            px[(lo + i) * w..(lo + i + 1) * w].copy_from_slice(&cur.px[r * w..(r + 1) * w]);
            known[i] = true;
        }
        px[(lo + n) * w..].copy_from_slice(&cur.px[hi * w..]);
        Some(LongShot { w, h: lo + n + (h - hi), px, top: lo, content: n, bottom: h - hi, gap: known.iter().filter(|&&k| !k).count() })
    }

    // ───────────── 合成层调试 ─────────────

    /// 当前 A 屏上的画面、每像素归属与哈希。
    pub fn snapshot(&self) -> Snapshot {
        let e = self.hist.back().unwrap();
        Snapshot { w: self.w, h: self.h, px: e.px.clone(), own: self.own.clone(), hash: e.hash }
    }
}

/// 长截图：把当前画面的页眉/页脚和画布里按内容坐标拼起来的滚动内容叠成一张高图。
pub struct LongShot {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
    /// 页眉行数（固定在顶部）、内容行数、页脚行数。
    pub top: usize,
    pub content: usize,
    pub bottom: usize,
    /// 内容里没见过（空洞，填黑）的行数。
    pub gap: usize,
}

pub struct Snapshot {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
    pub own: Vec<u8>,
    pub hash: u64,
}

impl Snapshot {
    /// 各层像素数，最后一项是 `layer::NONE`（从没写过）。
    pub fn counts(&self) -> [u64; layer::N + 1] {
        let mut c = [0u64; layer::N + 1];
        for &o in &self.own {
            c[if (o as usize) < layer::N { o as usize } else { layer::N }] += 1;
        }
        c
    }

    /// 某一层的像素覆盖成的矩形：行游程 + 竖直合并同 x 范围的游程。
    pub fn rects_of(&self, l: u8) -> Vec<[usize; 4]> {
        let (w, h) = (self.w, self.h);
        let mut out = Vec::new();
        let mut open: HashMap<(usize, usize), usize> = HashMap::new();
        for y in 0..=h {
            let mut runs = Vec::new();
            if y < h {
                let row = &self.own[y * w..(y + 1) * w];
                let mut x = 0;
                while x < w {
                    if row[x] == l {
                        let x0 = x;
                        while x < w && row[x] == l {
                            x += 1;
                        }
                        runs.push((x0, x));
                    } else {
                        x += 1;
                    }
                }
            }
            let keys: Vec<_> = open.keys().copied().collect();
            for k in keys {
                if !runs.contains(&k) {
                    let y0 = open.remove(&k).unwrap();
                    out.push([k.0, y0, k.1 - k.0, y - y0]);
                }
            }
            for r in runs {
                open.entry(r).or_insert(y);
            }
        }
        out
    }

    /// 只保留某一层的像素（其余透明，alpha=0）的 RGBA 字节。
    pub fn layer_rgba(&self, l: u8) -> Vec<u8> {
        let mut v = vec![0u8; self.w * self.h * 4];
        for (i, (&p, &o)) in self.px.iter().zip(&self.own).enumerate() {
            if o == l {
                v[i * 4..i * 4 + 4].copy_from_slice(&p.to_le_bytes());
            }
        }
        v
    }

    /// 合成画面的 RGBA 字节（alpha 255）。
    pub fn composite_rgba(&self) -> Vec<u8> {
        crate::as_bytes(&self.px).to_vec()
    }
}

/// 字面量矩形像素「像不像图像」：采样 ≤4096 个像素，不同颜色 ≥200 个。文字/界面的抗锯齿只有几十级灰。
/// 启发式，只影响调试用的层归属（以及关层时哪些矩形被抑制），不影响编码正确性。
fn image_like(cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) -> bool {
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

#[allow(clippy::too_many_arguments)]
fn commit(hist: &mut VecDeque<Entry>, histn: usize, o: i64, epoch: u32, px: Vec<u32>, hash: u64, full: Vec<u64>, rows: Vec<u64>, cells: Vec<u64>, ops: Vec<u8>, stat: FrameStat) -> (Option<Encoded>, Option<Vec<u32>>) {
    hist.push_back(Entry { o, hash, px, full, rows, cells });
    let recycled = if hist.len() > histn.max(2) { hist.pop_front().map(|e| e.px) } else { None };
    (Some(Encoded { ops, hash, stat, origin: o, epoch }), recycled)
}

/// 边缘带（左右各 40px，`hash::band` 之外）里「只有边缘带不同」的脏行：找一个竖直位移 t，让 cur 的边缘列 == 上一帧第 r-t 行的边缘列，
/// 把连续匹配的行段用小矩形 COPY（`sx=dx=边缘起点, cw=边缘宽`）搬过去。COPY 读上一帧，所以按 `prev` 逐像素验证；
/// 搬过的行在 `Patch` 里记下改后的整行（残差判断用），行的脏标记随之清掉。返回 (COPY 列表, 补丁)。
fn edge_moves(base: &Base, prev: &[u32], cur: &[u32], w: usize, h: usize, dirty: &mut [bool]) -> (Vec<Copy>, Patch) {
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
            for k in (a..r).filter(|&k| in_rs[k]) {
                let mut row = patched.remove(&k).unwrap_or_else(|| base.row(k).to_vec());
                row[x0..x1].copy_from_slice(&cur[k * w + x0..k * w + x1]);
                patched.insert(k, row);
                dirty[k] = false;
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
fn block_moves(base: &Base, prev: &[u32], cur: &[u32], w: usize, rl: &[[usize; 4]]) -> (Vec<Copy>, HashMap<usize, Vec<u32>>) {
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

/// 矩形里每一行都是单一颜色，且整块只有 ≤ 3 段颜色连续的行：拆成这几段（每段是纯色矩形）。否则原样返回。
fn split_uniform_rows(cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) -> Vec<[usize; 4]> {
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
fn rects(base: &Base, cur: &[u32], w: usize, h: usize, dirty: &[bool]) -> Vec<[usize; 4]> {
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

/// 行哈希投票找竖直平移（滚动），可以找多个：每一轮取得票最多的位移，把它能匹配上的连续行段认下，
/// 这些行不再参加下一轮投票（折叠式标题栏 + 列表、分屏、视差之类各区域滚得不一样）。行哈希只用中间带（见 `hash::band`），
/// 让右边缘的滚动条/渐隐不破坏匹配；差异留给残差。返回 (位移, COPY) 列表，第一项属于第一轮的主位移；位移 s>0 表示内容向下：cur[r] == prev[r - s]。
///
/// `hp` / `hc` = 上一帧 / 当前帧的行哈希（`scan` 给的，没变的行两者相同）。
#[allow(clippy::too_many_arguments)]
fn find_motion(hp: &[u64], hc: &[u64], cur: &[u32], w: usize, h: usize, dirty: &[bool], rounds: usize, min_votes: u32, min_seg: usize) -> Vec<(i32, Copy)> {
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
fn find_motion_cells(rp: &[u64], rc: &[u64], hp: &[u64], hc: &[u64], bounds: &[usize], prev: &[u32], cur: &[u32], w: usize, h: usize, dirty: &[bool], rounds: usize, min_votes: u32, min_seg: usize, approx_milli: u32, cell_vote: bool) -> Vec<(i32, Copy)> {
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

/// 滚动区域 [lo, hi) 里的脏行，按画布坐标（`cy = 屏幕行 + o`）在池里找行哈希相等的整行段：长度 ≥ `min_rows`、同一条带内行号连续。
/// 返回 (条带 id, 条带起始行, 行数, 目标起始行)。只是候选：贴上去之后照常按像素验证。
#[allow(clippy::too_many_arguments)]
fn canvas_match(cv: &Canvas, pool: &Pool, hc: &[u64], dirty: &[bool], lo: usize, hi: usize, min_rows: usize, stat: &mut FrameStat) -> Vec<(u64, usize, usize, usize)> {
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
fn emit_segs(segs: &[(u64, usize, usize, usize)], pool: &mut Pool, ops: &mut Vec<u8>, own: &mut [u8], dirty: &mut [bool], from_pool: &mut Vec<Option<(u64, u32)>>, cur: &[u32], w: usize, h: usize, stat: &mut FrameStat) -> u32 {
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
const POOL_MIN_SEG: usize = 16;
/// 一个（条带, 偏移）至少有这么多非平凡行投票才考虑。
const POOL_MIN_VOTES: u32 = 12;

/// 几乎纯色的行：会匹配到任意位置，不拿来投票。
fn plain(row: &[u32]) -> bool {
    plain_n(row, 8)
}

/// 颜色变化少于 `n` 次。
fn plain_n(row: &[u32], n: usize) -> bool {
    row.windows(2).filter(|p| p[0] != p[1]).take(n).count() < n
}

/// 在池里找「当前画面残差行」的整行段：按（条带, 偏移）对非平凡脏行投票，取票多的几个，
/// 在每个里找连续的脏行且行哈希相等的最长段（≥ POOL_MIN_SEG），长的优先、互不重叠。返回 (id, 条带起始行, 行数, 目标起始行)。
/// 只是候选：贴上去之后的残差照常按像素验证。
fn pool_match(pool: &Pool, hc: &[u64], cur: &[u32], w: usize, h: usize, dirty: &[bool]) -> Vec<(u64, usize, usize, usize)> {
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

/// 无损字面量（zstd，不做变换 / 增量）：守卫补发用。
fn lit_lossless(ops: &mut Vec<u8>, rgb: &mut Vec<u8>, zs: &mut zstd::bulk::Compressor<'static>, cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4]) {
    fill_rgb(rgb, cur, w, [x, y, rw, rh]);
    let z = zs.compress(&rgb[..]).expect("zstd 压缩");
    ops.push(op::LIT);
    for v in [x, y, rw, rh, z.len() + 1] {
        put_varint(ops, v as u32);
    }
    ops.push(op::LIT_ZSTD);
    ops.extend_from_slice(&z);
}

/// 有损字面量（JPEG）。
fn lit_jpeg(ops: &mut Vec<u8>, rgb: &mut Vec<u8>, cur: &[u32], w: usize, [x, y, rw, rh]: [usize; 4], q: u8) {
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
