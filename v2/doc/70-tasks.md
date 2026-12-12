# 70 · 执行入口（给 Sonnet high）

先读 [README](README.md) 的“先读这三条”和 [00-overview](00-overview.md) §3–§4，再从 N0.1 开始，**按顺序**做。每个任务块自带“读 / 做 / 确认 / 卡住时”。遇到引用再回头读对应文件，不要一次读完所有文档。

## 1. 通用规则

### 1.1 任务块格式

```
### Nx.y 标题
读：先读哪几节
做：具体改什么（点名文件）
确认：命令 + 预期输出（必须能自动判对错）
卡住时：这一步最可能出什么问题、怎么退
```

“确认”没通过就是没做完。不要用“看起来对”代替。

### 1.2 十二条规则

1. **一个任务一个机制。** 做完立刻跑 `gate.sh`（N0.5 之后；之前跑 `cargo test --workspace`），不顺手改别的。
2. **复制，不要重写。** 先 `cp` 来源文件，再做最小改动。来源在 [10-architecture](10-architecture.md) §2 的取舍表里。
3. **只读区**：`/home/aa/app_hj/`、`/home/aa/huoj/mm1/`、`/home/aa/huoj/lit-scroll.md`、goal-v2 的代码（`good-script` 分支）都是**参考，不许改**。只往 `/home/aa/huoj/mm2/` 里写。
4. **默认值保持 mm1 的行为，新特性默认关**，bench 证明有益后才改默认（[20-codec](20-codec.md) §3）。
5. **codec 不读墙钟、不做 I/O**；时间走 `set_time(ms)`。
6. **新参数** → 进参数表（`Encoder::params()`）→ 写进 [20-codec](20-codec.md) §3 的表 → 面板能画出来。
7. **追加协议变体** → 补 `roundtrip` 和 golden bytes 测试；只追加不改序（[30-protocol](30-protocol.md) §2）。
8. **产物位置**：`export CARGO_TARGET_DIR=$HOME/.cache/mm2/target TMPDIR=$HOME/.cache/mm2/tmp`，日志 / 报告放 `/tmp/mm2/`。`mkdir -p` 它们。**不要用 tmpfs 的 `/tmp` 放 cargo 临时文件**（mm1 踩过：写满后 cargo / adb push 失败）。
9. **标 `[未测]` 的先验证再依赖**，验证结果写回对应文档（改成实测数字）。
10. **事实变了就改对应的 .md**（表里的数字、行号、文件名）。不另写总结 / 计划文件。
11. **如实报告**：测试失败就贴输出；跳过了就说跳过了。不要把“部分完成”写成完成。
12. **提交**：每个任务块一个提交，信息 `Nx.y 标题`，正文写“确认”的命令与结果摘要（含 bench 差值）。在分支 `mm2`（从当前 `goal-v2` 切出）上提交；`git status` 干净再开始下一个。

### 1.3 工具与环境

| 项 | 命令 / 位置 |
|---|---|
| Rust | `rustc` stable，edition 2024；`rustup target add wasm32-unknown-unknown aarch64-linux-android` |
| NDK 构建 | mm1 的 `daemon/build.sh` 已封装（cargo-ndk）；复制后只改路径和变量名 |
| 设备序列号 | 环境变量 `ANDROID_SERIAL` 或脚本第一个参数；只有一台设备可省略 |
| 语料 | `~/corpus/razr-20261117`（采集期间文件在变，不要跑 corpus / ablate：`pgrep -f '[r]ig.py'` 有输出就等） |
| zsh 注意 | zsh 不对变量分词（`$ZIG` 带空格会错），脚本用 `bash` 或 `${=var}`；`pgrep -f` 的模式写成 `[r]ig.py`，别让模式出现在自己命令行里 |

### 1.4 共用设备与浏览器（必须遵守）

用户在**同一台手机、同一个 Chrome** 上同时使用 mm1、huoj 和 mm2，并且会**直播观看**测试。破坏他们的操作比测不出结果更糟（rest.md P6）。

1. **驱动设备前先取租约**（`e2e/lib/host.mjs` 的 `lease`，owner 用 `ownerName('工具名')`），**不抢**；别人持有就等或停下，不 `force`。人工录制器才可以 `force`。
2. **`dev.sh stop` / 重启前**：脚本会在“有租约且未空闲 / 有查看端连接 / 录制器有未保存草稿”时拒绝。`--force` 只在能证明这个进程是自己起的时候用。
3. **只用 mm2 的目录与端口**（[10-architecture](10-architecture.md) §5）：设备目录 `/data/local/tmp/mm2`（测试 `mm2-test`）、端口 8200 / 8201 / 7702。**不碰** `/data/local/tmp/hj*`、`/data/local/tmp/huoj`、8000 / 8001 / 7701 / 8800 / 8766。
4. **起服务前先查端口归属**：`ss -ltnpH "sport = :<端口>"`，被别人占着就报出占用者，不杀。杀进程只按 PID，且先确认是自己起的。
5. **不要 `adb forward --remove-all`**（会删掉别的实例的转发）。**不要往运行中实例的目录 push**（进程正映射着那个文件）；用测试实例（`MM2DIR=/data/local/tmp/mm2-test`、端口 8201）。
6. **用 chrome-devtools 开页面**：`new_page` / `navigate_page` 带 `background: true`，**不把标签页提到前台**；用 CDP 事件驱动（`evaluate_script`、`click`），**不用系统级键鼠输入**。注意：只改 `#` 的导航不会重载文档。
7. 动画 / 模糊设置只能由 `Settings` 改并保证还原；手动改了设备全局设置要在任务结束前还原。

### 1.5 需要用户决策时

下列情况**停下来问用户**，不要自己定：

- 要改某个参数的**默认值**（bench 给出了建议也要把表贴给用户）；
- 任何任务让 [00-overview](00-overview.md) §6 的目标指标退化；
- 库 spike 失败，要换 §4 的退路（N1.1）；
- 要删掉 IDEA 需求里的某一项；
- N9 的任何立项。

### 1.6 卡住协议

- **同一个问题连续 3 次尝试失败就停下**，在本文 §4 追加一条 `STUCK Nx.y`：现象、已试什么、怀疑什么、需要什么决策。然后做不依赖它的下一个任务，或者停下。
- 不要用放宽阈值、加重试、加 `sleep` 的办法“修”不确定的失败。认不出就拒绝、退到字面量（rest.md §1.3）。
- 机械工作（复制、改名、拆模块、补测试）一次完成；不要为它们写研究报告。

## 2. 阶段地图

