package hj

import android.content.Context
import android.content.ContextWrapper
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.media.ImageReader
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.InputEvent
import android.view.MotionEvent

// M0a 探针：shell 身份下 反射创建 VirtualDisplay、起应用、读回帧、注入触摸、resize。
// 用法: app_process ... hj.Spike [包名]

class ShellContext(base: Context) : ContextWrapper(base) {
    override fun getPackageName() = "com.android.shell"
    override fun getOpPackageName() = "com.android.shell"
    override fun getApplicationContext(): Context = this
}

fun step(name: String, f: () -> String) {
    val t = SystemClock.elapsedRealtime()
    try { println("[ok ] $name: ${f()} (${SystemClock.elapsedRealtime() - t}ms)") }
    catch (e: Throwable) { println("[FAIL] $name: ${(e.cause ?: e)}") }
}

fun sh(cmd: String): String = Runtime.getRuntime().exec(arrayOf("sh", "-c", cmd)).let { p ->
    val s = p.inputStream.readBytes().decodeToString() + p.errorStream.readBytes().decodeToString(); p.waitFor(); s.trim()
}

var lastHash = 0
fun nonBlack(r: ImageReader, waitMs: Long): String {
    val end = SystemClock.elapsedRealtime() + waitMs
    var frames = 0; var stats = "（无新帧，沿用上次）"
    while (SystemClock.elapsedRealtime() < end) {
        val img = r.acquireLatestImage()
        if (img == null) { Thread.sleep(20); continue }
        frames++
        val p = img.planes[0]; val b = p.buffer; val rs = p.rowStride
        val colors = HashSet<Int>(); var h = 0
        var y = 0
        while (y < img.height) {
            var x = 0
            while (x < img.width) {
                val o = y * rs + x * 4
                val c = (b.get(o).toInt() and 255) shl 16 or ((b.get(o + 1).toInt() and 255) shl 8) or (b.get(o + 2).toInt() and 255)
                colors.add(c); h = h * 31 + c
                x += 8
            }
            y += 8
        }
        stats = "${img.width}x${img.height} colors=${colors.size} hash=${h.toString(16)}"
        lastHash = h
        img.close()
    }
    return "frames=$frames $stats"
}

object Spike { @JvmStatic fun main(args: Array<String>) {
    val pkg = args.firstOrNull() ?: "com.android.settings"
    println("uid=${android.os.Process.myUid()} sdk=${android.os.Build.VERSION.SDK_INT}")
    Looper.prepareMainLooper()
    lateinit var ctx: Context
    step("ActivityThread.systemMain") {
        val at = Class.forName("android.app.ActivityThread")
        val t = at.getMethod("systemMain").invoke(null)
        ctx = ShellContext(at.getMethod("getSystemContext").invoke(t) as Context); "ok"
    }
    val dm = DisplayManager::class.java.getDeclaredConstructor(Context::class.java).also { it.isAccessible = true }.newInstance(ctx)
    var w = 1080; var h = 2400
    val reader = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 3)
    // PUBLIC|PRESENTATION|OWN_CONTENT_ONLY|SUPPORTS_TOUCH|ROTATES_WITH_CONTENT|DESTROY_CONTENT_ON_REMOVAL|TRUSTED(1<<10)|OWN_DISPLAY_GROUP|OWN_FOCUS(1<<14)
    val flags = (1 shl 0) or (1 shl 1) or (1 shl 3) or (1 shl 6) or (1 shl 8) or (1 shl 10)
    var vd: android.hardware.display.VirtualDisplay? = null
    val base = (1 shl 0) or (1 shl 1) or (1 shl 3) or (1 shl 6) or (1 shl 7) or (1 shl 8)
    val sets = listOf(
        "base" to base,
        "base+TRUSTED" to (base or (1 shl 10)),
        "base+TRUSTED+GROUP+UNLOCKED+FOCUS" to (base or (1 shl 10) or (1 shl 11) or (1 shl 12) or (1 shl 14)),
        "base+SYSDECOR" to (base or (1 shl 9)),
    )
    if (args.getOrNull(1) == "hold") {
        val d = dm.createVirtualDisplay("hj-hold", w, h, 420, reader.surface, base or (1 shl 9) or (1 shl 10) or (1 shl 11) or (1 shl 12) or (1 shl 13))
        println("HOLD display=${d.display.displayId}"); System.out.flush()
        Thread.sleep(80000); return
    }
    val comp = sh("cmd package resolve-activity --brief -c android.intent.category.LAUNCHER $pkg | tail -1")
    for ((name, f) in sets) {
        var landed = false
        step("flags=$name(0x${f.toString(16)})") {
            val d = dm.createVirtualDisplay("hj-spike", w, h, 420, reader.surface, f)
            val did = d.display.displayId
            Thread.sleep(300)
            val out = sh("am start --display $did -n $comp")
            Thread.sleep(1200)
            val dump = sh("dumpsys activity activities | grep -E 'Display #|ResumedActivity:'")
            landed = Regex("Display #$did \\(activities[^\\n]*\\n\\s+(?:.*\\n)*?\\s*ResumedActivity:.*settings").containsMatchIn(dump)
            vd = d
            "display=$did landed=$landed | ${out.lines().firstOrNull()}\n$dump"
        }
        if (landed) break
        vd?.release(); vd = null
    }
    val v = vd ?: return
    val id = v.display.displayId

