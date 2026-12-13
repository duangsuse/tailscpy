# 60 · bench、e2e 与回归闸门

规则 7：**先测量再动刀。** mm2 的每个编码器 / 协议改动都要能在三层测试里各过一遍。

## 1. 三层测试

| 层 | 命令 | 需要设备 | 测什么 |
|---|---|---|---|
| 单元 | `cargo test --workspace` | 否 | 0px 往返（`codec/tests/{roundtrip,tile}.rs`：滚完 60 行后长截图逐像素等于原页面）、协议往返与 golden bytes、host 行为（会话 / 背压 / 调参 / 层列表，`host/tests/server_e2e.rs`） |
| 免真机回归 | `viewer/test.sh` | 否 | 假 B 端 `mock_b`（真握手、真编码、真走 WS）+ 无头 Chrome + `e2e/run.py --auto calc`：整条客户端链路（页面 → WASM → 解码 → canvas → 报告） |
| 真机 | `e2e/run.py --port 8201 --app <包> --auto wheel\|scroll\|fling\|back\|canvas\|calc` | 是 | 输入 → 首个新帧的延迟分段、逐帧 0px 校验、tile 地图对账、长截图视口对账 |

一键：`./check.sh`（单元 → 构建 → 免真机回归）；`./check.sh <序列号>` 再加真机（起 8201 测试实例，**不碰 8200**）。

两条护栏 [mm1]：真机 e2e 如果只收到 < 100 帧，**判失败**（App 没起来，“0px 通过”是空跑）；`TMPDIR` 放磁盘。

## 2. 语料

| 语料 | 位置 | 内容 | 用途 |
|---|---|---|---|
| mm1 语料 | `~/corpus/razr-20261117`（也有 `xiaomi-20261117`） | 11 个 App / 786 帧 / 1080×2640，设备 PNG + A11y XML；随机游走（点按 / 滑动 / 返回 / 滚动 / 恢复），**换页帧占比高，与真实使用不同** | `corpus` / `ablate` 离线基线；N0.5 的 mm1 基线 |
| 真机场景 | `e2e/run.py --auto` 的 `calc / wheel / scroll / fling / back / canvas` | 脚本化交互 | 延迟与 0px |
| goal-v2 录制用例 | [v2] `e2e/cases/<包名>.jsonl` + `<用例>/NNNN.png`（当前 `goal-v2` 分支的 `e2e/cases/` 里有） | 人工录制的确定性操作序列：libchecker、sai、settings、aggregator_news、audioconnect… | N8.1：转成 bench 的 trace 格式，补“真实节奏”场景 |
| 带时间戳的连续录制 | N8.1 新做 | 原始帧 + 输入序列 + 每帧时间戳（可选 A11y） | bench 用**真实时钟**重放，这是测池和整页登记的唯一正确方式 |

**时钟规矩**（mm1 doc 10）：用每帧固定 33 ms 的模拟时钟喂编码器，`page_stable_ms` 几乎不触发，精灵池的贡献被低估（12% vs 真实节奏 65%）。**任何关于池、整页登记、返回缓存的结论，必须用 ≥ 200 ms/帧的间隔或真实时间戳。** 报表里要标注用的是哪种时钟。

## 3. 报表格式（`bench` 输出，一行一个 App，一行总计）

```
app                         frames  bytes_total  b/frame_p50  b/frame_p90  enc_ms_p50  enc_ms_p90  copies%  pool%  img_B   0px_fail  clock
com.android.settings          118      1.2MB        3.1KB        28KB        1.9         6.2         23       31     0       0         200ms
…
TOTAL                         786     41.0MB        0.7KB       118KB        3.0         9.1         …        …      …       0         200ms
vs-baseline(mm1-<日期>)                -0.0%         ±0          ±0          +0.1        +0.2
```

| 列 | 含义 |
|---|---|
| `bytes_total` | 下行字节（帧消息总和） |
| `b/frame_p50/p90` | 每帧字节分位数 |
| `enc_ms_*` | 编码耗时分位数（本机；真机另测） |
| `copies% / pool%` | 命中 COPY / 池的行占脏行比例 |
| `img_B` | IMAGE 字节（N5 之后） |
| `0px_fail` | 逐帧对账失败数（**必须 0**；含 IMAGE 的帧用层掩码对账） |
| `clock` | 模拟时钟 or 真实时间戳 |
| 末行 | 与基线（`bench/baseline/mm1-<日期>.txt`）的差 |