| 阶段 | 做什么 | 做完后能看到 | 状态 |
|---|---|---|---|
| **N0** 基线与脚手架 | 复制 mm1 进 `mm2/`、隔离端口与目录、README oneliner、免真机回归、mm1 基线数字 | 一条命令构建 + 测试 + 回归全过；`bench/baseline/mm1-*.txt` | N0.1–N0.6 ☑（真机 fps 中位 44.6，略低于 45） |
| **N1** 传输换库 | axum（HTTP + WS）+ wtransport，删手写件 | mock_b 与真机上 WS / WT 都通；帧率不比基线差 > 10% | ☐ |
| **N2** 结构重构 | 拆 `server.rs`、拆 `encode()` 的阶段、常量提到参数表 | bench 输出与重构前**逐字节一致** | ☐ |
| **N3** 平台层补齐 | 设置还原合并、白名单与策略、A11y 图片矩形、熄屏探针、调试口与租约 | kill -9 后设置 3 s 内还原；只能开白名单 App | ☐ |
| **N4** 协议 v4 与面板 | 追加变体、参数表上线、统计事件、剪贴板与焦点 | 面板按表画参数、显示分层字节与省流；Ctrl+C / V 通 | ☐ |
| **N5** 有损图片 | `is_photo` + JPEG + 层 6 + A 端解码 + Kotlin 提案 | 图片多的 App 字节降；0px 对账（掩码）失败 0 | ☐ |
| **N6** 位移改进（可选，逐项 bench） | 预期位移、`detect_shift`、认不出时按住、已知行压住 | 每项有消融行和“启用 / 不启用”的结论 | ☐ |
| **N7** 查看端功能 | App 选择器、输入与 history、l / r 面板（沿用 mm1 页面）、重连、导出；**滚动手感（N7.6–N7.8）** | U1 / U3 / U5 / U7 在浏览器里齐；Settings / NewPipe 往回滚丝滑，有滚动条与回弹 | ☐ |
| **N8** bench 与验收 | trace 与录制、**直播与动态核对（N8.1b）**、bench 报表与闸门、网络模型、scrcpy 对比、U1–U9 与 F1–F3 验收清单 | `gate.sh` 一条命令出表；`doc/acceptance.md` | ☐ |
| **N9** 评估项（不在首批） | 本地滚动、OPFS 持久化、横向 tab、fg 视频区 | 每项先出门槛数据再立项 | ☐ |

## 3. 任务块

### N0 基线与脚手架

#### N0.1 复制 workspace
读：[10-architecture](10-architecture.md) §1、§2；README D3。
做：
- 建目录 `mm2/{proto,codec,host,viewer,daemon,bench,e2e}`。
- `cp -r /home/aa/app_hj/proto /home/aa/app_hj/codec mm2/`（不要带 `target/`）；`cp -r /home/aa/huoj/mm1/{host,viewer,daemon} mm2/`，**不要带 `daemon/out/`**（那是已提交的二进制产物）。
- `cp /home/aa/app_hj/e2e/run.py mm2/e2e/run.py`；`cp /home/aa/huoj/mm1/{check.sh} mm2/`；`cp` `viewer/test.sh`、`daemon/{build,run}.sh` 已随目录复制。
- 新建 `mm2/Cargo.toml`：`[workspace] members = ["proto","codec","host","viewer"]`，`resolver = "3"`，`[profile.release] opt-level=3, lto=true, codegen-units=1, panic="abort", strip=true`（与 `/home/aa/app_hj/Cargo.toml` 相同）。
- 把各 crate 的路径依赖 `../../proto` / `../../codec` 改成 `../proto` / `../codec`；viewer 的包名 `hj-mm1-viewer` → `hj-viewer`（lib 名与 wasm 文件名 `hj_mm1_viewer.wasm` → `hj_viewer.wasm` 同步改，脚本里的引用也改）。
- 脚本里的 `mm1/` 路径改成 `mm2/`。
确认：`cd mm2 && mkdir -p ~/.cache/mm2/{target,tmp} && CARGO_TARGET_DIR=~/.cache/mm2/target TMPDIR=~/.cache/mm2/tmp cargo test --workspace 2>&1 | tail -5` 全部 `ok`，记录测试总数。`git diff --stat -- ../mm1 ../../app_hj` 无输出（没碰只读区）。
卡住时：缺依赖就看 `~/.cargo/registry` 与网络；缺 wasm 目标 `rustup target add wasm32-unknown-unknown`；`edition = "2024"` 需要较新的 stable。

#### N0.2 隔离端口与目录
读：[10-architecture](10-architecture.md) §5。
做：把所有写死的设备目录、端口、令牌路径换成环境变量，默认值取 mm2 的：`MM2DIR`（`/data/local/tmp/mm2`）、`MM2_PORT`（8200）、`MM2_DEBUG_PORT`（7702）；令牌文件 `$MM2DIR/token`（设备）与 `/tmp/mm2/token.<port>`（PC）。涉及 `daemon/{build.sh,run.sh,src/*.kt}`（Kotlin 里的 `File("/data/local/tmp/hj")` 改成读系统属性或命令行参数传入）、`viewer/test.sh`、`check.sh`、`e2e/run.py`。
确认：`grep -rnIE '/data/local/tmp/hj([^2-9a-z]|$)|\b(8000|8001|7701|8800|8766)\b' mm2 --exclude-dir=doc` 输出为空（mock_b 的 18099 端口允许保留）。
卡住时：Kotlin 里拿不到环境变量就用 `System.getProperty`，在 `run.sh` 的 `app_process` 命令里 `-Dmm2.dir=…` 传入。

#### N0.3 README 与工具链
读：[60-bench-e2e](60-bench-e2e.md) §1。
做：写 `mm2/README.md`，**每个工具一条 oneliner**（构建、起守护、免真机回归、真机 e2e、corpus / ablate、bench / gate、`dev.sh`、录制器）。写 `mm2/.mise.toml` 固定 `rust`（取 `rustc -V` 的版本）、`node`（取 `node -v` 的版本）。设备端 SDK / NDK 路径写进 README 的“环境”一节（从 `daemon/build.sh` 里读出来）。
确认：README 里不需要设备的 oneliner 逐条执行过，每条贴首行输出到提交信息；`mise ls` 能列出 `.mise.toml` 里的工具。
卡住时：没有 `mise` 就在 README 注明安装方式，`.mise.toml` 仍然写。

#### N0.4 免真机回归
读：[60-bench-e2e](60-bench-e2e.md) §1。
做：适配 `viewer/test.sh` 的路径与端口（用 `$MM2_MOCK_PORT`，默认 18099），确保 `cp target/wasm32.../hj_viewer.wasm` 指向新名字。
确认：`mm2/viewer/test.sh; echo $?` 输出 `0`，日志含 `0px 校验` 行；`mm2/check.sh` 前两步通过。
卡住时：headless Chrome 默认关 QUIC，WS 路径不受影响；`/tmp` 满了先清自己的临时文件。

