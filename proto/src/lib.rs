//! 活镜控制面协议（A 页面 ⇄ B 守护进程）。设计见 doc/PROTOCOL.md（mm1 基线）与 doc/30-protocol.md。
//!
//! 枚举即 schema：线上是 postcard，调试/桥接用同一批类型的 JSON。postcard 不自描述，所以：
//! - 只追加：枚举变体只能加在末尾，结构体字段不能增删改序；不兼容就升 [`VERSION`]。
//! - 不得使用 serde 的 tag / untagged / flatten / skip_serializing_if / default 属性。
//! - 热路径变体放在枚举最前（索引 <128 占 1 字节）。

pub mod frame;
pub mod wire;

use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 3;

/// 会话号，B 分配，从 1 起。
pub type Sid = u16;
/// 请求号，A 分配，只在 ctl 流上用。
pub type Rid = u32;
/// 帧事务号，B 分配，单调递增。
pub type Fid = u32;
/// A 端单调时钟毫秒，回绕后按差值比较。
pub type Ms = u32;
/// 内容哈希截断到 64 位，精灵/图标的线上 ID。
pub type Hash = [u8; 8];
/// 配对令牌。serde 的数组实现最大到 32，别再加长。
pub type Token = [u8; 32];
pub type Resume = [u8; 16];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i16,
    pub y: i16,
    pub w: u16,
    pub h: u16,
}

/// 虚拟屏尺寸，按查看器物理像素（CSS 尺寸 × DPR）建。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub w: u16,
    pub h: u16,
    pub dpi: u16,
}

// ───────────── up：A→B 热路径（单向流，也可拆到数据报）─────────────

/// 没有应答；出错经 [`Event::Fault`] 回报。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Up {
    Input(InputFrame),
    /// 帧已显示，B 据此做背压和端到端延迟统计。
    Shown(Shown),
    /// A 没有 B 以为它有的精灵，请重发。
    Miss(Miss),
    /// A 应用完某帧后帧缓冲的 整帧哈希（`hjvc::frame_hash`：各行哈希折叠，`Decoder::hash()`）；B 对照自己的镜像，不等就是 0px 被破坏（调试/验收开关，默认不发）。
    Verify(Verify),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputFrame {
    pub sid: Sid,
    /// A 生成这批事件时屏幕上显示的帧。B 可据此丢弃落在已变化区域上的陈旧 Down。
    pub seen: Fid,
    pub ev: Vec<Input>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Input {
    Touch(Touch),
    Key(Key),
    Wheel(Wheel),
    /// B 端合成的手势，A 不必串流原始采样。
    Gesture(Gesture),
    /// 在焦点处输入一段文字（ASCII 逐键注入，其余走「写剪贴板 + 粘贴」）。
    Text(String),
    /// 把 B 的剪贴板设成这段文字，不粘贴。与 `Key` 在同一个 `InputFrame` 里按序执行，所以「Clip + Ctrl+V」不会乱序。
    Clip(String),
}

/// 单指采样；多指由 B 按 id 聚合成 MotionEvent。坐标是虚拟屏设备像素。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Touch {
    pub id: u8,
    pub phase: Phase,
    pub x: f32,
    pub y: f32,
    pub pressure: u8,
    /// A 的时钟；B 用时钟偏移换成 eventTime，网络抖动不影响 fling 速度。
    pub t: Ms,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    Down,
    Move,
    Up,
    Cancel,
}

