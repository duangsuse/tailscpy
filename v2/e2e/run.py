#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""端到端：B 上守护进程（daemon/run.sh 已起）+ 查看器页面自动脚本，量 触摸→画面 延迟，逐帧 0px 校验。
用法: e2e/run.py --app com.miui.calculator --auto calc [--phone A序列号] [--w 540 --h 1200 --dpi 240] [--timeout 120]
  默认用 PC 无头 Chrome；--phone 则经 `adb -s A reverse` 让 A 手机的 Chrome 打开（A 端 localhost:端口 → PC:端口 → adb forward → B）。
白名单之外的 App 服务端会拒绝。结果取自 B 的 GET /stats（含页面 POST 的 /report）。"""
import argparse, json, os, re, shutil, subprocess, sys, tempfile, time, urllib.request

ap = argparse.ArgumentParser()
ap.add_argument("--app", default="com.miui.calculator"); ap.add_argument("--auto", default="calc", choices=["calc", "scroll", "fling", "wheel", "back", "canvas", "drag3s", "keys"])   # mm1 查看器支持的脚本
ap.add_argument("--port", type=int, default=int(os.environ.get("MM2_PORT", "8765"))); ap.add_argument("--phone", default="")
ap.add_argument("--w", type=int, default=540); ap.add_argument("--h", type=int, default=1200); ap.add_argument("--dpi", type=int, default=240)
ap.add_argument("--serial", default=""); ap.add_argument("--fps", type=int, default=0); ap.add_argument("--no-verify", action="store_true"); ap.add_argument("--timeout", type=int, default=120); ap.add_argument("--hold", type=int, default=0, help="报告后保持会话 N 秒（便于另开终端 screencap 对照）")
ap.add_argument("--rec", action="store_true", help="录语料：会话开始即录编码输入帧（带时间戳），结束后拉回 --corpus/trace/<设备>/<包>/<场景>/<批次>/")
ap.add_argument("--corpus", default=os.path.expanduser("~/corpus"))
a = ap.parse_args()
try: tok = open(os.path.join(os.environ.get("MM2_RUN", "/tmp/mm2"), f"token.{a.port}")).read().strip()
except OSError: tok = ""
try: dev_mode = json.load(urllib.request.urlopen(f"http://localhost:{a.port}/info", timeout=3)).get("dev")
except Exception: dev_mode = False
if dev_mode: tok = ""   # 开发模式的 host 不要令牌
base = f"http://{os.environ.get('HJ_HOST', 'localhost')}:{a.port}"  # HJ_HOST=设备网络地址：S5 同网段 A/B（页面从那里加载，WT 也连那里）
def stats():
    try: return json.load(urllib.request.urlopen(base + "/stats", timeout=3))
    except Exception as e: return None
if stats() is None: sys.exit("B 上的守护进程没起（先 daemon/run.sh <B序列号>）")
urllib.request.urlopen(urllib.request.Request(base + "/report", data=b"null", method="POST"), timeout=3)   # 清掉上一轮的旧报告
q = (f"t={tok}&" if tok else "") + f"app={a.app}&w={a.w}&h={a.h}&dpi={a.dpi}&fps={a.fps}&auto={a.auto}" + ("" if a.no_verify else "&verify=1") + os.environ.get("HJ_URL_EXTRA", "")
url = f"{base}/?{q}"
cleanup = []
rec_dev = None
if a.rec:
    ser = a.serial or os.environ.get("B") or os.environ.get("ANDROID_SERIAL") or subprocess.run("adb devices | awk 'NR>1 && $2==\"device\"{print $1; exit}'", shell=True, capture_output=True, text=True).stdout.strip()
    sh = lambda c: subprocess.run(["adb", "-s", ser, "shell", c], capture_output=True, text=True).stdout.strip()
    dev = re.sub(r"[^A-Za-z0-9]+", "-", sh("getprop ro.product.manufacturer") + "-" + sh("getprop ro.product.model")).lower().strip("-")
    batch = time.strftime("%Y%m%d-%H%M%S")
    rec_remote = f"{os.environ.get('MM2DIR', '/data/local/tmp/mm2')}/rec/{a.app}-{a.auto}-{batch}"
    rec_local = os.path.join(a.corpus, "trace", dev, a.app, a.auto, batch)
    r_ = urllib.request.urlopen(urllib.request.Request(f"{base}/rec/start?dir={rec_remote}&scenario={a.auto}", data=b"", method="POST"), timeout=3)
    print(f"录制：{r_.status} → {rec_remote}")
if a.phone:
    adb = ["adb", "-s", a.phone]
    subprocess.run(adb + ["reverse", f"tcp:{a.port}", f"tcp:{a.port}"], check=True, capture_output=True)
    cleanup.append(lambda: subprocess.run(adb + ["reverse", "--remove", f"tcp:{a.port}"], capture_output=True))
    subprocess.run(adb + ["shell", "input", "keyevent", "KEYCODE_WAKEUP"], capture_output=True)
    subprocess.run(adb + ["shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", url.replace("&", "\\&"), "com.android.chrome"], check=True, capture_output=True)
else:
    headed = os.environ.get("HJ_HEADED") == "1"   # 有头：x11 窗口里跑真实 Chromium（给人看测试过程），不做后台节流
    exe = (shutil.which("chromium") if headed else None) or shutil.which("google-chrome-stable") or shutil.which("chromium") or sys.exit("没有 Chrome")
    prof = tempfile.mkdtemp(prefix="hj-e2e-chrome-")   # 每次 50–150MB（组件 / Safe Browsing / Widevine 都会下载）；以前从不删，TMPDIR 下攒了 4.7GB
    hopt = (["--ozone-platform=x11", "--no-first-run", "--no-default-browser-check", "--disable-background-timer-throttling", "--disable-renderer-backgrounding", "--disable-backgrounding-occluded-windows", "--window-position=" + os.environ.get("HJ_WINPOS", "60,40")]
            if headed else ["--headless=new", "--disable-gpu"]) + ["--disable-component-update", "--disable-background-networking", "--disable-sync"]   # 不下载组件 / Safe Browsing 更新：全新 profile 每次都会下 50–100MB
    p = subprocess.Popen(([shutil.which("prime-run")] if headed and shutil.which("prime-run") else []) + [exe] + hopt + ["--no-sandbox", f"--user-data-dir={prof}", f"--window-size={a.w + 40},{a.h + 100}"] + ([f"--unsafely-treat-insecure-origin-as-secure={base}"] if os.environ.get("HJ_HOST") else []) + [url], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=dict(os.environ, TMPDIR=prof))   # TMPDIR=prof：Chrome 的 com.google.Chrome.* 临时目录也随 profile 一起删
    def reap():
        p.terminate()
        try: p.wait(timeout=10)
        except subprocess.TimeoutExpired: p.kill(); p.wait()
        shutil.rmtree(prof, ignore_errors=True)
    cleanup.append(reap)
t0 = time.time(); s = None
try:
    while time.time() - t0 < a.timeout:
        time.sleep(1); s = stats()
        if s and s.get("report"): break
finally:
    if a.hold and s and s.get("report"):
        print(f"保持会话 {a.hold}s …", flush=True); time.sleep(a.hold)
    for c in cleanup: c()
if a.rec:
    try:
        j = urllib.request.urlopen(urllib.request.Request(base + "/rec/stop", data=b"", method="POST"), timeout=10).read().decode()
        os.makedirs(os.path.dirname(rec_local), exist_ok=True)
        subprocess.run(["adb", "-s", ser, "pull", rec_remote, rec_local], check=True, capture_output=True)
        subprocess.run(["adb", "-s", ser, "shell", f"rm -rf {rec_remote}"], capture_output=True)
        print(f"录制完成 {j} → {rec_local}")
    except Exception as e:
        print(f"!! 录制收尾失败: {e}")
KEYS_FAILED = False
if not s or not s.get("report"): sys.exit(f"超时没有报告。服务端统计: {json.dumps(s)[:600] if s else None}")
r = s["report"]
print(f"== {r['app']} {r['w']}x{r['h']}  {a.auto}  UA …{r['ua'][-60:]}")
print(f"{'步骤':28} {'首帧延迟ms':>10} {'帧数':>5} {'KB':>8} {'总ms':>6}")
for st in r["steps"]:
    print(f"{st['name']:28} {str(st.get('lat_ms','')):>10} {st.get('frames',''):>5} {st.get('kbytes',''):>8} {st.get('total_ms',''):>6}")
for st in r["steps"]:
    if "fps" in st: print(f"持续拖动 {st['drag_ms']} ms：页面收到 {st['drag_frames']} 帧 → fps = {st['fps']}")
lat = sorted(x["lat_ms"] for x in r["steps"] if x.get("lat_ms") is not None); miss = [x["name"] for x in r["steps"] if "lat_ms" in x and x["lat_ms"] is None]
if lat: print(f"触摸→首个变化帧: 中位 {lat[len(lat)//2]} ms  p90 {lat[int(len(lat)*.9)]} ms  最大 {lat[-1]} ms  （{len(lat)} 步）")
if miss: print("!! 超时没有画面变化的步骤:", miss)
print(f"页面收到 {r['rx_frames']} 帧 {r['rx_kbytes']} KB；服务端发 {s.get('frames','?')} 帧 {s.get('bytes',0)/1024:.0f} KB（FRAME_REF {s.get('ref','?')}，含 COPY {s.get('copy','?')}）")
if r.get("appSwitch"):
    sw = r["appSwitch"]
    if "error" in sw:
        print(f"换 App：探针出错 {sw['error']}")
    else:
        ok = sw["serverPkg"] == sw["to"]
        print(f"换 App：{sw['from']} → {sw['to']}，服务端 pkg={sw['serverPkg']} " + ("✔ 真的换了会话" if ok else "!! 没换"))
if r.get("tune"):
    t = r["tune"]
    if "error" in t:
        print(f"分应用参数：探针出错 {t['error']}")
    else:
        ok = t["appVal"] == t["want"]
        if not ok:
            print(f"!! 分应用参数没生效：{t['appVal']} ≠ {t['want']}")
        elif t["globalVal"] != t["appVal"]:
            print(f"分应用参数：{t['app']} 的 {t['key']} {t['old']}→{t['want']} 生效 ✔（全局仍是 {t['globalVal']}，没被污染）")
        else:
            # 假 B 端只有一张参数表（不分 App），全局值会跟着变
            print(f"分应用参数：{t['app']} 的 {t['key']} {t['old']}→{t['want']} 生效 ✔（这端不分 App，全局也是 {t['globalVal']}）")
if r.get("wire"):
    w = r["wire"]
    if "error" in w:
        print(f"r 键线框：探针出错 {w['error']}")
    else:
        n = w.get("rects", 0)
        print(f"r 键线框：A 端这一帧的操作矩形 {n} 个" + (" ✔" if n > 0 else "（没有记录到操作）"))
if r.get("keys"):
    bad = [c for c in r["keys"] if not c["ok"]]
    for c in r["keys"]: print(f"  {'✔' if c['ok'] else '✘'} {c['name']}" + (f"  → {c['detail'][:120]}" if not c["ok"] and c.get("detail") else ""))
    print(f"键盘 / 剪贴板：{len(r['keys']) - len(bad)}/{len(r['keys'])} 项通过")
    if bad: print("!! 键盘 / 剪贴板检查有失败项"); KEYS_FAILED = True
if r.get("transport"): print(f"传输：{r['transport']}")
if r.get("pred"):
    pr = r["pred"]
    n = max(pr.get("ticks", 0), 1)
    print(f"S4 重投影：预测画面 {pr['frames']} 帧，主线程单帧 平均 {pr['sumMs'] / n:.2f} ms / 最大 {pr['maxMs']:.2f} ms（闸 < 8）；平均偏移 {pr['absD'] / n:.1f} 行，最大 {pr['maxD']} 行；预测误差（80ms 后 B 原点 vs 当时显示）平均 {pr.get('errSum', 0) / max(pr.get('errN', 0), 1):.1f} 行，最大 {pr.get('errMax', 0)} 行（{pr.get('errN', 0)} 样本）；不预测时平均 {pr.get('errBase', 0) / max(pr.get('errN', 0), 1):.1f} 行")
for k in ("frame_bytes", "acq_ms", "copy_ms", "queue_ms", "enc_diff_ms", "enc_motion_ms", "enc_find_ms", "enc_resid_ms", "enc_other_ms", "enc_ms", "send_ms", "cap_to_sent_ms", "decode_ms"):
    if k in s: print(f"  {k:18}", s[k])
print("输入→首个新帧分段（B 上同一时钟，ms；不含网络往返与 A 端解码上屏）:")
for k, nm in (("in_drain_ms", "收到输入→Kotlin 取走"), ("in_inject_ms", "→注入完成"), ("in_render_ms", "→ImageReader 回调(App 响应+合成)"), ("in_acq_ms", "→submit 入口(acquireLatestImage)"), ("in_copy_ms", "→去行跨距+alpha"), ("in_queue_ms", "→编码线程开始(帧率上限+背压)"), ("in_enc_ms", "→编码"), ("in_send_ms", "→写 socket"), ("input_to_sent_ms", "合计")):
    d = s.get(k)
    if d: print(f"  {nm:34} n={d['n']:3} p50={d['p50']:7.2f} p90={d['p90']:7.2f} max={d['max']:7.2f}")
try:
    import tempfile, os
    # 截图是诊断用的：/tmp 可能是满的内存盘 → 落到 TMPDIR
    out = os.path.join(tempfile.gettempdir(), f"hj-shot-{a.auto}.png")
except Exception:
    out = "hj-shot.png"
try:
    open(out, "wb").write(urllib.request.urlopen(base + "/shot", timeout=3).read()); print(f"截图: {out}")
except Exception as e:
    print(f"截图没存下来（诊断用，不影响判定）: {e}")
# 长截图（A 端从 tile 地图拼的内容空间）：打印洞数 + 视口部分的像素差异
ls = r.get("longshot")
if ls:
    gap = (json.loads(ls["meta"]).get("gap") if isinstance(ls.get("meta"), str) else 0) or 0
    d = ls.get("viewport_diff_rows", -1)
    print(f"长截图：{ls['w']}x{ls['rows']}，tile 地图里的洞（黑带）{gap} 行，视口与实时画面差异 {d} 行"
          + (" → **逐像素相同** ✔" if d == 0 else " → !! 应该 0"))
    try:
        lo = os.path.join(os.path.dirname(out), "hj-longshot-" + a.auto + ".png")
        open(lo, "wb").write(urllib.request.urlopen(base + "/shot-long", timeout=5).read())
        print(f"  长截图 PNG: {lo}")
    except Exception as e:
        print(f"  长截图 PNG 没存下来（诊断用，不影响判定）: {e}")
# 两端对账：B 端 /tilemap 的内容原点/范围 与 A 端自己地图的（长截图元数据）必须一致
try:
    # 用页面在长截图那一刻取的 B 端状态（换 App 之后 B 端就变了，现在再取已经不是同一时刻）
    tb = r.get("tilemapB") or json.load(urllib.request.urlopen(base + "/tilemap", timeout=3))
    am = (r.get("longshot") or {}).get("meta")
    if am:
        am = json.loads(am) if isinstance(am, str) else am
        ok = tb.get("origin") == am.get("origin")
        segs = len(tb.get("segments") or [])
        if segs == 0:
            # B 端没维护内容坐标（假 B 端就是这样）：只能打印，不能判对错
            print(f"tile 地图对账：B 端 origin={tb.get('origin')} 条带段 0 个（这端没维护内容坐标）| "
                  f"A 端 origin={am.get('origin')} 内容范围 [{am.get('lo')}, {am.get('hi')}]")
        else:
            print(f"tile 地图对账：B 端 origin={tb.get('origin')} 条带段 {segs} 个 | "
                  f"A 端 origin={am.get('origin')} 内容范围 [{am.get('lo')}, {am.get('hi')}] → " + ("两端一致 ✔" if ok else "!! 两端不一致 ✗"))
            # 另一条不变量：B 端登记的条带（内容坐标）不能比 A 端的内容范围"更早"——
            # A 端至少要记住滚动历史的开头（否则长截图开头就丢了）。
            # 上界允许差几行：A 端是流式的，可能比 B 端晚一两帧。
            segs_l = tb.get("segments") or []
            if segs_l:
                blo = min(x["lo"] for x in segs_l)
                bhi = max(x["lo"] + x["n"] for x in segs_l)
                alo, ahi = am.get("lo", 0), am.get("hi", 0)
                if blo < alo:
                    print(f"  !! B 端条带从 {blo} 开始，比 A 端的内容起点 {alo} 还早 → A 端漏了历史开头")
                else:
                    lag = max(0, bhi - (ahi + 1))
                    print(f"  B 端条带内容行 [{blo}, {bhi}) ⊆ A 端 [{alo}, {ahi + 1}) ✔" +
                          (f"（A 端比 B 端少 {lag} 行：流式晚到，正常）" if lag else ""))
    else:
        print(f"tile 地图对账：B 端 origin={tb.get('origin')} 条带段 {len(tb.get('segments') or [])} 个（A 端没导出长截图，跳过对照）")
except Exception as e:
    print(f"tile 地图对账没做成: {e}")
if a.auto in ("fling", "ablate", "canvas"):
    fr = json.load(urllib.request.urlopen(base + "/frames", timeout=5)); col = {c: i for i, c in enumerate(fr["cols"])}
    rows = fr["rows"]; g = lambda r, c: r[col[c]]
    LN = ("b_hist", "b_copy", "b_fill", "b_lit_ui", "b_lit_img", "b_pool")
    if a.auto in ("ablate", "canvas"):
        print("\n== 消融：同一组滚动（下、下、上、上），各层写出的字节（KB，取自 /frames，按步骤的帧号区间）")
        print(f"{'步骤':16} {'帧':>4} {'总KB':>8} " + " ".join(f"{n[2:]:>9}" for n in LN))
        tot = {}
        for st in r["steps"]:
            if "fid1" not in st or st["name"] == "first-paint": continue
            rs = [x for x in rows if st["fid0"] < g(x, "fid") <= st["fid1"]]
            by = [sum(g(x, n) for x in rs) / 1024 for n in LN]; tag = st["name"].rsplit("-", 1)[0]
            t = tot.setdefault(tag, [0, 0, [0] * 6]); t[0] += len(rs); t[1] += sum(g(x, "bytes") for x in rs) / 1024; t[2] = [p + q for p, q in zip(t[2], by)]
            print(f"{st['name']:16} {len(rs):>4} {sum(g(x, 'bytes') for x in rs) / 1024:>8.1f} " + " ".join(f"{v:>9.1f}" for v in by))
        for k, (n, kb, by) in tot.items(): print(f"{k:16} {n:>4} {kb:>8.1f} " + " ".join(f"{v:>9.1f}" for v in by))
        for st in r["steps"]:
            if "fid1" in st and st["name"] != "first-paint":
                rs = [x for x in rows if st["fid0"] < g(x, "fid") <= st["fid1"]]
                st["_cv"] = sum(g(x, "canvas_rows") for x in rs); st["_ms"] = sum(1 for x in rs if g(x, "shifts") > 1)
        for tag in dict.fromkeys(st["name"].rsplit("-", 1)[0] for st in r["steps"] if "_cv" in st):
            ss = [st for st in r["steps"] if "_cv" in st and st["name"].rsplit("-", 1)[0] == tag]
            print(f"{tag:16} 画布命中 {sum(x['_cv'] for x in ss)} 行；一帧多位移的帧 {sum(x['_ms'] for x in ss)}")
    else:
        print("\n== 惯性滚动（抬手之后的帧）：滚动检测命中情况。miss = 脏行 ≥48 却没有 COPY")
        print(f"{'步骤':14} {'帧':>4} {'命中':>4} {'miss':>4} {'命中帧残差行/脏行':>16} {'KB':>7}  位移序列（前 14 个，+ = 内容向下）")
        T = [0, 0, 0, 0.0]
        for st in r["steps"]:
            if "fid_up" not in st: continue
            rs = [x for x in rows if st["fid_up"] < g(x, "fid") <= st["fid1"] and g(x, "rows_dirty") > 0]
            hit = [x for x in rs if g(x, "copies") > 0]; miss = [x for x in rs if g(x, "copies") == 0 and g(x, "rows_dirty") >= 48]
            ratio = sorted(g(x, "rows_resid") / g(x, "rows_dirty") for x in hit); kb = sum(g(x, "bytes") for x in rs) / 1024
            T[0] += len(rs); T[1] += len(hit); T[2] += len(miss); T[3] += kb
            print(f"{st['name']:14} {len(rs):>4} {len(hit):>4} {len(miss):>4} {(ratio[len(ratio) // 2] if ratio else float('nan')):>16.2f} {kb:>7.1f}  {[g(x, 'shift') for x in rs][:14]}")
        print(f"合计 {T[0]} 帧，命中 {T[1]}，miss {T[2]}，{T[3]:.0f} KB")
if a.auto == "back":
    fr = json.load(urllib.request.urlopen(base + "/frames", timeout=5)); col = {c: i for i, c in enumerate(fr["cols"])}; g = lambda x, c: x[col[c]]
    print("\n== 跳转栈：每步之后 B 报告的栈深度，以及这一步各层写出的字节（取自 /frames）。back 步骤里 b_pool/b_hist 大、b_lit 小 = 返回没有重发页面")
    print(f"{'步骤':16} {'深度':>4} {'帧':>4} {'总KB':>8} {'hist':>7} {'pool':>7} {'lit':>8} {'池行':>5}  栈顶")
    for st in r["steps"]:
        if "skipped" in st: print(f"{st['name']:16} {st['depth']:>4}  跳过：{st['skipped']}"); continue
        if "fid1" not in st: print(f"{st['name']:16} {st.get('depth', ''):>4}  {st.get('top', '')}"); continue
        rs = [x for x in fr["rows"] if st["fid0"] < g(x, "fid") <= st["fid1"]]
        kb = lambda c: sum(g(x, c) for x in rs) / 1024
        print(f"{st['name']:16} {st.get('depth', ''):>4} {len(rs):>4} {kb('bytes'):>8.1f} {kb('b_hist'):>7.1f} {kb('b_pool'):>7.1f} {kb('b_lit_ui') + kb('b_lit_img'):>8.1f} {sum(g(x, 'pool_rows') for x in rs):>5}  {st.get('top', '')}")
    print(f"左下角 HUD：{r.get('hud')!r}")
    print(f"池：{s['pool_strips']} 条 {s['pool_bytes'] / 1048576:.0f}MB；B 最后报告的栈深度 {s.get('stack_depth')}（{s.get('stack_top')}）")
ok = s.get("verify_bad", 0) == 0 and s.get("verify_ok", 0) > 0 and not KEYS_FAILED
print(f"0px 校验（A 帧缓冲哈希 == B 镜像哈希）: 通过 {s.get('verify_ok','?')}，失败 {s.get('verify_bad','?')}，丢失 {s.get('verify_lost','?')}" + ("  ✔" if ok else "  ✘✘✘"))
sys.exit(0 if ok else 1)
