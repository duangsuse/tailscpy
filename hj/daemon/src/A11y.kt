package hj

import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * 会话任务的 Activity 栈深度（返回键会一层层退多少次）：shell 身份读 `dumpsys activity activities` 里虚拟屏那一段的 `Hist #N`。
 * 一次查询约 50–80ms（含 adb 之外的进程启动），所以绝不放在热路径上：输入抬手/按键之后异步查，延后几百毫秒各一次
 * （跳转与加载有先后），查到就交给 Rust（它自己去重、通知 A、给精灵池里的页面打标签）。
 *
 * 只反映 Activity 栈：同一个 Activity 里的 Fragment / Compose 导航深度不变。
 */
class DumpsysA11y(private val display: () -> Int) : A11y {
    private val ex = Executors.newSingleThreadScheduledExecutor { Thread(it, "hj-stack").also { t -> t.isDaemon = true } }
    private var lastPoke = 0L

    @Synchronized override fun poke(vararg delaysMs: Long) {
        val d = display(); val now = System.nanoTime()
        if (d < 0 || now - lastPoke < 80_000_000L) return   // 一串抬手/按键合并
        lastPoke = now
        for (ms in if (delaysMs.isEmpty()) longArrayOf(150, 600) else delaysMs) ex.schedule({ try { query(d) } catch (e: Throwable) { log("栈查询出错: $e") } }, ms, TimeUnit.MILLISECONDS)
    }

    private fun query(d: Int) {
        if (display() != d) return   // 会话已经换了
        val out = sh("dumpsys activity activities | sed -n '/^Display #$d /,/^Display #/p'")
        val (depth, top) = parse(out) ?: return
        if (display() == d) Native.stack(depth, top)
    }

    companion object {
        private val TASK = Regex("^\\s*\\* Task\\{")
        private val HIST = Regex("\\* Hist\\s+#\\d+: ActivityRecord\\{\\S+ u\\d+ (\\S+) t\\d+")

        /** 虚拟屏那一段里第一个有 Hist 记录的任务：(Hist 条数, 栈顶 `包/类`)。Hist 从栈顶往下排。 */
        fun parse(out: String): Pair<Int, String>? {
            var n = 0; var top = ""
            for (l in out.lineSequence()) {
                if (TASK.containsMatchIn(l)) { if (n > 0) break; continue }
                val m = HIST.find(l) ?: continue
                n++; if (top.isEmpty()) top = m.groupValues[1]
            }
            return if (n > 0) n to top else null
        }
    }
}
