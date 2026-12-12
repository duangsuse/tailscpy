#!/usr/bin/env zsh
# 在 B 上启动守护进程并做 adb forward（会先把 daemon/out 推过去）。用法: ./run.sh <B序列号> [端口=8765] [fps=60] [zstd级别=3] [历史帧=4]
# 令牌写到 /tmp/mm2/token.$PORT。停止: ./run.sh <B序列号> <端口> stop（只写 stop = $MM2_PORT 或 8765）
S=${1:?B 的序列号}; PORT=${2:-${MM2_PORT:-8765}}
D=${MM2DIR:-/data/local/tmp/mm2}
stop() { adb -s $S shell "for p in \$(ps -A -o PID,ARGS | grep '[h]j.MainKt .*libhj_host.so $PORT ' | awk '{print \$1}'); do kill \$p; done; rm -f $D/pid.$PORT" || true; adb -s $S forward --remove tcp:$PORT 2>/dev/null || true; }
if [ "$2" = stop ]; then PORT=${MM2_PORT:-8765}; stop; exit 0; fi
if [ "$3" = stop ]; then stop; exit 0; fi   # ./run.sh <B> 8002 stop
stop; sleep 0.5
# 重启前把最近一次 build.sh 的产物（daemon/out/）推到 $D：这样 run.sh 起的永远是最新构建，不会悄悄起旧文件。
# 守护进程已停，dex 没被映射，推送安全。NOPUSH=1 跳过（只想重启旧文件时）。
OUT=${0:A:h}/out
if [ -z "$NOPUSH" ] && [ -s $OUT/hj.dex ] && [ -s $OUT/libhj_host.so ]; then
  NEWEST=$(find ${0:A:h:h}/codec/src ${0:A:h:h}/session/src ${0:A:h:h}/transport/src ${0:A:h:h}/host/src ${0:A:h:h}/viewer/src ${0:A:h:h}/viewer/web ${0:A:h:h}/daemon/src ${0:A:h:h}/proto/src -type f -newer $OUT/hj.dex 2>/dev/null | head -3)
  [ -n "$NEWEST" ] && echo "!! 源码比 daemon/out 新（如 ${NEWEST%%$'\n'*}），先跑 daemon/build.sh，否则起的是旧构建" >&2
  adb -s $S shell "mkdir -p $D/web" && adb -s $S push $OUT/hj.dex $OUT/libhj_host.so $D/ >/dev/null && adb -s $S push $OUT/web/. $D/web/ >/dev/null && echo "已推送 daemon/out → $S:$D（构建 $(cat $OUT/web/build.txt 2>/dev/null)）" >&2
elif [ -z "$NOPUSH" ]; then echo "!! daemon/out 里没有构建产物，起的是设备上已有的文件；先跑 daemon/build.sh" >&2
fi
# 令牌按设备持久化（在设备上）：换了令牌，之前配对过的 A 端就连不上了（自动重连也会一直失败）
# 白名单不进代码：v2/whitelist.txt（HJ_WHITELIST 可换文件）→ $D/whitelist.txt，stop 之后重启生效
adb -s $S push ${HJ_WHITELIST:-${0:A:h:h}/whitelist.txt} $D/whitelist.txt >/dev/null || { echo "白名单推送失败" >&2; exit 1; }
# 默认开发模式（不要令牌，只绑回环）；HJ_AUTH=1 = 令牌模式（同时监听 Tailscale 网卡）
adb -s $S shell "mkdir -p $D && { [ -s $D/token ] || head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > $D/token; }" >/dev/null
TOK=$(adb -s $S shell "cat $D/token" | tr -d '\r\n')
mkdir -p /tmp/mm2; echo -n $TOK > /tmp/mm2/token.$PORT
ARG=$TOK; [ -z "$HJ_AUTH" ] && ARG=dev
adb -s $S shell -n "cd $D && (setsid nohup app_process -Djava.class.path=$D/hj.dex /system/bin hj.MainKt $D/libhj_host.so $PORT $ARG $D/web ${3:-60} ${4:-3} ${5:-4} > $D/log.$PORT.txt 2>&1 < /dev/null & echo \$! > $D/pid.$PORT)"
adb -s $S forward tcp:$PORT tcp:$PORT
for i in {1..30}; do sleep 0.3; curl -s -m 1 localhost:$PORT/stats >/dev/null && break; done
curl -s -m 2 localhost:$PORT/stats >/dev/null || { echo "服务没起来，日志:"; adb -s $S shell "cat $D/log.$PORT.txt"; exit 1; }
echo "运行中的构建: $(curl -s -m 2 localhost:$PORT/build.txt 2>/dev/null)" >&2
[ -z "$HJ_AUTH" ] && echo "http://localhost:$PORT/" || echo "http://localhost:$PORT/?t=$TOK"
