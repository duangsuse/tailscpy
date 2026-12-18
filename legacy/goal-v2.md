> **历史文档**：开发请从 [goal-v3.md](../goal-v3.md) 开始。原 `v2/` 对应 `hj/`，其中 `codec/` → 仓库根 `hjvc/`，`proto/` → 仓库根 `proto/`，`host/src/` → `hj/src/`。

# 活镜 · 新方案（goal-v2）

> 状态：草案，待用户确认。日期 2026-12-12。
> 依据：对 `mm2`、`good-script`、`main` 三条线的读码与文档（`rest.md`、`goal-fix.md`、`mm2/doc/*`），加 `cargo test` 结果。
> **没有真机复现**（写本文时 `adb devices` 为空）。没实测过的结论标 `[未测]`。
> 与 `IDEA.md` 冲突时以 IDEA 为准；与 `mm2/doc/*` 冲突时以本文为准。

## 0. 一句话

**保留 mm2 的“A 永远是 B 某一帧的镜像”**；外壳（传输、会话、Kotlin 平台层）按清晰边界重写；codec 当判官、不与外壳同时改；滚动手感用“A 端瞬态重投影”解决，不再让 A 持有需要和 B 对齐的长画布。

## 1. 现状结论

| 线 | 模型 | 优点 | 问题 |
|---|---|---|---|
| `mm2`（WS 条带线） | 整屏差分 + 整行位移 COPY + 条带池；滚动在远端发生 | 0px 失败 0；单测 59 过；滚动帧中位 0 字节；真机基线：滚轮 p50 约 90 ms，拖动 44.6 fps | 只有 WS（页面里的 `navigator.webTransport` 路径从未在浏览器跑过）；全无损（图片字面量占 73% 字节）；返回 / 开页帧 p90 达 1.3–1.7 MB；COPY 只命中 15% 的帧；滚动手感无本地响应 |
| `good-script`（WT 滚动地图） | A 持有长画布，B 记账并对齐、A 本地滚动 | 本地滚动手感的方向对 | 单帧对不上就清空整张画布（`enc.rs:356`）；滚动区无端到端校验；到头靠 700 ms 超时；吸顶 / 底栏 / FAB 只能否决；页面识别、折叠栏、远跳未做；bench 不驱动滚动区；解码在主线程 |
| `main` / `failed` | 同上第一版 | — | 错图（`goal-fix.md` D1–D7） |

“WT 比 WS 卡”不能归因到传输层：两条线的网络路径（adb 转发 TCP vs Wi‑Fi/tailnet UDP）、查看端管线、滚动模式都不同。`[未测]`

## 2. 决策

| # | 决策 | 理由 |
|---|---|---|
| D1 | 基线用 mm2 的数据面；放弃“A 持有需与 B 对齐的持久长画布” | 坐标错 1 px 就是持久错图（goal-fix D2）；FAB / 底栏 / 折叠栏每类都要新启发式 |
| D2 | 重写外壳，**不**重写 codec | 已有两次重写丢稳定性的教训（rest.md P1）；codec 有语料基线与 golden 测试，是唯一自动判对错的尺子 |
| D3 | 外壳与滚动优化分两阶段：先做到与 mm2 等价，再加机制 | 回退时能分清是重写还是新机制造成的 |
| D4 | 传输抽象成 trait，WS 与 WT 各一个实现；默认值等同路径 A/B 后再定 | 把传输与实现的混杂拆开 |
| D5 | 滚动手感用 A 端“重投影”（瞬态显示层） | 预测错只抖一帧后自愈，不进缓存 |
| D6 | 不做：超高虚拟屏、按坐标寻址的持久画布、矢量 / 文本重渲染作为滚动方案 | FAB / 底栏锚在屏幕底是布局决定的；mm1 测过文本重渲染约 40% 节点可精确表示、误差 11.4/255 |
| D7 | 每一步都要过闸：语料 0px 失败 = 0，字节 / 延迟不劣于上一步基线（§6） | 先测量再动刀；改启发式不带报表不合并 |

## 3. 架构与边界