#### N0.5 mm1 基线
读：[60-bench-e2e](60-bench-e2e.md) §2、§3；[20-codec](20-codec.md) §1.3。
做：
1. 确认语料没在被采集：`pgrep -f '[r]ig.py'` 无输出。
2. 跑 `cargo run --release -p hj-codec --example corpus -- ~/corpus/razr-20261117` 与 `… --example ablate -- ~/corpus/razr-20261117`。查看 `ablate` 是否支持时钟间隔参数；**没有就加 `--clock-ms <N>`**（默认 33），再用 200 跑一遍。
3. 把结果整理成 [60-bench-e2e](60-bench-e2e.md) §3 的表，存 `mm2/bench/baseline/mm1-<日期>.txt`（模拟时钟 33 与 200 各一份，文件内标注）。
4. `git tag mm2-baseline`。
确认：总字节与 mm1 文档数字相差 ≤ 2%（33 ms：65.7 MB；200 ms：44.6 MB），`0px_fail = 0`。差得多就在 [20-codec](20-codec.md) §1.3 记下实测值，并停下来问用户原因。
卡住时：`ablate` 跑得慢就用 `--release`；语料路径不存在就问用户。

#### N0.6 真机基线（有设备时）
读：[70-tasks](70-tasks.md) §1.4。
做：用 `MM2DIR=/data/local/tmp/mm2-test` 部署测试实例（`daemon/run.sh <序列号> 8201`），取租约，跑 `e2e/run.py --port 8201 --app com.android.settings --auto fling|wheel|scroll`（各 3 轮）。再量“Settings 连续拖动 3 s 页面收到的帧数 / 3”作为 fps（`__hj.stats()` 或 `/stats`），取 3 轮中位数。结果存 `mm2/bench/baseline/mm1-device-<日期>.txt`。
确认：文件含 p50 / p90 延迟与 fps，且 `0px` 失败为 0；fps ≥ 45（rest.md：54）。低于 45 先查设备是否被别的任务占用，不要先怀疑代码。
卡住时：没有设备就跳过并在 §4 记一行 `N0.6 skipped: no device`；后面涉及真机的确认同样标记，不要伪造。

### N1 传输换库

#### N1.1 spike：axum + wtransport 能不能在 Android 上链
读：[30-protocol](30-protocol.md) §4.1、§4.2。
做：在 `mm2/spike-net/`（临时，不进 workspace）建最小 crate：axum 一条路由 + WS echo + wtransport 一个 echo 端点，`cdylib`，`cargo ndk -t arm64-v8a build --release`。记录 `.so` 大小与 mm1 当前 `libhj_host.so`（约 2.9 MB）的增量；推到设备测试目录，起起来、从 PC 用 `adb forward` 连 WS echo、用 Chrome 连 WT echo（Tailscale 或 LAN，adb 不转发 UDP）。
确认：三个都通；`.so` 增量写进 [30-protocol](30-protocol.md) §4.2 的表（替换 `[未测]`）。
卡住时：axum 链不了 → 按 §4.2 退路用 `tiny_http` + `tungstenite`；仍然是复用库，只是更小。**换退路前先问用户**（§1.5）。完成后删除 `spike-net/`。

#### N1.2 HTTP 路由换 axum
读：[30-protocol](30-protocol.md) §4.4；[10-architecture](10-architecture.md) §3。
做：新建 `host/src/net/http.rs`，用 axum 实现 §4.4 的路由；静态目录用 `tower-http::services::ServeDir`；token 校验用 `subtle`。删除 `server.rs` 里 `read_head`、`http_reply`、`mime`、`qget`、`serve`、`tune_post` 的手写部分（逻辑搬进 axum handler）。保持 `Tune` 的合并语义不变。
确认：`cargo test -p hj-host`（含 `server_e2e.rs::per_app_tuning_and_tilemap`）全过；`curl -s "http://127.0.0.1:18099/tune?t=<token>"` 在 `mock_b` 上返回参数表；`viewer/test.sh` 通过。
卡住时：mock_b 与 host 共用路由代码，先让 host 的测试过，再改 mock_b。

#### N1.3 WS 换库
读：[30-protocol](30-protocol.md) §4.3。
做：`host/src/net/ws.rs` 用 axum 的 `WebSocketUpgrade`；消息格式不变（`tag | 载荷`）。把 `Sink` 从枚举改成 trait（`send(tag, parts)`），WS 实现之。删 `host/src/ws.rs`（含自带 SHA-1 / base64）和 `sha1_smol` 依赖。
确认：`cargo test -p hj-host` 全过；`viewer/test.sh` 通过；`grep -rn 'sha1_smol\|fn b64' mm2/host` 为空。
卡住时：axum 的 WS 是 async，编码线程是同步线程——用 `tokio::sync::mpsc::Sender::blocking_send`（或 `try_send` + 背压计数）桥接，**不要**在编码线程里 `block_on`。

#### N1.4 WebTransport 换库
读：[30-protocol](30-protocol.md) §4.1、§4.3；[v2] `git show b541186:host-net/src/net.rs`（`endpoint`、`session`、`load_identity`）。
做：`host/src/net/wt.rs` 用 `wtransport`：`Endpoint::server`（`initial_mtu(1200)`、`keep_alive_interval(5 s)`、`max_idle_timeout(30 s)`——Tailscale MTU 1280，照 v2 设）；`ctl` 一条双向流、`frames` 一条 B→A 单向流、`up` 一条 A→B 单向流；`ctl` 优先级高于 `frames`（`set_priority`）。viewer 侧新建 `WtTransport`（[50-viewer](50-viewer.md) §2）。删 `host/src/quic.rs`，以及对 `quinn`、`rustls`、`rcgen`、`sha2`、`base64` 的直接依赖。
确认：`cargo test -p hj-host` 全过；真机或 LAN 上 Chrome 经 WT 打开 Settings、点按、滚动、返回都正常；`grep -n 'quinn\|rcgen\|rustls' mm2/host/Cargo.toml` 只剩 wtransport 间接引入（即不出现）。
卡住时：headless Chrome 要 `--enable-quic --origin-to-force-quic-on=<host:port>`；证书 hash 取不到就看 `Identity::certificate_chain()`。

