package hj

import android.content.Context
import android.content.ContextWrapper
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyEvent
import android.view.MotionEvent
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit

/** shell 身份冒充 com.android.shell，才能建虚拟屏、注入输入。 */
class ShellContext(base: Context) : ContextWrapper(base) {
    override fun getPackageName() = "com.android.shell"
    override fun getOpPackageName() = "com.android.shell"
    override fun getApplicationContext(): Context = this
}

fun sh(cmd: String): String = Runtime.getRuntime().exec(arrayOf("sh", "-c", cmd)).let { p ->
    val s = p.inputStream.readBytes().decodeToString() + p.errorStream.readBytes().decodeToString(); p.waitFor(); s.trim()
}

fun log(s: String) { println("[kt ] $s"); System.out.flush() }

/**
 * 平台层：虚拟屏 + ImageReader（抓屏）+ 起应用 + 注入输入。全部走反射/隐藏 API，shell 身份。
 * 线程：open/close 与 A 发来的原始触摸/按键在 Main 的命令泵线程上顺序执行；**命令泵绝不能睡**——
 * 带时间的手势（点按/滑动/滚动）在 `gest` 线程上排队执行，滚轮是一根由 `timer` 线程推进的「按住的手指」；
 * ImageReader 回调在自己的 HandlerThread 上。会注入的方法都加了锁（几个线程共用 `pointers`）。
 */
class Platform {
    private val ctx: Context
    private val dm: DisplayManager
    private val imgThread = HandlerThread("hj-img").also { it.start() }
    private var vd: VirtualDisplay? = null
    private var reader: ImageReader? = null
    var displayId = -1; private set
    private val stack = Stack { displayId }
    private var dispW = 0; private var dispH = 0
    private val gest = Executors.newSingleThreadExecutor { Thread(it, "hj-gest").also { t -> t.isDaemon = true } }
    private val timer = Executors.newSingleThreadScheduledExecutor { Thread(it, "hj-wheel").also { t -> t.isDaemon = true } }

    // 注入
    private val imInst: Any
    private val inject: java.lang.reflect.Method
    private val setDisp = InputEvent::class.java.getMethod("setDisplayId", Int::class.javaPrimitiveType)

    init {
        log("Looper.prepareMainLooper")
        Looper.prepareMainLooper()
        log("ActivityThread.systemMain")
        val at = Class.forName("android.app.ActivityThread")
        val t = at.getMethod("systemMain").invoke(null)
        ctx = ShellContext(at.getMethod("getSystemContext").invoke(t) as Context)
        log("DisplayManager")
        dm = DisplayManager::class.java.getDeclaredConstructor(Context::class.java).also { it.isAccessible = true }.newInstance(ctx)
        // InputManager.getInstance() 在 app_process 里 NPE（要 Application 上下文）；用系统上下文取服务
        val im = Class.forName("android.hardware.input.InputManager")
        imInst = ctx.getSystemService(im) ?: error("拿不到 InputManager 服务")
        inject = im.getMethod("injectInputEvent", InputEvent::class.java, Int::class.javaPrimitiveType)
        log("平台层就绪")
    }

    companion object {
        // scrcpy 4.x new_display 在 Android 14+ 用的组合（不含 SHOULD_SHOW_SYSTEM_DECORATIONS：不要状态栏/导航栏）
        const val PUBLIC = 1; const val PRESENTATION = 2; const val OWN_CONTENT_ONLY = 8; const val SUPPORTS_TOUCH = 1 shl 6
        const val ROTATES = 1 shl 7; const val DESTROY_ON_REMOVAL = 1 shl 8; const val SYSDECOR = 1 shl 9; const val TRUSTED = 1 shl 10
        const val OWN_GROUP = 1 shl 11; const val UNLOCKED = 1 shl 12; const val NO_TOUCH_FEEDBACK = 1 shl 13; const val OWN_FOCUS = 1 shl 14; const val DEVICE_GROUP = 1 shl 15
        val FLAGS = PUBLIC or PRESENTATION or OWN_CONTENT_ONLY or SUPPORTS_TOUCH or ROTATES or DESTROY_ON_REMOVAL or TRUSTED or OWN_GROUP or UNLOCKED or NO_TOUCH_FEEDBACK or OWN_FOCUS or DEVICE_GROUP
    }

