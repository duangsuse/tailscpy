"""活镜 codec 的 Python 参考实现（精简版，~300 行）。

用途：当「可读的规格」和「快速试想法的沙盒」。线格式与 Rust 的 `mm2/codec`（分支 mm2）的操作流一致，
但只实现主干，不求字节数追平 Rust（Rust 另有多位移、边缘带 COPY、滚动画布、图片变换、行哈希 / 帧哈希）。

模型：A 的画面永远是 B 某一帧的镜像。B 的 Encoder 持有镜像，只发「已验证等于 cur」的操作，
所以任何操作组合都不可能产出错像素；A 的 Decoder 只看字节流。

操作码（tag 1B，字段 varint；u64 = 8 字节小端）：
  1  FRAME_REF back                 整帧 = 历史里往回数第 back 帧（back>=2；1 是当前画面 = 没变，不发）
  2  COPY sx sy dx dy w h           从「上一帧」拷矩形（滚动 = 整行位移）
  3  SPRITE_REF id:u64 sy h dy      贴池里条带 id 的第 [sy, sy+h) 行到本帧第 dy 行起
  4  LIT x y w h len payload        字面量矩形；payload = 1B 编码器 id(1=zstd) + zstd(RGB 行优先)
  6  FILL x y w h rgb(3B)           纯色矩形
  11 RETAIN id:u64 y h              把上一帧第 [y, y+h) 行登记为条带 id（已有则不动）
  12 DROP id:u64                    删条带（池的淘汰由 B 决定并显式告知）
空操作流 = 画面没变，不发。

省略（Rust 有、这里没有）：帧头 fid/flags/epoch/origin 与 tile 地图、LIT 的 xform 变体(id=2)、多轮位移之外的边缘带 COPY。
时间：codec 不读墙钟，`encode(cur, t_ms)` 由调用方传入。
"""
import hashlib
import zlib
from collections import Counter, OrderedDict, deque

import numpy as np
import zstandard

FRAME_REF, COPY, SPRITE_REF, LIT, FILL, RETAIN, DROP = 1, 2, 3, 4, 6, 11, 12
LIT_ZSTD = 1

# 全部参数在这一张表里；改默认值要先有报表（goal-v2 §5.4）
PARAMS = dict(
    hist_n=4,             # 历史环长度（含当前画面）
    zstd_level=3,
    pool_bytes=64 << 20,  # 条带池上限（按 w*h*4 记，同 Rust）；0 = 关池
    retain_gap_ms=150,    # 距上一个滚动帧 >= 此值再出现 COPY，登记滚动前的整屏
    page_stable_ms=120,   # 整页被换掉且上一页已稳定 >= 此值，登记上一页
    shift_rounds=2,       # 位移投票轮数（0 = 关 COPY）
    min_votes=24,         # 位移最少票数
    min_run=16,           # COPY / SPRITE_REF 最短连续行数
    max_shift=1500,
    merge_gap=8,          # 残差：相隔不超过这么多行的脏行合并成一个矩形
)
MARGIN = 40  # 位移匹配只用中间带 [40, w-40)，让右边缘的滚动条 / 渐隐不破坏整行哈希


class DecodeError(Exception):
    pass


# ---------- 小工具 ----------
def varint(n):
    out = bytearray()
    while True:
        b, n = n & 0x7F, n >> 7
        out.append(b | 0x80 if n else b)
        if not n:
            return bytes(out)


class Rd:
    def __init__(self, b):
        self.b, self.p = b, 0

    def done(self):
        return self.p >= len(self.b)

    def byte(self):
        if self.p >= len(self.b):
            raise DecodeError("操作流被截断")
        self.p += 1
        return self.b[self.p - 1]

    def varint(self):
        n = s = 0
        while True:
            b = self.byte()
            n |= (b & 0x7F) << s
            s += 7
            if not b & 0x80:
                return n

    def bytes(self, n):
        if self.p + n > len(self.b):
            raise DecodeError("操作流被截断")
        self.p += n
        return self.b[self.p - n:self.p]

    def u64(self):
        return int.from_bytes(self.bytes(8), "little")


def band(w):
    return (MARGIN, w - MARGIN) if w > 2 * MARGIN + 64 else (0, w)