#### N1.5 证书、token、URL
读：[30-protocol](30-protocol.md) §4.5；README D13。
做：证书用 `Identity::self_signed([…IP、localhost])`，有效期 ≤ 13 天、过 10 天重签（v2 的做法：超过 10 天换新）；token 用 `getrandom` 生成并持久化到 `$MM2DIR/token`；host 启动时打印两个地址：`http://127.0.0.1:<port>/#t=…`（开发，WS）和 `https://<tailscale-ip>:<port>/#t=…&h=…&b=…`（产品，WT）。删手写 `ct_eq`。
确认：单元测试覆盖“token 错 → `Reject{Token}`”“版本错 → `Reject{Version}`”；重启 host 后 token 不变（脚本比对）。
卡住时：设备上没有 `tailscale0` 就只打印回环地址，并打一行提示。

#### N1.6 与基线对比
读：[00-overview](00-overview.md) §6。
做：同一场景（Settings 连续拖动 3 s、`fling`、`wheel`）在 N0.6 的相同条件下重跑；WS（adb forward）与 WT（LAN / Tailscale）各一组。
确认：fps 与 p50 / p90 延迟相对 `mm1-device-*.txt` 退化 ≤ 10%，`0px` 失败 0。**退化 > 10% 先查 tokio 线程数（§4.2 的退路）再决定回滚**，不要先怀疑 WT 本身（rest.md P5）。无设备时用 mock_b 比 `bytes`/`enc_ms` 并标注“未上真机”。
卡住时：见 [30-protocol](30-protocol.md) §4.2。

### N2 结构重构（行为不变）

#### N2.1 拆 `server.rs`
读：[10-architecture](10-architecture.md) §3。
做：按表拆成 `capture.rs`、`session.rs`、`conn.rs`、`net/{mod,http,ws,wt}.rs`、`proto_handler.rs`、`encode_loop.rs`、`tune.rs`。**只搬代码，不改逻辑。** `Capture::take` 一个字符都不要动。
确认：重构前后分别跑 `corpus`（200 ms 时钟）和 `cargo test --workspace`；`diff` 两份 bench 输出为空；`wc -l host/src/server.rs`（若还存在）≤ 300。
卡住时：循环依赖就把共享类型放 `host/src/types.rs`。

#### N2.2 拆 `Encoder::encode`
读：[20-codec](20-codec.md) §1.2。
做：把 `encode()` 的 0–5 步拆成私有方法（`scan`、`try_frame_ref`、`find_and_emit_copy`、`pool_stage`、`edge_stage`、`residual_stage`、`register_stage`、`commit`），共享状态放一个 `FrameCtx` 结构。**不改任何判定条件、顺序、常量。**
确认：`corpus` 输出与 N0.5 基线**逐字节一致**；`enc_ms_p50` 相对基线 ±5% 内；`cargo test -p hj-codec` 全过。
卡住时：借用检查器抱怨就用 `FrameCtx` 持有可变引用而不是解构 `self`（mm1 现在是 `let Self {…} = self`）。

#### N2.3 常量提到参数表
读：[20-codec](20-codec.md) §3。
做：把 `min_frame_ms`（16）、`inflight_unshown`（3）提到 `Encoder::params()`/host 参数表，新增 `inflight_kb`（4096，`encode_loop` 里在途字节超限也暂停）。
确认：默认值下 `corpus` 与基线逐字节一致；单元测试覆盖“`inflight_unshown=1` 时更早暂停”“`inflight_kb` 很小时暂停”。
卡住时：`inflight_kb` 要用已发出未确认字节数，`Shown` 回来时按 fid 对应的字节数扣减，用一个 `VecDeque<(fid, bytes)>`。

### N3 平台层补齐

#### N3.1 设置还原合并
读：[40-host](40-host.md) §3。
做：`daemon/src/Settings.kt` 以 [v2] `Settings.kt` 为底，加上 mm1 `Anim` 的多实例引用计数（`anim.users/<端口>`）；`Main.kt` 用它替换 `Anim`（删 `Anim.kt`）。`restore()` 幂等。
确认：脚本 `tools/check-restore.sh`：记录 `settings get global <四项>` → 起 host 开会话 → 确认四项被改 → `kill -9` host 进程 → 3 s 内四项回到原值（脚本比对）；再测“测试实例与正式实例同时在跑，先退一个，动画仍保持关闭”。
卡住时：看门狗用 `setsid nohup sh`，且 `restore.json` 先写盘再改设置；SELinux 不让建 FIFO，所以别用 FIFO。

#### N3.2 白名单与策略
读：[40-host](40-host.md) §2.1；README D12。
做：新建 `Policy.kt`（`allowedTop`、拉回会话包、根页面按返回结束会话）；`$MM2DIR/allow.txt` 载入；`ListApps` 返回过滤后的列表；`OpenSession` 越界回 `Denied`。删 `Main.kt` 里写死的 `WHITELIST`。
确认：用 `mock` 或调试口测三种：名单外包 → `Denied`；会话中被拉到桌面 → 被拉回并发 `Fault{Denied}`；`allow.txt` 加 `*` → 允许切换。记录输出。
卡住时：判定逻辑照 [40-host](40-host.md) §2.1 的 6 行，不要扩展。

#### N3.3 A11y 图片矩形提案
读：[40-host](40-host.md) §2.2；[80-snippets](80-snippets.md) §3。
做：`A11y.kt` 从 [v2] 裁剪出 `connect`、`windowsOn`、`imageRects`、`editableFocus`（F1 的 `scrollInfo` / `scrollAct` 在 N7.6 加）；每 ~300 ms 取一次，变了才 `Native.hints(json)`（Rust 侧先只存、打日志，N5.3 才用）。
确认：真机开 LibChecker 滚动，日志出现 `hints [[x,y,w,h],…]` 且矩形面积 ≥ 3600；host 运行时 `uiautomator dump` 与它互斥这一点写进 README。
卡住时：`UiAutomation` 只能有一个持有者，先确认没有别的 uiautomator / Appium 在跑。

#### N3.4 熄屏探针
读：[40-host](40-host.md) §5。
做：按 §5 三步测，写 `doc/probe-<设备>.md`（设备型号、Android 版本、结果、延迟）。
确认：文档里有“熄屏后点按是否出新帧：是 / 否；延迟 ms”。结果为否时按 §5 的退路提出方案，**等用户决定**（§1.5）。
卡住时：没有设备就跳过并记录。

#### N3.5 调试口与租约
读：[30-protocol](30-protocol.md) §6。
做：`Debug.kt` 从 [v2] 裁剪（租约、`lease_info`、`release`，以及 e2e 需要的点按 / 截图命令），端口 `MM2_DEBUG_PORT`；`e2e/rec/lib/host.mjs` 复制自 [v2]；`dev.sh` 复制自 [v2] 并改端口 / 目录，`in_use()` 守卫保留。`lease_info.viewer` 在 v2 来自 Kotlin 的 `Session`，mm2 没有它：新增 `Native.viewerActive()` 问 Rust host 是否有查看端连接（[80-snippets](80-snippets.md) §7.1）。
确认：`node e2e/rec/hc.mjs lease_info` 返回 JSON；两个 `lease` 调用，第二个（`force=false`）收到 `busy`；`dev.sh stop` 在有租约时拒绝并说明持有者。
卡住时：`dev.sh` 是 zsh 脚本，别在 bash 下跑。

