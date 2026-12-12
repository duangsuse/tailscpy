# S5 传输 A/B（WS vs WT）· 2026-12-12

路径：PC 无头 Chromium ⇄ 同一 Wi-Fi ⇄ razr 40（192.168.0.106:8201）。razr 没装 Tailscale；经用户同意，测试实例临时多绑 Wi-Fi 地址
（设备上 `$MM2DIR/bind_ip` 文件，令牌模式，测完删掉并恢复开发模式、只绑回环）。页面从设备地址加载，Chrome 加
`--unsafely-treat-insecure-origin-as-secure` 让它成为安全上下文；两组都从同一页面、同一路径连，只差 URL `transport=ws|wt`。
命令：`HJ_HOST=<设备地址> HJ_URL_EXTRA="&transport=wt" e2e/run.py --port 8201 --app com.android.settings --auto drag3s|wheel|scroll`，交替 4 轮（原始输出 `ab-raw.txt`）。

先修的问题：页面的 WT 分支用的是不存在的 `navigator.webTransport` → **WT 从没在浏览器里跑过**（goal-v2 §1 就记了这一条）。
改成标准 `new WebTransport(url, {serverCertificateHashes: [{algorithm:'sha-256', value: 哈希字节}]})`，读流改成攒块再拼（原来每块整体重拼，O(n²)）。

| 指标（Settings，4 轮中位） | WS | WT | WT 相对 |
|---|---|---|---|
| drag3s fps | 59.3 | 59.55 | 持平 |
| wheel 首帧 p50 ms | 118.5（1 轮无数据） | 110.0 | −7% |
| wheel 首帧 p90 ms | ~157 | ~200 | **+27%** |
| scroll 首帧 p50 ms | 100.0 | 107.2 | +7% |
| scroll 首帧 p90 ms | ~169 | ~187 | +11% |
| 0px 失败 | 0 | 0 | |

结论：p90 退化 > 10%，按规则**不默认 WT**——页面默认 WebSocket，`transport=wt` 手动开。Wi-Fi 上延迟噪声大（每轮只有 ~10 个样本），这个结论置信度低；
WT 的预期收益（输入走独立流、精修切片可取消）目前代码里没用上（只开了一条双向流），没有理由默认它。
