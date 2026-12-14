#!/usr/bin/env python3
"""cmp 编码方案对照（goal-cmp §1 / §4）：同一批 trace 帧流，活镜 hjvc 与「调包」的外部编码器逐一比 字节 / 编码·解码 CPU / 像素精确。
外部编码器都是命令行进程（ffmpeg / aomenc 系）：`hj-bench --emit` 吐原始帧 → 编码进程 → 文件；解码进程 → `hj-bench --verify-raw` 逐帧比对并算 PSNR。
每个 (方案, trace) 结果缓存到 results.json，重跑只补缺的。CPU 时间取子进程的 rusage（wait4），不含 hj-bench 吐帧与比对的开销；
多任务并行跑（--jobs），所以 CPU 时间含缓存 / 内存带宽争用，只作相对比较。
用法: cmp_codecs.py run [--subset drag3s|all] [--codecs 正则] [--jobs N]   |   cmp_codecs.py table [--out FILE]"""
import argparse, json, os, re, shlex, subprocess, sys, threading, time, glob
from concurrent.futures import ThreadPoolExecutor, as_completed

HERE = os.path.dirname(os.path.abspath(__file__))
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.expanduser("~/.cache/mm2/target"))
BENCH = f"{TARGET}/release/hj-bench"
CORPUS = os.path.expanduser(os.environ.get("CORPUS", "~/corpus/trace"))
WORK = os.path.expanduser(os.environ.get("CMPWORK", "~/.cache/mm2/tmp/cmpcodecs"))
RESULTS = f"{WORK}/results.json"

