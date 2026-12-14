#!/usr/bin/env python3
"""取帧调度模拟（v3 §4C）：采集格点 fc Hz 均匀出图、内容匀速 v px/s，B 以 fs Hz 节拍从格点里选帧发出。
比较：latest（节拍时刻取最新已到帧，现行）/ nearest（取采集时间离节拍最近的帧，需多等半个采集周期）/ catchup（每次取帧序号 +round(fc/fs) 的累计取整，等价于均匀抽样）。
输出相邻提交的原点步长 CV、步长 P10/P90、采集序号差分布。结论：只要从离散格点里抽 fs<fc 的子集，序号差就必为两种整数，步长 CV 由 fc/fs 的分数部分决定，与选帧规则无关。"""
import statistics as st, sys
def run(fc, fs, rule, v=500.0, dur=20.0, jitter=0.0):
    import random; random.seed(1)
    tc = [k / fc + random.uniform(-jitter, jitter) / fc for k in range(int(dur * fc))]   # 采集时刻
    ticks = [0.05 + k / fs for k in range(int((dur - 0.1) * fs))]; picked = []
    import bisect
    for t in ticks:
        i = bisect.bisect_right(tc, t) - 1                                 # 最新已到帧
        if rule == "nearest" and i + 1 < len(tc) and abs(tc[i + 1] - t) < abs(tc[i] - t): i += 1
        if rule == "catchup":
            i = round(len(picked) * fc / fs) + 5
        if i >= len(tc): break
        picked.append(i)
    picked = [p for k, p in enumerate(picked) if k == 0 or p != picked[k - 1]]
    steps = [(tc[b] - tc[a]) * v for a, b in zip(picked, picked[1:])]; d = [b - a for a, b in zip(picked, picked[1:])]
    m = sum(steps) / len(steps)
    cnt = {k: d.count(k) / len(d) for k in sorted(set(d))}
    return len(picked) / dur, st.pstdev(steps) / m, sorted(steps)[len(steps) // 10], sorted(steps)[len(steps) * 9 // 10], cnt
if __name__ == "__main__":
    print("| fc→fs | 规则 | 实发 fps | 步长 CV | P10/P90 px(v=500px/s) | 序号差分布 |\n|---|---|---:|---:|---|---|")
    for fc, fs in ((87, 60), (90, 60), (120, 60), (60, 60), (87, 87), (87, 43.5)):
        for rule in ("latest", "nearest", "catchup"):
            if fc == fs and rule != "latest": continue
            f, cv, p10, p90, cnt = run(fc, fs, rule)
            print(f"| {fc}→{fs} | {rule} | {f:.1f} | {cv:.3f} | {p10:.1f}/{p90:.1f} | {', '.join(f'{k}:{v:.0%}' for k, v in cnt.items())} |")
