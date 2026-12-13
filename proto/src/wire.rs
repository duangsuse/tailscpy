//! 线格式：postcard 载荷；流上每条前缀 LEB128 长度，数据报不加前缀。

use std::fmt;
use std::marker::PhantomData;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// 每条单向流/双向流的第一个字节。
pub mod stream {
    pub const CTL: u8 = 0;
    pub const UP: u8 = 1;
    pub const FRAMES: u8 = 2;
    pub const VIDEO: u8 = 3;
}

/// ctl 流上单条消息的默认上限。
pub const MAX_CTL: usize = 1 << 20;

#[derive(Debug)]
pub enum WireError {
    Encode(postcard::Error),
    Decode(postcard::Error),
    Trailing(usize),
    TooLarge(usize),
    BadLen,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode(e) => write!(f, "encode: {e}"),
            Self::Decode(e) => write!(f, "decode: {e}"),
            Self::Trailing(n) => write!(f, "{n} trailing bytes"),
            Self::TooLarge(n) => write!(f, "message of {n} bytes exceeds limit"),
            Self::BadLen => write!(f, "malformed length prefix"),
        }
    }
}

impl std::error::Error for WireError {}

/// 数据报形式：裸 postcard。
pub fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, WireError> {
    postcard::to_allocvec(v).map_err(WireError::Encode)
}

pub fn decode<T: DeserializeOwned>(b: &[u8]) -> Result<T, WireError> {
    let (v, rest) = postcard::take_from_bytes::<T>(b).map_err(WireError::Decode)?;
    if rest.is_empty() { Ok(v) } else { Err(WireError::Trailing(rest.len())) }
}

/// 流形式：LEB128 长度 + postcard。
pub fn frame<T: Serialize>(v: &T) -> Result<Vec<u8>, WireError> {
    let body = encode(v)?;
    let mut n = u32::try_from(body.len()).map_err(|_| WireError::TooLarge(body.len()))?;
    let mut out = Vec::with_capacity(body.len() + 5);
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
    out.extend_from_slice(&body);
    Ok(out)
}

/// 读出长度前缀：Some((长度, 前缀字节数))，字节不够返回 None。
fn read_len(buf: &[u8]) -> Result<Option<(usize, usize)>, WireError> {
    let mut n: u32 = 0;
    for (i, &b) in buf.iter().take(5).enumerate() {
        if i == 4 && b > 0x0f {
            return Err(WireError::BadLen);
        }
        n |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(Some((n as usize, i + 1)));
        }
    }
    if buf.len() >= 5 { Err(WireError::BadLen) } else { Ok(None) }
}

/// 增量解帧：喂流上读到的任意切块，取出完整消息。出错后流已失步，调用方应关流。
pub struct Reader<T> {
    buf: Vec<u8>,
    pos: usize,
    max: usize,
    _msg: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> Reader<T> {
    pub fn new(max: usize) -> Self {
        Self { buf: Vec::new(), pos: 0, max, _msg: PhantomData }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    pub fn pop(&mut self) -> Result<Option<T>, WireError> {
        let avail = &self.buf[self.pos..];
        let Some((len, hdr)) = read_len(avail)? else { return Ok(None) };
        if len > self.max {
            return Err(WireError::TooLarge(len));
        }
        if avail.len() < hdr + len {
            return Ok(None);
        }
        let v = decode(&avail[hdr..hdr + len])?;
        self.pos += hdr + len;
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > 4096 && self.pos * 2 > self.buf.len() {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        Ok(Some(v))
    }
}
