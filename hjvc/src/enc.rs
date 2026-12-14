//! Stream state, frame planning and command emission. Stages share the same reference model.
mod cache;
mod motion;
mod options;
mod recon;
mod residual;

use cache::{POOL_MIN_SEG, Canvas, Pool, Strip, canvas_match, emit_segs, pool_match, retain_rows};
use motion::{block_moves, edge_moves, find_motion, find_motion_cells, plain};
use residual::{image_like, lit_jpeg, lit_lossless, rects, split_uniform_rows};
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
    /// 距上一次滚动帧超过这么久（毫秒，由 `Hint::TimeMs` 给的时钟量）再开始滚动，才算「一次新的滚动」，登记滚动前的整屏。
    pub retain_gap_ms: u64,
    /// 整页换掉（本帧 ≥ 一半的行与上一帧不同、且不是滚动）时，上一页至少已经在屏幕上稳定显示这么久（毫秒，`Hint::TimeMs` 的时钟），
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
    /// 离线归因计数（cmp 基线）：只读，不参与任何决策、不进码流。
    pub probe: Probe,
}

/// 编码内部细分耗时（µs）与试压计数。`us_find/us_apply/us_pool/us_edge/us_block ⊂ us_motion`；
/// `us_rects/us_lossy/us_zstd/us_retain ⊂ us_resid`，`us_jpeg ⊂ us_lossy`；`us_tb`、`us_dl` ⊂ `us_zstd`（试压的额外部分，单列，不要再加进 `us_zstd`）。
#[derive(Default, Clone, Debug)]
pub struct Probe {
    pub guard_bytes: u32,
    pub us_pool: u32,
    pub us_edge: u32,
    pub us_block: u32,
    /// 认下位移之后：搬运映射、部分搬运行、重算脏行、写 COPY（`find` 之后到池查找之前）。
    pub us_apply: u32,
    /// 残差主路径「字面量编码」总耗时（含 xform 变换、DELTA 扫描、全部 zstd 压缩与试压）/ zstd 压缩次数。
    pub us_zstd: u32,
    pub zstd_n: u32,
    pub us_jpeg: u32,
    /// 残差内部：`rects` + 纯色行拆分 / 照片区分类（含 JPEG）/ 池登记（RETAIN/DROP）。
    pub us_rects: u32,
    pub us_lossy: u32,
    pub us_retain: u32,
    /// 逐格索引（贵）建了几次：整行票数不够才建。
    pub cell_tables: u32,
    /// 「像图片」矩形 xform / 普通 zstd 两种都压：次数、普通胜出次数、相对只用 xform 省的字节、普通那一遍的耗时。
    pub tb_n: u32,
    pub tb_plain_wins: u32,
    pub tb_saved: u32,
    pub us_tb: u32,
    /// DELTA：面积 ≥ 64 的字面量里零差分过半而真去压的次数 / 胜出次数 / 省的字节 / 扫描+压缩耗时；扫描了但零差分不足半数没压的次数。
    pub dl_n: u32,
    pub dl_wins: u32,
    pub dl_saved: u32,
    pub us_dl: u32,
    pub dl_skip: u32,
}

pub struct Encoded {
    /// Start a fresh reference chain.
    pub reset: bool,
    /// 帧操作流。全黑 RESET 时可以为空。
    pub ops: Vec<u8>,
    /// 这一帧画面的整帧哈希 `frame_hash`（A 端应用后 `Decoder::hash()` 应得到同一个值）。
    pub hash: u64,
    pub stat: FrameStat,
    /// 屏幕第 0 行对应的内容坐标。
    pub origin: i64,
    /// 内容空间代号，换页时递增。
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
    pub fn new(w: usize, h: usize, mut cfg: Config) -> Self {
        cfg.pool_bytes = cfg.pool_bytes.min(crate::dec::POOL_HARD_CAP);
        let zs = zstd::bulk::Compressor::new(cfg.zstd_level).expect("zstd");
        let mut e = Self { w, h, cfg, hist: VecDeque::new(), own: Vec::new(), rgb: Vec::new(), scratch: Vec::new(), zs, pool: Pool::default(), now_ms: 0, last_move_ms: None, since_ms: None, canvas: Canvas::default(), epoch: 0, pending_drops: Vec::new(), bounds: cell_bounds(w), moving: false, mirror: None, frame_jpeg: Vec::new(), refined: true };
        e.reset();
        e
    }

