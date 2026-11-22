# 40 · B 端 host

两层：Kotlin 平台层（`app_process` 里跑的 dex，shell 权限）+ Rust host（`libhj_host.so`，经 JNI 加载）。骨架是 mm1，缺的零件从 goal-v2 取，**独立成类，不并回一个大 Session**。

## 1. 启动与 JNI 边界 [mm1]

```
app_process -Djava.class.path=$MM2DIR/hj.dex /system/bin hj.MainKt <libhj_host.so> <端口> <64 位 hex token> <web 目录> [fps=60] [zstd=3] [hist=4]
```

`Main.kt`：装未捕获异常处理器（Android 默认会 kill -9 整个进程，只记日志让服务继续）→ `System.load` → `Native.start`（传端口、token、白名单、事件缓冲）→ 创建 `Platform` → 命令泵 `while { Native.waitEvents(); dispatch }`。

| 方向 | 机制 | 说明 |
|---|---|---|
| Rust → Kotlin（命令） | `Native.waitEvents()` 阻塞等；命令写进 Kotlin 的**直接 ByteBuffer**（64 KB）：`kind u8 \| pad \| len u16 \| 载荷` | kind：1 OPEN、2 CLOSE、3 touch、4 key、5 wheel、6 gesture。mm2 追加 7 text、8 clipSet、9 clipGet、10 resize |
| Kotlin → Rust（像素） | `Native.submit(ByteBuffer, w, h, stride)` | 直接 ByteBuffer，Rust 里去行跨距、alpha 置 255，放进“最新帧槽”。**不在 Kotlin 里做任何像素计算** |
| Kotlin → Rust（事件） | `sessionReady`、`stack(depth, top)`、`mark(kind)`；mm2 追加 `hints(json)`、`expectShift(px)`、`focus(bool)`、`clip(text)` | |

**命令泵不能睡**（mm1 pitfalls：后面的触摸 / 按键会全排队）。耗时手势（滑动、滚轮）放手势线程（`pf.later {}`）。

## 2. Kotlin 文件清单（`daemon/src/`）

| 文件 | 来源 | 职责 | 行数量级 |
|---|---|---|---|
| `Main.kt` | mm1 | 启动、命令泵、`dispatch` | 60 |
| `Native.kt` | mm1 + 追加 | JNI 声明 | 20 |
| `Platform.kt` | mm1 | 虚拟屏（`VirtualDisplay` + `ImageReader` 4 缓冲）、输入注入（`injectInputEvent`，`@Synchronized`，先 `KEYCODE_WAKEUP`）、tap / drag / wheel、`later` 手势线程 | 220 |
| `Stack.kt` | mm1 | `dumpsys activity activities` 解析 Activity 栈深度与栈顶，抬手后 150 / 600 ms 各查一次，深度或栈顶变了才报 | 46 |
| `Settings.kt` | **v2 + mm1 `Anim`** | 会话期间关窗口 / 转场 / Animator 动画（`animator_duration_scale` 可调）和窗口模糊；还原见 §3 | 100 |
| `A11y.kt` | v2（裁剪） | UiAutomation 连接、`windowsOn(display)`、**`imageRects`**、**`editableFocus`**、**`scrollInfo`**（容器矩形 + `ACTION_SCROLL_FORWARD/BACKWARD` 是否在动作列表里 → `can_back/can_fwd`，取自 v2 `mainScroll` 的容器部分）、**`scrollAct`**（`performAction`）。**不要**带过来 `dump`、`brief`，也不要把 `mainScroll` 里的区域边缘裁剪逻辑带来（那是 Scroll 区域用的） | 110 |
| `Scroller.kt` | **新**（思路来自 v2 的“滚轮无效容器退回”提交 7e15182） | F1 的注入通路，见 §2.3 | 70 |
| `Policy.kt` | **新**（逻辑来自 v2 `Session.allowedTop` / `launchHome` / `watchLoop`） | 白名单判定、越界拦回、根页面按返回结束会话 | 60 |
| `Clip.kt` | v2 `Platform.clipSet/clipGet/text` 抽出 | 剪贴板与文本输入 | 40 |
| `Debug.kt` | v2（裁剪） | 调试口 + 租约，给 e2e / `dev.sh` | 150 |

（`Native` 追加：`scroll(...)`、`viewerActive()`、`expectShift(px)`，见 [30-protocol](30-protocol.md)。）

