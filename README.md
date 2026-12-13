# 活镜投屏

> **当前主线是 [`v2/`](v2/)（goal-v2 的 S0–S1 已完成，见 [goal-v2.md](goal-v2.md)）**；下面的 rd / host-net / host-adb / 录制器是旧线，保留作参考，脚本改名为 `dev-legacy.sh`。
>
> ```sh
> ./dev.sh                  # 缺产物才构建 → 推到 B → 起 host → adb 转发 → 打印查看页地址；已在跑就复用
> ./dev.sh keepalive on     # 本机 systemd 定时器每分钟 `dev.sh up`：拔插手机 / adb 重启后自动恢复
> ./dev.sh status | logs | stop [--force] | --build
> # 查看页 http://localhost:8765/（开发模式，不要令牌）；HJ_AUTH=1 ./dev.sh = 令牌模式 ?t=<令牌>
> # 白名单：v2/whitelist.txt（改完 ./dev.sh stop 再 ./dev.sh）
# 查看页键盘直通 B：可打印字符 / 中文输入法 / 回车 退格 方向 翻页…；Ctrl+V = 本机剪贴板 → B 并粘贴，Ctrl+C = B 的复制 → 本机剪贴板（面板里也有按钮）。面板热键是 Alt+R / Alt+L / Alt+G；B 端只放行打字用的键码，HOME / 最近任务 / 电源 / 音量一律拦（v2/doc/PROTOCOL.md「键盘、文字、剪贴板」）
# 编译缓存在 ~/.cache/mm2/target（dev.sh 设的 CARGO_TARGET_DIR）。dev/test 构建已设 debug=line-tables-only（v2/Cargo.toml）；别跑 `cargo test --release`（会在 release 里多存一整套 panic=unwind 的依赖）；cargo 不回收旧变体，膨胀了就 `rm -rf ~/.cache/mm2/target/debug`（重编约 15 s）
# /tmp 是共用 tmpfs、满了 test.sh 写不进日志：MM2_RUN=$HOME/.cache/mm2/run v2/viewer/test.sh
> cargo test --workspace    # 在 v2/ 下：codec / proto / session / transport（含 WebTransport 回环）
> v2/viewer/test.sh         # 免真机回归：真 session+transport + 假平台 + 无头 Chrome
> cargo run --release -p hj-bench -- --twice ~/corpus/trace    # S0 重放评测，见 v2/bench/README.md
> ```

把 Android 设备（B）上**单个白名单 App** 投到浏览器（A）：A 里点 / 滑 / 返回，B 的画面以单画布回传。目标链路 300–800 KB/s（Tailscale）。

- 规则与总览：[GOAL.md](GOAL.md)（金标准 [IDEA.md](IDEA.md)），任务入口 [doc/90-tasks.md](doc/90-tasks.md)。
- 进度：**M0 工具链**（见 [doc/91-m0.md](doc/91-m0.md)）。

## 一条命令拉起测试 / 录制环境

```sh
./dev.sh            # 产物软链到 /tmp/huoj → 缺产物才构建 → 起 B 上的 host → 录制器 http://localhost:8800/ + 查看页静态服务 :8766，打印查看页 URL
./dev.sh status     # 各部分状态 + 当前是谁在驱动会话
./dev.sh logs       # host / 录制器日志末尾
./dev.sh stop       # 停录制器和 host（B 的动画 / 模糊设置随之还原）
./dev.sh --build    # 强制重新构建再拉起
```

序列号取 `B=<adb 序列号>`（只有一台设备可省略）；端口 `HJ_PORT`（host 调试口，默认 7701）、`HJ_REC_PORT`（录制器，默认 8800）、`HJ_VIEW_PORT`（查看页，默认 8766）。查看页 URL 带 B 的地址、证书 hash 和 token（`#b=…&h=…&t=…`），优先 tailnet 地址，其次同一 Wi-Fi 的局域网地址（dev.sh 给 host 加了 `--lan`）。已在跑的部分直接复用，不会重启（录制器里未保存的草稿不会丢）。

