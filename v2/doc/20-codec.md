# 20 · 数据面（codec）

基础是 mm1 的 `hj-codec`，原样复制。本文先写 mm1 已有什么（执行者必须知道的前提），再写 mm2 要加的三件事：**有损图片**、**位移与历史衔接的改进**、**字面量候选**。其余不动。

## 1. mm1 数据面速记 [mm1]

### 1.1 帧消息与操作码

```
frames 通道一条消息：fid u32 LE | flags u8 | epoch u32 LE | origin i64 LE | 操作流
```

- `origin`：本帧屏幕第 0 行在**内容空间**里的行号（可负）。滚动 = origin 变，tile 不动。
- `epoch`：内容空间代号。整页被换掉时 B 递增，A 清 tile 地图（不这样会让两套坐标系混排，长截图错位——mm1 真机踩过）。
- `flags & RESET`：A 先把帧缓冲和历史清成全黑再执行。

| 码 | 名 | 含义 |
|---|---|---|
| 1 | `FRAME_REF` | 整帧等于历史环里第 b 帧（回溯距离 varint，1 字节） |
| 2 | `COPY` | 上一帧的整行 [sy, sy+h) 搬到本帧第 dy 行起（`sx dx w` 在整行时为 0 0 w），读的是**上一帧**，所以 A 不需要快照 |
| 3 | `SPRITE_REF id sy h dy` | 把池里条带 id 的第 [sy, sy+h) 行贴到本帧第 dy 行起 |
| 4 | `LIT x y w h len codec data` | 字面量矩形；codec：1 = zstd，2 = zstd + 可逆变换（`xform`，只给图片类矩形） |
| 6 | `FILL x y w h rgb` | 纯色矩形 |
| 11 | `RETAIN id y h` | 把上一帧第 [y, y+h) 行登记进池，id = 内容 hash |
| 12 | `DROP id` | 池里删掉条带（淘汰由 B 决定并显式告知） |

### 1.2 `Encoder::encode` 的步骤（`codec/src/enc.rs:556` 起，约 250 行）

| 步 | 做什么 | 备注 |
|---|---|---|
| 0 | `scan`：与上一帧逐行比较，只对不同的行算 hash；整帧 hash 是行 hash 的折叠 | 无脏行就返回 `None`（静止时下行为零） |
| 1 | 整帧在历史环（4 帧）里 → `FRAME_REF` | 返回、关掉弹窗 |
| 2 | `find_motion`：行 hash 投票找整行位移，多轮（`shift_rounds`=3），门槛 `min_votes`=24、`min_seg`=16，平凡行不投票；接受条件：残差行 < 脏行 × 0.8 | 输出 `COPY`；主位移决定内容坐标 `canvas.o` |
| 2b | 池：先按画布坐标（`canvas_match`）、再对剩余脏行做行 hash 投票（`pool_match`），命中就 `SPRITE_REF` | 滚回来的内容 |
| 2c | `edge_moves`：左右各 40 px 边缘带里跟内容走的滑块整条 `COPY` | 淡入淡出的滑块搬不动，只能字面量 |
| 3 | 残差：`rects()` 切紧凑脏矩形（行间隙 8、列间隙 48、每带最多 8 个）→ `split_uniform_rows` → 纯色 `FILL`，否则 `LIT`（`image_like`：采样颜色数 ≥ 200 判为图片类，用 `xform`） | **mm2 的 IMAGE 插在这里** |
| 4 | 登记池：滚动时把画布上还没有的行 `RETAIN`；整页被换掉（≥ 一半的行变、非滚动、上一页稳定 ≥ `page_stable_ms`）时整屏 `RETAIN`，`epoch += 1` | 返回上一页立即出现靠它 |
| 5 | `commit`：写历史环 | — |

### 1.3 实测数字（mm1 文档，语料 razr 11 App / 786 帧 / 1080×2640；耗时为 x86 开发机）

