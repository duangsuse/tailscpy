# mm1 —— 活镜的重写主线

把 B（Android 手机）的一块虚拟屏，以**逐像素无损**的方式传到 A（浏览器/另一台手机），
并把 A 上的点按 / 滑动 / 滚轮 / 返回注入回 B。

```
mm1/
  viewer/    A 端：Rust→WASM（hj-mm1-viewer）+ ES6 页面（web/hj.js；e2e 自动脚本单独放 web/auto.js，按需加载）
  host/      B 端：Rust（hj-host，NDK .so）——会话、编码线程、tile 地图、HTTP 调参
  daemon/    B 端：Kotlin 平台层（虚拟屏、ImageReader、输入注入、动画、Activity 栈）+ 构建脚本
  doc/       工程笔记（模块贡献表、识别判定、易错点、tile 地图、协议综述 + 可视化 HTML）
```

## 一条命令构建

```sh
mm1/daemon/build.sh            # WASM 查看器 + NDK .so + Kotlin dex → mm1/daemon/out/
mm1/daemon/build.sh <序列号>   # 顺便推到设备的 /data/local/tmp/hj/
mm1/daemon/run.sh <序列号> 8000   # 起守护进程 + adb forward（令牌写 /tmp/hj-token.8000）
```

启动时会打印两个地址：
- `http://127.0.0.1:8000/?t=…` —— 开发通道（adb 转发）；
- `ws://<tailscale-ip>:8000/?t=…` —— **产品路径**（另一台手机/电脑直连；设备上没有 tailscale0 就没有这条）；
- 同一端口还有 **WebTransport（QUIC）**：`https://<tailscale-ip>:8000/?t=…`，页面会自动优先用它（能固定自签证书，丢包不阻塞）。

测试实例用第二个目录与端口（**别覆盖用户正在用的 8000**）：

```sh
HJDIR=/data/local/tmp/hj-test mm1/daemon/build.sh <序列号>
HJDIR=/data/local/tmp/hj-test mm1/daemon/run.sh <序列号> 8001
e2e/run.py --port 8001 --app com.miui.calculator --auto calc
```

## 不用真机也能验证查看器

`mm1/viewer` 自带一个**假的 B 端**（真的握手、真的编码帧、真的走 WebSocket，只是画面是合成图案）：

```sh
cargo build --release -p hj-mm1-viewer --example mock_b
target/release/examples/mock_b 18099        # 服务 mm1/viewer/web
# 浏览器打开 http://127.0.0.1:18099/?t=<64位十六进制>&app=demo
```

它同时提供 `/tune`、`/stats`、`/report`、`/shot`、`/tilemap`，所以 **`e2e/run.py` 的自动脚本能对着它跑**：

```sh
printf 'ab%.0s' {1..32} > /tmp/hj-token.18099
e2e/run.py --port 18099 --app demo --auto calc --w 750 --h 1625 --dpi 200
```

→ 客户端整条链路（页面 → WASM → 解码 → canvas → 报告）**不用真机就能回归**；
真机跑法只是把 B 换成真的守护进程（`mm1/daemon/run.sh`）。

## 一键自检

```sh
mm1/check.sh                  # 单元测试 → 构建 → 免真机回归
mm1/check.sh <序列号>         # 再加：推设备、起 8001 测试实例、真机 e2e
```

## 测什么

| 目标 | 怎么测 |
|---|---|
| 0px（逐像素相等） | `cargo test -p hj-codec`（含 `tests/tile.rs`：滚完 60 行后长截图逐像素等于原页面） |
| 协议往返与字节数 | `cargo test -p hj-proto` |
| 主机端行为（会话/背压/调参/层列表） | `cargo test -p hj-host` |
| 下行字节的模块贡献 | `cargo run --release -p hj-codec --example ablate -- ~/corpus/razr-20261117` |
| 端到端延迟 | `e2e/run.py --port 8001 --auto calc|scroll|wheel|back|canvas|fling`（需要真机 B） |

## 页面上的键

| 键 | 作用 |
|---|---|
| `r` | 每帧操作线框（A 端解码时记下本帧执行的操作矩形，按层着色，0.7 秒淡出） |
| `l` | 展开/收起左上角的**只读**层列表 |
| `Esc` / 浏览器返回 | 应用返回 |

左下角状态：`0Kb/s 30fps, ms:8 S:1`（S = Activity 栈深度，O = 内容原点）。
右面板（⚙）与原版一致：lil-gui 调参（**按 App 分别记**）+ 只读统计 + 「长截图（tile 地图导出）」。

## 文档

见 [doc/](doc/)：

| 文件 | 内容 |
|---|---|
| [doc/00-overview.md](doc/00-overview.md) | 总览：三层数据模型、端到端数据流 |
| [doc/10-codec-modules.md](doc/10-codec-modules.md) | **每个编码模块**：字节贡献 + 耗时（表） |
| [doc/20-recognition.md](doc/20-recognition.md) | 识别与判定：滚动、滚动条、返回/历史栈、换页、分类、A11y |
| [doc/25-tile-map.md](doc/25-tile-map.md) | **tile 地图**：内容坐标、两端各维护什么、长截图 |
| [doc/30-protocol.md](doc/30-protocol.md) | 控制面协议框架 |
| [doc/40-pitfalls.md](doc/40-pitfalls.md) | 易错点总表 |
| [doc/60-latency.md](doc/60-latency.md) | 真机延迟实测（分场景 p50/p90 + 分段） |
| [doc/50-mm1-design.md](doc/50-mm1-design.md) | 重写的设计决策 |
| [doc/ov/](doc/ov/) | 人类可读综述（mermaid）+ 单页可视化 HTML（[架构](doc/ov/architecture.html)、[字节与延迟](doc/ov/bytes-and-latency.html)、[tile 地图](doc/ov/tile-map.html)） |