```
codec      纯函数：编码 / 解码 / 行哈希 / 池。不做 I/O、不读墙钟（时间由 set_time 传入）
proto      wire：消息枚举、postcard + 长度前缀、golden bytes 测试
session    编码调度、背压、输入队列、统计；只依赖 Transport trait
transport  ws / wt 两个实现（现成库：axum + wtransport；不再手写 WS / HTTP/3）
jni        窄 JNI 面：Rust ⇄ Kotlin，只传帧缓冲指针、事件 JSON
viewer     wasm（codec 解码 + proto）+ 页面；解码在 Worker
```

### 3.1 Rust trait 草图（待确认）

```rust
/// 与具体传输无关。一条有序下行流（画面数据）+ 控制 / 输入流。
pub trait Transport: Send {
    fn send_frame(&mut self, bytes: Vec<u8>) -> Result<(), Closed>;   // 有序，画面数据
    fn send_ctl(&mut self, bytes: Vec<u8>) -> Result<(), Closed>;     // 优先级高于画面
    fn recv(&mut self) -> Option<Up>;                                 // Ack / Input / Tune / Ping …
    fn stats(&self) -> LinkStats;                                     // rtt、丢包（WS 无）、队列字节
}

/// session 对 Kotlin 侧的唯一依赖
pub trait Platform: Send {
    fn open(&mut self, pkg: &str, geom: Geom) -> Result<(), PlatformErr>;
    fn latest_frame(&self) -> Option<FrameRef>;      // 最新帧槽，丢中间帧
    fn inject(&mut self, i: Input);
    fn hints(&self) -> Hints;                        // A11y 只提案：图片矩形、焦点、滚动容器
}
```

### 3.2 Kotlin 四个接口

| 接口 | 职责 | 现状来源 |
|---|---|---|
| `Capture` | 虚拟屏 + ImageReader，直接 ByteBuffer 交给 Rust | `Platform.kt` |
| `Input` | 触摸 / 滚轮 / 按键 / 文本 / 剪贴板注入，只发往虚拟屏 | `Platform.kt` |
| `A11y` | UiAutomation：图片矩形、焦点、滚动容器；只提案 | `Stack.kt`、`Platform.kt` |
| `Settings` | 动画 / 模糊开关与还原（restore.json + 看门狗，多实例计数） | `Anim.kt`、goal-v2 `Settings` |

规则：`UiAutomation` 全局只能有一个持有者，只在 `A11y` 内持有；其他接口不得直接调用它。

## 4. 阶段

### S0 测量底座（先做，也是重写的验收尺子）
- 连续滚动场景：固定速度拖动 + 甩动 + 滚轮，覆盖 Settings、NewPipe（PipePipe）、一个聊天 / 列表 App（用户待指定，先用设备上现有带列表 App 顶替）。录成带时间戳的帧序列（沿用 `e2e/` 录制器格式）。
- codec 侧重放：输出每场景字节 / 帧分布、COPY 命中率、编码耗时、0px 失败数；两次运行逐字节相同。
- 存 mm2 当前结果为基线文件（`bench/baseline/`），含真机 fps / 延迟（沿用 `mm1-device-20261122.txt` 口径）。
- **验收**：基线文件入库；重复运行结果相同。
- **阻塞**：需要真机；测试实例用 `MM2DIR=/data/local/tmp/mm2-test`、端口 8201，不碰 huoj 的 7701。
- **状态：✔ 完成（2026-12-12，提交 `S0:`）**。代码在 `v2/`（mm2 数据面原样导入）：host 录制器 `v2/session/src/rec.rs`（编码器输入帧 + 时间戳，格式同 e2e 录制器）、`v2/bench`（`hj-bench` 重放：字节 / 帧分布、COPY 命中率、0px 失败、流哈希，`--twice` 校验确定性）、`v2/bench/device.py`（真机多轮基线）。基线入库在 `v2/bench/baseline/`：12 条连续滚动 trace（Settings / NewPipeEnhanced / libchecker × wheel / fling / drag3s / canvas，4615 帧，37.8 MB，COPY 帧 40.3%，**0px 失败 0**，两次重放流哈希相同）；旧步进语料 65708.0 KB（33 ms）/ 44580.2 KB（200 ms）与 mm1 旧基线逐位一致；真机 wheel p50 61.1 ms、scroll 87.4 ms、drag3s 46.2 fps，0px 失败 0。说明见 `v2/bench/README.md`。聊天列表 App 未指定，用 libchecker 顶替。