| 项 | 数字 |
|---|---|
| 下行总量 | 65.7 MB / 设备 PNG 240.1 MB（27.4%） |
| 每帧 | 中位 0.7 KB、p90 146 KB（尾巴是“整屏首次出现”和换页） |
| 编码 / 解码 | 中位 3.7 ms / 3.7 ms（真机 A 端 WASM 解码 p50 1.1 ms） |
| 关掉整行搬移 | +15.4%（真实节奏 +4.7%） |
| 关掉池 | +12.0%（**真实节奏 200 ms/帧 时 +65%**，消融用 33 ms 模拟时钟会把它藏起来） |
| 去掉搬移与池 | +36.1%（真实节奏 +100.6%） |
| 图片类 `xform` | 照片帧 −30%（壁纸 3264→2297 KB） |
| 无损 WebP | 照片 −50%，但 B 端 467–1099 ms，**不可用** |
| zstd 19 vs 3 | −15.7% 字节，编码 4.3 → 33.6 ms（p90 325 ms），兑换率差 |
| 文字 / 图片字节占比 | 27% / 73%（图片占面积 52%） |

**必须记住的方法论**：测池和整页登记时，模拟时钟要用真实间隔（≥ 200 ms/帧），否则 `page_stable_ms` 几乎不触发，结论反向。

## 2. 层表

mm1 的层号稳定、只追加。mm2 追加一层：

| idx | 英文名 | 中文名（面板） | 谁写的 | IDEA 三层归属 |
|---:|---|---|---|---|
| 0 | `history` | 历史引用 | `FRAME_REF` | bg |
| 1 | `scroll-copy` | 滚动搬移 | `COPY` | bg |
| 2 | `fill` | 纯色填充 | `FILL` | bg |
| 3 | `literal-ui` | 文字字面量 | `LIT`（文字类） | bg |
| 4 | `literal-image` | 图片字面量（无损） | `LIT`（图片类，`xform`） | lit |
| 5 | `retained` | 精灵缓存 | `SPRITE_REF` | lit |
| **6** | `lossy-image` | **图片有损** | `IMAGE`（新） | lit |

- 编码器同步改 `layer::N = 7`、`NAMES`、`ALL`；`hj.js` 的 `LAYER_NAMES` 追加一项。
- l 面板按“归属”列把字节聚成 bg / lit 两组（fg = 视频区，不做，显示 0）。
- 判定口径不变：**归属 = 最后写这个像素的操作**。

## 3. 参数表

mm1 的参数在 `Encoder::params()` / `set_param`，host 的 `tune.rs` 管全局和按 App 的覆盖，`PRESETS` 给 11 个白名单 App 的预设。mm2 保持这套，只追加项。线上结构见 [30-protocol](30-protocol.md) §3。

| key | 默认 | 范围 | 来源 | 说明 |
|---|---|---|---|---|
| `zstd_level` | 3（PRESETS 另设） | 1–19 | mm1 | 文字重的 App 5，照片重的 1 |
| `pool_mb` | 64 | 0–256 | mm1 | A、B 各存一份；手机上别开太大 |
| `canvas` / `canvas_min_rows` | 1 / 4 | | mm1 | |
| `page_stable_ms` | 120 | 0–2000 | mm1 | 整页登记的前提 |
| `retain_gap_ms` | 150 | | mm1 | |
| `motion` / `shift_rounds` / `min_votes` / `min_seg` | 1 / 3 / 24 / 16 | | mm1 | |
| `edge_copy` | 1 | | mm1 | |
| `xform` | 1 | | mm1 | |
| `min_frame_ms` | 16 | 0–500 | mm1（host 常量，提到参数表） | 帧率上限 |
| `inflight_unshown` | 3 | 1–16 | mm1（`MAX_UNSHOWN` 常量，提到参数表） | 未确认帧数上限 |
| `inflight_kb` | 4096 | 64–16384 | v2 `inflight_kb` | 在途字节兜底 |
| **`img_lossy`** | 待 N5.6 定 | 0/1 | lit-scroll | 图片有损总开关 |
| **`img_q`** | 70 | 10–95 | lit-scroll | JPEG 质量 |
| **`img_min_colors`** | 400 | 16–5000 | lit-scroll | 判为照片的最少颜色数（按采样数缩放） |
| **`img_min_area`** | 3600 | 256–1e6 | lit-scroll | 图片最小面积 px² |
| **`img_defer_ms`** | 0 | 0–3000 | lit-scroll | 疑似图片等 A11y 确认的上限；默认 0（不压后），N5.5 评估 |
| **`motion_algo`** | 0 | 0/1 | N6 | 0 = mm1 `find_motion`，1 = `detect_shift` |
| **`shift_near`** / **`shift_margin`** | 3 / 2.0 | | N6 | `detect_shift` 的预期位移邻域、第一名对第二名比 |
| **`shift_hold_ms`** | 0 | 0–1000 | N6.3 | 预期滚动但认不出位移时按住不发的上限 |
| **`hold_known_ms`** | 0 | 0–2000 | N6.4 | 已知内容行原地变化的压住时间 |