输出到 `/tmp/mm2/bench/<时间戳>-<标签>.txt`，要留基线的拷到 `bench/baseline/`（入库，文本）。

## 4. 回归闸门（`bench/gate.sh`）

一个改动（任何改 `codec/`、`host/encode_loop`、`proto/` 的提交）要合并，`gate.sh` 全绿：

| 检查 | 阈值 |
|---|---|
| `cargo test --workspace` | 全过 |
| `viewer/test.sh` | 全过 |
| 语料 bench `0px_fail` | = 0 |
| `bytes_total` 相对基线 | 不增 > 1%（除非改动本身声明要换字节换别的，并在提交信息里写） |
| 任何单个 App `bytes_total` | 不增 > 3% |
| `enc_ms_p50` | 不增 > 0.5 ms |
| 真机（有设备时）：Settings 拖动 3 s | fps ≥ 50，`0px` 失败 0 |

N0.5 之后，每个任务块的“确认”里都带一次 `gate.sh` 的输出摘要。

## 5. 消融

同一份语料下逐个关特性，看每个特性对**下行字节**和**编码耗时**的实际贡献。mm1 的 `ablate` 示例已经做了这件事（关整行搬移、关池、关边带、`zstd` 级别、`xform`…）。mm2 的消融开关就是参数表里的开关（[20-codec](20-codec.md) §3），**不要为消融另造一套开关**：

| 消融项 | 参数 |
|---|---|
| 整行搬移 | `motion=0` |
| 池 / 整页登记 | `pool_mb=0` / `page_stable_ms=0` |
| 边缘带搬移 | `edge_copy=0` |
| 图片可逆变换 | `xform=0` |
| 图片有损 | `img_lossy=0` |
| 位移算法 | `motion_algo=0/1` |
| 位移先验 / 按住 | `shift_hold_ms`、`hint_shift` |
| Palette | `palette_on` |
| zstd 级别 | `zstd_level=1/3/9/19` |

消融表的格式：每行一个开关，列 = 总字节变化、文字字节变化、图片字节变化、编码 ms 变化、`0px_fail`。“无收益候选项凭消融数据砍掉”（GOAL M5）。

## 6. 网络模型（U9：300–800 KB/s）

[v2] `bench/src/netmodel.rs`（86 行）：下行单队列（带宽串行化）+ 单向延迟 rtt/2 + 带 seed 的确定性抖动，全程整数微秒，不读墙钟。N8.2 把它复制进 `bench/`，在 bench 里对每帧算“到达 A 的时间”，输出：

- 每个场景的**点按 → 画面更新**延迟分位数（300 / 500 / 800 KB/s 三档）；
- 发送队列峰值字节；
- 因背压被丢的中间帧数。

回答 U9 的唯一依据是这张表加一次真机 Tailscale 实测，不是 localhost 的数字。

## 7. 与 scrcpy 对比

[v2] `cmp-scp/`（`relay.py`、`dec.js`、`index.html`，原样复制进 `mm2/cmp-scp/`）：把同一场景用 scrcpy 的 H.264 流跑一遍，比较下行字节和端到端延迟。也可用 [v2] `bench/src/x264.rs`（126 行）在 bench 里离线估 H.264 字节。N8.3 出一张“mm2 vs scrcpy”表：同场景、同带宽模型。

## 8. e2e 工具（各取所需）

| 工具 | 来源 | 位置 | 说明 |
|---|---|---|---|
| `run.py` | mm1（`/home/aa/app_hj/e2e/run.py`，不在 huoj 仓库） | `mm2/e2e/run.py` | 无头 Chrome + 自动脚本 + 逐帧 0px + 延迟分段，`--port --app --auto --w --h --dpi` |
| 录制器 / 回放 / 草稿恢复 | v2 `e2e/recorder.mjs`、`replay.mjs`、`lib/*.mjs` | `mm2/e2e/rec/` | 经调试口（7702）驱动；`lib/host.mjs` 的租约客户端原样用 |
| 用例格式 | v2 `e2e/README.md`（jsonl v2：行号即步骤，事件键，逐步 ignore） | `mm2/e2e/rec/README.md` | 只复制格式说明，不复制 PNG |