**旁观**：录制器页面同时是旁观窗口——不管会话是录制器、场景 runner、探针还是 Claude 开的，左侧都实时显示 B 的虚拟屏，标签页标题和状态行显示 `👁 <谁> · <包名>`。

### 独占与防冲突

| 冲突 | 处理 |
|---|---|
| 两个工具同时驱动同一会话（点按、open…） | host 的**驱动租约**：绑在调试口连接上，断开即释放。场景 runner / 回放 / 探针启动时取租约，别人在驱动就报 `busy: 会话正被 X 驱动` 退出（`HJ_LEASE_WAIT_MS=60000` 改为排队等待）。**人优先**：录制器里选 App / 点回放会接管，被接管的工具下一条命令收到 `lost`。只读命令（取帧、树、栈、状态）不受限 |
| 两个 `run.sh` / `dev.sh` 同时起停 | 本机 flock：`/tmp/huoj/run/device.<序列号>.lock`、`/tmp/huoj/run/dev.lock` |
| B 上已有别的端口的 host（UiAutomation 只能有一个持有者） | `run.sh` 拒绝启动并列出它；`HJ_TAKEOVER=1` 才先停掉 |
| 端口被别的进程占着 | `dev.sh` 报出占用者 pid，不会误把它当成自己的录制器复用 |
| 你同时在用手机 | App 跑在独立虚拟屏上，注入只发往该屏，输入法在虚拟屏上隐藏；但**动画 / 模糊是全局设置**，会话期间物理屏也没有动画（关会话或 host 被杀后 2 秒内还原）。`open` 会先 `force-stop` 该 App 以保证冷启动 |
| 你同时在用电脑 / Chrome | Claude 只在后台标签页里用 CDP 操作，不抢焦点、不动系统鼠标键盘；只碰标题带“活镜”的标签页 |
| 停 host 误伤 | 只按 pid 文件 / 命令行端口结束自己那个；`adb forward` 只删自己那条 |

## 参考实现（Python，`ref/`）

codec 的精简参考实现，线格式与 Rust `mm2/codec` 的操作流一致，用作规格与离线消融沙盒（详见 [goal-v2.md §9.5](goal-v2.md)）。依赖只有 `uv`。

```sh
ref/eval.py --selftest                          # 一键：合成滚动场景，逐帧 0px + COPY / 条带池 / FRAME_REF 命中 + 两次运行一致（~10 s，免真机免语料）
ref/eval.py ~/corpus/razr-20261117 --twice      # 真语料：786 帧逐帧 0px、分 App 字节表、流哈希两次相同
ref/eval.py <语料> --clock 200 --opt pool_bytes=0   # 200 ms 真实节奏 + 消融（参数表见 ref/codec.py 的 PARAMS）
```

## 录制与回放

```sh
# 人工录制（网页）：./dev.sh 后打开 http://localhost:8800/，选 App 即开始，右键 / Esc = 返回，“保存此重录”落盘
node e2e/run.mjs [--repeat 3]                     # 命令行回放 e2e/cases/*.jsonl（逐步截图比对）
node e2e/scenario.mjs cold-open com.android.settings      # 场景：cold-open / enter-back / scroll-down-up
node e2e/scenario.mjs all com.android.settings --rec --twice   # 同时录语料（80 §3）到 ../corpus/trace/…，连跑两次比对
node e2e/replay.mjs list <trace目录>               # 时间线摘要 + 时间戳单调检查
node e2e/replay.mjs export <trace目录> <帧号> out.png
```

格式与已知限制见 [e2e/README.md](e2e/README.md)。

## bench

```sh
cargo run --release -p bench -- <trace目录…> --out bench/out     # 朴素基线 + 网络模型 + x264 对照；同一输入两次输出逐字节相同
cargo run --release -p bench -- --sample --out bench/out          # 合成 trace，免真机
```

报表在 `bench/out/<日期>-<git 短 hash>/`：`report.md` / `report.json`（无墙钟）、`frames.csv`、`timing.json`（墙钟耗时）。

