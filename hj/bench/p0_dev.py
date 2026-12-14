#!/usr/bin/env python3
"""v3 P0 真机拖动定位：在 cmp_dev.py 之上补四段 —— 分段（恒速 / 拐点 / 抬手后）、首变（A 同端时钟）、
内容运动均匀度（原点步长 vs 采集间隔 vs 显示间隔，线性拟合残差）、停稳收敛（Exact 帧）。
只读 cmp_dev_run.py 采集的目录（stats.json / frames.json / env.json，页面需 ?trace=1，drag3s 带 tail）。
跨端只比间隔；A 的时间 = 页面 performance.now()，B 的 cb_us 只取差。
用法: p0_dev.py <标签=目录> [<标签=目录> …] [--json out.json]"""
import collections, json, os, statistics as st, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cmp_dev as C

def lin_resid(pts):
    """pts=[(t,o)]：最小二乘直线残差（px）。返回 (速度 px/s, rms, p95, max)。"""
    n = len(pts)
    if n < 4: return None
    mt = sum(t for t, _ in pts) / n; mo = sum(o for _, o in pts) / n
    sxx = sum((t - mt) ** 2 for t, _ in pts); sxy = sum((t - mt) * (o - mo) for t, o in pts)
    k = sxy / sxx if sxx else 0.0
    r = [abs(o - (mo + k * (t - mt))) for t, o in pts]
    return k * 1000, (sum(x * x for x in r) / n) ** 0.5, C.pct(r, 0.95), max(r)