### N4 协议 v4 与面板

#### N4.1 追加变体
读：[30-protocol](30-protocol.md) §3。
做：在 `proto/src/lib.rs` 末尾追加 §3 表里的变体与结构；`VERSION = 4`；补 `roundtrip.rs` 的 `ups()/clients()/servers()` 与 `golden_bytes`。
确认：`cargo test -p hj-proto` 全过；`git diff proto/src/lib.rs` 只有追加（没有删行、没有改已有变体顺序，用 `git diff | grep '^-' | grep -v '^---'` 检查为空）。
卡住时：忘了某个变体的往返测试会被 `roundtrip.rs` 的“覆盖每个变体”断言抓住。

#### N4.2 参数表上线
读：[30-protocol](30-protocol.md) §3.1；[20-codec](20-codec.md) §3。
做：host 处理 `Req::GetParams` / `Req::Tune`，复用 `tune.rs`（HTTP `/tune` 与线上同一入口）；`Param` 带 `level`（[30-protocol](30-protocol.md) §3）；viewer 沿用 **mm1 的 lil-gui 面板**（F2），按 `level` 分：常用 6 个直接显示，其余进默认收起的“高级”folder（[50-viewer](50-viewer.md) §5.5），面板上有“按 App 记”开关决定 `Scope`。
确认：host 测试：`Tune{App}` 只影响该 App 的新会话；越界值被夹；`level=0` 的参数恰好 6 个且 key 与 [20-codec](20-codec.md) §3 一致（测试断言）；`viewer/test.sh` 中面板顶层控件 ≤ 8 个（6 个常用 + “高级”folder + 现有按钮）。
卡住时：`Welcome` 不能加字段，别试图把表塞进去。

#### N4.3 统计事件与 l 面板
读：[50-viewer](50-viewer.md) §5.2。
做：host 每 ~0.5 s 发 `Event::Stats`（各层字节、各机制省下的字节估算、extra）；省流估算口径：整帧引用 = 本帧按全字面量发的字节估算 − 实际；整行搬移 = 搬移行数 × 行字面量平均字节；池贴回同理（估算方法写进代码注释）。面板显示 bg / lit / fg 三组与省流百分比。
确认：面板数字与 `ablate` 的消融表同量级（偏差 ≤ 2×；偏离更大就改估算）。把对照结果写进 [60-bench-e2e](60-bench-e2e.md) §5。
卡住时：估算只是提示，不要为它改编码器。

#### N4.4 剪贴板与焦点
读：[50-viewer](50-viewer.md) §4。
做：Kotlin `Clip.kt`（[v2] 的 `clipSet/clipGet/text`）+ 命令 kind 7–9；`Event::Focus` 由 N3.3 的 `editableFocus` 触发；viewer 的 Ctrl+C / Ctrl+V / 文本输入。
确认：真机：Settings 搜索框里 Ctrl+V 粘贴出 PC 剪贴板内容；Ctrl+C 把 B 上选中文字写回 PC 剪贴板。无设备时用 `host` 单元测试覆盖消息往返。
卡住时：浏览器剪贴板 API 要求用户手势和安全上下文（localhost 或 https）。

### N5 有损图片（IDEA U2；lit-scroll §1）

#### N5.1 codec：`is_photo` + JPEG + IMAGE 操作
读：[20-codec](20-codec.md) §4；[80-snippets](80-snippets.md) §3；lit-scroll.md §1。
做：`codec/src/image.rs`：`is_photo`、`jpeg`、`subtract`（矩形减矩形）、`rect_sig`；`Encoder::set_hints(Vec<Rect>)`；在 `encode()` 的残差阶段按 §4.2 的顺序插入；`ops.rs` 加 `IMAGE = 13`；`layer` 追加 `LOSSY_IMG = 6`、`N = 7`、`NAMES`；`img_sig` 失效规则（§4.3）。参数 `img_lossy`（默认 0）、`img_q`、`img_min_colors`、`img_min_area`。
确认：[20-codec](20-codec.md) §8 前五个测试通过；`img_lossy=0` 时 `corpus` 输出与基线逐字节一致。
卡住时：mm1 的帧缓冲是 `Vec<u32>`（`0xFF_BB_GG_RR`），lit-scroll 的代码用的是 RGBA 字节，按 [80-snippets](80-snippets.md) §3 的适配版改。

#### N5.2 解码：JPEG、层图、掩码
读：[50-viewer](50-viewer.md) §5.3、§7；[20-codec](20-codec.md) §4.4、§4.5。
做：`Decoder` 解 `IMAGE`（`zune-jpeg`，仅 dec 特性），写帧缓冲、层图、脏矩形；WASM 导出 `hj_layer_mask_ptr`；`Verify` 在层图含 `lossy-image` 时不发；`__hj.layerMask()`。**在真机 Chrome 上量解 400×300 JPEG 的耗时**（`performance.now()` 差，100 次取 p50 / p90）。
确认：往返测试：编码含 IMAGE 的帧 → 解码 → 掩码外逐像素一致；耗时数字写进 [20-codec](20-codec.md) §4.5 的表（替换 `[未测]`）。p90 > 8 ms 时停下问用户（§1.5）。
卡住时：`zune-jpeg` 在 wasm 下需要关掉多线程相关 feature。

#### N5.3 Kotlin 提案 → host
读：[20-codec](20-codec.md) §4.3 第 5 条；lit-scroll.md §1.2。
做：JNI `Native.hints(json)` 在 Rust 侧解析成 `Vec<Rect>`，`set_hints` 后 `kick`（叫醒编码线程重编一次）。`mock_b` 能从合成帧生成提案，使免真机回归覆盖这条路径。
确认：真机 LibChecker / Calendar 上 `r` 遮罩第三态能看到 `lossy-image` 区域；免真机回归含一个“提案晚到”的帧序列且 0px（掩码）通过。
卡住时：静止画面上提案晚到却没有重编码 = 漏了 `kick`。

