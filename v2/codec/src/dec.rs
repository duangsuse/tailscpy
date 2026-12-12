use std::collections::{HashMap, VecDeque};

use ruzstd::decoding::FrameDecoder;

use crate::BLACK;
use crate::ops::{DecodeError, Rd, op};

/// 池的硬上限（B 的池上限默认 64MB，留 1.5 倍余量）：超过就当失步，要求 Resync。
/// 手机上 WASM 内存要省着点：A 端 = 池 + 历史环(4 帧) + tile 地图，三块加起来别超过 ~150MB。
const POOL_HARD_CAP: usize = 96 << 20;

/// A 端：只看操作流，不看原画面。历史环的队尾就是当前画面。
///
/// 历史环规则（编码器镜像一致）：每个变化的帧先 push_back，再淘汰超出 `histn` 的最老一帧；
/// FRAME_REF 的回溯距离 b 取 2..=历史长度（b=1 是当前画面，等于「没变」，不会发）。
pub struct Decoder {
    w: usize,
    h: usize,
    histn: usize,
    hist: VecDeque<Vec<u32>>,
    spare: Option<Vec<u32>>,
    zs: FrameDecoder,
    rgb: Vec<u8>,
    /// 精灵池：id → 整行条带（`h` 行、每行 w 像素）。B 负责淘汰（DROP），这里只设硬上限防失控。
    pool: HashMap<u64, Vec<u32>>,
    pool_bytes: usize,
    /// 内容坐标：本帧屏幕第 0 行对应的内容行号。两端共享 → 滚动 = 原点变化。
    origin: i64,
    /// 内容空间代号：换页时 B 递增，A 据此清地图。
    epoch: u32,
    /// 上一帧的原点（COPY/RETAIN 读的是上一帧的画面）。
    prev_origin: i64,
    /// 历史帧各自的原点（FRAME_REF 要一起还原）。
    hist_o: VecDeque<i64>,
    /// 历史帧各自的内容空间代号（FRAME_REF 也要还原，否则会把两个坐标系的行混在一起）。
    hist_e: VecDeque<u32>,
    /// 内容空间的 tile 地图：内容行 → tile。长截图 = 把它拼起来。
    map: crate::tile::TileMap,
    /// 调试：记录每次 `apply` 执行的操作矩形（`ops_trace`）。
    trace: bool,
    ops: Vec<[u32; 5]>,
    /// 最近一次 `apply` 触及的外接矩形 [x0,y0,x1,y1)，没变化为 None。
    pub dirty: Option<[u32; 4]>,
    /// S4：滚动带（屏幕行 [lo, hi)）= 最近一个滚动帧里大块竖直 COPY 的源 ∪ 目标行。像素事实，不靠 A11y。换内容空间时清空。
    band: Option<(usize, usize)>,
    /// 本帧里见到的大块竖直 COPY 的行范围（帧结束时并入 band）。
    band_cur: Option<(usize, usize)>,
}

impl Decoder {
    /// `histn` 含当前画面。
    pub fn new(w: usize, h: usize, histn: usize) -> Self {
        let mut d = Self {
            w,
            h,
            histn: histn.max(2),
            hist: VecDeque::new(),
            spare: None,
            zs: FrameDecoder::new(),
            rgb: Vec::new(),
            pool: HashMap::new(),
            pool_bytes: 0,
            origin: 0,
            epoch: 0,
            prev_origin: 0,
            hist_o: VecDeque::new(),
            hist_e: VecDeque::new(),
            map: crate::tile::TileMap::new(w),
            trace: false,
            ops: Vec::new(),
            dirty: None,
            band: None,
            band_cur: None,
        };
        d.reset();
        d
    }

    /// 回到全黑（Resync::Frame 之后 B 也从全黑镜像重来）。
    pub fn reset(&mut self) {
        self.hist.clear();
        self.hist.push_back(vec![BLACK; self.w * self.h]);
        self.hist_o.clear();
        self.hist_o.push_back(0);
        self.hist_e.clear();
        self.hist_e.push_back(0);
        self.origin = 0;
        self.epoch = 0;
        self.prev_origin = 0;
        self.pool.clear();
        self.pool_bytes = 0;
        self.map = crate::tile::TileMap::new(self.w);
        self.dirty = Some([0, 0, self.w as u32, self.h as u32]);
    }