### S1 外壳等价重写
- 按 §3 拆 crate / 模块；传输换 `wtransport` + axum（WS 与 WT 同端口）；Kotlin 按四接口重划。
- codec 与 proto 逻辑**不改**，只整理公共 API。
- **验收（全部成立才替换旧实现）**：语料 0px 失败 0；golden bytes 不变；字节 / 帧分布与 S0 基线一致；真机 drag3s fps ≥ 44.6、p50 ≤ 90 ms；`./dev.sh` 一条命令仍可拉起。
- **状态：✔ 完成（2026-12-12，提交 `S1:`）**。落地结构（`v2/`）：`codec`、`proto`（**未改**）→ `session`（`Host` / 编码线程 / 背压 / 输入 / 统计 / 录制 / 管理端点，只依赖 `Transport`、`Platform` 两个 trait，可用假平台在进程内测）→ `transport`（axum：静态页面 + 管理端点 + `/ws`；wtransport：WebTransport，同端口号，UDP）→ `host`（JNI 薄层 + `KotlinPlatform`，`libhj_host.so`）；Kotlin 按 `Capture` / `Input` / `A11y` / `Settings` 四接口拆成 `Capture.kt`、`Input.kt`、`A11y.kt`、`Settings.kt`（+ `Env.kt` 共享反射句柄）；手写 HTTP / WS / H3 全部删除。
  验收实测：**语料 0px 失败 0**（12 条 trace + 旧步进语料）；**golden bytes 不变**（`proto` 零改动，`golden_bytes` 过）；**字节 / 帧分布与 S0 基线逐字节一致**（`hj-bench` 在同一批 trace 上重放，`report.md` / `report.json` 与 S0 的 diff 为空，bench 与 host 共用 `session::presets`）；真机（Settings 540x1200，8765，同口径）wheel p50 66.3 ms、scroll 85.0 ms、drag3s fps 中位 45.0（13 轮 41.0–46.3；S0 同口径 46.2，在抖动范围内），0px 失败 0 / 通过 ≥ 600；`./dev.sh` 一条命令拉起（根目录脚本改指向 `v2/`，旧脚本为 `dev-legacy.sh`）。测试：`cargo test --workspace` 全过（含 WebTransport 回环端到端：wtransport 客户端 + 证书 hash 固定 + 0px 校验）、`viewer/test.sh`（真 session + transport + 假平台 + 无头 Chrome）过。
  与 mm2 的行为差异（均已评估）：① 删除命令管道文件 `pipe_loop`（只服务一个只读层列表，页面走 `Req::Debug`）；② 各实例共用设备上的设置状态目录 `/data/local/tmp/hj-settings`（S1 实测发现：两个实例各存一份“原值”会把动画永久记成 0，已修）；③ WS 写端改为有界队列 + 写任务（队列满 = 链路慢，编码线程在 `blocking_send` 上等，和 TCP 写阻塞同义，在途帧仍由 `MAX_INFLIGHT=3` 限制）；④ 查看器 wasm / `hj.js` 未动（解码仍在主线程，“解码在 Worker”留给后续）。WT 路径只在回环上验证；**后续改动**：白名单不再写死在 Kotlin，改读 `v2/whitelist.txt`（`daemon/run.sh` 推到 B 的 `$MM2DIR/whitelist.txt`，Rust 侧 `Host` 在开会话前校验）；`./dev.sh` 默认**开发模式**（host 启动参数 token=`dev`：不验令牌、不监听 Tailscale 网卡、页面经 `GET /info` 得知后自动连接），`HJ_AUTH=1` 才是令牌模式；真机 WT 需要 tailnet / 同网段（S5）。

