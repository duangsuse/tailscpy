> 这里保留 v2 设计记录，旧路径和计划不是现状。当前入口见 [README](../../README.md)、[goal-v3](../../goal-v3.md) 和 [协议](PROTOCOL.md)。

> **S1 之后的结构以 [goal-v2.md](../../legacy/goal-v2.md) §4 的 S1 状态为准**：host 已拆成 `session`（编码调度 / 会话 / 管理端点）+ `transport`（axum + wtransport）+ `host`（JNI 薄层），Kotlin 按 Capture / Input / A11y / Settings 四接口拆；本目录其余文档是 mm2 时期写的，涉及“手写 HTTP / WS / H3”“`server.rs`”“命令管道”处已过时。

# mm2 · 活镜重建（给执行者 Sonnet high）

把 B（Android 设备）上单个白名单 App 的虚拟屏，传到 A（浏览器 / 手机浏览器），并把 A 的点按 / 滑动 / 滚轮 / 按键 / 返回注入回 B。
目标链路：Tailscale 300–800 KB/s，文字和 symbolic 图标逐像素锐利，图片有损，滚回见过的内容不重新下载。

**mm2 = mm1 的数据面 + goal-v2 里验证过的零件 + 复用库。** 不是 goal-v2 的修补，也不是从文档重写。

## 先读这三条

1. **从能跑的东西出发，一次加一项，每项附一个数字。** 起点是 mm1（`/home/aa/app_hj/mm1`，Settings 拖动约 54 fps，逐帧 0px，稳态每帧 4–11 KB）。goal-v2 靠“从文档重写”把原本稳定的投屏弄丢过（[rest.md](../../rest.md) P1）。
2. **一个任务只做一个机制，验收必须能自动判对错。** “肉眼看到”不算验收（rest.md P2）。
3. **没有 bench 表不改编码器启发式。** 认不出就拒绝、退到字面量，不放宽阈值（rest.md §1.3）。

## 三个必保特性（2026-11-22 追加，验收见 [00-overview](00-overview.md) §7）

- **F1 滚动手感**：Settings、NewPipe 往回滚丝滑；A 端画滚动条和边缘回弹；`ACTION_SCROLL` 通路；这些**不受底部导航、搜索栏、折叠标题栏影响**。它们是 A 端叠加层 + B 端注入，**不是**视口与采集头脱钩，所以 D1 不变。
- **F2 WebUI 用 mm1 版本**：页面布局、面板、`lil-gui` 都沿用 mm1，可调参数只露出 6 个常用项，其余折叠（[50-viewer](50-viewer.md) §5.5）。
- **F3 e2e 用例给人旁观**：回放按录制时的节奏跑，浏览器里能直播；核对看**动态**（帧序列、位移、帧间隔），不只看截图（[60-bench-e2e](60-bench-e2e.md) §9）。

## 读什么、按什么顺序

| 顺序 | 文件 | 回答什么 |
|---|---|---|
| 1 | [00-overview](00-overview.md) | 要做什么、不做什么、数据流、硬规矩、从 rest.md 学到的教训 |
| 2 | [10-architecture](10-architecture.md) | 目录、mm1 与 goal-v2 逐模块的取舍表、复用库清单、端口与设备目录 |
| 3 | [20-codec](20-codec.md) | 数据面：mm1 的 tile 地图 + 池，加上有损图片、位移改进、参数表 |
| 4 | [30-protocol](30-protocol.md) | 协议 v4：在 mm1 v3 上只追加；传输用库（axum + wtransport） |
| 5 | [40-host](40-host.md) | B 端：Kotlin 平台层、Rust host 的模块拆分、背压数字、设置还原 |
| 6 | [50-viewer](50-viewer.md) | A 端：WASM + ES6、输入映射、l / r 面板、导出 |
| 7 | [60-bench-e2e](60-bench-e2e.md) | 三层测试、语料、报表格式、回归闸门、与 scrcpy 对比 |
| 8 | [70-tasks](70-tasks.md) | **执行入口**：通用规则 + 阶段 N0–N8 的任务块（读 / 做 / 确认 / 卡住时） |
| 9 | [80-snippets](80-snippets.md) | 参考代码片段（mm1、goal-v2、lit-scroll 的适配版） |

执行者直接从 [70-tasks](70-tasks.md) 开始，遇到引用再回头读对应文件。

## 已定的决策

### 用户拍板（2026-11-22）

