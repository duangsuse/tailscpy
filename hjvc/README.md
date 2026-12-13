# HJVC · GUI 和长列表远程显示编解码器

`hjvc` 是独立 Rust crate，库名同为 `hjvc`。每条流一对状态机；不用 Android、会话、包名、输入、网络或异步运行时。工作区外直接依赖 `hjvc = { path = ".../hjvc" }` 即可。只解码时设 `default-features = false`，不链接 C zstd；支持 wasm32。

## 三个数据面调用

```rust
use hjvc::{Decoder, Encoder, Hint};

let (w, h) = (320, 640);
let mut tx = Encoder::new(w, h, Default::default());
let mut rx = Decoder::new(w, h, 4);
let pixels = vec![0xff1188cc; w * h];
assert!(tx.set_hint(Hint::TimeMs(16)));
let (packet, _reusable) = tx.enc(pixels.clone());
let packet = packet.unwrap(); // 首帧非黑，必有变化
assert_eq!(rx.dec(&packet).unwrap(), pixels);
assert!(tx.enc(pixels).0.is_none()); // 没有消息，不调用 dec
```

- 两端约定相同尺寸和历史环长度（默认 4）。传满帧、不带 stride、每像素不透明 `0xFF_BB_GG_RR`。`enc` 接管像素所有权，第二个返回值是可回收的旧缓冲，不是重建结果。`dec` 返回借用的完整帧，下一次可变调用前有效。
- 传输侧按序可靠送达 `Packet { epoch, origin, reset, ops }`，可由 `(&encoded).into()` 借用。`ops` 单独传会丢内容原点和重置信息。尺寸改变须新建两端。没有消息不等于空 RESET 包。掉帧只能在编码之前；出现解码错误后丢弃依赖帧，发端 `enc(Input::Resync)`，收端照常 `dec`，全黑也能恢复。
- `set_hint(Hint::TimeMs(ms))` 使用本流的单调采集时间，便于稳定页判定和离线复现；不传时始终为 0。`Hint::Param` 仅用于显式实验，见 [参数表](PARAMS.md)。`Hint::Reset` 仅适合双方同步清空，断链使用 Resync。解码端可选 `DecodeHint::Trace(true)`。构造、统计与只读调试查询不属于逐帧接口。
- 默认 `Config` 走无损路径；双方支持时可选 `delta_lit`、`jpeg_ok`。照片模式启用镜像和区域守卫；宿主静止时可按 `refine_due()` 安排 `enc(Input::Refine)`，另从最后一次源变化计时，到期调用 `enc(Input::Exact)` 无损补齐当前画面。计时、调度、封包、协商和显示重投影策略都在库外。

## 模块与验证

`src/api.rs` 是入口，`enc.rs` 负责帧规划和提交；`enc/{motion,cache,residual,recon,options}.rs` 分别处理位移、内容缓存、字面量、闭环重建、实验配置。`ops.rs`/`dec.rs` 定义并执行命令；`hash`、`xform`、`jpeg`、`lossy` 是算法组件。无需注册中心、虚表或全局选项。新策略先在单个阶段做可关闭的对照，不要让应用类型穿透库边界。

```sh
cargo test --manifest-path Cargo.toml
cargo check --no-default-features --target wasm32-unknown-unknown
```

基线：可接受的带宽与延迟（目前选定zstd3）

| App | zstd 3 | zstd 5 |
|---|---:|---:|
| Settings | 1.58 ms | 2.04 ms |
| libchecker | 2.84 ms | 3.63 ms |
| NewPipe | 5.45 ms | 7.00 ms |
| ActivityLauncher | 5.00 ms | 6.82 ms |

| App | x264 RGB 无损 (MB) | 活镜全无损 (MB) | 活镜默认配置 (MB) |
|-----|-------------------|----------------|------------------|
| NewPipeEnhanced | 94.57 | 15.28 | 10.11 |
| libchecker | 48.61 | 3.29 | 3.29 |
| Settings | 37.87 | 4.95 | 4.95 |
| ActivityLauncher | 42.19 | 8.91 | 8.77 |
| **合计** | **223.24** | **32.44** | **27.12** |


## 架构

移动端界面的一个重要性质：

多数 GUI 滚动本质上是一维整数平移，而不是任意二维形变。

对应 Canvas、Pool、origin、epoch、RETAIN、SPRITE_REF。


这已经不是简单的「找不同然后压缩」。

它有帧间预测、运动补偿、参考帧管理、长期缓存、残差编码、模式选择和重建参考画面。

```text
普通差分：

上一屏 → 当前屏 → 下一屏

活镜：

          内容空间
      ┌──────────────┐
      │ 已缓存的条带 │
      ├──────────────┤
      │              │ ← 当前视口
      │              │
      ├──────────────┤
      │ 已缓存的条带 │
      └──────────────┘

Android 原始 RGBA 帧
        │
        ▼
逐行比较 + 多级哈希
        │
        ├── 没变化 ──────────────────→ 不发
        │
        ├── 历史整帧命中 ─────────────→ FRAME_REF
        │
        ▼
多轮运动估计
        ├── 整行位移
        ├── 列格局部位移
        ├── 多区域不同速度
        └── 滚动条 / 横向跑马灯
        │
        ▼
历史内容查找
        ├── 内容空间坐标
        ├── 条带缓存
        └── 行哈希投票
        │
        ▼
剩余脏矩形
        ├── 纯色填充
        ├── zstd
        ├── 可逆颜色变换
        ├── 像素差分
        └── 照片 JPEG
        │
        ▼
编码端解码镜像 + 错误修补
        │
        ▼
操作码流 → WASM 解码 → 显示
```
