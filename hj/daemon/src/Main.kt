package hj

import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder

// 用法（在 B 上）：
//   app_process -Djava.class.path=/data/local/tmp/mm2/hj.dex /system/bin hj.MainKt <libhj_host.so> <端口> <64位十六进制令牌|dev> <web目录> [fps=60] [zstd级别=3] [历史帧=4]
// 令牌写 dev = 开发模式：不验令牌、不监听 Tailscale 网卡，只有回环（adb forward）能到。
// 只允许白名单里的包（.so 同目录的 whitelist.txt）。
/** 白名单不写死：读 .so 同目录的 whitelist.txt（daemon/run.sh 从 hj/whitelist.txt 推过来；一行一个包名，# 开头是注释）。 */
fun loadWhitelist(dir: File): List<String> =
    File(dir, "whitelist.txt").readLines().map { it.substringBefore('#').trim() }.filter { it.isNotEmpty() }


fun main(args: Array<String>) {
    if (args.size < 4) { System.err.println("用法: hj.MainKt <so> <port> <token64hex|dev> <webdir> [fps] [level] [hist]"); return }
    // Android 的默认处理器遇到任何线程的未捕获异常都会 kill -9 整个进程；这里只记日志，让服务继续
    Thread.setDefaultUncaughtExceptionHandler { t, e -> log("线程 ${t.name} 未捕获异常: $e"); e.printStackTrace(System.out); System.out.flush() }
    val dir = File(args[0]).absoluteFile.parentFile
    val whitelist = try { loadWhitelist(dir) } catch (e: Exception) { System.err.println("读不到白名单 ${dir}/whitelist.txt: $e"); return }
    if (whitelist.isEmpty()) { System.err.println("白名单为空：${dir}/whitelist.txt"); return }
    log("白名单 ${whitelist.size} 个包")
    log("加载 ${args[0]}")
    System.load(args[0])
    val events = ByteBuffer.allocateDirect(64 * 1024).order(ByteOrder.LITTLE_ENDIAN)
    log("启动服务")
    val err = Native.start(args[1].toInt(), args[3], args[2], whitelist.joinToString(","), args.getOrNull(4)?.toInt() ?: 60, args.getOrNull(5)?.toInt() ?: 3, args.getOrNull(6)?.toInt() ?: 4,
        android.os.Build.VERSION.SDK_INT, android.os.Build.MODEL, events)
    if (err.isNotEmpty()) { System.err.println("启动失败: $err"); return }
    log("初始化平台层")
    val env = ShellEnv()
    lateinit var capture: Capture
    val a11y: A11y = DumpsysA11y { capture.displayId }
    capture = VirtualDisplayCapture(env, a11y)
    val input: Input = ShellInput(env, capture, a11y)
    val settings: Settings = GlobalSettings(args[1].toInt(), File("/data/local/tmp/hj-settings"))   // 状态目录固定且各实例共用：动画 / 模糊是设备全局设置，实例各存一份会互相把“原值”记成 0（S1 发现）
    val pf = Platform(capture, input, settings)
    Runtime.getRuntime().addShutdownHook(Thread { settings.restore() })
    log("就绪：127.0.0.1:${args[1]}  uid=${android.os.Process.myUid()} sdk=${android.os.Build.VERSION.SDK_INT} ${android.os.Build.MODEL}")
    while (true) {
        val n = Native.waitEvents()
        if (n < 0) break
        events.clear()
        var p = 0
        while (p < n) {
            val kind = events.get(p).toInt(); val len = events.getShort(p + 2).toInt() and 0xffff
            val b = p + 4; p += 4 + len
            try { dispatch(pf, kind, events, b, len) } catch (e: Throwable) { log("命令 $kind 出错: ${e.cause ?: e}") }
        }
    }
    pf.capture.close()
}

/** 命令泵用到的四个接口。 */
class Platform(val capture: Capture, val input: Input, val settings: Settings)

fun dispatch(pf: Platform, kind: Int, b: ByteBuffer, o: Int, len: Int) {
    val input = pf.input
    when (kind) {
        1 -> { // OPEN: w h dpi fps (i32) + pkg
            val w = b.getInt(o); val h = b.getInt(o + 4); val dpi = b.getInt(o + 8)
            val pkg = String(ByteArray(len - 16) { b.get(o + 16 + it) })
            pf.settings.disable()
            input.reset()
            val err = pf.capture.open(w, h, dpi, pkg)
            Native.sessionReady(pf.capture.displayId, err)
        }
        2 -> { pf.capture.close(); input.reset(); pf.settings.restore(); log("会话关闭") }
        3 -> input.touch(b.get(o).toInt() and 255, b.get(o + 1).toInt(), b.getFloat(o + 4), b.getFloat(o + 8))   // id phase pressure pad x y t
        4 -> input.key(b.getShort(o).toInt() and 0xffff, b.get(o + 2).toInt() != 0, if (len >= 10) b.getShort(o + 8).toInt() and 0xffff else 0)   // code down pad t(u32) meta
        5 -> input.wheel(b.getFloat(o), b.getFloat(o + 4), b.getFloat(o + 8), b.getFloat(o + 12))   // 滚轮：不阻塞，见 ShellInput.wheel
        7 -> input.clipSet(String(ByteArray(len) { b.get(o + it) }, Charsets.UTF_8))   // 把 B 的剪贴板设成这段文字
        8 -> { // 读剪贴板：binder 调用放手势线程，命令泵不等；结果经 Native.clipReply 回 Rust
            val rid = b.getInt(o)
            input.later { Native.clipReply(rid, try { input.clipGet() } catch (e: Throwable) { null }) }
        }
        9 -> input.text(String(ByteArray(len) { b.get(o + it) }, Charsets.UTF_8))   // 在焦点处输入文字
        6 -> { // 手势: kind pad ms(u16) + 4×f32。带时间的手势放到手势线程，命令泵不能睡
            val k = b.get(o).toInt(); val ms = b.getShort(o + 2).toInt() and 0xffff
            val a = b.getFloat(o + 4); val c = b.getFloat(o + 8); val d = b.getFloat(o + 12); val e = b.getFloat(o + 16)
            when (k) { 0 -> input.later { input.tap(a, c) }; 1 -> input.later { input.drag(a, c, d, e, ms.coerceAtLeast(50)) }; 2 -> input.later { input.drag(a, c, a + d, c + e, ms.coerceAtLeast(50)) }; 3 -> input.back() }
        }
    }
}
