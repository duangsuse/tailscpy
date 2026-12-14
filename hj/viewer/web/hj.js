// 活镜 mm1 查看器：JS 薄壳（ES6）。协议、帧解码、输入编码都在 viewer.wasm（Rust）里。
// 这里只做 I/O：WebSocket 收发、canvas 贴图、指针事件、面板 DOM。
//
// URL 参数：t=令牌  app=包名  w,h,dpi=虚拟屏（默认 = 窗口×DPR）  fps=帧率上限  verify=1 每帧回帧缓冲哈希
//           auto=calc|scroll|wheel|back|canvas|fling 自动脚本（量延迟，结果 POST 到 /report）
//
// 键盘：Alt+R 每帧操作线框，Alt+L 图层统计，Esc 返回。

const FLAGS = { FRAME: 1, WELCOME: 2, OPENED: 4, APPS: 8, ERROR: 16, CLOSED: 32, LAYERS: 64, STACK: 128, CLIP: 256 };

// 键盘 → B：KeyboardEvent.code → Android KEYCODE_*（B 只放行白名单键码，见 session/src/keys.rs）。
// 可打印字符不走这张表：它们经隐藏输入框的 input / compositionend 变成 Text 发过去（中文输入法也一样）。
// F5 / F11 / F12 留给浏览器（刷新 / 全屏 / 开发者工具）；Esc 是「返回」，不在这里。
const KEYS = {
  Enter: 66, NumpadEnter: 160, Backspace: 67, Tab: 61, Delete: 112, Insert: 124,
  ArrowUp: 19, ArrowDown: 20, ArrowLeft: 21, ArrowRight: 22,
  Home: 122, End: 123, PageUp: 92, PageDown: 93,
  F1: 131, F2: 132, F3: 133, F4: 134, F6: 136, F7: 137, F8: 138, F9: 139, F10: 140,
};
// Android META_*_ON
const META = { shift: 0x1 | 0x40, alt: 0x2 | 0x10, ctrl: 0x1000 | 0x2000 };
const KEYCODE_A = 29, KEYCODE_C = 31, KEYCODE_V = 50;
// Ctrl+这些字母直接转给 B（其余 Ctrl 组合——Ctrl+R 刷新、Ctrl+L 地址栏、Ctrl+W 关页等——归浏览器）；V 走 paste 事件
const CTRL_FWD = 'acxzy';
const MAX_TEXT_BYTES = 8000, MAX_CLIP_BYTES = 60000;   // 与 session/src/keys.rs 的 MAX_TEXT / MAX_CLIP 对应

// 合成层的中文名（服务端给的是英文名；这里只是显示用的映射，缺了就用服务端的）
const LAYER_NAMES = ['历史引用', '滚动搬移', '纯色填充', '文字字面量', '图片字面量', '精灵缓存'];
const LAYER_COLORS = ['#ff4d4d', '#ffb020', '#40d060', '#3aa0ff', '#d060ff', '#20d0d0'];
const FLASH_MS = 700;

const $ = (id) => document.getElementById(id);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

class App {
  constructor() {
    this.params = new URLSearchParams(location.search + '&' + location.hash.slice(1));
    this.enc = new TextEncoder();
    this.dec = new TextDecoder();
    this.x = null;             // wasm 导出
    this.ws = null;
    this.ctx = null;
    this.W = 0;
    this.H = 0;
    this.dpr = window.devicePixelRatio || 1;
    this.opened = false;
    this.stack = { depth: 0, top: '' };
    this.curApp = '';             // 当前会话的 App
    this.layers = [];
    // frames / bytes 只增不清；win 每秒存一份累计快照，速率取最近 3 s 的滑动平均（补发等突发不会冲高数字，停手后 3 s 内归零）
    this.hud = { frames: 0, bytes: 0, win: [{ t: performance.now(), frames: 0, bytes: 0 }] };
    this.rx = { bytes: 0, frames: 0 };
    // ?rndr=hjvc（默认，wasm 解码）| webcodecs（&codec=av01.0.04M.08 之类；载荷由 WebCodecs 解码，B 端要用 RNDR=cmd:… 对应的编码器）
    this.rndr = this.params.get('rndr') || 'hjvc';
    this.wc = null;
    // cmp 基线：?trace=1 才开（默认 null，零开销）。逐帧记 收到（事件时间）/ 处理开始 / wasm 解码完 / 提交到 canvas，预测画面、输入和 rAF 另记。
    this.trace = this.params.get('trace') === '1' ? { rx: [], pred: [], in: [], raf: [], cur: null } : null;
    if (this.trace) { const lp = (t) => { this.trace.raf.push(t); requestAnimationFrame(lp); }; requestAnimationFrame(lp); }
    this.frameWaiters = [];
    this.flashes = [];
    this.flashRaf = 0;
    this.wire = false;         // r 键：每帧操作线框
    this.slots = new Map();
    this.cli = { wheelMul: +(localStorage.getItem('hjWheel') || 1), predict: localStorage.getItem('hjPredict') !== '0', predLat: +(localStorage.getItem('hjPredLat') || 80) };
    if (this.params.get('predLat')) this.cli.predLat = +this.params.get('predLat');
    if (this.params.get('predict')) this.cli.predict = this.params.get('predict') !== '0';
    this.cli.smooth = this.params.get('smooth') === '1';   // §4B 显示端滚动平滑（实验开关，默认关）
    this.retry = 0;
    this.retryTimer = 0;
    this.want = true;
  }

  // ───────── WASM / 内存 ─────────
  str(ptr, len) { return this.dec.decode(new Uint8Array(this.x.memory.buffer, ptr, len)); }
  withBytes(buf, fn) {
    const p = this.x.hj_alloc(buf.length);
    new Uint8Array(this.x.memory.buffer, p, buf.length).set(buf);
    try { return fn(p, buf.length); } finally { this.x.hj_free(p, buf.length); }
  }
  withStr(s, fn) { return this.withBytes(this.enc.encode(s), fn); }

