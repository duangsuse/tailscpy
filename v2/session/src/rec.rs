//! 语料录制器（goal-v2 S0）：把编码线程实际拿到的每一帧（= 编码器的输入）连同时间戳写成语料。
//! 格式与 e2e 录制器相同（huoj `doc/80 §3`，bench 的 trace 读取器通用）：
//!   manifest.json  events.jsonl  frames.idx（seq u32, t u32 ms, offset u64，LE）  frames.bin
//! frames.bin 记录：seq u32, kind u8（0 整帧 / 1 增量）, raw_len u32, z_len u32, zlib；
//!   整帧 raw = w*h*4 的 RGBA；增量 raw = 若干 [y0 u16 BE, n u16 BE, n 行 RGBA]。
//! 写盘在独立线程；队列满就丢帧并计数（写进 manifest 的 dropped），不拖慢编码线程。

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Instant;

use flate2::{write::ZlibEncoder, Compression};

const KEYFRAME_EVERY: u32 = 120;
const QUEUE: usize = 6;

enum Msg {
    Frame(u32, Vec<u32>),
    Event(String),
    Stop,
}

pub struct Recorder {
    tx: SyncSender<Msg>,
    th: Option<JoinHandle<()>>,
    t0: Instant,
    pub dir: PathBuf,
    dropped: std::sync::atomic::AtomicU32,
}

impl Recorder {
    pub fn start(dir: PathBuf, w: usize, h: usize, meta: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let manifest = |frames: u32, dropped: u32| {
            format!("{{\"schema\":1,\"w\":{w},\"h\":{h},\"source\":\"mm2-host\",\"meta\":{meta},\"frames\":{frames},\"dropped\":{dropped}}}\n")
        };
        std::fs::write(dir.join("manifest.json"), manifest(0, 0))?;
        let mut ev = BufWriter::new(File::create(dir.join("events.jsonl"))?);
        let mut bin = BufWriter::new(File::create(dir.join("frames.bin"))?);
        let mut idx = BufWriter::new(File::create(dir.join("frames.idx"))?);
        let (tx, rx) = sync_channel::<Msg>(QUEUE + 64);
        let d2 = dir.clone();
        let th = std::thread::Builder::new()
            .name("hj-rec".into())
            .spawn(move || {
                let (mut prev, mut seq, mut off, mut since_key) = (Vec::<u32>::new(), 0u32, 0u64, 0u32);
                while let Ok(m) = rx.recv() {
                    match m {
                        Msg::Event(l) => {
                            let _ = writeln!(ev, "{l}");
                        }
                        Msg::Frame(t, px) => {
                            let key = prev.is_empty() || since_key >= KEYFRAME_EVERY;
                            let raw = if key { rgba(&px) } else { delta(&prev, &px, w) };
                            if raw.is_empty() {
                                continue; // 与上一帧逐像素相同：不记
                            }
                            let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
                            let _ = z.write_all(&raw);
                            let z = z.finish().unwrap_or_default();
                            let mut head = Vec::with_capacity(13);
                            head.extend_from_slice(&seq.to_le_bytes());
                            head.push(if key { 0 } else { 1 });
                            head.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                            head.extend_from_slice(&(z.len() as u32).to_le_bytes());
                            let _ = bin.write_all(&head);
                            let _ = bin.write_all(&z);
                            let _ = idx.write_all(&seq.to_le_bytes());
                            let _ = idx.write_all(&t.to_le_bytes());
                            let _ = idx.write_all(&off.to_le_bytes());
                            off += 13 + z.len() as u64;
                            seq += 1;
                            since_key = if key { 0 } else { since_key + 1 };
                            prev = px;
                        }
                        Msg::Stop => break,
                    }
                }
                let _ = (ev.flush(), bin.flush(), idx.flush());
                let _ = std::fs::write(d2.join("frames.count"), seq.to_string());
            })?;
        Ok(Self { tx, th: Some(th), t0: Instant::now(), dir, dropped: 0.into() })
    }

    fn ms(&self, at: Instant) -> u32 {
        at.saturating_duration_since(self.t0).as_millis() as u32
    }

    /// 编码线程每拿到一帧调用一次（拷贝一份交给写盘线程）。
    pub fn frame(&self, at: Instant, px: &[u32]) {
        match self.tx.try_send(Msg::Frame(self.ms(at), px.to_vec())) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err(_) => {}
        }
    }

    /// 事件：`fields` 是不带花括号的 JSON 片段，如 `"kind":"wheel","v":-0.6`。
    pub fn event(&self, at: Instant, ty: &str, fields: &str) {
        let sep = if fields.is_empty() { "" } else { "," };
        let _ = self.tx.try_send(Msg::Event(format!("{{\"t\":{},\"type\":\"{ty}\"{sep}{fields}}}", self.ms(at))));
    }

    /// 结束录制，返回（记录帧数、被丢的帧数）。
    pub fn stop(mut self) -> (u32, u32) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.th.take() {
            let _ = t.join();
        }
        let frames: u32 = std::fs::read_to_string(self.dir.join("frames.count")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let _ = std::fs::remove_file(self.dir.join("frames.count"));
        let dropped = self.dropped.load(std::sync::atomic::Ordering::Relaxed);
        if let Ok(m) = std::fs::read_to_string(self.dir.join("manifest.json")) {
            let m = m.replace("\"frames\":0,\"dropped\":0", &format!("\"frames\":{frames},\"dropped\":{dropped}"));
            let _ = std::fs::write(self.dir.join("manifest.json"), m);
        }
        (frames, dropped)
    }
}

fn rgba(px: &[u32]) -> Vec<u8> {
    let mut o = Vec::with_capacity(px.len() * 4);
    for &p in px {
        o.extend_from_slice(&[(p & 0xFF) as u8, (p >> 8 & 0xFF) as u8, (p >> 16 & 0xFF) as u8, 0xFF]);
    }
    o
}

/// 行级增量；无变化返回空。
fn delta(prev: &[u32], cur: &[u32], w: usize) -> Vec<u8> {
    let h = cur.len() / w;
    let mut out = Vec::new();
    let mut y = 0;
    while y < h {
        if cur[y * w..(y + 1) * w] == prev[y * w..(y + 1) * w] {
            y += 1;
            continue;
        }
        let mut e = y;
        while e < h && cur[e * w..(e + 1) * w] != prev[e * w..(e + 1) * w] {
            e += 1;
        }
        out.extend_from_slice(&(y as u16).to_be_bytes());
        out.extend_from_slice(&((e - y) as u16).to_be_bytes());
        out.extend_from_slice(&rgba(&cur[y * w..e * w]));
        y = e;
    }
    out
}