#### N5.4 bench 与默认值决定
读：[60-bench-e2e](60-bench-e2e.md) §3、§5；[20-codec](20-codec.md) §4。
做：让 `corpus` 能读语料里的 A11y XML 并生成 `ImageView` 提案（面积 ≥ `img_min_area`、无文字、可见），对 `img_lossy=0/1` 各跑一遍（200 ms 时钟）。出消融行：总字节、`img_B`、图片字节、`0px_fail`（掩码）。
确认：表贴进提交信息。**默认值规则**：若图片多的 App（calendar、NewPipe、bible、sai）总字节降 ≥ 10% 且其他 App 不增 > 1%，建议默认 `img_lossy=1`——**把表给用户，由用户确认再改默认**（§1.5）。
卡住时：A11y XML 与帧不同步（A11y 滞后）→ 这是预期的，正好测“提案不准时 `is_photo` 兜底”。

#### N5.5 晚到转换（有条件）
读：[20-codec](20-codec.md) §4.4 最后一行。
做：**仅当** N5.4 显示“按无损发出之后才收到提案”的图片占图片字节 ≥ 10% 才做。实现 `a_layer`（每像素层号，COPY 时按 `src` 行映射搬、池贴回记 `retained`）与 `rect_lossless_known`；晚到提案命中且整块 `fill/literal-*` 才转 IMAGE，转一次。
确认：测试 `hint_arrives_late_converts_once`；`corpus` 上字节降且编码耗时不增 > 0.5 ms；否则不合并，在 §4 记“N5.5 not worth it + 数据”。
卡住时：`a_layer` 没跟上 COPY 会导致误转——测试要覆盖“滚动后图片位置变了不重发”。

#### N5.6 压后（有条件）
读：[20-codec](20-codec.md) §4.6。
做：**仅当** N5.5 做了且首屏仍有大量照片先按无损发出，才做 `img_defer_ms`（照 lit-scroll §1.6）。默认 0。
确认：在“图片多的 App 首屏”上同时报字节与首屏延迟；延迟 p90 增 > 50 ms 则不启用。
卡住时：压后期间 `defer_sent` 的失效规则看 lit-scroll §1.6（`dedupe_strips`）。

### N6 位移与历史衔接（可选；每项独立、默认关）

每项结束都要有一行消融表和结论（[20-codec](20-codec.md) §5.3 的判据）。**结论是“不启用”也算完成。**

#### N6.1 预期位移
读：[20-codec](20-codec.md) §5.2；[80-snippets](80-snippets.md) §4。
做：Kotlin 注入滚轮 / 滚动手势后调 `Native.expectShift(px)`；`Encoder::hint_shift(px, now_ms)`；`find_motion` 先验证 `expected ± near`（比例门槛放宽 `exp_ratio`），不成立再投票。滚轮因子用 `wheel_axis` / `learn_factor`（[80-snippets](80-snippets.md) §4）。
确认：`shift_expected_prior` 测试；真机 `wheel` 场景：COPY 命中率（`copies%`）与 `b/frame_p90` 相对基线。
卡住时：设置里注入 37 px 实际走 36 px（因子学错约 6 倍）：因子按对齐结果学习，不要信注入值。

#### N6.2 `detect_shift` 并存
读：[20-codec](20-codec.md) §5.1；[80-snippets](80-snippets.md) §4。
做：`codec/src/shift.rs` 放 `detect_shift`（适配 mm1 的 `rows: Vec<u64>` 与 `plain()`），`motion_algo=1` 切换；`FrameStat` 加 `O1` 漂移直方图。
确认：两种算法在语料上的表：字节、`copies%`、**错误 COPY 数（0px 失败）**、`enc_ms`。按 §5.3 判据决定默认。
卡住时：两者的位移符号约定不同（mm1：`s>0` 内容向下，`cur[r] == prev[r − s]`；`detect_shift` 的 `dy` 是 `p − r`），写适配层并加单测。

#### N6.3 认不出位移时按住
读：[20-codec](20-codec.md) §5 表第 6 行。
做：`shift_hold_ms`（默认 0）：预期滚动窗口内（`hint_shift` 后 ~400 ms）、大面积变化但 `find_motion` 认不出时，**不 commit、不发**（历史环不动，下一帧仍对“最后发出的帧”求差），超时后按字面量发。
确认：`shift_unrecognized_hold` 测试；真机 Android 12+ 越界回弹场景的 `b/frame_p90` 与延迟 p90 对比。延迟 p90 增 > 30 ms 则不启用。
卡住时：按住期间 A 端画面静止，别超过 `shift_hold_ms`。

#### N6.4 已知行原地变化压住
读：[20-codec](20-codec.md) §5 表第 7 行；lit-scroll.md §2.5。
做：`hold_known_ms`（默认 0）：刚滚动过（800 ms 内）、画布上该内容坐标已有这行（`Canvas::at`）、内容变了的行，先压住，稳定超过 `hold_known_ms` 才发；中途变回缓存版本就一个字节不发。
确认：滚动后缩略图重绑定的场景字节降 ≥ 5% 且 `0px_fail = 0` 才启用，否则记“不启用”。
卡住时：压住的行要在 `commit` 里保持“A 有的是旧内容”，历史环里该行不能写成新内容。

### N7 查看端

#### N7.1 App 选择器与 URL 参数
读：[50-viewer](50-viewer.md) §1、§2。
做：右上角下拉框用 `Res::Apps`（白名单）；URL hash 的 `app=` 自动打开；打开中显示“打开 <包> …”。
确认：`viewer/test.sh` 中脚本经 `?app=` 自动打开；下拉框选项数 = `allow.txt` 的包数（`*`、`[popup]` 不显示）。
卡住时：图标（`AppInfo.icon` 哈希）走池，先不显示图标。

#### N7.2 输入与 history
读：[50-viewer](50-viewer.md) §4。
做：按表实现点按 / 长按 / 拖动 / 滚轮 / 右键 / Esc / 键盘 / 返回与 history 对齐（§4.1 五条）。
确认：`auto.js` 增加 `back` 场景：进入子页 → `history.length` 增加 → 浏览器后退 → B 的栈深度减 1 且 **只发一次 `Back`**；根页面 `at_root` 后会话结束而不是再发 `Back`。
卡住时：用标志位区分“对齐触发的 popstate”和“用户触发的 popstate”。

#### N7.3 l / r 面板
读：[50-viewer](50-viewer.md) §5。
做：**在 mm1 页面上补**：l 面板加三层比重与省流百分比两行；r 键第三态（图文视层遮罩）；WASM 层图。不改布局、不新开面板（F2）。
确认：免真机回归里 `r` 三态各截一张图，层遮罩态下 `lossy-image` 像素数 = `hj_layer_list` 报的数；内存复测不超 160 MB（`performance.memory`）。
卡住时：层图在 COPY 时必须跟着搬，否则遮罩滞后一帧。

