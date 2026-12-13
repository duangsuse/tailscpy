#!/usr/bin/env zsh
# 一条命令拉起测试 / 录制工具环境：产物软链 → （缺产物才）构建 → B 上的 host → 本机录制器网页 + 查看页静态服务。
#   ./dev.sh [up] [--build]   拉起（已在跑的部分复用，不重启）
#   ./dev.sh status           各部分状态 + 当前驱动租约
#   ./dev.sh stop [--force]   停录制器和 host（还原 B 的设置）；有人正在驱动会话 / 录制未保存时拒绝，除非 --force
#   ./dev.sh logs             B 上 host 日志末尾 + 录制器日志末尾
# 序列号取 B（只有一台设备可省略）；端口：HJ_PORT（host 调试口，7701）、HJ_REC_PORT（录制器，8800）、HJ_VIEW_PORT（查看页，8766；8765 留给旧 up.sh 的习惯用法）。
# 独占：本脚本自身 flock 单实例；host 起停按设备 flock（host-adb/run.sh）；会话驱动靠 host 的租约（e2e/lib/host.mjs lease）。
cd ${0:A:h}
CMD=${1:-up}; [[ $CMD == --* ]] && CMD=up || shift 2>/dev/null
BUILD=; FORCE=; for a in $@; do [ $a = --build ] && BUILD=1; [ $a = --force ] && FORCE=1; done
PORT=${HJ_PORT:-7701}; RPORT=${HJ_REC_PORT:-8800}; VPORT=${HJ_VIEW_PORT:-8766}
RUN=/tmp/huoj/run; mkdir -p $RUN
exec 8>$RUN/dev.lock; flock -w 60 8 || { echo "另一个 dev.sh 正在运行" >&2; exit 1; }

links() {   # 产物一律在 /tmp/huoj 下（90 §1.6）；/tmp 清空后重建
  for d in target host-adb/out host-net/out viewer/dist bench/out e2e/out; do
    mkdir -p /tmp/huoj/$d; [ -L $d ] || { [ -e $d ] && { echo "$d 不是软链，先移走它" >&2; exit 1; }; ln -s /tmp/huoj/$d $d; }
  done
}
alive() { [ -f $RUN/$1.pid ] && kill -0 $(cat $RUN/$1.pid) 2>/dev/null; }
port_owner() { ss -ltnpH "sport = :$1" 2>/dev/null | grep -o 'pid=[0-9]*' | head -1 | cut -d= -f2; }
# 后台服务：svc <名字> <端口> <命令…>；已在跑就复用；端口被别人占着就报出占用者
svc() {
  local name=$1 port=$2; shift 2
  if alive $name; then echo "== $name 已在跑，复用"; return 0; fi
  local own=$(port_owner $port)
  [ -n "$own" ] && { echo "端口 $port 已被别的进程占用（pid $own：$(ps -o args= -p $own)）" >&2; return 1; }
  echo "== $name"
  "$@" > $RUN/$name.log 2>&1 < /dev/null 8>&- &!
  echo $! > $RUN/$name.pid
  for i in {1..40}; do curl -s -o /dev/null --max-time 1 http://localhost:$port/ && return 0; sleep 0.25; done
  echo "$name 没起来：" >&2; tail -5 $RUN/$name.log >&2; return 1
}
# 有人正在用会话（持租约且没闲置，或录制器里有未保存的录制）→ 返回非 0 并说明。--force 跳过
in_use() {
  [ -n "$FORCE" ] && return 1
  local l=$(PORT=$PORT node e2e/hc.mjs lease_info 2>/dev/null)
  if echo "$l" | grep -q '"owner"'; then
    node -e 'const l=JSON.parse(process.argv[1]).lease; const idle=l.idleLimitMs>0&&l.idleMs>l.idleLimitMs; if(!idle){console.error(`会话正被 ${l.owner} 驱动（${Math.round(l.idleMs/1000)}s 前有操作）`);process.exit(0)} process.exit(1)' "$l" && return 0
  fi
  if echo "$l" | grep -q '"viewer":true'; then echo "查看端（浏览器）正连着一个会话" >&2; return 0; fi
  if alive recorder && curl -s --max-time 1 http://localhost:$RPORT/api/state | grep -q '"rec":{'; then echo "录制器里有未保存的录制（先点“保存此重录”）" >&2; return 0; fi
  return 1
}
host_ping() { PORT=$PORT node e2e/hc.mjs ping 2>/dev/null | grep -q '"ok":true'; }

case $CMD in
up)
  links
  if [ -n "$BUILD" ] || [ ! -s host-adb/out/hj.dex ] || [ ! -s host-net/out/arm64-v8a/libhj_host.so ] || [ ! -s viewer/dist/main.js ]; then
    echo "== 构建"; ./build.sh || exit 1
  fi
  # --lan：开发时本机浏览器经局域网连 B 的 WebTransport（默认只绑回环 + tailnet，50 §5）
  if host_ping; then echo "== host 已在跑（localhost:$PORT），复用"
  else echo "== host"; host-adb/run.sh $PORT --lan --viewer http://localhost:$VPORT/ 8>&- || exit 1; fi
  svc recorder $RPORT node e2e/recorder.mjs --port $RPORT --host $PORT || exit 1
  svc viewer $VPORT node viewer/serve.mjs $VPORT || exit 1
  echo
  echo "录制器   http://localhost:$RPORT/   （也是旁观窗口）"
  S=${B:-$(adb devices | awk 'NR>1 && $2=="device"{print $1; exit}')}
  U=$(adb -s $S shell "cat /data/local/tmp/huoj/url.txt 2>/dev/null" | tr -d '\r')
  V=$(echo $U | awk '$1=="tailnet"{print $2; exit}'); [ -n "$V" ] || V=$(echo $U | awk '$1=="lan"{print $2; exit}')
  [ -n "$V" ] && echo "查看页   http://localhost:$VPORT/#${V#*\#}" || echo "查看页   B 没有本机可达的地址（需同一 Wi-Fi 或 tailnet）"
  echo "调试口   PORT=$PORT node e2e/hc.mjs status"
  echo "停止     ./dev.sh stop"
  ;;
status)
  for n in recorder viewer; do alive $n && echo "$n 运行中 pid=$(cat $RUN/$n.pid)" || echo "$n 未运行"; done
  host-adb/run.sh status
  host_ping && PORT=$PORT node e2e/hc.mjs status || echo "调试口   localhost:$PORT 不通"
  ;;
stop)
  in_use && { echo "拒绝停止；确定要停就加 --force" >&2; exit 1; }
  for n in recorder viewer; do alive $n && kill $(cat $RUN/$n.pid); rm -f $RUN/$n.pid; done
  host-adb/run.sh stop $PORT
  ;;
logs)
  S=${B:-$(adb devices | awk 'NR>1 && $2=="device"{print $1; exit}')}
  echo "== host（B:/data/local/tmp/huoj/log.$PORT.txt）"; adb -s $S shell "tail -20 /data/local/tmp/huoj/log.$PORT.txt"
  for n in recorder viewer; do echo "== $n（$RUN/$n.log）"; tail -10 $RUN/$n.log 2>/dev/null; done
  ;;
*) echo "用法: ./dev.sh [up|status|stop|logs] [--build]" >&2; exit 2;;
esac
