#!/usr/bin/env python3
"""cmp 对照报告的柱状图：读 cmp_codecs 的 results.json + cands.json + zstd-levels.json，写 PNG。
用法: cmp_charts.py <报告目录>   （目录里要有 codec-results.json、cands.json、zstd-levels.json；图写到 <报告目录>/charts/）"""
import json, os, sys
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
plt.rcParams["font.sans-serif"] = ["Noto Sans CJK SC", "Noto Sans CJK HK", "WenQuanYi Zen Hei", "DejaVu Sans"]
plt.rcParams["axes.unicode_minus"] = False
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cmp_codecs as C

d = sys.argv[1]; out = f"{d}/charts"; os.makedirs(out, exist_ok=True)
res = json.load(open(f"{d}/codec-results.json"))
apps, base, groups = C.build_rows(res)
HJ, GREY, RED = "#1b9e77", "#9aa0a6", "#d95f02"

def short(label): return label.replace("（逐帧 0px）", "").replace("（4/16 条）", "")

# 1) 像素精确方案总字节（对数轴）
rows = sorted([r for r in groups["exact"] if r["total"]], key=lambda r: r["total"])
fig, ax = plt.subplots(figsize=(10, 0.42 * len(rows) + 1.2))
ys = range(len(rows))
ax.barh(list(ys), [r["total"] / 1e6 for r in rows], color=[HJ if r["cid"].startswith("hjvc") else GREY for r in rows])
for y, r in zip(ys, rows): ax.text(r["total"] / 1e6 * 1.05, y, f"{r['total'] / 1e6:.1f} MB  ({r['total'] / base['total']:.2f}×)", va="center", fontsize=8)
ax.set_yticks(list(ys)); ax.set_yticklabels([short(r["label"]) for r in rows], fontsize=8); ax.invert_yaxis()
ax.set_xscale("log"); ax.set_xlim(20, 2000); ax.set_xlabel("全语料总字节 MB（16 条 trace，5314 帧，对数轴；越短越省）")
ax.set_title("像素精确方案：总字节（绿 = 活镜）")
fig.tight_layout(); fig.savefig(f"{out}/bytes-exact.png", dpi=120); plt.close(fig)

# 2) 分应用对比
pick = ["hjvc-q0", "hjvc-q60", "x264rgb-medium", "av1-screen", "rect-zstd3"]
rmap = {r["cid"]: r for r in groups["exact"]}
fig, ax = plt.subplots(figsize=(10, 4.6)); w = 0.16
cols = [HJ, "#66c2a5", "#8da0cb", "#e78ac3", GREY]
for i, cid in enumerate(pick):
    r = rmap[cid]; ax.bar([k + (i - 2) * w for k in range(len(apps))], [r["per_app"][a] / 1e6 for a in apps], w, label=short(r["label"]), color=cols[i])
ax.set_xticks(range(len(apps))); ax.set_xticklabels(apps); ax.set_yscale("log"); ax.set_ylabel("MB（对数轴）"); ax.legend(fontsize=7, ncol=2); ax.set_title("分应用总字节（4 条场景合计）")
fig.tight_layout(); fig.savefig(f"{out}/bytes-by-app.png", dpi=120); plt.close(fig)

# 3) 有损 / 硬件视频：字节与 PSNR，对照活镜
rows = sorted(groups["lossy"], key=lambda r: r["total"])
fig, ax = plt.subplots(figsize=(9, 3.9))
ax.barh(range(len(rows)), [r["total"] / 1e6 for r in rows], color="#8da0cb")
for y, r in enumerate(rows): ax.text(r["total"] / 1e6 + 0.5, y, f"{r['total'] / 1e6:.1f} MB · PSNR {r['psnr']:.1f} dB", va="center", fontsize=8, bbox=dict(fc="white", ec="none", pad=1, alpha=.85))
for cid, c, lab in (("hjvc-q0", HJ, "活镜 Q0（无损）"), ("hjvc-q60", "#66c2a5", "活镜 Q60（含 Exact，像素精确）")):
    ax.axvline(rmap[cid]["total"] / 1e6, color=c, ls="--", label=f"{lab} {rmap[cid]['total'] / 1e6:.1f} MB")
ax.legend(fontsize=8, loc="lower right")
ax.set_yticks(range(len(rows))); ax.set_yticklabels([short(r["label"]) for r in rows], fontsize=8); ax.invert_yaxis(); ax.set_xlim(0, 62)
ax.set_xlabel("全语料总字节 MB（4:2:0 有损，非像素精确）"); ax.set_title("有损 / 硬件视频对照（虚线 = 活镜像素精确）")
fig.tight_layout(); fig.savefig(f"{out}/lossy.png", dpi=120); plt.close(fig)

# 4) 候选表示 + zstd 级别
c = json.load(open(f"{d}/cands.json"))["all"]; lv = json.load(open(f"{d}/zstd-levels.json"))
tot0 = lv["Q0"]["3"]["bytes"]
fig, (a1, a2) = plt.subplots(1, 2, figsize=(13, 4.6))
names = [x["name"].split("（")[0] for x in c["rep"][1:]] + ["上限：取最小", "IBC 上界（8×8）"]
vals = [x["saved"] / tot0 * 100 for x in c["rep"][1:]] + [c["oracle_saved"] / tot0 * 100, c["ibc"][4] / tot0 * 100]
a1.barh(range(len(vals)), vals, color=["#8da0cb"] * (len(vals) - 2) + [RED, "#e78ac3"])
for y, v in enumerate(vals): a1.text(v + 0.05, y, f"{v:.1f}%", va="center", fontsize=8)
a1.set_yticks(range(len(vals))); a1.set_yticklabels(names, fontsize=8); a1.invert_yaxis(); a1.set_xlabel("相对全无损总字节的净省 %（上界，不计选择器开销）"); a1.set_title("候选表示：每个矩形挑便宜的")
lvl = [3, 5, 7, 9, 12]
a2.plot(lvl, [(lv["Q0"][str(z)]["bytes"] / tot0 - 1) * 100 for z in lvl], "o-", color=HJ, label="Q0 总字节 Δ%")
a2.plot(lvl, [(lv["Q60"][str(z)]["bytes"] / lv["Q60"]["3"]["bytes"] - 1) * 100 for z in lvl], "s-", color="#66c2a5", label="Q60 总字节 Δ%")
a2.set_xlabel("zstd 级别（默认 3）"); a2.set_ylabel("字节 Δ%（负 = 省）"); a2.grid(alpha=.3)
a3 = a2.twinx(); a3.plot(lvl, [(lv["Q0"][str(z)]["enc_s_serial"] / lv["Q0"]["3"]["enc_s_serial"] - 1) * 100 for z in lvl], "^--", color=RED, label="Q0 编码 CPU Δ%（串行）"); a3.set_ylabel("编码 CPU Δ%", color=RED)
h1, l1 = a2.get_legend_handles_labels(); h2, l2 = a3.get_legend_handles_labels(); a2.legend(h1 + h2, l1 + l2, fontsize=8, loc="center left"); a2.set_title("同一批残差换 zstd 级别（端到端）")
fig.tight_layout(); fig.savefig(f"{out}/candidates.png", dpi=120); plt.close(fig)
print("ok", os.listdir(out))