**面板可见性**：`Param.level = 0`（常用，直接显示，**全表不超过 6 个**）只有：`zstd_level`、`pool_mb`、`img_lossy`、`img_q`、`motion`、`page_stable_ms`。其余全部 `level = 1`，面板里折叠为“高级”，默认收起。新增参数默认 `level = 1`。

规则：新参数默认值必须让行为与 mm1 一致（`img_lossy=0`、`motion_algo=0`、各 `*_hold_ms=0`），bench 证明有益之后才改默认。

## 4. 有损图片（lit-scroll §1，挂到 mm1）

### 4.1 流程

```mermaid
flowchart LR
  K[Kotlin：A11y ImageView 矩形] -->|"Native.hints(json)"| H[Encoder.hints]
  H --> X{本帧：hint ∩ 画面<br/>面积 ≥ img_min_area}
  X --> P{is_photo<br/>像素确认}
  P -->|是| J[IMAGE：JPEG → 层 6]
  P -->|否：纯色 / 少色 / 文字| L[照常走 rects → FILL / LIT]
  F[当前帧] --> X
```

A11y 只给提案；**`is_photo` 通过才走 JPEG**。没有提案的照片类矩形照 mm1 走 LIT + `xform`（无损，字节大但永远对）。

### 4.2 插入点

mm1 `encode()` 步骤 3 开头。当前顺序是：`rects()` → `split_uniform_rows` → 逐矩形 FILL / LIT。mm2 改成：

1. 先算 **图片矩形集合** `images`：每个 hint 与屏幕求交；面积 < `img_min_area` 丢；`is_photo` 不过丢；与已选图片重叠的丢。
2. 只取**确实变了**的图片：`images` 里的矩形与 `rects()` 输出的某个脏矩形相交，或满足“晚到”条件（§4.4）。
3. 对每个 `rects()` 输出的脏矩形，**减去** `images` 矩形（矩形减矩形最多 4 块，实现一个 `subtract(rect, &[Rect]) -> Vec<Rect>`；lit-scroll §1.4 的 `lit_band` 是按图片上下边界切条带再横向挖空，思路一样，用更简单的 `subtract` 即可，bench 看字节不亏再保留）。
4. 剩下的块照常走 FILL / LIT。
5. 对每个图片矩形：`sig = FNV(矩形源像素)`；`img_sig[(x,y,w,h)] == sig` 就跳过（同一行里别的部分变了，图片不能每帧重发）；否则 `IMAGE` + 写 `img_sig`。

适配 mm1 的像素格式（帧缓冲是 `Vec<u32>`，`0xFF_BB_GG_RR`），代码见 [80-snippets](80-snippets.md) §3。

### 4.3 必须守住的不变量（lit-scroll §3 适配）

