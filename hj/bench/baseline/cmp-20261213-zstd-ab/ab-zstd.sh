#!/usr/bin/env bash
# 真机 A/B：zstd 级别 3（A）对 7（B），同一会话内交替，每对各跑 Settings / NewPipe drag3s
cd /home/aa/huoj/hj
export MM2DIR=/data/local/tmp/mm2-test MM2_PORT=8201
S=ZY22HDF6WJ; OUT=$HOME/.cache/mm2/tmp/cmpdev/ab-zstd; rm -rf $OUT; mkdir -p $OUT
first=1
for i in 1 2 3 4 5; do
  if [ $((i % 2)) = 1 ]; then ORDER="3 7"; else ORDER="7 3"; fi
  for L in $ORDER; do
    if [ $first = 1 ]; then NP=""; first=0; else NP=1; fi
    NOPUSH=$NP daemon/run.sh $S 8201 60 $L > /tmp/ab-run.log 2>&1 || { echo "起不来 L=$L"; cat /tmp/ab-run.log; exit 1; }
    sleep 2
    CMP_START=$((i-1)) python3 bench/cmp_dev_run.py $OUT/z$L com.android.settings:drag3s:1 InfinityLoop1309.NewPipeEnhanced:drag3s:1 2>&1 | tail -2
  done
done
daemon/run.sh $S 8201 stop
echo ABDONE
