package hj

import android.content.Context
import android.content.ContextWrapper
import android.hardware.display.DisplayManager
import android.os.Looper
import android.view.InputEvent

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
 * app_process 里的系统上下文与隐藏 API 句柄（全部走反射，shell 身份）。Capture 与 Input 共用，其他接口不碰它。
 * 注意：`UiAutomation` 全局只能有一个持有者，只在 A11y 里持有（现阶段 A11y 走 dumpsys，不持有）。
 */
class ShellEnv {
    val ctx: Context
    val dm: DisplayManager
    val imInst: Any
    val inject: java.lang.reflect.Method
    val setDisp = InputEvent::class.java.getMethod("setDisplayId", Int::class.javaPrimitiveType)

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
}
