# 30 · 协议 v4 与传输

起点是 mm1 的 `hj-proto` v3（`/home/aa/app_hj/proto/src/lib.rs`，398 行，`wire.rs` 123 行）。**只追加，不删不改**，升到 `VERSION = 4`。传输层整个换成库（D2）。

## 1. 通道 [mm1，不变]

每条流的第一个字节是类型。

| 通道 | 方向 | 内容 | 频率 |
|---|---|---|---|
| `ctl` (0) | 双向，A 先开 | `ClientMsg` / `ServerMsg`：握手、请求 / 应答、事件 | 低 |
| `up` (1) | A→B | `Up`：`Input`、`Shown`、`Miss`、`Verify` | 高 |
| `frames` (2) | B→A | 帧事务（数据面，见 [20-codec](20-codec.md) §1.1） | 高 |
| `video` (3) | B→A | 预留，不实现 | — |

分开是因为 `ctl` 里会有几十 KB 的应用列表，不能挡住每 8 ms 一次的触摸采样。

## 2. 线格式 [mm1，不变]

- 流上每条消息 = **LEB128 长度 + postcard**；数据报 = 裸 postcard。`wire::Reader` 增量解帧，吃任意切块。
- `ctl` 单条上限 1 MiB；超限 / 长度前缀畸形 / 解码失败 → 流已失步 → **关流**。
- postcard 不自描述：**枚举变体只追加，结构体字段不增删改序**；不兼容就升 `VERSION`；禁用 serde 的 `tag / untagged / flatten / skip_serializing_if / default`；热路径变体排在枚举最前（索引 < 128 占 1 字节）。
- `proto/tests/roundtrip.rs` 的 `ups() / clients() / servers()` 必须覆盖每个变体；`golden_bytes` 钉住最热消息的线上字节。**每次追加变体都要补测试，升版本要同步 golden**。
- 追加 [v2] 的做法：同一批类型 `#[derive(Serialize)]` 已经可以导出 JSON，`serde_json` 作 dev 依赖，用于日志 / 录制 / 脚本，**不上线**。

## 3. v4 追加的变体（全部放在对应枚举末尾）

| 位置 | 追加 | 用途 | 来自 |
|---|---|---|---|
| `Req` | `Tune { scope: Scope, key: String, val: f64 }` | 改参数；`Scope = Global \| App` | [v2] `Up::Tune`，去掉 `Page`（D1 后没有页面作用域） |
| `Req` | `GetParams` | 取参数表 | mm1 的 `GET /tune` |
| `Req` | `ClipGet` | Ctrl+C / 面板「B→本机」 | v2 `ClipGet`。**`ClipSet` 没有做成 `Req`**：改为 `Input::Clip(String)`（已落地，见 PROTOCOL.md「键盘、文字、剪贴板」），与后面的 Ctrl+V 同批按序执行，不依赖 ctl / up 两条流之间的先后 |
| `Res` | `Params(Vec<Param>)`、`Clip(String)` | 应答（`Clip` 已落地） | — |
| `Event` | `Scroll { sid, rect: Rect, pos: f32, size: f32, at_top: bool, at_bottom: bool, can_back: bool, can_fwd: bool }` | F1：当前滚动容器矩形、滚动条位置（0..1）与长度（0..1）、到边状态。**只用于叠加层和是否转发越界输入，不参与编码判定**（规则 1）。变了才发，限频 ~10 Hz | v2 `set_edges(can_back, can_fwd)` + `mainScroll` |
| `Gesture` | `ScrollTo { at: Pt, frac: f32 }` | 拖滚动条：`frac` 为目标位置（0..1），B 用 `ACTION_SCROLL_TO_POSITION` 或逐步 `ACTION_SCROLL_*` | v2 `scrollTo` |
| `Event` | `Focus { sid, editable: bool }` | 输入框有焦点时，A 才把键盘事件当文本 | v2 `Down::Focus` |
| `Event` | `Stats { sid, layers: Vec<LayerBytes>, saved: Vec<(String, u64)>, extra: Vec<(String, f64)> }` | l 面板的分层字节与省流分项；B 每 ~0.5 s 推一次 | v2 `Stats`；mm1 当前每 0.5 s 推 `Res{rid:0, LayerList}` |
| `Lit` | `Palette`、`Jpeg` | `Caps.lit` 声明 A 能解什么，B 据此选编码 | N5 / §6 |
| `ErrCode` | 末尾追加 `Replaced`（现有最后一项是 `Internal`） | 新连接顶掉旧连接 | — |

```rust
/// 参数表一项。A 的 l 面板照表画控件。
pub struct Param { pub key: String, pub label: String, pub group: String,
                   pub val: f64, pub min: f64, pub max: f64, pub step: f64, pub scope: Scope,
                   /// 0 = 常用（面板直接显示，全表不超过 6 个），1 = 高级（折叠）
                   pub level: u8 }
pub enum Scope { Global, App }
pub struct LayerBytes { pub idx: u8, pub name: String, pub bytes: u64, pub px: u64 }
```