**驱动设备前必须取租约**（[70-tasks](70-tasks.md) §1.4）。

## 9. e2e 用例给人旁观（F3）

**用例（`e2e/cases/*.jsonl`）的目的**：让人看动态、核对行为。所以回放不是“跑完比几张截图”，而是**在浏览器里能看直播，并且按动态核对**。

### 9.1 直播

| 方式 | 做法 | 何时用 |
|---|---|---|
| **A. 测试标签页就是直播页** | 回放驱动的是一个真实的查看页（`viewer/web`，URL `?auto=` 或由 `replay.mjs` 经 CDP 驱动），页面本身就在画 B 的动态；用户随时点开这个标签就能看。页面顶部叠一条回放进度条：`步骤 3/7 · 点按 · ✓`，失败步骤标红并停住 | 默认。用 chrome-devtools 开页面时仍 `background: true`，**不抢前台**，用户自己切过来看 |
| **B. `/live` 旁观流** | `GET /live?t=<token>`：host 内置虚拟 A 解码当前画面，MJPEG ~10 fps，**只读，不占 `ctl`，不会顶掉正式查看端**。用户在另一个标签 / 另一台设备上直接打开它 | 用户已经开着正式查看端、或想在手机上看时。host 只允许一个正式连接，所以旁观必须走这里，不能再开第二个查看页（会互相顶掉） |
| C. 录屏留档 | 回放时 `screencast_start`（chrome-devtools）存 webm 到 `/tmp/mm2/e2e/<用例>-<时间>.webm` | 无人在场时的事后旁观 |

要点：

- **节奏**：默认**按录制时的时间戳回放**（`jsonl` 里每步的相对时间），不加速；`--fast` 才压缩间隔（只用于 CI 式批量跑，此时不保证好看）。
- **不顶掉用户**：回放前查 `lease_info`，有正式查看端连着就**不开新查看页**，改用 B 方式或等待；租约规则不变（[70-tasks](70-tasks.md) §1.4）。
- **停住等人**：失败时页面停在失败那一帧，不自动关标签，直到用户或脚本显式释放租约。

### 9.2 动态核对（不只截图）

每一步除了“等变化 → 等静止 → 截图”，还记录这一步期间 B 与 A 的**动态轨迹**，回放时对比：

| 记录项 | 来源 | 判据（容差写在用例的 `tol` 里，默认如下） |
|---|---|---|
| 帧序列：每帧 `(t, fid, 变化行数, 位移 shift, 字节)` | `FrameStat`（host `/stats` 的 frames_json） | 步内帧数 ≥ 录制的 70 %；**最大帧间隔 ≤ 录制的 2× 且 ≤ 120 ms**（滚动步）；总字节 ≤ 录制的 1.3× |
| 位移序列 | `FrameStat.shift` | 累计位移与录制相同（±2 px）；方向序列一致（不出现录制里没有的来回抖） |
| 静止时间：最后一次变化到画面静止 | 页面 | ≤ 录制的 1.5× + 100 ms |
| 叠加层事件：滚动条出现 / 回弹开始结束（F1） | `__hj.overlays()` | 到边步骤必须出现回弹；非到边步骤不得出现 |
| 0px | `__hj.snapshot()` 对 B 真值，按层掩码排除 `lossy-image` | 失败数 = 0 |
| 终态截图 | 同 v2 | 差异比例 ≤ 用例阈值（仍保留，作为最后一道） |

录制时同样写这条轨迹（`jsonl` 每步追加一个 `trace` 字段，旧用例没有 `trace` 就只做终态比较并警告）。轨迹文件大的话落到 `<用例>/NNNN.trace.json`，jsonl 里只存路径。

### 9.3 报告

回放结束输出每步一行：`✓/✗ 步骤 | 帧数 录制/回放 | 最大帧间隔 | 位移累计 | 静止时间 | 字节`，失败行写**哪一项**超了容差。同时把 webm 路径与（若开了）`/live` URL 打在最后一行。
