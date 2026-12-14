#!/usr/bin/env python3
"""cmp 真机分析：读 bench 之外的真机采集目录（每轮 stats.json / frames.json / env.json），按 goal-cmp §2.3–2.4 出表。
采集：`HJ_URL_EXTRA=&trace=1` + e2e/run.py（viewer 的 ?trace=1 记逐帧 收到 / 解码 / 提交 / rAF / 输入；B 的 /frames 带采集序号、分段耗时）。
跨端只比间隔、不比绝对时钟：A = 页面 performance.now()（毫秒），B = B 的单调时钟（µs）。
用法: cmp_dev.py <采集目录> [--out report.md]"""
import bisect, json, os, sys, statistics as st

def pct(v, p):
    if not v: return None
    s = sorted(v); return s[min(len(s) - 1, max(0, int(-(-p * len(s) // 1)) - 1))]

def dist(v, ps=(0.5, 0.9, 0.95, 0.99)):
    return {f"p{int(p*100)}": (round(pct(v, p), 2) if v else None) for p in ps} | {"max": round(max(v), 2) if v else None, "n": len(v)}

def load(d):
    s = json.load(open(f"{d}/stats.json")); f = json.load(open(f"{d}/frames.json")); e = json.load(open(f"{d}/env.json"))
    col = {c: i for i, c in enumerate(f["cols"])}
    rows = {r[col["fid"]]: {c: r[i] for c, i in col.items()} for r in f["rows"]}
    return s, rows, e

def windows(kind, tr):
    """恒速窗口（A 端 performance.now 毫秒）。drag3s：三角波 750 ms 一段，每段去掉换向后 150 ms；wheel：连发 30×16 ms，去掉头 150 ms。"""
    ins = tr["in"]
    if kind == "drag3s":
        t0 = next(t for t, ph, _ in ins if ph == 0); t1 = next(t for t, ph, _ in ins if ph == 2 and t > t0)
        return [(t0 + 750 * k + 150, min(t0 + 750 * (k + 1), t1)) for k in range(4)], (t0, t1)
    if kind in ("wheel", "canvas"):
        w = [t for t, ph, _ in ins if ph == 9]; segs = []; cur = []
        for t in w:
            if cur and t - cur[-1] > 400: segs.append(cur); cur = []
            cur.append(t)
        if cur: segs.append(cur)
        return [(s[0] + 150, s[-1]) for s in segs], (w[0], w[-1]) if w else (0, 0)
    if kind == "fling":   # 抬手后的惯性段 1 s（拖动 64 ms 的快速甩动由 B 的惯性接管）
        ups = [t for t, ph, _ in ins if ph == 2]
        return [(t, t + 1000) for t in ups], (ups[0] if ups else 0, ups[-1] + 1000 if ups else 0)
    return [], (0, 0)

def analyze(d, kind):
    s, rows, env = load(d); r = s["report"]; tr = r["trace"]
    rx = tr["rx"]; raf = tr["raf"]
    out = {"dir": os.path.basename(d), "verify": [s["verify_ok"], s["verify_bad"], s["verify_lost"]], "session": {k: s[k] for k in ("frames", "cap_frames", "slot_skip", "bp_wait_ms")}, "env": env["pre"] | {"post_temp": env["post"]["temp"]}}
    rafd = [b - a for a, b in zip(raf, raf[1:]) if b - a < 200]
    T = float(os.environ["P0_T"]) if os.environ.get("P0_T") else (pct(rafd, 0.5) or 16.67); out["T_ms_raf_p50"] = round(T, 2); out["raf_gaps_gt_1.5T"] = round(sum(1 for x in rafd if x > 1.5 * T) / max(1, len(rafd)), 4)
    segs, (w0, w1) = windows(kind, tr)
    out["steps"] = [{"name": x["name"], "lat_ms": x.get("lat_ms"), "frames": x.get("frames"), "kb": x.get("kbytes")} for x in r["steps"]]
    if not segs: return out, rows, rx
    inw = [c for c in rx if any(a <= c["paint"] <= b for a, b in segs)]
    tot = sum(b - a for a, b in segs) / 1000.0
    out["const_window_s"] = round(tot, 2); out["rates"] = {}
    # 速率：A 端提交 / B 端发送 / B 端编码 / Kotlin 采集（序号差）
    fids = [c["fid"] for c in inw if c["fid"] in rows]
    out["rates"]["A_commit_per_s"] = round(len(inw) / tot, 1)
    # 每个窗口内取 fid 首尾估 B 端各率
    cap = enc = 0
    for a, b in segs:
        f = [c["fid"] for c in rx if a <= c["paint"] <= b and c["fid"] in rows]
        if len(f) >= 2:
            r0, r1 = rows[f[0]], rows[f[-1]]
            cap += r1["seq"] - r0["seq"]; enc += f[-1] - f[0]
    out["rates"]["B_capture_per_s(seq 差)"] = round(cap / tot, 1); out["rates"]["B_encoded_per_s"] = round(enc / tot, 1)
    out["rates"]["capture_overwritten_in_slot_ratio"] = round(1 - enc / cap, 3) if cap else None
    # 间隔（同一窗口内相邻帧）
    iv_a, iv_ev, iv_cap, iv_send = [], [], [], []
    for a, b in segs:
        cs = [c for c in rx if a <= c["paint"] <= b]
        for p, q in zip(cs, cs[1:]):
            if q["fid"] != p["fid"] + 1 and not (q["fid"] in rows and p["fid"] in rows): continue
            iv_a.append(q["paint"] - p["paint"]); iv_ev.append(q["ev"] - p["ev"])
            if p["fid"] in rows and q["fid"] in rows:
                rp, rq = rows[p["fid"]], rows[q["fid"]]
                iv_cap.append((rq["cb_us"] - rp["cb_us"]) / 1000.0 if rq["cb_us"] and rp["cb_us"] else None)
                iv_send.append((rq["t_us"] - rp["t_us"]) / 1000.0)
    # 呈现代理：提交后的第一个 rAF（无头浏览器没有真实屏幕；同一 rAF 里的多次提交合并为一次可见更新）
    iv_p = []; npres = 0; coal = 0
    for a, b in segs:
        pres = []
        for c in rx:
            if a <= c["paint"] <= b:
                i = bisect.bisect_left(raf, c["paint"])
                if i < len(raf): pres.append(raf[i])
        d_ = sorted(set(pres)); npres += len(d_); coal += len(pres) - len(d_)
        iv_p += [y - x for x, y in zip(d_, d_[1:])]
    out["rates"]["A_distinct_rAF_present_per_s"] = round(npres / tot, 1); out["coalesced_commits_in_window"] = coal
    out["intervals_ms"] = {"A_present_rAF": dist(iv_p), "A_commit": dist(iv_a), "A_event_arrival": dist(iv_ev), "B_capture_cb": dist([x for x in iv_cap if x is not None]), "B_send": dist(iv_send)}
    def share(v, m): return round(sum(1 for x in v if x > m * T) / max(1, len(v)), 4)
    out["gt1.5T"] = {k: share(v, 1.5) for k, v in (("A_present_rAF", iv_p), ("A_commit", iv_a), ("A_event_arrival", iv_ev), ("B_capture_cb", [x for x in iv_cap if x is not None]), ("B_send", iv_send))}
    out["gt2T"] = {k: share(v, 2) for k, v in (("A_present_rAF", iv_p), ("A_commit", iv_a), ("A_event_arrival", iv_ev), ("B_capture_cb", [x for x in iv_cap if x is not None]), ("B_send", iv_send))}
    # 长间隔（>1.5T）归因：同一 B 时钟上，上一帧写完 t(p) → 本帧采集回调 cb(q) → 开始编码 enc_start(q) → 写完 t(q)
    cause = {"采集晚(cb 在上一帧发出 >0.5T 之后)": 0, "节拍/槽内排队(已采到但 >0.5T 后才开始编码)": 0, "编码慢(enc >0.5T)": 0, "其他/混合": 0}; nlate = 0
    for a, b in segs:
        cs = [c for c in rx if a <= c["paint"] <= b]
        for p_, q_ in zip(cs, cs[1:]):
            if q_["paint"] - p_["paint"] <= 1.5 * T or p_["fid"] not in rows or q_["fid"] not in rows: continue
            rp, rq = rows[p_["fid"]], rows[q_["fid"]]; nlate += 1
            gap_cap = (rq["cb_us"] - rp["t_us"]) / 1000.0 if rq["cb_us"] else None
            que = (rq["enc_start_us"] - rq["cb_us"]) / 1000.0 if rq["cb_us"] and rq["enc_start_us"] else None
            enc = rq["enc_us"] / 1000.0
            if gap_cap is not None and gap_cap > 0.5 * T: cause["采集晚(cb 在上一帧发出 >0.5T 之后)"] += 1
            elif que is not None and que > 0.5 * T: cause["节拍/槽内排队(已采到但 >0.5T 后才开始编码)"] += 1
            elif enc > 0.5 * T: cause["编码慢(enc >0.5T)"] += 1
            else: cause["其他/混合"] += 1
    out["late_gt1.5T_cause"] = {"n": nlate} | cause
    out["longest_stall_ms"] = {"A_commit": round(max(iv_a), 1) if iv_a else None, "B_capture_cb": round(max(x for x in iv_cap if x is not None), 1) if iv_cap else None}
    # 视觉更新（含预测）：真实提交 + 预测画（pred 非空）
    pr = [p for p in tr["pred"] if any(a <= p[0] <= b for a, b in segs) and p[3]]
    out["rates"]["A_visual_with_pred_per_s"] = round((len(inw) + len(pr)) / tot, 1); out["pred_draws_in_window"] = len(pr)
    # A 端分段：处理前排队 / wasm 解码 / canvas 提交
    out["A_ms"] = {"event_to_handler": dist([c["t0"] - c["ev"] for c in inw]), "wasm_decode": dist([c["dec"] - c["t0"] for c in inw]), "canvas_paint": dist([c["paint"] - c["dec"] for c in inw])}
    # B 端分段（窗口内被 A 收到的帧）
    wr = [rows[c["fid"]] for c in inw if c["fid"] in rows]
    out["B_ms"] = {k: dist([x[k] / 1000.0 for x in wr]) for k in ("enc_us", "acq_us", "copy_us", "queue_us", "send_us", "cap_to_sent_us")}
    out["B_enc_parts_mean_us"] = {k: round(sum(x.get(k, 0) for x in wr) / max(1, len(wr))) for k in ("us_diff", "us_motion", "us_find", "us_apply", "us_pool", "us_edge", "us_block", "us_resid", "us_rects", "us_lossy", "us_zstd", "us_jpeg", "us_retain", "us_mirror", "us_guard")}
    out["B_cell_table_frames"] = sum(1 for x in wr if x["cell_tables"]); out["B_frames_in_window"] = len(wr)
    out["B_bytes"] = dist([x["bytes"] for x in wr]); out["B_copies_ratio"] = round(sum(1 for x in wr if x["copies"]) / max(1, len(wr)), 3)
    # 位移跟手：A 端 origin（解码后）对手指位移的滞后（网格搜索），以及与运动方向相反的步（反跳）
    if kind == "drag3s":
        ins = [(t, y) for t, ph, y in tr["in"] if ph in (0, 1, 2)]
        def finger(t):
            lo = 0
            while lo + 1 < len(ins) and ins[lo + 1][0] <= t: lo += 1
            if lo + 1 >= len(ins): return ins[-1][1]
            (t0_, y0), (t1_, y1) = ins[lo], ins[lo + 1]
            return y0 + (y1 - y0) * (t - t0_) / max(1e-9, t1_ - t0_)
        pts = [(c["paint"], c["o"]) for c in rx if w0 <= c["paint"] <= w1 + 600]
        best = None
        for lag in range(0, 301, 5):
            e = [(o + finger(t - lag)) for t, o in pts]   # 手指向上 y 减小 → 内容向上 → origin 增大（符号相反），故 o + y 应近似常数
            if len(e) < 5: continue
            m = sum(e) / len(e); mad = sum(abs(x - m) for x in e) / len(e)
            if best is None or mad < best[1]: best = (lag, mad)
        out["display_lag_ms_best"] = best[0] if best else None; out["display_lag_resid_px_mad"] = round(best[1], 1) if best else None
        back = n = 0
        for a, b in segs:
            cs = [c for c in rx if a <= c["paint"] <= b]; d0 = (finger(b) - finger(a))
            for p, q in zip(cs, cs[1:]):
                dd = q["o"] - p["o"]
                if dd == 0: continue
                n += 1; back += (dd * d0 > 0)   # 手指位移与 origin 增量同号 = 与预期反向
        out["origin_steps_in_window"] = n; out["origin_reverse_steps"] = back
    return out, rows, rx

def fmt(o):
    L = [f"### {o['dir']}  T≈{o['T_ms_raf_p50']} ms  校验 ok/bad/lost={o['verify']}  温度 {o['env']['temp']}→{o['env']['post_temp']}  daily_frames={o['env']['daily_frames']}"]
    if "rates" in o:
        L.append(f"- 恒速窗口 {o['const_window_s']} s：A 提交 {o['rates']['A_commit_per_s']}/s，含预测 {o['rates']['A_visual_with_pred_per_s']}/s；B 采集(序号差) {o['rates']['B_capture_per_s(seq 差)']}/s，B 编码发出 {o['rates']['B_encoded_per_s']}/s，采集被槽覆盖比例 {o['rates']['capture_overwritten_in_slot_ratio']}")
        for k, v in o["intervals_ms"].items(): L.append(f"  - 间隔 {k}: {v}")
        L.append(f"  - >1.5T 占比 {o['gt1.5T']}；>2T {o['gt2T']}；最长停顿 {o['longest_stall_ms']}")
    return "\n".join(L)

def med_rng(v, nd=1):
    v = [x for x in v if x is not None]
    if not v: return "—"
    return f"{round(st.median(v), nd)} [{round(min(v), nd)}–{round(max(v), nd)}]"

def summary(res, runs):
    """按 (App, 场景) 汇总：各轮中位 [最小–最大]。"""
    g = {}
    for d, o in res.items():
        if "rates" not in o: continue
        g.setdefault(d.rsplit("-", 1)[0], []).append(o)
    L = ["| 场景 | 轮 | A 提交/s | rAF 呈现/s | 含预测/s | B 采集/s | B 编码/s | 槽覆盖比 | A 间隔 P50 | P95 | P99 | 最长 | >1.5T | >2T | rAF 呈现 >1.5T | 校验失败 |", "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for k, os_ in g.items():
        f = lambda fn, nd=1: med_rng([fn(o) for o in os_], nd)
        L.append(f"| {k} | {len(os_)} | {f(lambda o: o['rates']['A_commit_per_s'])} | {f(lambda o: o['rates']['A_distinct_rAF_present_per_s'])} | {f(lambda o: o['rates']['A_visual_with_pred_per_s'])} | {f(lambda o: o['rates']['B_capture_per_s(seq 差)'])} | {f(lambda o: o['rates']['B_encoded_per_s'])} | {f(lambda o: o['rates']['capture_overwritten_in_slot_ratio'], 2)} | {f(lambda o: o['intervals_ms']['A_commit']['p50'])} | {f(lambda o: o['intervals_ms']['A_commit']['p95'])} | {f(lambda o: o['intervals_ms']['A_commit']['p99'])} | {f(lambda o: o['longest_stall_ms']['A_commit'])} | {f(lambda o: 100 * o['gt1.5T']['A_commit'])}% | {f(lambda o: 100 * o['gt2T']['A_commit'])}% | {f(lambda o: 100 * o['gt1.5T']['A_present_rAF'])}% | {sum(o['verify'][1] for o in os_)} |")
    L += ["", "B 端（手机，窗口内被 A 收到的帧）编码与排队（ms，各轮中位 [最小–最大]）：", "", "| 场景 | enc P50 | enc P95 | enc P99 | enc 最大 | 采集→写完 P95 | 帧在槽里等编码 P95 | A 事件排队 P95 | wasm 解码 P95 | canvas 提交 P95 | 逐格建表帧占比 | 含 COPY 帧占比 |", "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for k, os_ in g.items():
        f = lambda fn, nd=2: med_rng([fn(o) for o in os_], nd)
        L.append(f"| {k} | {f(lambda o: o['B_ms']['enc_us']['p50'])} | {f(lambda o: o['B_ms']['enc_us']['p95'])} | {f(lambda o: o['B_ms']['enc_us']['p99'])} | {f(lambda o: o['B_ms']['enc_us']['max'])} | {f(lambda o: o['B_ms']['cap_to_sent_us']['p95'])} | {f(lambda o: o['B_ms']['queue_us']['p95'])} | {f(lambda o: o['A_ms']['event_to_handler']['p95'])} | {f(lambda o: o['A_ms']['wasm_decode']['p95'])} | {f(lambda o: o['A_ms']['canvas_paint']['p95'])} | {f(lambda o: o['B_cell_table_frames'] / max(1, o['B_frames_in_window']), 3)} | {f(lambda o: o['B_copies_ratio'], 3)} |")
    L += ["", "超过 1.5T 的提交间隔归因（各轮合计次数；见 `late_gt1.5T_cause` 口径）：", "", "| 场景 | 长间隔数 | 采集晚 | 节拍/槽内排队 | 编码慢 | 其他/混合 |", "|---|---:|---:|---:|---:|---:|"]
    for k, os_ in g.items():
        c = [o["late_gt1.5T_cause"] for o in os_]; ks = [x for x in c[0] if x != "n"]
        L.append(f"| {k} | {sum(x['n'] for x in c)} | " + " | ".join(str(sum(x[y] for x in c)) for y in ks) + " |")
    L += ["", "会话级（整轮，含首屏）：采集序号 `cap_frames`、被槽覆盖 `slot_skip`、背压等待 `bp_wait_ms`、发出帧数：", "", "| 轮 | cap_frames | slot_skip | bp_wait_ms | 发出 | 0px 失败 |", "|---|---:|---:|---:|---:|---:|"]
    for d, o in res.items():
        if "session" in o: L.append(f"| {d} | {o['session']['cap_frames']} | {o['session']['slot_skip']} | {o['session']['bp_wait_ms']} | {o['session']['frames']} | {o['verify'][1]} |")
    L += ["", "B 端编码分段（µs，窗口内平均，各轮中位）：", "", "| 场景 | 比较+哈希 | 位移段 | ↳find | ↳认下位移后应用 | ↳池 | ↳边缘 | ↳块 | 残差 | ↳字面量 | ↳JPEG | 镜像 | 守卫 |", "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for k, os_ in g.items():
        m = lambda key: round(st.median([o["B_enc_parts_mean_us"][key] for o in os_]))
        L.append(f"| {k} | {m('us_diff')} | {m('us_motion')} | {m('us_find')} | {m('us_apply')} | {m('us_pool')} | {m('us_edge')} | {m('us_block')} | {m('us_resid')} | {m('us_zstd')} | {m('us_jpeg')} | {m('us_mirror')} | {m('us_guard')} |")
    dg = [(k, os_) for k, os_ in g.items() if k.endswith("drag3s") and os_ and "display_lag_ms_best" in os_[0]]
    if dg:
        L += ["", "drag3s 跟手（A 端解码后原点 vs 手指位移）：", "", "| 场景 | 显示滞后 ms（网格最优） | 残差 px(MAD) | 恒速窗口内原点步数 | 与手指反向的步 |", "|---|---:|---:|---:|---:|"]
        for k, os_ in dg:
            L.append(f"| {k} | {med_rng([o['display_lag_ms_best'] for o in os_], 0)} | {med_rng([o['display_lag_resid_px_mad'] for o in os_])} | {med_rng([o['origin_steps_in_window'] for o in os_], 0)} | {sum(o['origin_reverse_steps'] for o in os_)} |")
    L += ["", "首个变化帧延迟（ms，B 收到输入 → 页面收到首个变化帧；含 adb forward 往返与 A 端解码，不含上屏）：", "", "| 场景 | 各步 lat_ms 中位 [最小–最大]（各轮的步） |", "|---|---|"]
    for d, o in res.items(): pass
    for k, os_ in g.items():
        lat = [x["lat_ms"] for o in os_ for x in o["steps"] if x.get("lat_ms") is not None and x["name"] != "first-paint"]
        L.append(f"| {k} | {med_rng(lat)}（{len(lat)} 步） |")
    return "\n".join(L)

def tops(base, res):
    """各轮合并：B 端最慢 10 帧与最大 10 包（取窗口内被 A 收到的帧），并对上 A 端各段。"""
    rowsall = []
    for d, o in res.items():
        if "rates" not in o or not d.startswith("settings-drag3s"): continue
        _, rows, rx = analyze(f"{base}/{d}", "drag3s")
        s_, rows, env = load(f"{base}/{d}"); tr = s_["report"]["trace"]; segs, _ = windows("drag3s", tr)
        for c in tr["rx"]:
            if c["fid"] in rows and any(a <= c["paint"] <= b for a, b in segs):
                rowsall.append((d, rows[c["fid"]], c))
    slow = sorted(rowsall, key=lambda x: -x[1]["enc_us"])[:10]; big = sorted(rowsall, key=lambda x: -x[1]["bytes"])[:10]
    n5 = max(1, len(rowsall) // 20); s5 = {(d, r["fid"]) for d, r, _ in sorted(rowsall, key=lambda x: -x[1]["enc_us"])[:n5]}; b5 = {(d, r["fid"]) for d, r, _ in sorted(rowsall, key=lambda x: -x[1]["bytes"])[:n5]}
    s10 = {(d, r["fid"]) for d, r, _ in slow}; b10 = {(d, r["fid"]) for d, r, _ in big}
    def line(i, d, r, c):
        return f"| {i} | {d} | {r['fid']} | {r['enc_us']/1000:.2f} | {r['bytes']} | {r['us_diff']} | {r['us_motion']} | {r['us_find']} | {r.get('us_apply', 0)} | {r['us_block']} | {r['us_resid']} | {r['us_zstd']} | {r['queue_us']/1000:.2f} | {r['cap_to_sent_us']/1000:.2f} | {c['t0']-c['ev']:.1f} | {c['dec']-c['t0']:.1f} | {c['paint']-c['dec']:.1f} | {r['copies']} | {r['cell_tables']} |"
    hd = "| # | 轮 | fid | enc ms | 字节 | 比较 µs | 位移段 | find | 应用 | 块 | 残差 | 字面量 | 槽内等待 ms | 采集→写完 ms | A 事件排队 ms | A 解码 ms | A 提交 ms | COPY 数 | 逐格表 |\n|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    L = [f"drag3s 全部轮合并 {len(rowsall)} 帧：", "", "**最慢 10 帧（手机编码耗时）**", "", hd] + [line(i + 1, *x) for i, x in enumerate(slow)]
    L += ["", "**最大 10 个包**", "", hd] + [line(i + 1, *x) for i, x in enumerate(big)]
    sp = st.correlation([x[1]["enc_us"] for x in rowsall], [x[1]["bytes"] for x in rowsall]) if len(rowsall) > 3 else None
    L += ["", f"重叠：最慢 10 ∩ 最大 10 = {len(s10 & b10)}；最慢 5% ∩ 最大 5% = {len(s5 & b5)} / {len(s5)}；enc 与字节 Pearson r = {sp:.2f}" if sp is not None else ""]
    return "\n".join(L)

if __name__ == "__main__":
    base = sys.argv[1]; res = {}
    for d in sorted(os.listdir(base)):
        p = f"{base}/{d}"
        if not os.path.isfile(f"{p}/stats.json"): continue
        kind = d.split("-")[1] if d.count("-") >= 2 else "?"
        try: o, _, _ = analyze(p, kind)
        except Exception as e: o = {"dir": d, "error": repr(e)}
        res[d] = o
    json.dump(res, open(f"{base}/analysis.json", "w"), ensure_ascii=False, indent=1)
    md = ["# 真机采集汇总", "", summary(res, base), "", tops(base, res), ""]
    open(f"{base}/summary.md", "w").write("\n".join(md)); print("\n".join(md))
    for d, o in res.items():
        if "error" in o: print("错误", d, o["error"])
