package hj

import java.nio.ByteBuffer

/** libhj_host.so（Rust，host/src/jni_api.rs）。命令从 waitEvents 取，像素用 submit 交。 */
object Native {
    @JvmStatic external fun start(port: Int, webdir: String, token: String, whitelist: String, fps: Int, level: Int, hist: Int, sdk: Int, device: String, events: ByteBuffer): String
    @JvmStatic external fun waitEvents(): Int
    @JvmStatic external fun submit(buf: ByteBuffer, w: Int, h: Int, stride: Int): Boolean
    @JvmStatic external fun sessionReady(displayId: Int, err: String?)
    /** 输入→画面链路打点：2 = 事件注入完成，3 = ImageReader 回调入口。 */
    @JvmStatic external fun mark(kind: Int)
    /** 会话任务的 Activity 栈深度（≥1）与栈顶 `包/类`（Stack.kt 查到的）。 */
    @JvmStatic external fun stack(depth: Int, top: String)
    /** 回报 `CLIP_GET`（命令 8）的结果：rid 原样带回，剪贴板为空或不是文本传 null。 */
    @JvmStatic external fun clipReply(rid: Int, text: String?)
    @JvmStatic external fun stop()
}
