#!/usr/bin/env bash
# v3 P1 E2 复现（从仓库根目录；需 adb 设备、~/corpus/trace、~/corpus-v3-hires/trace（由 p0b 的 commands.sh 第 4 步录制））
set -e
cd hj
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/mm2/target}
# 1) 同源重放：旧版（HEAD）与新版（带 e2.patch）各编一个 hj-bench；流哈希必须逐字节相同，再比 frames.tsv 的 t_apply / t_motion / t_total（µs，COPY 帧）
git stash -q -- ../hjvc/src/enc.rs 2>/dev/null || true; cargo build --release --locked -p hj-bench; cp $CARGO_TARGET_DIR/release/hj-bench /tmp/hj-bench-base; git stash pop -q 2>/dev/null || true
cargo build --release --locked -p hj-bench; cp $CARGO_TARGET_DIR/release/hj-bench /tmp/hj-bench-new
for i in 1 2 3; do for v in base new; do for set in hires corpus; do
  R=~/corpus-v3-hires/trace; [ $set = corpus ] && R=~/corpus/trace; mkdir -p /tmp/ab/$v-$i/$set
  HJ_USEC=1 HJ_PARAMS="lossy_q=60,refine_q=0" /tmp/hj-bench-$v --jobs 1 --no-verify --out /tmp/ab/$v-$i/$set --ledger /tmp/ab/$v-$i/$set $R >/dev/null
done; done; done
for v in base new; do HJ_PARAMS="lossy_q=60,refine_q=0" /tmp/hj-bench-$v --twice --out /tmp/e2-$v/corpus ~/corpus/trace | grep 合计; cmp /tmp/e2-base/corpus/report.json /tmp/e2-new/corpus/report.json && echo 流哈希逐字节相同; done
# 2) 真机交替 A/B：8201 = 旧版 .so，8202 = 新版 .so（各自独立目录；日常 8765 不动）
MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ../dev.sh up      # 在旧代码下起（先 git stash enc.rs 的改动再 up）
MM2_PORT=8202 MM2DIR=/data/local/tmp/mm2-new  ../dev.sh up      # 带 e2.patch 的构建
O=$HOME/.cache/mm2/tmp/p0.scen/e2; S=com.android.settings; N=InfinityLoop1309.NewPipeEnhanced
export CMP_ARGS="--w 1080 --h 2640 --dpi 480"    # 540×1200 对照时 unset CMP_ARGS
for port in 8201 8202; do for app in $S $N; do PORT=$port python3 bench/cmp_dev_run.py $O/warm $app:drag3s:1; done; done   # 预热，丢弃
for i in 0 1 2 3; do for app in $S $N; do for pv in "8201 base" "8202 new"; do set -- $pv
  PORT=$1 CMP_START=$i python3 bench/cmp_dev_run.py $O/$2-${app:0:1} $app:drag3s:1; done; done; done
P0_T=16.67 python3 bench/p0_dev.py base-S=$O/base-c new-S=$O/new-c base-N=$O/base-I new-N=$O/new-I > table-device-1080x2640.md
