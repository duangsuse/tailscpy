# 10 · 架构：目录、取舍表、复用库

## 1. 目录（`/home/aa/huoj/mm2/`）

```
mm2/
  Cargo.toml          workspace：proto codec host viewer bench（edition 2024，release: lto + panic=abort）
  proto/              [mm1] crate hj-proto：控制面协议（枚举即 schema，postcard）
  codec/              [mm1] crate hj-codec：数据面编解码（B 的 Encoder + A 的 Decoder + TileMap）
    src/{enc,dec,ops,tile,hash,xform}.rs   mm1 原样
    src/image.rs      新：is_photo + JPEG（lit-scroll §1 的适配）
    src/palette.rs    新：[v2] lit.rs 的 Palette 编解码，ablation 之后才决定是否启用
    src/shift.rs      新：[v2] detect_shift（N6，与 find_motion 并存，参数切换）
    examples/{corpus,ablate}.rs            mm1 的语料回放与消融
  host/               [mm1] crate hj-host：B 端 Rust（cdylib，NDK），按 §3 拆模块
  viewer/             [mm1] crate hj-viewer：WASM（无 wasm-bindgen）+ web/{index.html,hj.js,auto.js}
    examples/mock_b.rs  假 B 端，无设备回归
  daemon/             B 端 Kotlin：[mm1] 薄平台层 + [v2] 的 Settings / A11y / Debug 租约，按 §4 拆文件
  bench/              新：语料重放 + 网络模型 + 报表 + 回归闸门（[v2] bench/ 的 netmodel、report、x264 各取所需）
  e2e/                run.py [mm1]；rec/ [v2] 的录制器 / 回放 / 租约（Node）
  cmp-scp/            [v2] scrcpy 对比（原样复制，仓库根已有）
  dev.sh              [v2] 一条命令拉起环境（flock、端口归属、租约守卫），适配 mm2 的端口
  check.sh            [mm1] 一键自检
  README.md           每个工具的 oneliner（IDEA 要求）
  doc/                本目录
```

crate 名保持 `hj-proto` / `hj-codec` / `hj-host` / `hj-viewer`（mm1 是 `hj-mm1-viewer`，改成 `hj-viewer`），Kotlin 包名 `hj` 不变，JNI 符号 `Java_hj_Native_*` 不变——这样复制过来的代码不用大面积改名。

## 2. 取舍表：mm1 vs goal-v2，逐面择优

选择依据：rest.md 的实测（mm1 式 54 fps）、mm1 文档的消融数据、代码结构的可维护性。**“选 X”不等于“另一个整个丢”**，右栏列出另一边还要拿的零件。

### 2.1 数据面（codec）

| 面 | mm1 | goal-v2 | 选 | 另一边拿什么 |
|---|---|---|---|---|
| 帧模型 | 对上一帧求差；帧头带 `epoch`、`origin`；A 端 tile 地图 | A 状态求差；Page / Region / Tx | **mm1** | 无（Region 状态机不要） |
| 位移 | `find_motion`：多轮行 hash 投票，`claimed` 行退出下一轮，平凡行不投票 | `detect_shift`：有信息量行 + 稀有度加权 + 第二名 margin + 预期位移先验 | **mm1 为默认** | N6：把 `detect_shift` 的“预期位移先验”和“只拿变化行当证据”并进来，参数 `motion_algo` 切换，bench 决定 |
| 滚回命中 | `Canvas`（内容坐标 → 条带）+ `Pool`（内容 hash，深度标签淘汰） | `ScrollEnc.known`（内容坐标 → 行 hash，另存像素） | **mm1** | `known` 的语义在 mm1 里就是 `Canvas::at/has`，不重写 |
| 整页缓存 | `page_stable_ms` + `RETAIN` 整页 | A11y 骨架分桶（未实现完） | **mm1** | 无 |
| 字面量编码 | zstd + 图片类可逆变换 `xform`（照片 −30%） | Palette（RUN / COPY_ABOVE token）+ Residual（Paeth）+ Raw | **mm1** | N5.6 之后：Palette 作为文字类矩形的候选，**必须有消融数据**才启用（mm1 实测文字用 zstd 已经便宜：文字 27% 字节） |
| 图片有损 | 没做（有损→升级已评估后否决） | JPEG：A11y 提案 + `is_photo` + `img_sig` 去重（lit-scroll） | **v2 / lit-scroll** | 全部移植，挂到 mm1 的步骤 3 之前（[20-codec](20-codec.md) §4） |
| 行 hash | `band(w)` 中间带，`hash64` | `Mask` 列掩码 + `row_info` 信息量 | **mm1** | `row_info` 的“纯色行不投票”mm1 已有 `plain()`；`Mask` 留给 bench 需要时 |
| 时间 | `set_time(ms)` | “rd 不读墙钟”规则 | 相同 | — |
| 参数 | `Encoder::params()` + `set_param` + 按 App 的 `PRESETS` + `/tune` | `Param{scope}` + `Up::Tune` / `Down::Params`，l 面板照表画 | **合并**：mm1 的表 + v2 的 `Param` 线上结构 | [30-protocol](30-protocol.md) §3 |
| wire 编码 | postcard + LEB128 长度前缀 | postcard + u32 LE 长度前缀；另导出 JSON | **mm1** | v2 的“同批类型导出 JSON，仅用于日志 / 录制 / 脚本”这个做法要留（serde_json 作 dev 依赖或 `debug` feature） |
| golden bytes | `proto/tests/roundtrip.rs` 的 `golden_bytes` | `rd/tests/golden.rs` | 都有 | 版本升级时同步 |

