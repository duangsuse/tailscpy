#!/usr/bin/env zsh
# 一条命令拉起测试 / 录制工具环境：产物软链 → （缺产物才）构建 → B 上的 host → 本机录制器网页。
#   ./dev.sh [up] [--build]   拉起（已在跑的部分复用，不重启）
#   ./dev.sh status           各部分状态 + 当前驱动租约
#   ./dev.sh stop             停录制器和 host（还原 B 的设置）
#   ./dev.sh logs             B 上 host 日志末尾 + 录制器日志末尾
# 序列号取 B（只有一台设备可省略）；端口：HJ_PORT（host 调试口，7701）、HJ_REC_PORT（录制器，8800）。
# 独占：本脚本自身 flock 单实例；host 起停按设备 flock（host-adb/run.sh）；会话驱动靠 host 的租约（e2e/lib/host.mjs lease）。
cd ${0:A:h}
CMD=${1:-up}; [[ $CMD == --* ]] && CMD=up || shift 2>/dev/null
BUILD=; for a in $@; do [ $a = --build ] && BUILD=1; done
PORT=${HJ_PORT:-7701}; RPORT=${HJ_REC_PORT:-8800}
RUN=/tmp/huoj/run; mkdir -p $RUN
exec 8>$RUN/dev.lock; flock -w 60 8 || { echo "另一个 dev.sh 正在运行" >&2; exit 1; }

links() {   # 产物一律在 /tmp/huoj 下（90 §1.6）；/tmp 清空后重建
  for d in target host-adb/out host-net/out viewer/dist bench/out e2e/out; do
    mkdir -p /tmp/huoj/$d; [ -L $d ] || { [ -e $d ] && { echo "$d 不是软链，先移走它" >&2; exit 1; }; ln -s /tmp/huoj/$d $d; }
  done
}
rec_alive() { [ -f $RUN/recorder.pid ] && kill -0 $(cat $RUN/recorder.pid) 2>/dev/null; }
port_owner() { ss -ltnpH "sport = :$1" 2>/dev/null | grep -o 'pid=[0-9]*' | head -1 | cut -d= -f2; }
host_ping() { PORT=$PORT node e2e/hc.mjs ping 2>/dev/null | grep -q '"ok":true'; }

case $CMD in
up)
  links
  if [ -n "$BUILD" ] || [ ! -s host-adb/out/hj.dex ] || [ ! -s host-net/out/arm64-v8a/libhj_host.so ]; then
    echo "== 构建"; ./build.sh || exit 1
  fi
  if host_ping; then echo "== host 已在跑（localhost:$PORT），复用"
  else echo "== host"; host-adb/run.sh $PORT 8>&- || exit 1; fi
  if rec_alive; then echo "== 录制器已在跑，复用"
  else
    echo "== 录制器"
    OWN=$(port_owner $RPORT)
    [ -n "$OWN" ] && { echo "端口 $RPORT 已被别的进程占用（pid $OWN：$(ps -o args= -p $OWN)）。停掉它或设 HJ_REC_PORT" >&2; exit 1; }
    node e2e/recorder.mjs --port $RPORT --host $PORT > $RUN/recorder.log 2>&1 < /dev/null 8>&- &!
    echo $! > $RUN/recorder.pid
    for i in {1..40}; do curl -s -o /dev/null --max-time 1 http://localhost:$RPORT/ && break; sleep 0.25; done
    curl -s -o /dev/null --max-time 1 http://localhost:$RPORT/ || { echo "录制器没起来（端口 $RPORT 被占？）：" >&2; tail -5 $RUN/recorder.log >&2; exit 1; }
  fi
  echo
  echo "录制器   http://localhost:$RPORT/"
  echo "调试口   PORT=$PORT node e2e/hc.mjs status"
  echo "停止     ./dev.sh stop"
  ;;
status)
  rec_alive && echo "录制器   运行中 pid=$(cat $RUN/recorder.pid) http://localhost:$RPORT/" || echo "录制器   未运行"
  host-adb/run.sh status
  host_ping && PORT=$PORT node e2e/hc.mjs status || echo "调试口   localhost:$PORT 不通"
  ;;
stop)
  rec_alive && kill $(cat $RUN/recorder.pid); rm -f $RUN/recorder.pid
  host-adb/run.sh stop $PORT
  ;;
logs)
  S=${B:-$(adb devices | awk 'NR>1 && $2=="device"{print $1; exit}')}
  echo "== host（B:/data/local/tmp/hj/log.$PORT.txt）"; adb -s $S shell "tail -20 /data/local/tmp/hj/log.$PORT.txt"
  echo "== 录制器（$RUN/recorder.log）"; tail -20 $RUN/recorder.log 2>/dev/null
  ;;
*) echo "用法: ./dev.sh [up|status|stop|logs] [--build]" >&2; exit 2;;
esac