### S2 有损图片 + 运动降质
- A11y 图片矩形提案 → 像素确认（`is_photo`）→ JPEG；有损像素不参与 hash 与校验，登记为唯一 0px 例外。
- 滚动中低质量、停稳后对整张图补发一次高质量（顺带消除逐行露出的接缝）。
- A 端图片解码走 `createImageBitmap` 直接画，不读回像素。
- **验收**：图片多的 App（calendar、NewPipe、bible、sai）总字节降 ≥ 10%，其他 App 不增 > 1%；非图片区 0px 失败 0。默认值由用户看表确认。
- **状态：✔ 完成（2026-12-12，提交 `S2:`；在 S3 之后做）**。与计划的差异（都为保 0px 账）：① **提案只看像素**，不用 A11y——v2 的 A11y 没有 UiAutomation 图片矩形，而 UiAutomation 全局只能一个持有者、会与同机其他实例冲突；照片块判定（16×16，颜色多且偏离两主色线段）+ 4 连通 ≥ 12 块，文字 / 渐变 / 小图标不会进；② **A 不用 `createImageBitmap`**：JPEG 在 wasm 里用 jpeg-decoder 标量路径解进帧缓冲，B 用同一解码器把自己的操作流再解一遍（**镜像**，懒建：会话里第一次发 JPEG 才建），帧哈希取镜像的——有损像素经 COPY / 池 / 历史帧怎么流转都不用另记掩码，A 端 0px 校验仍逐位成立；③ 「非图片区 0px」由**守卫**构造保证：每帧镜像对真值，照片区以外有差就当帧补无损字面量。线上 `LIT` 编码器 id 4，不带 JPEG 表（两端按质量现场生成，省 12%）。停稳补发：静止 300 ms 后对块误差仍大的块补 q85。默认 `lossy_q=60, refine_q=85` 由用户看表拍板。
  验收实测（`v2/bench/baseline/s2-20261212/README.md`）：16 条 trace 32,436 → 27,117 KB（NewPipe **−34%**，ActivityLauncher −1.7%，Settings / libchecker 0），失败 0，两次运行一致；旧步进语料 200 ms：calendar −32%、NewPipe −21%、sai −21%，**bible 0%**（这套语料里是纯文字页，没有照片），其余 App ≤ +0.1%。真机 NewPipe 开 q60：drag3s 58 fps（关 58.7），首帧延迟 +7~30 ms；Settings 不受影响。

### S3 列格匹配（先离线消融，有数再合）
- 位移投票、COPY、入池的单元从“整行中间带”改为“行 × 固定列格”（暂定 8 格；纵向滚动不改变 x，列格天然跨帧对齐）。
- 目标：FAB / 头像 / 晚到缩略图只弄脏自己那几格。性质不变：猜错只是不命中，不出错图。
- **验收**：语料消融表中 COPY 命中率与总字节不劣于 S2；Settings / NewPipe 连续滚动场景的字节有下降。无收益则不合并（“结论是不启用”也算完成）。
- 已知做不到：半透明底栏下的内容每帧仍是字面量。
- **状态：✔ 完成（2026-12-12，提交 `S3:` 02f703c 起）**。顺序与计划不同：S2 还没做，S3 先合，对照组是 S1（字节与 S0 逐条一致）。默认开的机制：`cell_copy`（列格匹配：左右边缘各 1 格 + 中间带 8 格，整行投票优先、逐格投票兜底，每格连续匹配 ≥ 8 行才 COPY）、`block_copy`（残差矩形横向平移 COPY，治 Settings 邮箱卡片跑马灯）、`delta_lit`（字面量 = zstd(目标 − 当前帧缓冲)，新增 `Lit::ZstdDelta`，按查看端能力开）、`lit_try_both`（图片类字面量两种编码取小）；`approx_milli`（近似 COPY）默认关。参数全在 `doc/PROTOCOL.md` 参数表。
  验收实测（报表在 `v2/bench/baseline/s3-20261212/`）：16 条连续滚动 trace（S0 的 12 条 + ActivityLauncher 4 条）**60,841 → 32,436 KB（−47%）**，0px 失败 0，`--twice` 流哈希相同；S0 那 12 条 37,831 → 23,521 KB（Settings −62~−69%、libchecker −46~−61%、NewPipe −4~−17%）。旧步进语料 33 ms 65,708 → 62,435 KB、200 ms 44,580 → 41,184 KB（0px 通过；首版报表写的 62,474 / 39,394 是 ablate 补上 `cell_vote` 字段之前跑的，已用当前代码重出更正）。滚动中平均下行：Settings 1.3–1.5 → 0.40–0.56 Mbit/s，libchecker 1.3–1.8 → 0.63–0.75，ActivityLauncher 4–6 → 1.5–2.5（剩余约 60% 是图标边缘 ±1 的抗锯齿差异，无损做不掉）。PC 编码 Settings drag3s 平均 572 → ~640 µs。
  真机（8201，Settings，提交 6f49825）：drag3s **59.3 fps**（10 轮 58.9–59.9）、wheel p50 64.9 ms、scroll p50 90.4 ms、0px 失败 0。合并时曾测到 cell_copy 开比关低 ~10% fps（39 vs 44）：根因是 session 的帧率上限按“上一帧编码**结束** + 16.7 ms”节流，编码耗时被叠进帧周期再被 60 Hz 采集量化，一半采到的帧在槽里被覆盖；改成按“开始编码”节拍的令牌桶后开 / 关都是 ~59 fps。scroll 开 / 关交替 3×3 轮中位 92 vs 91 ms，无差别；今天两种模式都在 ~91 ms，略高于 S1 那天的 85.0（主要是 App 响应），记为环境差异 `[未定论]`。
  另修两个真机卡死（与 S3 无关、单独提交）：背压等待不响应整屏重发请求（8bfb880）；滚轮注入手指死循环（93b844c）。

