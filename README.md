# 活镜 · 单 App 远程显示

Android 端采集一个白名单 App，浏览器通过 WASM 重建屏幕、发送交互。**[v3 开发任务](goal-v3.md)** · [独立编解码库 HJVC](hjvc/README.md) · [协议](hj/doc/PROTOCOL.md) · [评测](hj/bench/README.md)

```sh
./dev.sh up                  # 缺产物或过期才构建；复用已运行的实例
./dev.sh status              # 或 logs / stop / keepalive on|off|status
# 换版本：确认没人使用，再 ./dev.sh stop && ./dev.sh up --build
```

`B` 选 adb 设备；`HJ_PORT` 默认 8765。默认开发实例只监听回环；`HJ_AUTH=1` 启用令牌模式。白名单 [hj/whitelist.txt](hj/whitelist.txt) 改后重启。测试用独立端口和设备目录，不要挤掉日常会话。可打印文字、输入法、常用编辑键与剪贴板走会话控制面；面板快捷键 Alt+R 切换操作线框，Alt+L 查看图层统计、帧率与码率（kbit/s）、协议和主机。左下角为下行速率（`↓{整数}KB/s`，十进制），两处都取最近 3 秒的滑动平均。Alt+L 可选运动照片 Q40 / Q60（默认）/ Q85 / 始终无损；静止满 1 秒直接补齐无损。滚动重投影只影响显示。

## 主线：`hjvc/`、`proto/`、`hj/`

| 目录 | 职责 |
|---|---|
| `hj/src/`、`hj/daemon/` | `hj-host` JNI 入口、Kotlin 采集/注入、构建与推送 |
| `hjvc/` | 独立 `hjvc` crate；流操作 `set_hint` / `enc` / `dec` |
| `proto/`、`hj/session/`、`hj/transport/` | 帧头与控制协议、应用策略、录制与调度、WS/WT |
| `hj/viewer/` | WASM 适配、显示、输入、浏览器回归 |
| `hj/bench/`、`hj/e2e/`、`hj/check.sh` | 重放、真机自动化、免真机自检 |
| `hj/doc/`、`hj/ref/` | 协议、历史设计与 Python 参考；不是实现入口 |
| `legacy/` | 独立旧工作区，仅归档；不参与主线构建 |

```sh
cd hj
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/mm2/target}
cargo test --locked --workspace       # Rust；仅测库加 -p hjvc 替代 --workspace
./check.sh                           # 再构建 WASM / Android，模拟平台 + 真浏览器
cargo run --release -p hj-bench -- --twice ~/corpus/trace
```

主线工具版本见 `hj/.mise.toml`。完整构建需要 Android SDK/NDK、JDK、Kotlin、cargo-ndk、wasm32-unknown-unknown；单独开发 HJVC 不需要 Android 工具链。发行构建缓存与测试大文件放磁盘，不要塞进共享 `/tmp`。旧版任务见 [goal-v2](legacy/goal-v2.md)。
