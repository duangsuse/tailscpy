#!/usr/bin/env zsh
# 活镜 · 一条命令拉起（当前主线 = hj/：session + transport(axum/wtransport) + jni + Kotlin 四接口）。
#   ./dev.sh [up] [--build]   缺产物 / 源码更新才构建 → 推到 B → 起 host → 端口转发 → 打印查看页地址（已在跑就复用，不重启）
#   ./dev.sh status | logs | stop [--force]
#   ./dev.sh keepalive on|off|status   本机 systemd 用户定时器每分钟 `dev.sh up`：拔插手机 / adb 重启后自动恢复 8765（不会重启已在跑的 host）
# 默认开发模式：查看页 http://localhost:8765/ 不要令牌（host 不验令牌、只绑回环）。HJ_AUTH=1 = 令牌模式（http://localhost:8765/?t=<令牌>，令牌存 B 的 $MM2DIR/token，同时监听 tailscale 网卡）；换模式要先 stop。
# 白名单：hj/whitelist.txt（改完 stop 再 up）。
# 环境变量：B（adb 序列号）、HJ_PORT（默认 8765）、MM2DIR（B 上目录，默认 /data/local/tmp/mm2）。测试实例：HJ_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ./dev.sh
# 旧线（rd / host-net / host-adb / 录制器 8800）的脚本归档为 legacy/dev-legacy.sh，仍可用。
HERE=${0:A:h}
TMPPREFIX=$HOME/.cache/mm2/tmp/zsh; mkdir -p ${TMPPREFIX:h}   # /tmp 是共用的 tmpfs，满了会让 heredoc / mktemp 失败
if [[ $1 == keepalive ]]; then
  U=$HOME/.config/systemd/user; mkdir -p $U
  case ${2:-status} in
    on)
      # 不用 heredoc：zsh 的 heredoc 会写 /tmp（共用的 tmpfs，满了就写失败）
      printf '%s\n' '[Unit]' 'Description=huoj dev.sh up（保持 B 上的 host 与 adb 转发）' '[Service]' 'Type=oneshot' "Environment=PATH=$PATH" "ExecStart=$HERE/dev.sh up" 'TimeoutStartSec=120' > $U/huoj-dev.service
      printf '%s\n' '[Unit]' 'Description=每分钟确认 huoj host 在跑' '[Timer]' 'OnBootSec=30' 'OnUnitActiveSec=60' '[Install]' 'WantedBy=timers.target' > $U/huoj-dev.timer
      systemctl --user daemon-reload && systemctl --user enable --now huoj-dev.timer && echo "keepalive 已开（journalctl --user -u huoj-dev.service 看日志）" ;;
    off) systemctl --user disable --now huoj-dev.timer; rm -f $U/huoj-dev.service $U/huoj-dev.timer; systemctl --user daemon-reload; echo "keepalive 已关" ;;
    *) systemctl --user list-timers huoj-dev.timer --no-pager 2>&1 | head -4 ;;
  esac
  exit 0
fi
export MM2_PORT=${HJ_PORT:-${MM2_PORT:-8765}}
exec $HERE/hj/dev.sh "$@"
