//! 最小 WebSocket 服务端（RFC 6455）：握手、二进制消息、ping/pong、close。
//! 只为 adb 转发的 TCP 测试通道而写；正式传输是 WebTransport（见 PROTOCOL.md），上层只依赖「一条消息 = 一个字节串」。
//! 读写两半分开（TcpStream::try_clone），写端由调用方加锁。

use std::io::{self, Read, Write};
use std::net::TcpStream;

pub const MAX_MSG: usize = 4 << 20;

fn b64(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() { s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char) } else { s.push('=') }
        }
    }
    s
}

pub fn accept_key(key: &str) -> String {
    let mut h = sha1_smol::Sha1::new();
    h.update(key.trim().as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    b64(&h.digest().bytes())
}

pub fn handshake_response(key: &str) -> String {
    format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(key))
}

/// 服务端→客户端的帧头（不掩码，FIN=1）。
pub fn write_frame_header(h: &mut Vec<u8>, opcode: u8, len: usize) {
    h.push(0x80 | opcode);
    match len {
        n if n < 126 => h.push(n as u8),
        n if n < 65536 => {
            h.push(126);
            h.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            h.push(127);
            h.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
}

pub fn write_frame(w: &mut impl Write, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut h = Vec::with_capacity(10);
    write_frame_header(&mut h, opcode, payload.len());
    w.write_all(&h)?;
    w.write_all(payload)
}

pub enum Msg {
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Close,
}

/// 读下一条消息（拼接分片；文本帧也按字节返回，调用方不用它）。对端断开/协议错误返回 Err。
pub fn read_msg(r: &mut TcpStream) -> io::Result<Msg> {
    let mut msg: Vec<u8> = Vec::new();
    loop {
        let mut h = [0u8; 2];
        r.read_exact(&mut h)?;
        let (fin, op, masked) = (h[0] & 0x80 != 0, h[0] & 15, h[1] & 0x80 != 0);
        let mut len = (h[1] & 0x7f) as usize;
        if len == 126 {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            len = u16::from_be_bytes(b) as usize;
        } else if len == 127 {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            len = u64::from_be_bytes(b) as usize;
        }
        if !masked || len > MAX_MSG || msg.len() + len > MAX_MSG {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "未掩码/过大的客户端帧"));
        }
        let mut key = [0u8; 4];
        r.read_exact(&mut key)?;
        let mut p = vec![0u8; len];
        r.read_exact(&mut p)?;
        for (i, b) in p.iter_mut().enumerate() {
            *b ^= key[i & 3];
        }
        match op {
            8 => return Ok(Msg::Close),
            9 => return Ok(Msg::Ping(p)),
            10 => continue,
            0..=2 => {
                msg.extend_from_slice(&p);
                if fin {
                    return Ok(Msg::Binary(msg));
                }
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "未知 opcode")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_example() {
        // RFC 6455 §1.3
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn b64_padding() {
        assert_eq!(b64(b"a"), "YQ==");
        assert_eq!(b64(b"ab"), "YWI=");
        assert_eq!(b64(b"abc"), "YWJj");
    }

    #[test]
    fn frame_lengths() {
        for n in [0usize, 125, 126, 65535, 65536, 70000] {
            let mut v = Vec::new();
            write_frame(&mut v, 2, &vec![7; n]).unwrap();
            let hdr = match n { 0..=125 => 2, 126..=65535 => 4, _ => 10 };
            assert_eq!(v.len(), hdr + n);
        }
    }
}