### S4 重投影滚动手感
- A 自己算惯性，只给 B 发精确的滚动增量（滚轮注入位移确定，B 不做甩动）。
- A 立即把滚动区已有像素按“未确认增量”平移显示：tile 地图里有的行直接贴（往回滚即时、零流量），没有的行在前沿露占位。B 每帧带内容原点（帧头已有），A 据此把残差收回到 0；到边停住时残差回落即回弹。
- 跟着动的区域取自 B 上一个滚动帧的 COPY 矩形（像素事实），不依赖 A11y。
- 点击带上 A 预期原点，B 按实际原点修正 y，内容对不上则拒绝。
- 预测只是显示层，不进任何缓存、不进 hash 账。
- **验收**：视口 ≠ B 采集位置时，A 合成画面与 B 真值比（goal-fix R7）；往回滚段下行字节 ≤ 去程 5%（Settings、NewPipe、聊天列表）；FAB / 底栏场景无持久错图；滚动期间主线程单帧 < 8 ms。
- **状态：◐ 第一版（2026-12-12，提交 `S4:`，只做滚轮）**。偏移 = 自适应增益 × 最近 80 ms 的在途滚轮位移（到头时增益 → 0，自然回弹），滚动带取自 COPY 矩形。实测：主线程单帧最大 5.9 ms ✔；显示滞后 −30~50% ✔；离线 R7 平移行逐位相同 65–96% ✔（瞬时）；**往回滚 ≤ 去程 5% ✘**（回程残差是跑马灯 / 图标 ±1 / 过度滚动拉伸等内容本身的变化，属 codec 近似匹配问题）。未做：拖动惯性、点击原点修正、前沿 tile 地图回填。报表 `v2/bench/baseline/s4-20261212/README.md`。

### S5 传输 A/B（可提前到 S1 之后，因为有了 Transport trait）
- 同一条 tailnet 路径、同一语料、同一场景，WS vs WT 比 fps / 延迟 / 卡顿。
- 退化 > 10% 则不默认 WT。WT 的预期收益：输入走独立流不排在大帧后；精修切片各用一条流可取消。
- 页面必须是安全上下文（localhost 或 https）才有 WebTransport。
- **状态：✔ 完成（2026-12-12，提交 `S5:`）**。同一 Wi-Fi 路径（razr 无 Tailscale，经用户同意测试实例临时多绑 Wi-Fi 地址，测完恢复）上 A/B：drag3s fps 持平（59.3 vs 59.55），首帧 p50 互有胜负（wheel −7%、scroll +7%），**p90 WT 差 11–27%** → 按规则**默认 WS**，`transport=wt` 手动开。顺带修了页面 WT 分支用错 API（`navigator.webTransport` 不存在 → WT 从没在浏览器跑过）与 O(n²) 拼包。报表 `v2/bench/baseline/s5-20261212/README.md`。

## 5. 规则

1. 像素为真，A11y 只提案；A11y 晚到或出错只损失省流，不出错图。
2. 编码器只发“已验证等于 cur”的操作；唯一例外是有损 IMAGE，需登记。
3. codec 不读墙钟、不做 I/O；时间由 `set_time(ms)` 传入。
4. 参数全进参数表，改默认值要先有报表。
5. 一个任务一个机制，验收必须是命令加预期输出，不用“肉眼看到”。
6. 正确性证据只能是“A 合成画面对真值”，不能是“A 与 B 当前帧一致”。
7. 不用放宽阈值修“认不出位移”：认不出就拒绝，退回整屏差分。
8. 重写与机制改动不在同一提交；任一步退化则回滚该步。
9. 共用设备规则：驱动租约、不重启别人的 host、浏览器只碰标题带“活镜”的后台标签页。
10. 任一问题连续 3 次尝试失败就停下，写 stuck 记录再问用户，不继续堆机制。

