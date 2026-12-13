#!/usr/bin/env zsh
# 一条命令拉起 mm2：（缺产物 / 源码比产物新才）构建 → 推到 B → 起 host → 端口转发 → 打印查看页地址。
#   ./dev.sh [up] [--build]   拉起（已在跑就复用，不重启）。--build 强制重新构建；构建后要换新版本需先 stop
#   ./dev.sh status           各部分状态：host、连接数、当前会话、设备上的其它实例、动画设置
#   ./dev.sh stop [--force]   停 host（会话关闭时还原 B 的动画设置）；有查看端连着时拒绝，除非 --force
#   ./dev.sh logs             B 上 host 日志末尾
# 序列号：B 或 ANDROID_SERIAL，只有一台设备可省略。端口 MM2_PORT（8765）；设备目录 MM2DIR（/data/local/tmp/mm2）。
# 测试实例：MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ./dev.sh
# 不碰 mm1（/data/local/tmp/hj、8000/8001）和 huoj（/data/local/tmp/huoj、7701）。zsh 脚本，别用 bash 跑。
#
# 占用守卫（stop 与换新版本前）：B 上有已建立的 TCP 连接到 host 端口 = 有查看端连着（adb 转发、局域网、tailscale 都算）。
# 还没有的：WebTransport 走 UDP，看不到（N1 之后补）；驱动租约（N3.5）。
cd ${0:A:h}
CMD=${1:-up}; [[ $CMD == --* ]] && CMD=up || shift 2>/dev/null
BUILD=; FORCE=; for a in $@; do [ $a = --build ] && BUILD=1; [ $a = --force ] && FORCE=1; done
PORT=${MM2_PORT:-8765}
export MM2DIR=${MM2DIR:-/data/local/tmp/mm2}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/mm2/target} TMPDIR=${TMPDIR:-$HOME/.cache/mm2/tmp}
RUN=/tmp/mm2/run; mkdir -p $RUN $CARGO_TARGET_DIR $TMPDIR
exec 8>$RUN/dev.lock; flock -w 60 8 || { echo "另一个 dev.sh 正在运行" >&2; exit 1; }
# adb server 若由本脚本里的 adb 命令顺带拉起，会继承锁的 fd 8 并一直持有（之后所有 dev.sh 都拿不到锁）：先在不带 fd 8 的情况下把它起好
adb start-server >/dev/null 2>&1 8>&-
S=${B:-${ANDROID_SERIAL:-$(adb devices | awk 'NR>1 && $2=="device"{print $1; exit}')}}
[ -n "$S" ] || { echo "没有在线设备（adb devices）" >&2; exit 1; }
sh_b() { adb -s $S shell "$@" | tr -d '\r'; }
HEXPORT=$(printf '%04X' $PORT)

