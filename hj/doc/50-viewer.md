# 50 · A 端查看器

骨架是 mm1：Rust→WASM（无 wasm-bindgen，`hj_*` 导出）+ ES6 `web/hj.js`（`App` 类，只做 I/O）+ lil-gui 面板。功能按 IDEA 补齐，补的部分都是 JS 侧的小块，WASM 侧只加 JPEG 解码和层图。

## 1. 分工 [mm1]

| 部件 | 职责 |
|---|---|
| `viewer.wasm`（`hj-viewer`） | 协议编解码、帧解码、tile 地图、池、输入编码、脏矩形统计、0px 自检；**JPEG 解码（新）** |
| `web/hj.js` | WS / WebTransport 收发、canvas 贴图、指针 / 键盘事件、面板 DOM；一个 `App` 类（状态 + 方法），不用全局散落变量 |
| `web/index.html` | 面板骨架：右侧面板（⚙）、左上角只读层列表、左下角状态行、右上角 App 下拉 |
| `web/auto.js` | e2e 自动脚本，只在 URL 带 `?auto=` 时按需加载 |

WASM 导出（`viewer/src/lib.rs`，约 20 个）：`hj_alloc/free`、`hj_init`、`hj_hello`、`hj_list_apps`、`hj_open`、`hj_on_message`（返回位标志）、`hj_shown`、`hj_touch/wheel/gesture/input_flush`、`hj_trace`、`hj_oprects_ptr/len`、`hj_layer_list`、`hj_out_ptr/len/clear`、`hj_fb_ptr`、`hj_dirty`、`hj_fid`、`hj_fb_hash`、`hj_stack_depth/top_ptr`。JS 与 WASM 之间通过 `out` 缓冲交换字节：WASM 把要发的消息排进 `out`，JS `drain()` 取走。**新增导出规矩**：只加必要的，加了就更新这张表。

JS 全部 ES6：`class` / `let` / `const` / 箭头函数 / 模板串 / `for...of`，不用 `var`、不用 prototype 链 [mm1 doc 50 §3.4]。

## 2. 传输 [见 30-protocol §4.3]

`class Transport { send(tag, bytes); onmessage; close() }`，两个实现：

- `WsTransport`：一条 `WebSocket`，每个消息 = `tag | 载荷`。
- `WtTransport`：`new WebTransport(url, {serverCertificateHashes: [{algorithm:'sha256', value: <h 解码后的字节>}]})`；开 `ctl` 双向流、`up` 单向流，接 `frames` 单向流。mm1 的 `qtReadLoop` 已有读流循环，保留。

连接顺序：URL 的 `b` 有、浏览器有 `WebTransport` → 先试 WT，失败（含 headless Chrome 默认关 QUIC，需 `--enable-quic`）自动退回 WS。token、cert hash 从 URL hash 取（D13），**不要放 query**（会进服务器日志）。

重连：指数退避 + 令牌不变（令牌持久化在 B）；收到 `Event::Session{Ended}` / `Replaced` 就**不再自动重连**（否则两个标签页互踢）；断线后重开会话带 `resume`（mm1 已有 `Resume` 句柄）。

## 3. 显示尺寸

`OpenSession.display = CSS 尺寸 × DPR`（查看器物理像素）。窗口大小变了发 `Req::ResizeDisplay`，B 重建虚拟屏，A 收 `Event::DisplayChanged` 后清屏等 `RESET` 帧。手机浏览器竖屏时同样适用。

## 4. 输入映射（U3、U5）