## 6. 过闸指标（沿用 mm2 §6，数字是 mm2 基线 / 目标）

| 指标 | 基线 / 目标 |
|---|---|
| 逐帧 0px 失败 | 0（有损图片矩形除外） |
| 画面静止时下行 | 0 |
| 稳态每帧下行 | ≤ 30 KB（mm1 实测 4.1–9.7 KB） |
| 滚轮 / 拖动首个变化帧 p50 | ≤ 90 ms（mm2 基线 88.5 / 93.3） |
| 拖动 fps | ≥ 44.6（mm2 基线）；目标 ≥ 50 |
| 语料总字节（33 ms 时钟） | 65,708 KB（mm2 基线）；S2 之后应下降 |
| 可复现 | 同输入两次输出逐字节相同 |

## 7. 风险

| 风险 | 缓解 |
|---|---|
| 外壳重写丢掉隐性行为（首帧 RESET、背压、租约） | S1 验收含真机 e2e + `mm2` 已有 e2e 场景；mm2 的 `N0.6 修复` 提交说明作为清单 |
| 现有语料是分步截图，COPY 只命中 15%，评不了滚动 | S0 补连续滚动录制 |
| 重投影的预测与 B 实际位移有偏差 | 预测只是显示层；每帧按内容原点收回残差；点击按实际原点修正 |
| 有损图片误判（文字被当图片） | 像素确认 + 只对 A11y 提案矩形生效；非图片区 0px 作为闸 |
| WT 在 tailnet 上不可用 / 不稳 | WS 保留，帧格式相同；S5 A/B 之前不改默认 |
| 工期被“重写”吞掉 | 外壳等价有明确验收与时间盒；超时先停下评估 |

## 8. 待用户确认

1. 聊天列表用哪个 App（包名）。未指定前先用设备上现有带列表 App。
2. 是否把 codec 也纳入重写。本文假设**不**纳入；若要纳入，现有 codec 测试和语料基线作为新 codec 的验收条件，且不与滚动机制同时改。
3. §3.1 / §3.2 的接口草图是否认可，认可后再动手。
4. 真机：接上 razr 40，并确认可用测试实例（8201）。

## 9. 实践经验（并入自 `~/app_hj` 的 CLAUDE.md 与 `algo/handover-compress.md`，2026-11-17/18 的真机结论）

> 来源是旧仓库 `~/app_hj`（mm1 的上游）。条目标注“已验证”的是当时真机 / 语料实测；未标的是别人的结论，我这次没复测。
> **codec 与 mm2 逐行相同**（enc/dec/tile/hash/ops/xform 六个文件 diff 为 0），所以下面的数字可直接当 mm2 的旧账。

### 9.1 设备与采集
- razr 40 上 `screencap` 抓虚拟屏**只有黑帧**（368x194 单色 PNG）；语料只能抓物理屏（1080x2640 含状态栏）。多屏时 `screencap` 必须带 `-d <内置屏 SF id>`。虚拟屏被重建时 SF id 会变，旧 id 返回文本 `Display Id … is not valid`——抓图失败要重取 id。（已验证）
- 启动 App 必须用**显式组件名**（`cmd package resolve-activity --brief -c android.intent.category.LAUNCHER 包`）；`am start -a MAIN -c LAUNCHER -p 包` 对 Bible、ActivityLauncher 报 `unable to resolve Intent`，曾把整段语料采成纯黑。（已验证）
- 冷启动慢的 App（NewPipe）会被“上一个 App 的静止画面”骗过：`launch()` 后要等前台是目标包再采。（已验证）
- **低熵画面（颜色数 ≤ 8 或熵 < 0.1 bit）必须汇报，不许静默吞掉**：常见原因是 App 没拉起、FLAG_SECURE、在根页面按返回退出、虚拟屏被重建。
- ActivityLauncher 的列表项会启动任意 App，只允许点顶栏 / 底栏。别在 App 里盲点第二下（曾点进移动网络页里不明控件）。
- 白名单的 `com.android.calendar` 是 MIUI 版，在 razr 上启动即崩（`ClassNotFoundException: miui.os.Build`），语料用 `com.google.android.calendar` 代替。
- 注入输入要开“开发者选项 → USB 调试（安全设置）”。动画缩放被脚本临时改成 0 / 20，异常退出后手动 `adb shell settings put global window_animation_scale 1.0`（另两项同理）。
- 设备内存紧（7.1/7.5 GB、swap 2.8 GB）会拉低 fps，这是 mm2 基线 44.6 fps 低于 rest.md 记的 54 的嫌疑项，`[未测]`。

