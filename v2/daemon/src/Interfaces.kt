package hj

/*
 * B 端 Kotlin 平台层的四个接口（goal-v2 §3.2）。Main 只依赖接口；每个接口一个实现文件。
 * 规则：UiAutomation 全局只能有一个持有者，只在 A11y 实现里持有；其他接口不得直接调用它。
 */

/** 虚拟屏 + ImageReader：把 App 起到虚拟屏上，像素经 Native.submit 交给 Rust。 */
interface Capture {
    /** 当前虚拟屏 id，-1 = 没有会话。 */
    val displayId: Int
    val width: Int
    val height: Int
    /** 建虚拟屏并把应用起到上面。失败返回原因。 */
    fun open(w: Int, h: Int, dpi: Int, pkg: String): String?
    fun close()
}

/** 触摸 / 滚轮 / 按键 / 文字 / 剪贴板 / 手势注入，只发往虚拟屏。命令泵线程上的调用绝不能睡；带时间的手势用 [later]。 */
interface Input {
    /** phase: 0 Down 1 Move 2 Up 3 Cancel。多指按 id 聚合。 */
    fun touch(id: Int, phase: Int, x: Float, y: Float)
    /** meta = Android `META_*_ON` 位（Ctrl+C 之类靠它，不另发修饰键事件）。 */
    fun key(code: Int, down: Boolean, meta: Int = 0)
    /** 在焦点处输入文字：ASCII 逐键注入，其余「写剪贴板 + 粘贴」（会覆盖 B 的剪贴板）。不阻塞。 */
    fun text(s: String)
    /** 把 B 的剪贴板设成 [s]（不粘贴）。 */
    fun clipSet(s: String)
    /** B 的剪贴板文字；空或不是文本返回 null。一次 binder 调用，放在手势线程上调。 */
    fun clipGet(): String?
    /** 滚轮：内容跟着滚轮走 = 手指反向移动 (-dx, -dy)。不阻塞。 */
    fun wheel(x: Float, y: Float, dx: Float, dy: Float)
    fun back()
    fun tap(x: Float, y: Float)
    fun drag(x0: Float, y0: Float, x1: Float, y1: Float, ms: Int)
    /** 在手势线程上按顺序执行（里面可以 sleep）。 */
    fun later(f: () -> Unit)
    /** 会话关闭 / 重开：清掉按下的手指和滚轮状态。 */
    fun reset()
}

/** 无障碍 / 窗口信息：只提案（Activity 栈深度等），像素为真，晚到或出错只损失省流。 */
interface A11y {
    /** 输入抬手 / 按键之后异步查一次栈；多次调用合并。 */
    fun poke(vararg delaysMs: Long)
}

/** 会话期间的全局设置（关动画 / 模糊）与还原。多实例引用计数。 */
interface Settings {
    fun disable()
    fun restore()
}
