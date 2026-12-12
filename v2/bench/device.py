#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""真机基线（goal-v2 S0 / S1 验收）：多轮跑 e2e/run.py，汇总 延迟 p50/p90 中位数、drag3s fps 中位数、0px 通过/失败。
口径同 bench/baseline/mm1-device-20261122.txt：延迟 = 触摸/滚轮 → 页面收到首个变化帧；每轮取该轮 p50/p90，再对各轮取中位数。
用法: bench/device.py --port 8765 [--app com.android.settings] [--rounds wheel=5,scroll=5,drag3s=5] [--out bench/baseline/xxx.txt]"""
import argparse, os, re, statistics as st, subprocess, sys, time
ap = argparse.ArgumentParser()
ap.add_argument("--port", type=int, default=int(os.environ.get("MM2_PORT", "8200")))
ap.add_argument("--app", default="com.android.settings")
ap.add_argument("--rounds", default="wheel=5,scroll=5,drag3s=5")
ap.add_argument("--note", default="")
ap.add_argument("--out", default="")
a = ap.parse_args()
here = os.path.dirname(os.path.abspath(__file__))
run = os.path.join(here, "..", "e2e", "run.py")
res = {}
for spec in a.rounds.split(","):
    sc, n = spec.split("=")
    for i in range(int(n)):
        p = subprocess.run([sys.executable if False else run, "--port", str(a.port), "--app", a.app, "--auto", sc], capture_output=True, text=True, timeout=200)
        o = p.stdout
        lat = re.search(r"中位 (\d+(?:\.\d+)?) ms\s+p90 (\d+(?:\.\d+)?) ms", o)
        fps = re.search(r"fps = ([\d.]+)", o)
        z = re.search(r"通过 (\d+)，失败 (\d+)", o)
        r = dict(p50=float(lat[1]) if lat else None, p90=float(lat[2]) if lat else None, fps=float(fps[1]) if fps else None,
                 ok=int(z[1]) if z else 0, bad=int(z[2]) if z else -1)
        res.setdefault(sc, []).append(r)
        print(sc, i + 1, r, flush=True)
        time.sleep(1)
med = lambda v: round(st.median(v), 1) if v else None
lines = [f"# 真机基线 · {time.strftime('%Y-%m-%d %H:%M')} · {a.note}",
         f"# 设备 + 端口 {a.port}，adb forward，PC 无头 Chrome，App={a.app} 540x1200@240，verify=1",
         "# 延迟 = 触摸/滚轮 → 页面收到首个变化帧（含 adb forward 往返与 A 端解码，不含上屏）；每轮取该轮 p50/p90，再对各轮取中位数",
         "# fps = drag3s 场景：持续触摸拖动 3 s 内页面收到的帧数 / 3", "",
         f"{'场景':12} {'轮数':>4} {'p50中位ms':>10} {'p90中位ms':>10} {'fps中位':>8} {'0px通过':>8} {'0px失败':>8}"]
for sc, rs in res.items():
    lines.append(f"{sc:12} {len(rs):4} {str(med([r['p50'] for r in rs if r['p50'] is not None])):>10} {str(med([r['p90'] for r in rs if r['p90'] is not None])):>10} {str(med([r['fps'] for r in rs if r['fps'] is not None])):>8} {sum(r['ok'] for r in rs):8} {sum(max(r['bad'], 0) for r in rs):8}")
    if sc == "drag3s": lines += ["", "drag3s 各轮 fps: " + ", ".join(str(r["fps"]) for r in rs)]
out = "\n".join(lines) + "\n"
print(out)
if a.out: open(a.out, "w").write(out)