#### N7.6 滚动手感一：`Scroller` 与 `Event::Scroll`（F1）
读：[00-overview](00-overview.md) §7；[40-host](40-host.md) §2.3；[30-protocol](30-protocol.md) §3。
做：协议追加 `Event::Scroll`、`Gesture::ScrollTo`（补往返与 golden）；Kotlin `A11y.scrollInfo/scrollAct`（取自 [v2] `mainScroll` 的容器部分与 `scrollTo`）、`Scroller.kt`；`Native.scroll(...)`；Rust 在认出位移后把“实际位移”回给 Kotlin 学习因子（N6.1 之前先用固定因子）。滚轮无效 → `ACTION_SCROLL` 兜底。
确认：真机：Settings 滚轮滚到底 → `Event::Scroll.at_bottom = true`，回滚后 `at_bottom = false`；NewPipe 里找一个滚轮无效的容器，确认日志出现“退到 ACTION_SCROLL”且画面确实滚了；`ScrollTo{0.0}` / `{1.0}` 在 Settings 上到顶 / 到底（误差 ≤ 一屏）。无设备时用 host 单元测试覆盖消息往返并标注“未上真机”。
卡住时：`CollectionInfo.itemCount` 常常是 -1 或缺失（`[未测]`）：`pos/size` 退到由 viewer 用 tile 地图估算，`ScrollTo` 退到逐步 `ACTION_SCROLL_*`。这些都只影响手感，不影响画面正确。

#### N7.7 滚动手感二：A 端滚动条叠加层（F1）
读：[50-viewer](50-viewer.md) §5.4。
做：`ScrollBar` 类：显示 / 淡出 / 拖动，范围限制在 `Event::Scroll.rect`；位置来自 `Event::Scroll`，没有时用 tile 地图范围估算；拖动发 `Gesture::ScrollTo`；`sb_overlay` 本地开关。`__hj.overlays()` 暴露叠加层 bounding box 与事件。
确认：免真机回归里 mock_b 发 `Event::Scroll`：条出现在容器矩形内（DOM 对账）、不进帧缓冲（`snapshot()` 与不开叠加层时逐像素相同）；拖到末端发出 `ScrollTo{1.0}`。真机上 Settings（搜索栏）与 NewPipe（底部导航）各拖一次，条不越过导航栏。
卡住时：条位置跳变多半是 tile 地图 `lo/hi` 在换页时重置，用 `epoch` 变化时重置条状态。

#### N7.8 滚动手感三：边缘回弹与“往回滚丝滑”验收（F1）
读：[00-overview](00-overview.md) §7；[20-codec](20-codec.md) §9。
做：`Bounce` 类：到边时吞越界增量 + 容器矩形内弹簧动画；未知到边状态不吞。e2e 场景 `scroll-down-up` 增加 Settings 与 NewPipe 两个 App 的版本（下滚 N 屏、上滚 N 屏、到边继续滚 3 s）。
确认：场景输出表：上滚段字节 ≤ 下滚段 5 %；上滚段 fps ≥ 50（3 轮中位数）；到边 3 s 字节 ≈ 0（≤ 2 KB）；回弹事件出现；`copies%` 不低于基线；0px 失败 0。任何一项不达标先查是哪条机制（[20-codec](20-codec.md) §9 表），**不要用放宽阈值修**。
卡住时：回弹期间 B 仍回位移（用户在回弹动画中反向滚动）：取消回弹、恢复转发即可。

#### N7.4 尺寸、重连
读：[50-viewer](50-viewer.md) §2、§3。
做：窗口 resize → `ResizeDisplay`；指数退避重连；`Replaced` / `Session{Ended}` 不重连；断线重开带 `resume`。
确认：e2e：杀 host 再起（令牌不变）→ A 自动重连并重开会话；开两个标签页 → 后开的顶掉先开的，先开的**不**自动重连。**这个测试会重启 host，只能在测试实例（8201）上、取租约后做。**
卡住时：令牌每次变会让重连永远失败（N1.5 已持久化）。

#### N7.5 导出与 `__hj`
读：[50-viewer](50-viewer.md) §6。
做：`__hj.{snapshot,layerMask,exportLong,stats,fbHash}`；长截图导出保留 mm1 的实现并验证。
确认：`e2e/run.py` 的“长截图的视口部分 == 实时画面”“tile 地图对账”仍通过（mm1 每轮都有）；`snapshot()` 在同一 tick 内完成。
卡住时：见 mm1 pitfalls 的 tile 地图一节（epoch、视口行号、32 MB 上限）。

### N8 bench 与验收

#### N8.1 trace 与录制
读：[60-bench-e2e](60-bench-e2e.md) §2、§8。
做：复制 [v2] `e2e/{recorder.mjs,recorder.html,replay.mjs,lib/*}` 到 `e2e/rec/`，端口改 8801、调试口 7702；`e2e/cases/*.jsonl` 复制（不含 PNG）。定义 bench 的 trace 格式（帧 PNG 或 RGBA + 每帧时间戳 + 输入序列，沿用 mm1 语料目录结构），写 `tools/to-trace` 把一次录制转成 trace。
确认：用 libchecker 的用例录一次 → 转 trace → `corpus --clock real` 能读并输出报表。
卡住时：录制器需要租约，人工录制器 `force=true` 但**先问用户在不在用**。

#### N8.1b 直播与动态核对（F3）
读：[60-bench-e2e](60-bench-e2e.md) §9。
做：`replay.mjs` 默认按录制时间戳的节奏回放（`--fast` 才压缩）；回放页顶部叠进度条；失败停住不关标签；`/live` MJPEG（host `net/http.rs`，用 `va.rs`，只在有连接时才跑）；录屏开关（`--video`）；录制与回放都写每步 `trace`（帧序列、位移序列、静止时间、叠加层事件），按 §9.2 的容差比对并输出 §9.3 的报告。
确认：回放 libchecker 用例：(1) 浏览器里 `/live` 打开能看到动态（`curl -s --max-time 3 /live | head -c 200` 含 `multipart` 与 JPEG 头）；(2) 故意把某步的位移改错 → 报告指出“位移累计”那一项失败，而终态截图仍通过（证明动态核对有独立价值）；(3) 有正式查看端连着时，回放**不**顶掉它（`lease_info.viewer` 为真时走 `/live`）。
卡住时：`/live` 的 CPU 开销在手机上要量，默认 10 fps，无人连接时不跑；超预算就降到 5 fps。