1. **`is_photo` 的像素确认是“准确”的来源**：A11y 只给矩形，永远不能单独决定走 JPEG。纯色块、少色图标、文字块被这一步否掉（测试 `flat_hint_is_not_trusted`）。
2. 图片矩形在残差切块**之前**确定，切块时把图片挖掉，否则同一像素会按 LIT 再发一遍。
3. 任何覆盖写入都要让重叠的 `img_sig` 失效（`retain` 掉相交项），否则图片内容改了不重发；对应的是 lit-scroll 的 `dedupe_strips` 里那两行 `retain`。
4. **换页 / `epoch` 变化 / `Resync` 时清空 `img_sig`。**
5. `hints` 变了要 `kick`（叫醒编码线程重编一次），否则静止画面上晚到的提案不会生效（lit-scroll 的 JNI `hints` → `set_hints` + `kick`）。

### 4.4 唯一的 0px 例外，要登记

IMAGE 之后，A 在该矩形内 ≈ B 的 `cur`，不相等。mm1 的不变量“A 与 B 镜像逐像素相等”改写为：

> **A 与 B 的 `cur` 逐像素相等，除了 `layer == lossy-image` 的像素。**

后果与处理：

| 后果 | 处理 |
|---|---|
| B 的镜像 = `cur`（真像素），A 的是 JPEG 解码后的像素 | 可以接受：B 的差分基准是**上一帧 `cur`**，不是 A 的真实内容；矩形没变就不会重发 |
| COPY / `RETAIN` / `SPRITE_REF` 搬走的行里带有损像素 | 搬的是 A 自己的像素，仍是 JPEG 近似，一致；池里条带 id = B 的真像素 hash，贴回时 A 给出的是它存的那份 |
| `Verify`（帧缓冲 hash 对账） | A 的层图里存在 `lossy-image` 像素时，A 不发 `Verify`；e2e 的 0px 对账改成“按 `__hj.layerMask()` 把有损像素排除后逐像素比较” |
| 晚到提案（已经按无损发出去的照片，提案才到） | **仅当** B 维护的“A 当前每像素来自哪一层”数组（`a_layer: Vec<u8>`，w×h，COPY 时按 `src` 行映射搬、池贴回记为 `retained`）显示整块都是 `fill/literal-*` 时才转 IMAGE（`rect_lossless_known`）；转换后写 `img_sig`，同一块只转一次。`a_layer` 多 w×h 字节，更新成本是每帧一次行 memcpy。**这一项放到 N5.4，bench 证明图片多的 App 有收益再做。** 否则列表滚动后缩略图的新位置会触发整批重发 |

### 4.5 A 端怎么解 JPEG

| 方案 | 优点 | 缺点 |
|---|---|---|
| **WASM 里解（`zune-jpeg`）** 【默认】 | 同步，一帧操作原子生效，不撕裂；帧缓冲只有一份；不需要 JS 和 WASM 之间搬像素 | WASM 变大；`[未测]` 解码耗时，要在手机上量（一块 400×300 的图预期几 ms） |
| JS `createImageBitmap` | 浏览器原生，快 | 异步：帧要等图片解完才算应用完，要么撕裂要么排队；像素要从 canvas 读回 WASM 才能让 COPY 搬走它（goal-v2 的做法，rest.md 没有评价它好） |

默认走 WASM 解。N5.2 测耗时；若 p90 > 8 ms/块（一块图），再评估走 JS，并必须保证“帧内所有操作在图片解完之前不显示”。

### 4.6 压后（`img_defer_ms`）

lit-scroll 的做法：颜色多得放弃直方图（像照片）、又没有 A11y 提案的条带，先压后 ≤ `img_defer_ms` 等提案，超时按无损发。**对延迟有代价**（照片行最多晚 1 s 才出现），所以 mm2 默认 0，N5.5 在“图片多的 App 首屏”上量字节和首屏延迟，再定。

## 5. 位移与历史衔接（lit-scroll §2 → mm1）

lit-scroll §2 记录的是 goal-v2 的 `ScrollEnc`：内容坐标 `head` + `known` 行账本 + 建 Scroll 区时 `Copy` 搬 Fixed 像素 + `detect_shift` 把这一帧接回上一帧。**mm2 不移植 `ScrollEnc`**（D1：没有 Scroll 区域）。对应关系：