### 2.2 协议与传输

| 面 | mm1 | goal-v2 | 选 | 另一边拿什么 |
|---|---|---|---|---|
| 通道 | ctl（双向）/ up / frames / video（预留） | ctl + tx（单向，带 seq）+ up | **mm1** | WT 下每个通道一条真流（v2 的做法，避免队头阻塞）；WS 下按 tag 复用 |
| 背压 | `Shown{fid,t,decode_us}`，未确认帧 > 3 暂停编码；帧率上限 16 ms | `Ack{seq}` + `inflight_tx` + `inflight_kb` | **mm1** + 字节兜底 | 参数 `inflight_kb`（默认 4096）作为第二道闸，防一帧很大时单帧塞满链路 |
| 握手 | `Hello{version,token,name,caps}` → `Welcome` / `Reject` | `Hello{ver,token,cache_id,cache_rev}` → `Welcome{cache,apps,params}` | **mm1** | `cache_id`（持久化阶段 N9 再追加） |
| HTTP / WS / QUIC | **手写**：`ws.rs`（自带 SHA-1 / base64）、`server.rs::serve` 的 HTTP 解析、`quic.rs` 手写 H3 CONNECT | `wtransport` 库 | **库**（D2） | `axum` 做 HTTP + WS，`wtransport` 做 WebTransport。v2 的 `net.rs::load_identity` 证书加载、`endpoint()` 的 MTU / keep-alive 设置照搬 |
| 证书 | `rcgen` 自签，指纹来自 `GET /cert` | `wtransport::Identity::self_signed`，hash 放 URL | **v2** | URL 里放 hash 和 token（D13）；`GET /cert` 保留给脚本 |
| 鉴权 | `ct_eq` 手写常数时间比较 | 直接 `==` | **mm1 思路 + 库** | 用 `subtle` crate |

### 2.3 B 端

| 面 | mm1 | goal-v2 | 选 | 另一边拿什么 |
|---|---|---|---|---|
| 抓帧 | Kotlin `ImageReader`（4 缓冲）→ `Native.submit` 直接 ByteBuffer → Rust `Capture`（最新帧槽 + `take` 交换缓冲） | Platform.kt 里自己做行 hash（Kotlin）+ `Native.pull` | **mm1** | 无（rest.md：Kotlin 侧拷贝是瓶颈之一） |
| host Rust 结构 | `server.rs` 一个 1414 行文件：Capture / Session / Conn / HTTP / WS / QUIC / 命令 / encode_loop / 管道文件全在里面 | `core.rs` / `net.rs` / `va.rs` / `lib.rs`（JNI）分开 | **v2 的拆法 + mm1 的内容** | N2：按 §3 拆模块，行为不变，bench 字节完全一致 |
| 虚拟 A | 没有（靠真 A 发 `Verify`） | `va.rs`：host 内置一个解码画布，对账 | **v2** | 作为测试工具保留；mm2 没有本地滚动，所以它的“视口 = 屏幕”前提成立，不会重蹈 rest.md P3 |
| Kotlin 结构 | 薄：`Main`（命令泵）/ `Platform` / `Anim` / `Stack` / `Native`，共 ~400 行 | 厚：`Session`（279 行，会话 + 输入 + 策略 + A11y 提案混在一起）+ `Platform` + `Debug` + `Recorder` + `A11y` + `Settings` + `Stack` | **mm1 为骨架**，v2 的 `A11y` / `Settings` / `Debug` 作为独立类加进来 | **不要** v2 的 `Session.kt`，策略放新文件 `Policy.kt`（[40-host](40-host.md) §2） |
| 设置还原 | `Anim`：多实例引用计数（`anim.users/`），SIGKILL 会残留 | `Settings`：`restore.json` + `setsid nohup` 看门狗（kill -9 后 1–2 秒还原）+ 启动兜底 | **v2** + mm1 的多实例计数 | 合并后见 [40-host](40-host.md) §3 |
| 栈深度 | `Stack.kt`：`dumpsys` 异步，抬手后 150 / 600 ms 各查一次 | 同名 27 行 | **mm1** | — |
| 调试口 / 租约 | 没有（`pipe_loop` 文件轮询，因为 SELinux 不让 shell 建 FIFO） | `Debug.kt`：TCP 一行一个 JSON，租约绑连接，空闲过期 | **v2** | 租约 + `lease_info` 给 `dev.sh` 的占用守卫用；`pipe_loop` 删掉 |

