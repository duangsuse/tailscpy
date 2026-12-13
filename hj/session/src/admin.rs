//! 管理面：统计、自动测试报告与语料录制。

use std::collections::HashMap;

use crate::host::Host;

pub type Query = HashMap<String, String>;

pub struct Resp {
    pub status: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn new(status: u16, ctype: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Resp { status, ctype, body: body.into() }
    }
    pub fn json(body: impl Into<Vec<u8>>) -> Self {
        Self::new(200, "application/json", body)
    }
    pub fn text(status: u16, s: &str) -> Self {
        Self::new(status, "text/plain; charset=utf-8", s.as_bytes())
    }
}

impl Host {
    pub fn http_stats(&self) -> Resp {
        Resp::json(self.stats.lock().unwrap().json())
    }

    pub fn http_frames(&self) -> Resp {
        Resp::json(self.stats.lock().unwrap().frames_json())
    }

    /// `GET /info`：页面据此决定要不要令牌（开发模式不要，直接连）。
    pub fn http_info(&self) -> Resp {
        Resp::json(format!("{{\"dev\":{}}}", self.cfg.token.is_none()))
    }

    pub fn http_cert(&self) -> Resp {
        let h = self.qt_cert.lock().unwrap().clone().unwrap_or_default();
        Resp::json(format!("{{\"sha256\":{h:?}}}"))
    }

    pub fn http_shot(&self) -> Resp {
        let st = self.stats.lock().unwrap();
        match st.shot.clone() {
            Some(b) => Resp::new(200, "image/png", b),
            None => Resp::text(404, "no shot"),
        }
    }

    /// `POST /report | /shot`：页面回传的报告 / 截图（e2e 读）。
    pub fn http_post_blob(&self, what: &str, body: Vec<u8>) -> Resp {
        let mut st = self.stats.lock().unwrap();
        match what {
            "shot" => st.shot = Some(body),
            _ => st.report = Some(String::from_utf8_lossy(&body).into_owned()),
        }
        Resp::text(200, "ok")
    }

    /// `POST /rec/start?dir=<B 上绝对路径>[&scenario=…]`：开始录语料（编码线程拿到的每一帧）；没有会话时挂起，等下一个会话开始就录。
    pub fn http_rec_start(&self, q: &Query) -> Resp {
        let Some(d) = q.get("dir").filter(|d| d.starts_with('/') && !d.contains("..")).cloned() else { return Resp::text(400, "dir=<abs path>") };
        let scenario = q.get("scenario").cloned().unwrap_or_default();
        let (w, h) = self.cap.size();
        let pkg = self.stats.lock().unwrap().pkg.clone();
        if w == 0 || pkg.is_empty() {
            *self.rec_pending.lock().unwrap() = Some((d, scenario));
            return Resp::text(202, "pending");
        }
        match self.start_rec(d, &scenario, w, h, &pkg) {
            Ok(()) => Resp::text(200, "ok"),
            Err(e) => Resp::text(500, &e),
        }
    }

    pub fn http_rec_stop(&self) -> Resp {
        self.rec_pending.lock().unwrap().take();
        match self.stop_rec() {
            Some(j) => Resp::json(j),
            None => match self.rec_last.lock().unwrap().clone() {
                j if !j.is_empty() => Resp::json(j),
                _ => Resp::text(409, "not recording"),
            },
        }
    }
}