def one(d):
    s, rows, env = load = C.load(d)
    tr = s["report"]["trace"]; rx = tr["rx"]; ins = tr["in"]
    base, _, _ = C.analyze(d, "drag3s")
    t0 = next(t for t, ph, _ in ins if ph == 0); t1 = next(t for t, ph, _ in ins if ph == 2 and t > t0)
    segs, _ = C.windows("drag3s", tr)
    o = {"base": base, "t0": t0, "t1": t1}
    T = base["T_ms_raf_p50"]
    # 每个 rAF 实际呈现的原点：预测 / 平滑循环（trace.pred = [t, d, 真实原点, 是否画了, 占位行]）在那个 rAF 里画了就用 o+d，否则是最新已提交的真实原点
    import bisect
    pred_ = tr.get("pred") or []; pq_ = [p_[0] for p_ in pred_]; pt = [c["paint"] for c in rx]
    # 显示更新事件序列：平滑 / 预测循环每个 tick 画一次（o + d，d 只在真画了平滑画面时计），循环没在跑时每次提交直接画一次真实帧（direct=1）。
    # 屏幕上的内容 = 最近一次显示更新（样本保持）。不靠 rAF 时间戳去对齐（高刷屏下 rAF 回调与 tick 的时间戳可能差几 ms）。
    upd_ = sorted([(p_[0], p_[2] + (p_[1] if p_[3] else 0)) for p_ in pred_] + [(c["paint"], c["o"]) for c in rx if c.get("direct", 1)])
    uq_ = [u[0] for u in upd_]
    def shown_at(r):
        i = bisect.bisect_right(uq_, r + 2.5) - 1
        if i >= 0: return upd_[i][1]
        k = bisect.bisect_right(pt, r) - 1
        return rx[k]["o"] if k >= 0 else None
    # 首变：A 同端。touch-down → 第一个 origin 变化的提交；另报第一个 move 起算与此时手指已走的距离
    o0 = next((c["o"] for c in reversed(rx) if c["paint"] <= t0), 0)   # 触摸前最后一个提交的原点
    y0 = next(y for t, ph, y in ins if ph == 0)
    mv = [(t, y) for t, ph, y in ins if ph == 1 and t >= t0]
    # 首变 = 第一个提交，其后连续 5 个提交的原点都不小于它且高于起点（首段手指向上 → 原点增大）。Settings 页有持续小动画，会因 COPY 估计让 o 乱跳，不能只看“o 变了”
    cs_ = [c for c in rx if c["paint"] > t0]
    fc = next((c for i, c in enumerate(cs_) if c["o"] > o0 + 2 and all(d_["o"] >= c["o"] for d_ in cs_[i + 1:i + 6])), None)
    if fc:
        fy = next((y for t, y in reversed([m for m in mv if m[0] <= fc["ev"]]) ), y0)
        o["first_change"] = {"from_down_ms": round(fc["paint"] - t0, 1), "from_first_move_ms": round(fc["paint"] - mv[0][0], 1) if mv else None,
                             "finger_px_at_arrival": round(abs(fy - y0), 1), "origin_step": fc["o"] - o0}
    # 恒速窗口内 B 帧消息字节率（帧头 + 操作流，不含 WS/TCP）
    wsec = base["const_window_s"]; o["window_kbps"] = round(sum(rows[c["fid"]]["bytes"] for c in rx if c["fid"] in rows and any(a <= c["paint"] <= b for a, b in segs)) / 1000 / wsec, 1)
    # 内容运动均匀度（恒速窗口内相邻真实提交对）
    pairs = []
    for a, b in segs:
        cs = [c for c in rx if a <= c["paint"] <= b and c["fid"] in rows]
        for p, q in zip(cs, cs[1:]):
            if q["fid"] != p["fid"] + 1: continue
            rp, rq = rows[p["fid"]], rows[q["fid"]]
            pairs.append({"dcb": (rq["cb_us"] - rp["cb_us"]) / 1000, "dsend": (rq["t_us"] - rp["t_us"]) / 1000, "dev": q["ev"] - p["ev"],
                          "dpaint": q["paint"] - p["paint"], "do": q["o"] - p["o"], "dseq": rq["seq"] - rp["seq"]})
    pairs = [x for x in pairs if x["do"] != 0]
    if pairs:
        mo = st.median(abs(x["do"]) for x in pairs)
        do = [abs(x["do"]) for x in pairs]
        vcap = [abs(x["do"]) / x["dcb"] * 1000 for x in pairs if x["dcb"] > 0]; vpt = [abs(x["do"]) / x["dpaint"] * 1000 for x in pairs if x["dpaint"] > 0]
        vsd = [abs(x["do"]) / x["dsend"] * 1000 for x in pairs if x["dsend"] > 0]
        jit = [abs(x["dpaint"] - x["dcb"]) for x in pairs]
        ac = None
        if len(do) > 8:
            m = sum(do) / len(do); den = sum((x - m) ** 2 for x in do)
            ac = sum((a - m) * (b - m) for a, b in zip(do, do[1:])) / den if den else None
        o["uniform"] = {"pairs": len(pairs), "seq_diff": dict(collections.Counter(x["dseq"] for x in pairs)),
                        "step_px_median": mo, "step_px_p10_p90": [C.pct(do, 0.1), C.pct(do, 0.9)], "step_cv": round(st.pstdev(do) / (sum(do) / len(do)), 3),
                        "step_gt1.3x_or_lt0.7x_median": round(sum(1 for x in do if x > 1.3 * mo or x < 0.7 * mo) / len(do), 3), "step_lag1_autocorr": round(ac, 3) if ac is not None else None,
                        "vel_by_capture_dt_cv": round(st.pstdev(vcap) / (sum(vcap) / len(vcap)), 3), "vel_by_send_dt_cv": round(st.pstdev(vsd) / (sum(vsd) / len(vsd)), 3), "vel_by_paint_dt_cv": round(st.pstdev(vpt) / (sum(vpt) / len(vpt)), 3),
                        "post_capture_jitter_ms(|Δpaint-Δcb|)": C.dist(jit)}
    # 显示位置对恒速直线的偏差（每个恒速窗口各拟合一条，px）
    res = []
    for a, b in segs:
        pts = [(c["paint"], c["o"]) for c in rx if a <= c["paint"] <= b]
        r = lin_resid(pts)
        if r: res.append(r)
    if res: o["line_fit"] = {"vel_px_s": [round(r[0]) for r in res], "rms_px": round(st.mean(r[1] for r in res), 2), "p95_px": round(st.mean(r[2] for r in res), 2), "max_px": round(max(r[3] for r in res), 1)}
    # 显示层均匀度：每个 rAF 时刻“已提交的最新原点”（浏览器下一次呈现用到的内容）；相邻 rAF 的步长，0 步 = 这个 vsync 没有新内容（随后常跟一个双倍步）。无头 Chromium 的 rAF 是 60 Hz 代理，不是真实屏幕
    raf = tr["raf"]; sh = []
    for a, b in segs:
        rs = [r for r in raf if a <= r <= b]
        sh += [x for x in (shown_at(r) for r in rs) if x is not None]
    # 显示更新级别的均匀度（与刷新率无关）：恒速窗口内各次显示更新 (时刻, 原点) 对匀速直线的残差；以及相邻更新间隔的均匀度（CV）
    ur, uiv = [], []
    for a_, b_ in segs:
        uu = [u for u in upd_ if a_ <= u[0] <= b_]
        if len(uu) > 8:
            rr = lin_resid(uu)
            if rr: ur.append(rr)
            uiv += [y[0] - x[0] for x, y in zip(uu, uu[1:])]
    if ur: o["update_fit"] = {"rms_px": round(st.mean(r[1] for r in ur), 2), "p95_px": round(st.mean(r[2] for r in ur), 2), "max_px": round(max(r[3] for r in ur), 1),
                              "interval_cv": round(st.pstdev(uiv) / st.mean(uiv), 3), "interval_p95_ms": round(C.pct(uiv, 0.95), 1), "rate_per_s": round(len(uiv) / sum(b_ - a_ for a_, b_ in segs) * 1000, 1)}
    # 显示层反跳：恒速窗口内，相邻两次显示更新（平滑 tick / 直接画真实帧）的原点与该窗口运动方向相反的步（数量、总像素、最大像素）
    rv = []
    for a_, b_ in segs:
        ss = [u[1] for u in upd_ if a_ <= u[0] <= b_]
        dl = [y - x for x, y in zip(ss, ss[1:])]
        if len(dl) > 8:
            sg = 1 if sum(dl) >= 0 else -1; rv += [-sg * x for x in dl if x * sg < 0]
    o["display_reverse"] = {"steps": len(rv), "px_sum": sum(rv), "px_max": max(rv, default=0)}
    ds = [abs(y - x) for x, y in zip(sh, sh[1:])]
    if len(ds) > 8:
        md = st.median(d_ for d_ in ds if d_ > 0) if any(d_ > 0 for d_ in ds) else 0
        o["display_level"] = {"rafs": len(ds), "zero_step_share": round(sum(1 for d_ in ds if d_ == 0) / len(ds), 3), "step_cv": round(st.pstdev(ds) / (sum(ds) / len(ds)), 3), "step_px_median": md,
                              "off_30pct_share": round(sum(1 for d_ in ds if md and (d_ > 1.3 * md or d_ < 0.7 * md)) / len(ds), 3)}
    # 显示位置（每个 rAF 实际呈现的原点）对匀速直线的残差：不随 rAF 频率（60/180 Hz）变化，可跨有头/无头比较
    dres = []
    for a, b in segs:
        pts = [(r, shown_at(r)) for r in raf if a <= r <= b and shown_at(r) is not None]
        rr = lin_resid(pts)
        if rr: dres.append(rr)
    if dres: o["display_fit"] = {"rms_px": round(st.mean(r[1] for r in dres), 2), "p95_px": round(st.mean(r[2] for r in dres), 2), "max_px": round(max(r[3] for r in dres), 1)}
    pw = [p_ for p_ in pred_ if any(a <= p_[0] <= b for a, b in segs)]
    if pw:
        dd_ = [p_[1] for p_ in pw if p_[3]]
        o["smooth"] = {"ticks": len(pw), "drawn_share": round(sum(1 for p_ in pw if p_[3]) / len(pw), 3), "d_min": min(dd_) if dd_ else 0, "d_max": max(dd_) if dd_ else 0,
                       "miss_rows_per_tick": round(sum((p_[4] if len(p_) > 4 else 0) for p_ in pw) / len(pw), 2), "miss_ticks_share": round(sum(1 for p_ in pw if len(p_) > 4 and p_[4] > 0) / len(pw), 3)}
    # 拐点：手指方向翻转后，origin 第一次反向的延迟；方向翻转总数 vs 期望；常速段外的提交间隔
    turns = [t0 + 750 * k for k in (1, 2, 3)]
    allc = [c for c in rx if t0 <= c["paint"] <= t1 + 300]
    steps = []
    for p, q in zip(allc, allc[1:]):
        if q["o"] != p["o"]: steps.append((q["paint"], q["o"] - p["o"]))
    flips = sum(1 for (_, a), (_, b) in zip(steps, steps[1:]) if a * b < 0)
    o["origin_sign_flips"] = {"flips": flips, "expected_turns": 3}
    tl = []
    for k, tt in enumerate(turns):
        prev = [d_ for t, d_ in steps if t <= tt + 5][-1:] or [0]
        first = next(((t, d_) for t, d_ in steps if t > tt and d_ * prev[0] < 0), None)
        if first: tl.append(round(first[0] - tt, 1))
    o["turn_reversal_latency_ms"] = tl
    # 换向时显示层：显示出的原点首次反向的延迟（同 turn_reversal_latency_ms 的口径，但用实际呈现的位置），以及换向窗口里显示位置对真实帧（hold）的最大偏离
    tld, dev_ = [], []
    for tt in turns:
        rs_ = [r for r in raf if tt - 30 <= r <= tt + 200]
        sh_ = [(r, shown_at(r), (lambda k: rx[k]["o"] if k >= 0 else None)(bisect.bisect_right(pt, r) - 1)) for r in rs_]
        sh_ = [x for x in sh_ if x[1] is not None and x[2] is not None]
        dev_ += [abs(a_ - b_) for _, a_, b_ in sh_]
        pre = [y[1] - x[1] for x, y in zip(sh_, sh_[1:]) if y[0] <= tt + 5 and y[1] != x[1]][-1:] or [0]
        first = next((y[0] for x, y in zip(sh_, sh_[1:]) if y[0] > tt and (y[1] - x[1]) * pre[0] < 0), None)
        if first is not None: tld.append(round(first - tt, 1))
    o["turn_display"] = {"reversal_latency_ms": tld, "max_dev_from_real_px": max(dev_, default=0)}
    tw = [c for c in rx if any(tt <= c["paint"] <= tt + 150 for tt in turns)]
    iv = []
    for tt in turns:
        cs = [c for c in rx if tt - 20 <= c["paint"] <= tt + 150]
        iv += [q["paint"] - p["paint"] for p, q in zip(cs, cs[1:])]
    o["turn_window"] = {"commits_per_turn(150ms)": round(len(tw) / 3, 1), "interval_ms": C.dist(iv), "gt1.5T": round(sum(1 for x in iv if x > 1.5 * T) / max(1, len(iv)), 3)}
    # 抬手后：静止段提交数、Exact 收敛（最大间隔处的那帧 = 1 s 后的修复帧）
    post = [c for c in rx if c["paint"] > t1]
    if len(post) >= 2:
        gaps = [(q["paint"] - p["paint"], q, p) for p, q in zip(post, post[1:])]
        g, q, p = max(gaps, key=lambda x: x[0])
        if g > 950 and q["bytes"] > 20000:
            o["settle"] = {"frames_after_up": len(post) - 1, "last_source_change_to_exact_ms": round(g, 1), "up_to_exact_ms": round(q["paint"] - t1, 1), "exact_bytes": q["bytes"],
                           "exact_decode_ms": round(q["dec"] - q["t0"], 1), "exact_commit_ms": round(q["paint"] - q["dec"], 1), "over_1s_ms": round(g - 1000, 1)}
        else: o["settle"] = {"frames_after_up": len(post) - 1, "note": "没有 Exact：页面无有损像素（没差异不发）或页面持续变化", "max_gap_ms": round(g, 1)}
    else: o["settle"] = {"note": "抬手后没有帧（缺 tail）"}
    return o