### 9.2 编码器
- **模拟时钟会骗人**：同一份语料 33 ms 时钟 → 65.7 MB，200 ms 真实节奏 → **44.6 MB**；且 200 ms 下关掉精灵池涨到 73.6 MB（**+65%**）。“页面稳定 ≥ 120 ms 才登记整页”在 33 ms 时钟下被压掉，字节虚高 32%。**报表必须同时给两种时钟**（`HJ_STEP_MS=200`；参考实现 `--clock`）。整页缓存（返回上一页）是下行设计里最值钱的一块。
- 消融（786 帧，33 ms）：关滚动检测 75.85 MB、关精灵池 73.57 MB、只留 FILL/LIT 89.44 MB、zstd-19 55.41 MB（但中位 33.6 ms / p90 325 ms，不能上）。
- 字面量占 97.5% 字节、文字占列表类页面的 62–94%；Bible 是反例（无损比 x264 大 53%）。
- 开动画一次转场 1.69 MB、关动画 92 KB：**关动画是零代码、收益最大的一项**（所以 `Settings` 接口的还原看门狗不能省）。
- 位移匹配只用中间带 `[40, w-40)`：右边缘的滚动条 / 渐隐会破坏整行哈希；纯色行必须挡掉（≥ 8 色才能投票）。滚动条**淡入淡出**每帧像素都不同，搬不了，只能当残差。
- 块级运动单独用会让矩形太碎（Settings 滚动帧 3489 → 5433 B，COPY 4612 个）；现用“整行平移先上，残差再用块级补漏”。S3 列格匹配要警惕同一个坑，消融表里要看 COPY 个数。
- 池命中收益小：A11y 节点精灵 −5.4%、纯像素 XY-cut −0.5%；跨 App 持久池只省 4%（ActivityLauncher −33% 是例外）。S2 的图片提案别指望超过这个量级的“池”收益，收益来自有损。
- 帧哈希 = 行哈希折叠，不是 `hash64(整帧)`；FRAME_REF 命中后还要全帧比较，碰撞不会出错图。
- 滚动 B/行：Bible 位移稳定 −40 px 时 98.5% 像素精确平移、77 B/行 → 60 fps × 40 px ≈ 2 Mbit/s；越界拉伸 / 章节尽头 476–1200 B/行（10–23 Mbit/s）。

### 9.3 试过没走通（带证据，别重做）
1. **α 遮罩 + 合成公式**：Settings 84% 精确，Material 应用只有 1–2% 精确、82–88% 只差 ±1；整数分步取整、移位、小数 D 都试过，最好仍有 10% 颜色未命中。偏差是字形自身的确定性属性，不去逆向公式。
2. **字体同步（FreeType 复现屏幕字形）**：扫字重 / 字号 / 亚像素相位 / hinting，最优平均误差 11.4/255，**无匹配**。没查 Skia hinting 标志、变体轴映射、SkMaskGamma LUT；还要 A 端有比特一致的栅格化器。高回报高风险，与 D6 一致不做。
3. **DIM（弹窗 scrim）**：scrim 压暗因子 0.4037 不在 8 位网格上，必须 16 位权重 `(b·F + c·(65536−F) + 32768) >> 16`。弹窗帧 30035 B → 2931 B，收益真实，但 mm2 没移植；是否做放 S3 之后评估。
4. **JXL**：同样大小、编码快 5 倍，但 Chrome 154/157 不原生解，要 WASM。
5. **scrcpy 镜像我们的虚拟屏**：`display_id=` 只得到黑帧，不能同屏并排对比。
6. `disable_window_blurs` 在 HyperOS 上无效（毛玻璃没测）。

