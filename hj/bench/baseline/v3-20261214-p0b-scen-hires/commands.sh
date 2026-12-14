#!/usr/bin/env bash
# v3 P0 补测（wheel/fling/canvas/edge、有头 180Hz、1080×2640、取帧模拟）：复现命令（从仓库根目录；需 adb 设备、Chromium）
set -e
cd hj
O=${OUT:-$HOME/.cache/mm2/tmp/p0.scen}; mkdir -p "$O"
MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ../dev.sh up          # 隔离实例；日常 8765 不动
S=com.android.settings; N=InfinityLoop1309.NewPipeEnhanced
# 1) wheel / fling / edge / canvas（540×1200，无头）。每个场景一轮，Settings 与 NewPipe 交替，各 3 轮（canvas 2 轮）
for i in 1 2 3; do for sc in wheel fling edge; do
  CMP_START=$((i-1)) python3 bench/cmp_dev_run.py "$O/S" $S:$sc:1; CMP_START=$((i-1)) python3 bench/cmp_dev_run.py "$O/N" $N:$sc:1; done; done
python3 bench/p0_scen.py Settings="$O/S" NewPipe="$O/N" > table-scenarios.md
# 2) 有头 Chromium（本机主屏 180 Hz）对无头：drag3s 交替 3 轮；P0_T 固定目标周期 16.67 ms（rAF 不再是 60 Hz）
for i in 0 1 2; do for cfg in "HS $S 1" "LS $S 0" "HN $N 1" "LN $N 0"; do set -- $cfg
  HJ_HEADED=$3 CMP_START=$i python3 bench/cmp_dev_run.py "$O/$1" "$2:drag3s:1"; done; done
P0_T=16.67 python3 bench/p0_dev.py 头Settings="$O/HS" 无头Settings="$O/LS" 头NewPipe="$O/HN" 无头NewPipe="$O/LN" > table-headed-vs-headless.md
# 3) 1080×2640@480dpi（手机原生分辨率）：drag3s 交替 3 轮，与 2) 的无头 540×1200 对比。第一轮 Settings 偶发沿用旧尺寸会话（stats w=540），已剔除，需检查 stats.json 的 w/h
for i in 0 1 2; do for app in $S $N; do
  CMP_ARGS="--w 1080 --h 2640 --dpi 480" CMP_START=$i python3 bench/cmp_dev_run.py "$O/B${app:0:1}" "$app:drag3s:1"; done; done
P0_T=16.67 python3 bench/p0_dev.py S540="$O/LS" S1080="$O/BS" N540="$O/LN" N1080="$O/BN" > table-hires-1080x2640.md
# 4) 原生分辨率 trace 录制 + PC 重放（定位 us_apply / 镜像 / 守卫）
for i in 1 2; do for app in $S $N; do e2e/run.py --port 8201 --app $app --auto drag3s --rec --corpus "$HOME/corpus-v3-hires" --w 1080 --h 2640 --dpi 480; done; done
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/mm2/target}; cargo build --release --locked -p hj-bench
for t in $S $N; do d=$(ls -d ~/corpus-v3-hires/trace/*/$t/drag3s/* | head -1)
  HJ_USEC=1 HJ_PARAMS="lossy_q=60,refine_q=0" "$CARGO_TARGET_DIR/release/hj-bench" --twice --out "$O/replay/$t" --ledger "$O/replay/$t" "$d"; done   # frames.tsv 的 t_* 列 = 分段 µs
# 5) 取帧调度模拟（纯算术）
python3 bench/pick_sim.py > pick-sim.md
