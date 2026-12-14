#!/usr/bin/env bash
# v3 P0 拖动定位：复现命令（从仓库根目录运行；需要 adb 设备、Chromium、~/corpus/trace）
set -e
cd hj
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/mm2/target}
OUT=${OUT:-$(mktemp -d "${TMPDIR:-$HOME/.cache/mm2/tmp}/p0.XXXXXX")}; echo "$OUT"

# 1) 离线基线（§2.1）
trace="$HOME/corpus/trace/motorola-motorola-razr-40/InfinityLoop1309.NewPipeEnhanced/drag3s/20261212-164731"
cargo build --release --locked -p hj-bench
HJ_USEC=1 HJ_PARAMS=refine_q=0 "$CARGO_TARGET_DIR/release/hj-bench" --twice --out "$OUT/refine_q=0" "$trace"

# 2) 真机（隔离实例 8201，不碰日常 8765）。auto.js 只在 ?trace=1 下多留 2.2 s 抬手尾段；改了页面要推到测试目录：
MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ../dev.sh up
cp viewer/web/auto.js daemon/out/web/auto.js && adb push daemon/out/web/auto.js /data/local/tmp/mm2-test/web/auto.js
S=com.android.settings:drag3s; N=InfinityLoop1309.NewPipeEnhanced:drag3s
rounds() {   # rounds <目录> <包:场景>… ：每项一轮，按顺序交替；OFFSET=已有轮数；CMP_FPS=B 帧率上限（缺省 60）
  local dir=$1; shift; declare -A n
  for spec in "$@"; do
    n[$spec]=$(( ${n[$spec]:-${OFFSET:-0}} + 1 ))
    CMP_START=$(( ${n[$spec]} - 1 )) python3 bench/cmp_dev_run.py "$dir" "${spec%%:*}:${spec##*:}:1" | tail -1
  done
}
# 2a) 主表：系统自适应刷新率（本机 90 Hz），Settings×5 / NewPipe×3 交替
rounds "$OUT/natural" $S $N $S $N $S $N $S $S
# 2b) 刷新率对照：锁 60/120/90 Hz 交替 ×3（测完必须恢复 peak=120.0 min=24.0）
trap 'adb shell settings put system peak_refresh_rate 120.0; adb shell settings put system min_refresh_rate 24.0' EXIT
for i in 0 1 2; do for hz in 60 120 90; do
  adb shell settings put system peak_refresh_rate $hz; adb shell settings put system min_refresh_rate $hz; sleep 3
  adb shell dumpsys display | grep -m1 -oE "mActiveSfDisplayMode=DisplayMode\{id=[0-9]+, width=1080[^}]*peakRefreshRate=[0-9.]+"   # 确认生效
  OFFSET=$i rounds "$OUT/hz$hz" $S $N
done; done
# 2c) 帧率上限探针：锁 90 Hz，B 帧率上限 60 对 90 交替 ×2
adb shell settings put system peak_refresh_rate 90; adb shell settings put system min_refresh_rate 90; sleep 3
for i in 0 1; do for fps in 60 90; do CMP_FPS=$fps OFFSET=$i rounds "$OUT/fps$fps" $S $N; done; done

# 3) 分析（每组一个目录，里面放 <app>-drag3s-<n>/ 轮目录；分组用 标签=目录）
python3 bench/p0_dev.py Settings=DIR_S NewPipe=DIR_N --json rounds.json > table.md
