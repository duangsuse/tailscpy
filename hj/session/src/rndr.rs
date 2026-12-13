//! 可替换的画面编码器（rndr）：宿主的编码线程只认 `Rndr`。
//!   默认 `hjvc`（活镜，行为与抽象之前逐字节相同）；
//!   `cmd:<格式>:<命令>`：把满帧（RGBA，小端 `0xFFBBGGRR`）写进子进程的 stdin，从 stdout 读回编码包。
//!     格式 `ivf`（libaom / libvpx / SVT-AV1 的 ivf 流：32 B 文件头 + 每帧 12 B 头 + 载荷）或 `len32`（u32 小端长度 + 载荷）；
//!     命令里的 `{W}` `{H}` 换成会话尺寸。例：
//!       RNDR='cmd:ivf:ffmpeg -v error -f rawvideo -pix_fmt rgba -s {W}x{H} -r 60 -i - -c:v libsvtav1 -preset 10 -crf 30 -f ivf -'
//!   查看端用 `?rndr=webcodecs&codec=<WebCodecs 编码串>` 解码；两端要一致，否则画面不对（握手里没有协商）。
//! 非 hjvc 的实现没有 hjvc 的内容坐标 / 历史 / 池 / 精修：`epoch = origin = 0`，`hash = 0`，统计为空，不做 0px 校验。
//! 失步时（A 请求整屏）`cmd:` 重启子进程：新流从关键帧开始。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

use hjvc::{Config, Encoded, Encoder, FrameStat, PoolInfo, Snapshot};

pub trait Rndr: Send {
    fn name(&self) -> String;
    /// 本流的单调采集时间（ms）。
    fn set_time_ms(&mut self, _ms: u64) {}
    /// 编码一帧满帧；第二个返回值是可回收的像素缓冲。
    fn encode(&mut self, px: Vec<u32>) -> (Option<Encoded>, Option<Vec<u32>>);
    /// A 请求整屏重发。
    fn resync(&mut self) -> Option<Encoded>;
    /// 静止后的精修 / 无损补齐（只有 hjvc 有这个概念）。
    fn refine(&mut self, _exact: bool) -> Option<Encoded> { None }
    fn refine_due(&self) -> Option<u64> { None }
    fn set_lossy_q(&mut self, _q: u8) {}
    fn pool_stats(&self) -> PoolInfo { PoolInfo::default() }
    fn snapshot(&self) -> Option<Snapshot> { None }
}

/// 活镜：薄封装，逐调用转发给 `hjvc::Encoder`。
pub struct Hjvc(Encoder);

impl Hjvc {
    pub fn new(w: usize, h: usize, cfg: Config) -> Self { Hjvc(Encoder::new(w, h, cfg)) }
}

impl Rndr for Hjvc {
    fn name(&self) -> String { "hjvc".into() }
    fn set_time_ms(&mut self, ms: u64) { self.0.set_hint(hjvc::Hint::TimeMs(ms)); }
    fn encode(&mut self, px: Vec<u32>) -> (Option<Encoded>, Option<Vec<u32>>) { self.0.enc(px) }
    fn resync(&mut self) -> Option<Encoded> { self.0.enc(hjvc::Input::Resync).0 }
    fn refine(&mut self, exact: bool) -> Option<Encoded> { self.0.enc(if exact { hjvc::Input::Exact } else { hjvc::Input::Refine }).0 }
    fn refine_due(&self) -> Option<u64> { self.0.refine_due() }
    fn set_lossy_q(&mut self, q: u8) { self.0.set_hint(hjvc::Hint::Param("lossy_q", q as f64)); }
    fn pool_stats(&self) -> PoolInfo { self.0.pool_stats() }
    fn snapshot(&self) -> Option<Snapshot> { Some(self.0.snapshot()) }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Framing { Ivf, Len32 }

/// 子进程编码器。
pub struct Cmd {
    cmd: String,
    framing: Framing,
    w: usize,
    h: usize,
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Vec<u8>>,
    first: bool,
    /// `RNDR_VERIFY=1`：记下每帧输入的 `frame_hash`，按先进先出配给输出包（要求编码器一帧进一包出、不重排），
    /// 页面（`?verify=1`）读回画布像素算同一个哈希回报，宿主据此统计 0px 校验——用来确认「无损」的外部编码器在浏览器里真的像素精确。
    verify: bool,
    hashes: VecDeque<u64>,
}

fn spawn(cmd: &str, framing: Framing, w: usize, h: usize) -> std::io::Result<(Child, ChildStdin, Receiver<Vec<u8>>)> {
    let line = cmd.replace("{W}", &w.to_string()).replace("{H}", &h.to_string());
    let mut child = Command::new("sh").arg("-c").arg(&line).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
    let stdin = child.stdin.take().unwrap();
    let mut out = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let rd = |o: &mut dyn Read, n: usize| -> Option<Vec<u8>> { let mut b = vec![0u8; n]; o.read_exact(&mut b).ok().map(|_| b) };
        if framing == Framing::Ivf && rd(&mut out, 32).is_none() { return; }
        loop {
            let n = match framing {
                Framing::Ivf => rd(&mut out, 12).map(|h| u32::from_le_bytes(h[..4].try_into().unwrap()) as usize),
                Framing::Len32 => rd(&mut out, 4).map(|h| u32::from_le_bytes(h[..4].try_into().unwrap()) as usize),
            };
            let Some(n) = n else { return };
            let Some(p) = rd(&mut out, n) else { return };
            if tx.send(p).is_err() { return; }
        }
    });
    Ok((child, stdin, rx))
}