**注意**：`Welcome` 是已有结构体，**不能加字段**。参数表通过握手后 A 发 `Req::GetParams` 取。

数据面（帧里的操作）追加：`IMAGE`（码 13）、`LIT` 的 codec id 3（Palette），格式见 [20-codec](20-codec.md) §4、§6：

```
IMAGE x y w h len data     varint x,y,w,h,len；data 是 JPEG（以 ff d8 开头）
```

`Verify` 的语义调整见 [20-codec](20-codec.md) §4.4。

### 3.1 参数覆盖层级

优先级：**分 App 覆盖 > 全局覆盖 > 预设 `PRESETS` > 默认值** [mm1，已实现]。`GET /tune?app=<包名>` 返回合并后的表，越界值夹到范围内。线上的 `Req::Tune` 和 HTTP `POST /tune` 走同一个 `tune.rs`。

### 3.2 热路径字节数 [mm1，加测试守着]

| 消息 | 字节（含长度前缀） |
|---|---|
| 单个 Touch Move | 20 |
| 4 个 Touch Move 合批 | 65 |
| Tap 手势 | 15 |
| `Shown` | 9 |

每个 JS tick 的 `getCoalescedEvents()` 合成一条 `InputFrame`。

## 4. 传输：用库，同一端口

### 4.1 选型

| 面 | 库 | 做什么 |
|---|---|---|
| HTTP + WS | `axum`（`ws` feature，底层 hyper + tungstenite）+ `tokio` | 静态文件、`/cert`、`/tune`、`/stats`、`/report`、`/shot`、`/tilemap`、WS 升级 |
| WebTransport | `wtransport` 0.7（`quinn` feature） | `Endpoint::server`，HTTP/3 `CONNECT` 由库处理 |
| 证书 | `wtransport::Identity::self_signed` | 取 `certificate_chain()[0].hash()` 得 SHA-256，放进 URL |
| 比较 | `subtle::ConstantTimeEq` | token |

同一个端口号：TCP 给 axum，UDP 给 wtransport，两者互不冲突。

### 4.2 `[未测]` 风险与先做的 spike（N1.1）

| 风险 | 验证 | 退路 |
|---|---|---|
| `axum` + `tokio` 在 aarch64-android（NDK，cargo-ndk）上链接失败或 `.so` 增量过大 | 新建最小 crate：axum 一条路由 + WS echo，`cargo ndk -t arm64-v8a build --release`，记录 `.so` 大小增量 | `tiny_http` + `tungstenite`（同步、不依赖 tokio；wtransport 本身需要 tokio，所以 tokio 仍在，只是 HTTP 层更小） |
| `wtransport` 与 mm1 已有的 `quinn 0.11` 版本冲突 | 删掉 host 对 `quinn` / `rustls` / `rcgen` / `sha2` / `base64` 的直接依赖，只留 wtransport | — |
| 手机 App 进程里 tokio 多线程运行时的线程数 / 唤醒开销影响帧率 | N1.4 后在同一场景（Settings 拖动 3 s）对比 fps 与 `input_to_sent_ms` | `tokio` 用 `new_current_thread` + 专用线程 |

### 4.3 传输抽象

host 与 viewer 都只依赖一个抽象，WS 与 WT 对上层不可见：

| 侧 | 抽象 | WS 实现 | WT 实现 |
|---|---|---|---|
| host | `trait Sink { fn send(&self, tag: u8, parts: &[&[u8]]) -> io::Result<()> }`（mm1 已有 `Sink` 枚举，改成 trait） | 一个二进制帧：`tag \| 载荷` | `ctl` 一条双向流；`frames` 一条 B→A 单向流；`up` 一条 A→B 单向流（[v2] `net.rs::session` 的开法）；`ctl` 优先级高于 `frames`（`set_priority`） |
| viewer（JS） | `class Transport { send(tag, bytes); onmessage = (tag, bytes) => … }` | `WebSocket` | `WebTransport`（`serverCertificateHashes`） |

WS 下 `frames` 与 `ctl` 共用一条 TCP，存在队头阻塞；WT 下三条流互相独立，这也是产品路径优先 WT 的原因 [mm1 doc 30]。页面先试 WT，失败自动退回 WS。

### 4.4 HTTP 路由 [mm1，名字保持，供脚本和 e2e 使用]

