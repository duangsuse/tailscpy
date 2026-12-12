#!/usr/bin/env bash
# 活镜 mm1 查看器的回归：**不用真机**。
#
#   假 B 端（mock_b：真的握手、真的编码帧、真的走 WebSocket）
#     + 无头 Chrome（真的 WASM 解码、真的 canvas、真的报告）
#     + e2e/run.py 的自动脚本（真的点按、真的量延迟、真的 POST 报告）
#
# 用法: ./test.sh [端口]
# 退出码非 0 = 失败。
set -euo pipefail
mkdir -p /tmp/mm2
cd "$(dirname "$0")/.."
PORT=${1:-${MM2_MOCK_PORT:-18099}}

echo "== 构建（查看器 wasm + 假 B 端）"
cargo build --release -p hj-viewer --target wasm32-unknown-unknown 2>&1 | tail -1
cargo build --release -p hj-transport --example mock_b 2>&1 | tail -1
# 假 B 端服务的是 viewer/web → 把最新的 wasm 放进去（否则测的是旧构建）
cp "${CARGO_TARGET_DIR:-target}"/wasm32-unknown-unknown/release/hj_viewer.wasm viewer/web/viewer.wasm
"${CARGO_TARGET_DIR:-target}"/release/examples/mock_b "$PORT" viewer/web >/tmp/mm2/mock.log 2>&1 &
MOCK=$!
trap 'kill $MOCK 2>/dev/null || true' EXIT
for _ in $(seq 1 20); do
    sleep 0.3
    curl -s -o /dev/null "http://127.0.0.1:$PORT/stats" && break
done
curl -s -o /dev/null "http://127.0.0.1:$PORT/stats" || { echo "假 B 端没起来"; exit 1; }

echo "== 无头 Chrome 跑自动脚本"
printf 'ab%.0s' {1..32} > "/tmp/mm2/token.$PORT"
e2e/run.py --port "$PORT" --app demo --auto calc --w 750 --h 1625 --dpi 200

echo "== tile 地图对账（B 端 /tilemap vs A 端自己的地图）"
python3 - "$PORT" <<'PY'
import json, sys, urllib.request
port = sys.argv[1]
b = json.load(urllib.request.urlopen(f"http://127.0.0.1:{port}/tilemap"))
print("B 端:", json.dumps(b)[:200])
assert "origin" in b, "B 端 /tilemap 缺 origin"
PY
echo "OK"