## 探针

```sh
node e2e/probe.mjs all|p1|p2|p4|p7|p8|jpeg [pkg…]   # 写 doc/probe-<设备>.json
node e2e/probe-md.mjs                               # 渲染 doc/probe-<设备>.md
```

## 调试口（host 的 127.0.0.1:7701，一行 JSON）

```sh
node e2e/hc.mjs ping | status | apps | stack | tree | lease_info
node e2e/hc.mjs open pkg=com.android.settings      # 改设置 → 建虚拟屏 → 连 A11y → 冷启动 App
node e2e/hc.mjs png /tmp/huoj/e2e/out/f.png        # 当前帧（无状态栏）
node e2e/hc.mjs '{"cmd":"tap","x":540,"y":1066,"settle":{},"stack":true}'
node e2e/hc.mjs '{"cmd":"wheel","x":500,"y":1600,"v":-0.6}'    # 滚轮（格），精确像素公式见 e2e/lib/wheel.mjs
node e2e/hc.mjs back | key code=4 | text s=你好 | clipget | close
node e2e/hc.mjs rec_start dir=/data/local/tmp/huoj/rec/x … rec_stop    # 语料录制；也可 host 参数 --record <目录>
```

## 构建与推送

```sh
./build.sh                       # rd.wasm、libhj_host.so（arm64）、hj.dex、bench；产物都在 /tmp/huoj（仓库里是软链）
host-adb/run.sh [端口]           # 先停同端口旧 host → 推 dex + .so → 起 host → adb forward
host-adb/run.sh stop|status [端口]
cargo test -p rd -p bench
```

<details>
<summary>工具链（mise -g）</summary>

```sh
mise use -g rust@stable
rustup target add aarch64-linux-android wasm32-unknown-unknown
mise use -g "cargo:cargo-ndk@4"
mise use -g android-sdk@23.0        # 再装：platforms;android-35  build-tools;35.0.0  ndk;30.0.16248370
export ANDROID_HOME=$(mise where android-sdk) ANDROID_NDK_HOME=$ANDROID_HOME/ndk/30.0.16248370
mise use -g kotlin@2.4.21           # JDK 用系统自带（17+）
mise use -g node@latest bun@latest
```

另需 adb；ffmpeg 给 bench 的 x264 对照（没有就跳过）。
</details>

## 目录

| 目录 | 内容 |
|---|---|
| `host-adb/` | Kotlin（app_process）：虚拟屏、采集、A11y、注入、设置还原、录制、调试口与驱动租约 |
| `rd/` | Rust：两端与 bench 共用的核心（M0 只有行 hash） |
| `host-net/` | Rust：和 rd 链进同一个 .so（M0 是 JNI 空壳） |
| `viewer/` | TS + rd.wasm（M0 空壳） |
| `bench/` | Rust：帧重放、朴素基线、网络模型、报表、x264 对照 |
| `e2e/` | JS：调试口客户端、人工录制器、回放、场景 runner、探针 |
| `ref/` | Python：codec 精简参考实现 + 评估台（`ref/eval.py --selftest` 一键） |
| `cmp-scp/`、`old/`、`old-ov/` | 参考 / 对比用，不要改 |

## 查看端（浏览器看 / 点 B 上的 App）

`./dev.sh` 打印的“查看页”URL 直接打开。右上角选 App；左键点 / 长按，右键或 Esc = 返回；键盘打字（输入框有焦点时）。
**有 Scroll 区域的页面**（A11y 有纵向列表）：滚轮 / 纵向拖动在本地滚动（见过的内容零流量，B 的采集头随后跟上补缺行）；`l` 面板显示视口 / 已知范围，可“导出长截屏 PNG”；`r` 看每次更新的矩形。吸顶条带、不响应滚轮的容器自动退回跟随模式（远端滚动，整屏差分 + 位移 Copy）。
测试钩子：`__hj.S`（applied / applyMs / resyncs / scroll）、`__hj.snapshot()`（从 wasm 内存合成 A 当前画面）、`__hj.exportLong()`。
