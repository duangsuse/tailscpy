package hj

import android.content.ClipData
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit

/**
 * [Input] 的实现：shell 身份经 InputManager 注入，只发往虚拟屏。
 * 线程：A 发来的原始触摸 / 按键在 Main 的命令泵线程上顺序执行；**命令泵绝不能睡**——
 * 带时间的手势（点按 / 滑动 / 滚动）在 `gest` 线程上排队执行，滚轮是一根由 `timer` 线程推进的「按住的手指」。
 * 会注入的方法都加了锁（几个线程共用 `pointers`）。
 */
class ShellInput(private val env: ShellEnv, private val cap: Capture, private val a11y: A11y) : Input {
    private val gest = Executors.newSingleThreadExecutor { Thread(it, "hj-gest").also { t -> t.isDaemon = true } }
    private val timer = Executors.newSingleThreadScheduledExecutor { Thread(it, "hj-wheel").also { t -> t.isDaemon = true } }

    private class Ptr(var x: Float, var y: Float)
    private val pointers = LinkedHashMap<Int, Ptr>()   // id → 位置，按按下顺序（= MotionEvent 的指针序）
    private var downTime = 0L

    private fun send(e: InputEvent) { env.setDisp.invoke(e, cap.displayId); env.inject.invoke(env.imInst, e, 0); Native.mark(2) }

    private fun motion(action: Int, now: Long) {
        val n = pointers.size
        val props = Array(n) { MotionEvent.PointerProperties() }; val coords = Array(n) { MotionEvent.PointerCoords() }
        pointers.entries.forEachIndexed { i, (id, p) -> props[i].id = id; props[i].toolType = MotionEvent.TOOL_TYPE_FINGER; coords[i].x = p.x; coords[i].y = p.y; coords[i].pressure = 1f; coords[i].size = 1f }
        val e = MotionEvent.obtain(downTime, now, action, n, props, coords, 0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0)
        try { send(e) } finally { e.recycle() }
    }