| # | 问题 | 决定 | 影响 |
|---|---|---|---|
| D1 | 本地滚动（A 视口与 B 采集头脱钩，IDEA 的 U4） | **后置，用 bench 决定** | mm2 前期没有 Scroll 区域、没有 A 端本地滚动；滚回见过的内容靠 mm1 的 tile 地图 + 池零重传。N9 才评估，门槛见 [70-tasks](70-tasks.md) N9 |
| D2 | 传输 | **支持 WS，但必须用复用库** | 删掉 mm1 手写的 `ws.rs`、`quic.rs` 里的 HTTP/3 CONNECT、`server.rs` 里手写的 HTTP 解析。HTTP + WS 用 `axum`，WebTransport 用 `wtransport`，见 [30-protocol](30-protocol.md) §4 |
| D3 | 代码组织 | **自包含 workspace，复制进 `mm2/`** | 把 mm1 的 `proto/`、`codec/`、`host/`、`viewer/`、`daemon/` 复制进来，不依赖 `/home/aa/app_hj` 的路径 |

### 我按默认写进文档的（想改就改，不影响前面三条）

| # | 问题 | 默认 | 理由 |
|---|---|---|---|
| D4 | 编码基线 | 对“上一帧”求差（mm1），不是对“A 已有内容”（GOAL 规则 2） | A 视口 = B 屏幕（D1），两者等价；mm1 路径已实测最快。跨帧复用走内容 hash 的池，猜错只多发字节，不出错图 |
| D5 | 有损图片 | **做**，走 A11y 提案 + 像素确认 + JPEG（lit-scroll §1）。不做 mm1 否决掉的“有损→无损升级”路径 | IDEA 要求图片有损；mm1 的结论针对的是另一件事（整屏壁纸首帧）。默认开不开由 N5 的 bench 决定 |
| D6 | A11y 的地位 | 只给提案：图片矩形、可编辑焦点、白名单判定。**不**用来给滚动区、页面身份做决定 | 规则 1；mm1 的结论是 A11y 滞后、覆盖不一 |
| D7 | 查看端 | **直接用 mm1 的页面**（Rust→WASM 无 wasm-bindgen + ES6 `hj.js` + lil-gui），不用 TS，不重做 UI；只补 F1 的叠加层和 r 键第三态 | 少一条构建链；mm1 的 `App` 类结构已够用 |
| D8 | e2e | 无设备回归用 mm1 的 `mock_b`；真机延迟用 mm1 的 `e2e/run.py`；录制 / 回放 / 租约用 goal-v2 的 `e2e/`（Node） | 各取已验证的部分 |
| D9 | 端口与设备目录 | 设备目录 `/data/local/tmp/mm2`；host 8200（测试 8201）；调试口 7702 | 不能碰 mm1（`/data/local/tmp/hj`、8000/8001）和 huoj（`/data/local/tmp/huoj`、7701/8800/8766），用户在同一台设备和浏览器上同时用它们 |
| D10 | 构建产物位置 | cargo target 放 `~/.cache/mm2/target`（磁盘），小产物 / 日志放 `/tmp/mm2` | mm1 踩过：`/tmp` 是 tmpfs，被写满后 cargo / adb push 直接失败（mm1 `40-pitfalls`）。提交 f95e40f 要求产物不进仓库，这条仍满足 |
| D11 | 行 hash 的列掩码 | 先沿用 mm1 的 `band(w)`（中间带，躲右缘滚动条），goal-v2 的 `Mask` 只在 bench 证明需要时再引入 | 少改动；mm1 的 `edge_copy` 已处理滑块 |
| D12 | 跨包跳转 / 白名单特殊项 | 沿用 GOAL 决策 3：默认只允许当前会话包；白名单里别的包名允许切过去（不能退到桌面）；`[popup]` 允许非桌面浮层；`*` 允许任意切换并可退回桌面 | goal-v2 的 `allowedTop` 已实现，逻辑 6 行 |
| D13 | URL 带什么 | `#t=<token>&h=<证书 sha256 base64>&b=<host:port>`，token 和证书 hash 都放 | GOAL 决策 5：hash 谁都能算，不能单独当口令 |

## 标注约定

- `[mm1]` 来自 mm1（`/home/aa/app_hj/mm1` 及其根目录的 `proto/`、`codec/`）。
- `[v2]` 来自 goal-v2 的可用部分，代码在分支 **`good-script`**（提交 `b541186`），**不在当前 `goal-v2` 分支上**（那里没有 `rd/`）。读法：`git show b541186:<路径>`，或 `git worktree add ~/.cache/mm2/v2-src b541186`。
- `[lit-scroll]` 来自 `lit-scroll.md`（原代码在分支 `failed`，提交 `509afbe`；`main` 指向同一提交）。
- `[IDEA]` / `[GOAL]` 是需求来源。IDEA 与 GOAL 冲突以 IDEA 为准；mm2 与二者冲突以本目录为准，冲突点都在 [00-overview](00-overview.md) §5 列出。
- **`[未测]`** 表示没有实测过，执行者要先验证再依赖。

## 本目录没有的东西

没有重新设计协议、没有新的“页面 / 区域”状态机、没有超高虚拟屏。需要它们的时候先在 [70-tasks](70-tasks.md) N9 里立项，带 bench 证据。