不拿 v2 的 `Session.kt`（会话、输入、策略、A11y 提案、监视线程混在一个 279 行的类里）和 `Platform.kt` 里的 Kotlin 侧行 hash / `waitSettle`（那是 v2 录制器的需要，mm2 的录制走 Rust 侧或调试口截图）。

### 2.1 白名单 [GOAL 决策 3，v2 `allowedTop`]

默认白名单（IDEA 的 11 个）：

```
com.android.settings, com.absinthe.libchecker, com.sirma.mobile.bible.android, de.szalkowski.activitylauncher,
com.azefsw.audioconnect, com.android.calendar, com.miui.calculator, InfinityLoop1309.NewPipeEnhanced,
org.qpython.qpy, com.and96.aggregator_news, com.aefyr.sai
```

放在 `$MM2DIR/allow.txt`（每行一个，可含 `[popup]`、`*`），`ListApps` 返回过滤后的列表；`OpenSession` 对不在名单的包回 `Denied`。判定逻辑（v2 原文，6 行）：

```kotlin
private fun allowedTop(top: String): Boolean {
    if ("*" in allow) return true                      // 任意切 App，也可退回桌面
    val isHome = top == home
    if (top == sessPkg || top in allow) return !isHome // 会话包或名单内的包；不能退到桌面
    if ("[popup]" in allow && !isHome) return true     // 临时窗口 / 权限框 / 分享面板等非桌面覆盖层
    return false
}
```

越界时 `Policy` 把前台拉回会话包并发 `Event::Fault{Denied}`。

### 2.3 `Scroller`：滚轮优先，`ACTION_SCROLL` 兜底（F1）

1. A 的 `Input::Wheel{dy}` → `Scroller.wheel(dy)`：按 `wheel_axis(n, factor)` 注入 `AXIS_VSCROLL`（精确位移，[80-snippets](80-snippets.md) §4.3），因子按 Rust 侧认出的位移学习（`Native.expectShift` 的反向：Rust 告诉 Kotlin 实际位移，N6.1）。
2. 注入后 ~150 ms 内 Rust 没认出位移（滚轮对该容器无效）→ 对指针下的可滚动节点 `performAction(ACTION_SCROLL_FORWARD / BACKWARD)`；该节点记入“滚轮无效”集合，之后直接走 `ACTION_SCROLL`。
3. `Gesture::ScrollTo{frac}` → RecyclerView 用 `ACTION_SCROLL_TO_POSITION(row = frac × itemCount)`（`CollectionInfo.itemCount`，`[未测]` 各 App 是否暴露）；不行就按 `frac` 与当前位置之差逐步 `ACTION_SCROLL_*`，每步等位移被认出。
4. 每次滚动后（及到边状态变化时）`A11y.scrollInfo` → `Native.scroll(rect, pos, size, at_top, at_bottom, can_back, can_fwd)` → Rust 发 `Event::Scroll`。`pos/size` 优先用 `CollectionInfo` + 可见子项的 `CollectionItemInfo.rowIndex` 估算，估不出就留给 viewer 用 tile 地图范围估算（[50-viewer](50-viewer.md) §5.4）。
5. **A11y 在这里只提供容器矩形、能否滚动、位置估计，用于叠加层与是否转发越界增量，不影响编码**（规则 1）。A11y 晚到或错：滚动条位置不准、回弹没触发，画面仍然对。

### 2.2 `UiAutomation` 的限制

- 同一时刻**只能有一个持有者**：host 运行时不要跑 `uiautomator dump` / Appium。
- 用 `FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES`（值 1）连接，B 上的读屏服务不会被停掉。
- A11y 只在 `refreshHints` 里用：每 ~300 ms 取一次图片矩形，变了才 `Native.hints`；取树慢（mm1 doc：`uiautomator dump` 3.4 s，API 取单窗口树几十 ms `[未测]`）所以**不在抓帧线程里做**。

## 3. 设置还原（U8）

`Settings` 只动四项：`window_animation_scale`、`transition_animation_scale`、`animator_duration_scale`、`disable_window_blurs`。合并两边的长处：

| 机制 | 来自 | 作用 |
|---|---|---|
| 修改前先把原值写进 `$MM2DIR/restore.json`（JSON null = 原来没设置，还原时 delete） | v2 | 崩溃后还能还原 |
| 独立看门狗 `sh` 子进程（`setsid nohup`），每 0.5 s `kill -0 <host_pid>`，host 死了 1–2 秒内读 `restore.json` 还原；`restore.json` 消失 = 已正常还原，看门狗自己退出 | v2 | kill -9 也能还原 |
| 下次启动 `restoreLeftover()` 兜底 | v2 | 看门狗也没来得及时 |
| 多实例引用计数：`anim.users/<端口>`，最后一个释放的才真正还原 | mm1 `Anim` | 同时有测试实例（8201）和正式实例（8200）时，先退的那个不会把动画还原回去 |
| 正常退出（shutdown hook）和 `crashHandler` 里调 `restore()` | 两者 | — |