  // 把 WASM 攒好的消息（u32 长度 + 通道标签 + 载荷）发出去
  drain() {
    const n = this.x.hj_out_len();
    if (!n) return;
    const buf = new Uint8Array(this.x.memory.buffer, this.x.hj_out_ptr(), n).slice();
    this.x.hj_out_clear();
    if (this.qtWriter) {
      // QUIC：out 缓冲本身就是 `u32 长度 | 标签 | 载荷` 的序列，整块写出去即可
      this.qtWriter.write(buf).catch(() => {});
      return;
    }
    const dv = new DataView(buf.buffer);
    let o = 0;
    while (o < n) {
      const len = dv.getUint32(o, true);
      if (this.ws && this.ws.readyState === 1) this.ws.send(buf.subarray(o + 4, o + 4 + len));
      o += 4 + len;
    }
  }

  // ───────── 连接 ─────────
  // WebSocket（同一端口，走 Tailscale 或 adb 转发）；WebTransport（QUIC，固定证书 serverCertificateHashes）按 URL 选。
  async connect() {
    const tok = ($('tok').value || this.params.get('t') || '').trim();
    if (!this.dev && !/^[0-9a-fA-F]{64}$/.test(tok)) { this.status('令牌必须是 64 位十六进制', true); return; }
    this.opened = false;
    this.want = true;
    // 默认 WebSocket：S5 同路径 A/B（2026-12-12）里 WT 的滚轮首帧 p90 比 WS 差 >10%，按规则不默认 WT。
    // URL transport=wt 才走 WebTransport（失败不退回 WS，免得 A/B 两组混在一起）
    this.force = this.params.get('transport') || '';
    if (typeof WebTransport === 'function' && this.force === 'wt') {
      try { await this.connectQuic(tok); return; } catch (e) {
        if (this.force === 'wt') { this.status(`WebTransport 连不上：${e}`, true); return; }
        console.warn('WebTransport 不可用，退回 WebSocket：', e);
      }
    }
    this.connectWs(tok);
  }

  connectWs(tok) {
    if (this.ws) { this.ws.onclose = null; this.ws.close(); }
    this.qtWriter = null;
    this.transport = 'WebSocket';
    this.ws = new WebSocket(`ws://${location.host}/ws`);
    this.ws.binaryType = 'arraybuffer';
    this.ws.onopen = () => this.sendHello(tok);
    this.ws.onmessage = (ev) => this.onMessage(ev);
    // 断线自动重连（退避 1/2/4/8/15 秒，封顶 15 秒）。B 端重启、Tailscale 抖动都不该要手动刷新。
    this.ws.onclose = () => this.onDisconnected();
    this.ws.onerror = () => this.status('连接出错', true);
  }

  async connectQuic(tok) {
    const cert = await (await fetch('/cert')).json();
    if (!cert.sha256) throw new Error('服务端没有 WebTransport 证书');
    const url = `https://${location.hostname}:${location.port}/`;
    // 标准接口是全局 WebTransport 构造函数（旧代码用的 navigator.webTransport 不存在 → WT 分支从没跑过）；证书哈希要原始字节
    const hash = Uint8Array.from(atob(cert.sha256), (c) => c.charCodeAt(0));
    const qt = new WebTransport(url, { serverCertificateHashes: [{ algorithm: 'sha-256', value: hash }] });
    await Promise.race([qt.ready, new Promise((_, rej) => setTimeout(() => rej(new Error('WebTransport 握手超时')), 4000))]);
    this.transport = 'WebTransport';
    const stream = await qt.createBidirectionalStream();
    this.qt = qt;
    this.qtWriter = stream.writable.getWriter();
    this.qtReader = stream.readable.getReader();
    this.qtChunks = [];
    this.qtLen = 0;
    this.sendHello(tok);
    this.qtReadLoop();
  }

  sendHello(tok) {
    this.retry = 0;
    this.x.hj_init(this.params.get('verify') === '1' ? 1 : 0);
    if (this.rndr !== 'hjvc') this.x.hj_set_opaque(1);
    this.x.hj_predict(this.cli.predict ? 1 : 0, this.cli.predLat);
    this.x.hj_smooth(this.cli.smooth ? 1 : 0);
    const t = new Uint8Array(32);
    for (let i = 0; i < 32; i++) t[i] = parseInt(tok.substr(2 * i, 2), 16);
    this.withBytes(t, (tp) => this.withStr('mm1 ' + navigator.userAgent.slice(-40), (np, nn) => this.x.hj_hello(tp, np, nn)));
    this.drain();
  }

  // QUIC 数据流：按 `u32 长度 | 标签 | 载荷` 拆消息。收到的块先攒着，够一条消息才拼（每块都整体重拼是 O(n²)，大帧会拖慢主线程）
  qtTake(n) {
    const out = new Uint8Array(n);
    let o = 0;
    while (o < n) {
      const c = this.qtChunks[0];
      const k = Math.min(c.length, n - o);
      out.set(c.subarray(0, k), o);
      o += k;
      if (k === c.length) this.qtChunks.shift(); else this.qtChunks[0] = c.subarray(k);
    }
    this.qtLen -= n;
    return out;
  }

  qtPeekLen() {
    const h = new Uint8Array(4);
    let o = 0;
    for (const c of this.qtChunks) {
      const k = Math.min(c.length, 4 - o);
      h.set(c.subarray(0, k), o);
      o += k;
      if (o === 4) break;
    }
    return new DataView(h.buffer).getUint32(0, true);
  }