VVENC = os.path.expanduser("~/.cache/mm2/vvc/bin/vvencapp")   # 源码编译（fraunhoferhhi/vvenc、vvdec），用户目录，不在 PATH
VVDEC = os.path.expanduser("~/.cache/mm2/src/vvdec/bin/release-static/vvdecapp")
RAW_IN = "ffmpeg -v error -f rawvideo -pix_fmt {FMT} -s {W}x{H} -r 30 -i -"   # FMT 按方案取：编码器原生吃什么就喂什么，省掉 ffmpeg 里的格式转换（rgba 是默认）
RAW_OUT = "ffmpeg -v error {DECIN} -f rawvideo -pix_fmt {FMT} -"
X = lambda grp, label, enc, dec, ext, **kw: dict(grp=grp, label=label, enc=enc, dec=dec, ext=ext, **kw)
# 分组：exact = 必须逐帧 0px；lossy = 非像素精确（报 PSNR）；image = 整帧独立编码（抽样估算）
CODECS = {
    # ---- 活镜与无运动脏区基线（进程内，hj-bench 自己出数）----
    "hjvc-q0":   dict(grp="exact", label="活镜 hjvc 全无损（Q0）", kind="hjvc", params="lossy_q=0,refine_q=0"),
    "hjvc-q60":  dict(grp="exact", label="活镜 hjvc 默认（Q60 + 停稳 Exact）", kind="hjvc", params="lossy_q=60,refine_q=0"),
    "rect-lz4":    dict(grp="exact", label="脏区 + LZ4（无运动补偿）", kind="rect", comp="lz4"),
    "rect-zstd1":  dict(grp="exact", label="脏区 + zstd1（无运动补偿）", kind="rect", comp="zstd1"),
    "rect-zstd3":  dict(grp="exact", label="脏区 + zstd3（无运动补偿）", kind="rect", comp="zstd3"),
    "rect-zstd9":  dict(grp="exact", label="脏区 + zstd9（无运动补偿）", kind="rect", comp="zstd9"),
    # ---- 视频编码器，RGB 无损（4:4:4，gbrp / rgb）----
    "x264rgb-ultrafast": X("exact", "x264 RGB 无损 ultrafast", RAW_IN + " -c:v libx264rgb -preset ultrafast -qp 0 -threads 1 -f h264 {OUT}", RAW_OUT, "h264", dec_in="-f h264 -i {IN}", fmt="bgr24"),
    "x264rgb-veryfast":  X("exact", "x264 RGB 无损 veryfast",  RAW_IN + " -c:v libx264rgb -preset veryfast -qp 0 -threads 1 -f h264 {OUT}", RAW_OUT, "h264", dec_in="-f h264 -i {IN}", fmt="bgr24"),
    "x264rgb-medium":    X("exact", "x264 RGB 无损 medium",    RAW_IN + " -c:v libx264rgb -preset medium -qp 0 -threads 1 -f h264 {OUT}", RAW_OUT, "h264", dec_in="-f h264 -i {IN}", fmt="bgr24"),
    "x265-veryfast":     X("exact", "x265 无损 veryfast（HEVC，无 SCC 工具）", RAW_IN + " -c:v libx265 -pix_fmt gbrp -preset veryfast -x265-params lossless=1:frame-threads=1:pools=1:log-level=error -f hevc {OUT}", RAW_OUT, "hevc", dec_in="-f hevc -i {IN}", fmt="gbrp"),
    "x265-medium":       X("exact", "x265 无损 medium（HEVC，无 SCC 工具）",   RAW_IN + " -c:v libx265 -pix_fmt gbrp -preset medium -x265-params lossless=1:frame-threads=1:pools=1:log-level=error -f hevc {OUT}", RAW_OUT, "hevc", dec_in="-f hevc -i {IN}", fmt="gbrp"),
    "av1-default":       X("exact", "AV1 无损（libaom，默认内容，无屏幕工具）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -aom-params lossless=1 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", fmt="gbrp"),
    "av1-screen":        X("exact", "AV1 无损 + 屏幕内容工具（Palette + IntraBC）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -aom-params lossless=1:tune-content=screen -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", fmt="gbrp"),
    "av1-screen-nopal":  X("exact", "AV1 屏幕内容，关 Palette（只留 IntraBC）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -aom-params lossless=1:tune-content=screen:enable-palette=0 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", fmt="gbrp"),
    "av1-screen-noibc":  X("exact", "AV1 屏幕内容，关 IntraBC（只留 Palette）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -aom-params lossless=1:tune-content=screen:enable-intrabc=0 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", fmt="gbrp"),
    "av1-rt8-screen":    X("exact", "AV1 无损实时档 cpu-used 8 + 屏幕内容工具", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -usage realtime -cpu-used 8 -lag-in-frames 0 -threads 1 -g 9999 -aom-params lossless=1:tune-content=screen -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", fmt="gbrp"),
    "av1-rt5-screen":    X("exact", "AV1 无损实时档 cpu-used 5 + 屏幕内容工具", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -usage realtime -cpu-used 5 -lag-in-frames 0 -threads 1 -g 9999 -aom-params lossless=1:tune-content=screen -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", fmt="gbrp"),
    "ffv1":              X("exact", "FFV1（纯帧内无损视频，参照）", RAW_IN + " -c:v ffv1 -pix_fmt bgr0 -level 3 -g 1 -threads 1 -f matroska {OUT}", RAW_OUT, "mkv", dec_in="-i {IN}"),
    # ---- 整帧独立编码的图像格式（抽样 1/24，估算全量）----
    "img-png":   X("image", "PNG（整帧，zlib 6）",           RAW_IN + " -c:v png -compression_level 6 -f image2pipe {OUT}", RAW_OUT, "bin", dec_in="-f image2pipe -c:v png -i {IN}", stride=24),
    "img-webp":  X("image", "WebP lossless（整帧）",         RAW_IN + " -c:v libwebp -lossless 1 -compression_level 4 -f image2pipe {OUT}", RAW_OUT, "bin", dec_in="-f image2pipe -c:v webp -i {IN}", stride=24),
    "img-jxl":   X("image", "JPEG XL lossless（整帧，effort 3）", RAW_IN + " -c:v libjxl -distance 0 -effort 3 -modular 1 -f image2pipe {OUT}", RAW_OUT, "bin", dec_in="-f image2pipe -i {IN}", stride=24),
    "av1i-screen":      X("image", "AV1 全帧内 + 屏幕工具（Palette + IntraBC）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -g 1 -lag-in-frames 0 -aom-params lossless=1:tune-content=screen -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", stride=12, fmt="gbrp"),
    "av1i-screen-noibc": X("image", "AV1 全帧内，关 IntraBC（只留 Palette）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -g 1 -lag-in-frames 0 -aom-params lossless=1:tune-content=screen:enable-intrabc=0 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", stride=12, fmt="gbrp"),
    "av1i-screen-nopal": X("image", "AV1 全帧内，关 Palette（只留 IntraBC）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -g 1 -lag-in-frames 0 -aom-params lossless=1:tune-content=screen:enable-palette=0 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", stride=12, fmt="gbrp"),
    "av1i-screen-none":  X("image", "AV1 全帧内，Palette 与 IntraBC 都关", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 6 -threads 1 -g 1 -lag-in-frames 0 -aom-params lossless=1:tune-content=screen:enable-palette=0:enable-intrabc=0 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", stride=12, fmt="gbrp"),
    "av1i2-screen":      X("image", "AV1 全帧内 cpu-used 2 + Palette + IntraBC（慢档）", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 2 -threads 1 -g 1 -lag-in-frames 0 -aom-params lossless=1:tune-content=screen -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", stride=48, fmt="gbrp"),
    "av1i2-screen-noibc": X("image", "AV1 全帧内 cpu-used 2，关 IntraBC", RAW_IN + " -c:v libaom-av1 -pix_fmt gbrp -cpu-used 2 -threads 1 -g 1 -lag-in-frames 0 -aom-params lossless=1:tune-content=screen:enable-intrabc=0 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}", stride=48, fmt="gbrp"),
    # ---- 有损 / 硬件视频（scrcpy 一类的低延迟显示；非像素精确，报 PSNR）----
    "x264-420-crf18":  X("lossy", "x264 4:2:0 crf18 zerolatency", RAW_IN + " -c:v libx264 -pix_fmt yuv420p -preset veryfast -tune zerolatency -crf 18 -threads 1 -f h264 {OUT}", RAW_OUT, "h264", dec_in="-f h264 -i {IN}"),
    "x264-420-crf23":  X("lossy", "x264 4:2:0 crf23 zerolatency", RAW_IN + " -c:v libx264 -pix_fmt yuv420p -preset veryfast -tune zerolatency -crf 23 -threads 1 -f h264 {OUT}", RAW_OUT, "h264", dec_in="-f h264 -i {IN}"),
    "x265-420-crf22":  X("lossy", "x265 4:2:0 crf22 veryfast", RAW_IN + " -c:v libx265 -pix_fmt yuv420p -preset veryfast -crf 22 -x265-params frame-threads=1:pools=1:log-level=error -f hevc {OUT}", RAW_OUT, "hevc", dec_in="-f hevc -i {IN}"),
    "svtav1-420-crf30": X("lossy", "SVT-AV1 4:2:0 crf30 preset8", RAW_IN + " -c:v libsvtav1 -pix_fmt yuv420p -preset 8 -crf 30 -svtav1-params lp=1 -f ivf {OUT}", RAW_OUT, "ivf", dec_in="-f ivf -i {IN}"),
    "vvc-420-qp27": X("lossy", "VVC（vvenc faster）4:2:0 qp27", RAW_IN + " -pix_fmt yuv420p -f rawvideo - | " + VVENC + " -i - -s {W}x{H} -r 30 --preset faster -q 27 -t 1 -o {OUT} > /dev/null 2>&1", "{VVDEC} -b {IN} -o - 2>/dev/null | ffmpeg -v error -f rawvideo -pix_fmt yuv420p10le -s {W}x{H} -i - -f rawvideo -pix_fmt {FMT} -", "vvc", dec_in="", dec_null="{VVDEC} -b {IN} -o /dev/null > /dev/null 2>&1"),
    "vvc-420-qp22": X("lossy", "VVC（vvenc faster）4:2:0 qp22", RAW_IN + " -pix_fmt yuv420p -f rawvideo - | " + VVENC + " -i - -s {W}x{H} -r 30 --preset faster -q 22 -t 1 -o {OUT} > /dev/null 2>&1", "{VVDEC} -b {IN} -o - 2>/dev/null | ffmpeg -v error -f rawvideo -pix_fmt yuv420p10le -s {W}x{H} -i - -f rawvideo -pix_fmt {FMT} -", "vvc", dec_in="", dec_null="{VVDEC} -b {IN} -o /dev/null > /dev/null 2>&1"),
    "h264-nvenc-cq23": X("lossy", "NVENC H.264 cq23（GPU 硬件）", RAW_IN + " -c:v h264_nvenc -pix_fmt yuv420p -preset p4 -tune ll -rc vbr -cq 23 -b:v 0 -f h264 {OUT}", RAW_OUT, "h264", dec_in="-f h264 -i {IN}"),
}

lock = threading.Lock()

def traces(subset):
    out = []
    for m in sorted(glob.glob(f"{CORPUS}/*/*/*/*/manifest.json")):
        d = os.path.dirname(m); p = d.split("/")
        app, kind = p[-3], p[-2]
        if subset != "all" and kind not in subset.split(","): continue
        mj = json.load(open(m)); out.append(dict(dir=d, name=f"{app}/{kind}/{p[-1]}", app=app.split(".")[-1], kind=kind, w=mj["w"], h=mj["h"]))
    return out

def sh(cmd, **kw): return subprocess.Popen(cmd, shell=isinstance(cmd, str), **kw)

def wait4(p):
    _, st, ru = os.wait4(p.pid, 0)
    p.returncode = os.waitstatus_to_exitcode(st)
    return ru.ru_utime + ru.ru_stime

def run_external(c, t, tag):
    stride = c.get("stride", 1); fmt = c.get("fmt", "rgba")
    out = f"{WORK}/{tag}.{c['ext']}"
    emit = sh([BENCH, "--emit", t["dir"], "--stride", str(stride), "--raw-fmt", fmt], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    enc = sh(c["enc"].format(W=t["w"], H=t["h"], OUT=out, FMT=fmt), stdin=emit.stdout, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    emit.stdout.close()
    enc_cpu = wait4(enc); err = enc.stderr.read().decode()[-300:]; emit.wait()
    if enc.returncode != 0 or not os.path.exists(out): return dict(error=f"enc rc={enc.returncode}: {err}")
    size = os.path.getsize(out)
    # 解码耗时：只解不转（-f null），与校验那一遍分开测
    dt = sh(c["dec_null"].format(IN=out, VVDEC=VVDEC) if "dec_null" in c else "ffmpeg -v error {} -f null -".format(c["dec_in"].format(IN=out)), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    dec_cpu = wait4(dt)
    dec = sh(c["dec"].format(DECIN=c["dec_in"].format(IN=out), FMT=fmt, W=t["w"], H=t["h"], IN=out, VVDEC=VVDEC), stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    ver = sh([BENCH, "--verify-raw", t["dir"], "--stride", str(stride), "--raw-fmt", fmt], stdin=dec.stdout, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    dec.stdout.close()
    vout = ver.stdout.read().decode(); wait4(dec); ver.wait(); os.remove(out)
    try: v = json.loads(vout)
    except Exception: return dict(error=f"verify: {vout[:100]} {dec.stderr.read().decode()[-200:]}")
    return dict(bytes=size, frames=v["frames"], decoded=v["decoded"], mismatch=v["mismatch"], psnr_mean=v["psnr_mean"], psnr_min=v["psnr_min"], enc_cpu_s=enc_cpu, dec_cpu_s=dec_cpu, stride=stride)

def run_hjvc(c, t, tag):
    d = f"{WORK}/{tag}"; os.makedirs(d, exist_ok=True)
    env = dict(os.environ, HJ_PARAMS=c["params"])
    p = subprocess.run([BENCH, "--jobs", "1", "--out", d, t["dir"]], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    r = json.load(open(f"{d}/report.json"))[0]; tm = json.load(open(f"{d}/timing.json"))[t["name"]]
    return dict(bytes=r["bytes"], frames=r["frames"], decoded=r["frames"], mismatch=r.get("fails", 0), psnr_mean=99.0, psnr_min=99.0,
                enc_cpu_s=tm["enc_us"] / 1e6, dec_cpu_s=tm["dec_us"] / 1e6, stride=1)

def run_rect(c, t, tag):
    o = subprocess.run([BENCH, "--rect", c["comp"], t["dir"]], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout.decode().strip().splitlines()[-1]
    j = json.loads(o)
    return dict(bytes=j["bytes"], frames=j["frames"], decoded=j["frames"], mismatch=j["mismatch"], psnr_mean=99.0, psnr_min=99.0, enc_cpu_s=j["enc_us"] / 1e6, dec_cpu_s=j["dec_us"] / 1e6, stride=1)

def task(cid, t):
    c = CODECS[cid]; tag = f"{cid}.{t['app']}.{t['kind']}"
    t0 = time.time()
    try:
        r = run_hjvc(c, t, tag) if c.get("kind") == "hjvc" else run_rect(c, t, tag) if c.get("kind") == "rect" else run_external(c, t, tag)
    except Exception as e:
        r = dict(error=repr(e))
    r["wall_s"] = round(time.time() - t0, 1)
    return cid, t["name"], r

def load(path=None):
    path = path or RESULTS
    return json.load(open(path)) if os.path.exists(path) else {}

def cmd_run(a):
    os.makedirs(WORK, exist_ok=True)
    res = load(); ts = traces(a.subset); todo = []
    for cid in CODECS:
        if a.codecs and not re.search(a.codecs, cid): continue
        for t in ts:
            if f"{cid}|{t['name']}" not in res or "error" in res[f"{cid}|{t['name']}"]: todo.append((cid, t))
    # 慢的先排，尾部更短
    todo.sort(key=lambda x: -(CODECS[x[0]].get("kind") is None))
    print(f"{len(todo)} 个任务，{a.jobs} 并行", file=sys.stderr)
    with ThreadPoolExecutor(a.jobs) as ex:
        futs = [ex.submit(task, cid, t) for cid, t in todo]
        for i, f in enumerate(as_completed(futs), 1):
            cid, name, r = f.result()
            with lock:
                res[f"{cid}|{name}"] = r
                json.dump(res, open(RESULTS, "w"), ensure_ascii=False)
            msg = r.get("error") or f"{r['bytes']/1e6:.2f} MB 错{r['mismatch']} enc {r['enc_cpu_s']:.1f}s"
            print(f"[{i}/{len(futs)}] {cid:18s} {name.split('/')[0].split('.')[-1]}/{name.split('/')[1]:7s} {msg} ({r['wall_s']}s)", file=sys.stderr)

def build_rows(res=None):
    res = res if res is not None else load(); ts = traces("all"); apps = []
    for t in ts:
        if t["app"] not in apps: apps.append(t["app"])
    lines = []
    def row(cid):
        c = CODECS[cid]; rs = [(t, res.get(f"{cid}|{t['name']}")) for t in ts]
        rs = [(t, r) for t, r in rs if r and "error" not in r]
        if not rs: return None
        stride = rs[0][1].get("stride", 1); per_app = {x: 0.0 for x in apps}; cnt = {x: 0 for x in apps}; enc = dec = 0.0; bad = 0; psnr = []; fr_done = 0
        need = {x: sum(1 for t in ts if t["app"] == x) for x in apps}
        for t, r in rs:
            per_app[t["app"]] += r["bytes"] * r.get("stride", 1); cnt[t["app"]] += 1
            fr_done += r["frames"]; enc += r["enc_cpu_s"]; dec += r["dec_cpu_s"]; bad += r["mismatch"]; psnr.append(r["psnr_mean"])
        full = all(cnt[x] == need[x] for x in apps)
        for x in apps:
            if cnt[x] != need[x]: per_app[x] = None
        extra = "" if full else "（缺：" + "、".join(x for x in apps if per_app[x] is None) + "）"
        return dict(cid=cid, label=c["label"] + extra + (f"，抽样 1/{stride}" if stride > 1 else ""), per_app=per_app, total=sum(per_app.values()) if full else None, enc_ms=enc / max(1, fr_done) * 1e3, dec_ms=dec / max(1, fr_done) * 1e3, bad=bad, psnr=sum(psnr) / len(psnr))
    base = row("hjvc-q0")
    groups = {}
    for grp in ("exact", "image", "lossy"):
        groups[grp] = [r for r in (row(c) for c in CODECS if CODECS[c]["grp"] == grp) if r]
    return apps, base, groups

TITLES = {"exact": "像素精确（逐帧 0px）", "image": "整帧独立的图像格式与 AV1 帧内工具（抽样估算，非帧间）", "lossy": "有损 / 硬件视频（非像素精确，4:2:0）"}

def cmd_table(a):
    apps, base, groups = build_rows()
    lines = []
    for grp in ("exact", "image", "lossy"):
        rows = groups[grp]
        if not rows: continue
        lines += [f"### {TITLES[grp]}", "", "| 方案 | " + " | ".join(f"{x} (MB)" for x in apps) + " | **合计 (MB)** | 相对活镜 Q0 | 编码 ms/帧 | 解码 ms/帧 | " + ("PSNR dB |" if grp == "lossy" else "错帧 |"), "|---|" + "---:|" * (len(apps) + 3) + "---:|---:|"]
        for r in rows:
            rel = f"{r['total'] / base['total']:.2f}×" if base and r["total"] else "—"
            last = f"{r['psnr']:.1f}" if grp == "lossy" else (str(r["bad"]) if r["bad"] == 0 else f"**{r['bad']} ✘**")
            lines.append(f"| {r['label']} | " + " | ".join("—" if r['per_app'][x] is None else f"{r['per_app'][x] / 1e6:.2f}" for x in apps) + f" | **{'—' if r['total'] is None else format(r['total'] / 1e6, '.2f')}** | {rel} | {r['enc_ms']:.2f} | {r['dec_ms']:.2f} | {last} |")
        lines.append("")
    out = "\n".join(lines); print(out)
    if a.out: open(a.out, "w").write(out + "\n")

def cmd_timing(a):
    """串行计时轮（--jobs 1 跑出来的 results）：按方案汇总 CPU ms/帧，不要求四个应用齐全。"""
    res = load(); ts = {t["name"]: t for t in traces("all")}; rows = []
    for cid, c in CODECS.items():
        rs = [r for k, r in res.items() if k.split("|")[0] == cid and "error" not in r]
        if not rs: continue
        fr = sum(r["frames"] for r in rs); byt = sum(r["bytes"] * r.get("stride", 1) for r in rs); frs = sum(r["frames"] * r.get("stride", 1) for r in rs)
        rows.append((c["label"], len(rs), byt / frs, sum(r["enc_cpu_s"] for r in rs) / fr * 1e3, sum(r["dec_cpu_s"] for r in rs) / fr * 1e3))
    out = ["| 方案 | 条数 | 平均字节/帧 | 编码 CPU ms/帧 | 解码 CPU ms/帧 |", "|---|---:|---:|---:|---:|"] + [f"| {l} | {n} | {b:,.0f} | {e:.2f} | {d:.2f} |" for l, n, b, e, d in rows]
    print("\n".join(out))
    if a.out: open(a.out, "w").write("\n".join(out) + "\n")

def cmd_readme(a):
    """类似 hjvc/README.md 里 x264 对比的小表：行 = 应用，列 = 方案。带宽用全语料；耗时用串行轮（drag3s）。"""
    res = load(); ser = load(os.path.expanduser("~/.cache/mm2/tmp/cmpcodecs-serial/results.json")); ts = traces("all")
    apps = []
    for t in ts:
        if t["app"] not in apps: apps.append(t["app"])
    BW = [("x264 RGB 无损 medium", "x264rgb-medium"), ("x264 RGB 无损 veryfast", "x264rgb-veryfast"), ("x265 无损 medium", "x265-medium"), ("AV1 无损 + 屏幕工具（慢档）", "av1-screen"), ("AV1 无损实时档", "av1-rt8-screen"), ("**活镜全无损**", "hjvc-q0"), ("**活镜默认配置**", "hjvc-q60")]
    def per_app(r, cid):
        out = {x: 0.0 for x in apps}
        for t in ts:
            v = r.get(f"{cid}|{t['name']}")
            if not v or "error" in v: return None
            out[t["app"]] += v["bytes"] * v.get("stride", 1)
        return out
    cols = [(n, per_app(res, c)) for n, c in BW]
    L = ["**带宽（MB，全语料 16 条 trace 合计，像素精确）**", "", "| App | " + " | ".join(n for n, _ in cols) + " |", "|---|" + "---:|" * len(cols)]
    for x in apps: L.append(f"| {x} | " + " | ".join("—" if v is None else f"{v[x] / 1e6:.2f}" for _, v in cols) + " |")
    L.append("| **合计** | " + " | ".join("—" if v is None else f"**{sum(v.values()) / 1e6:.2f}**" for _, v in cols) + " |")
    L.append("| 相对活镜全无损 | " + " | ".join("—" if v is None else f"{sum(v.values()) / sum(cols[5][1].values()):.2f}×" for _, v in cols) + " |")
    TM = [("**活镜全无损**", "hjvc-q0"), ("**活镜默认**", "hjvc-q60"), ("x264 RGB veryfast", "x264rgb-veryfast"), ("x264 RGB medium", "x264rgb-medium"), ("x265 无损 medium", "x265-medium"), ("AV1 屏幕工具（慢档）", "av1-screen"), ("AV1 实时档", "av1-rt8-screen")]
    def ms(cid, app, kind):
        v = [r for k, r in ser.items() if k.split("|")[0] == cid and f"/{app}" not in "" and r and "error" not in r and k.split("|")[1].split("/")[0].split(".")[-1] == app]
        if not v: return None
        return sum(r[kind] for r in v) / sum(r["frames"] for r in v) * 1e3
    for title, kind in (("编码 CPU（ms/帧，串行，drag3s，桌面 i7-14650HX 单线程；不是手机）", "enc_cpu_s"), ("解码 CPU（ms/帧，串行；活镜是原生 Rust，其余是 `ffmpeg -f null`）", "dec_cpu_s")):
        L += ["", f"**{title}**", "", "| App | " + " | ".join(n for n, _ in TM) + " |", "|---|" + "---:|" * len(TM)]
        for x in apps: L.append(f"| {x} | " + " | ".join("—" if ms(c, x, kind) is None else f"{ms(c, x, kind):.2f}" for _, c in TM) + " |")
    LS = [("x264 4:2:0 crf18", "x264-420-crf18"), ("x264 4:2:0 crf23", "x264-420-crf23"), ("x265 4:2:0 crf22", "x265-420-crf22"), ("SVT-AV1 crf30", "svtav1-420-crf30"), ("VVC vvenc qp22", "vvc-420-qp22"), ("VVC vvenc qp27", "vvc-420-qp27"), ("NVENC H.264 cq23", "h264-nvenc-cq23")]
    cl = [(n, per_app(res, c), c) for n, c in LS]
    L += ["", "**有损 / 硬件视频（MB 与 PSNR，4:2:0，非像素精确；对照活镜全无损）**", "", "| App | " + " | ".join(n for n, _, _ in cl) + " | 活镜全无损 |", "|---|" + "---:|" * (len(cl) + 1)]
    for x in apps: L.append(f"| {x} | " + " | ".join("—" if v is None else f"{v[x] / 1e6:.2f}" for _, v, _ in cl) + f" | {cols[5][1][x] / 1e6:.2f} |")
    L.append("| **合计** | " + " | ".join("—" if v is None else f"**{sum(v.values()) / 1e6:.2f}**" for _, v, _ in cl) + f" | **{sum(cols[5][1].values()) / 1e6:.2f}** |")
    def psnr(c):
        v = [r["psnr_mean"] for k, r in res.items() if k.split("|")[0] == c and "error" not in r]
        return sum(v) / len(v) if v else None
    L.append("| PSNR dB | " + " | ".join("—" if psnr(c) is None else f"{psnr(c):.1f}" for _, _, c in cl) + " | ∞（0px） |")
    out = "\n".join(L); print(out)
    if a.out: open(a.out, "w").write(out + "\n")

if __name__ == "__main__":
    ap = argparse.ArgumentParser(); sp = ap.add_subparsers(dest="cmd", required=True)
    r = sp.add_parser("run"); r.add_argument("--subset", default="all"); r.add_argument("--codecs", default=""); r.add_argument("--jobs", type=int, default=6)
    t = sp.add_parser("table"); t.add_argument("--out", default="")
    m = sp.add_parser("timing"); m.add_argument("--out", default="")
    rd = sp.add_parser("readme"); rd.add_argument("--out", default="")
    a = ap.parse_args(); {"run": cmd_run, "table": cmd_table, "timing": cmd_timing, "readme": cmd_readme}[a.cmd](a)