def mr(v, nd=1):
    v = [x for x in v if x is not None]
    return "—" if not v else f"{round(st.median(v), nd)} [{round(min(v), nd)}–{round(max(v), nd)}]"

def table(groups):
    L = []
    def row(name, fn, nd=1):
        def sf(o):
            try: return fn(o)
            except (KeyError, TypeError, IndexError, ZeroDivisionError): return None
        return f"| {name} | " + " | ".join(mr([sf(o) for o in os_], nd) for _, os_ in groups) + " |"
    hd = "| 指标 | " + " | ".join(f"{k}（{len(v)} 轮）" for k, v in groups) + " |\n|---|" + "---:|" * len(groups)
    def g(o, *ks):
        for k in ks:
            if o is None or not isinstance(o, dict) or k not in o: return None
            o = o[k]
        return o
    L += ["**各环节速率（恒速窗口，/s）**", "", hd,
          row("B 采集（Kotlin 序号差）", lambda o: o["base"]["rates"]["B_capture_per_s(seq 差)"]),
          row("B 编码发出", lambda o: o["base"]["rates"]["B_encoded_per_s"]),
          row("A 收帧（事件到达）", lambda o: len(o["_ev"]) / o["base"]["const_window_s"]),
          row("A 解码完成 = 真实新帧提交", lambda o: o["base"]["rates"]["A_commit_per_s"]),
          row("A 含预测的有效视觉更新", lambda o: o["base"]["rates"]["A_visual_with_pred_per_s"]),
          row("A 不同 rAF 呈现（代理）", lambda o: o["base"]["rates"]["A_distinct_rAF_present_per_s"]),
          row("采集被槽覆盖比", lambda o: o["base"]["rates"]["capture_overwritten_in_slot_ratio"], 2), "",
          "**恒速段提交间隔（ms；T = rAF 中位）**", "", hd,
          row("T", lambda o: o["base"]["T_ms_raf_p50"], 2),
          row("提交间隔 P50", lambda o: g(o, "base", "intervals_ms", "A_commit", "p50")), row("P90", lambda o: g(o, "base", "intervals_ms", "A_commit", "p90")),
          row("P95", lambda o: g(o, "base", "intervals_ms", "A_commit", "p95")), row("P99", lambda o: g(o, "base", "intervals_ms", "A_commit", "p99")),
          row("最长停顿", lambda o: g(o, "base", "longest_stall_ms", "A_commit")),
          row(">1.5T %", lambda o: 100 * o["base"]["gt1.5T"]["A_commit"]), row(">2T %", lambda o: 100 * o["base"]["gt2T"]["A_commit"]),
          row("rAF 呈现间隔 >1.5T %（代理）", lambda o: 100 * o["base"]["gt1.5T"]["A_present_rAF"]), "",
          "**内容运动均匀度（恒速窗口；手指匀速，理想：每步原点位移相同）**", "", hd,
          row("seq 差=1 的占比 %", lambda o: 100 * o["uniform"]["seq_diff"].get(1, 0) / o["uniform"]["pairs"]),
          row("seq 差=2 的占比 %", lambda o: 100 * o["uniform"]["seq_diff"].get(2, 0) / o["uniform"]["pairs"]),
          row("seq 差≥3 的占比 %", lambda o: 100 * sum(v for k, v in o["uniform"]["seq_diff"].items() if k >= 3) / o["uniform"]["pairs"]),
          row("原点步长 中位 px", lambda o: o["uniform"]["step_px_median"]), row("步长 P10 px", lambda o: o["uniform"]["step_px_p10_p90"][0]), row("步长 P90 px", lambda o: o["uniform"]["step_px_p10_p90"][1]),
          row("步长 CV", lambda o: o["uniform"]["step_cv"], 3), row("步长偏离中位 ±30% 的占比", lambda o: o["uniform"]["step_gt1.3x_or_lt0.7x_median"], 3),
          row("步长 lag-1 自相关（负=交替大小步）", lambda o: o["uniform"]["step_lag1_autocorr"], 3),
          row("速度 CV（按采集间隔）", lambda o: o["uniform"]["vel_by_capture_dt_cv"], 3), row("速度 CV（按 B 发送间隔）", lambda o: o["uniform"]["vel_by_send_dt_cv"], 3), row("速度 CV（按 A 提交间隔）", lambda o: o["uniform"]["vel_by_paint_dt_cv"], 3),
          row("采集后段抖动 |Δ提交−Δ采集| P50 ms", lambda o: o["uniform"]["post_capture_jitter_ms(|Δpaint-Δcb|)"]["p50"]), row("同上 P95 ms", lambda o: o["uniform"]["post_capture_jitter_ms(|Δpaint-Δcb|)"]["p95"]),
          row("【显示层，rAF 代理】0 步占比（vsync 无新内容）", lambda o: o["display_level"]["zero_step_share"], 3), row("【显示层】步长 CV", lambda o: o["display_level"]["step_cv"], 3), row("【显示层】步长偏离中位 ±30% 的占比", lambda o: o["display_level"]["off_30pct_share"], 3),
          row("显示位置对匀速直线的残差 RMS px", lambda o: o["line_fit"]["rms_px"], 2), row("残差 P95 px", lambda o: o["line_fit"]["p95_px"], 2), row("残差最大 px", lambda o: o["line_fit"]["max_px"]),
          row("【显示】每 rAF 实际呈现原点对直线 残差 RMS px", lambda o: o["display_fit"]["rms_px"], 2), row("【显示】残差 P95 px", lambda o: o["display_fit"]["p95_px"], 2), row("【显示】残差最大 px", lambda o: o["display_fit"]["max_px"]),
          row("【显示更新】对匀速直线残差 RMS px（与刷新率无关）", lambda o: o["update_fit"]["rms_px"], 2), row("【显示更新】残差 P95 px", lambda o: o["update_fit"]["p95_px"], 2), row("【显示更新】残差最大 px", lambda o: o["update_fit"]["max_px"], 1),
          row("【显示更新】速率 /s", lambda o: o["update_fit"]["rate_per_s"], 1), row("【显示更新】间隔 CV", lambda o: o["update_fit"]["interval_cv"], 3), row("【显示更新】间隔 P95 ms", lambda o: o["update_fit"]["interval_p95_ms"], 1),
          row("【显示】反跳：与运动方向相反的显示更新步数", lambda o: o["display_reverse"]["steps"], 0), row("【显示】反跳：总像素 px", lambda o: o["display_reverse"]["px_sum"], 0), row("【显示】反跳：最大单步 px", lambda o: o["display_reverse"]["px_max"], 0),
          row("平滑：rAF 循环画了的占比", lambda o: o["smooth"]["drawn_share"], 3), row("平滑：显示偏移 d 最小 px", lambda o: o["smooth"]["d_min"], 0), row("平滑：d 最大 px", lambda o: o["smooth"]["d_max"], 0),
          row("平滑：前沿占位行/tick", lambda o: o["smooth"]["miss_rows_per_tick"], 2), "",
          "**拖动全程：首变、拐点、反跳、停稳**", "", hd,
          row("首变：touch-down → 首个原点变化提交 ms", lambda o: g(o, "first_change", "from_down_ms")), row("首变：首个 move 起算 ms", lambda o: g(o, "first_change", "from_first_move_ms")), row("首变到达时手指已走 px", lambda o: g(o, "first_change", "finger_px_at_arrival")),
          row("拐点：手指换向 → 原点首次反向 ms", lambda o: st.median(o["turn_reversal_latency_ms"]) if o["turn_reversal_latency_ms"] else None),
          row("拐点 150 ms 内提交数/次", lambda o: o["turn_window"]["commits_per_turn(150ms)"]), row("拐点窗口提交间隔 P95 ms", lambda o: o["turn_window"]["interval_ms"]["p95"]), row("拐点窗口 >1.5T %", lambda o: 100 * o["turn_window"]["gt1.5T"]),
          row("拐点：手指换向 → 【显示】原点首次反向 ms", lambda o: st.median(o["turn_display"]["reversal_latency_ms"]) if o["turn_display"]["reversal_latency_ms"] else None), row("拐点窗口：显示对真实帧最大偏离 px", lambda o: o["turn_display"]["max_dev_from_real_px"], 0),
          row("原点方向翻转次数（期望 3）", lambda o: o["origin_sign_flips"]["flips"], 0), row("恒速窗口内与手指反向的步", lambda o: o["base"]["origin_reverse_steps"], 0),
          row("手指→显示滞后 ms（网格最优）", lambda o: o["base"]["display_lag_ms_best"], 0),
          row("抬手后收到的帧数", lambda o: o["settle"].get("frames_after_up"), 0), row("停稳：最后源变化帧 → Exact 提交 ms", lambda o: o["settle"].get("last_source_change_to_exact_ms")), row("超出 1 s 触发点的部分 ms", lambda o: o["settle"].get("over_1s_ms")),
          row("恒速窗口 B 帧消息字节率 KB/s（十进制）", lambda o: o["window_kbps"]),
          row("Exact 帧字节", lambda o: o["settle"].get("exact_bytes"), 0), row("0px 校验 失败/丢失", lambda o: o["base"]["verify"][1] + o["base"]["verify"][2], 0), ""]
    L += ["**B 端编码与采集后管线（恒速窗口内被 A 收到的帧，ms）**", "", hd,
          row("enc P50", lambda o: g(o, "base", "B_ms", "enc_us", "p50")), row("enc P95", lambda o: g(o, "base", "B_ms", "enc_us", "p95")), row("enc P99", lambda o: g(o, "base", "B_ms", "enc_us", "p99")),
          row("帧在槽里等编码 P95", lambda o: g(o, "base", "B_ms", "queue_us", "p95")), row("采集→写完 P95", lambda o: g(o, "base", "B_ms", "cap_to_sent_us", "p95")),
          row("A 事件排队 P95", lambda o: g(o, "base", "A_ms", "event_to_handler", "p95")), row("A wasm 解码 P95", lambda o: g(o, "base", "A_ms", "wasm_decode", "p95")), row("A canvas 提交 P95", lambda o: g(o, "base", "A_ms", "canvas_paint", "p95")),
          row("位移段 µs（find+应用+池+边缘+块）", lambda o: g(o, "base", "B_enc_parts_mean_us", "us_motion"), 0), row("↳ find µs", lambda o: g(o, "base", "B_enc_parts_mean_us", "us_find"), 0), row("↳ 应用 µs", lambda o: g(o, "base", "B_enc_parts_mean_us", "us_apply"), 0),
          row("镜像+守卫 µs", lambda o: (g(o, "base", "B_enc_parts_mean_us", "us_mirror") or 0) + (g(o, "base", "B_enc_parts_mean_us", "us_guard") or 0), 0),
          row(">1.5T 间隔归因：采集晚", lambda o: o["base"]["late_gt1.5T_cause"].get("采集晚(cb 在上一帧发出 >0.5T 之后)"), 0), row("　　节拍/槽内排队", lambda o: o["base"]["late_gt1.5T_cause"].get("节拍/槽内排队(已采到但 >0.5T 后才开始编码)"), 0), row("　　编码慢", lambda o: o["base"]["late_gt1.5T_cause"].get("编码慢(enc >0.5T)"), 0), row("　　其他/混合", lambda o: o["base"]["late_gt1.5T_cause"].get("其他/混合"), 0)]
    return "\n".join(L)

