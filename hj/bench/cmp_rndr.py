#!/usr/bin/env python3
"""cmp：同一条 trace 经「回放 B 端（mock_b + REPLAY）→ 某个 rndr 编码 → WebSocket → 真的查看器页面（无头 Chrome）」，
测浏览器端的解码 / 上传 / 提交率。rndr = 宿主 `RNDR` 环境变量 + 页面 `?rndr=&codec=`，两端要对得上。
用法: cmp_rndr.py [--trace 目录] [--watch ms] [--fps N] [--only 名字,…] [--out DIR]
只有 hjvc 走 wasm 解码并做 0px 校验；其余走 WebCodecs（有损 4:2:0 的不像素精确，只比耗时与字节）。"""
import argparse, glob, json, os, subprocess, sys, time, urllib.request, statistics as st

HERE = os.path.dirname(os.path.abspath(__file__)); HJ = os.path.dirname(HERE)
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.expanduser("~/.cache/mm2/target"))
FF = "ffmpeg -v error -f rawvideo -pix_fmt rgba -s {W}x{H} -r 60 -i -"
RNDRS = {
    "hjvc":            dict(rndr="", page="hjvc", codec=""),
    "av1-svt-420":     dict(rndr="cmd:ivf:" + FF + " -c:v libsvtav1 -pix_fmt yuv420p -preset 10 -crf 30 -g 9999 -svtav1-params lp=1:pred-struct=1 -f ivf -flush_packets 1 -", page="webcodecs", codec="av01.0.04M.08"),
    "vp9-420":         dict(rndr="cmd:ivf:" + FF + " -c:v libvpx-vp9 -pix_fmt yuv420p -deadline realtime -cpu-used 8 -lag-in-frames 0 -crf 30 -b:v 0 -g 9999 -f ivf -flush_packets 1 -", page="webcodecs", codec="vp09.00.10.08"),
    "av1-aom-444-lossless": dict(rndr="cmd:ivf:" + FF + " -c:v libaom-av1 -pix_fmt gbrp -usage realtime -cpu-used 8 -lag-in-frames 0 -threads 1 -g 9999 -aom-params lossless=1:tune-content=screen -f ivf -flush_packets 1 -", page="webcodecs", codec="av01.1.04M.08"),
}

def get(port, path, to=5):
    try: return json.load(urllib.request.urlopen(f"http://localhost:{port}{path}", timeout=to))
    except Exception: return None

def pct(v, p):
    s = sorted(v); return s[min(len(s) - 1, int(p * len(s)))] if s else None

def run_one(name, spec, trace, watch, fps, port, verify=False):
    env = dict(os.environ, REPLAY=trace, REPLAY_FPS=str(fps), CARGO_TARGET_DIR=TARGET)
    if verify: env["RNDR_VERIFY"] = "1"
    if spec["rndr"]: env["RNDR"] = spec["rndr"]
    mock = subprocess.Popen([f"{TARGET}/release/examples/mock_b", str(port), f"{HJ}/viewer/web"], env=env, stdout=subprocess.DEVNULL, stderr=open(f"/tmp/mm2/rndr-{name}.log", "w"))
    try:
        time.sleep(1); os.makedirs("/tmp/mm2", exist_ok=True); open(f"/tmp/mm2/token.{port}", "w").write("ab" * 32)
        extra = f"&trace=1&watch={watch}&rndr={spec['page']}" + ("&verify=1" if verify else "") + (f"&codec={spec['codec']}" if spec["codec"] else "")
        r = subprocess.run([f"{HJ}/e2e/run.py", "--port", str(port), "--app", "demo", "--auto", "watch", "--w", "540", "--h", "1200", "--dpi", "240", "--timeout", str(watch // 1000 + 40)] + ([] if verify else ["--no-verify"]),
                           env=dict(os.environ, HJ_URL_EXTRA=extra), capture_output=True, text=True)
        s = get(port, "/stats") or {}; fr = get(port, "/frames") or {}
        rep = s.get("report") or {}; tr = rep.get("trace") or {}
        rx = tr.get("rx") or []
        if tr.get("errs"): print("页面错误:", name, tr["errs"][:3], file=sys.stderr)
        if not rx: return dict(name=name, error="没有收到帧；页面错误：" + "; ".join(tr.get("errs") or ["无"][:2]) + " | " + (r.stdout + r.stderr)[-200:])
        dec = [c["dec"] - c["t0"] for c in rx if "dec" in c]; pnt = [c["paint"] - c["dec"] for c in rx if "paint" in c]
        t = [c["paint"] for c in rx]; span = (t[-1] - t[0]) / 1000 if len(t) > 1 else 1
        col = {c: i for i, c in enumerate(fr.get("cols", []))}; rows = fr.get("rows", [])
        enc = [row[col["enc_us"]] / 1000 for row in rows] if rows else []
        return dict(name=name, frames=len(rx), per_s=round(len(rx) / span, 1), bytes_mean=round(st.mean(c["bytes"] for c in rx)),
                    dec_p50=round(pct(dec, .5), 2), dec_p95=round(pct(dec, .95), 2), paint_p50=round(pct(pnt, .5), 2), paint_p95=round(pct(pnt, .95), 2),
                    enc_p50=round(pct(enc, .5), 2) if enc else None, enc_p95=round(pct(enc, .95), 2) if enc else None,
                    verify=[s.get("verify_ok"), s.get("verify_bad"), s.get("verify_lost")])
    finally:
        mock.terminate(); mock.wait()

if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--trace", default=glob.glob(os.path.expanduser("~/corpus/trace/*/com.android.settings/drag3s/*"))[0])
    ap.add_argument("--watch", type=int, default=10000); ap.add_argument("--fps", type=int, default=30); ap.add_argument("--only", default=""); ap.add_argument("--out", default=""); ap.add_argument("--verify", action="store_true", help="页面读回画布像素算哈希，B 端比对：测外部编码器在浏览器里是否像素精确（耗时因 getImageData 偏大，不要和耗时轮混用）")
    a = ap.parse_args(); os.makedirs("/tmp/mm2", exist_ok=True)
    res = []
    for i, (n, sp) in enumerate(RNDRS.items()):
        if a.only and n not in a.only.split(","): continue
        r = run_one(n, sp, a.trace, a.watch, a.fps, 18200 + i, a.verify); res.append(r); print(json.dumps(r, ensure_ascii=False), flush=True)
    L = ["| rndr | 页面收帧 | 帧/s | 平均字节/帧 | B 编码 ms P50 / P95 | 浏览器解码 ms P50 / P95 | 上传(drawImage/putImageData) ms P50 / P95 | 0px 校验 ok/坏/丢 |", "|---|---:|---:|---:|---:|---:|---:|---|"]
    for r in res:
        if "error" in r: L.append(f"| {r['name']} | 失败：{r['error'][:80]} | | | | | | |"); continue
        L.append(f"| {r['name']} | {r['frames']} | {r['per_s']} | {r['bytes_mean']} | {r['enc_p50']} / {r['enc_p95']} | {r['dec_p50']} / {r['dec_p95']} | {r['paint_p50']} / {r['paint_p95']} | {r['verify'] if (r['name'] == 'hjvc' or a.verify) else '—（未校验）'} |")
    print("\n".join(L))
    if a.out: open(a.out, "w").write("\n".join(L) + "\n"); json.dump(res, open(a.out + ".json", "w"), ensure_ascii=False, indent=1)
