#!/usr/bin/env bash
# 活镜查看器的回归：**不用真机**。
#
#   假 B 端（mock_b：真的握手、真的编码帧、真的走 WebSocket）
#     + 无头 Chrome（真的 WASM 解码、真的 canvas、真的报告）
#     + e2e/run.py 的自动脚本（真的点按、真的量延迟、真的 POST 报告）
#
# 用法: ./test.sh [端口]
# 退出码非 0 = 失败。
set -euo pipefail
# 日志 / 令牌目录：默认 /tmp/mm2；/tmp 是共用的 tmpfs、满了会写不进去 → MM2_RUN=$HOME/.cache/mm2/run ./test.sh
RUN=${MM2_RUN:-/tmp/mm2}
export MM2_RUN=$RUN
mkdir -p "$RUN"
cd "$(dirname "$0")/.."
PORT=${1:-${MM2_MOCK_PORT:-18099}}

echo "== 构建（查看器 wasm + 假 B 端）"
cargo build --release -p hj-viewer --target wasm32-unknown-unknown 2>&1 | tail -1
cargo build --release -p hj-transport --example mock_b 2>&1 | tail -1
# 假 B 端服务的是 viewer/web → 把最新的 wasm 放进去（否则测的是旧构建）
cp "${CARGO_TARGET_DIR:-target}"/wasm32-unknown-unknown/release/hj_viewer.wasm viewer/web/viewer.wasm
# 两个互不相干的场景（calc 量触摸延迟、keys 核对键盘注入）各用一个假 B 端 + 一个无头 Chrome，并行跑：
# 以前串行 ≈ 50 s，大头是 auto.js 每一步等“画面安静”，不是 CPU。
PORT2=$((PORT + 1))
T="${CARGO_TARGET_DIR:-target}"
"$T"/release/examples/mock_b "$PORT" viewer/web >"$RUN/mock.log" 2>&1 &
MOCK=$!
"$T"/release/examples/mock_b "$PORT2" viewer/web >"$RUN/mock2.log" 2>&1 &
MOCK2=$!
trap 'kill $MOCK $MOCK2 2>/dev/null || true' EXIT
for p in "$PORT" "$PORT2"; do
    for _ in $(seq 1 20); do
        sleep 0.3
        curl -s -o /dev/null "http://127.0.0.1:$p/stats" && break
    done
    curl -s -o /dev/null "http://127.0.0.1:$p/stats" || { echo "假 B 端 $p 没起来"; exit 1; }
    printf 'ab%.0s' {1..32} > "$RUN/token.$p"
done

echo "== 无头 Chrome 跑自动脚本（calc）‖ 键盘 / 文字 / 剪贴板（keys；真的派发键盘事件 → wasm → WS → 假 B 端，注入写进 mock2.log）"
rc=0
e2e/run.py --port "$PORT" --app demo --auto calc --w 750 --h 1625 --dpi 200 >"$RUN/e2e-calc.log" 2>&1 &
P1=$!
e2e/run.py --port "$PORT2" --app demo --auto keys --w 750 --h 1625 --dpi 200 >"$RUN/e2e-keys.log" 2>&1 &
P2=$!
wait $P1 || rc=1
wait $P2 || rc=1
cat "$RUN/e2e-calc.log" "$RUN/e2e-keys.log"
[ "$rc" = 0 ] || { echo "e2e 失败（见上）"; exit 1; }

python3 - <<'PY'
import os
log = open(os.environ["MM2_RUN"] + "/mock2.log").read().splitlines()
inj = [l for l in log if l.startswith("[inject]")]
def has(*seq):
    # 子序列：这些注入按此顺序出现（中间可以夹别的）
    it = iter(inj)
    return all(any(s in l for l in it) for s in seq)
want = [
    ("回车 / 退格按下抬起", ["key code=66 down=true", "key code=66 down=false"]),
    ("Shift+← 带 meta", ["key code=21 down=true meta=0x41"]),
    ("退格重复", ["key code=67 down=true", "key code=67 down=true", "key code=67 down=false"]),
    ("文字 ab", ['text "ab"']),
    ("输入法提交的中文（组合期间没发）", ['text "你好"']),
    ("Ctrl+A", ["key code=29 down=true meta=0x3000"]),
    ("Ctrl+C", ["key code=31 down=true meta=0x3000"]),
    ("粘贴 = 先写剪贴板、再 Ctrl+V，且按序", ['clip "来自A的剪贴板\\nline2"', "key code=50 down=true meta=0x3000", "key code=50 down=false meta=0x3000"]),
]
bad = 0
for name, seq in want:
    ok = has(*seq); bad += not ok
    print(("  ✔ " if ok else "  ✘ ") + name)
leaked = [l for l in inj if "code=3 " in l or "code=26 " in l or "code=24 " in l]
print(("  ✔ " if not leaked else "  ✘ ") + "HOME / 电源 / 音量没有到达平台层" + (f"：{leaked}" if leaked else ""))
bad += bool(leaked)
assert not bad, f"{bad} 项注入核对失败；mock2.log 里的注入：{inj}"
PY

echo "OK"
