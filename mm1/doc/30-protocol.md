# 30 · 控制面协议框架

类型定义就是协议：`proto/src/lib.rs`（crate `hj-proto`）。线格式在 `proto/src/wire.rs`。
数据面（帧内容）不在这里，见 [10-codec-modules.md](10-codec-modules.md)。

## 通道

每条流的第一个字节是类型（`wire::stream`）。

| 通道 | 方向 | 可靠性 | 内容 | 频率 |
|---|---|---|---|---|
| `ctl` (0) | 双向，A 先开 | 可靠有序 | `ClientMsg` / `ServerMsg`：握手、请求/应答、事件 | 低 |
| `up` (1) | A→B 单向 | 可靠有序 | `Up`：输入、`Shown` 帧确认、`Miss` 精灵未命中、`Verify` 帧缓冲哈希（调试） | 高 |
| `frames` (2) | B→A 单向 | 可靠有序 | 布局层 + 精灵池的帧事务（层间原子提交） | 高，数据面 |
| `video` (3) | B→A，每帧一条单向流 | 过期即 reset | 视频区域的硬编码帧，帧间互不阻塞 | 高，数据面（**未实现**） |

分三条而不是一条的原因：`ctl` 里会有几十 KB 的应用列表，不能挡住每 8ms 一次的触摸采样。
（v1 还有 `blob`(4) 通道给图片剪贴板与导出文件，**v2 已删**；v3 又把 APNG 导出也删了 ——
长截图改成从 A 端的 tile 地图导出。）

## 消息表

**A → B**

| 消息 | 内容 |
|---|---|
| `ClientMsg::Hello` | `{version, token, name, caps}`；`caps` = 查看器能解的视频编码与字面量编码 |
| `ClientMsg::Req{rid, req}` | 请求，必有 `Res{rid, …}` |
| `ClientMsg::Ping{t}` | 估 RTT 与时钟偏移（Touch 的 `t` 靠它换算） |

`Req`：`OpenSession` / `CloseSession` / `ResizeDisplay` / `ListApps` / `ListSessions` / `Resync(Frame|Video|Cache)` / `Inventory` / `Debug(List)`（**只有只读层列表**）

**B → A**

| 消息 | 内容 |
|---|---|
| `ServerMsg::Welcome` | `{version, host, sdk, tier, host_ms, files}` |
| `ServerMsg::Reject` | `{reason: Version\|Token\|Busy, version}` |
| `ServerMsg::Res{rid, res}` | 应答；`res` = `Ok\|Opened\|Apps\|Sessions\|LayerList` 或 `Err{code,msg}` |
| `ServerMsg::Ev` | `Session` / `Foreground` / `DisplayChanged` / `Fault` / `Stack` |
| `ServerMsg::Pong` | 回显 + B 时钟 |

**热路径（up）**：`Up::Input(InputFrame)` / `Shown` / `Miss` / `Verify`；`Input` = `Touch` / `Key` / `Wheel` / `Gesture(Tap|Swipe|Scroll|Back)` / `Text`。

## 线格式

- 流上每条消息 = **LEB128 长度 + postcard**；数据报 = 裸 postcard。`wire::Reader` 增量解帧，吃任意切块。
- `ctl` 单条上限 1MiB；超限/长度前缀畸形/解码失败 → 流已失步 → **关流**。
- postcard 不自描述，所以：**枚举变体只追加**，结构体字段不增删改序，不兼容就升 `VERSION`；
  禁用 serde 的 `tag/untagged/flatten/skip_serializing_if/default`；热路径变体排在枚举最前（索引 <128 占 1 字节）。
- `proto/tests/roundtrip.rs` 的 `ups()/clients()/servers()` 必须覆盖每个变体；`golden_bytes` 钉住最热消息的线上字节。

## 热路径字节数（含长度前缀）

| 消息 | 字节 |
|---|---|
| 单个 Touch Move（一条 `InputFrame`） | 20 |
| 4 个 Touch Move 合批 | 65 |
| Tap 手势 | 15 |
| `Shown` | 9 |