    /// A 丢了帧缓冲：镜像回到全黑，下一帧整屏重发。
    ///
    /// 内容坐标清零，递增 epoch 让解码端清除旧滚动带。
    pub(crate) fn reset(&mut self) {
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
    pub(crate) fn set_time(&mut self, ms: u64) {
        self.now_ms = ms;
    }

    pub fn pool_info(&self) -> (usize, usize) {
        (self.pool.strips.len(), self.pool.bytes)
    }

    /// 精灵池 + 滚动画布的详细现状。
    pub fn pool_stats(&self) -> PoolInfo {
        let ext = self.canvas.extent().map_or(0, |(a, b)| (b - a) as usize);
        PoolInfo { strips: self.pool.strips.len(), bytes: self.pool.bytes, limit: self.cfg.pool_bytes, spans: self.canvas.spans.len(), extent: ext, origin: self.canvas.o }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// A 要求重发整屏：把镜像里的当前画面当作新帧，对着全黑重新编码。调用方给这条消息打 RESET 标志，
    /// 全黑画面也返回带正确哈希的空 RESET 包。
    pub(crate) fn resync(&mut self) -> Encoded {
        let cur = self.hist.back().expect("历史非空").px.clone();
        self.reset();
        let mut packet = self.encode(cur).0.unwrap_or_else(|| Encoded {
            reset: true, epoch: self.epoch, origin: 0, ops: Vec::new(),
            hash: self.hist.back().unwrap().hash, stat: Default::default(),
        });
        packet.reset = true;
        packet
    }

    /// 编码一帧（`cur` 是 w×h 的 RGBA，alpha 必须已是 255）。A 的画面没有因它改变时返回 None。
    /// 第二个返回值是可以回收的缓冲。
    ///
    /// 全层打开时：操作流执行后 A 的画面 == cur（0px）。有层被关时：A 的画面 = 只执行开着的层的操作之后的结果，
    /// 镜像（历史环队尾）记的是这个真实结果，不是 cur；差异留在 `pending`，层重新打开后补齐。
    pub(crate) fn encode(&mut self, cur: Vec<u32>) -> (Option<Encoded>, Option<Vec<u32>>) {
        self.frame_jpeg.clear();
        let (e, rec) = self.encode_inner(cur);
        (e.map(|e| self.mirror_and_guard(e)), rec)
    }

    fn encode_inner(&mut self, cur: Vec<u32>) -> (Option<Encoded>, Option<Vec<u32>>) {
        let lossy_q = if self.cfg.jpeg_ok { self.cfg.lossy_q } else { 0 };
        let Self { w, h, cfg, hist, own, rgb, scratch, zs, pool, now_ms, last_move_ms, since_ms, canvas, epoch, pending_drops, bounds, moving, frame_jpeg, .. } = self;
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
                find_motion_cells(&prev_e.rows, &cur_rows, &prev_e.cells, &cur_cells, bounds, prev, &cur, w, h, &dirty, cfg.shift_rounds, cfg.min_votes, cfg.cell_min_seg, cfg.approx_milli, cfg.cell_vote && *moving, &mut stat.probe.cell_tables)
            } else {
                find_motion(&prev_e.rows, &cur_rows, &cur, w, h, &dirty, cfg.shift_rounds, cfg.min_votes, cfg.min_seg)
            };
            stat.us_find = t_find.elapsed().as_micros() as u32;
            let t_apply = std::time::Instant::now();
            if !found.is_empty() {
                let mut m = src.clone();
                // 每行被搬了哪些列格、从哪一行搬：整行都从同一个源行搬 → 只记 src 映射（不物化）；
                // 只搬了一部分列 / 来自不同源行的行：整行 = 上一帧同一行，再把搬来的列覆盖上去（`part`）
                let full_mask: u32 = (1u32 << (bounds.len() - 1)) - 1;
                // 逐行覆盖信息用按行号的稠密数组（h 个），不用 HashMap：行数上千时哈希和分配是主要成本（原生 1080×2640）
                let none = usize::MAX;
                let mut cov_src = vec![none; h]; // 该行搬自上一帧的哪一行（第一个覆盖它的矩形）
                let mut cov_mask = vec![0u32; h]; // 该行被搬来的列格并集
                let mut mixed = vec![false; h];
                for &(_, [sx, sy, dx, dy, cw, ch]) in &found {
                    let mask = (0..bounds.len() - 1).filter(|&c| bounds[c] >= dx && bounds[c + 1] <= dx + cw).fold(0u32, |m, c| m | 1 << c);
                    let _ = sx;
                    for r in 0..ch {
                        let row = dy + r;
                        if cov_src[row] == none {
                            cov_src[row] = sy + r;
                        }
                        if cov_src[row] != sy + r || (cw != w && mask == 0) {
                            mixed[row] = true;
                        }
                        cov_mask[row] |= mask;
                    }
                }
                // 整行搬 / 部分搬：同一行可能有的矩形走前者、有的走后者（跨源行混搬），逐 (矩形, 行) 判定
                let whole = |cw: usize, row: usize| cw == w || (!mixed[row] && cov_mask[row] == full_mask);
                let mut is_part = vec![false; h];
                for &(_, [_, _, _, dy, cw, ch]) in &found {
                    for row in dy..dy + ch {
                        if whole(cw, row) {
                            m[row] = cov_src[row];
                        } else {
                            is_part[row] = true;
                        }
                    }
                }
                // 部分搬运的行（整行 = 上一帧同一行，再把搬来的列覆盖上去）按行号升序一次建好 cp.px；它们不能再有整行映射。
                // 以前每个部分行单独 to_vec 进 HashMap 再整体 extend 一遍：同样的内容，多一次整屏级拷贝和上千次分配。
                let mut pos = vec![none; h];
                let mut cp = Patch::default();
                let n_part = is_part.iter().filter(|&&x| x).count();
                cp.px.reserve_exact(n_part * w);
                for r in (0..h).filter(|&r| is_part[r]) {
                    m[r] = r;
                    pos[r] = cp.idx.len();
                    cp.idx.insert(r, pos[r]);
                    cp.px.extend_from_slice(&prev[r * w..(r + 1) * w]);
                }
                for &(_, [sx, sy, dx, dy, cw, ch]) in &found {
                    for r in 0..ch {
                        let row = dy + r;
                        if is_part[row] && !whole(cw, row) {
                            cp.px[pos[row] * w + dx..][..cw].copy_from_slice(&prev[(sy + r) * w + sx..][..cw]);
                        }
                    }
                }
                // 只有 COPY 目标行的内容变了，其余行 src[r]==r，脏不脏同上一步
                let (mut d2, mut n2) = (dirty.clone(), nd);
                let mut touched = vec![false; h];
                for (_, c) in &found {
                    touched[c[3]..c[3] + c[5]].fill(true);
                }
                for r in (0..h).filter(|&r| touched[r]) {
                    let b = if pos[r] != none { &cp.px[pos[r] * w..(pos[r] + 1) * w] } else { &prev[m[r] * w..(m[r] + 1) * w] };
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
            stat.probe.us_apply = t_apply.elapsed().as_micros() as u32;
        }

        // 2b. 精灵池：残差行里能在池里找到的整行段，整段贴回（滚出去又滚回来的内容）。
        // 先按画布坐标（滚动中，露出的行落在哪个内容坐标是已知的，几行也能命中），再对剩下的脏行做行哈希投票
        let mut from_pool: Vec<Option<(u64, u32)>> = Vec::new();
        let t_pool = std::time::Instant::now();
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
        stat.probe.us_pool = t_pool.elapsed().as_micros() as u32;
        // 2c. 边缘带（滚动条滑块等）自己的竖直平移：滑块不跟内容走，行 COPY 之后它还是旧位置
        let mut patch = Patch::default();
        let t_edge = std::time::Instant::now();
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
        stat.probe.us_edge = t_edge.elapsed().as_micros() as u32;
        // 2d. 残差矩形的横向整体平移（跑马灯）：找 dx 让矩形里一段列 == 上一帧的列 - dx，用小矩形 COPY 搬
        let t_block = std::time::Instant::now();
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
        stat.probe.us_block = t_block.elapsed().as_micros() as u32;
        stat.us_motion = t_motion.elapsed().as_micros() as u32;
        let t_resid = std::time::Instant::now();


        // 3. 残差：脏矩形 → FILL / LIT(zstd)
        let t_rects = std::time::Instant::now();
        let rect_list = rects(&Base { patch: &patch, cpatch: &cpatch, prev, src: &src, pool: &pool.strips, from_pool: &from_pool, w }, &cur, w, h, &dirty);
        // 滚动条滑块之类：矩形里每一行都是单一颜色、颜色只变几次，拆成几条纯色矩形（FILL 十几字节，比 zstd 字面量省）
        let rect_list: Vec<[usize; 4]> = rect_list.into_iter().flat_map(|r| split_uniform_rows(&cur, w, r)).collect();
        let lit_base = Base { patch: &patch, cpatch: &cpatch, prev, src: &src, pool: &pool.strips, from_pool: &from_pool, w };
        stat.probe.us_rects = t_rects.elapsed().as_micros() as u32;
        // S2：照片区切出来发 JPEG，剩下的照旧
        let t_lossy = std::time::Instant::now();
        let rect_list = if lossy_q > 0 {
            let mut bl = crate::lossy::Blocks::new(&cur, w, h);
            let mut out = Vec::new();
            for r in rect_list {
                let ph = crate::lossy::photo_rects(&mut bl, r, cfg.lossy_min_blk);
                for p in &ph {
                    let before = ops.len();
                    let t_j = std::time::Instant::now();
                    lit_jpeg(&mut ops, rgb, &cur, w, *p, lossy_q);
                    stat.probe.us_jpeg += t_j.elapsed().as_micros() as u32;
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
        stat.probe.us_lossy = t_lossy.elapsed().as_micros() as u32;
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
                let pr = &mut stat.probe;
                let t_z = std::time::Instant::now();
                let mut z_calls = 1u32;
                let (codec_id, z): (u8, Vec<u8>) = if kind == layer::LIT_IMG && cfg.xform {
                    scratch.resize(rw * rh * 3, 0);
                    crate::xform::forward(rgb.as_slice(), &mut *scratch, rw, rh);
                    let zx = zs.compress(&*scratch).expect("zstd 压缩");
                    if cfg.lit_try_both {
                        // 「像图片」只是颜色数的启发式（渐变底上的抗锯齿文字也会中）：两种都压，取小的
                        let t_tb = std::time::Instant::now();
                        let zp = zs.compress(&*rgb).expect("zstd 压缩");
                        pr.us_tb += t_tb.elapsed().as_micros() as u32;
                        pr.tb_n += 1;
                        z_calls += 1;
                        if zp.len() < zx.len() {
                            pr.tb_plain_wins += 1;
                            pr.tb_saved += (zx.len() - zp.len()) as u32;
                            (op::LIT_ZSTD, zp)
                        } else {
                            (op::LIT_ZSTD_XFORM, zx)
                        }
                    } else {
                        (op::LIT_ZSTD_XFORM, zx)
                    }
                } else {
                    (op::LIT_ZSTD, zs.compress(&*rgb).expect("zstd 压缩"))
                };
                let (codec_id, z) = if cfg.delta_lit && rw * rh >= 64 {
                    let t_dl = std::time::Instant::now();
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
                    let out = if zeros * 2 >= rw * rh * 3 {
                        let zd = zs.compress(&*scratch).expect("zstd 压缩");
                        pr.dl_n += 1;
                        z_calls += 1;
                        if zd.len() < z.len() {
                            pr.dl_wins += 1;
                            pr.dl_saved += (z.len() - zd.len()) as u32;
                            (op::LIT_ZSTD_DELTA, zd)
                        } else {
                            (codec_id, z)
                        }
                    } else {
                        pr.dl_skip += 1;
                        (codec_id, z)
                    };
                    pr.us_dl += t_dl.elapsed().as_micros() as u32;
                    out
                } else {
                    (codec_id, z)
                };
                pr.zstd_n += z_calls;
                // us_zstd = 本矩形压缩段总耗时（含 delta 扫描与 xform 变换，是「字面量编码」整体）
                pr.us_zstd += t_z.elapsed().as_micros() as u32;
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
        let t_retain = std::time::Instant::now();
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
                    if let Some(id) = retain_rows(pool, prev_e, a, r - a, &mut ops, &mut stat, cfg.pool_bytes, w, false) {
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
            retain_rows(pool, prev_e, 0, h, &mut ops, &mut stat, cfg.pool_bytes, w, true);
        }
        stat.probe.us_retain = t_retain.elapsed().as_micros() as u32;
        stat.us_resid = t_resid.elapsed().as_micros() as u32;
        *moving = stat.copies > 0;
        let big = stat.copies > 0 || page_rows * 2 >= h;
        if big {
            *since_ms = Some(*now_ms);
        }
        commit(hist, cfg.hist, canvas.o, *epoch, cur, hash, cur_full, cur_rows, cur_cells, ops, stat)
    }

    // ───────────── 合成层调试 ─────────────

    /// 当前 A 屏上的画面、每像素归属与哈希。
    pub fn snapshot(&self) -> Snapshot {
        let e = self.hist.back().unwrap();
        Snapshot { w: self.w, h: self.h, px: e.px.clone(), own: self.own.clone(), hash: e.hash }
    }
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

#[allow(clippy::too_many_arguments)]
fn commit(hist: &mut VecDeque<Entry>, histn: usize, o: i64, epoch: u32, px: Vec<u32>, hash: u64, full: Vec<u64>, rows: Vec<u64>, cells: Vec<u64>, ops: Vec<u8>, stat: FrameStat) -> (Option<Encoded>, Option<Vec<u32>>) {
    hist.push_back(Entry { o, hash, px, full, rows, cells });
    let recycled = if hist.len() > histn.max(2) { hist.pop_front().map(|e| e.px) } else { None };
    (Some(Encoded { reset: false, ops, hash, stat, origin: o, epoch }), recycled)
}
