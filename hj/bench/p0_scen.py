#!/usr/bin/env python3
"""v3 P0 补测：wheel / canvas / fling / edge 的真机分析（只读 cmp_dev_run.py 采集目录，页面需 ?trace=1）。
drag3s 见 p0_dev.py。恒速窗口沿用 cmp_dev.windows：wheel/canvas = 连发 30×16 ms 去头 150 ms；fling = 抬手后 1 s（B 惯性）。
edge = 滚轮连发到顶 + 手指在边缘继续下拉 600 ms/停 300 ms/松手：报到边拉伸、松手回弹的轨迹，不是恒速段指标。
用法: p0_scen.py <标签=目录> … [--json out.json]   目录里放 <app>-<场景>-<n>/ 轮目录"""
import json, os, statistics, statistics as st, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cmp_dev as C

def first_change(rx, t_in, o0, thr=2):
    cs = [c for c in rx if c["paint"] > t_in]
    for i, c in enumerate(cs):
        d = c["o"] - o0
        if abs(d) >= thr and all((x["o"] - o0) * d > 0 and abs(x["o"] - o0) >= abs(d) for x in cs[i + 1:i + 6]): return c, d
    return None, 0

def uniform(rows, rx, segs):
    pairs = []; rev = 0
    for a, b in segs:
        cs = [c for c in rx if a <= c["paint"] <= b and c["fid"] in rows]; w = []
        for p, q in zip(cs, cs[1:]):
            if q["fid"] == p["fid"] + 1 and q["o"] != p["o"]: w.append((q["o"] - p["o"], rows[q["fid"]]["seq"] - rows[p["fid"]]["seq"]))
        if len(w) >= 3:
            sg = st.median(x for x, _ in w); rev += sum(1 for x, _ in w if x * sg < 0)   # 方向按各窗口自己的中位符号（fling 上下交替、canvas 两段反向）
        pairs += w
    if len(pairs) < 8: return None
    do = [abs(x) for x, _ in pairs]; m = sum(do) / len(do); den = sum((x - m) ** 2 for x in do)
    sd = {}
    for _, s in pairs: sd[s] = sd.get(s, 0) + 1
    return {"pairs": len(pairs), "seq1": sd.get(1, 0) / len(pairs), "seq2": sd.get(2, 0) / len(pairs), "seq3p": sum(v for k, v in sd.items() if k >= 3) / len(pairs),
            "step_med": st.median(do), "step_cv": st.pstdev(do) / m, "lag1": sum((a - m) * (b - m) for a, b in zip(do, do[1:])) / den if den else None, "reverse_steps": rev}

def one_motion(d, kind):
    s, rows, env = C.load(d); tr = s["report"]["trace"]; rx = tr["rx"]; ins = tr["in"]
    base, _, _ = C.analyze(d, kind); segs, _ = C.windows(kind, tr)
    o = {"kind": kind, "verify_bad": base["verify"][1] + base["verify"][2], "rates": base["rates"], "gt1.5T": base["gt1.5T"]["A_commit"], "gt2T": base["gt2T"]["A_commit"],
         "iv": base["intervals_ms"]["A_commit"], "stall": base["longest_stall_ms"]["A_commit"], "T": base["T_ms_raf_p50"], "enc": base["B_ms"]["enc_us"], "dec": base["A_ms"]["wasm_decode"], "uniform": uniform(rows, rx, segs)}
    tin = next(t for t, ph, _ in ins if ph in (0, 9))
    o0 = next((c["o"] for c in reversed(rx) if c["paint"] <= tin), 0); c, d_ = first_change(rx, tin, o0)
    o["first_change_ms"] = round(c["paint"] - tin, 1) if c else None
    if kind == "fling":   # 抬手后惯性：提交数、origin 走了多少、持续多久
        ups = [t for t, ph, _ in ins if ph == 2]; inert = []
        for u in ups:
            cs = [c for c in rx if u <= c["paint"] <= u + 1500]; ch = [c for c in cs if c["o"] != cs[0]["o"]]
            if len(cs) > 2: inert.append({"commits": len(cs), "origin_px": abs(cs[-1]["o"] - cs[0]["o"]), "dur_ms": round(max(c["paint"] for c in cs if c["o"] != cs[-1]["o"]) - u) if ch else 0})
        o["inertia"] = inert
    return o