port_owner() { ss -ltnpH "sport = :$1" 2>/dev/null | grep -o '"[^"]*",pid=[0-9]*' | head -1; }
# B 上的 host 进程 pid（按本端口，不会匹配到别的实例）
host_pid() { sh_b "ps -A -o PID,ARGS | grep '[h]j.MainKt .*libhj_host.so $PORT ' | awk '{print \$1}' | head -1"; }
host_ping() { curl -s -m 2 -o /dev/null http://localhost:$PORT/stats; }
# 已建立的 TCP 连接数（本端口，B 上看 /proc/net/tcp；st=01 是 ESTABLISHED，local 端口在十六进制冒号之后）
conns() { sh_b "awk 'NR>1 && \$4==\"01\" && substr(\$2, index(\$2,\":\")+1)==\"$HEXPORT\"' /proc/net/tcp | wc -l"; }
# 有人在用 → 返回 0 并说明。--force 跳过
in_use() {
  [ -n "$FORCE" ] && return 1
  local n=$(conns)
  [ "${n:-0}" -gt 0 ] && { echo "有 $n 个查看端连接正连着 host（端口 $PORT）" >&2; return 0; }
  return 1
}
stale() {   # 源码比构建产物新
  [ -n "$(find Cargo.toml Cargo.lock */Cargo.toml daemon/build.sh ../hjvc/Cargo.toml ../hjvc/src ../proto/Cargo.toml ../proto/src session/src transport/src src viewer/src viewer/web daemon/src -type f -newer daemon/out/hj.dex 2>/dev/null | head -1)" ]
}
urls() {
  local dev=$(curl -s -m 2 localhost:$PORT/info | grep -c '"dev":true')
  local tok=$(cat /tmp/mm2/token.$PORT 2>/dev/null)
  if [ "$dev" = 1 ]; then
    echo "模式               开发（不要令牌，只绑回环；HJ_AUTH=1 换令牌模式，需先 stop）"
    echo "本机（adb 转发）   http://localhost:$PORT/"
  else
    echo "模式               令牌（同时监听 tailscale 网卡）"
    echo "本机（adb 转发）   http://localhost:$PORT/?t=$tok"
    local ts=$(sh_b "grep -o 'Tailscale 直连：ws://[0-9.]*' $MM2DIR/log.$PORT.txt 2>/dev/null | tail -1" | grep -o '[0-9.]*$')
    [ -n "$ts" ] && echo "tailscale 直连     http://$ts:$PORT/?t=$tok" || echo "tailscale 直连     （B 上没有 tailscale0，只能走 adb 转发）"
  fi
}

case $CMD in
up)
  if [ -n "$BUILD" ] || [ ! -s daemon/out/hj.dex ] || [ ! -s daemon/out/libhj_host.so ] || stale; then
    [ -z "$BUILD" ] && echo "== 产物缺失或源码更新，先构建"
    echo "== 构建"; daemon/build.sh > $RUN/build.log 2>&1 || { echo "构建失败，见 $RUN/build.log：" >&2; tail -15 $RUN/build.log >&2; exit 1; }
    tail -4 $RUN/build.log | grep -E "hj.dex|libhj_host.so"
    NEWBUILD=1
  fi
  if [ -n "$(host_pid)" ] && host_ping; then
    if [ -n "$NEWBUILD" ]; then
      echo "== host 已在跑，跑的是旧构建；换新版本要先 ./dev.sh stop（--build 不会替你重启正在跑的实例）"
    else
      echo "== host 已在跑（B 上 pid $(host_pid)），复用"
    fi
  else
    own=$(port_owner $PORT)
    if [ -n "$own" ] && [[ $own != *'"adb"'* ]]; then
      echo "本机端口 $PORT 被别的进程占着（$own），不杀；换 MM2_PORT 或先处理它" >&2; exit 1
    fi
    echo "== 起 host（B:$MM2DIR 端口 $PORT）"
    daemon/run.sh $S $PORT > $RUN/run.log 2>&1 || { echo "起不来：" >&2; tail -15 $RUN/run.log >&2; exit 1; }
    grep -E "已推送|运行中的构建" $RUN/run.log
  fi
  echo
  urls
  echo
  echo "构建     $(curl -s -m 2 localhost:$PORT/build.txt)"
  echo "状态     ./dev.sh status    日志  ./dev.sh logs    停止  ./dev.sh stop"
  ;;
status)
  p=$(host_pid)
  if [ -n "$p" ]; then echo "host     运行中 B 上 pid=$p  端口 $PORT  目录 $MM2DIR"; else echo "host     未运行（端口 $PORT）"; fi
  if host_ping; then
    echo "转发     localhost:$PORT 通  构建 $(curl -s -m 2 localhost:$PORT/build.txt)"
    curl -s -m 2 localhost:$PORT/stats | python3 -c 'import json,sys; d=json.load(sys.stdin); print("会话     pkg=%r %sx%s  已发 %s 帧 %.0f KB  池 %s 条  校验 ok/bad/lost %s/%s/%s" % (d["pkg"], d["w"], d["h"], d["frames"], d["bytes"]/1024, d["pool_strips"], d["verify_ok"], d["verify_bad"], d["verify_lost"]))'
  else
    echo "转发     localhost:$PORT 不通"
  fi
  echo "连接     $(conns) 个查看端连着（TCP；WebTransport 的 UDP 看不到）"
  echo "同设备上的 hj.MainKt 实例（含 mm2 自己的；别人的只读，不碰）："
  sh_b "ps -A -o PID,ARGS | grep '[h]j.MainKt' | cut -c1-140" | sed 's/^/  /'
  echo "动画设置 $(for k in window_animation_scale transition_animation_scale animator_duration_scale disable_window_blurs; do printf '%s=%s ' ${k%%_*} $(sh_b "settings get global $k"); done)  （有会话时 mm2 会关掉动画，关会话后还原）"
  ;;
stop)
  p=$(host_pid)
  [ -z "$p" ] && { echo "host 没在跑（端口 $PORT）"; adb -s $S forward --remove tcp:$PORT 2>/dev/null; exit 0; }
  in_use && { echo "拒绝停止；确定要停就加 --force" >&2; exit 1; }
  daemon/run.sh $S $PORT stop
  echo "已停（B 上 pid $p），转发已移除"
  ;;
logs)
  echo "== host（B:$MM2DIR/log.$PORT.txt）"; sh_b "tail -25 $MM2DIR/log.$PORT.txt"
  ;;
*) echo "用法: ./dev.sh [up|status|stop|logs] [--build] [--force]" >&2; exit 2;;
esac