  async qtReadLoop() {
    for (;;) {
      let r;
      try { r = await this.qtReader.read(); } catch { break; }
      if (r.done) break;
      this.qtChunks.push(r.value);
      this.qtLen += r.value.length;
      while (this.qtLen >= 4) {
        const len = this.qtPeekLen();
        if (len === 0 || len > (64 << 20)) { this.qtChunks = []; this.qtLen = 0; break; }
        if (this.qtLen < 4 + len) break;
        this.qtTake(4);
        const msg = this.qtTake(len);
        const t0 = performance.now();
        const fl = this.withBytes(msg, (p, n) => this.x.hj_on_message(p, n));
        this.afterFrame(fl, t0, msg.length);
      }
    }
    this.onDisconnected();
  }

  onDisconnected() {
    if (!this.want) return;                  // 是我们自己关的（换连接/收工）
    this.status('连接已断开，正在重连…', true);
    const wait = Math.min(15000, 1000 * 2 ** Math.min(this.retry++, 4));
    clearTimeout(this.retryTimer);
    this.retryTimer = setTimeout(() => this.connect(), wait);
  }

  status(text, err = false) {
    const el = $('st');
    el.textContent = text;
    el.className = err ? 'err' : '';
    if (err) console.warn(text); else console.log(text);
  }

  toast(text, ms = 2500) {
    const el = $('toast');
    el.textContent = text;
    el.style.display = 'block';
    clearTimeout(this.toastT);
    this.toastT = setTimeout(() => { el.style.display = 'none'; }, ms);
    console.log('[toast]', text);
  }

  // ───────── 收消息 ─────────
  onMessage(ev) {
    const t0 = performance.now();
    const u8 = new Uint8Array(ev.data);
    let fl = this.withBytes(u8, (p, n) => this.x.hj_on_message(p, n));
    if (this.rndr !== 'hjvc' && (fl & FLAGS.FRAME)) {   // 不走 wasm 解码：页面自己解，解完再确认
      this.opaqueFrame(u8, t0, ev.timeStamp);
      fl &= ~FLAGS.FRAME;
    }
    if (this.trace && (fl & FLAGS.FRAME)) this.trace.cur = { ev: ev.timeStamp, t0, dec: performance.now(), fid: (u8[1] | u8[2] << 8 | u8[3] << 16 | u8[4] << 24) >>> 0, bytes: u8.length, o: this.x.hj_pred_origin() };
    this.afterFrame(fl, t0, u8.length);
  }