| 用户动作 | 发什么 | 说明 |
|---|---|---|
| 左键点按 | `Gesture::Tap`（或 `Touch Down/Up`） | 坐标 = canvas 内 CSS 坐标 × 缩放 → 设备像素；**没有本地滚动，所以不需要换算** |
| 长按 | `Touch Down … Up`，间隔 > 500 ms | |
| 拖动 | `Touch Down / Move… / Up`，用 `getCoalescedEvents()` 合批成一个 `InputFrame` | `t` = A 的 `performance.now()`，B 用时钟偏移换算 |
| 滚轮 | `Wheel{at, dx, dy, t}` | B 端 `Scroller`（[40-host](40-host.md) §2.3）：滚轮优先，无效则 `ACTION_SCROLL`；到边时吞掉越界增量（[§5.4](#54-滚动条与边缘回弹叠加层f1)） |
| 右键 / Esc / 浏览器后退 | `Gesture::Back` | 见下 |
| 键盘 | 特殊键（回车 / 退格 / Tab / 方向 / 翻页 / Home / End / Del / Ins / F1–F4、F6–F10）→ `Key{code, down, meta}`（按下、抬起、按住重复都发，Shift / Alt / Ctrl 进 `meta`）；可打印字符与输入法提交 → `Text` | **已实现，始终直通**（没做 `Event::Focus` 门控：B 没有输入框焦点时这些键只是被应用忽略）。可打印字符不监听 keydown，而是一个隐藏 `<textarea id=ime>` 收 `input` / `compositionend`，所以中文输入法可用；组合期间不发，提交时发。F5 / F11 / F12 留给浏览器。**面板热键因此改成 Alt+R / Alt+L / Alt+G**（原 r / l / g 是可打印字符） |
| Ctrl+A / X / Z / Y | `Key` + `meta=CTRL` | 其余 Ctrl 组合（Ctrl+R 刷新、Ctrl+W…）归浏览器 |
| Ctrl+V | 浏览器的 `paste` 事件（不需要剪贴板权限）→ `Input::Clip(文本)` + `Key(V, CTRL)` 同一批 | 本机 → B。文本上限 60 000 字节，超了页面直接提示、不发 |
| Ctrl+C / Ctrl+X | `Key(C/X, CTRL)` → 250 ms 后 `Req::ClipGet` → `Res::Clip` → `navigator.clipboard.writeText`（不可用时退 `execCommand('copy')`） | B → 本机；B 剪贴板为空时不覆盖本机剪贴板，只提示 |
| 面板按钮 | 回车 / 退格 / 方向 / 翻页 / 全选 / 菜单；「⌨ 输入文字」（触屏上弹软键盘）；「剪贴板 本机→B」（`navigator.clipboard.readText`，需要权限）、「剪贴板 B→本机」 | 触屏没有物理键盘时用 |

### 4.1 返回与浏览器 history（U5）

浏览器 history 只是**入口**，真值是 B 的 Activity 栈：

1. 会话开始：`history.replaceState({d:1})`。
2. 收到 `Event::Stack{depth}`：`depth` 比当前 history 深 → `pushState`；浅 → 用 `history.go(-k)` 对齐，**设标志位避免这次 `popstate` 再触发 `Gesture::Back`**。
3. `popstate`（用户点浏览器后退）：若不是上面的对齐触发 → 发 `Gesture::Back`。
4. `Event::Foreground{at_root:true}` 后用户再触发返回 → **结束会话**，不再发 `Back`（再发会真的退出应用）。
5. Fragment / Compose 导航不改变 Activity 深度，history 与它不同步——不影响正确性，只是后退按钮的层数不准。

## 5. 面板（U7）

**以 mm1 的页面为准（F2）：布局、键位、`lil-gui`、状态行、左上角层列表都不动。** 下面只写在 mm1 页面上**补**的东西，补之前先看 mm1 `index.html` / `hj.js` 里现成的有没有。

### 5.1 左下角状态行 [mm1，格式固定]

`0Kb/s 30fps, ms:8 S:1`（码率、帧率、端到端 ms、S = Activity 栈深度）。

### 5.2 l 键：左上角层面板

mm1 现在是**只读层列表**（编号 + 中文名 + 本帧像素数）。mm2 **只加两行**：bg / lit / fg 三组字节占比、省流百分比；其余区块都在 mm1 的右侧 ⚙ 面板里（统计只读 + 调参），不另开面板。下表是数据来源，不是要新画的控件：

| 区块 | 内容 | 数据来源 |
|---|---|---|
| 三层比重 | bg / lit / fg 各自的字节、像素占比（按 [20-codec](20-codec.md) §2 的归属列聚合；fg 恒为 0） | `Event::Stats.layers` |
| 层明细 | idx、中文名、像素、矩形数 | `hj_layer_list` |
| 省流 | 各机制省下的字节估算：整帧引用、整行搬移、池贴回、图片有损；占“假如全按无损字面量发”的百分比 | `Event::Stats.saved` |
| 链路 | 码率、未确认帧数、RTT、解码耗时 p50/p90 | `Shown` / `Ping` 统计 |
| 参数 | 由 `Res::Params` 的表画控件，改了发 `Req::Tune`；有 App 覆盖的项高亮；“按 App 记”由面板的 App 开关决定 `Scope` | lil-gui |
| 长截屏 | 导出 tile 地图为 PNG（mm1 已有 `exportLongShot`，B 端对账版 `exportLongShotB` 保留） | `TileMap::long_shot` |

**省流的估算口径**必须在 `bench` 里验证（[60-bench-e2e](60-bench-e2e.md) §4 消融表），面板上显示的数字不能比消融表离谱。

### 5.3 r 键：两个状态循环（IDEA：“最近刷新矩形 / 图文视三类区遮罩”）

| 状态 | 画什么 | 现状 |
|---|---|---|
| 关 | — | |
| 最近刷新的矩形 | 本帧每个操作的矩形，按层着色，0.7 s 淡出 | mm1 已有（`hj_oprects`） |
| **图 / 文 / 视 三类区** | 按每个像素“最后写它的那一层”着色：文字层（bg：fill / literal-ui / copy / history）、图片层（lit：literal-image / retained / lossy-image）、视（fg，恒空） | 新。需要 WASM 里一张 w×h 的**层图**（`Vec<u8>`，每像素 1 字节），解码每个操作时写入；COPY 时层图跟着搬 |

层图同时用于 §6 的 0px 掩码对账。内存 +w×h 字节（1080×2640 ≈ 2.8 MB），可接受。

## 6. 给 e2e 的 `__hj` 接口

挂在 `window.__hj`，e2e 与 chrome-devtools 调用（[v2] `main.ts` 的做法，rest.md 说它在 R7 抽查里有用）：

| 方法 | 返回 |
|---|---|
| `snapshot()` | A 当前帧缓冲（PNG dataURL 或 RGBA 摘要），**必须在同一个 JS tick 里完成抓取**，再 `await` 存文件（mm1 pitfalls：中间来了新帧会让对账偶发失败） |
| `layerMask()` | 层图（每像素层号），用于把 `lossy-image` 像素从 0px 对账里排除 |
| `exportLong()` | tile 地图长截图 PNG + 元数据 `{lo, hi, origin}`（视口在长截图里的行号 = `origin − lo`，**别默认视口在底部**） |
| `stats()` | 帧数、字节、解码耗时分位数、`verify` 失败数 |
| `fbHash()` | 帧缓冲 hash（含 IMAGE 时返回 `null`） |

## 7. JPEG 解码（N5.2）

WASM 里用 `zune-jpeg`（[20-codec](20-codec.md) §4.5）：`IMAGE x y w h len data` → 解码成 RGB → 写进帧缓冲矩形、层图记为 `lossy-image`、记脏矩形。**帧内所有操作同步完成才算这一帧应用完**（层间原子提交，不撕裂）。`[未测]` 先测手机上解 400×300 的耗时，写进 [60-bench-e2e](60-bench-e2e.md) 的报表。

## 8. 内存预算 [mm1]

池（96 MB 硬上限，A 端用 `pool_mb` 对应）+ tile 地图（32 MB 上限，超了先丢离原点最远的行）+ 历史环（4 × 11 MB）+ 层图（3 MB）。真机压测 mm1 稳定在 ~140 MB。mm2 加了层图后复测，**超 160 MB 要降池或历史环**。

## 9. 不做

OPFS 持久化（N9）；视口与采集头脱钩的本地滚动、惯性（D1 后置；滚动条与回弹叠加层已在 §5.4，不属于此项）；TS（D7）。

## 5.4 滚动条与边缘回弹叠加层（F1）

两个叠加层都画在 canvas 之上的一个独立 `<canvas>`（或 DOM），**不写帧缓冲、不进池、不影响 0px 对账**，位置限制在 `Event::Scroll.rect`（滚动容器矩形）内，所以底部导航、搜索栏不会被它们盖住或带着走。

**滚动条**

- 位置 / 长度：优先用 `Event::Scroll.pos/size`；没有时用 tile 地图范围估算：`size = H / (hi − lo + H)`，`pos = (origin − lo) / (hi − lo)`（只是“已见内容”内的相对位置，**不是全长**，条会随着看到新内容而变短，这是诚实的）。
- 样式：右缘 4 px 细条，滚动时显示，停 800 ms 后淡出；鼠标靠近右缘 12 px 内变粗并可拖。
- 拖动：按住拖 → 发 `Gesture::ScrollTo{at, frac}`（限频 20 Hz，松手时再发一次终值）。
- 同时 B 上的真滚动条像素仍在帧里（`band(w)` / `edge_copy` 已处理），叠加层不遮它也不隐藏它；参数 `sb_overlay`（viewer 本地设置，进 `localStorage`，不进协议）可关。

**边缘回弹**

- 条件：`Event::Scroll.at_top`（或 `at_bottom`）为真，用户继续往越界方向滚轮 / 拖动。
- 做法：**吞掉越界增量，不发给 B**（避免 Android 12+ 拉伸越界），在容器矩形内对已显示画面做 `translateY` 弹簧动画（阻尼随越界量增大，松手 / 停止输入后 ~250 ms 回零）。动画用 `requestAnimationFrame`，只改叠加画布的绘制，不改帧缓冲。
- 到边状态未知（`Event::Scroll` 没到、或 `can_back/can_fwd` 缺失）：照常转发，不播回弹（宁可没有回弹，也不丢输入）。
- 触控板惯性滚轮会连续发很多 `wheel`：回弹期间忽略 B 回来的位移，期间到边状态翻转（比如内容刚好加载出来能继续滚了）就立刻取消回弹并恢复转发。

**实现位置**：`hj.js` 的 `App` 里加两个小类 `ScrollBar`、`Bounce`（各约 60 行），WASM 不动。

## 5.5 参数面板：只露 6 个常用项（F2）

mm1 的 ⚙ 面板（lil-gui，按 App 分别记、只读统计、长截图按钮）整个保留。面板按 `Res::Params` 画控件，规则：

| 规则 | 说明 |
|---|---|
| 常用项（`level=0`）直接显示 | `zstd_level`、`pool_mb`、`img_lossy`、`img_q`、`motion`、`page_stable_ms`，共 6 个，按这个顺序 |
| 高级项（`level=1`）放进一个默认收起的 folder“高级” | 其余全部，**按 `group` 再分子 folder** |
| 不显示：只读统计以外的任何调试开关 | `verify`、`blank_ms` 之类只能经 `/tune` 或 URL `?adv=1` 打开 |
| 增加常用项要先拿掉一个 | 在 PR / 提交信息里写拿掉了谁、为什么 |
| 不为每个新机制配一个滑块 | N5 / N6 的开关都是 `level=1` |