def one_edge(d):
    s, rows, env = C.load(d); tr = s["report"]["trace"]; rx = tr["rx"]; ins = tr["in"]
    base, _, _ = C.analyze(d, "edge")
    w = [t for t, ph, _ in ins if ph == 9]; t0 = next(t for t, ph, _ in ins if ph == 0); t1 = next(t for t, ph, _ in ins if ph == 2 and t > t0)
    o = {"verify_bad": base["verify"][1] + base["verify"][2], "T": base["T_ms_raf_p50"]}
    def seg(a, b):
        cs = [c for c in rx if a <= c["paint"] <= b]; iv = [q["paint"] - p["paint"] for p, q in zip(cs, cs[1:])]
        ch = [(q["paint"], q["o"] - p["o"]) for p, q in zip(cs, cs[1:]) if q["o"] != p["o"]]
        flips = sum(1 for (_, x), (_, y) in zip(ch, ch[1:]) if x * y < 0)
        return {"commits": len(cs), "kb": round(sum(c["bytes"] for c in cs) / 1000, 1), "iv_p95": C.pct(iv, 0.95) if iv else None, "gt1.5T": round(sum(1 for x in iv if x > 1.5 * base["T_ms_raf_p50"]) / max(1, len(iv)), 3) if iv else None,
                "stall": round(max(iv), 1) if iv else None, "o_min": min((c["o"] for c in cs), default=None), "o_max": max((c["o"] for c in cs), default=None), "dir_flips": flips, "last_change_ms": round(ch[-1][0] - a) if ch else None, "max_step": max((abs(x) for _, x in ch), default=0)}
    o["reach_wheel"] = seg(w[0], w[-1]); o["bounce_after_wheel(1.5s)"] = seg(w[-1], w[-1] + 1500)
    o["pull_hold_move"] = seg(t0, t1 - 300); o["pull_hold(300ms)"] = seg(t1 - 300, t1); o["release_springback(1.5s)"] = seg(t1, t1 + 1500)
    pre = [c["o"] for c in rx if c["paint"] <= t0][-1:]; o["origin_at_pull_start"] = pre[0] if pre else None
    o["origin_final(+1.5s)"] = [c["o"] for c in rx if c["paint"] <= t1 + 1500][-1]
    return o

def mr(v, nd=1):
    v = [x for x in v if x is not None]
    return "—" if not v else f"{round(st.median(v), nd)} [{round(min(v), nd)}–{round(max(v), nd)}]"

def sf(f, o):
    try: return f(o)
    except (KeyError, TypeError, IndexError, ZeroDivisionError, statistics.StatisticsError): return None

def tbl(rows_, hd, names):
    return "\n".join([f"| 指标 | " + " | ".join(hd) + " |", "|---|" + "---:|" * len(hd)] + [f"| {n} | " + " | ".join(mr([sf(f, o) for o in os_], nd) for os_ in rows_) + " |" for n, f, nd in names])

def g(*ks):
    def f(o):
        try:
            for k in ks: o = o[k]
            return o
        except (KeyError, TypeError, IndexError): return None
    return f

