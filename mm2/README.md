# mm2 · 活镜

把 B（Android 设备）上单个 App 的虚拟屏传到 A（浏览器），并把点按 / 滑动 / 滚轮 / 按键 / 返回注入回 B。
文字逐像素锐利，滚回见过的内容不重新下载（tile 地图 + 池）。设计与任务见 [doc/](doc/README.md)，执行入口 [doc/70-tasks.md](doc/70-tasks.md)。

## 环境

```sh
mise install                       # 固定 rust / node / kotlin / cargo-ndk（.mise.toml）
rustup target add wasm32-unknown-unknown aarch64-linux-android
export CARGO_TARGET_DIR=$HOME/.cache/mm2/target TMPDIR=$HOME/.cache/mm2/tmp   # 产物放磁盘，/tmp 是 tmpfs
mkdir -p $CARGO_TARGET_DIR $TMPDIR /tmp/mm2
```

设备端构建用 `daemon/build.sh` 里的路径：Android SDK `~/.local/share/mise/installs/android-sdk/latest`
（platform android-35、build-tools 35.0.0、NDK 30.0.16248370，可用 `ANDROID_HOME` / `ANDROID_NDK_HOME` 覆盖）。
变量：`MM2DIR`（设备目录，默认 `/data/local/tmp/mm2`）、`MM2_PORT`（8200）、`MM2_MOCK_PORT`（18099）。
**测试实例用 `MM2DIR=/data/local/tmp/mm2-test` 和端口 8201**；不碰 mm1（`/data/local/tmp/hj`、8000/8001）和 huoj。

## 每个工具一条命令

| 做什么 | 命令 | 要设备 |
|---|---|---|
| 单元测试（58 个） | `cargo test --workspace` | 否 |
| 免真机回归（假 B 端 + 无头 Chrome + 0px 校验 + tile 地图对账） | `viewer/test.sh` | 否 |
| 构建全套（WASM + NDK .so + Kotlin dex → `daemon/out/`） | `daemon/build.sh` | 否 |
| 起假 B 端手动看页面 | `cargo run --release -p hj-viewer --example mock_b -- 18099`，打开 `http://127.0.0.1:18099/?t=6162…`（令牌 `ab`×32） | 否 |
| 一键自检（测试 → 构建 → 免真机回归） | `./check.sh` | 否 |
| 一键自检 + 真机（8201 测试实例） | `./check.sh <序列号>` | 是 |
| 推构建并起守护进程 | `MM2DIR=/data/local/tmp/mm2-test daemon/run.sh <序列号> 8201` | 是 |
| 停守护进程 | `MM2DIR=/data/local/tmp/mm2-test daemon/run.sh <序列号> 8201 stop` | 是 |
| 真机 e2e（延迟分段、逐帧 0px、长截图对账） | `e2e/run.py --port 8201 --app com.android.settings --auto wheel\|scroll\|fling\|back\|canvas` | 是 |
| 语料基线（模拟时钟 33 ms） | `cargo run --release -p hj-codec --example corpus -- ~/corpus/razr-20261117` | 否 |
| 消融 | `cargo run --release -p hj-codec --example ablate -- ~/corpus/razr-20261117` | 否 |
| **一条命令拉起**（缺产物 / 源码更新才构建 → 推到 B → 起 host → 转发 → 打印查看页地址；已在跑就复用） | `./dev.sh`（`status` / `logs` / `stop [--force]`；测试实例 `MM2_PORT=8201 MM2DIR=/data/local/tmp/mm2-test ./dev.sh`） | 是 |
| bench 闸门 / 录制器 | 待做（N8.2 / N8.1） | — |

语料正在被采集时（`pgrep -f '[r]ig.py'` 有输出）不要跑 corpus / ablate。

## 注意

- host 运行时 `uiautomator dump` 与 `UiAutomation` 互斥（同一时间只有一个持有者）。
- 令牌：设备上 `$MM2DIR/token`（持久化），PC 上 `/tmp/mm2/token.<端口>`。
- `doc/PROTOCOL.md` 是 mm1 基线协议文档，codec / host 的文档同步测试读它。
