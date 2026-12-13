use std::fmt;

pub mod op {
    pub const FRAME_REF: u8 = 1;
    pub const COPY: u8 = 2;
    /// `SPRITE_REF id:u64 sy h dy`：把池里条带 id 的第 [sy, sy+h) 行整行贴到本帧第 dy 行起。
    /// 与 `codec.py` 的 3（id x y，贴整个精灵）不同：这里的精灵是「整行条带」，可以只贴其中一段（retained 精灵池）。
    pub const SPRITE_REF: u8 = 3;
    pub const LIT: u8 = 4;
    pub const FILL: u8 = 6;
    /// `RETAIN id:u64 y h`：把「本帧开始时」的画面（= 上一帧）第 [y, y+h) 行登记为池里的条带 id（已有则不动）。
    /// 编码器在画面开始滚动时登记整屏：之后滚走的内容滚回来时，用 SPRITE_REF 贴回而不是重发字面量。
    pub const RETAIN: u8 = 11;
    /// `DROP id:u64`：从池里删掉条带 id。池的淘汰由 B 决定并显式告知，A 不需要知道容量。
    pub const DROP: u8 = 12;
    /// LIT 载荷首字节 = 字面量编码器 id。0 是 codec.py 的 WebP（这里不支持），1 是 zstd。
    pub const LIT_ZSTD: u8 = 1;
    /// zstd + 可逆变换（通道去相关 + 行差分，见 `xform`）：照片类矩形省三成，文字类变差，所以只对图片矩形用。
    pub const LIT_ZSTD_XFORM: u8 = 2;
    /// zstd 压缩「目标 − 此刻帧缓冲」（逐通道模 256 的差）：这个矩形在本帧前面的操作（COPY / 贴池）做完后已经**几乎**对上，只差零星像素
    /// （平移后的抗锯齿 ±1、渐隐边、闪烁光标）时，差分几乎全 0。解码器要按操作流顺序执行，矩形不得与别的字面量重叠（编码器保证）。
    pub const LIT_ZSTD_DELTA: u8 = 3;
    /// **有损**（S2）：载荷是基线 JPEG（YCbCr，jpeg-decoder 标量路径解码；B 用同一个解码器镜像 A 的帧缓冲，
    /// 所以帧哈希仍逐位可比）。只用在照片块上；编码器保证照片块以外的像素 A 与真值逐位相同。
    pub const LIT_JPEG: u8 = 4;
}

#[derive(Debug, PartialEq)]
pub enum DecodeError {
    Truncated,
    BadTag(u8),
    /// FRAME_REF 的回溯距离超出历史。
    BadRef(u32),
    /// 矩形越界。
    Bounds,
    /// 字面量编码器不认识，或解压失败/长度不对。
    Lit(String),
    /// SPRITE_REF 引用了池里没有的条带（或超出条带行数）。A 的池与 B 的镜像失步，应请求 Resync。
    NoSprite(u64),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "操作流被截断"),
            Self::BadTag(t) => write!(f, "未知操作码 {t}"),
            Self::BadRef(b) => write!(f, "FRAME_REF 回溯 {b} 超出历史"),
            Self::Bounds => write!(f, "矩形越界"),
            Self::Lit(s) => write!(f, "字面量: {s}"),
            Self::NoSprite(id) => write!(f, "精灵池里没有条带 {id:016x}"),
        }
    }
}

impl std::error::Error for DecodeError {}

#[cfg_attr(not(feature = "enc"), allow(dead_code))]
pub fn put_varint(out: &mut Vec<u8>, mut n: u32) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

pub struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    pub fn done(&self) -> bool {
        self.p >= self.b.len()
    }
    pub fn byte(&mut self) -> Result<u8, DecodeError> {
        let v = *self.b.get(self.p).ok_or(DecodeError::Truncated)?;
        self.p += 1;
        Ok(v)
    }
    pub fn varint(&mut self) -> Result<u32, DecodeError> {
        let (mut n, mut s) = (0u32, 0);
        loop {
            let b = self.byte()?;
            if s >= 32 {
                return Err(DecodeError::Truncated);
            }
            n |= ((b & 0x7f) as u32) << s;
            s += 7;
            if b & 0x80 == 0 {
                return Ok(n);
            }
        }
    }
    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let s = self.b.get(self.p..self.p.checked_add(n).ok_or(DecodeError::Truncated)?).ok_or(DecodeError::Truncated)?;
        self.p += n;
        Ok(s)
    }
}