if __name__ == "__main__":
    args = [a for a in sys.argv[1:] if "=" in a and not a.startswith("--")]; groups = []
    for a in args:
        tag, d = a.split("=", 1); os_ = []
        for r in sorted(os.listdir(d)):
            p = f"{d}/{r}"
            if os.path.isfile(f"{p}/stats.json") and "drag3s" in r:
                try:
                    o = one(p); o["_ev"] = [c for c in json.load(open(f"{p}/stats.json"))["report"]["trace"]["rx"] if any(a_ <= c["paint"] <= b_ for a_, b_ in C.windows("drag3s", json.load(open(f"{p}/stats.json"))["report"]["trace"])[0])]
                    o["_dir"] = r
                    if o["base"]["rates"]["A_commit_per_s"] < 5: print(f"剔除（拖动期间几乎无画面，采集停滞 cap_frames={o['base']['session']['cap_frames']}）：{tag} {r}", file=sys.stderr); continue
                    os_.append(o)
                except Exception as e:
                    cf = json.load(open(f"{p}/stats.json")).get("cap_frames")
                    print(f"剔除（拖动期间几乎无画面，采集停滞 cap_frames={cf}；{type(e).__name__}）：{tag} {r}", file=sys.stderr)
        groups.append((tag, os_))
    print(table([(k, v) for k, v in groups if v]))
    if "--json" in sys.argv:
        out = sys.argv[sys.argv.index("--json") + 1]
        json.dump({k: [{kk: vv for kk, vv in o.items() if kk != "_ev"} for o in v] for k, v in groups}, open(out, "w"), ensure_ascii=False, indent=1)