### 9.4 B 端工程
- **Kotlin 命令泵不能睡**：命令线程一阻塞，后面的触摸 / 按键全排队。滚轮 = 按住的手指 + 8 ms 定时器追目标，80 ms 无事件抬手；点按 / 滑动在专门的手势线程排队；会注入的方法都 `@Synchronized`。
- `InputManager.getInstance()` 在 app_process 里 NPE，要用系统上下文 `getSystemService`。隐藏 API（VirtualDisplay、InputManager、UiAutomation）走反射，android.jar 取 SDK 35。
- `com.miui.powerkeeper` 会向进程发 SIGTERM，B 上的守护进程曾在两次测试之间无日志消失（时间吻合，未证实）。测试前先重启 host。
- 延迟分段（razr 40，mm1 构建）：**ImageReader 回调（App 响应 + 合成）占 5.7–72.6 ms，是绝对主导项**；我们的管线只占约 3 ms（A 端解码 1.1 + B 端编码 2.8 + 抓帧 1）。所以延迟优化优先看 App 侧与注入，不是 codec。只统计“回调晚于注入”的帧（在途旧帧不消耗这次输入）。
- 每帧固定开销（比较 + 哈希 + 镜像）≈ 2.2 ms；B 手机 zstd-3 整屏文字页 5.5 ms / 116 KB，WebP-ll 196 ms / 59 KB（不能上）。
- 断线重连：令牌按设备持久化（`$HJDIR/token`），否则自动重连一直握手失败；host 只允许一个连接（新的顶旧的），顶掉前先发 `Session{Ended}`，A 收到就不重连，否则两边互相踢。
- A 端内存：池硬上限 96 MB + tile 地图 32 MB + 历史环 4 帧 → WASM 约 140 MB 稳定（30 s 连续滚轮不涨）。
- 服务绑回环 + Tailscale 网卡，不得 0.0.0.0。razr 40 没装 Tailscale 时只走 WS。
- 测试实例另用目录与端口（本仓库约定 `MM2DIR=/data/local/tmp/mm2-test`、8201），同端口新连接会顶掉用户的会话。
- shell：zsh 不对变量分词（`for p in $pids`、`ZIG="a b"; $ZIG` 都不行，用函数或 `${=var}`）；`pkill -f` 的模式出现在同一条命令文本里会匹配到自己的 shell（exit 144）。
- 0px 的定义是帧缓冲字节；canvas 到屏幕的缩放 / 色彩管理不在保证内。A 端解码用 `createImageBitmap(..., {colorSpaceConversion:'none'})`，canvas 按设备像素 1:1。

### 9.5 参考实现（`ref/`）
- 旧 `codec.py` 已按 mm2 现行操作码重写、精简为 `ref/codec.py`（~380 行）+ `ref/eval.py`：只留 FRAME_REF / COPY / SPRITE_REF / LIT(zstd) / FILL / RETAIN / DROP；砍掉 WebP、字形（7/8/9）、DIM（10）、A11y 精灵（旧 REG 5）。用途：规格 + S2 / S3 的离线消融沙盒（先在这里量，再动 Rust）。
- 它**不追平 Rust 的字节数**（无多位移、边缘带 COPY、画布、xform）；它的判据只有“逐帧 0px + 两次运行流哈希相同”。
- 一键：`ref/eval.py --selftest`（合成滚动场景，免真机免语料）；真语料 `ref/eval.py ~/corpus/razr-20261117 --twice`。
- 实测（2026-12-12，33 ms 时钟，786 帧）：全部 0px 通过，两次运行流哈希相同；**73.1 MB**（Rust mm2 基线 65.7 MB，差在多位移 / 边缘带 COPY / 画布 / xform）；COPY 1183 段、SPRITE_REF 893 段、FRAME_REF 91 帧；Python 编码 112 s。存档 `ref/baseline/razr-20261117-clock33.txt`。表里的“PNG”只算有变化的帧，所以占比与 Rust 的 27.4%（分母含静止帧）不能直接比。200 ms 时钟 `[未测]`。
- 没做与 Rust 的互解码交叉验证（Python 流喂 Rust 解码器）`[未测]`；线格式一致目前是读码结论。
- 语料 `~/corpus/razr-20261117/` 含 11 个 App 的帧（PNG 共 242 MB，含账号 ID / Wi-Fi 名，**不要提交**）。
