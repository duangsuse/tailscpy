//! `hj.Native` 的 JNI 实现。签名见 daemon/src/Native.kt。

use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::sync::{Arc, OnceLock};

use jni::JNIEnv;
use jni::objects::{JByteBuffer, JClass, JObject, JString};
use jni::sys::{jboolean, jint, jstring};

use hj_session::{Config, Host};
use hj_transport::Opts;

use crate::kotlin::KotlinPlatform;

static SERVER: OnceLock<(Arc<Host>, Arc<KotlinPlatform>)> = OnceLock::new();
/// 事件缓冲（Kotlin 的直接 ByteBuffer）的地址与容量。
static EV_PTR: AtomicUsize = AtomicUsize::new(0);
static EV_LEN: AtomicUsize = AtomicUsize::new(0);

fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut o = [0u8; 32];
    for (i, b) in o.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(o)
}

fn jstr(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(String::from).unwrap_or_default()
}

fn ret(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// 启动服务。成功返回空串，失败返回原因。
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_start<'l>(
    mut env: JNIEnv<'l>,
    _c: JClass<'l>,
    port: jint,
    webdir: JString<'l>,
    token: JString<'l>,
    whitelist: JString<'l>,
    fps: jint,
    level: jint,
    hist: jint,
    sdk: jint,
    device: JString<'l>,
    events: JObject<'l>,
) -> jstring {
    if SERVER.get().is_some() {
        return ret(&mut env, "已经启动");
    }
    // token = "dev"：开发模式，不验令牌，且不监听 Tailscale 网卡（只有回环 / adb 转发能到）
    let tok_s = jstr(&mut env, &token);
    let dev = tok_s == "dev";
    let token = if dev { None } else { match hex32(&tok_s) { Some(t) => Some(t), None => return ret(&mut env, "token 必须是 64 位十六进制或 dev") } };
    let buf = JByteBuffer::from(events);
    let (Ok(p), Ok(n)) = (env.get_direct_buffer_address(&buf), env.get_direct_buffer_capacity(&buf)) else { return ret(&mut env, "events 必须是直接 ByteBuffer") };
    EV_PTR.store(p as usize, Release);
    EV_LEN.store(n, Release);
    let webdir: std::path::PathBuf = jstr(&mut env, &webdir).into();
    let cfg = Config {
        token,
        whitelist: jstr(&mut env, &whitelist).split(',').filter(|s| !s.is_empty()).map(String::from).collect(),
        fps: fps.max(1) as u32,
        zstd_level: level,
        rndr: "hjvc".into(),
        hist: hist.max(2) as usize,
        sdk: sdk as u16,
        device: jstr(&mut env, &device),
    };
    let kp = Arc::new(KotlinPlatform::default());
    let host = Host::new(cfg, kp.clone());
    // S5：$MM2DIR/bind_ip（webdir 的上一级）存在才额外监听那个地址；默认不存在
    let extra_ip = webdir.parent().and_then(|d| std::fs::read_to_string(d.join("bind_ip")).ok()).and_then(|s| s.trim().parse().ok());
    if let Err(e) = hj_transport::spawn(host.clone(), Opts { port: port as u16, webdir, tailscale: !dev, wt_ip: None, extra_ip }) {
        return ret(&mut env, &format!("监听 127.0.0.1:{port} 失败: {e}"));
    }
    let _ = SERVER.set((host, kp));
    ret(&mut env, "")
}

/// 阻塞到有命令，写进启动时给的事件缓冲，返回字节数；服务停止返回 -1。
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_waitEvents<'l>(_env: JNIEnv<'l>, _c: JClass<'l>) -> jint {
    let Some((srv, kp)) = SERVER.get() else { return -1 };
    // 安全：地址来自 Kotlin 持有的直接 ByteBuffer，Kotlin 在进程生命周期内不释放它
    let buf = unsafe { std::slice::from_raw_parts_mut(EV_PTR.load(Acquire) as *mut u8, EV_LEN.load(Acquire)) };
    let n = kp.drain(buf);
    srv.marks.first(&srv.marks.drained);
    n.map_or(-1, |n| n as jint)
}

/// Kotlin 报输入→画面链路的环节：2 = 事件注入完成，3 = ImageReader 回调入口。
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_mark<'l>(_env: JNIEnv<'l>, _c: JClass<'l>, kind: jint) {
    if let Some((srv, _)) = SERVER.get() {
        srv.marks.mark(kind);
    }
}

/// 交一帧像素（RGBA_8888，行跨距 stride 字节）。返回 false = 尺寸与当前会话不符被丢弃。
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_submit<'l>(env: JNIEnv<'l>, _c: JClass<'l>, buf: JObject<'l>, w: jint, h: jint, stride: jint) -> jboolean {
    let Some((srv, _)) = SERVER.get() else { return 0 };
    let b = JByteBuffer::from(buf);
    let (Ok(p), Ok(n)) = (env.get_direct_buffer_address(&b), env.get_direct_buffer_capacity(&b)) else { return 0 };
    // 安全：直接 ByteBuffer 在本次调用期间有效（Image 还没 close）
    let src = unsafe { std::slice::from_raw_parts(p, n) };
    srv.cap.submit(src, w as usize, h as usize, stride as usize) as jboolean
}

/// 回报会话就绪（err 为 null）或失败。
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_sessionReady<'l>(mut env: JNIEnv<'l>, _c: JClass<'l>, display_id: jint, err: JString<'l>) {
    let Some((_, kp)) = SERVER.get() else { return };
    kp.session_ready(if err.is_null() { Ok(display_id) } else { Err(jstr(&mut env, &err)) });
}

/// Kotlin 回报剪贴板文字（对应命令 `CLIP_GET` 里的 rid；剪贴板为空或不是文本传 null）。
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_clipReply<'l>(mut env: JNIEnv<'l>, _c: JClass<'l>, rid: jint, text: JString<'l>) {
    if let Some((_, kp)) = SERVER.get() {
        let t = if text.is_null() { String::new() } else { jstr(&mut env, &text) };
        kp.clip_reply(rid as u32, t);
    }
}

/// Kotlin 查到的 Activity 栈：深度（≥1）与栈顶 `包/类`。
#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_stack<'l>(mut env: JNIEnv<'l>, _c: JClass<'l>, depth: jint, top: JString<'l>) {
    if let Some((srv, _)) = SERVER.get() {
        srv.stack(depth.max(0) as u32, jstr(&mut env, &top));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_hj_Native_stop<'l>(_env: JNIEnv<'l>, _c: JClass<'l>) {
    if let Some((_, kp)) = SERVER.get() {
        kp.close_queue();
    }
}
