#!/usr/bin/env -S uv run --quiet --with numpy --with pillow --with zstandard
"""参考 codec 的评估台：逐帧断言 0px 往返、打印字节数、验证两次运行逐字节相同。

  ref/eval.py --selftest                       合成滚动场景（免真机、免语料，几秒）
  ref/eval.py ~/corpus/razr-20261117           真语料（meta.jsonl + <app>/NNNN.png，786 帧）
  选项: --apps 子串,子串  --max N（每 App 前 N 帧）  --clock 33|200（每帧模拟时钟 ms）
        --cold（每个 App 重置会话；默认池跨 App 保留）  --twice（再跑一遍比对流哈希）
        --opt k=v,k=v（覆盖 codec.PARAMS，例如 --opt pool_bytes=0,shift_rounds=0 做消融）
退出码非 0 = 有帧 0px 失败或两次运行不一致。"""
import argparse
import hashlib
import json
import os
import sys
import time
from collections import Counter

import numpy as np
from PIL import Image

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from codec import PARAMS, Decoder, Encoder


def parse_opt(s):
    out = {}
    for kv in filter(None, s.split(",")):
        k, v = kv.split("=")
        assert k in PARAMS, f"未知参数 {k}；可选 {list(PARAMS)}"
        out[k] = int(v)
    return out


def run(frames, w, h, opt, clock, verify=True):
    """frames: [(app, seq, kind, cur_array, png_bytes)]，按会话顺序。返回 (rows, stats, 流哈希)。"""
    enc = Encoder(w, h, **opt)
    dec = Decoder(w, h, hist_n=enc.o["hist_n"])
    sha, rows, t, t_enc = hashlib.sha256(), [], 0, 0.0
    for app, seq, kind, cur, png in frames:
        t += clock
        t0 = time.perf_counter()
        msg = enc.encode(cur, t)
        t_enc += time.perf_counter() - t0
        sha.update(len(msg).to_bytes(4, "little") + msg)
        if verify:
            dec.apply(msg)
            bad = int((dec.fb != cur).any(2).sum())
            if bad:
                raise SystemExit(f"✗ 0px 失败 {app} seq={seq}：{bad} 像素不同")
        rows.append((app, kind, len(msg), png if msg else 0))
    enc.stats["t_enc_ms"] = int(t_enc * 1000)
    return rows, enc.stats, sha.hexdigest()


def report(rows, st, sha, verified):
    n, tot = len(rows), sum(r[2] for r in rows)
    png = sum(r[3] for r in rows)
    print(f"帧 {n}，变化帧 {sum(1 for r in rows if r[2])}；{'全部 0px 往返通过' if verified else '（未验证）'}；编码耗时 {st['t_enc_ms']/1000:.1f}s（Python，仅供相对比较）")
    if any(r[3] for r in rows):
        print(f"{'App':34s} {'帧':>4s} {'字节KB':>9s} {"变化帧PNG KB":>9s} {'占比':>6s}")
        for app in dict.fromkeys(r[0] for r in rows):
            rr = [r for r in rows if r[0] == app]
            b, p = sum(r[2] for r in rr), sum(r[3] for r in rr)
            print(f"{app[-34:]:34s} {len(rr):4d} {b/1024:9.1f} {p/1024:9.1f} {b/max(p,1):6.1%}")
        print(f"{'合计':34s} {n:4d} {tot/1024:9.1f} {png/1024:9.1f} {tot/max(png,1):6.1%}")
    else:
        print(f"总字节 {tot/1024:.1f} KB")
    keys = ["frame_ref", "copy", "copy_rows", "sprite_ref", "sprite_rows", "retain", "drop", "fill", "lit", "lit_bytes", "lit_px"]
    print("操作统计:", {k: st[k] for k in keys})
    print("流 sha256:", sha[:16])


def load_corpus(root, apps, maxn):
    sel = [x for x in apps.split(",") if x]
    metas = [json.loads(l) for l in open(os.path.join(root, "meta.jsonl"))]
    metas = [m for m in metas if not sel or any(s in m["app"] for s in sel)]
    cnt, frames = Counter(), []
    for m in metas:
        cnt[m["app"]] += 1
        if cnt[m["app"]] > maxn:
            continue
        p = os.path.join(root, m["app"], "%04d.png" % m["seq"])
        a = np.array(Image.open(p).convert("RGB"))
        frames.append((m["app"], m["seq"], m["kind"], a, os.path.getsize(p)))
    return frames