impl Cmd {
    pub fn new(spec: &str, w: usize, h: usize) -> Result<Self, String> {
        let (fmt, cmd) = spec.split_once(':').ok_or("cmd:<ivf|len32>:<命令>")?;
        let framing = match fmt { "ivf" => Framing::Ivf, "len32" => Framing::Len32, f => return Err(format!("未知封包格式 {f}（ivf | len32）")) };
        let (child, stdin, rx) = spawn(cmd, framing, w, h).map_err(|e| format!("起不来 {cmd}: {e}"))?;
        Ok(Cmd { cmd: cmd.into(), framing, w, h, child, stdin, rx, first: true, verify: std::env::var_os("RNDR_VERIFY").is_some(), hashes: VecDeque::new() })
    }

    fn packet(&mut self, ops: Vec<u8>) -> Encoded {
        let reset = std::mem::take(&mut self.first);
        let hash = if self.verify { self.hashes.pop_front().unwrap_or(0) } else { 0 };
        Encoded { reset, ops, hash, stat: FrameStat::default(), origin: 0, epoch: 0 }
    }
}

impl Drop for Cmd {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

impl Rndr for Cmd {
    fn name(&self) -> String { format!("cmd:{}", self.cmd) }
    fn encode(&mut self, px: Vec<u32>) -> (Option<Encoded>, Option<Vec<u32>>) {
        if self.verify { self.hashes.push_back(hjvc::frame_hash(&px, self.w)); }
        let bytes = hjvc::as_bytes(&px);
        if self.stdin.write_all(bytes).is_err() { return (None, Some(px)); }
        // 取子进程已经吐出来的最新一包（低延迟配置下基本一帧一包；多包时只取最后一个会丢参考，所以逐个取、只返回第一个，其余留给下次）
        let e = self.rx.try_recv().ok().map(|p| self.packet(p));
        (e, Some(px))
    }
    fn resync(&mut self) -> Option<Encoded> {
        // 重启子进程：新流从关键帧开始，下一帧带 RESET
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Ok((c, s, r)) = spawn(&self.cmd, self.framing, self.w, self.h) { self.child = c; self.stdin = s; self.rx = r; }
        self.first = true;
        self.hashes.clear();
        None
    }
}

/// 按名字造编码器：`hjvc` 或 `cmd:<格式>:<命令>`。
pub fn make(name: &str, w: usize, h: usize, cfg: Config) -> Result<Box<dyn Rndr>, String> {
    match name {
        "" | "hjvc" => Ok(Box::new(Hjvc::new(w, h, cfg))),
        n if n.starts_with("cmd:") => Ok(Box::new(Cmd::new(&n[4..], w, h)?)),
        n => Err(format!("未知 rndr：{n}（hjvc | cmd:<ivf|len32>:<命令>）")),
    }
}