def crc_rows(a):
    """(h, ...) uint8 → 每行 crc32（只是索引键；命中后一律按像素验证，碰撞不会出错图）"""
    f = np.ascontiguousarray(a).reshape(a.shape[0], -1)
    return np.fromiter((zlib.crc32(f[i]) for i in range(f.shape[0])), np.uint32, f.shape[0])


def nontrivial(a):
    """每行至少 8 种颜色。纯色 / 近纯色行会匹配到任意位移，不许它们投票。"""
    p = (a[..., 0].astype(np.uint32) << 16) | (a[..., 1].astype(np.uint32) << 8) | a[..., 2]
    p.sort(axis=1)
    return 1 + (p[:, 1:] != p[:, :-1]).sum(1) >= 8


def segments(mask, min_len):
    """布尔行掩码 → [(起, 止)) 连续段，丢掉短于 min_len 的"""
    m = np.concatenate(([False], mask, [False]))
    d = np.flatnonzero(m[1:] != m[:-1])
    return [(int(a), int(b)) for a, b in zip(d[::2], d[1::2]) if b - a >= min_len]


def strip_id(a):
    return int.from_bytes(hashlib.blake2b(a.tobytes(), digest_size=8).digest(), "little")



# ---------- B 侧 ----------
class Encoder:
    def __init__(self, w, h, **opt):
        self.w, self.h = w, h
        self.o = dict(PARAMS, **opt)
        self.zc = zstandard.ZstdCompressor(level=self.o["zstd_level"])
        self.stats = Counter()
        self.reset()

    def reset(self):
        """会话重置（对应 Resync::Frame）：回到全黑，池清空。A 的 Decoder.reset() 必须同时做。"""
        self.hist = deque([np.zeros((self.h, self.w, 3), np.uint8)])
        self.pool = OrderedDict()   # id → (strip, 行哈希)；顺序 = LRU（队尾最新）
        self.rowidx = {}            # 行哈希 → [(id, 行号)]
        self.pool_used = 0
        self.t_change = self.t_scroll = float("-inf")

    # -- 池 --
    def _pool_add(self, sid, strip):
        hs = crc_rows(strip)
        self.pool[sid] = (strip, hs)
        self.pool_used += strip.shape[0] * self.w * 4
        for i, hv in enumerate(hs.tolist()):
            self.rowidx.setdefault(hv, []).append((sid, i))

    def _pool_del(self, sid):
        strip, hs = self.pool.pop(sid)
        self.pool_used -= strip.shape[0] * self.w * 4
        for i, hv in enumerate(hs.tolist()):
            lst = self.rowidx[hv]
            lst.remove((sid, i))
            if not lst:
                del self.rowidx[hv]

    # -- 主入口 --
    def encode(self, cur, t_ms=0):
        """cur: (h, w, 3) uint8。返回操作流（空 = 不用发）。"""
        o, st = self.o, self.stats
        assert cur.shape == (self.h, self.w, 3) and cur.dtype == np.uint8
        prev = self.hist[-1]
        if np.array_equal(cur, prev):
            return b""
        for back in range(2, len(self.hist) + 1):          # 1) 整帧回到历史里的某一帧
            if np.array_equal(self.hist[-back], cur):
                st["frame_ref"] += 1
                return self._done(cur, t_ms, bytes([FRAME_REF]) + varint(back))

        w, h = self.w, self.h
        lo, hi = band(w)
        ops, work = [], prev.copy()
        band_rows_changed = (prev[:, lo:hi] != cur[:, lo:hi]).any((1, 2)).mean()

        # 2) 整行位移 COPY：中间带行哈希投票 → 逐段像素验证 → 只在变好时采用
        n_copy = 0
        if o["shift_rounds"]:
            hp, hc, nt = crc_rows(prev[:, lo:hi]), crc_rows(cur[:, lo:hi]), nontrivial(cur[:, lo:hi])
            where = {}
            for r, hv in enumerate(hp.tolist()):
                where.setdefault(hv, []).append(r)
            for _ in range(o["shift_rounds"]):
                dirty = (work != cur).any((1, 2))
                votes = Counter()
                for r in np.flatnonzero(dirty & nt).tolist():
                    c = where.get(int(hc[r]), ())
                    if len(c) <= 8:
                        for r0 in c:
                            if r != r0 and abs(r - r0) <= o["max_shift"]:
                                votes[r - r0] += 1
                if not votes:
                    break
                s, v = votes.most_common(1)[0]
                if v < o["min_votes"]:
                    break
                src = np.arange(h) - s
                ok = (src >= 0) & (src < h)
                m = dirty & ok & (hp[np.clip(src, 0, h - 1)] == hc)
                got = False
                for a, b in segments(m, o["min_run"]):
                    if not np.array_equal(prev[a - s:b - s, lo:hi], cur[a:b, lo:hi]):
                        continue
                    before = int((work[a:b] != cur[a:b]).any(2).sum())
                    new = prev[a - s:b - s]
                    if int((new != cur[a:b]).any(2).sum()) >= before:   # 整行拷过来没变好（边缘差异更大）
                        continue
                    work[a:b] = new
                    ops.append(bytes([COPY]) + b"".join(varint(x) for x in (0, a - s, 0, a, w, b - a)))
                    n_copy += 1
                    st["copy"] += 1
                    st["copy_rows"] += b - a
                    got = True
                if not got:
                    break

        # 3) 条带池：滚动 / 换页前把上一屏登记下来；脏行按（条带, 偏移）投票，整段贴
        retain = False
        if o["pool_bytes"]:
            long_gap = t_ms - self.t_scroll >= o["retain_gap_ms"]
            stable = t_ms - self.t_change >= o["page_stable_ms"]
            retain = (n_copy and long_gap) or (not n_copy and band_rows_changed >= 0.5 and stable)
            if n_copy:
                self.t_scroll = t_ms
            if retain and (nontrivial(prev).mean() < 0.25 or strip_id(prev) in self.pool):
                retain = False   # 空屏不值得存；已在池里不重复登记
        if o["pool_bytes"] and self.pool:
            self._match_pool(cur, work, ops)

        # 4) 残差：脏行按行分组 → 矩形 → FILL / LIT
        dirty = (work != cur).any(2)
        for y0, y1 in self._row_groups(dirty.any(1)):
            cols = np.flatnonzero(dirty[y0:y1].any(0))
            x0, x1 = int(cols[0]), int(cols[-1]) + 1
            crop = cur[y0:y1, x0:x1]
            head = b"".join(varint(x) for x in (x0, y0, x1 - x0, y1 - y0))
            if (crop == crop[0, 0]).all():
                ops.append(bytes([FILL]) + head + crop[0, 0].tobytes())
                st["fill"] += 1
            else:
                pay = bytes([LIT_ZSTD]) + self.zc.compress(np.ascontiguousarray(crop).tobytes())
                ops.append(bytes([LIT]) + head + varint(len(pay)) + pay)
                st["lit"] += 1
                st["lit_bytes"] += len(pay)
                st["lit_px"] += (x1 - x0) * (y1 - y0)
            work[y0:y1, x0:x1] = crop
        assert np.array_equal(work, cur)                  # 构造保证；这是唯一的 0px 判官

        if retain:
            sid = strip_id(prev)
            ops.insert(0, bytes([RETAIN]) + sid.to_bytes(8, "little") + varint(0) + varint(h))
            self._pool_add(sid, prev.copy())
            st["retain"] += 1
            while self.pool_used > o["pool_bytes"] and len(self.pool) > 1:
                old = next(iter(self.pool))
                self._pool_del(old)
                ops.append(bytes([DROP]) + old.to_bytes(8, "little"))
                st["drop"] += 1
        return self._done(cur, t_ms, b"".join(ops))

    def _done(self, cur, t_ms, msg):
        self.hist.append(cur.copy())
        while len(self.hist) > self.o["hist_n"]:
            self.hist.popleft()
        self.t_change = t_ms
        self.stats["frames"] += 1
        self.stats["bytes"] += len(msg)
        return msg

    def _row_groups(self, rows):
        out, g = [], self.o["merge_gap"]
        for a, b in segments(rows, 1):
            if out and a - out[-1][1] <= g:
                out[-1] = (out[-1][0], b)
            else:
                out.append((a, b))
        return out

    def _match_pool(self, cur, work, ops):
        o, st = self.o, self.stats
        hc = crc_rows(cur)
        nt = nontrivial(cur)
        for _ in range(4):
            dirty = (work != cur).any((1, 2))
            votes = Counter()
            for r in np.flatnonzero(dirty & nt).tolist():
                c = self.rowidx.get(int(hc[r]), ())
                if len(c) <= 4:
                    for sid, i in c:
                        votes[(sid, i - r)] += 1
            if not votes:
                return
            (sid, d), v = votes.most_common(1)[0]
            if v < o["min_run"]:
                return
            strip, hs = self.pool[sid]
            rows = np.arange(self.h)
            ok = (rows + d >= 0) & (rows + d < strip.shape[0])
            m = dirty & ok & (hs[np.clip(rows + d, 0, strip.shape[0] - 1)] == hc)
            got = False
            for a, b in segments(m, o["min_run"]):
                if not np.array_equal(strip[a + d:b + d], cur[a:b]):
                    continue
                work[a:b] = strip[a + d:b + d]
                ops.append(bytes([SPRITE_REF]) + sid.to_bytes(8, "little") + varint(a + d) + varint(b - a) + varint(a))
                st["sprite_ref"] += 1
                st["sprite_rows"] += b - a
                self.pool.move_to_end(sid)
                got = True
            if not got:
                return