QUIC/UDP/IP 头约 40 字节 → 合批比单发划算；每个 JS tick 的 `getCoalescedEvents()` 合成一条 `InputFrame`。

## 两种传输（同一端口）

| 传输 | 说明 |
|---|---|
| WS over TCP | 开发通道（adb 转发）与兼容路径；每个消息一个二进制帧 |
| **WebTransport over QUIC** | 产品路径；ALPN `h3` + HTTP/3 `CONNECT`（`:protocol = webtransport`）→ 回 `200` 后那条流就是数据通道；消息格式 `u32 长度 \| 通道标签 \| 载荷`；证书现生成自签，指纹（SHA-256/base64）从 `GET /cert` 取，浏览器用 `serverCertificateHashes` 固定；页面失败自动退回 WS |

详见 `PROTOCOL.md`「监听地址与两种传输」与 `mm1/host/src/quic.rs`。

## 握手与鉴权

1. A 开 `ctl`，发 `Hello{version, token, name, caps}`。
2. B 回 `Welcome`（权限档 `Tier`、B 时钟 `host_ms`、文件服务地址）或 `Reject{Version|Token|Busy}`。
3. 之后 `Ping`/`Pong` 估 RTT 与时钟偏移。

信任不靠 token 本身：配对时二维码给 A 一份 `{host, port, B 证书 SHA-256, token}`，
页面用 `serverCertificateHashes` 固定证书（自签、有效期 ≤14 天），token 只经过已认证的 TLS。
B 的 UDP 端口**只绑 Tailscale 网卡**，不得 0.0.0.0。

## 会话

- 一个会话 = 一块虚拟屏 + 一个应用，`sid` 由 B 分配，所有 `up`/`ctl` 消息带 `sid`。
- `OpenSession{pkg, user, display, fps_cap, resume}`：`display` 按查看器物理像素（CSS × DPR）；
  `resume` 命中则 `Opened.resumed = true`，B 在 A 断开期间保留虚拟屏与应用（`SessionState::Detached`），暂停编码。
- `Resync::Frame`：重发整个布局层（当作 A 的帧缓冲已丢）。
- `Inventory`：连接/会话开始时上报 A 持久缓存里的精灵哈希；引用未命中走 `Up::Miss`（线上精灵 ID 是内容哈希，截断 64 位）。
- `Shown{fid, t, decode_us}`：A 每显示一帧回一条；B 用它做背压（未确认帧 >3 就暂停编码）。

## 版本历史

| 版本 | 变更 |
|---|---|
| v1 | 初版（5 通道、含 A11y 树与剪贴板） |
| v2 | 删 A11y 桩（树/转储/订阅/事件/结果）、剪贴板（`Clip/ClipData`）、blob 通道（WS 标签 4） |
| **v3**（当前） | **合成层调试整体删除**：只留只读层列表（`Req::Debug(DebugCmd::List)` → `Res::LayerList`）；层开关、层归属线框、APNG 导出、`LayerDump/Region/Dumped`、`LayerInfo.on` 全删。帧消息加**内容原点**（tile 地图）。删变体是破坏性改动，只有两端同一个 APK、一起升版本才允许 |

## 内容坐标与 tile 地图

每一帧都带**内容原点** `origin`（本帧屏幕第 0 行 = 内容第几行，可负）：
滚动 = 原点变化，tile 不动；tile id = 内容哈希；长截图 = 内容空间本身。
详见 [25-tile-map.md](25-tile-map.md)。

## 没做 / 待定

- 数据报快路径：`Up` 全部自包含（绝对坐标），可无改动拆到数据报；先量队头阻塞。
- 证书轮换（自签 ≤14 天）：A 怎么拿到新哈希（配对多发几个 / 连接内下发）未定。
- `Tier::Root` 排到后期（只有一台设备有 ROOT），到时在枚举末尾追加。
- A11y 增量与字符串驻留：v2 删了协议，以后要做再从零加。
- 文件服务不在本协议内（miniserve 兼容的 HTTP），`Welcome.files` 只告诉 A 地址。