  // ?rndr=webcodecs：帧消息 = 1 B 通道 + fid u32 + flags u8 + epoch u32 + origin i64 + 载荷（ivf 里的一帧）
  opaqueFrame(u8, t0, evT) {
    const fid = (u8[1] | u8[2] << 8 | u8[3] << 16 | u8[4] << 24) >>> 0;
    const reset = (u8[5] & 1) !== 0;
    if (!this.wc || reset) this.wcInit();
    const key = this.wc.first || reset;
    this.wc.first = false;
    this.wc.meta.set(fid, { ev: evT, t0, fid, bytes: u8.length });
    try {
      this.wc.dec.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: fid, data: u8.subarray(18) }));
    } catch (e) { this.status('WebCodecs 解码失败：' + e, true); }
    this.rx.bytes += u8.length;
  }

  wcInit() {
    if (this.wc) { try { this.wc.dec.close(); } catch {} }
    const codec = this.params.get('codec') || 'av01.0.04M.08';
    const st = { first: true, meta: new Map(), dec: null };
    st.dec = new VideoDecoder({
      output: (frame) => {
        const m = st.meta.get(frame.timestamp); st.meta.delete(frame.timestamp);
        const dec = performance.now();
        this.ctx.drawImage(frame, 0, 0);
        frame.close();
        const paint = performance.now();
        if (this.params.get('verify') === '1') {   // 读回画布像素算帧哈希回报（只在校验轮用：getImageData 本身要几 ms）
          try {
            const id = this.ctx.getImageData(0, 0, this.W, this.H);
            const h = this.withBytes(new Uint8Array(id.data.buffer), (p, n) => this.x.hj_frame_hash_rgba(p, n, this.W));
            if (m) this.x.hj_send_verify(m.fid, h);
          } catch (e) { if (this.trace) (this.trace.errs ||= []).push(String(e)); }
        }
        this.rx.frames++; this.hud.frames++;
        if (m) {
          this.hud.bytes += m.bytes;
          if (this.trace) this.trace.rx.push({ ev: m.ev, t0: m.t0, dec, paint, fid: m.fid, bytes: m.bytes, direct: 1 });
          this.x.hj_shown(Math.round(paint) >>> 0, Math.round((paint - m.t0) * 1000));
        }
        this.drain();   // 确认 / 校验哈希排空：不等下一条消息（不然确认总晚一帧，B 的背压会多等）
        const waiters = this.frameWaiters; this.frameWaiters = []; waiters.forEach((f) => f(paint));
      },
      error: (e) => this.status('WebCodecs：' + e.message, true),
    });
    st.dec.configure({ codec, codedWidth: this.W, codedHeight: this.H, optimizeForLatency: true });
    this.wc = st;
  }

  // 两种传输共用：WS 的二进制帧 / QUIC 的一条消息
  afterFrame(fl, t0, nbytes) {
    this.rx.bytes += nbytes;
    if (fl & FLAGS.FRAME) {
      this.smoothArm();   // §4B：先记账提交、判断要不要由 rAF 循环接管（接管了 paint() 就不直接画真实帧）
      this.paint();
      if (this.trace && this.trace.cur) { const c = this.trace.cur; c.paint = performance.now(); c.direct = this.predRaf ? 0 : 1; this.trace.rx.push(c); this.trace.cur = null; }
      this.rx.frames++;
      const us = Math.round((performance.now() - t0) * 1000);
      this.x.hj_shown(Math.round(performance.now()) >>> 0, us);
      this.hud.frames++;
      this.hud.bytes += nbytes;
      const waiters = this.frameWaiters;
      this.frameWaiters = [];
      waiters.forEach((f) => f(performance.now()));
      if (this.wire) this.collectFlashes();
    }
    if (fl & FLAGS.LAYERS) this.renderLayers();
    if (fl & FLAGS.STACK) {
      this.stack = { depth: this.x.hj_stack_depth(), top: this.str(this.x.hj_stack_top_ptr(), this.x.hj_stack_top_len()) };
      this.showHud();
    }
    if (fl & FLAGS.CLIP) this.onClip(this.str(this.x.hj_clip_ptr(), this.x.hj_clip_len()));
    if (fl & FLAGS.WELCOME) this.x.hj_list_apps();
    if (fl & FLAGS.APPS) {
      const list = this.str(this.x.hj_apps_ptr(), this.x.hj_apps_len()).split('\n').filter(Boolean);
      const sel = $('app');
      const cur = this.params.get('app') || sel.value;
      sel.innerHTML = list.map((p) => `<option>${p}</option>`).join('');
      if (list.includes(cur)) sel.value = cur;
      // 换 App：B 端重开虚拟屏
      sel.onchange = () => {
        const pkg = sel.value;
        if (!pkg || pkg === this.curApp) return;   // 下拉框的值已经变了，要跟"当前会话的 App"比
        this.openSession(pkg);
      };
      if (this.params.get('app') && !this.opened) this.openSession(this.params.get('app'));
    }
    if (fl & FLAGS.OPENED) {
      this.opened = true;
      if (matchMedia('(pointer:fine)').matches) this.focusIme();
      this.stack = { depth: 0, top: '' };
      $('panel').classList.remove('on');
      history.pushState({ hj: 1 }, '');
      if ($('quality').value !== '60') this.sendQuality();
      this.requestLayers();
    }
    // 会话被结束（多半是另一个客户端接管）→ 不再自动重连
    if (fl & FLAGS.CLOSED) this.want = this.x.hj_want() !== 0;
    if (fl & (FLAGS.ERROR | FLAGS.CLOSED)) {
      const msg = this.str(this.x.hj_status_ptr(), this.x.hj_status_len());
      this.status(msg, true);
      if (this.opened && (fl & FLAGS.ERROR)) this.toast(msg, 3500);   // B 拒绝了按键 / 文字过长之类：别只写在看不见的状态行里
    }
    else if (fl & (FLAGS.WELCOME | FLAGS.OPENED)) this.status(this.str(this.x.hj_status_ptr(), this.x.hj_status_len()));
    this.drain();
  }

  // ───────── 画面 ─────────
  paint() {
    if (this.predRaf) return;   // S4：预测循环在画（下一个 rAF 就会用到新帧）
    const [x0, y0, x1, y1] = [0, 1, 2, 3].map((i) => this.x.hj_dirty(i));
    if (x1 <= x0 || y1 <= y0) return;
    // ImageData 复用：ImageData 构造函数会拷贝一份，所以每帧只做一次 memcpy，
    // 不重新分配 11MB 的缓冲（不然 GC 会抖）。
    if (!this.img || this.img.width !== this.W || this.img.height !== this.H) {
      this.img = new ImageData(this.W, this.H);
    }
    this.img.data.set(new Uint8ClampedArray(this.x.memory.buffer, this.x.hj_fb_ptr(), this.W * this.H * 4));
    this.ctx.putImageData(this.img, 0, 0, x0, y0, x1 - x0, y1 - y0);
  }

  // §4B 显示端滚动平滑：记账这次真实提交 (时刻, 原点) → 在平滑地滚就由 rAF 循环接管显示（predTick 里 hj_view 走平滑分支）。
  // 接管时 paint() 直接 return，不先直接画这一帧真实画面（否则下一个 tick 的平滑位置会落在它后面 = 反跳）。
  smoothArm() {
    if (!this.cli.smooth) return;
    const now = performance.now();
    this.x.hj_smooth_commit(now);
    if (!this.predRaf && now >= (this.smoothOffUntil || 0) && this.x.hj_smooth_armed(now)) { this.smoothTick = true; this.smoothN = 0; this.predStart(); }
  }

  // S4 重投影：滚轮之后每个 rAF 画「滚动带按未确认位移平移」的画面，直到残差收回 / 放弃预测，再整屏画一次帧缓冲
  predStart() {
    if (!this.predRaf) this.predRaf = requestAnimationFrame(() => this.predTick());
  }

  predTick() {
    const t0 = performance.now();
    // §4B：高刷屏（180 Hz）上每个 rAF 都整屏 putImageData 会把主线程 / GPU 上传占满（实测出现 100 ms 级 rAF 长间隔）；
    // 平滑只需要比提交率（60/s）更均匀的位置，两次绘制至少隔 12 ms（≤ ~80 Hz），中间的 rAF 什么都不画
    if (this.smoothTick && this.lastDraw && t0 - this.lastDraw < 12) { this.predRaf = requestAnimationFrame(() => this.predTick()); return; }
    this.lastDraw = t0;
    const p = this.x.hj_view(t0);
    if (!this.img || this.img.width !== this.W || this.img.height !== this.H) this.img = new ImageData(this.W, this.H);
    this.img.data.set(new Uint8ClampedArray(this.x.memory.buffer, p || this.x.hj_fb_ptr(), this.W * this.H * 4));
    this.ctx.putImageData(this.img, 0, 0);
    const ms = performance.now() - t0;
    this.hud.pred = Math.max(this.hud.pred || 0, ms);
    // §4B 预算：平滑每帧要把整屏拷进 ImageData 再上传，原生分辨率 + 软件画布会占满主线程、反而拖慢收帧 / 解码 → 超预算就关 3 s（回真实帧，不影响正确性）
    if (this.cli.smooth && p && this.smoothTick) {
      this.smoothN = (this.smoothN || 0) + 1;   // 前 8 个 tick 只热身（首个 tick 常含 JIT / 分配）
      this.smoothMs = this.smoothMs ? this.smoothMs * 0.7 + ms * 0.3 : ms;
      if ((this.smoothN > 8 && this.smoothMs > 6) || ms > 15) {
        this.smoothOffUntil = performance.now() + 3000; this.smoothMs = 0; this.smoothOffs = (this.smoothOffs || 0) + 1;
        this.x.hj_smooth(0); this.x.hj_smooth(1);   // 清轨迹：下一个 hj_view 返回 null，画真实帧并结束循环
      }
    }   // 主线程单帧耗时（最大值，HUD / 测试读）
    this.predStats = this.predStats || { frames: 0, maxMs: 0, sumMs: 0, ticks: 0, absD: 0, maxD: 0 };
    this.predStats.ticks += 1;
    const d = Math.abs(this.x.hj_pred_d());
    this.predStats.absD += d;
    this.predStats.maxD = Math.max(this.predStats.maxD, d);
    // 预测误差：lat 之前显示的预测原点 vs 现在 B 的原点（B 应当已经走到那里）
    const o = this.x.hj_pred_origin();
    const hist = (this.predHist = this.predHist || []);
    hist.push([t0, o + this.x.hj_pred_d(), !!p, o]);
    const H = 80;   // 误差统计的前瞻：≈ 实测滚轮→首帧延迟，与 lat 无关，各 lat 可比
    while (hist.length && hist[0][0] < t0 - H - 400) hist.shift();
    const old = hist.find((h) => h[0] >= t0 - H - 8);
    if (old && old[2] && t0 - old[0] >= H - 8) {
      const e = Math.abs(o - old[1]);
      const e0 = Math.abs(o - old[3]);   // 不预测时：当时显示的就是那时 B 的原点
      this.predStats.errBase = (this.predStats.errBase || 0) + e0;
      this.predStats.errN = (this.predStats.errN || 0) + 1;
      this.predStats.errSum = (this.predStats.errSum || 0) + e;
      this.predStats.errMax = Math.max(this.predStats.errMax || 0, e);
    }
    if (this.trace) this.trace.pred.push([t0, this.x.hj_pred_d(), o, p ? 1 : 0, this.x.hj_pred_miss()]);
    this.predStats.frames += p ? 1 : 0;
    this.predStats.maxMs = Math.max(this.predStats.maxMs, ms);
    this.predStats.sumMs += ms;
    if (!p) this.smoothTick = false;
    this.predRaf = p ? requestAnimationFrame(() => this.predTick()) : 0;
  }

  // 每帧操作线框：矩形 = 这一帧 A 端执行过的操作，按层着色，0.7 秒淡出（零往返）
  collectFlashes() {
    const n = this.x.hj_oprects_len();
    if (!n) return;
    const r = new Uint32Array(this.x.memory.buffer, this.x.hj_oprects_ptr(), n);
    const t = performance.now();
    for (let k = 0; k < n; k += 5) {
      const i = r[k];
      if (i === 1) continue;   // 滚动搬移是大块，挡住了看不清
      this.flashes.push({ t, i, x: r[k + 1], y: r[k + 2], w: r[k + 3], h: r[k + 4] });
    }
    if (this.flashes.length > 600) this.flashes.splice(0, this.flashes.length - 600);
    if (!this.flashRaf) this.flashRaf = requestAnimationFrame(() => this.drawFlashes());
  }

  drawFlashes() {
    this.flashRaf = 0;
    const c = $('ov');
    const g = c.getContext('2d');
    const now = performance.now();
    g.clearRect(0, 0, c.width, c.height);
    if (!this.wire) { this.flashes = []; return; }
    this.flashes = this.flashes.filter((f) => now - f.t < FLASH_MS);
    g.lineWidth = Math.max(2, this.W / 400);
    for (const f of this.flashes) {
      const a = 1 - (now - f.t) / FLASH_MS;
      g.globalAlpha = a * a;
      g.strokeStyle = g.fillStyle = LAYER_COLORS[f.i % LAYER_COLORS.length];
      if (f.i !== 0) { g.save(); g.globalAlpha = a * a * 0.12; g.fillRect(f.x, f.y, f.w, f.h); g.restore(); }
      g.strokeRect(f.x + 0.5, f.y + 0.5, f.w - 1, f.h - 1);
    }
    g.globalAlpha = 1;
    if (this.flashes.length) this.flashRaf = requestAnimationFrame(() => this.drawFlashes());
  }

  toggleWire() {
    this.wire = !this.wire;
    this.flashes = [];
    this.x.hj_trace(this.wire ? 1 : 0);
    const g = $('ov').getContext('2d');
    g.clearRect(0, 0, $('ov').width, $('ov').height);
    this.toast(this.wire ? '线框：每帧操作（0.7 秒淡出）' : '线框：关');
  }

  // ───────── 只读层列表 ─────────
  renderLayers() {
    const rows = this.str(this.x.hj_layers_ptr(), this.x.hj_layers_len()).split('\n').filter(Boolean);
    this.layers = rows.map((l) => {
      const [i, name, px, rects] = l.split('\t');
      return { i: +i, name: LAYER_NAMES[+i] || name, px: +px, rects: +rects };
    });
    const el = $('layers');
    el.innerHTML = '';
    for (const l of this.layers) {
      const row = document.createElement('div');
      row.className = 'ly';
      const dot = document.createElement('span');
      dot.className = 'dot';
      dot.style.background = LAYER_COLORS[l.i % LAYER_COLORS.length];
      const name = document.createElement('span');
      name.className = 'n';
      name.textContent = `${l.i} ${l.name}`;
      const px = document.createElement('span');
      px.textContent = `${(l.px / 1000).toFixed(0)}k px · ${l.rects}`;
      row.append(dot, name, px);
      el.append(row);
    }
  }

  // ───────── 会话 ─────────
  dims() {
    const m = ($('dim').value || '').match(/(\d+)\D+(\d+)\D+(\d+)/);
    const w = +(this.params.get('w') || (m && m[1]) || Math.round(innerWidth * this.dpr));
    const h = +(this.params.get('h') || (m && m[2]) || Math.round(innerHeight * this.dpr));
    const dpi = +(this.params.get('dpi') || (m && m[3]) || Math.min(560, Math.max(120, Math.round(this.dpr * 160))));
    return [Math.min(4096, w), Math.min(4096, h), dpi];
  }

  openSession(pkg) {
    this.curApp = pkg;            // 当前会话是哪个 App（换 App 时比这个，别跟下拉框比）
    const [w, h, dpi] = this.dims();
    this.W = w;
    this.H = h;
    const cv = $('cv');
    cv.width = w;
    cv.height = h;
    $('ov').width = w;
    $('ov').height = h;
    this.flashes = [];
    this.layout();
    this.ctx = cv.getContext('2d', { alpha: false, colorSpace: 'srgb', desynchronized: true });
    this.ctx.fillStyle = '#000';
    this.ctx.fillRect(0, 0, w, h);
    this.withStr(pkg, (p, n) => this.x.hj_open(p, n, w, h, dpi, +(this.params.get('fps') || 0)));
    this.drain();
    this.status(`打开 ${pkg} ${w}x${h}@${dpi}…`);
  }

  // 1:1 设备像素显示；窗口放不下时等比缩小（只影响显示，不影响帧缓冲）
  layout() {
    const s = Math.min(1, innerWidth / (this.W / this.dpr), innerHeight / (this.H / this.dpr));
    for (const id of ['cv', 'ov']) {
      const c = $(id);
      c.style.width = `${this.W / this.dpr * s}px`;
      c.style.height = `${this.H / this.dpr * s}px`;
    }
  }

  // ───────── 输入 ─────────
  slot(id) {
    if (!this.slots.has(id)) {
      const used = new Set(this.slots.values());
      let i = 0;
      while (used.has(i)) i++;
      this.slots.set(id, i);
    }
    return this.slots.get(id);
  }

  cpos(e) {
    const r = $('cv').getBoundingClientRect();
    return [(e.clientX - r.left) * this.W / r.width, (e.clientY - r.top) * this.H / r.height];
  }

  touch(phase, id, x, y, p, t) {
    if (this.trace) this.trace.in.push([performance.now(), phase, y]);
    this.x.hj_touch(phase, id, x, y, Math.round(p * 255) || 255, Math.round(t) >>> 0);
  }

  back() {
    if (!this.opened) return;
    this.x.hj_gesture(3, 0, 0, 0, 0, 0);
    this.x.hj_input_flush();
    this.drain();
  }

  bindInput() {
    const cv = $('cv');
    cv.addEventListener('pointerdown', (e) => {
      if (e.button === 2 && e.pointerType === 'mouse') { e.preventDefault(); this.back(); return; }
      if (!this.opened) return;
      cv.setPointerCapture(e.pointerId);
      const [x, y] = this.cpos(e);
      this.touch(0, this.slot(e.pointerId), x, y, e.pressure, e.timeStamp);
      this.x.hj_input_flush();
      this.drain();
      e.preventDefault();
    });
    cv.addEventListener('pointermove', (e) => {
      if (!this.opened || !this.slots.has(e.pointerId)) return;
      const id = this.slot(e.pointerId);
      for (const c of (e.getCoalescedEvents ? e.getCoalescedEvents() : [e])) {
        const [x, y] = this.cpos(c);
        this.touch(1, id, x, y, c.pressure, c.timeStamp);
      }
      this.x.hj_input_flush();
      this.drain();
    });
    const up = (ph) => (e) => {
      if (!this.opened || !this.slots.has(e.pointerId)) return;
      const [x, y] = this.cpos(e);
      this.touch(ph, this.slot(e.pointerId), x, y, 0, e.timeStamp);
      this.slots.delete(e.pointerId);
      this.x.hj_input_flush();
      this.drain();
    };
    cv.addEventListener('pointerup', up(2));
    cv.addEventListener('pointercancel', up(3));
    cv.addEventListener('wheel', (e) => {
      if (!this.opened) return;
      e.preventDefault();
      const [x, y] = this.cpos(e);
      this.x.hj_wheel(x, y, e.deltaX * this.cli.wheelMul, e.deltaY * this.cli.wheelMul, Math.round(e.timeStamp) >>> 0);
      this.x.hj_input_flush();
      this.drain();
      if (this.cli.predict) this.predStart();
    }, { passive: false });
    cv.addEventListener('contextmenu', (e) => e.preventDefault());
    addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && !e.isComposing) { this.back(); e.preventDefault(); }
    });
    addEventListener('popstate', () => {           // 浏览器返回 = 应用返回
      if (!this.opened) return;
      this.back();
      history.pushState({ hj: 1 }, '');
    });
    $('back').onclick = () => this.back();
  }

  // ───────── 面板 ─────────
  /** 最近 ≤3 s 的接收速率：bps = 帧消息字节/秒（应用层，不含 WS/TCP 头），fps = 帧/秒。 */
  hudRate() {
    const h = this.hud, b = h.win[0], dt = Math.max(1, performance.now() - b.t) / 1000;
    return { bps: (h.bytes - b.bytes) / dt, fps: (h.frames - b.frames) / dt };
  }

  showHud() {
    const { bps, fps } = this.hudRate();
    // 左下角给人看：下行 KB/s（十进制）；Alt+L 面板里同一数字按链路惯例写成 kbit/s（= KB/s × 8）
    $('hud').textContent = `↓${Math.round(bps / 1000)}KB/s`;
    $('dstat').textContent = `${Math.round(fps)} fps · ${Math.round(bps * 8 / 1000)} kbit/s · ${this.transport || '未连接'} · ${location.host}`;
  }

  bindKeys() {
    addEventListener('keydown', (e) => {
      if (!this.opened || !e.altKey || e.ctrlKey || e.metaKey) return;
      if (e.target.matches && e.target.matches('input,select,textarea') && e.target.id !== 'ime') return;
      if (e.code === 'KeyR') this.toggleWire();
      else if (e.code === 'KeyL') this.toggleDock();
      else return;
      e.preventDefault();
    });
  }

  // ───────── 键盘 / 文字 / 剪贴板 → B ─────────
  flushInput() { this.x.hj_input_flush(); this.drain(); }

  /** 发一次按键（按下 + 抬起）。meta = Android META_*_ON。 */
  sendKey(code, meta = 0) {
    if (!this.opened) return;
    const t = Math.round(performance.now()) >>> 0;
    this.x.hj_key(code, 1, meta, t);
    this.x.hj_key(code, 0, meta, t);
    this.flushInput();
  }

  /** 在 B 的焦点处输入文字（超过 B 的单次上限就按字符切开）。 */
  sendText(text) {
    if (!this.opened || !text) return;
    for (const part of this.chunkUtf8(text, MAX_TEXT_BYTES)) this.withStr(part, (p, n) => this.x.hj_text(p, n));
    this.flushInput();
  }

  chunkUtf8(text, max) {
    const out = [];
    let cur = '', n = 0;
    for (const ch of text) {
      const b = this.enc.encode(ch).length;
      if (n + b > max) { out.push(cur); cur = ''; n = 0; }
      cur += ch; n += b;
    }
    if (cur) out.push(cur);
    return out;
  }

  /** 把 B 的剪贴板设成 text；然后可选地接着发一个按键（粘贴），两者在同一批输入里按序执行。 */
  pushClip(text, thenKey) {
    if (!this.opened) return false;
    if (this.enc.encode(text).length > MAX_CLIP_BYTES) { this.toast(`剪贴板文字太长（上限 ${MAX_CLIP_BYTES} 字节）`, 3500); return false; }
    this.withStr(text, (p, n) => this.x.hj_clip_set(p, n));
    if (thenKey) {
      const t = Math.round(performance.now()) >>> 0;
      this.x.hj_key(thenKey.code, 1, thenKey.meta, t);
      this.x.hj_key(thenKey.code, 0, thenKey.meta, t);
    }
    this.flushInput();
    return true;
  }

  /** 向 B 要剪贴板文字；应答到了走 FLAGS.CLIP → onClip。delay：等 B 的应用把「复制」做完。 */
  pullClip(delay = 0) {
    if (!this.opened) return;
    const ask = () => { this.x.hj_clip_get(); this.drain(); };
    if (delay) setTimeout(ask, delay); else ask();
  }

  async onClip(text) {
    if (!text) { this.toast('B 的剪贴板是空的（或不是文字）'); return; }
    const ok = await this.writeLocalClip(text);
    const head = text.length > 24 ? text.slice(0, 24) + '…' : text;
    this.toast(ok ? `B → 本机剪贴板（${[...text].length} 字）：${head}` : `B 的剪贴板：${head}（浏览器不让写本机剪贴板，请手动复制）`, 4000);
  }

  async writeLocalClip(text) {
    try { await navigator.clipboard.writeText(text); return true; } catch { /* 非安全上下文 / 没有焦点：退到 execCommand */ }
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.cssText = 'position:fixed;left:-1000px;top:0;opacity:0';
    document.body.appendChild(ta);
    ta.select();
    let ok = false;
    try { ok = document.execCommand('copy'); } catch { /* ignore */ }
    ta.remove();
    this.focusIme();
    return ok;
  }

  /** 本机剪贴板 → B（面板按钮：读剪贴板要用户手势 + 权限；Ctrl+V 走 paste 事件不需要）。 */
  async pushLocalClip() {
    let t = '';
    try { t = await navigator.clipboard.readText(); } catch { this.toast('读不了本机剪贴板：请直接在页面里按 Ctrl+V', 3500); return; }
    if (!t) { this.toast('本机剪贴板里没有文字'); return; }
    if (this.pushClip(t)) this.toast(`本机 → B 剪贴板（${[...t].length} 字）`);
  }

  focusIme() { const el = $('ime'); if (el && this.opened && document.activeElement !== el) el.focus({ preventScroll: true }); }

  metaOf(e) { return (e.shiftKey ? META.shift : 0) | (e.altKey ? META.alt : 0) | (e.ctrlKey ? META.ctrl : 0); }

  bindKeyboard() {
    const ime = $('ime');
    const inPanel = (e) => e.target && e.target.matches && e.target.matches('input,select,textarea') && e.target !== ime;
    const down = new Map();   // KeyboardEvent.code → Android 键码：已按下、还没抬起的键
    const releaseAll = () => {
      if (!down.size) return;
      for (const [, k] of down) this.x.hj_key(k.code, 0, k.meta, Math.round(performance.now()) >>> 0);
      down.clear();
      this.flushInput();
    };

    addEventListener('keydown', (e) => {
      if (!this.opened || e.isComposing || e.keyCode === 229 || inPanel(e)) return;
      if (e.altKey && !e.ctrlKey) return;   // Alt 组合：面板热键 / 浏览器自己的（Alt+←）
      if (e.ctrlKey && !e.metaKey) {
        const k = e.key.length === 1 ? e.key.toLowerCase() : '';
        if (k === 'v') return;   // 不拦：让浏览器触发 paste 事件（那里能拿到本机剪贴板）
        if (k && CTRL_FWD.includes(k)) {
          e.preventDefault();
          this.sendKey(KEYCODE_A + k.charCodeAt(0) - 97, META.ctrl);
          if (k === 'c' || k === 'x') this.pullClip(250);   // 等 B 的应用完成复制，再把 B 的剪贴板同步回本机
        }
        return;
      }
      if (e.metaKey) return;
      const code = KEYS[e.code];
      if (code === undefined) return;   // 可打印字符：交给输入框，走 input 事件
      e.preventDefault();
      const meta = this.metaOf(e);
      down.set(e.code, { code, meta });
      this.x.hj_key(code, 1, meta, Math.round(e.timeStamp) >>> 0);   // 按住不放：浏览器的重复 keydown 照发，B 当作重复键
      this.flushInput();
    });
    addEventListener('keyup', (e) => {
      const k = down.get(e.code);
      if (!k) return;
      down.delete(e.code);
      this.x.hj_key(k.code, 0, k.meta, Math.round(e.timeStamp) >>> 0);
      this.flushInput();
    });
    addEventListener('blur', releaseAll);
    document.addEventListener('visibilitychange', () => { if (document.hidden) releaseAll(); });

    // Ctrl+V：先把本机剪贴板写到 B 的剪贴板，再发 Ctrl+V（同一批输入，按序执行）
    addEventListener('paste', (e) => {
      if (!this.opened || inPanel(e)) return;
      e.preventDefault();
      const t = e.clipboardData ? e.clipboardData.getData('text/plain') : '';
      if (!t) { this.toast('本机剪贴板里没有文字'); return; }
      this.pushClip(t, { code: KEYCODE_V, meta: META.ctrl });
    });

    // 可打印字符与输入法：隐藏输入框收到的文字原样发给 B。组合（拼音候选）期间不发，提交时发
    const flushIme = () => { const t = ime.value; ime.value = ''; if (t) this.sendText(t); };
    ime.addEventListener('input', (e) => { if (!e.isComposing) flushIme(); });
    ime.addEventListener('compositionend', flushIme);
    // 手机软键盘：输入框是空的时候按退格，只有 beforeinput（没有可用的 keydown）
    ime.addEventListener('beforeinput', (e) => {
      if (e.inputType === 'deleteContentBackward' && !ime.value && !e.isComposing) { e.preventDefault(); this.sendKey(KEYS.Backspace); }
    });
    // 鼠标点画面后让输入框拿焦点（触屏不自动拿，免得每次点按都弹软键盘；触屏用面板里的 ⌨ 按钮）
    const cv = $('cv');
    cv.addEventListener('pointerup', (e) => { if (e.pointerType === 'mouse') this.focusIme(); });
    ime.addEventListener('blur', () => { setTimeout(() => { if (this.opened && matchMedia('(pointer:fine)').matches && !document.activeElement?.matches?.('input,select,textarea,button')) this.focusIme(); }, 0); });

    // 面板里的按键按钮：不抢输入框的焦点
    const keys = $('keys');
    keys.addEventListener('mousedown', (e) => e.preventDefault());
    keys.addEventListener('click', (e) => {
      const b = e.target.closest('button');
      if (!b) return;
      if (b.dataset.k) this.sendKey(+b.dataset.k, +(b.dataset.m || 0));
      else if (b.id === 'kbd') { ime.focus(); this.toast('键盘已接到 B：直接打字（中文输入法可用）'); }
      else if (b.id === 'clipPush') this.pushLocalClip();
      else if (b.id === 'clipPull') this.pullClip();
    });
  }

  sendQuality() {
    if (!this.opened) return;
    this.x.hj_quality(+$('quality').value);
    this.drain();
  }

  toggleDock() {
    const dock = $('dock');
    dock.hidden = !dock.hidden;
    if (!dock.hidden) {
      this.showHud();
      this.requestLayers();
    }
  }

  requestLayers() {
    if (!this.opened || $('dock').hidden) return;
    this.x.hj_layer_list();
    this.drain();
  }

  // 自动脚本在 auto.js（按需加载）
  // ───────── 启动 ─────────
  async boot() {
    const r = await WebAssembly.instantiateStreaming(fetch('viewer.wasm'), {});
    this.x = r.instance.exports;
    const quality = $('quality');
    const saved = localStorage.getItem('hjQuality');
    if ([...quality.options].some(o => o.value === saved)) quality.value = saved;
    quality.onchange = () => {
      this.sendQuality();
      localStorage.setItem('hjQuality', quality.value);
      quality.blur();
      this.focusIme();
    };
    $('gear').onclick = () => $('panel').classList.toggle('on');
    $('go').onclick = () => { this.params.set('app', $('app').value); this.connect(); };
    $('tok').value = this.params.get('t') || '';
    $('dim').value = this.dims().join(' × ').replace(/ × (\d+)$/, ' / $1');
    this.bindInput();
    this.bindKeys();
    this.bindKeyboard();
    setInterval(() => {
      const h = this.hud, last = h.win[h.win.length - 1], moved = h.frames > last.frames;
      h.win.push({ t: performance.now(), frames: h.frames, bytes: h.bytes });
      if (h.win.length > 4) h.win.shift();
      this.showHud();
      if (moved) this.requestLayers();
    }, 1000);
    addEventListener('resize', () => { if (this.W) this.layout(); });
    try { this.dev = !!(await (await fetch('/info')).json()).dev; } catch { this.dev = false; }   // 开发模式的 host 不要令牌
    if (this.dev) $('tok').placeholder = '开发模式：不需要令牌';
    if (this.dev || this.params.get('t')) {
      this.connect();
      if (this.params.get('auto')) {
        $('gear').style.display = 'none';
        const { installAuto } = await import('./auto.js');
        installAuto(this);
        const wait = setInterval(() => {
          if (!this.opened) return;
          clearInterval(wait);
          this.auto(this.params.get('auto'));
        }, 100);
      }
    } else {
      $('panel').classList.add('on');
      this.status('填入令牌后点「连接并打开」');
    }
  }
}

const app = new App();
// 调试钩子：浏览器控制台里能直接看 app（hjApp.x.hj_oprects_len() 等）
window.hjApp = app;
app.boot().catch((e) => app.status('启动失败：' + e, true));
