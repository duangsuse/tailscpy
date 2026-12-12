//! 管理面（HTTP 端点背后的逻辑）：统计、调参、长截图、语料录制。传输层把请求映射到这里，不关心细节。
//! 返回 [`Resp`]（状态码 + 内容类型 + 正文），与具体 HTTP 库无关。其中 `tune_post` 会阻塞（等编码线程应用），请在阻塞线程里调。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::host::{Host, ct_eq};

pub type Query = HashMap<String, String>;

pub struct Resp {
    pub status: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(&'static str, String)>,
}

impl Resp {
    pub fn new(status: u16, ctype: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Resp { status, ctype, body: body.into(), headers: Vec::new() }
    }
    pub fn json(body: impl Into<Vec<u8>>) -> Self {
        Self::new(200, "application/json", body)
    }
    pub fn text(status: u16, s: &str) -> Self {
        Self::new(status, "text/plain; charset=utf-8", s.as_bytes())
    }
}

fn hex_token(t: &str) -> Option<Vec<u8>> {
    if t.len() != 64 {
        return None;
    }
    (0..32).map(|i| u8::from_str_radix(t.get(2 * i..2 * i + 2)?, 16).ok()).collect()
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

    /// tile 地图：B 端滚动缓存的内部状态（内容坐标 → 条带）。
    pub fn http_tilemap(&self) -> Resp {
        let st = self.stats.lock().unwrap();
        if st.pkg.is_empty() {
            return Resp::text(404, "no session");
        }
        let origin = st.pool.origin;
        let segs: Vec<String> = st.segments.iter().map(|(a, n, id)| format!("{{\"lo\":{a},\"n\":{n},\"id\":{id}}}")).collect();
        Resp::json(format!("{{\"origin\":{origin},\"segments\":[{}]}}", segs.join(",")))
    }

    pub fn http_shot(&self, long: bool) -> Resp {
        let st = self.stats.lock().unwrap();
        match if long { st.shot_long.clone() } else { st.shot.clone() } {
            Some(b) => Resp::new(200, "image/png", b),
            None => Resp::text(404, if long { "no long shot" } else { "no shot" }),
        }
    }

    /// `POST /report | /shot | /shot-long`：页面回传的报告 / 截图（e2e 读）。
    pub fn http_post_blob(&self, what: &str, body: Vec<u8>) -> Resp {
        let mut st = self.stats.lock().unwrap();
        match what {
            "shot" => st.shot = Some(body),
            "shot-long" => st.shot_long = Some(body),
            _ => st.report = Some(String::from_utf8_lossy(&body).into_owned()),
        }
        Resp::text(200, "ok")
    }

    pub fn http_tune_get(&self, q: &Query) -> Resp {
        let app = q.get("app").filter(|a| !a.is_empty());
        Resp::json(self.tune_json(app.map(|s| s.as_str())))
    }

    /// `POST /tune?t=<令牌>&k=<键>&v=<数>[&app=<包>]`：改一项参数，返回最新参数表；`k=longshot` 返回长截图 PNG。
    pub fn http_tune_post(self: &Arc<Self>, q: &Query) -> Resp {
        if let Some(want) = &self.cfg.token {
            let tok = q.get("t").and_then(|t| hex_token(t));
            if !tok.is_some_and(|t| ct_eq(&t, want)) {
                return Resp::text(403, "bad token");
            }
        }
        let Some(k) = q.get("k").cloned() else { return Resp::text(400, "no key") };
        let sess = self.current_session();
        if k == "longshot" {
            let Some(sess) = sess else { return Resp::text(404, "no session") };
            {
                let mut t = self.tune.lock().unwrap();
                t.shot = None;
                t.want_shot = true;
            }
            sess.poke(self);
            for _ in 0..150 {
                std::thread::sleep(Duration::from_millis(20));
                let (r, gap) = {
                    let mut t = self.tune.lock().unwrap();
                    (t.shot.take(), t.shot_gap.take())
                };
                if let Some(r) = r {
                    return match r {
                        Some(png) => {
                            // 把"没记住的行数"放进响应头，页面能提示用户图里有黑带
                            let mut resp = Resp::new(200, "image/png", png);
                            resp.headers.push(("X-HJ-Gap", gap.unwrap_or(0).to_string()));
                            resp.headers.push(("Cache-Control", "no-store".into()));
                            resp
                        }
                        None => Resp::text(404, "还没有滚动过：先在页面里滚一滚"),
                    };
                }
            }
            return Resp::text(504, "timeout");
        }
        let Some(v) = q.get("v").and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()) else { return Resp::text(400, "bad value") };
        let app = q.get("app").filter(|a| !a.is_empty()).cloned();
        {
            let mut t = self.tune.lock().unwrap();
            if !t.params.is_empty() && !t.params.iter().any(|p| p.key == k) {
                return Resp::text(400, "unknown key");
            }
            // 越界夹到范围内（和编码器 set_param 一样）
            let v = if let Some(p) = t.params.iter().find(|p| p.key == k) { v.clamp(p.min, p.max) } else { v };
            match &app {
                // 分应用的优化参数：只影响这个 App
                Some(a) => {
                    let e = t.by_app.entry(a.clone()).or_default();
                    e.retain(|(n, _)| *n != k);
                    e.push((k.clone(), v));
                }
                // 全局参数
                None => {
                    t.saved.retain(|(n, _)| *n != k);
                    t.saved.push((k.clone(), v));
                }
            }
            t.pending.push((k, v));
        }
        if let Some(sess) = sess {
            sess.poke(self);
            for _ in 0..25 {
                std::thread::sleep(Duration::from_millis(20));
                if self.tune.lock().unwrap().pending.is_empty() {
                    break;
                }
            }
        }
        Resp::json(self.tune_json(app.as_deref()))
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
