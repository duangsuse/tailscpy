#!/usr/bin/env bash
# cmp 第一轮基线：复现命令（从仓库根目录运行；语料路径见 README）
set -e
cd hj
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/mm2/target}
export TMPDIR=${TMPDIR:-$HOME/.cache/mm2/tmp}; mkdir -p "$TMPDIR"
out=$(mktemp -d "$TMPDIR/cmp.XXXXXX"); echo "$out"; git rev-parse HEAD > "$out/revision"

# 0) 门（goal-cmp 文档里的原命令）
cargo test --locked -p hjvc
cargo check --locked -p hjvc --no-default-features --target wasm32-unknown-unknown
cargo build --locked --release -p hj-bench

# 1) 离线：确定性字节账（默认多线程并行，输出与串行逐字节相同；--twice 双跑流哈希；--ledger 写 ledger.{md,json}、frames.tsv）。Q60 = 默认运动档，Q0 = 始终无损。
for q in 60 0; do
  HJ_PARAMS="lossy_q=$q,refine_q=0" "$CARGO_TARGET_DIR/release/hj-bench" --twice --out "$out/q$q" --ledger "$out/q$q" "$HOME/corpus/trace" > "$out/q$q.log" 2>&1
done

# 2) 离线：耗时账。HJ_LEDGER_FAST=1 跳过重复内容/位移核验（它们的哈希集合会冲掉缓存、把编码耗时抬高约 20%）；固定到一个核；取 5 次的中位。
for k in 1 2 3 4 5; do
  HJ_LEDGER_FAST=1 HJ_PARAMS="lossy_q=60,refine_q=0" taskset -c 6 "$CARGO_TARGET_DIR/release/hj-bench" --out "$out/t$k-q60" --ledger "$out/t$k-q60" "$HOME/corpus/trace" > "$out/t$k-q60.log" 2>&1
done

# 3) 真机（隔离实例，不碰日常 8765）：起 8201 → 采集 → 分析
MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ./dev.sh up
python3 bench/cmp_dev_run.py "$out/device" com.android.settings:drag3s:1 com.absinthe.libchecker:drag3s:1 InfinityLoop1309.NewPipeEnhanced:drag3s:1 com.android.settings:wheel:1 com.android.settings:fling:1 com.android.settings:canvas:1   # 可重复多轮；每轮 20 s
python3 bench/cmp_dev.py "$out/device"     # 写 summary.md / analysis.json（轮目录名 <app>-<场景>-<序号>）
MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ./dev.sh stop