    step("dumpsys") { sh("dumpsys activity activities | grep -E 'Display #|topResumedActivity|ResumedActivity:|Task display|displayId' | head -20") }
    step("读回帧(应用已起)") { nonBlack(reader, 4000) }

    // 注入触摸：InputManager.getInstance().injectInputEvent + InputEvent.setDisplayId
    step("injectInputEvent 触摸 → display $id") {
        val im = Class.forName("android.hardware.input.InputManager")
        val inst = im.getMethod("getInstance").invoke(null)
        val inject = im.getMethod("injectInputEvent", InputEvent::class.java, Int::class.javaPrimitiveType)
        val setDisp = InputEvent::class.java.getMethod("setDisplayId", Int::class.javaPrimitiveType)
        val now = SystemClock.uptimeMillis()
        val ok = (listOf(MotionEvent.ACTION_DOWN to 0L, MotionEvent.ACTION_UP to 50L)).map { (a, dt) ->
            val e = MotionEvent.obtain(now, now + dt, a, w / 2f, h * 0.45f, 1f, 1f, 0, 1f, 1f, 0, 0)
            e.source = InputDevice.SOURCE_TOUCHSCREEN
            setDisp.invoke(e, id)
            inject.invoke(inst, e, 0) as Boolean  // 0 = ASYNC
        }
        "返回 $ok"
    }
    step("读回帧(点击后)") { nonBlack(reader, 1500) }
    step("对照：input -d $id tap") { sh("input -d $id tap 540 1080"); nonBlack(reader, 1500) }
    step("读回帧(点击后)-旧") { nonBlack(reader, 1500) }
    println("  点击前后的差异请用 dumpsys 或第二轮实验确认；当前前台: " + sh("dumpsys activity activities | grep -m3 -E 'topResumedActivity|mResumedActivity'"))

    step("VirtualDisplay.resize 720x1600") {
        v.resize(720, 1600, 320); Thread.sleep(500)
        val d = v.display; "display now ${d.width}x${d.height}"
    }
    step("UiAutomation 连接") {
        val c = Class.forName("android.app.UiAutomationConnection").getConstructor().newInstance()
        val ua = Class.forName("android.app.UiAutomation").getConstructor(Looper::class.java, Class.forName("android.app.IUiAutomationConnection"))
            .newInstance(Looper.getMainLooper(), c)
        ua.javaClass.getMethod("connect").invoke(ua)
        val info = ua.javaClass.getMethod("getServiceInfo").invoke(ua) as android.accessibilityservice.AccessibilityServiceInfo
        info.flags = info.flags or android.accessibilityservice.AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS
        ua.javaClass.getMethod("setServiceInfo", android.accessibilityservice.AccessibilityServiceInfo::class.java).invoke(ua, info)
        Thread.sleep(300)
        val m = ua.javaClass.getMethod("getWindowsOnAllDisplays")
        @Suppress("UNCHECKED_CAST") val all = m.invoke(ua) as android.util.SparseArray<List<android.view.accessibility.AccessibilityWindowInfo>>
        val sb = StringBuilder()
        for (i in 0 until all.size()) sb.append("display ${all.keyAt(i)}: ${all.valueAt(i).size} windows; ")
        val ws = all.get(id)
        val n = ws?.firstOrNull()?.root
        sb.append("虚拟屏根节点 pkg=${n?.packageName} class=${n?.className} 子节点=${n?.childCount}")
        sb.toString()
    }
    v.release(); reader.close()
    println("done")
    Runtime.getRuntime().halt(0)
} }