impl Phase {
    /// JS 侧用数字传（0 Down 1 Move 2 Up 3 Cancel）。
    pub fn from_u8(v: u32) -> Self {
        match v {
            1 => Self::Move,
            2 => Self::Up,
            3 => Self::Cancel,
            _ => Self::Down,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Key {
    /// Android KEYCODE_*。虚拟屏没有 HOME，返回就是 KEYCODE_BACK。B 只放行白名单键码（`hj_session::keys`），其余回 `Event::Fault`。
    pub code: u16,
    pub down: bool,
    /// Android `META_*_ON` 位（SHIFT 0x1、ALT 0x2、CTRL 0x1000、CAPS 0x100…；B 会屏蔽 u16 以外和未知位）。
    pub meta: u16,
    pub t: Ms,
}

/// 鼠标滚轮（PC 查看器）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Wheel {
    pub at: Pt,
    pub dx: f32,
    pub dy: f32,
    pub t: Ms,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Gesture {
    Tap { at: Pt },
    Swipe { from: Pt, to: Pt, ms: u16 },
    /// 手指按住、逐步移动、不 fling 的精确位移，单位设备像素。
    Scroll { at: Pt, dx: f32, dy: f32, ms: u16 },
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub sid: Sid,
    pub fid: Fid,
    pub t: Ms,
    pub decode_us: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Verify {
    pub sid: Sid,
    pub fid: Fid,
    pub hash: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Miss {
    pub sid: Sid,
    pub hashes: Vec<Hash>,
}

// ───────────── ctl：第一条双向流，可靠有序，低频 ─────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    /// 必须是 ctl 流上的第一条。
    Hello(Hello),
    Req { rid: Rid, req: Req },
    Ping { t: Ms },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerMsg {
    Welcome(Welcome),
    Reject(Reject),
    Res { rid: Rid, res: Result<Res, Failure> },
    Ev(Event),
    Pong { t: Ms, host: u32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub version: u16,
    pub token: Token,
    pub name: String,
    pub caps: Caps,
}

/// 查看器能解什么，B 据此选编码。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Caps {
    pub video: Vec<Codec>,
    pub lit: Vec<Lit>,
    /// 能否收发 WebTransport 数据报。
    pub datagram: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Codec {
    H264,
    Hevc,
}

/// 布局层字面量的无损编码。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Lit {
    Webp,
    Zstd,
    /// zstd + 可逆变换（通道去相关 + 行差分）：图片类字面量省三成。
    ZstdXform,
    /// zstd 压缩「目标 − 前面操作做完后的画面」的逐通道差（`op::LIT_ZSTD_DELTA`）。
    ZstdDelta,
    /// **有损** JPEG（`op::LIT_JPEG`，S2）：只用在照片块上；解码必须逐位等同 jpeg-decoder 标量路径（B 用它镜像 A）。
    Jpeg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    pub version: u16,
    pub host: String,
    pub sdk: u16,
    pub tier: Tier,
    /// B 的单调时钟毫秒，用于估计时钟偏移。
    pub host_ms: u32,
    /// 文件服务（miniserve 兼容的 HTTP）地址，没开为 None。
    pub files: Option<String>,
}

/// B 的权限档。ROOT 排到后期，到时在末尾追加。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Tier {
    Shell,
    Shizuku,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reject {
    pub reason: RejectReason,
    /// B 支持的版本。
    pub version: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum RejectReason {
    Version,
    Token,
    Busy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Req {
    OpenSession(OpenSession),
    CloseSession { sid: Sid, keep_secs: u16 },
    ResizeDisplay { sid: Sid, display: Display },
    ListApps,
    ListSessions,
    Resync { sid: Sid, what: Resync },
    /// 连接/会话开始时上报 A 持久缓存里的精灵。
    Inventory { sid: Sid, have: Vec<Hash> },
    Debug(DebugCmd),
    /// 读 B 的剪贴板（需要会话）→ [`Res::Clip`]。
    ClipGet,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenSession {
    pub pkg: String,
    /// 分身预留。
    pub user: u8,
    pub display: Display,
    pub fps_cap: u8,
    pub resume: Option<Resume>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Resync {
    /// 重发整个布局层，当作 A 的帧缓冲已丢。
    Frame,
    /// 视频区域要关键帧。
    Video,
    /// A 丢了精灵池，B 清掉对它的认知。
    Cache,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum DebugCmd {
    /// 列出合成层（**只读**：没有开关、没有导出、没有归属）。
    List,
    /// 仅本会话的运动照片质量；0 全无损。
    Quality(u8),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Res {
    Ok,
    Opened(Opened),
    Apps(Vec<AppInfo>),
    Sessions(Vec<SessionInfo>),
    LayerList(Vec<LayerInfo>),
    /// B 剪贴板里的文字（空串 = 剪贴板为空或不是文本）。
    Clip(String),
}

/// 一个合成层的现状。idx 稳定（编码器的层表），只增不改。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerInfo {
    pub idx: u8,
    pub name: String,
    pub kind: Layer,
    /// 当前画面里归这一层的像素数。
    pub px: u64,
    /// 当前画面里归这一层的矩形数（行游程合并后）。
    pub rects: u32,
}

/// `DebugCmd::Dump` 的结果。文件内容用 `GET /dump/<name>` 取（B 上也存了一份）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dumped {
    pub name: String,
    pub size: u32,
    /// B 上的保存路径。
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Opened {
    pub sid: Sid,
    pub resumed: bool,
    pub display: Display,
    pub resume: Resume,
}

/// 已按白名单过滤。图标按 hash 走精灵池/blob。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppInfo {
    pub pkg: String,
    pub label: String,
    pub user: u8,
    pub icon: Hash,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub sid: Sid,
    pub pkg: String,
    pub user: u8,
    pub state: SessionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SessionState {
    Starting,
    Running,
    /// A 断开，B 保留虚拟屏和应用、暂停编码。
    Detached,
    Ended(EndReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum EndReason {
    Closed,
    AppExited,
    Expired,
    DisplayLost,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub code: ErrCode,
    pub msg: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ErrCode {
    BadRequest,
    /// 不在白名单。
    Denied,
    NoSession,
    NoApp,
    Unsupported,
    Busy,
    /// Down 落在 seen 之后已变化的区域，被丢弃。
    Stale,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    Session { sid: Sid, state: SessionState },
    /// at_root 为真时再按返回会退出应用，A 应当改为结束会话。
    Foreground { sid: Sid, pkg: String, at_root: bool },
    DisplayChanged { sid: Sid, display: Display },
    /// 无应答的 Up 消息出错在这里回报。
    Fault { sid: Sid, code: ErrCode, msg: String },
    /// 会话任务内的 Activity 栈深度（1 = 根页面，再按返回会退出应用）与栈顶 Activity（`包/类`）。B 在输入之后异步查询（`dumpsys`，约 50–80ms），
    /// 深度变了才发。只反映 Activity 栈：同一个 Activity 里的 Fragment/Compose 导航不改变它。
    Stack { sid: Sid, depth: u16, top: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Layer {
    Layout,
    Sprite,
    Video,
    /// 整体回退（整屏视频）。
    Fallback,
}
