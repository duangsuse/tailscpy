# mm1/doc —— 活镜（HJ）工程笔记

面向"要重写 host 与 viewer"这件事，把现有实现的**分层、模块、识别逻辑、协议与坑**整理成可查的文档。

| 文件 | 内容 |
|---|---|
| [00-overview.md](00-overview.md) | 项目总览：三层数据模型、端到端数据流、模块地图 |
| [10-codec-modules.md](10-codec-modules.md) | **每个编码模块**：作用 / 字节贡献 / 耗时 / 易错点（表格） |
| [20-recognition.md](20-recognition.md) | 识别与判定：滚动、滚动条、返回与历史栈、换页、图片/文字分类、A11y 的真实位置 |
| [25-tile-map.md](25-tile-map.md) | **tile 地图（内容空间）**：帧格式、两端各维护什么、长截图 = 导出内部状态 |
| [50-mm1-design.md](50-mm1-design.md) | mm1 重写的设计决策（做什么/不做什么/为什么） |
| [30-protocol.md](30-protocol.md) | 控制面协议框架：通道、消息表、热路径字节数、版本策略 |
| [40-pitfalls.md](40-pitfalls.md) | 易错点总表（设备 / 环境 / 编码 / 协议 / 时序） |
| [60-latency.md](60-latency.md) | **真机延迟实测**（razr 40）：分场景 p50/p90 + 分段 + 还能做什么 |
| [ov/protocol-overview.md](ov/protocol-overview.md) | 人类可读的综述：协议框架与重点（mermaid）+ 踩坑细节 |
| [ov/architecture.html](ov/architecture.html) | 单页可视化：架构与数据面（浏览器直接打开） |
| [ov/tile-map.html](ov/tile-map.html) | 单页可视化：**tile 地图**（内容空间、视口、三个坑、和 tile 引擎的关系） |
| [ov/bytes-and-latency.html](ov/bytes-and-latency.html) | 单页可视化：字节去哪了、每个机制值多少、字节与延迟 |

## 怎么复现文档里的数字

```sh
# 逐个关特性，量下行字节贡献 + 每帧字节分布（语料在 ~/corpus/razr-20261117）
cargo run --release -p hj-codec --example ablate -- ~/corpus/razr-20261117

# 逐帧 0px 校验 + 总字节 + 编码耗时
cargo run --release -p hj-codec --example corpus -- ~/corpus/razr-20261117
```

语料由 `relay/bench/rig.py` 采（关动画、随机游走、手指按住式滚动、每个稳定页存 PNG + A11y）。
**采集期间文件在变，不要跑上面两条**（会读到半张图）。

## 当前状态快照（2026-11-18 00:47）

- 语料：11 个 App / 786 帧 / 1080×2640 / 设备 PNG 240.1MB。
- 协议：`VERSION = 2`（删了 A11y 桩、剪贴板、blob 通道）；帧消息带**内容原点**（tile 地图）。
- mm1：`mm1/viewer`（Rust→WASM + ES6）、`mm1/host`（Rust NDK）、`mm1/daemon`（Kotlin）。
- 数据面：Rust 实现（`codec/`），Python 参考实现（`relay/bench/codec.py`）已落后于 Rust 版。
- 端到端：真机跑通（点按/滑动/滚轮/返回），逐帧 0px 校验成立。