| 路由 | 说明 |
|---|---|
| `GET /` 与静态资源 | `viewer/web/`（`hj.js`、`viewer.wasm`、`index.html`、`lil-gui.umd.min.js`、`auto.js`） |
| `GET /cert` | 证书 SHA-256（base64），脚本用；页面从 URL 取 |
| `GET /tune?app=<包名>` / `POST /tune?k=&v=[&app=]` | 参数表（需 `t=<token>`） |
| `GET /stats`、`/report` | 统计 JSON / 文本（`stats.rs`） |
| `GET /shot`、`/tilemap` | 当前画面 PNG / tile 地图导出 |
| `GET /live` | **旁观流**（F3）：multipart MJPEG，由 host 内置的虚拟 A（`va.rs`）解码当前画面再编 JPEG，~10 fps，只在有人连着时才跑。只读，不占用 `ctl`，不会顶掉正式查看端。需 `t=<token>` |

删掉 mm1 的 `pipe_loop`（文件轮询命令：SELinux 不让 shell 建 FIFO 时的退路）。需要命令口用 §6 的调试口（TCP + 租约）。

### 4.5 握手与鉴权

1. A 开 `ctl`，发 `Hello{version, token, name, caps}`。
2. B 回 `Welcome` 或 `Reject{Version|Token|Busy}`；版本不同直接 `Reject{Version}`，**两端同一个 APK 一起升**。
3. 之后 `Ping / Pong` 估 RTT 与时钟偏移（Touch 的 `t` 靠它换算成 B 的 `eventTime`，网络抖动不影响 fling 速度）。

URL（D13）：`https://<host>:<port>/#t=<64 位 hex token>&h=<证书 SHA-256 base64>&b=<host:port>`。证书 hash 谁连得上端口都能算，**不能单独当口令**，所以 token 也要放。token 存 `$MM2DIR/token`，重启不变（mm1 踩过：每次重新生成会让 A 的自动重连永远被拒）。

证书有效期 ≤ 14 天（浏览器 `serverCertificateHashes` 的限制），过期换新 URL，可以接受，**不做轮换协议**（GOAL 决策 6）。

### 4.6 监听地址

只绑回环（adb forward）和 Tailscale 网卡，**不得绑 0.0.0.0**（mm1 doc 30）。设备上没有 `tailscale0` 就只留回环并打一行提示。WS 的开发通道经 `adb forward tcp:8200 tcp:8200`；`adb forward` 不转发 UDP，所以 adb 通道上没有 WT。

### 4.7 新连接顶掉旧连接

host 只允许**一个**连接。顶掉之前先发 `Event::Session{Ended}`（或 `Replaced`），A 收到后**不再自动重连**，否则两个标签页互相踢、延迟飙到 1 秒（mm1 pitfalls）。调试时别留多个标签页。

## 5. 背压与确认 [mm1，不变] + 字节兜底

- A 每显示一帧回 `Shown{sid, fid, t, decode_us}`。
- B：`sent_fid − shown_fid > inflight_unshown`（默认 3）时 `take` 不交帧；在途字节 > `inflight_kb`（默认 4096）同样暂停。
- `Resync::Frame`：A 丢了帧缓冲，B 以 `RESET` 标志重发整屏，**并清掉对在途帧的账**（[v2] 93-m2 的实现备注：Resync 要清在途账，否则死锁）。
- `Resync::Cache`：A 丢了池，B 清掉对池的认知。
- `Miss{hashes}`：A 没有 B 以为它有的条带，B 重发。

## 6. 调试口（给 e2e 和 `dev.sh`）[v2]

不属于协议，是 Kotlin 侧的本地 TCP（127.0.0.1:7702）：一行 JSON 请求 → 一行 JSON 响应。只用于自动化和人工录制器，**产品路径不依赖**。

| 命令 | 说明 |
|---|---|
| `lease {owner, force, idle_ms}` | 取驱动租约；租约绑连接，断开即释放；自动化不抢（`force=false`），人工录制器 `force=true` 接管 |
| `lease_info` | 返回持有者、空闲时间、是否有查看端连接；`dev.sh stop` 靠它拒绝在用时停止 |
| `release` | 释放 |
| 其余（点按、等待静止、截图…） | 沿用 `host-adb/src/Debug.kt` 的命令集，按需裁剪 |

## 7. 版本历史

| 版本 | 变更 |
|---|---|
| v1–v3 | mm1：见 mm1 `doc/30-protocol.md` |
| **v4** | 追加 `Req::{Tune,GetParams,ClipSet,ClipGet}`、`Res::{Params,Clip}`、`Event::{Focus,Stats}`、`Lit::{Palette,Jpeg}`、`ErrCode::Replaced`；数据面追加 `IMAGE`（13）、`LIT` id 3；层表追加 `lossy-image`（6） |

## 8. 还没定（别在这些上花时间，除非任务块要求）

- 数据报快路径：`Up` 全部自包含（绝对坐标），可拆到数据报；先量队头阻塞。
- 持久化（N9）需要 `Req::CacheHello{cache_id, rev}`、`Up::Persisted{rev}`，那时再追加。
- `Tier::Root` / Shizuku：不做。