合并时的注意：mm1 的 `anim.users` 在 SIGKILL 后会残留，看门狗还原时要一并清掉**属于死去实例的**占用文件；还原必须幂等。

验收（N3.1）：起 host → 确认四项被改 → `kill -9` host → 3 s 内四项回到原值（脚本比对 `settings get`）。

## 4. Rust host 模块 [见 10-architecture §3 的拆分表]

### 4.1 抓帧到编码：`capture.rs` [mm1，原样]

核心设计（`Capture::take` 是帧率的关键，代码见 [80-snippets](80-snippets.md) §1）：

- `submit`：逐行 memcpy 去跨距，趁这一行（≈ 4 KB）还在 L1 里把 alpha 置 255——整屏不会被读第二遍；写进“最新帧槽”，覆盖旧帧。
- `take(last, spare, stop, wake, not_before)`：**先等有比 `last` 更新的帧，再等 `not_before`（帧率上限），最后才取**，并与 `spare` 交换缓冲（零拷贝）。所以交出的永远是此刻最新的一帧：空闲后的第一帧不会被白白多等一个间隔，限流期间到的旧帧也不会被编码。

这是 rest.md 里“合并帧约 5 fps → 54 fps”的核心，**重构时不得改动其语义**。

### 4.2 编码线程 `encode_loop.rs`

每会话一个线程。循环：`take` → `Encoder::encode(cur)` → 得到 `Encoded` → 经 `Sink` 投递 → 记 `sent_fid`、统计。静止（`encode` 返回 `None`）不发。`Resync`、调参、调试请求通过 `poke` 叫醒。

关键数字（mm1 默认）：

| 项 | 值 | 参数 |
|---|---|---|
| 帧率上限 | 60 fps（16 ms） | `min_frame_ms` |
| ImageReader 缓冲 | 4 张 | 常量，`Platform.kt` |
| 未确认帧上限 | 3 | `inflight_unshown` |
| 在途字节兜底 | 4096 KB | `inflight_kb`（新） |
| zstd 级别 | 3（PRESETS 5 / 1） | `zstd_level` |

### 4.3 会话生命周期 [mm1]

- `OpenSession{pkg, user, display, fps_cap, resume}`：`display` 按查看器物理像素（CSS × DPR）；`resume` 命中则 `Opened.resumed = true`，B 在 A 断开期间保留虚拟屏与应用（`Detached`），暂停编码。
- `Event::Foreground{at_root}`：为真时再按返回会退出应用，A 应结束会话而不是再发返回。
- `Event::Stack{depth, top}`：A 用它对齐浏览器 history。**池里页面的深度标签用“最近一次输入开始时的深度”**（`depth_in`），不是查询时的深度（mm1 pitfalls：`dumpsys` 异步，新深度常常比换页第一帧还早到）。

### 4.4 虚拟 A `va.rs` [v2，作测试工具]

host 内置一个解码画布，把发出去的帧喂给 `hj_codec::Decoder`，与 B 的 `cur` 对账。用于 `cargo test -p hj-host` 和 bench，**不进产品路径**（`feature = "va"`）。mm2 没有本地滚动，视口 = 屏幕，所以对账有效（不会重蹈 rest.md P3）。含 IMAGE 的帧用层掩码对账。

## 5. 熄屏（U8 后半）`[未测]`

mm1 pitfalls：“B 息屏后画面停了”是**未验证的假设**，虚拟屏与 `ImageReader` 在息屏后是否继续出帧没量过。N3.4 先探针：

1. 会话中 `input keyevent KEYCODE_SLEEP`（或 `cmd power`，视设备）熄屏；
2. 30 s 后注入一次点按，看是否有新帧、延迟多少；
3. 同时测 Doze（长时间熄屏）后是否停。

结果写进 `doc/probe-<设备>.md`。如果不成立，退路是**保持屏亮但调到最低亮度**（要还原亮度，纳入 `Settings` 的还原集合），不要强行绕。

## 6. 设备探针

[v2] 有 `doc/probe-motorola-motorola-razr-40.md`（在 `good-script` 分支）。N0 复制它作参考；mm2 新增探针项只有 §5 熄屏一项。
