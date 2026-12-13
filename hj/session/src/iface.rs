//! 会话层对外的两个窄接口：传输（Transport）与平台（Platform）。会话层只依赖它们，不含网络与 JNI。

use std::io;

/// 下行通道。WS 下复用一条流（按标签区分）；WT 下可各走一条流（S5）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chan {
    /// 控制消息（postcard）：优先级高于画面。
    Ctl,
    /// 画面帧消息（`hj_proto::frame`）。
    Frames,
}

impl Chan {
    /// 线上的通道标签（`hj_proto::wire::stream`）。
    pub fn tag(self) -> u8 {
        match self {
            Chan::Ctl => hj_proto::wire::stream::CTL,
            Chan::Frames => hj_proto::wire::stream::FRAMES,
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct LinkStats {
    /// 往返时延（微秒），未知 = 0。
    pub rtt_us: u32,
    /// 排在发送队列里还没写出去的字节。
    pub queued_bytes: u64,
}

/// 一条 A↔B 连接的**写端**（读端由传输实现驱动：收到一条消息就调 `Host::on_message`，断开调 `Host::disconnect`）。
/// 实现必须保证同一通道上的消息有序、互不交错。
pub trait Transport: Send + Sync {
    /// 发一条消息（`parts` 依次拼接）。连接已断返回 Err。
    fn send(&self, chan: Chan, parts: &[&[u8]]) -> io::Result<()>;
    /// 主动关闭连接（被新连接顶替时）。
    fn close(&self);
    fn stats(&self) -> LinkStats {
        LinkStats::default()
    }
}

/// 开会话的请求。
#[derive(Clone, Debug)]
pub struct OpenReq {
    pub w: u32,
    pub h: u32,
    pub dpi: u32,
    pub fps: u32,
    pub pkg: String,
}

/// 平台层（B 端 Android：虚拟屏 + 注入）。像素不经过这里：平台层调 `Host::capture().submit(..)` 交帧。
pub trait Platform: Send + Sync {
    /// 建虚拟屏并起 App，阻塞到就绪；返回虚拟屏 id 或失败原因。
    fn open(&self, r: &OpenReq) -> Result<i32, String>;
    fn close(&self);
    /// 注入一个输入事件（只发往虚拟屏）。不得阻塞。
    fn inject(&self, ev: &hj_proto::Input);
    /// 读 B 的剪贴板文字（可阻塞几秒；调用方不在传输的读线程上）。没有文字返回空串。
    fn clip_get(&self) -> Result<String, String> {
        Err("这个平台层不支持读剪贴板".into())
    }
}
