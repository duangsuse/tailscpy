#!/usr/bin/env zsh
# 在 B 上启动 host 并做 adb forward。用法: ./run.sh [stop|status] [端口=7701] [host 参数…]（如 --record <B上目录>）
# 序列号取环境变量 B；只有一台设备时可省略。
# 独占防冲突：
#   - 本机按设备序列号 flock，两个 run.sh 不会同时起停同一台 B；
#   - UiAutomation 同一时刻只能有一个持有者：B 上已有别的端口的 host 在跑就拒绝（HJ_TAKEOVER=1 才先停它）；
#   - 只按 pid 文件杀自己那一个（不用 pkill -f），adb forward 只删自己那条（60 §8）；
#   - 先停再推（进程正映射着旧 dex 时往同一路径推会崩）。
cd ${0:A:h}
CMD=start; case $1 in stop|status) CMD=$1; shift;; esac
PORT=7701; [[ $1 == <-> ]] && { PORT=$1; shift; }
S=${B:-$(adb devices | awk 'NR>1 && $2=="device"{print $1; exit}')}
[ -n "$S" ] || { echo "没有设备（adb devices 为空；多台时设 B=<序列号>）" >&2; exit 1; }
D=${HJDIR:-/data/local/tmp/huoj}
A() { adb -s $S "$@" 9>&-; }   # 不让（可能被顺带拉起的）adb server 继承锁
RUN=/tmp/huoj/run; mkdir -p $RUN
exec 9>$RUN/device.$S.lock
flock -w 30 9 || { echo "另一个 run.sh 正在操作设备 $S（$RUN/device.$S.lock）" >&2; exit 1; }

# B 上正在跑的 host：输出 “pid port” 行
hosts() { A shell 'for p in $(pidof app_process app_process64 2>/dev/null); do c=$(tr "\0" " " < /proc/$p/cmdline 2>/dev/null); case "$c" in *hj.MainKt*) echo "$p $(echo "$c" | sed -n "s/.*--port \([0-9]*\).*/\1/p")";; esac; done' | tr -d '\r'; }

stop_port() {   # 停指定端口的 host（只按 pid 文件 / 命令行里的端口认）
  A shell "[ -f $D/pid.$1 ] && kill \$(cat $D/pid.$1) 2>/dev/null; rm -f $D/pid.$1" >/dev/null
  hosts | awk -v p=$1 '$2==p{print $1}' | while read pid; do A shell "kill $pid" >/dev/null; done
  A forward --remove tcp:$1 2>/dev/null   # 只删自己这条
}

case $CMD in
  status) H=$(hosts); [ -n "$H" ] && echo "$H" | awk '{print "host pid="$1" port="$2}' || echo "B 上没有 host"; exit 0;;
  stop) stop_port $PORT; echo "已停 $S:$PORT"; exit 0;;
esac

OTHER=$(hosts | awk -v p=$PORT '$2!=p')
if [ -n "$OTHER" ]; then
  if [ -n "$HJ_TAKEOVER" ]; then echo "$OTHER" | awk '{print $2}' | while read p; do stop_port $p; done
  else echo "B 上已有别的 host 在跑（UiAutomation 只能有一个持有者）：\n$OTHER\n用同一端口复用它，或 HJ_TAKEOVER=1 先停掉" >&2; exit 1; fi
fi
stop_port $PORT
sleep 0.7
[ -s out/hj.dex ] || { echo "先跑 ./build.sh" >&2; exit 1; }
A shell "mkdir -p $D" && A push out/hj.dex $D/ >/dev/null
SO=; [ -s ../host-net/out/arm64-v8a/libhj_host.so ] && A push ../host-net/out/arm64-v8a/libhj_host.so $D/ >/dev/null && SO="--so $D/libhj_host.so"
A shell -n "cd $D && (setsid nohup app_process -Djava.class.path=$D/hj.dex /system/bin hj.MainKt --port $PORT $SO $* > $D/log.$PORT.txt 2>&1 < /dev/null & echo \$! > $D/pid.$PORT)"
A forward tcp:$PORT tcp:$PORT >/dev/null
for i in {1..40}; do sleep 0.25; PORT=$PORT node ../e2e/hc.mjs ping 2>/dev/null | grep -q "\"ok\":true" && { echo "host 就绪 localhost:$PORT（设备 $S）"; exit 0; }; done
echo "host 没起来，日志:" >&2; A shell "cat $D/log.$PORT.txt" >&2; exit 1