# ---------- A 侧 ----------
class Decoder:
    def __init__(self, w, h, hist_n=PARAMS["hist_n"]):
        self.w, self.h, self.hist_n = w, h, hist_n
        self.zd = zstandard.ZstdDecompressor()
        self.reset()

    def reset(self):
        self.hist = deque([np.zeros((self.h, self.w, 3), np.uint8)])
        self.pool = {}

    @property
    def fb(self):
        return self.hist[-1]

    def apply(self, buf):
        """执行一条操作流。出错抛 DecodeError，画面保持上一帧（调用方应请求 Resync）。"""
        if not buf:
            return
        w, h, prev, rd = self.w, self.h, self.hist[-1], Rd(buf)
        if buf[0] == FRAME_REF:
            rd.byte()
            back = rd.varint()
            if back < 2 or back > len(self.hist) or not rd.done():
                raise DecodeError(f"FRAME_REF 回溯 {back} 超出历史")
            return self._push(self.hist[-back].copy())
        cur, retained, dropped = prev.copy(), [], []
        while not rd.done():
            tag = rd.byte()
            if tag == COPY:
                sx, sy, dx, dy, cw, ch = (rd.varint() for _ in range(6))
                if max(sx, dx) + cw > w or max(sy, dy) + ch > h:
                    raise DecodeError("矩形越界")
                cur[dy:dy + ch, dx:dx + cw] = prev[sy:sy + ch, sx:sx + cw]
            elif tag == FILL:
                x, y, fw, fh = (rd.varint() for _ in range(4))
                c = rd.bytes(3)
                if x + fw > w or y + fh > h:
                    raise DecodeError("矩形越界")
                cur[y:y + fh, x:x + fw] = np.frombuffer(c, np.uint8)
            elif tag == LIT:
                x, y, lw, lh, n = (rd.varint() for _ in range(5))
                pay = rd.bytes(n)
                if x + lw > w or y + lh > h:
                    raise DecodeError("矩形越界")
                if not pay or pay[0] != LIT_ZSTD:
                    raise DecodeError("不支持的字面量编码")
                raw = self.zd.decompress(pay[1:], max_output_size=lw * lh * 3)
                if len(raw) != lw * lh * 3:
                    raise DecodeError("字面量长度不对")
                cur[y:y + lh, x:x + lw] = np.frombuffer(raw, np.uint8).reshape(lh, lw, 3)
            elif tag == SPRITE_REF:
                sid = rd.u64()
                sy, sh, dy = (rd.varint() for _ in range(3))
                strip = self.pool.get(sid)
                if strip is None or sy + sh > strip.shape[0]:
                    raise DecodeError(f"池里没有条带 {sid:016x}")
                if dy + sh > h:
                    raise DecodeError("矩形越界")
                cur[dy:dy + sh] = strip[sy:sy + sh]
            elif tag == RETAIN:
                sid = rd.u64()
                y, rh = rd.varint(), rd.varint()
                if rh == 0 or y + rh > h:
                    raise DecodeError("矩形越界")
                retained.append((sid, y, rh))
            elif tag == DROP:
                dropped.append(rd.u64())
            else:
                raise DecodeError(f"未知操作码 {tag}")
        for sid, y, rh in retained:             # RETAIN 读的是「上一帧」
            self.pool.setdefault(sid, prev[y:y + rh].copy())
        for sid in dropped:
            self.pool.pop(sid, None)
        self._push(cur)

    def _push(self, cur):
        self.hist.append(cur)
        while len(self.hist) > self.hist_n:
            self.hist.popleft()
