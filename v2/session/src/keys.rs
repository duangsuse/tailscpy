//! A→B 键盘 / 文本 / 剪贴板输入的准入：B 只放行「在白名单 App 里打字用得上」的键码。
//!
//! 规则：守住「单个白名单 App」——HOME、最近任务、电源、音量、通话键、助手键等会让手机离开这个 App 或影响整机，
//! 一律拦掉（走 [`vet`] 回 `Event::Fault`），不管查看器发不发。Android 键码见 `KeyEvent.KEYCODE_*`。

use hj_proto::Input;

/// 一次 `Input::Text` 最多多少字节（再长的请截断前请自行分批）。
pub const MAX_TEXT: usize = 8 * 1024;
/// `Input::Clip` 最多多少字节：Kotlin 命令记录的载荷长度是 u16，命令缓冲 64KB，留出头部余量。
pub const MAX_CLIP: usize = 60_000;
/// 放行的 `meta` 位：SHIFT（0x1 / 0x40 / 0x80）、ALT（0x2 / 0x10 / 0x20）、CAPS 0x100、NUM 0x200、CTRL（0x1000 / 0x2000 / 0x4000）。
/// META（Win / Cmd，0x10000）超出 u16，本来就带不过来。
pub const META_MASK: u16 = 0x1 | 0x2 | 0x10 | 0x20 | 0x40 | 0x80 | 0x100 | 0x200 | 0x1000 | 0x2000 | 0x4000;

/// 放行的键码。
pub fn key_allowed(code: u16) -> bool {
    matches!(code,
        4            // BACK（虚拟屏上的返回）
        | 7..=16     // 0–9
        | 19..=23    // DPAD 上下左右 / 中心
        | 29..=54    // A–Z
        | 55 | 56    // , .
        | 59 | 60    // SHIFT（左 / 右）：只作修饰键
        | 61         // TAB
        | 62         // SPACE
        | 66         // ENTER
        | 67         // DEL（退格）
        | 68..=77    // ` - = [ ] \ ; ' / @
        | 81         // +
        | 82         // MENU
        | 92 | 93    // PAGE_UP / PAGE_DOWN
        | 111        // ESCAPE
        | 112        // FORWARD_DEL
        | 113 | 114  // CTRL（左 / 右）：只作修饰键
        | 122..=124  // MOVE_HOME / MOVE_END / INSERT
        | 131..=142  // F1–F12
        | 144..=163  // 小键盘
        | 277..=279  // CUT / COPY / PASTE
    )
}

/// 检查一个要注入的输入。`Err` = 拒绝，原因给 `Event::Fault`；`Ok` 可能改写了事件（屏蔽未知 meta 位）。
pub fn vet(ev: &Input) -> Result<Input, (hj_proto::ErrCode, String)> {
    use hj_proto::ErrCode::{BadRequest, Denied};
    match ev {
        Input::Key(k) => {
            if !key_allowed(k.code) {
                return Err((Denied, format!("键码 {} 不在放行列表（HOME / 最近任务 / 电源 / 音量等不转发）", k.code)));
            }
            let mut k = *k;
            k.meta &= META_MASK;
            Ok(Input::Key(k))
        }
        Input::Text(s) if s.len() > MAX_TEXT => Err((BadRequest, format!("文字过长（{} > {MAX_TEXT} 字节）", s.len()))),
        Input::Clip(s) if s.len() > MAX_CLIP => Err((BadRequest, format!("剪贴板文字过长（{} > {MAX_CLIP} 字节）", s.len()))),
        other => Ok(other.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hj_proto::{ErrCode, Key};

    fn key(code: u16, meta: u16) -> Input {
        Input::Key(Key { code, down: true, meta, t: 0 })
    }

    #[test]
    fn typing_keys_pass() {
        for c in [4, 7, 16, 19, 22, 29, 54, 61, 62, 66, 67, 92, 93, 111, 112, 122, 123, 131, 142, 277, 278, 279] {
            assert!(key_allowed(c), "{c}");
        }
    }

    #[test]
    fn escape_hatches_are_blocked() {
        // HOME 3、CALL 5、ENDCALL 6、VOLUME 24/25、POWER 26、CAMERA 27、SEARCH 84、NOTIFICATION 83、
        // APP_SWITCH 187、ASSIST 219、VOICE_ASSIST 231、SLEEP 223、WAKEUP 224、SOFT_SLEEP 276
        for c in [0, 3, 5, 6, 24, 25, 26, 27, 83, 84, 164, 187, 219, 223, 224, 231, 276, 280, 0xffff] {
            assert!(!key_allowed(c), "{c} 应被拦");
            assert!(matches!(vet(&key(c, 0)), Err((ErrCode::Denied, _))), "{c}");
        }
    }

    #[test]
    fn meta_is_masked() {
        let Ok(Input::Key(k)) = vet(&key(29, 0x1000 | 0x8000 | 0x4)) else { panic!() };
        assert_eq!(k.meta, 0x1000);
    }

    #[test]
    fn size_limits() {
        assert!(vet(&Input::Text("a".repeat(MAX_TEXT))).is_ok());
        assert!(matches!(vet(&Input::Text("a".repeat(MAX_TEXT + 1))), Err((ErrCode::BadRequest, _))));
        assert!(vet(&Input::Clip("你".repeat(MAX_CLIP / 3))).is_ok());
        assert!(matches!(vet(&Input::Clip("你".repeat(MAX_CLIP / 3 + 1))), Err((ErrCode::BadRequest, _))));
    }
}
