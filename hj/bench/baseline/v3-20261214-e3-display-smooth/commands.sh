#!/usr/bin/env bash
# v3 P1 §4B-1（显示端滚动平滑，外推变体）复现：从仓库根目录运行；需 adb 设备。纯客户端 A/B：同一个实例上用页面参数 ?smooth=0/1 交替。
set -e
cd hj
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/mm2/target}
cargo test --locked -p hj-viewer            # 虚拟时钟单测（含真实 trace 夹具回放）
MM2_PORT=8202 MM2DIR=/data/local/tmp/mm2-new ../dev.sh up      # 实例已在跑时不会推送 web：构建后手动推
adb push daemon/out/web/. /data/local/tmp/mm2-new/web/
O=$HOME/.cache/mm2/tmp/p0.scen/sm2; S=com.android.settings; N=InfinityLoop1309.NewPipeEnhanced
# 540×1200 无头 60 Hz：先预热一轮丢弃，smooth 0/1 交替 3 轮
PORT=8202 CMP_URL="&smooth=0" python3 bench/cmp_dev_run.py $O/warm $S:drag3s:1
for i in 0 1 2; do for app in $S $N; do for v in 0 1; do
  PORT=8202 CMP_URL="&smooth=$v" CMP_START=$i python3 bench/cmp_dev_run.py $O/s$v-${app:0:1} $app:drag3s:1; done; done; done
P0_T=16.67 python3 bench/p0_dev.py off-S=$O/s0-c on-S=$O/s1-c off-N=$O/s0-I on-N=$O/s1-I > table-540x1200-headless60.md
# 本机主屏 180 Hz（有头 Chromium）：同上。每轮结束必须关掉浏览器（e2e 的 profile 目录名含 hj-e2e-chrome）
for i in 0 1 2; do for app in $S $N; do for v in 0 1; do
  HJ_HEADED=1 PORT=8202 CMP_URL="&smooth=$v" CMP_START=$i python3 bench/cmp_dev_run.py $O/h$v-${app:0:1} $app:drag3s:1; pkill -f '[h]j-e2e-chrome' || true; done; done; done
# 1080×2640（原生）：CMP_ARGS="--w 1080 --h 2640 --dpi 480"，同样交替；超预算时页面自动关平滑