### 2.4 A 端与工具

| 面 | mm1 | goal-v2 | 选 | 另一边拿什么 |
|---|---|---|---|---|
| 查看器 | Rust WASM + `hj.js`（`App` 类）+ lil-gui，面板按 App 记参数 | TS `main.ts`（函数式）+ `rd.wasm` | **mm1** | v2 的 `__hj.snapshot()`、`exportLong()`、`drawLayers()`（层遮罩）、全局键处理的思路；OPFS 在 N9 |
| 无设备回归 | `mock_b` + `viewer/test.sh` + `e2e/run.py --auto` | 无 | **mm1** | — |
| 录制 / 回放 | 没有（语料由 `relay/bench/rig.py` 采，不在 huoj 仓库） | `e2e/recorder.mjs`、`replay`、jsonl 用例 + 草稿恢复 + 租约 | **v2** | — |
| bench | `codec/examples/{corpus,ablate}.rs` | `bench/`：网络模型、trace、报表、x264、基线比较 | **两者**：mm1 的 corpus / ablate 是主体，v2 的 `netmodel.rs`（86 行）、`report.rs` 的表格格式取来 | N0.5、N8 |
| 一条命令 | `daemon/build.sh`、`run.sh`、`check.sh` | `dev.sh`（flock + 端口归属 + 占用守卫 + 日志） | **v2 的 dev.sh** 包 mm1 的 build / run | — |

## 3. B 端 Rust host 的模块拆分（N2 的目标）

mm1 的 `host/src/server.rs`（1414 行）按下表拆，**不改行为**：

| 新文件 | 内容 | 来自 server.rs 的 |
|---|---|---|
| `capture.rs` | `Capture`（`submit`、`take`、`wake`）、`FrameMarks` | 150–260 行 |
| `session.rs` | `Session`（会话状态、`depth`、`shown_fid`、`resync`）、`open_session` | `Session` 结构与 `open_session` |
| `conn.rs` | `Conn`、`Sink`（WS / QUIC 抽象）、`send` / `send_ctl` | `Conn`、`Sink` |
| `net/mod.rs` | `Server` 结构、监听、连接接入 | `Server` |
| `net/http.rs` | axum 路由：静态、`/cert`、`/tune`、`/stats`、`/report`、`/shot`、`/tilemap` | `serve`、`tune_post`、`http_reply` |
| `net/ws.rs` | axum WS 升级与读写 | `ws_session`、`ws.rs` |
| `net/wt.rs` | `wtransport` 接入、证书 | `quic.rs`、`quic_stream` |
| `proto_handler.rs` | `handle` / `ctl` / `request` / `up`（协议消息分发） | 对应函数 |
| `encode_loop.rs` | `Pump`、`encode_loop`、背压 | `Pump`、`encode_loop` |
| `tune.rs` | `Tune{base,saved,by_app}`、`PRESETS`、参数合并 | `Tune`、`PRESETS` |
| `stats.rs` | mm1 原有 | — |
| `jni_api.rs` | mm1 原有 | — |
| `va.rs` | [v2] 虚拟 A（测试 / bench 用，`#[cfg(any(test, feature="va"))]`） | — |

验收：N2 前后跑同一份语料 bench，输出字节、帧数、`rows_resid` 逐行一致。

## 4. 复用库清单

**规矩**：协议、HTTP、WebSocket、WebTransport、证书、base64、SHA、JPEG 一律用库。只有数据面（`codec`）的操作流格式是自己的。