| lit-scroll / v2 | mm1 里已有的等价物 | mm2 要做什么 |
|---|---|---|
| `head`（屏幕第 1 行的内容坐标） | `canvas.o` / 帧头 `origin` | 不做 |
| `known: 内容行 → hash`（A 在这些行上有什么） | `Canvas::at/has` + `Pool.strips[id].rows` | 不做；滚回命中靠 `canvas_match` |
| 建区时把已发的 Fixed 像素 `Copy` 进去 | 不需要：mm1 只有一张屏幕画布 | 不做 |
| `detect_shift` | `find_motion` | **N6.2：并存 + 消融** |
| 预期位移 `expect`（注入滚动后先验证 ±near） | 没有（总是投票） | **N6.1** |
| 认不出位移时按住（`hold`），不写画布 | 退到字面量（正确但贵：Android 12+ 越界回弹、首步重绘时每帧 140–290 KB） | **N6.3** |
| 已知行原地变化压住（`hold_known_ms` + Overlay） | 没有（每帧都发 LIT） | **N6.4** |
| `O1` 诊断：±8 行内的 hash 查找，不改变编码 | 没有 | N6.2 顺手加到 `FrameStat`，用来发现坐标漂移 |

### 5.1 `detect_shift` 比 `find_motion` 多的三点（要的是这三点，不是整个函数）

完整代码在 lit-scroll §2.3 与 [80-snippets](80-snippets.md) §4。

1. **预期位移先验**：host 刚注入了滚动（`Wheel` / `Gesture::Scroll`），位移大小大致已知，先验证 `expected ± near` 附近的候选，比例门槛放宽（`exp_ratio`）；不成立才投票。
2. **只拿“和上一帧同位置不同”的行当证据**：吸顶 / 吸底的行不动，不该拖低匹配比例。`find_motion` 只对脏行投票，已经是这个效果；不同的是 `detect_shift` 的匹配比例分母也只算这些行。
3. **第二名裁决**：第一名票数必须 ≥ `margin` × 第二名（离第一名 ≥ 3 px 的才算对手，因为小数像素滚动会让一部分条目平移 d、另一部分 d±1，是同一次滚动）；有预期时要求 ≥ 2×。

稀有度加权（每票权重 = 1 / 该 hash 在上一帧的出现次数）与 `find_motion` 的“`WAYS`=6 槽、平凡行不投票”目的相同，bench 决定要不要换。

### 5.2 `expected` 从哪来

Kotlin 的滚轮 / 滚动手势在 B 上注入时，已知想注入多少像素。精确公式与因子学习（设置里注入 37 px 实际走 36 px，因子学错约 6 倍，所以因子按对齐结果学习）在 `heuristics::wheel_axis` / `learn_factor`（[80-snippets](80-snippets.md) §4）。通路：Kotlin 注入后 `Native.expectShift(px)` → `Encoder::hint_shift(px, now_ms)`，有效期 ~400 ms。

### 5.3 判据

N6 每项都是**可关的实验**（参数默认 = 关）。启用默认必须同时满足（在整套语料和 e2e 滚动场景上）：

- 总下行字节不增，或者增 < 1% 而 p90 输入→首帧延迟下降 ≥ 10%；
- 0px 失败数 = 0；
- 编码耗时中位不增 > 0.5 ms；
- 没有任何一个 App 的字节增加 > 3%。

## 6. 字面量候选：Palette（只在消融证明时才启用）

[v2] `rd/src/lit.rs` 的 Palette：≤ 256 色 + 转义，按亮度排序，行内 RUN / `COPY_ABOVE` token，token 流与索引流分开存，整体过 zstd。格式见 [80-snippets](80-snippets.md) §5。

mm1 实测文字类矩形用 zstd 已经很便宜（文字只占 27% 字节），所以：

1. 移植为 `codec/src/palette.rs`（编 / 解 / 往返测试），`LIT` 的 codec id = **3**。
2. 编码器对文字类矩形同时算 zstd 与 Palette，取小；参数 `palette_on` 控制，默认 0。
3. 在 N8 的消融里看“文字字节”和“编码耗时”两列。**文字字节降 < 5% 或编码中位 +1 ms 以上 → 不启用，代码留着**。

