# 探针结果 · motorola-motorola-razr-40

由 `node e2e/probe.mjs` 产出（原始数据 `probe-motorola-motorola-razr-40.json`），`node e2e/probe-md.mjs` 渲染。不通过的项后续任务以“采用的回退”为准。

| 探针 | 结果 | 通过 / 不通过 | 采用的回退 |
| --- | --- | --- | --- |
| P1 滚轮与远跳 | 11 个 App，2 个精确（明细见下） | 部分通过 | 有动画 / 不支持 / 不精确的容器用分步拖动；不支持动作远跳的走连续大步滚轮 |
| P2 虚拟屏 A11y | 取树 IPC p50 13.9 ms / p95 21.1 ms（首次 84 ms）；取树期间出 3 帧；rowIndex 有；203 节点 | 通过 | 无需 |
| P3 超高虚拟屏 / configChanges | 未做：tall 默认关（GOAL §7 第 4 条），M4 任务 43 前不需要；需要 VirtualDisplay.resize 与采集 Surface 重建 | 未判定 | tall 关 |
| P4 输入法策略 | ASCII 走 keys，中文走 paste；输入框内容 ["wifi你好"]；虚拟屏 IME 策略设为 HIDE，之后 mInputShown=false | 文本可输入 | 无需 |
| P5 传输 / DERP 抖动 | 待做 | 待做 | — |
| P6 栈回调 | 未测回调；M0 全程用 `dumpsys` 查询（几十 ms，按需调用） | 未判定 | 用查询 |
| P7 熄屏 | mStayOn=true 表示设备正在充电且开着“充电时保持唤醒”，熄屏键被系统忽略；不得改表外设置，需拔电或用户关掉该开发者选项后再测 2026-11-22 未复测：熄屏会打断用户正在用的物理屏。 mWakefulness=Awake | 未测，按不通过处理 | 会话期间保持亮屏并调低亮度（host 持唤醒锁） |
| P8 设置还原（含看门狗） | kill -9 后 572 ms 内四项设置回到原值（含 adb 往返）；原值 {"window_animation_scale":"1.0","transition_animation_scale":"1.0","animator_duration_scale":"1.0","disable_window_blurs":"0"} | 通过 | — |
| JPEG 编码速度（rd，B 上） | q50: 9.4 ms/MP（118582 B）；q70: 9.5 ms/MP（137862 B）；q90: 16.7 ms/MP（232091 B）。rd 的 jpeg-encoder，aarch64 release，1080x2640 设置首屏（rd/tests/fixtures），7 次中位数；cargo ndk -t arm64-v8a build --release -p rd --example jpegbench 后推到 B 运行 | 已量 | 用于定 `ahead_margin_ms` 与分片参数（实际编码用 rd 这一路） |
| JPEG 编码速度（B） | q50: 18.7 ms/MP（95967 B）；q70: 18.8 ms/MP（114598 B）；q90: 19.1 ms/MP（163167 B）。B 端 Bitmap.compress(JPEG)，1080x2640 整屏，中位数；设置首页（文字为主） | 已量 | 用于定 `ahead_margin_ms` 与分片参数 |

## P1 明细

| App | 容器 | F_eff（像素/格） | 公式 (N+0.5)/F_eff 的 1/5/37/120/333 像素 | 结论 | 到边 | 远跳 | 右缘滚动条 sb_w / 滑块 L |
| --- | --- | --- | --- | --- | --- | --- | --- |
| com.azefsw.audioconnect | RecyclerView  | — | — | 不支持滚轮（v=-1 无位移） | — | — | — |
| com.miui.calculator | — | — | — | 无竖直滚动容器 | — | — | — |
| com.android.settings | ScrollView com.android.settings:id/settings_homepage_container | 357 | 0 / 4 / 36 / 119 / 332 | 近似（0/5 精确） | 无 | — | 未测到 |
| com.absinthe.libchecker | RecyclerView  | 168 | 1 / 5 / 37 / 120 / 333 | 精确 | 有位移（回弹/未到底） | — | 21 px / 2472 px（x≥1059） |
| com.sirma.mobile.bible.android | — | — | — | 无竖直滚动容器 | — | — | — |
| de.szalkowski.activitylauncher | ScrollView de.szalkowski.activitylauncher:id/content_main | 168 | 0 / 0 / 0 / 188 / 333 | 近似（1/5 精确） | 有位移（回弹/未到底） | — | 未测到 |
| com.android.calendar | — | — | — | 无竖直滚动容器 | — | — | — |
| InfinityLoop1309.NewPipeEnhanced | GridView InfinityLoop1309.NewPipeEnhanced:id/items_list | 168 | 1 / 5 / 37 / 120 / 333 | 精确 | 无 | — | 11 px / 722 px（x≥1069） |
| org.qpython.qpy | — | — | — | 无竖直滚动容器 | — | — | — |
| com.and96.aggregator_news | — | — | — | 无竖直滚动容器 | — | — | — |
| com.aefyr.sai | — | — | — | 无竖直滚动容器 | — | — | — |

滚动条实测：sb_w 最大 21 px（回填参数 `sb_w`），滑块 L 最大 2472 px（内容只比视口略高时滑块接近整屏高，L 只作步长先验，用不一致行长度自标定，见 GOAL §7 第 12 条）。“未测到”= 滚完 150 ms 时没画滑块、或窄带外内容仍在变。

com.android.settings：每次位移都恰好是 N−1（系统性偏 1 px，不是随机误差）。按 (N+1.5)/F_eff 注入可能精确，留给 M2 的 heuristics.rs 按容器标定，M0 结论仍为“近似”。