    @Synchronized override fun touch(id: Int, phase: Int, x: Float, y: Float) {
        if (cap.displayId < 0) return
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
                a11y.poke()   // 抬手/取消之后页面可能已经跳转：异步查一次 Activity 栈深度
                val p = pointers[id] ?: return; p.x = x; p.y = y
                val idx = pointers.keys.indexOf(id)
                val act = if (phase == 3) MotionEvent.ACTION_CANCEL else if (pointers.size == 1) MotionEvent.ACTION_UP else MotionEvent.ACTION_POINTER_UP or (idx shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
                motion(act, now); pointers.remove(id)
            }
        }
    }

    // 按键重复：同一个键没抬起就又来了 DOWN = 长按重复（repeat 递增，downTime 不变），应用据此区分「按住」与「再按一次」
    private var keyCode = -1; private var keyDownTime = 0L; private var keyRepeat = 0

    @Synchronized override fun key(code: Int, down: Boolean, meta: Int) {
        if (cap.displayId < 0) return
        val now = SystemClock.uptimeMillis()
        val downTime: Long
        if (down) {
            if (code == keyCode) keyRepeat++ else { keyCode = code; keyDownTime = now; keyRepeat = 0 }
            downTime = keyDownTime
        } else {
            downTime = if (code == keyCode) keyDownTime else now
            if (code == keyCode) keyCode = -1
        }
        val e = KeyEvent(downTime, now, if (down) KeyEvent.ACTION_DOWN else KeyEvent.ACTION_UP, code, if (down) keyRepeat else 0, meta, -1, 0, 0, InputDevice.SOURCE_KEYBOARD)
        send(e)
        if (!down) a11y.poke()
    }

    // 剪贴板服务按「调用包名」校验：用 ShellContext 自己构造（系统上下文取出的实例包名是 android，会被 AppOps 拒绝）
    private val clip: android.content.ClipboardManager? by lazy {
        try {
            android.content.ClipboardManager::class.java.getDeclaredConstructor(Context::class.java, Handler::class.java)
                .also { it.isAccessible = true }.newInstance(env.ctx, Handler(Looper.getMainLooper()))
        } catch (e: Throwable) { log("剪贴板服务不可用: $e"); null }
    }

    override fun clipSet(s: String) {
        try { clip?.setPrimaryClip(ClipData.newPlainText("hj", s)) } catch (e: Throwable) { log("写剪贴板失败: $e") }
    }

    override fun clipGet(): String? = try {
        clip?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(env.ctx)?.toString()
    } catch (e: Throwable) { log("读剪贴板失败: $e"); null }

    @Synchronized override fun text(s: String) {
        if (cap.displayId < 0 || s.isEmpty()) return
        // 纯 ASCII 且虚拟键盘字符表映射得出来 → 逐键注入（大写 / 符号带 Shift，应用看到的就是真按键）；
        // 其余（中文、emoji、控制字符）整段写剪贴板再按 PASTE
        val evs = if (s.all { it.code in 32..126 || it == '\n' }) KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD).getEvents(s.toCharArray()) else null
        if (evs != null) { for (e in evs) send(e); a11y.poke(); return }
        clipSet(s)
        val now = SystemClock.uptimeMillis()
        send(KeyEvent(now, now, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_PASTE, 0, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD))
        send(KeyEvent(now, now, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_PASTE, 0, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD))
        a11y.poke()
    }

    override fun later(f: () -> Unit) = gest.execute { try { f() } catch (e: Throwable) { log("手势出错: $e") } }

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
    private var justPressed = false   // 刚因出屏重新按下、还没走成一步

    private fun wheelUp(phase: Int) {
        touch(WHEEL_ID, phase, wheelX, wheelY); wheelDown = false; remX = 0f; remY = 0f; justPressed = false
        wheelTick?.cancel(false); wheelTick = null
    }

    @Synchronized override fun wheel(x: Float, y: Float, dx: Float, dy: Float) {
        if (cap.displayId < 0) return
        if (!wheelDown) {
            wheelX0 = x; wheelY0 = y; wheelX = x; wheelY = y; remX = 0f; remY = 0f
            touch(WHEEL_ID, 0, x, y); wheelDown = true
            wheelTick = timer.scheduleAtFixedRate({ try { wheelStep() } catch (e: Throwable) { log("滚轮出错: $e") } }, 8, 8, TimeUnit.MILLISECONDS)
        }
        // 积压上限 4 屏：来回猛滚时不攒出走不完的位移
        val lim = 4f * maxOf(cap.width, cap.height)
        remX = (remX - dx).coerceIn(-lim, lim); remY = (remY - dy).coerceIn(-lim, lim); lastWheel = SystemClock.uptimeMillis()
    }

    @Synchronized private fun wheelStep() {
        if (!wheelDown) return
        val idle = SystemClock.uptimeMillis() - lastWheel
        if (remX == 0f && remY == 0f) {
            if (idle > 80) wheelUp(2)
            return
        }
        // 兜底：最后一个滚轮事件之后 1.5s 还没走完，丢掉剩余位移抬手（手指绝不能一直按着，否则 App 卡在这个手势里、后续输入全无效）
        if (idle > 1500) { log("滚轮积压没走完（${remX}, ${remY}），抬手"); wheelUp(3); return }
        // 每步取剩余的 40%，至少 1px，至多 48px（一步跨太大必然出屏）
        fun part(r: Float) = if (kotlin.math.abs(r) <= 1f) r else (r * 0.4f).let { if (kotlin.math.abs(it) < 1f) kotlin.math.sign(r) else it }.coerceIn(-48f, 48f)
        val sx = part(remX); val sy = part(remY)
        val nx = wheelX + sx; val ny = wheelY + sy
        val m = 16f
        if (nx < m || ny < m || nx > cap.width - m || ny > cap.height - m) {
            if (justPressed) { log("滚轮重新按下后仍无处可走，抬手"); wheelUp(3); return }
            touch(WHEEL_ID, 3, wheelX, wheelY)   // 出屏：取消（不 fling），到运动方向的反侧重新按，保证有空间
            wheelX = when { sx < 0 -> cap.width * 0.75f; sx > 0 -> cap.width * 0.25f; else -> wheelX0 }
            wheelY = when { sy < 0 -> cap.height * 0.75f; sy > 0 -> cap.height * 0.25f; else -> wheelY0 }
            touch(WHEEL_ID, 0, wheelX, wheelY); justPressed = true
            return
        }
        justPressed = false
        remX -= sx; remY -= sy; wheelX = nx; wheelY = ny
        touch(WHEEL_ID, 1, nx, ny)
    }

    override fun back() { key(KeyEvent.KEYCODE_BACK, true, 0); key(KeyEvent.KEYCODE_BACK, false, 0) }

    override fun tap(x: Float, y: Float) { touch(0, 0, x, y); Thread.sleep(30); touch(0, 2, x, y) }

    /** 手指按住逐步移动，最后停一下再抬起（不 fling）；步长 ≈ 一帧。 */
    override fun drag(x0: Float, y0: Float, x1: Float, y1: Float, ms: Int) {
        val steps = (ms / 16).coerceAtLeast(2)
        touch(0, 0, x0, y0)
        for (i in 1..steps) { Thread.sleep((ms / steps).toLong()); touch(0, 1, x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps) }
        Thread.sleep(60)
        touch(0, 2, x1, y1)
    }

    @Synchronized override fun reset() { keyCode = -1; pointers.clear(); wheelDown = false; remX = 0f; remY = 0f; justPressed = false; wheelTick?.cancel(false); wheelTick = null }
}