#### N8.2 bench 报表、闸门、网络模型
读：[60-bench-e2e](60-bench-e2e.md) §3、§4、§6。
做：`bench/` crate：把 `corpus` / `ablate` 的输出统一成 §3 的表；`bench/gate.sh`（§4 全部检查）；复制 [v2] `netmodel.rs`，输出 300 / 500 / 800 KB/s 三档的点按→画面延迟分位数、队列峰值、被背压丢的帧数。
确认：`bench/gate.sh` 在 N2 完成后的提交上全绿；故意把 `zstd_level` 改成 19 能触发 `enc_ms_p50` 红灯（自测闸门有效）。
卡住时：闸门阈值是 [60-bench-e2e](60-bench-e2e.md) §4 的数字，别自己放宽。

#### N8.3 与 scrcpy 对比
读：[60-bench-e2e](60-bench-e2e.md) §7。
做：复制 `cmp-scp/` 到 `mm2/cmp-scp/`；同一场景（Settings 拖动、LibChecker 滚动）各跑 scrcpy 与 mm2；出一张表：下行字节、端到端延迟，同带宽模型。
确认：表存 `bench/baseline/vs-scrcpy-<日期>.txt`。
卡住时：scrcpy 与 UiAutomation 互斥吗？不互斥，但会占用设备编码器，测前确认没有别的投屏在跑。

#### N8.4 U1–U9 验收清单
读：[00-overview](00-overview.md) §1。
做：写 `doc/acceptance.md`：逐条 U1–U9 与 F1–F3（F1 用 N7.8 的场景输出，F2 用“面板顶层控件数 + 常用 6 项清单”，F3 用 N8.1b 的三项确认），每条一个**可复现的操作 + 预期**，并在真机上过一遍，勾选结果、贴数字。未满足的写原因。
确认：文件存在，每条有“通过 / 未通过 / 后置（N9）”。
卡住时：U4 的“本地立即响应”、U6 的“隔天再开”按 D1 标“后置（N9）”，不要硬做。

### N9 评估项（不在首批；每项先出门槛数据，再问用户立项）

| 项 | 立项门槛（必须同时满足，数据来自 bench + 真机） | 先做什么 |
|---|---|---|
| **N9.1 本地滚动**（D1） | ① N6 做完；② 网络模型 300 KB/s 档，滚轮 / 拖动**输入 → 首个新帧 p90 > 150 ms**，且真机 Tailscale 实测同样超过；③ 用户确认愿意承担“每类原生界面一条启发式、出错就是错图”的成本 | 出一页账：本地滚动在这些场景下能把感知延迟降多少。若设计，验收只能是“视口 ≠ 采集头时，A 合成画面对真值”（rest.md P3），且**默认关** |
| **N9.2 OPFS 持久化**（U6 的“隔天再开”） | N7 完成；池和 `Inventory` / `Miss` 已稳定；用户确认要 | 追加 `Req::CacheHello{cache_id, rev}`、`Up::Persisted{rev}`；A 端按页 / 条带写 OPFS + LRU；B 只认 A 报告的已落盘版本（规则 5）；断线时有数据在路上、A 刷新时没来得及写盘两种情况要写清回退 |
| N9.3 横向 tab / Drawer / fg 视频区 | NewPipe 切 tab 实测字节显著异常 | 先量，再说 |
| N9.4 字形精灵、底色 + α、无损 WebP | **不做**（mm1 实测否决，见 [20-codec](20-codec.md) §1.3 与 mm1 `doc/20 §4.6`） | — |

## 4. 进度与 stuck 记录（执行者在此追加，保持时间顺序）

```
<日期> Nx.y 完成 | 确认命令 | 关键数字
<日期> STUCK Nx.y | 现象 | 已试 | 怀疑 | 需要的决策
```

2026-11-22 N0.1 完成 | `cargo test --workspace` | 58 个测试全 ok（codec 2+32+6、host 3+10、proto 5）；codec/host 的文档同步测试读 `doc/PROTOCOL.md`（mm1 基线副本）；没带 `codec/webp`
2026-11-22 N0.2 完成 | N0.2 的 grep 输出为空；`daemon/build.sh` exit 0 | .so 2.9 MB；`codec/tests/roundtrip.rs` 的字节数断言 `8000` 写成 `8_000`（不是端口）
2026-11-22 N0.3 完成 | `mise ls`；`./check.sh` 三步全过 | `.mise.toml` 的 rust 用 `stable`（固定 1.100.0 会让 mise 去下载没装的工具链，cargo 失败）；dev.sh / 录制器 / 闸门的命令待后续阶段
2026-11-22 N0.4 完成 | `viewer/test.sh` exit 0 | 触摸→首个变化帧中位 24–35 ms；长截图逐像素相同；0px 校验 通过 42 / 失败 0 / 丢失 0
2026-11-22 N0.5 完成 | `ablate --clock-ms 33 / 200` | 全开 65708.0 KB / 44580.2 KB，与文档 65.7 / 44.6 MB 偏差 0%；0px 失败 0；关池在 200 ms 下 +65%、33 ms 下 +12%；`ablate` 新增 `--clock-ms`；tag `mm2-baseline`
2026-11-22 N0.6 完成（fps 略低于门槛） | 用户同意后在 razr 40 上起 mm2-test:8201（huoj 的实例 7701 空闲，无会话、无虚拟屏）；`e2e/run.py --auto wheel|scroll|fling|drag3s` | p50：wheel 88.5 / scroll 93.3 / fling 75.1 ms；drag3s fps 中位 **44.6**（41 / 39.6 / 47.6 / 48.6 / 44.6，< 45 门槛，rest.md 记 54，设备内存吃紧 swap 2.8 GB，未调整任何东西）；0px 失败 0。新增 e2e 场景 `drag3s`。基线 `bench/baseline/mm1-device-20261122.txt`
2026-11-22 BUG 已修 N0.6 | 真机 9 轮里 2 轮 0px 校验整会话失败（libchecker → Settings 重开的第 3 个会话，每帧都失败） | 原因：首帧不带 RESET，A 的新解码器可能被上一会话在途的帧污染；修复：encode_loop 给会话首帧打 RESET（测试 `first_frame_of_session_resets_polluted_decoder`）；修复后 18 轮 0 失败。**N1.4 注意**：WebTransport 的 frames / ctl 是不同的流，不保序，帧消息要带 sid，`Up::Verify` 也要按 sid 过滤（B 端现在不比较 sid）
2026-11-22 dev.sh（提前做，N3.5 的一部分） | `./dev.sh up` / `status` / 重复 `up` / 有连接时 `stop` | 构建 → 推送 → 起 host（B:/data/local/tmp/mm2:8200）→ 转发；重复 up 复用；有 TCP 连接时 stop 拒绝（`/proc/net/tcp` 的 ESTABLISHED）。**还没有**：驱动租约（`lease_info`，N3.5）、WebTransport 的 UDP 连接检测（N1 后）、录制器 / 查看页静态服务（N8.1，host 自己就服务页面）