    /// 当前帧的内容原点（屏幕第 0 行 = 内容第 `origin` 行）。
    /// 编码器懒建镜像用：A 此刻的状态与真值逐位相同时，直接用编码器的历史帧（旧→新，带内容原点）与池建一个解码器。
    /// 内容代号统一记成 `epoch`（只影响 tile 地图这类调试状态，不影响像素）。
    pub fn from_state(w: usize, h: usize, histn: usize, hist: Vec<(Vec<u32>, i64)>, pool: Vec<(u64, Vec<u32>)>, epoch: u32) -> Self {
        let mut d = Self::new(w, h, histn);
        d.hist.clear();
        d.hist_o.clear();
        d.hist_e.clear();
        for (px, o) in hist {
            d.hist.push_back(px);
            d.hist_o.push_back(o);
            d.hist_e.push_back(epoch);
        }
        d.origin = *d.hist_o.back().unwrap();
        d.prev_origin = d.origin;
        d.epoch = epoch;
        for (id, px) in pool {
            d.pool_bytes += px.len() * 4;
            d.pool.insert(id, px);
        }
        d.dirty = None;
        d
    }

    /// S4：最近的滚动带（屏幕行 [lo, hi)）。
    pub fn band(&self) -> Option<(usize, usize)> {
        self.band
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// S4 重投影（只是显示层）：把滚动带按 `d` 行平移后的画面写进 `out`——带内第 y 行显示内容行 `origin + d + y`，
    /// 取当前画面带内第 y + d 行；带外照抄。取不到的行（滚动前沿）填 `ph`。返回占位行数。
    pub fn render_shift(&self, d: i64, out: &mut Vec<u32>, ph: u32) -> usize {
        render_shift(self.fb(), self.w, self.h, self.band, d, out, ph)
    }

    pub fn origin(&self) -> i64 {
        self.origin
    }

    /// 内容空间的 tile 地图（长截图 = 把它拼起来）。
    pub fn tile_map(&self) -> &crate::tile::TileMap {
        &self.map
    }

    /// 长截图：把内容空间拼成一张图（RGBA，每行 w 像素），返回 (像素, 起始内容行, 结束内容行)。
    ///
    /// **当前视口的那一段以实时画面为准**（地图里可能有空洞或旧值），
    /// 滚出去的历史才用 tile 地图补 —— 这样"导出 tile 地图状态"不会因为某段没记住而失真。
    pub fn long_shot(&self) -> Option<(Vec<u32>, i64, i64)> {
        // 范围 = 地图的历史 ∪ 当前视口（视口即使不在地图里也要占位，否则画面顶部会被裁掉）
        let viewport = (self.origin, self.origin + self.h as i64 - 1);
        let (mut px, lo, hi) = self.map.compose(&self.pool, BLACK, Some(viewport))?;
        let w = self.w;
        // 长截图的行数是内容空间的长度（可能远大于视口），不能用视口高度当上界 ——
        // 否则滚得久了视口那几行会被跳过，长截图底部就不是实时画面了。
        let rows = px.len() / w;
        let fb = self.fb();
        for s in 0..self.h {
            let content = self.origin + s as i64;
            let i = content - lo;
            if i < 0 || i as usize >= rows {
                continue;
            }
            let i = i as usize;
            px[i * w..(i + 1) * w].copy_from_slice(&fb[s * w..(s + 1) * w]);
        }
        Some((px, lo, hi))
    }

    /// 长截图里"没记住"的行数（地图里的洞 → 图里的黑带）。
    /// 视口那几行永远有值（来自实时画面），不算洞。
    pub fn long_shot_gap(&self) -> usize {
        let viewport = (self.origin, self.origin + self.h as i64 - 1);
        let Some((_, lo, hi)) = self.map.compose(&self.pool, BLACK, Some(viewport)) else { return 0 };
        (lo..=hi)
            .filter(|&r| self.map.get(r).is_none() && !(r >= viewport.0 && r <= viewport.1))
            .count()
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    pub fn fb(&self) -> &[u32] {
        self.hist.back().unwrap()
    }

    /// 当前帧缓冲的整帧哈希（B 的镜像哈希是同一个定义，`Up::Verify` 用它对照）。
    pub fn hash(&self) -> u64 {
        crate::hash::frame_hash(self.fb(), self.w)
    }

    /// 开/关操作矩形记录（调试线框用，关着时没有开销）。
    pub fn set_trace(&mut self, on: bool) {
        self.trace = on;
        self.ops.clear();
    }

    /// 最近一次 `apply` 的操作矩形 `[层, x, y, w, h]`（层号同 `layer::*`；A 端分不出 literal-ui/image，LIT 一律记 3）。
    pub fn ops_trace(&self) -> &[[u32; 5]] {
        &self.ops
    }

    fn note(&mut self, layer: u8, x: usize, y: usize, w: usize, h: usize) {
        self.touch(x, y, w, h);
        if self.trace {
            self.ops.push([layer as u32, x as u32, y as u32, w as u32, h as u32]);
        }
    }

    fn touch(&mut self, x: usize, y: usize, w: usize, h: usize) {
        let (x1, y1) = ((x + w) as u32, (y + h) as u32);
        self.dirty = Some(match self.dirty {
            None => [x as u32, y as u32, x1, y1],
            Some([a, b, c, d]) => [a.min(x as u32), b.min(y as u32), c.max(x1), d.max(y1)],
        });
    }

    fn push(&mut self, cur: Vec<u32>, o: i64, e: u32) {
        self.hist.push_back(cur);
        self.hist_o.push_back(o);
        self.hist_e.push_back(e);
        if self.hist.len() > self.histn {
            self.spare = self.hist.pop_front();
            self.hist_o.pop_front();
            self.hist_e.pop_front();
        }
    }

    /// 执行一条帧消息的操作流（沿用当前原点与内容空间代号）。空 = 画面没变。
    /// 出错时画面保持上一帧，但 B 以为已经变了——调用方应请求 Resync。
    pub fn apply(&mut self, ops: &[u8]) -> Result<(), DecodeError> {
        let (o, e) = (self.origin, self.epoch);
        self.apply_at(e, o, ops)
    }

    /// 执行一条帧消息：带**内容空间代号**与**内容原点**（本帧屏幕第 0 行对应的内容行）。
    /// 原点变了 = 视口在内容空间里移动了（滚动）；tile 本身不动。
    /// 代号变了 = B 换页了（坐标系重来）→ 清掉自己的地图，别把两个坐标系的行混在一起。
    pub fn apply_at(&mut self, epoch: u32, origin: i64, ops: &[u8]) -> Result<(), DecodeError> {
        self.apply_inner(epoch, origin, ops, None)
    }

    fn apply_inner(&mut self, epoch: u32, origin: i64, ops: &[u8], truth: Option<&[u32]>) -> Result<(), DecodeError> {
        if epoch != self.epoch {
            self.epoch = epoch;
            self.band = None;
            self.map = crate::tile::TileMap::new(self.w);
            self.origin = origin;
        }
        self.dirty = None;
        self.ops.clear();
        if ops.is_empty() {
            self.origin = origin;
            return Ok(());
        }
        let (w, h) = (self.w, self.h);
        let mut rd = Rd::new(ops);
        let mut cur = self.spare.take().unwrap_or_else(|| vec![0; w * h]);
        if ops[0] == op::FRAME_REF {
            rd.byte()?;
            let back = rd.varint()? as usize;
            if back < 2 || back > self.hist.len() || !rd.done() {
                self.spare = Some(cur);
                return Err(DecodeError::BadRef(back as u32));
            }
            cur.copy_from_slice(&self.hist[self.hist.len() - back]);
            // 整帧引用要把那一帧的原点与内容空间代号一起还原（内容坐标是帧的一部分）
            let o = self.hist_o[self.hist_o.len() - back];
            let e = self.hist_e[self.hist_e.len() - back];
            if e != self.epoch {
                // 引用的是换页之前的画面 → 坐标系不同，地图要清
                self.epoch = e;
                self.map = crate::tile::TileMap::new(self.w);
            }
            self.origin = o;
            self.push(cur, o, e);
            self.note(crate::layer::HIST, 0, 0, w, h);
            return Ok(());
        }
        cur.copy_from_slice(self.hist.back().unwrap());
        self.prev_origin = self.origin;
        self.origin = origin;
        self.band_cur = None;
        match self.run(&mut rd, &mut cur, truth) {
            Ok(()) => {
                if let Some(b) = self.band_cur.take() {
                    self.band = Some(b);
                }
                self.push(cur, origin, epoch);
                Ok(())
            }
            Err(e) => {
                self.spare = Some(cur);
                self.dirty = None;
                Err(e)
            }
        }
    }

    /// 编码器镜像：同 `apply_at`，但非增量无损字面量直接取 `truth` 的像素（它们解出来必然等于真值）。
    pub fn apply_mirror(&mut self, epoch: u32, origin: i64, ops: &[u8], truth: &[u32]) -> Result<(), DecodeError> {
        self.apply_inner(epoch, origin, ops, Some(truth))
    }

    /// 在当前画面（历史环队尾）上原地追加执行一段操作（只允许 FILL / LIT 这类不读上一帧的操作）。
    /// 编码器的镜像用：守卫补发的字面量接在本帧操作流后面，A 是一次执行完的，结果相同。
    pub fn patch_top(&mut self, ops: &[u8]) -> Result<(), DecodeError> {
        let mut cur = self.hist.pop_back().unwrap();
        let mut rd = Rd::new(ops);
        let r = self.run(&mut rd, &mut cur, None);
        self.hist.push_back(cur);
        r
    }

    fn run(&mut self, rd: &mut Rd<'_>, cur: &mut [u32], truth: Option<&[u32]>) -> Result<(), DecodeError> {
        let (w, h) = (self.w, self.h);
        while !rd.done() {
            match rd.byte()? {
                op::COPY => {
                    let mut v = [0usize; 6];
                    for x in &mut v {
                        *x = rd.varint()? as usize;
                    }
                    let [sx, sy, dx, dy, cw, ch] = v;
                    if sx.saturating_add(cw) > w || dx.saturating_add(cw) > w || sy.saturating_add(ch) > h || dy.saturating_add(ch) > h {
                        return Err(DecodeError::Bounds);
                    }
                    if sy != dy && cw * 2 >= w {
                        let (a, b) = (sy.min(dy), (sy + ch).max(dy + ch));
                        self.band_cur = Some(match self.band_cur {
                            None => (a, b),
                            Some((x, y)) => (x.min(a), y.max(b)),
                        });
                    }
                    let prev = self.hist.back().unwrap();
                    for r in 0..ch {
                        cur[(dy + r) * w + dx..][..cw].copy_from_slice(&prev[(sy + r) * w + sx..][..cw]);
                        // 内容坐标：源行（上一帧）与目标行（本帧）应当是同一段内容 —— 滚动就是这样。
                        // 对不上说明内容变了（或这块还没进过地图）→ 整行快照。
                        let src_c = self.prev_origin + sy as i64 + r as i64;
                        let dst_c = self.origin + dy as i64 + r as i64;
                        if src_c != dst_c || self.map.get(dst_c).is_none() {
                            let row: Vec<u32> = cur[(dy + r) * w..(dy + r + 1) * w].to_vec();
                            self.map.set_literal(dst_c, &row, self.origin);
                        }
                    }
                    self.note(crate::layer::COPY, dx, dy, cw, ch);
                }
                op::FILL => {
                    let mut v = [0usize; 4];
                    for x in &mut v {
                        *x = rd.varint()? as usize;
                    }
                    let [x, y, fw, fh] = v;
                    let c = rd.bytes(3)?;
                    if x.saturating_add(fw) > w || y.saturating_add(fh) > h {
                        return Err(DecodeError::Bounds);
                    }
                    let p = crate::pix(c[0], c[1], c[2]);
                    for r in 0..fh {
                        cur[(y + r) * w + x..][..fw].fill(p);
                        let row: Vec<u32> = cur[(y + r) * w..(y + r + 1) * w].to_vec();
                        self.map.set_literal(self.origin + y as i64 + r as i64, &row, self.origin);
                    }
                    self.note(crate::layer::FILL, x, y, fw, fh);
                }
                op::LIT => {
                    let mut v = [0usize; 5];
                    for x in &mut v {
                        *x = rd.varint()? as usize;
                    }
                    let [x, y, lw, lh, len] = v;
                    let payload = rd.bytes(len)?;
                    if x.saturating_add(lw) > w || y.saturating_add(lh) > h {
                        return Err(DecodeError::Bounds);
                    }
                    if payload.first() == Some(&op::LIT_JPEG) {
                        let px = crate::jpeg::decode(&payload[1..], lw, lh)?;
                        for r in 0..lh {
                            cur[(y + r) * w + x..][..lw].copy_from_slice(&px[r * lw..(r + 1) * lw]);
                            let row: Vec<u32> = cur[(y + r) * w..(y + r + 1) * w].to_vec();
                            self.map.set_literal(self.origin + y as i64 + r as i64, &row, self.origin);
                        }
                        self.note(crate::layer::LOSSY, x, y, lw, lh);
                        continue;
                    }
                    if let (Some(t), Some(&op::LIT_ZSTD | &op::LIT_ZSTD_XFORM)) = (truth, payload.first()) {
                        for r in 0..lh {
                            cur[(y + r) * w + x..][..lw].copy_from_slice(&t[(y + r) * w + x..][..lw]);
                            let row: Vec<u32> = cur[(y + r) * w..(y + r + 1) * w].to_vec();
                            self.map.set_literal(self.origin + y as i64 + r as i64, &row, self.origin);
                        }
                        self.note(crate::layer::LIT_UI, x, y, lw, lh);
                        continue;
                    }
                    match payload.first() {
                        Some(&op::LIT_ZSTD) => {}
                        Some(&op::LIT_ZSTD_XFORM) | Some(&op::LIT_ZSTD_DELTA) => {}
                        Some(&c) => return Err(DecodeError::Lit(format!("不支持的字面量编码 {c}"))),
                        None => return Err(DecodeError::Truncated),
                    }
                    let n = lw * lh * 3;
                    self.rgb.resize(n, 0);
                    let got = self.zs.decode_all(&payload[1..], &mut self.rgb).map_err(|e| DecodeError::Lit(format!("zstd: {e}")))?;
                    if got != n {
                        return Err(DecodeError::Lit(format!("解压得 {got} 字节，期望 {n}")));
                    }
                    if payload[0] == op::LIT_ZSTD_XFORM {
                        crate::xform::inverse(&mut self.rgb, lw, lh);
                    }
                    let delta = payload[0] == op::LIT_ZSTD_DELTA;
                    for r in 0..lh {
                        let src = &self.rgb[r * lw * 3..(r + 1) * lw * 3];
                        for (d, s) in cur[(y + r) * w + x..][..lw].iter_mut().zip(src.chunks_exact(3)) {
                            *d = if delta {
                                let [r0, g0, b0] = crate::rgb_of(*d);
                                crate::pix(r0.wrapping_add(s[0]), g0.wrapping_add(s[1]), b0.wrapping_add(s[2]))
                            } else {
                                crate::pix(s[0], s[1], s[2])
                            };
                        }
                        let row: Vec<u32> = cur[(y + r) * w..(y + r + 1) * w].to_vec();
                        self.map.set_literal(self.origin + y as i64 + r as i64, &row, self.origin);
                    }
                    self.note(crate::layer::LIT_UI, x, y, lw, lh);
                }
                op::SPRITE_REF => {
                    let id = rd.u64()?;
                    let mut v = [0usize; 3];
                    for x in &mut v {
                        *x = rd.varint()? as usize;
                    }
                    let [sy, sh, dy] = v;
                    let strip = self.pool.get(&id).ok_or(DecodeError::NoSprite(id))?;
                    if sy.saturating_add(sh) > strip.len() / w {
                        return Err(DecodeError::NoSprite(id));
                    }
                    if dy.saturating_add(sh) > h {
                        return Err(DecodeError::Bounds);
                    }
                    cur[dy * w..(dy + sh) * w].copy_from_slice(&strip[sy * w..(sy + sh) * w]);
                    for r in 0..sh {
                        self.map.set_strip(self.origin + dy as i64 + r as i64, id, (sy + r) as u32);
                    }
                    self.note(crate::layer::POOL, 0, dy, w, sh);
                }
                op::RETAIN => {
                    let id = rd.u64()?;
                    let (y, rh) = (rd.varint()? as usize, rd.varint()? as usize);
                    if y.saturating_add(rh) > h || rh == 0 {
                        return Err(DecodeError::Bounds);
                    }
                    if !self.pool.contains_key(&id) {
                        if self.pool_bytes + rh * w * 4 > POOL_HARD_CAP {
                            return Err(DecodeError::Bounds);
                        }
                        let prev = self.hist.back().unwrap();
                        self.pool.insert(id, prev[y * w..(y + rh) * w].to_vec());
                        self.pool_bytes += rh * w * 4;
                    }
                    // 登记的是「上一帧」的行 → 内容坐标按上一帧的原点算
                    for i in 0..rh {
                        self.map.set_strip(self.prev_origin + y as i64 + i as i64, id, i as u32);
                    }
                }
                op::DROP => {
                    let id = rd.u64()?;
                    if let Some(s) = self.pool.remove(&id) {
                        self.pool_bytes -= s.len() * 4;
                    }
                    self.map.drop_strip(id);
                }
                t => return Err(DecodeError::BadTag(t)),
            }
        }
        Ok(())
    }
}

/// 见 `Decoder::render_shift`（快照版：评测拿旧帧的画面与滚动带算）。
pub fn render_shift(fb: &[u32], w: usize, h: usize, band: Option<(usize, usize)>, d: i64, out: &mut Vec<u32>, ph: u32) -> usize {
    out.clear();
    out.extend_from_slice(fb);
    let Some((lo, hi)) = band else { return 0 };
    let mut miss = 0;
    for y in lo..hi.min(h) {
        let src = y as i64 + d;
        let row = &mut out[y * w..(y + 1) * w];
        if src >= lo as i64 && src < hi as i64 {
            let s = src as usize;
            row.copy_from_slice(&fb[s * w..(s + 1) * w]);
        } else {
            row.fill(ph);
            miss += 1;
        }
    }
    miss
}