## 7. 降级阶梯：认不出来时依次退到什么 [mm1]

| 级 | 机制 | 认据 | 失败后 |
|---|---|---|---|
| 1 | 画面没变 | 逐行比较 | — |
| 2 | 整帧引用 | 整帧 hash + 逐字节相等 | 退到 3 |
| 3 | 整行搬移 `COPY` | 行 hash 投票 | 退到 4 |
| 4 | 池贴回 `SPRITE_REF` | 画布坐标 / 行 hash | 退到 5 |
| 5 | 字面量 / 图片 | 剩下的脏矩形（IMAGE 先于 LIT） | 永远能发 |
| 6 | 页面级登记 | ≥ 一半行变 + 上一页稳定 ≥ `page_stable_ms` | 返回时整屏重发 |

**每一级都是“更贵但更准”的兜底，正确性从不依赖某一级识别成功。**（唯一例外：IMAGE 的“准”只到 JPEG 质量，且只在 `is_photo` 通过时才出现。）

## 8. 需要补的测试（codec/tests）

从 lit-scroll §1.7 移植，改成 mm1 的 API（`Encoder::new(w,h)` / `encode(cur)` / `Decoder`）：

| 测试名 | 断言 |
|---|---|
| `photo_hint_goes_jpeg_and_rest_stays_lossless` | 带提案的照片矩形只出 1 个 IMAGE，JPEG 以 `ff d8` 开头；图片矩形之外逐像素一致 |
| `flat_hint_is_not_trusted` | 提案说是图片但像素纯色 / 少色 → 没有 IMAGE，整帧逐像素一致 |
| `hint_arrives_late_converts_once` | （N5.4）已按无损发出的照片，提案晚到 → 转 1 次 IMAGE，再编码为空 |
| `image_unchanged_not_resent` | 同一矩形像素没变，别处变化 → 不重发 IMAGE |
| `overwrite_invalidates_img_sig` | 图片区被别的操作覆盖后，同样的图片再出现 → 重发 |
| `epoch_change_clears_img_sig` | 换页后同样的图片重发 |
| `lossy_pixels_excluded_from_verify` | 含 IMAGE 的帧，A 的层图标出 `lossy-image`，掩码比较通过 |
| `shift_expected_prior`（N6.1） | 有 `hint_shift` 时位移被认出；无提示时同样输入结果不变 |
| `shift_unrecognized_hold`（N6.3） | 预期滚动 + 认不出位移 → 不发、历史环不动；超时后按字面量发，画面逐像素一致 |

## 9. 滚动手感的编码侧保证（F1）

不新增编码机制，**把 mm1 已有机制钉在两个 App 上**：

| 风险 | mm1 机制 | 要加的回归 |
|---|---|---|
| Settings 折叠标题栏：同一帧里标题和列表位移不同 | `find_motion` 多轮（`shift_rounds=3`），认下的行段退出下一轮 | bench / e2e 场景 `scroll-down-up` 在 Settings 上 `copies%` 不低于基线 |
| 搜索栏吸顶、NewPipe 底部导航：吸顶 / 吸底行不动 | 只对脏行投票；平凡行不投票；位移段两端不含不动行 | 同上，NewPipe |
| 右缘滚动条淡入淡出 | `band(w)` 中间带 hash；`edge_copy`；滑块拆 `FILL` | 上滚段字节不含滚动条造成的整行字面量（看 `lit_edge_bytes`） |
| 上滚回到见过的内容 | `canvas_match` + 池 | 上滚段下行 ≤ 下滚段 5% |
| 到边后继续滚（Android 12+ 拉伸） | **A 端不转发越界增量**（[00-overview](00-overview.md) §7），B 不出现拉伸帧 | 到边连续滚轮 3 s 字节 ≈ 0；若到边状态未知而照常转发，拉伸帧走字面量（正确但贵），`shift_hold_ms`（N6.3）可缓解 |

任何一项在改动后退化，该改动回滚（规则 4）。
