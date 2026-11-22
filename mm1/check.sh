#!/usr/bin/env bash
# 活镜 mm1 · 一键自检
#
#   ./mm1/check.sh              # 单元测试 + 构建 + 免真机回归
#   ./mm1/check.sh <序列号>     # 再加：推到设备、起一个测试实例（8001）、真机 e2e
#
# 免真机回归 = 假 B 端（真握手/真编码/真 WebSocket）+ 无头 Chrome + e2e/run.py
set -uo pipefail
cd "$(dirname "$0")/.."
SER=${1:-}
# 构建的临时文件放到磁盘上：/tmp 可能是内存盘（满了会让 rustdoc/推送直接失败）
export TMPDIR=${TMPDIR:-$PWD/.tmp}
mkdir -p "$TMPDIR"
FAIL=0
step() { echo; echo "=== $* ==="; }
ok()   { echo "  ✔ $*"; }
bad()  { echo "  ✘ $*"; FAIL=1; }

step "单元测试"
if cargo test --workspace 2>&1 | tail -3; then ok "cargo test --workspace"; else bad "cargo test --workspace"; fi

step "构建（WASM 查看器 + NDK .so + Kotlin dex）"
if mm1/daemon/build.sh >/tmp/hj-build.log 2>&1; then ok "mm1/daemon/build.sh"; else bad "mm1/daemon/build.sh（见 /tmp/hj-build.log）"; fi

step "免真机回归（假 B 端 + 无头 Chrome）"
if mm1/viewer/test.sh >/tmp/hj-check.log 2>&1; then
  ok "mm1/viewer/test.sh"
  grep -E "0px 校验|触摸→首个变化帧" /tmp/hj-check.log | sed 's/^/    /'
else
  bad "mm1/viewer/test.sh（见 /tmp/hj-check.log）"; tail -5 /tmp/hj-check.log | sed 's/^/    /'
fi

if [ -n "$SER" ]; then
  step "真机（$SER）：推构建、起测试实例 8001、跑 e2e"
  if HJDIR=/data/local/tmp/hj-test mm1/daemon/run.sh "$SER" 8001 >/tmp/hj-run.log 2>&1; then
    ok "测试实例 8001 起来了"
    # 刚起来的实例：App 可能还在启动，画面变化很少 → 等一下再跑，并且要求帧数够（不然"0px 通过"是空跑）
    sleep 4
    if e2e/run.py --port 8001 --app com.android.settings --auto wheel --w 540 --h 1200 --dpi 240 >/tmp/hj-e2e.log 2>&1; then
      frames=$(grep -oE "页面收到 [0-9]+ 帧" /tmp/hj-e2e.log | grep -oE "[0-9]+" | head -1)
      frames=${frames:-0}
      if [ "$frames" -lt 100 ]; then
        bad "e2e 真机跑通但只收到 $frames 帧（App 可能没起来）"
      else
        ok "e2e 真机跑通（$frames 帧）"
      fi
      grep -E "0px 校验|触摸→首个变化帧|页面收到|长截图的视口|tile 地图对账" /tmp/hj-e2e.log | sed 's/^/    /'
    else
      bad "e2e 真机（见 /tmp/hj-e2e.log）"; tail -5 /tmp/hj-e2e.log | sed 's/^/    /'
    fi
  else
    bad "测试实例起不来（见 /tmp/hj-run.log）"
  fi
fi

echo
[ $FAIL -eq 0 ] && echo "全部通过 ✔" || echo "有失败项 ✘"
exit $FAIL
