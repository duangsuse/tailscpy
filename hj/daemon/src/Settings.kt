package hj

import java.io.File

/**
 * 会话期间关掉窗口/转场/Animator 动画和窗口模糊（IDEA：启用时 host 关掉或缩短动画；实测一次页面转场 1.69MB → 92KB）。
 * 设备全局设置，可能有多个守护进程实例（不同端口）同时用：原值存 anim.saved，每个正在用的实例在 anim.users/<端口> 留一个文件，
 * 最后一个释放的实例才恢复。正常关闭、进程退出（SIGTERM）都会释放；被 SIGKILL 的实例其文件会残留，下次同端口启动时清掉。
 * 手动恢复：rm -r $MM2DIR/anim.users; settings put global window_animation_scale 1.0（transition_animation_scale、animator_duration_scale 同理）。
 */
class GlobalSettings(port: Int, dir: File) : Settings {
    private val keys = listOf("window_animation_scale", "transition_animation_scale", "animator_duration_scale", "disable_window_blurs")
    private val saved = File(dir, "anim.saved")
    private val users = File(dir, "anim.users")
    private val me = File(users, port.toString())
    var on = false; private set

    init { dir.mkdirs(); users.mkdirs(); if (me.exists()) { log("上次异常退出，释放残留的动画占用"); release() } }

    override fun disable() {
        if (on) return
        if (!saved.exists()) {   // 已有 saved = 别的实例已经关了动画，只登记占用，不覆盖原值
            val orig = keys.map { it + "=" + sh("settings get global $it").let { v -> if (v == "null" || v.isEmpty()) "-" else v } }
            saved.writeText(orig.joinToString("\n"))
            for (k in keys.take(3)) sh("settings put global $k 0")
            sh("settings put global disable_window_blurs 1")
            log("动画已关闭（原值 ${orig.joinToString(" ")}）")
        }
        me.writeText("1"); on = true
    }

    /** 释放；我是最后一个用户才真正恢复。 */
    override fun restore() = release()

    private fun release() {
        me.delete(); on = false
        if (!users.list().isNullOrEmpty() || !saved.exists()) return
        for (l in saved.readLines()) {
            val (k, v) = l.split("=", limit = 2)
            if (v == "-") sh("settings delete global $k") else sh("settings put global $k $v")
        }
        saved.delete()
        log("动画设置已恢复")
    }
}
