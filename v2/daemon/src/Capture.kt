package hj

import android.graphics.PixelFormat
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.os.HandlerThread

/** [Capture] 的实现：DisplayManager 隐藏 API 建虚拟屏 + ImageReader（4 缓冲）；ImageReader 回调在自己的 HandlerThread 上。 */
class VirtualDisplayCapture(private val env: ShellEnv, private val a11y: A11y) : Capture {
    private val imgThread = HandlerThread("hj-img").also { it.start() }
    private var vd: VirtualDisplay? = null
    private var reader: ImageReader? = null
    override var displayId = -1; private set
    override var width = 0; private set
    override var height = 0; private set

    companion object {
        // scrcpy 4.x new_display 在 Android 14+ 用的组合（不含 SHOULD_SHOW_SYSTEM_DECORATIONS：不要状态栏/导航栏）
        const val PUBLIC = 1; const val PRESENTATION = 2; const val OWN_CONTENT_ONLY = 8; const val SUPPORTS_TOUCH = 1 shl 6
        const val ROTATES = 1 shl 7; const val DESTROY_ON_REMOVAL = 1 shl 8; const val SYSDECOR = 1 shl 9; const val TRUSTED = 1 shl 10
        const val OWN_GROUP = 1 shl 11; const val UNLOCKED = 1 shl 12; const val NO_TOUCH_FEEDBACK = 1 shl 13; const val OWN_FOCUS = 1 shl 14; const val DEVICE_GROUP = 1 shl 15
        val FLAGS = PUBLIC or PRESENTATION or OWN_CONTENT_ONLY or SUPPORTS_TOUCH or ROTATES or DESTROY_ON_REMOVAL or TRUSTED or OWN_GROUP or UNLOCKED or NO_TOUCH_FEEDBACK or OWN_FOCUS or DEVICE_GROUP
    }

    override fun open(w: Int, h: Int, dpi: Int, pkg: String): String? {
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
        val d = try { env.dm.createVirtualDisplay("hj", w, h, dpi, r.surface, FLAGS) } catch (e: Throwable) { r.close(); return "创建虚拟屏失败: ${e.cause ?: e}" }
        if (d == null) { r.close(); return "createVirtualDisplay 返回 null" }
        vd = d; reader = r; displayId = d.display.displayId; width = w; height = h
        val out = sh("am start --display $displayId -f 0x10008000 -n $comp")
        log("虚拟屏 $displayId ${w}x$h@$dpi flags=0x${FLAGS.toString(16)}；am start: ${out.lines().joinToString(" | ")}")
        a11y.poke(400, 1200)
        if (out.contains("Error") || out.contains("Exception")) { close(); return "am start 失败: $out" }
        return null
    }

    override fun close() {
        val r = reader; reader = null
        r?.setOnImageAvailableListener(null, null)
        vd?.release(); vd = null
        r?.close()
        displayId = -1
    }
}
