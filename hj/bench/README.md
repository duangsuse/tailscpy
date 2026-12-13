# bench · S0 测量底座

两类语料，两把尺子：

| 语料 | 来源 | 用途 | 工具 |
|---|---|---|---|
| **步进快照** `~/corpus/razr-20261117`（786 帧 PNG，无时间戳） | 旧采集脚本 | 逐帧 0px、分 App 字节、整页缓存 / 池消融 | `cargo run --release -p hjvc --example corpus / ablate -- ~/corpus/razr-20261117 [--clock-ms 33\|200]` |
| **连续滚动 trace** `~/corpus/trace/<设备>/<包>/<场景>/<批次>/`（带时间戳的编码器输入帧） | host 的录制器（`session/src/rec.rs`） | 滚动场景的字节 / 帧分布、COPY 命中率、编码耗时、0px 失败 | `hj-bench`（本 crate） |

## 录制连续滚动语料

host 在编码线程拿到每一帧时（= 编码器的输入，已丢掉中间帧）交给录制器写盘；格式同 huoj e2e 录制器（`manifest.json / events.jsonl / frames.idx / frames.bin`）。

```sh
# 一条命令：拉起会话 + 跑查看器自动脚本 + 录语料 + 拉回 ~/corpus/trace/<设备>/<包>/<场景>/<批次>/
./dev.sh                                                          # 先把 host 拉起来
e2e/run.py --port 8765 --app com.android.settings --auto drag3s --rec     # 场景：wheel | fling | drag3s | canvas | scroll
# 底层端点（host 调试口同一个端口）：POST /rec/start?dir=<B 上绝对路径>&scenario=<名> （没有会话时挂起，下一个会话从第一帧录起）；POST /rec/stop
```

S0 录了 3 个 App × 4 个场景（Settings、NewPipeEnhanced、libchecker；聊天列表 App 用户未指定，先用设备上现有带列表的 libchecker 顶替）：
`wheel`（固定速度滚轮）、`fling`（甩动）、`drag3s`（固定速度持续拖动 3 s，三角波）、`canvas`（往下滚再滚回）。

## 重放（codec 侧）

默认按 CPU 核数并行（最多 8 线程、再按 MemAvailable 限；各 trace 独立，**输出与串行逐字节相同**）。`--jobs 1` 串行；`HJ_LEDGER_FAST` / 任何调试用 `HJ_*` 环境变量默认串行（并行会让编码墙钟互相干扰，要耗时就串行或固定单核）。`--no-verify` 只编码 + 流哈希、不跑解码器与 0px 比对（约快 1/3，失败数不可信，纯耗时轮次用）；`--twice` 的第二遍自动用它。全语料 16 条：串行 28 s → 并行 8 s；`--twice --ledger` 45 s → 13 s。

```sh
cargo run --release -p hj-bench -- --twice --out /tmp/bench ~/corpus/trace        # 全部 trace；--twice = 每条跑两遍比流哈希
cargo run --release -p hj-bench -- --clock 200 ~/corpus/trace/…/com.android.settings   # 固定步长的模拟时钟
```

`report.md / report.json` 不含墙钟（同输入两次逐字节相同；`--twice` 另外校验流哈希，不同则退出码 2）；编码耗时在 `timing.md / timing.json`。有任何 0px 失败退出码 1。

## 基线（入库）

| 文件 | 内容 |
|---|---|
| `baseline/s0-traces-20261212/report.{md,json}` | 12 条连续滚动 trace 的字节 / 帧分布、COPY 命中率、0px 失败（= 0）、流哈希 |
| `baseline/s0-device-20261212.txt` | 真机：wheel / scroll 首个变化帧延迟中位数，drag3s fps，0px 通过 / 失败（`bench/device.py`，Settings 540x1200@240，PC 无头 Chrome） |
| `baseline/s0-corpus-clock{33,200}.txt` | 步进快照语料 786 帧、全开配置：33 ms 时钟 65708.0 KB，200 ms 时钟 44580.2 KB（与下面旧基线逐位一致；`ablate … 全开 --clock-ms N`）；S1 验收要求字节不变 |
| `baseline/mm1-20261122-clock{33,200}.txt` | 步进快照语料的消融表（旧基线，S1 验收的"字节不变"对照） |
| `baseline/mm1-device-20261122.txt` | 旧真机基线（wheel p50 88.5 / drag3s 44.6 fps） |

trace 本身不入库（~40 MB）：路径 `~/corpus/trace/motorola-motorola-razr-40/…`；重录用上面的命令，报表里的"流哈希"会变（录的是真机的实时帧），所以**验收对比的是同一份 trace 上 S1 前后两次重放**，不是重录后的对比。

## 真机基线

```sh
bench/device.py --port 8765 --out bench/baseline/<名>.txt     # 默认 wheel×5 scroll×5 drag3s×5，设备上不要有别的负载
```

## cmp 基线工具（goal-cmp 第一轮）

```sh
# 字节账（确定性）+ 耗时账：逐帧断言 Σ分项 == 帧长；HJ_LEDGER_FAST=1 只记字节与耗时（耗时轮次用它，并固定单核）
HJ_PARAMS="lossy_q=60,refine_q=0" hj-bench --twice --out OUT --ledger OUT ~/corpus/trace
# 真机（隔离实例 8201，页面 ?trace=1）：采集 → 分析（按 fid 对齐，跨端只比间隔）
MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ./dev.sh up
python3 bench/cmp_dev_run.py DIR com.android.settings:drag3s:1 …  &&  python3 bench/cmp_dev.py DIR
```

报告与口径见 `baseline/cmp-20261213-baseline/README.md`。`/frames` 追加的列见 `doc/PROTOCOL.md`。