def synth():
    """合成场景：固定顶栏 + 长内容滚动 + 右边缘滚动条（每帧变）+ 换页 + 回到原页 + 往回滚。360x800。"""
    W, H, HEAD = 360, 800, 60
    rng = np.random.default_rng(1)
    pal = rng.integers(0, 256, (12, 3), dtype=np.uint8)

    def page(n):
        idx = np.where(rng.random((n, W)) < 0.8, 0, rng.integers(1, 12, (n, W)))
        return pal[idx]
    A, B = page(3000), page(3000)
    head = np.tile(np.arange(W, dtype=np.uint8)[None, :, None], (HEAD, 1, 3))
    frames, t = [], 0

    def shot(content, o, kind, dt):
        f = np.empty((H, W, 3), np.uint8)
        f[:HEAD] = head
        f[HEAD:] = content[o:o + H - HEAD]
        y = HEAD + o * (H - HEAD) // len(content)
        f[HEAD:, W - 6:] = 40
        f[y:y + 30, W - 6:] = 220                     # 滚动条滑块，随位置移动
        frames.append(("synth", len(frames), kind, f, f.size))
        return dt
    shot(A, 0, "open", 0); shot(A, 0, "same", 0)
    for i in range(1, 13): shot(A, i * 37, "scroll-down", 0)
    shot(B, 0, "page-b", 0)                            # 换页
    shot(A, 12 * 37, "back-to-a", 0)                   # 回到 A 的原位置：FRAME_REF / 池
    for i in range(11, -1, -1): shot(A, i * 37, "scroll-up", 0)   # 往回滚：新露出的行来自池
    return frames, W, H


def selftest(clock):
    frames, W, H = synth()
    # 滚动期 clock=16ms；换页前后拉开 300ms，让 retain 的「稳定」条件成立
    def go(opt):
        return run([(a, s, k, c, p) for (a, s, k, c, p) in frames], W, H, opt, clock)
    rows, st, sha = go({})
    report(rows, st, sha, True)
    assert st["copy"] >= 10, "滚动没命中 COPY"
    assert st["frame_ref"] >= 1, "回到原页没命中 FRAME_REF"
    assert st["retain"] >= 1 and st["sprite_ref"] >= 1, "往回滚没命中条带池"
    base = sum(r[2] for r in go(dict(pool_bytes=0, shift_rounds=0))[0])
    full = sum(r[2] for r in rows)
    print(f"消融：关 COPY 与池 {base/1024:.1f} KB → 全开 {full/1024:.1f} KB")
    assert full < base * 0.5, "COPY + 池应当至少省一半字节"
    assert go({})[2] == sha, "两次运行不一致"
    print("selftest 通过")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("corpus", nargs="?"); ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--apps", default=""); ap.add_argument("--max", type=int, default=10**9)
    ap.add_argument("--clock", type=int, default=33); ap.add_argument("--opt", default="")
    ap.add_argument("--cold", action="store_true"); ap.add_argument("--twice", action="store_true")
    a = ap.parse_args()
    if a.selftest or not a.corpus:
        return selftest(16 if a.clock == 33 else a.clock)
    opt = parse_opt(a.opt)
    frames = load_corpus(os.path.expanduser(a.corpus), a.apps, a.max)
    h, w = frames[0][3].shape[:2]
    print(f"语料 {a.corpus}：{len(frames)} 帧 {w}x{h}，时钟 {a.clock}ms，参数 {opt or '默认'}")
    go = _cold if a.cold else run
    rows, st, sha = go(frames, w, h, opt, a.clock)
    report(rows, st, sha, True)
    if a.twice:
        sha2 = go(frames, w, h, opt, a.clock)[2]
        print("两次运行逐字节相同" if sha2 == sha else "✗ 两次运行不一致"); sys.exit(sha2 != sha)


def _cold(frames, w, h, opt, clock):
    # --cold：按 App 分段，每段新建编码器 / 解码器（池与历史清空）
    rows, st, sha = [], Counter(), hashlib.sha256()
    for app in dict.fromkeys(f[0] for f in frames):
        r, s, hx = run([f for f in frames if f[0] == app], w, h, opt, clock)
        rows += r; st.update(s); sha.update(hx.encode())
    return rows, st, sha.hexdigest()


if __name__ == "__main__":
    main()
