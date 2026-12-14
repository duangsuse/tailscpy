#!/usr/bin/env python3
"""cmp 真机采集：对隔离实例（默认 8201，环境变量 PORT）依次跑 e2e/run.py 场景，每轮保存 /stats /frames 与 run.py 输出到 <目录>/<app>-<场景>-<序号>/。
用法: cmp_dev_run.py <目录> <包名>:<场景>:<轮数> …   （页面带 ?trace=1，需要 MM2_PORT 对应的测试实例已起，且不要对日常 8765 用）
同时读日常实例 8765 的帧数做“有没有被别的会话干扰”的旁证。"""
import json, os, subprocess, sys, time, urllib.request
port = int(os.environ.get("PORT", "8201")); out = sys.argv[1]; plan = sys.argv[2:]   # 形如 com.android.settings:drag3s:3
os.makedirs(out, exist_ok=True)
def get(p, path, to=5):
    try: return urllib.request.urlopen(f"http://localhost:{p}{path}", timeout=to).read().decode()
    except Exception as e: return json.dumps({"error": str(e)})
def sh(c): return subprocess.run(["adb", "shell", c], capture_output=True, text=True).stdout.strip()
def snap():
    d = get(8765, "/stats"); d = json.loads(d) if d.startswith("{\"pkg") else {}
    b = dict(l.strip().split(": ", 1) for l in sh("dumpsys battery | grep -E 'temperature|level'").splitlines() if ": " in l)   # 一次 adb 往返
    pid = sh("cat /data/local/tmp/mm2-test/pid.%d 2>/dev/null" % port).strip()   # 测试实例宿主进程的 RSS / 峰值 RSS（kB）
    mem = dict(l.replace("kB", "").split(":") for l in sh("grep -E 'VmRSS|VmHWM' /proc/%s/status 2>/dev/null" % pid).splitlines() if ":" in l) if pid.isdigit() else {}
    return {"host_mem_kb": {k: int(v) for k, v in mem.items()}, "daily_frames": d.get("frames"), "daily_inputs": d.get("inputs"), "temp": b.get("temperature"), "level": b.get("level"), "t": time.time()}
cnt = {}
START = int(os.environ.get("CMP_START", "0"))   # 同一目录分多次调用时的序号偏移
for spec in plan:
    app, sc, n = spec.split(":")
    for i in range(int(n)):
        k_ = (app, sc); cnt[k_] = cnt.get(k_, START) + 1
        tag = f"{app.split('.')[-1]}-{sc}-{cnt[k_]}"; d = os.path.join(out, tag); os.makedirs(d, exist_ok=True)
        pre = snap()
        env = dict(os.environ, HJ_URL_EXTRA="&trace=1" + os.environ.get("CMP_URL", ""), MM2_PORT=str(port))
        p = subprocess.run([os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "e2e", "run.py"), "--port", str(port), "--app", app, "--auto", sc] + (["--fps", os.environ["CMP_FPS"]] if os.environ.get("CMP_FPS") else []) + os.environ.get("CMP_ARGS", "").split(), capture_output=True, text=True, timeout=240, env=env)
        open(os.path.join(d, "run.txt"), "w").write(p.stdout + "\n--stderr--\n" + p.stderr)
        open(os.path.join(d, "stats.json"), "w").write(get(port, "/stats", 10))
        open(os.path.join(d, "frames.json"), "w").write(get(port, "/frames", 10))
        post = snap()
        json.dump({"pre": pre, "post": post, "rc": p.returncode}, open(os.path.join(d, "env.json"), "w"))
        print(tag, "rc", p.returncode, "temp", pre["temp"], "->", post["temp"], "daily frames", pre["daily_frames"], "->", post["daily_frames"], flush=True)
        time.sleep(0.5)
