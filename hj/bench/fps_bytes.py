#!/usr/bin/env python3
"""90 fps 取帧的字节账：读两个 hj-bench --ledger 输出目录（B 帧率上限 60 / 90 的同场景 trace 重放），只看运动帧（fwd/back/turn），
按位移归一，并按字面量矩形类别拆字节。用法: fps_bytes.py <ledger60目录> <ledger90目录>"""
import csv, collections, sys
COLS = ["b_hdr17", "b_copy", "b_sprite_ref", "b_retain", "b_drop", "b_fill", "b_lit_hdr", "b_lit_zstd", "b_lit_xform", "b_lit_delta", "b_lit_jpeg", "b_guard"]
MOVE = ("fwd", "back", "turn")
def per_app(d):
    R = collections.defaultdict(collections.Counter)
    for r in csv.DictReader(open(f"{d}/frames.tsv"), delimiter="\t"):
        if r["phase"] not in MOVE: continue
        c = R[r["scene"].split("/")[0].split(".")[-1]]
        c["n"] += 1; c["bytes"] += int(r["bytes"]); c["absd"] += abs(int(r["d"])); c["copies"] += int(r["copies"]); c["resid_rows"] += int(r["resid_rows"]); c["t_total"] += int(r["t_total"])
        for k in COLS: c[k] += int(r[k])
    return R
def lit_classes(d, app):
    per = collections.defaultdict(lambda: [0, 0]); fr = set(); tot = 0
    for r in csv.DictReader(open(f"{d}/lits.tsv"), delimiter="\t"):
        if app not in r["scene"] or r["phase"] not in MOVE or r["guard"] == "1": continue
        w, h, b = int(r["w"]), int(r["h"]), int(r["bytes"]); fr.add((r["scene"], r["frame"])); tot += b
        k = "大矩形 w≥150,h≥15" if (w >= 150 and h >= 15) else ("宽条 h<15,w≥150" if w >= 150 else "窄 w<150")
        per[k][0] += 1; per[k][1] += b
    return per, len(fr), tot
a, b = sys.argv[1], sys.argv[2]; A, B = per_app(a), per_app(b)
print("| 页面 | 指标 | 上限 60 | 上限 90 | 变化 |\n|---|---|---:|---:|---:|")
for app in sorted(A):
    x, y = A[app], B[app]
    rows = [("运动帧数", x["n"], y["n"]), ("Σ|位移| px", x["absd"], y["absd"]), ("运动字节 KB", x["bytes"] / 1000, y["bytes"] / 1000), ("每千 px 位移字节 KB", x["bytes"] / x["absd"], y["bytes"] / y["absd"]),
            ("每帧字节 B", x["bytes"] / x["n"], y["bytes"] / y["n"]), ("平均 |位移|/帧 px", x["absd"] / x["n"], y["absd"] / y["n"]), ("COPY 段/帧", x["copies"] / x["n"], y["copies"] / y["n"]),
            ("残差行/帧", x["resid_rows"] / x["n"], y["resid_rows"] / y["n"]), ("编码 µs/帧（桌面）", x["t_total"] / x["n"], y["t_total"] / y["n"])]
    for nm, p, q in rows: print(f"| {app} | {nm} | {p:.1f} | {q:.1f} | {100 * (q / p - 1):+.0f}% |")
    for tag, c in (("60", x), ("90", y)):
        n = c["n"]; ops = c["b_copy"] + c["b_sprite_ref"] + c["b_retain"] + c["b_drop"] + c["b_fill"]; lit = c["b_lit_zstd"] + c["b_lit_xform"] + c["b_lit_delta"] + c["b_lit_jpeg"] + c["b_lit_hdr"]
        print(f"| {app} | 上限{tag}：字面量 / COPY+池+填充 / 守卫 占比 | {100 * lit / c['bytes']:.0f}% / {100 * ops / c['bytes']:.1f}% / {100 * c['b_guard'] / c['bytes']:.0f}% | | |")
print()
for app in ("settings",):
    for tag, d in (("60", a), ("90", b)):
        per, n, tot = lit_classes(d, app)
        print(f"{app} 上限{tag}：运动帧 {n}，字面量 {tot / n:.0f} B/帧；" + "；".join(f"{k} {v[0] / n:.2f} 个/帧 {v[1] / n:.0f} B/帧（{100 * v[1] / tot:.0f}%）" for k, v in sorted(per.items(), key=lambda kv: -kv[1][1])))