if __name__ == "__main__":
    args = [a for a in sys.argv[1:] if "=" in a and not a.startswith("--")]; allr = {}; out = []
    for a in args:
        tag, d = a.split("=", 1)
        for r in sorted(os.listdir(d)):
            p = f"{d}/{r}"; k = r.rsplit("-", 2)[-2] if r.count("-") >= 2 else None
            if k in ("wheel", "canvas", "fling", "edge") and os.path.isfile(f"{p}/stats.json"):
                try: o = one_edge(p) if k == "edge" else one_motion(p, k)
                except Exception as e: print(f"剔除 {tag} {r}: {type(e).__name__} {e}", file=sys.stderr); continue
                o["_dir"] = r; allr.setdefault((tag, k), []).append(o)
    kinds = sorted({k for _, k in allr})
    for k in kinds:
        gs = [(t, v) for (t, kk), v in allr.items() if kk == k]; hd = [f"{t}（{len(v)} 轮）" for t, v in gs]; R = [v for _, v in gs]
        if k == "edge":
            nm = []
            for ph in ("reach_wheel", "bounce_after_wheel(1.5s)", "pull_hold_move", "pull_hold(300ms)", "release_springback(1.5s)"):
                nm += [(f"{ph}：提交数", g(ph, "commits"), 0), (f"{ph}：KB", g(ph, "kb"), 1), (f"{ph}：提交间隔 P95 ms", g(ph, "iv_p95"), 1), (f"{ph}：>1.5T 占比", g(ph, "gt1.5T"), 3), (f"{ph}：最长停顿 ms", g(ph, "stall"), 0),
                       (f"{ph}：origin 最小 px", g(ph, "o_min"), 0), (f"{ph}：origin 最大 px", g(ph, "o_max"), 0), (f"{ph}：方向翻转", g(ph, "dir_flips"), 0), (f"{ph}：最大单步 px", g(ph, "max_step"), 0), (f"{ph}：到最后一次变化 ms", g(ph, "last_change_ms"), 0)]
            nm += [("拉动起点 origin", g("origin_at_pull_start"), 0), ("松手 1.5 s 后 origin", g("origin_final(+1.5s)"), 0), ("0px 失败+丢失", g("verify_bad"), 0)]
            out += [f"### edge（到边回弹；origin 为 B COPY 推出的相对位置，px）", "", tbl(R, hd, nm), ""]
        else:
            nm = [("A 提交/s", g("rates", "A_commit_per_s"), 1), ("B 采集/s（seq 差）", g("rates", "B_capture_per_s(seq 差)"), 1), ("B 编码发出/s", g("rates", "B_encoded_per_s"), 1), ("T（rAF 中位 ms）", g("T"), 2),
                  ("提交间隔 P50 ms", g("iv", "p50"), 1), ("P95", g("iv", "p95"), 1), ("P99", g("iv", "p99"), 1), (">1.5T %", lambda o: 100 * o["gt1.5T"], 1), (">2T %", lambda o: 100 * o["gt2T"], 1), ("最长停顿 ms", g("stall"), 0),
                  ("首变 ms（首个输入→原点变化提交）", g("first_change_ms"), 1), ("seq 差=1 占比 %", lambda o: 100 * o["uniform"]["seq1"], 0), ("seq 差=2 占比 %", lambda o: 100 * o["uniform"]["seq2"], 0), ("seq 差≥3 占比 %", lambda o: 100 * o["uniform"]["seq3p"], 0),
                  ("原点步长中位 px", g("uniform", "step_med"), 1), ("步长 CV", g("uniform", "step_cv"), 3), ("步长 lag-1 自相关", g("uniform", "lag1"), 3), ("反向步", g("uniform", "reverse_steps"), 0), ("相邻提交对数", g("uniform", "pairs"), 0),
                  ("enc P95 ms", g("enc", "p95"), 1), ("A 解码 P95 ms", g("dec", "p95"), 1), ("0px 失败+丢失", g("verify_bad"), 0)]
            if k == "fling": nm += [("惯性 1.5 s 内提交数", lambda o: st.median(i["commits"] for i in o["inertia"]), 0), ("惯性 origin 位移 px", lambda o: st.median(i["origin_px"] for i in o["inertia"]), 0), ("惯性持续 ms（抬手→原点最后一次变化）", lambda o: st.median(i["dur_ms"] for i in o["inertia"]), 0)]
            out += [f"### {k}", "", tbl(R, hd, nm), ""]
    print("\n".join(out))
    if "--json" in sys.argv: json.dump({f"{t}/{k}": v for (t, k), v in allr.items()}, open(sys.argv[sys.argv.index("--json") + 1], "w"), ensure_ascii=False, indent=1)