| 用途 | 库 | 在哪 | 备注 |
|---|---|---|---|
| HTTP 路由 + 静态文件 + WS 升级 | `axum`（`ws` feature）+ `tokio` | host | `[未测]` aarch64-android 能否顺利链接、.so 增量多大（N1.1 先 spike）。备选：`tiny_http` + `tungstenite`（同步，无 tokio），但那样 WT 仍要 tokio |
| WebTransport / QUIC | `wtransport`（0.7，`quinn` feature） | host | [v2] 在真机上跑过（rest.md：54 fps）；`Endpoint::server`、`Identity::self_signed` |
| 自签证书 hash | `wtransport` 的 `Identity` 自带 | host | 取代 mm1 的 `rcgen` + `sha2` + `base64` 手工拼 |
| 常数时间比较 | `subtle` | host | 取代手写 `ct_eq` |
| 序列化 | `serde` + `postcard` | proto | mm1 已用 |
| 压缩 | B：`zstd`；A（wasm）：`ruzstd` | codec | mm1 已用，`enc` feature 隔离 |
| JPEG 编码 | `jpeg-encoder` | codec（enc） | [v2] lit-scroll 用的 |
| JPEG 解码（A 端） | `zune-jpeg`（首选）或 `jpeg-decoder` | codec（dec，wasm） | `[未测]` wasm 体积与耗时，N5.2 测；理由见 [20-codec](20-codec.md) §4.5 |
| PNG（长截图导出） | `png` | host / bench | mm1 已用 |
| JNI | `jni` 0.21 | host | mm1 已用 |
| 随机数 / token | `getrandom` 或 `rand` | host | 取代手写 |
| 面板 | `lil-gui`（vendored UMD） | viewer | mm1 已有 |
| 测试用浏览器 | headless Chrome + chrome-devtools | e2e | mm1 的 `viewer/test.sh` |

**要删的手写件**（N1 完成时 grep 不到）：`host/src/ws.rs`（含自带 SHA-1、base64）、`quic.rs` 里的 `read_head` / H3 CONNECT / 手写帧格式、`server.rs::read_head` / `http_reply` / `mime` / `qget`、`ct_eq`、`sha1_smol` 依赖。

## 5. 端口、目录、共用设备

用户在同一台手机和同一个 Chrome 上同时使用 mm1、huoj、mm2。三者必须互不覆盖：

| 项 | mm1 | huoj（goal-v2） | **mm2** |
|---|---|---|---|
| 设备目录 | `/data/local/tmp/hj`（测试 `hj-test`） | `/data/local/tmp/huoj` | **`/data/local/tmp/mm2`**（测试 `mm2-test`） |
| host 端口 | 8000（测试 8001） | WebTransport 随机 / 调试口 7701 | **8200**（测试 8201） |
| 调试 / 租约口 | — | 7701 | **7702** |
| 录制器 / 查看页静态服务 | — | 8800 / 8766 | **8801 / 8767**（需要时） |
| 令牌文件 | `$HJDIR/token` | `/data/local/tmp/huoj` 内 | `$MM2DIR/token`（持久化，重启不变，mm1 踩过：令牌每次变会让自动重连永远失败） |
| PC 上的产物 | `.tmp`、`mm1/daemon/out` | `/tmp/huoj` | cargo target：`~/.cache/mm2/target`；日志 / 报告：`/tmp/mm2` |

环境变量：`MM2DIR`（设备目录）、`MM2_PORT`、`MM2_DEBUG_PORT`、`CARGO_TARGET_DIR`、`TMPDIR=~/.cache/mm2/tmp`。所有脚本从这些变量取值，**不写死**；N0.2 的验收是 grep 不到 `/data/local/tmp/hj`（不带 mm2）、`8000`、`8001`、`7701`、`8800`、`8766`。

## 6. 线程模型（B 端）

| 线程 | 做什么 | 说明 |
|---|---|---|
| Kotlin：ImageReader 回调 | `acquireLatestImage` → `Native.submit` | 不做任何计算；`submit` 里去行跨距、alpha 置 255、放进“最新帧槽”，旧帧被覆盖 |
| Kotlin：命令泵 | `Native.waitEvents` 取命令 → `dispatch` | **不能睡**（mm1 pitfalls）；耗时手势放手势线程 |
| Kotlin：手势线程 | 滑动 / 滚轮 / 抬手后栈深度查询 | 单线程队列 |
| Rust：编码线程（每会话一个） | `Capture::take` → `Encoder::encode` → 发送 | 帧率上限和背压都在 `take` 里等，**交出的永远是此刻最新的一帧** |
| Rust：tokio runtime | axum（HTTP / WS）、wtransport | 只做 I/O；编码线程通过 channel 投递字节 |
| Kotlin：A11y 轮询（N5.3 起） | 每 ~300 ms 取一次图片矩形，变了才 `Native.hints` | 不阻塞抓帧 |