    /** 建虚拟屏并把应用起到上面。失败返回原因。 */
    fun open(w: Int, h: Int, dpi: Int, pkg: String, flags: Int = FLAGS): String? {
        close()
        val comp = sh("cmd package resolve-activity --brief -c android.intent.category.LAUNCHER $pkg | tail -1")
        if (!comp.contains('/')) return "找不到 $pkg 的启动 Activity: $comp"
        // 4 张缓冲：多一张少等一次空缓冲（实测 ImageReader 回调是延迟的主导项）
        val r = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 4)
        r.setOnImageAvailableListener({ rd ->
            // 关会话时 reader 可能正在被关：任何异常都不能逃出回调线程（默认处理器会 kill -9 整个进程）
            Native.mark(3)
            try {
                val img = rd.acquireLatestImage() ?: return@setOnImageAvailableListener
                try { val p = img.planes[0]; Native.submit(p.buffer, img.width, img.height, p.rowStride) } finally { img.close() }
            } catch (e: Throwable) { if (reader === rd) log("抓屏回调出错: $e") }
        }, android.os.Handler(imgThread.looper))
        val d = try { dm.createVirtualDisplay("hj", w, h, dpi, r.surface, flags) } catch (e: Throwable) { r.close(); return "创建虚拟屏失败: ${e.cause ?: e}" }
        if (d == null) { r.close(); return "createVirtualDisplay 返回 null" }
        vd = d; reader = r; displayId = d.display.displayId; dispW = w; dispH = h
        val out = sh("am start --display $displayId -f 0x10008000 -n $comp")
        log("虚拟屏 $displayId ${w}x$h@$dpi flags=0x${flags.toString(16)}；am start: ${out.lines().joinToString(" | ")}")
        stack.poke(400, 1200)
        if (out.contains("Error") || out.contains("Exception")) { close(); return "am start 失败: $out" }
        return null
    }

    fun close() {
        val r = reader; reader = null
        r?.setOnImageAvailableListener(null, null)
        vd?.release(); vd = null
        r?.close()
        displayId = -1
        synchronized(this) { pointers.clear(); wheelDown = false; wheelTick?.cancel(false); wheelTick = null }
    }

    // ───────── 输入 ─────────
    private class Ptr(var x: Float, var y: Float)
    private val pointers = LinkedHashMap<Int, Ptr>()   // id → 位置，按按下顺序（= MotionEvent 的指针序）
    private var downTime = 0L

    private fun send(e: InputEvent) { setDisp.invoke(e, displayId); inject.invoke(imInst, e, 0); Native.mark(2) }

    private fun motion(action: Int, now: Long) {
        val n = pointers.size
        val props = Array(n) { MotionEvent.PointerProperties() }; val coords = Array(n) { MotionEvent.PointerCoords() }
        pointers.entries.forEachIndexed { i, (id, p) -> props[i].id = id; props[i].toolType = MotionEvent.TOOL_TYPE_FINGER; coords[i].x = p.x; coords[i].y = p.y; coords[i].pressure = 1f; coords[i].size = 1f }
        val e = MotionEvent.obtain(downTime, now, action, n, props, coords, 0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0)
        try { send(e) } finally { e.recycle() }
    }

    /** phase: 0 Down 1 Move 2 Up 3 Cancel。多指按 id 聚合。 */
    @Synchronized fun touch(id: Int, phase: Int, x: Float, y: Float) {
        if (displayId < 0) return
        val now = SystemClock.uptimeMillis()
        when (phase) {
            0 -> {
                if (pointers.isEmpty()) downTime = now
                pointers[id] = Ptr(x, y)
                val idx = pointers.keys.indexOf(id)
                motion(if (pointers.size == 1) MotionEvent.ACTION_DOWN else MotionEvent.ACTION_POINTER_DOWN or (idx shl MotionEvent.ACTION_POINTER_INDEX_SHIFT), now)
            }
            1 -> { val p = pointers[id] ?: return; p.x = x; p.y = y; motion(MotionEvent.ACTION_MOVE, now) }
            else -> {
                stack.poke()   // 抬手/取消之后页面可能已经跳转：异步查一次 Activity 栈深度
                val p = pointers[id] ?: return; p.x = x; p.y = y
                val idx = pointers.keys.indexOf(id)
                val act = if (phase == 3) MotionEvent.ACTION_CANCEL else if (pointers.size == 1) MotionEvent.ACTION_UP else MotionEvent.ACTION_POINTER_UP or (idx shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
                motion(act, now); pointers.remove(id)
            }
        }
    }

    @Synchronized fun key(code: Int, down: Boolean) {
        if (displayId < 0) return
        val now = SystemClock.uptimeMillis()
        val e = KeyEvent(now, now, if (down) KeyEvent.ACTION_DOWN else KeyEvent.ACTION_UP, code, 0, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD)
        send(e)
        if (!down) stack.poke()
    }

    /** 在手势线程上按顺序执行（里面可以 sleep）；命令泵线程不要自己跑带时间的手势。 */
    fun later(f: () -> Unit) = gest.execute { try { f() } catch (e: Throwable) { log("手势出错: $e") } }

    // ───────── 滚轮 = 一根按住的手指 ─────────
    // 每个滚轮事件只累加目标位移（立刻返回）；8ms 一次的定时器让手指追赶目标（每步取剩余的 40%，至少 1px），
    // 所以大格的滚轮也是几帧平滑移动，而不是一次跳一百像素。80ms 没有新滚轮就抬手（此时没有速度，不会 fling）。
    // 手指要出屏时发 CANCEL 并从起点重新按下（CANCEL 不会触发 fling）。
    private val WHEEL_ID = 20
    private var wheelDown = false
    private var wheelX0 = 0f; private var wheelY0 = 0f   // 起点（重新按下的位置）
    private var wheelX = 0f; private var wheelY = 0f     // 手指现在的位置
    private var remX = 0f; private var remY = 0f         // 还没走完的位移
    private var lastWheel = 0L
    private var wheelTick: ScheduledFuture<*>? = null

    /** 滚轮：内容跟着滚轮走 = 手指反向移动 (-dx, -dy)。 */
    @Synchronized fun wheel(x: Float, y: Float, dx: Float, dy: Float) {
        if (displayId < 0) return
        if (!wheelDown) {
            wheelX0 = x; wheelY0 = y; wheelX = x; wheelY = y; remX = 0f; remY = 0f
            touch(WHEEL_ID, 0, x, y); wheelDown = true
            wheelTick = timer.scheduleAtFixedRate({ try { wheelStep() } catch (e: Throwable) { log("滚轮出错: $e") } }, 8, 8, TimeUnit.MILLISECONDS)
        }
        remX -= dx; remY -= dy; lastWheel = SystemClock.uptimeMillis()
    }

    @Synchronized private fun wheelStep() {
        if (!wheelDown) return
        if (remX == 0f && remY == 0f) {
            if (SystemClock.uptimeMillis() - lastWheel > 80) {
                touch(WHEEL_ID, 2, wheelX, wheelY); wheelDown = false; wheelTick?.cancel(false); wheelTick = null
            }
            return
        }
        fun part(r: Float) = if (kotlin.math.abs(r) <= 1f) r else (r * 0.4f).let { if (kotlin.math.abs(it) < 1f) kotlin.math.sign(r) else it }
        val sx = part(remX); val sy = part(remY)
        val nx = wheelX + sx; val ny = wheelY + sy
        val m = 16f
        if (nx < m || ny < m || nx > dispW - m || ny > dispH - m) {
            touch(WHEEL_ID, 3, wheelX, wheelY)   // 出屏：取消（不 fling），回起点重新按
            wheelX = wheelX0; wheelY = wheelY0
            touch(WHEEL_ID, 0, wheelX, wheelY)
            return
        }
        remX -= sx; remY -= sy; wheelX = nx; wheelY = ny
        touch(WHEEL_ID, 1, nx, ny)
    }

    fun back() { key(KeyEvent.KEYCODE_BACK, true); key(KeyEvent.KEYCODE_BACK, false) }

    fun tap(x: Float, y: Float) { touch(0, 0, x, y); Thread.sleep(30); touch(0, 2, x, y) }

    /** 手指按住逐步移动，最后停一下再抬起（不 fling）；步长 ≈ 一帧。 */
    fun drag(x0: Float, y0: Float, x1: Float, y1: Float, ms: Int) {
        val steps = (ms / 16).coerceAtLeast(2)
        touch(0, 0, x0, y0)
        for (i in 1..steps) { Thread.sleep((ms / steps).toLong()); touch(0, 1, x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps) }
        Thread.sleep(60)
        touch(0, 2, x1, y1)
    }
}
