# 00 · 总览

## 一句话

**B（Android 手机）的虚拟屏画面 → 逐像素无损传到 A（浏览器/手机），A 的触摸/滑动/返回 → 注入回 B。**
不是视频流：目标是 A 上看到的画面与 B 上**逐像素相等**（0px）。

## 合成层（mm1 的编号与中文名）

编码器把每个像素归到"最后写它的那次操作"，这既是调试用的归属表，也是**协议里的层号**。
mm1 的查看器只显示**只读**列表（不开关、不导出），层名用中文：

| idx | 中文名（页面） | 编码器层名 | 是什么 | 字节占比（语料） |
|---|---|---|---|---:|
| 0 | 历史引用 | history | 整帧引用：画面和历史某帧完全一样 | ~0（1 字节/次） |
| 1 | 滚动搬移 | scroll-copy | 整行竖直平移（COPY） | 操作本身几十字节，替掉了整屏字面量 |
| 2 | 纯色填充 | fill | 纯色矩形（滚动条滑块、进度条） | 几十 KB |
| 3 | 文字字面量 | literal-ui | 文字/线条类矩形（zstd） | 15.9MB |
| 4 | 图片字面量 | literal-image | 照片/插画类矩形（zstd + 可逆变换） | 32.4MB |
| 5 | 精灵缓存 | retained | 从池里贴回的整行条带 | 操作几十字节，替掉了重发的内容 |

层号是**稳定的**：编码器只追加不改顺序，页面按 idx 映射中文名（认不出的就显示服务端的名字）。

## 三层数据模型

| 层 | 内容 | 目标 | 现状 |
|---|---|---|---|
| 布局层（layout） | 整行平移（COPY）、纯色块（FILL）、字面量（LIT）、整帧引用（FRAME_REF） | **任何时刻 0px** | 已实现，是主体 |
| 精灵池（sprite / retained） | 整行条带：登记（RETAIN）→ 之后贴回（SPRITE_REF） | 见过再出现的内容不重发 | 已实现（只做"见过再回来"，没有"先有损再升级"） |
| 视频区（video） | 视频元素、整体回退 | 允许有损 | **未实现**（协议留了通道） |

> 三层是**分类**，不是三份数据。同一帧里，布局层保证 0px；精灵层是缓存加速；视频层还没做。

## 端到端数据流

```mermaid
flowchart LR
  subgraph B["B 端 Android"]
    K["Kotlin daemon<br/>VirtualDisplay + ImageReader<br/>输入注入 / 动画 / Activity 栈"]
    R["Rust host (libhj_host.so)<br/>会话 / 背压 / HTTP 调参 / tile 地图"]
    E["hj-codec Encoder<br/>行哈希 → COPY → 精灵池 → 残差"]
    K -- "Native.submit 像素（共享缓冲）" --> R
    K -- "waitEvents 取命令" --> R
    R --> E
  end
  subgraph A["A 端 浏览器 + WASM"]
    J["hj.js：WS 收发 / canvas / 指针事件"]
    W["viewer.wasm（Rust）<br/>hj-codec Decoder + 协议 + 输入编码"]
    J <-- "帧缓冲 RGBA" --> W
  end
  E -- "frames：fid+flags+操作流" --> J
  J --> W
  W -- "只贴脏矩形" --> J
  J -- "up：InputFrame（触摸批次）" --> R
  R -- "回注 MotionEvent" --> K
  W -- "up：Shown(fid, decode_us) / Verify(hash)" --> R
```

关键点：

- **B 是 A 帧缓冲的镜像**。编码器只发"已验证等于 cur"的操作，所以任何操作组合都不会产出错误像素。
- **COPY 读的是上一帧**（历史环队尾），不是快照 → 解码器不需要另存快照，操作顺序也不受限。
- **层间原子提交**：一帧的操作流整体生效，不撕裂。
- **A 端只贴脏矩形**（`hj_dirty`），不全屏重传。

## 模块地图

| 位置 | 是什么 |
|---|---|
| `proto/` | 控制面协议（枚举即 schema，postcard） |
| `codec/` | 数据面编解码（B 端编码器 + A 端解码器，WASM 共用）；`codec/webp/` 是 libwebp 交叉编译 |
| `mm1/host/` | B 端 Rust 服务：HTTP+WS 同端口、会话、编码线程、背压、统计、tile 地图、WebTransport(QUIC) |
| `mm1/daemon/` | B 端 Kotlin 平台层：虚拟屏、ImageReader 抓屏、输入注入、动画开关、Activity 栈 |
| `mm1/viewer/` | A 端 WASM 查看器（`hj-mm1-viewer`）+ `web/hj.js`（ES6，只做 I/O；e2e 脚本在 `web/auto.js`，按需加载） |
| `e2e/run.py` | 真机端到端：脚本化交互 + 逐帧 0px 校验 + 延迟分段 |
| `relay/bench/` | 采集台与分析工具（Python 参考实现、实验） |
| `mm1/` | **重写中的 host + viewer**（本目录的文档是它的设计输入） |

## 目标指标与实测（2026-11-17 定，2026-11-18 验收）

| 指标 | 目标 | 实测（razr 40，mm1 构建） |
|---|---|---|
| 下行字节 | 稳态每帧 ≤ 30KB | **4.1–9.7 KB**（p50/p90）✔ |
| 端到端延迟 | p90 ≤ 120ms | 滚轮 36.5ms / 甩动 46.8ms / 滚动手势 **84.6ms** ✔ |
| 画面一致性 | 逐帧 0px | 每轮 e2e **901/0 失败** ✔ |
| 长截图 | 准确导出 tile 地图 | 1354 行，与实时画面 **93/93 行一致、0 空洞** ✔ |

两个指标是**同一个旋钮的两面**：字节数直接决定 A 端解码时间与传输时间；
但实测里延迟的大头在**设备侧**（App 渲染 + 合成 5.7–62ms），我们的管线只占约 3ms。

细节：[10-codec-modules.md](10-codec-modules.md)（模块贡献）、[60-latency.md](60-latency.md)（延迟分段）、[25-tile-map.md](25-tile-map.md)（tile 地图）。
