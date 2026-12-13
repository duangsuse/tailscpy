// 活镜查看端（M1）：WebTransport + rd.wasm 解码 + 画布 + 输入 + l / r 调试面。
// 线程：M1 全在主线程（Worker / OPFS 是 M3）。wasm 里存画布，JS 只按脏矩形 putImageData。
const $ = (id: string) => document.getElementById(id)!
const VER = 1

// ───────── 启动：URL → 连接参数 ─────────
const params = new URLSearchParams(location.hash.slice(1))
const B = params.get('b'), HASH = params.get('h'), TOKEN = params.get('t')
const hexBytes = (h: string) => Uint8Array.from(h.match(/../g)!.map(x => parseInt(x, 16)))
function setMsg(t: string) { const m = $('msg'); m.textContent = t; m.style.display = t ? 'flex' : 'none' }
function toast(t: string, ms = 3000) { const e = $('toast'); e.textContent = t; e.style.display = 'block'; clearTimeout((e as any)._t); (e as any)._t = setTimeout(() => e.style.display = 'none', ms) }
function status(t: string, bad = false) { const e = $('st'); e.textContent = t; e.className = bad ? 'bad' : '' }

// ───────── rd.wasm ─────────
const wasm = (await WebAssembly.instantiate(await (await fetch('./rd.wasm')).arrayBuffer(), {})).instance.exports as any
const mem = () => new Uint8Array(wasm.memory.buffer)
const enc = new TextEncoder(), dec = new TextDecoder()
function withBytes<T>(b: Uint8Array, f: (p: number, n: number) => T): T { const p = wasm.rd_alloc(b.length); mem().set(b, p); try { return f(p, b.length) } finally { wasm.rd_free(p, b.length) } }
const outText = (n: number) => dec.decode(mem().slice(wasm.rd_out_ptr(), wasm.rd_out_ptr() + n))
function upBytes(msg: any): Uint8Array {
  const n = withBytes(enc.encode(JSON.stringify(msg)), (p, l) => wasm.rd_up_encode(p, l))
  if (n < 0) throw new Error('Up 编码: ' + outText(wasm.rd_out_len ? wasm.rd_out_len() : 0) + ' ' + JSON.stringify(msg))
  return mem().slice(wasm.rd_out_ptr(), wasm.rd_out_ptr() + n)
}

// ───────── 状态 ─────────
const S: any = (window as any).__hj = {
  w: 0, h: 0, connected: false, editable: false, apps: [] as any[], params: [] as any[], pkg: '', stats: null as any,
  rxBytes: 0, rxWin: [] as [number, number][], txMsgs: 0, verifyFail: 0, applyErr: '', lastSeq: 0, rtt: [] as number[], probe: '', mask: 0, replaced: false,
}
;(window as any).__hj = { S, sendUp: (m: any) => send(m), canvasHash: () => canvasHash(), snapshot: (k?: number) => snapshot(k), exportLong: () => exportLong() }
/** 长截屏（23b）：当前 Scroll 画布的已知范围，没有内容的行留透明。返回 PNG dataURL */
async function exportLong(): Promise<string> {
  if (!SC?.known) return ''
  const [y0, y1] = SC.known, w = SC.rect.w, h = y1 - y0, mem = wasm.memory.buffer
  const img = new ImageData(w, h)
  for (let y = y0; y < y1; y++) {
    const t = Math.floor(y / TILE), ptr = wasm.rd_scroll_tile_ptr(t); if (!ptr) continue
    img.data.set(new Uint8Array(mem, ptr + (y - t * TILE) * w * 4, w * 4), (y - y0) * w * 4)
  }
  // 右缘窄带待定的行（运动中路过、B 没在停稳时见过）：用左邻列延伸（93 任务 23b 允许，占比另计）
  const d = img.data; let pend = 0
  for (let r = 0; r < h; r++) {
    const o = r * w * 4; if (!d[o + 3]) continue
    let x = w - 1; while (x > 0 && !d[o + x * 4 + 3]) x--
    if (x < w - 1) { pend++; for (let i = x + 1; i < w; i++) d.copyWithin(o + i * 4, o + x * 4, o + x * 4 + 4) }
  }
  S.longPending = pend / Math.max(1, h)
  const oc = new OffscreenCanvas(w, h); oc.getContext('2d')!.putImageData(img, 0, 0)
  const b = await oc.convertToBlob({ type: 'image/png' }); const u8 = new Uint8Array(await b.arrayBuffer()); let s = ''; for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode(...u8.subarray(i, i + 0x8000))
  return 'data:image/png;base64,' + btoa(s)
}
/** 测试用：直接从 wasm 内存合成 A 当前看到的画面（区域 0 + Scroll 区域按本地视口），不依赖 requestAnimationFrame。返回 PNG dataURL */
async function snapshot(k = 0.5): Promise<string> {
  const W = S.w, H = S.h, mem = wasm.memory.buffer
  const img = new ImageData(new Uint8ClampedArray(new Uint8Array(mem, wasm.rd_canvas_ptr(), W * H * 4)), W, H)
  if (SC) {
    const { x, y, w, h } = SC.rect, vy = Math.round(SC.vy), d = img.data
    for (let r = 0; r < h; r++) {
      const cy = vy + r, t = Math.floor(cy / TILE), ptr = wasm.rd_scroll_tile_ptr(t), o = ((y + r) * W + x) * 4
      const row = ptr ? new Uint8Array(mem, ptr + (cy - t * TILE) * w * 4, w * 4) : null
      for (let i = 0; i < w; i++) { if (row && row[i * 4 + 3]) { d[o + i * 4] = row[i * 4]; d[o + i * 4 + 1] = row[i * 4 + 1]; d[o + i * 4 + 2] = row[i * 4 + 2]; d[o + i * 4 + 3] = 255 } else { d[o + i * 4] = 255; d[o + i * 4 + 1] = 0; d[o + i * 4 + 2] = 255; d[o + i * 4 + 3] = 255 } }
    }
  }
  const oc = new OffscreenCanvas(W, H); oc.getContext('2d')!.putImageData(img, 0, 0)
  const sc = new OffscreenCanvas(Math.round(W * k), Math.round(H * k)); sc.getContext('2d')!.drawImage(oc, 0, 0, sc.width, sc.height)
  const b = await sc.convertToBlob({ type: 'image/png' }); const u8 = new Uint8Array(await b.arrayBuffer()); let s = ''; for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode(...u8.subarray(i, i + 0x8000))
  return 'data:image/png;base64,' + btoa(s)
}
let cv = $('cv') as HTMLCanvasElement, ctx = cv.getContext('2d')!
const ov = $('ov') as HTMLCanvasElement, octx = ov.getContext('2d')!

// ───────── 连接 ─────────
let wt: any = null, ctlW: WritableStreamDefaultWriter, upW: WritableStreamDefaultWriter
let backoff = 500
const send = (m: any) => {
  if (!S.connected) return
  const name = typeof m === 'string' ? m : Object.keys(m)[0]
  const w = ['Hello', 'Inventory', 'Open', 'Close', 'Tune', 'Ping', 'Probe'].includes(name) ? ctlW : upW
  w.write(upBytes(m)).catch(() => {})
}

async function connect() {
  if (!B || !HASH || !TOKEN) { setMsg('缺少连接参数。\n用 B 上打印的 URL 打开：#b=<地址:端口>&h=<证书hash>&t=<token>'); return }
  status('连接中…'); setMsg('连接中…')
  try {
    wt = new (window as any).WebTransport(`https://${B}/`, { serverCertificateHashes: [{ algorithm: 'sha-256', value: hexBytes(HASH) }] })
    await wt.ready
  } catch (e: any) { return failed('连不上 B：' + (e?.message || e)) }
  const bi = await wt.createBidirectionalStream(); ctlW = bi.writable.getWriter()
  upW = (await wt.createUnidirectionalStream()).getWriter()
  S.connected = true
  ctlW.write(upBytes({ Hello: { ver: VER, token: TOKEN, cache_id: cacheId(), cache_rev: 0 } }))
  readStream(bi.readable, onDown)
  ;(async () => { const r = wt.incomingUnidirectionalStreams.getReader(); let first = true
    while (true) { const { value, done } = await r.read(); if (done) break
      if (first) { first = false; readStream(value, onTx) } else readProbe(value) } })()
  wt.closed.then(() => failed('连接已断开'), (e: any) => failed('连接已断开：' + (e?.message || e)))
  setInterval(() => { if (S.connected) { send({ Ping: { t: Math.round(performance.now() * 1000) } }) } }, 2000)
}
function failed(m: string) {
  if (!S.connected && !wt) return
  S.connected = false; wt = null; status(m, true)
  if (S.replaced) { setMsg('已在别处打开'); return }
  setMsg(m + '\n重连中…'); setTimeout(connect, backoff); backoff = Math.min(backoff * 2, 8000)
}
function cacheId() { let c = ''; try { c = localStorage.getItem('hj_cache_id') || '' } catch {} if (!c) { c = crypto.randomUUID(); try { localStorage.setItem('hj_cache_id', c) } catch {} } return c }

async function readStream(rs: ReadableStream<Uint8Array>, on: (body: Uint8Array) => void) {
  // 分块队列 + 只在凑够一条消息时拼一次（原先每到一块就把整个缓冲重新拼接，大 Tx 是平方级拷贝）
  const r = rs.getReader(); const chunks: Uint8Array[] = []; let have = 0; let need = -1
  const take = (n: number): Uint8Array => {
    const out = new Uint8Array(n); let o = 0
    while (o < n) { const c = chunks[0]; const k = Math.min(c.length, n - o); out.set(c.subarray(0, k), o); o += k; if (k === c.length) chunks.shift(); else chunks[0] = c.subarray(k) }
    have -= n; return out
  }
  try {
    while (true) {
      const { value, done } = await r.read(); if (done) break
      S.rxBytes += value.length; S.rxWin.push([performance.now(), value.length])
      chunks.push(value); have += value.length
      while (true) {
        if (need < 0) { if (have < 4) break; const h = take(4); need = new DataView(h.buffer).getUint32(0, true) }
        if (have < need) break
        const body = take(need); need = -1; on(body)
      }
    }
  } catch (e) { console.warn('读流出错', e) }
}
let probeStart = 0
async function readProbe(rs: ReadableStream<Uint8Array>) {
  const r = rs.getReader(); let n = 0; const t0 = performance.now()
  while (true) { const { value, done } = await r.read(); if (done) break; n += value.length }
  const dt = (performance.now() - t0) / 1000
  S.probe = `下行 ${(n / 1024).toFixed(0)} KB / ${dt.toFixed(2)}s = ${(n / 1024 / dt).toFixed(0)} KB/s`; renderPanel()
}

// ───────── 下行 ─────────
let queue: Promise<void> = Promise.resolve()
const early: Uint8Array[] = []   // Opened（ctl）可能晚于第一批 tx 到达：先攒着
function onTx(body: Uint8Array) { if (!S.w) { early.push(body); return } queue = queue.then(() => applyTx(body)) }

function onDown(body: Uint8Array) {
  const n = withBytes(body, (p, l) => wasm.rd_down_apply(p, l))
  if (n < 0) { S.applyErr = outText(0); return }
  const m = JSON.parse(outText(n)); const name = typeof m === 'string' ? m : Object.keys(m)[0]; const v = typeof m === 'string' ? null : m[name]
  switch (name) {
    case 'Welcome': S.apps = v.apps; S.params = v.params; fillApps(); status('已连接'); backoff = 500; setMsg('选择右上角的 App'); autoOpen(); break
    case 'Opened': openCanvas(v.geom.w, v.geom.h); S.pkg = v.pkg; ($('app') as HTMLSelectElement).value = v.pkg; setMsg(''); status(v.pkg); drainEarly(); break
    case 'Focus': S.editable = v.editable; $('foc').textContent = v.editable ? '⌨ 输入中' : ''; break
    case 'Clip': navigator.clipboard.writeText(v.s).catch(() => toast('B 的剪贴板：' + v.s.slice(0, 40) + '（点此复制）', 6000)); break
    case 'Stats': S.stats = v; renderPanel(); break
    case 'Params': S.params = v.params; renderPanel(); break
    case 'Fault': toast(faultText(v.code, v.msg), 5000); if (v.code === 'AppGone') { setMsg('会话已结束，请重新选择 App'); S.pkg = ''; ($('app') as HTMLSelectElement).value = '' } break
    case 'Replaced': S.replaced = true; setMsg('已在别处打开'); break
    case 'Pong': { const rtt = (performance.now() * 1000 - v.t) / 1000; S.rtt.push(rtt); if (S.rtt.length > 200) S.rtt.shift(); break }
  }
}
function faultText(code: string, msg: string) {
  return ({ OffSession: '该操作超出会话允许的应用范围，已返回', AppGone: '应用已退出', BlankFrame: 'B 端画面为空（受保护内容或 App 未启动）', Stale: '内容已过期，请再点一次',
    BadToken: 'token 不对', BadVersion: '版本不一致', Busy: 'B 忙' } as any)[code] + (msg ? '：' + msg : '')
}

function openCanvas(w: number, h: number) {
  S.w = w; S.h = h; wasm.rd_canvas_init(w, h); SC = null; S.scroll = null
  cv.width = ov.width = w; cv.height = ov.height = h
  const wrap = $('wrap'); const fit = () => { const st = $('stage'); const s = Math.min(st.clientWidth / w, st.clientHeight / h); wrap.style.width = w * s + 'px'; wrap.style.height = h * s + 'px'; S.scale = s; renderPanel() }
  fit(); (window as any).onresize = fit
  ctx.clearRect(0, 0, w, h); octx.clearRect(0, 0, w, h)
}
function drainEarly() { while (early.length) { const b = early.shift()!; queue = queue.then(() => applyTx(b)) } }

let dirty: [number, number, number, number] | null = null
const flashes: any[] = []
async function applyTx(body: Uint8Array) {
  const t0 = performance.now()
  const n = withBytes(body, (p, l) => wasm.rd_down_apply(p, l))
  if (n < 0) { S.applyErr = outText(wasm.rd_out_len()); S.resyncs = (S.resyncs || 0) + 1; console.warn('Tx 应用失败，Resync：', S.applyErr); send({ Resync: { page: 1 } }); return }
  const m = JSON.parse(outText(n)); const t = m.Tx
  if (m.Page) { onPage(m.Page); return }
  if (!t) { return }
  S.txMsgs++; S.lastSeq = t.seq
  for (const r of t.rects) {
    if (r.r === 1 && SC) scDirty(r.y, r.y + r.h); else addDirty(r.x, r.y, r.w, r.h)
    if (r.k !== 'Verify') flashes.push({ ...r, t: performance.now() })
  }
  if (SC && t.known) { SC.known = t.known; if (SC.known[2] || SC.known[3]) clampView() }
  if (SC && t.rects.some((r: any) => r.k === 'Overlay' || r.k === 'OverlayDrop')) {   // Overlay 表变了：重建要画在画布之上的瞬态块
    const n = wasm.rd_overlays(); const list = JSON.parse(outText(n)); const mem = wasm.memory.buffer
    SC.ovs = list.map((o: any) => { const c = new OffscreenCanvas(o.w, o.h); c.getContext('2d')!.putImageData(new ImageData(new Uint8ClampedArray(mem, o.p, o.w * o.h * 4).slice(), o.w, o.h), 0, 0); return { ...o, c } })
  }
  if (t.verify_fail.length) { S.verifyFail += t.verify_fail.length; console.warn('校验失败', t.verify_fail) }
  // 有损图片：wasm 不带 JPEG 解码，浏览器原生解（createImageBitmap）后写回画布
  for (const im of t.images) {
    const p = wasm.rd_image_ptr(im.i), l = wasm.rd_image_len(im.i)
    const jpg = mem().slice(p, p + l)
    try {
      const bmp = await createImageBitmap(new Blob([jpg], { type: 'image/jpeg' }))
      const oc = new OffscreenCanvas(im.w, im.h); const c2 = oc.getContext('2d')!; c2.drawImage(bmp, 0, 0, im.w, im.h)
      const px = c2.getImageData(0, 0, im.w, im.h).data
      withBytes(new Uint8Array(px.buffer), (pp) => wasm.rd_put_rgba(im.x, im.y, im.w, im.h, pp))
    } catch (e) { console.warn('图片解码失败', e) }
  }
  send({ Ack: { seq: t.seq } })
  S.applyMs = (S.applyMs || 0) * 0.9 + (performance.now() - t0) * 0.1; S.applied = (S.applied || 0) + 1
  scheduleRender()
}
// ───────── Scroll 区域：A 本地滚动（30 §2）─────────
// 长画布在 wasm 里按 TILE 行分块；每块对应一张离屏 canvas，合成时按视口 drawImage（GPU 拷贝），没内容的行（alpha=0）露出占位色
let SC: any = null
const TILE = 1024
function onPage(pg: any) {
  const r = pg.regions.find((x: any) => x.kind === 'Scroll')
  SC = r ? { rect: r.rect, vy: r.start_y, vel: 0, known: null, tiles: new Map(), dirty: new Map(), bg: '#000', bgSet: false, sent: NaN, anim: false } : null
  S.scroll = SC; ctx.clearRect(0, 0, S.w, S.h); dirty = [0, 0, S.w, S.h]; scheduleRender()
}
function scDirty(y0: number, y1: number) {
  for (let t = Math.floor(y0 / TILE); t * TILE < y1; t++) {
    const a = Math.max(y0, t * TILE) - t * TILE, b = Math.min(y1, (t + 1) * TILE) - t * TILE
    const d = SC.dirty.get(t); SC.dirty.set(t, d ? [Math.min(d[0], a), Math.max(d[1], b)] : [a, b])
  }
}
function clampView() {
  if (!SC?.known) return
  const [mn, mx, top, bot] = SC.known, h = SC.rect.h
  if (bot && SC.vy > mx - h) { SC.vy = Math.max(mx - h, top ? mn : -Infinity); SC.vel = 0 }
  if (top && SC.vy < mn) { SC.vy = mn; SC.vel = 0 }
}
function scrollBy(dy: number) { if (!SC) return; SC.vy += dy; clampView(); scheduleRender(); sendView() }
function inRect(p: any) { return SC && p.x >= SC.rect.x && p.x < SC.rect.x + SC.rect.w && p.y >= SC.rect.y && p.y < SC.rect.y + SC.rect.h }
/** 屏幕坐标的点 → 协议坐标：Scroll 区域里 y 是内容坐标 */
function toPt(p: any) { return inRect(p) ? { region: 1, x: p.x, y: Math.round(SC.vy + p.y - SC.rect.y) } : p }
function drawScroll() {
  const w = SC.rect.w, mem = wasm.memory.buffer
  for (const [t, [a, b]] of SC.dirty) {   // 新写入的行搬到对应的离屏 canvas
    const ptr = wasm.rd_scroll_tile_ptr(t); if (!ptr) continue
    let c = SC.tiles.get(t); if (!c) { c = new OffscreenCanvas(w, TILE); SC.tiles.set(t, c) }
    const img = new ImageData(new Uint8ClampedArray(mem, ptr + a * w * 4, (b - a) * w * 4), w, b - a)
    c.getContext('2d')!.putImageData(img, 0, a)
    if (!SC.bgSet) { const px = new Uint8Array(mem, ptr + a * w * 4, 4); if (px[3]) { SC.bg = `rgb(${px[0]},${px[1]},${px[2]})`; SC.bgSet = true } }
  }
  SC.dirty.clear()
  const { x, y, h } = SC.rect, vy = Math.round(SC.vy)
  ctx.save(); ctx.beginPath(); ctx.rect(x, y, w, h); ctx.clip()
  ctx.fillStyle = SC.bg; ctx.fillRect(x, y, w, h)
  for (let t = Math.floor(vy / TILE); t * TILE < vy + h; t++) {
    const c = SC.tiles.get(t); if (!c) continue
    const s0 = Math.max(vy, t * TILE), s1 = Math.min(vy + h, (t + 1) * TILE)
    ctx.drawImage(c, 0, s0 - t * TILE, w, s1 - s0, x, y + s0 - vy, w, s1 - s0)
  }
  for (const o of SC.ovs || []) ctx.drawImage(o.c, x + o.x, y + o.y - vy)   // Overlay 画在画布之上（20 §5）
  ctx.restore()
  sendView()
}
// 每帧（≥16 ms）最多一条 View，新值覆盖旧值；不依赖 requestAnimationFrame（标签页在后台时它不跑，B 也得知道视口）
function sendView() {
  if (!SC || !S.connected) return
  const vy = Math.round(SC.vy), now = performance.now()
  if (vy === SC.sent) return
  if (now - (SC.sentAt || 0) < 16) { if (!SC.viewTimer) SC.viewTimer = setTimeout(() => { SC.viewTimer = 0; sendView() }, 16); return }
  SC.sent = vy; SC.sentAt = now; send({ View: { page: 1, region: 1, y: vy, vy: Math.round(SC.vel) } })
}
function addDirty(x: number, y: number, w: number, h: number) {
  if (!dirty) dirty = [x, y, x + w, y + h]; else { dirty[0] = Math.min(dirty[0], x); dirty[1] = Math.min(dirty[1], y); dirty[2] = Math.max(dirty[2], x + w); dirty[3] = Math.max(dirty[3], y + h) }
}
let rafPending = false
function scheduleRender() { if (!rafPending) { rafPending = true; requestAnimationFrame(render) } }
function render() {
  rafPending = false; S.renders = (S.renders || 0) + 1
  if (dirty && S.w) {
    const [x0, y0, x1, y1] = dirty; dirty = null
    const img = new ImageData(new Uint8ClampedArray(wasm.memory.buffer, wasm.rd_canvas_ptr(), S.w * S.h * 4), S.w, S.h)
    ctx.putImageData(img, 0, 0, x0, y0, x1 - x0, y1 - y0)
    if (S.mask === 2) drawLayers()
  }
  if (SC && S.w) {
    if (SC.anim) {   // 惯性：A 自己的动画，不进协议
      SC.vy += SC.vel / 60; SC.vel *= 0.94; clampView()
      if (Math.abs(SC.vel) < 20) { SC.anim = false; SC.vel = 0 } else scheduleRender()
    }
    drawScroll()
  }
  drawFlashes()
}
function canvasHash(): string {   // 测试用：整个画布的快速摘要
  if (!S.w) return ''
  const b = new Uint8Array(wasm.memory.buffer, wasm.rd_canvas_ptr(), S.w * S.h * 4); let h = 2166136261 >>> 0
  for (let i = 0; i < b.length; i += 97) h = Math.imul(h ^ b[i], 16777619) >>> 0
  return h.toString(16)
}

// ───────── r 遮罩 ─────────
const KC: any = { Fill: '#4cf', 'Lit.Palette': '#4f8', 'Lit.Residual': '#fd4', 'Lit.Raw': '#f84', Image: '#f4c', Copy: '#fa4', Overlay: '#8f4' }
function drawFlashes() {
  if (S.mask !== 1) { if (S.mask !== 2) octx.clearRect(0, 0, S.w, S.h); return }
  octx.clearRect(0, 0, S.w, S.h); const now = performance.now()
  for (let i = flashes.length - 1; i >= 0; i--) { const f = flashes[i], a = 1 - (now - f.t) / 1500; if (a <= 0) { flashes.splice(i, 1); continue }
    const fx = f.r === 1 && SC ? SC.rect.x + f.x : f.x, fy = f.r === 1 && SC ? SC.rect.y + f.y - SC.vy : f.y
    octx.globalAlpha = a; octx.strokeStyle = KC[f.k] || '#fff'; octx.lineWidth = 4; octx.strokeRect(fx + 2, fy + 2, f.w - 4, f.h - 4) }
  octx.globalAlpha = 1
  if (flashes.length) scheduleRender()
}
function drawLayers() {   // 图 / 文 / 视三类区：按每个像素最后一次写入的层着色（bg 绿、lit 紫）
  const l = new Uint8Array(wasm.memory.buffer, wasm.rd_layer_ptr(), S.w * S.h); const img = octx.createImageData(S.w, S.h); const d = new Uint32Array(img.data.buffer)
  for (let i = 0; i < l.length; i++) d[i] = l[i] === 1 ? 0x3c40ff40 : l[i] === 2 ? 0x50ff40ff : 0
  octx.putImageData(img, 0, 0)
}
function setMask(m: number) { S.mask = m; octx.clearRect(0, 0, S.w, S.h); if (m === 2) drawLayers(); if (m === 1) scheduleRender(); toast(['遮罩：关', '遮罩：最近刷新的矩形（蓝=Fill 绿=调色板 黄=残差 紫=图片）', '遮罩：图/文分层（绿=无损 紫=有损图片）'][m]) }

// ───────── App 选择 ─────────
function fillApps() {
  const s = $('app') as HTMLSelectElement; s.length = 1
  for (const a of S.apps) { const o = document.createElement('option'); o.value = a.pkg; o.textContent = a.name === a.pkg ? a.pkg : `${a.name}（${a.pkg}）`; s.appendChild(o) }
  s.value = S.pkg
}
($('app') as HTMLSelectElement).onchange = (e) => { const p = (e.target as HTMLSelectElement).value; if (!p) { send('Close'); return } location.hash = location.hash.replace(/&?app=[^&]*/, '') + '&app=' + p; openApp(p) }
function openApp(p: string) { setMsg('打开 ' + p + ' …'); S.w = 0; send({ Open: { pkg: p, geom: null } }) }
function autoOpen() { const a = new URLSearchParams(location.hash.slice(1)).get('app'); if (a && S.apps.some((x: any) => x.pkg === a)) openApp(a) }

// ───────── 输入 ─────────
const wrap = $('wrap')
const pos = (e: MouseEvent) => { const r = wrap.getBoundingClientRect(); return { region: 0, x: Math.round((e.clientX - r.left) * S.w / r.width), y: Math.round((e.clientY - r.top) * S.h / r.height) } }
let down: any = null
const LONG_MS = 500, SLOP = 8
wrap.addEventListener('contextmenu', e => e.preventDefault())
wrap.addEventListener('pointerdown', e => {
  $('ime').focus()
  if (!S.w || !S.connected) return
  if (e.button === 2) { send('Back'); return }
  if (e.button !== 0) return
  wrap.setPointerCapture(e.pointerId)
  const p = pos(e)
  if (SC) { SC.anim = false; SC.vel = 0 }
  down = { x: e.clientX, y: e.clientY, p, drag: false, long: false, dot: dot(e), local: false }
  down.timer = setTimeout(() => { if (down && !down.drag) { down.long = true; send({ LongPress: { page: 1, at: toPt(p) } }) } }, LONG_MS)
})
wrap.addEventListener('pointermove', e => {
  if (!down) return
  if (!down.drag && Math.hypot(e.clientX - down.x, e.clientY - down.y) > SLOP && !down.long) {
    down.drag = true; clearTimeout(down.timer); down.t = performance.now()
    // 起点在 Scroll 区域且以纵向为主 → 本地滚动（不把拖动转发成 B 的触摸滑动，30 §3）
    down.local = inRect(down.p) && Math.abs(e.clientY - down.y) >= Math.abs(e.clientX - down.x)
    if (down.local) { down.vy0 = SC.vy; down.ly = e.clientY; down.lt = down.t }
    else send({ Touch: { page: 1, phase: 0, at: down.p, dt: 0 } })
  }
  if (down.drag && down.local) {
    const k = S.h / wrap.getBoundingClientRect().height, now = performance.now()
    SC.vy = down.vy0 - (e.clientY - down.y) * k; clampView(); sendView()
    const dt = Math.max(1, now - down.lt); SC.vel = SC.vel * 0.6 + (-(e.clientY - down.ly) * k / dt * 1000) * 0.4; down.ly = e.clientY; down.lt = now
    scheduleRender(); return
  }
  if (down.drag) { const now = performance.now(); send({ Touch: { page: 1, phase: 1, at: pos(e), dt: Math.round(now - down.t) } }); down.t = now }
})
wrap.addEventListener('pointerup', e => {
  if (!down) return
  clearTimeout(down.timer)
  if (down.drag && down.local) { if (performance.now() - down.lt < 80 && Math.abs(SC.vel) > 50) { SC.anim = true; scheduleRender() } else SC.vel = 0 }
  else if (down.drag) send({ Touch: { page: 1, phase: 2, at: pos(e), dt: Math.round(performance.now() - down.t) } })
  else if (!down.long) send({ Tap: { page: 1, at: toPt(down.p) } })
  setTimeout(() => down?.dot?.remove(), 0); down = null
})
function dot(e: PointerEvent) { const d = document.createElement('div'); const r = wrap.getBoundingClientRect()
  d.style.cssText = `position:absolute;width:20px;height:20px;border-radius:50%;background:#fff6;left:${e.clientX - r.left - 10}px;top:${e.clientY - r.top - 10}px;pointer-events:none`
  wrap.appendChild(d); setTimeout(() => d.remove(), 600); return d }   // 按下反馈：短暂的圆点
wrap.addEventListener('wheel', e => {
  e.preventDefault(); if (!S.w) return
  const p = pos(e)
  if (inRect(p) && Math.abs(e.deltaY) >= Math.abs(e.deltaX)) {   // 滚动区里的滚轮：本地滚动，立即合成
    const k = S.h / wrap.getBoundingClientRect().height, px = e.deltaMode === 1 ? e.deltaY * 40 : e.deltaMode === 2 ? e.deltaY * SC.rect.h : e.deltaY
    SC.anim = false; SC.vel = 0; scrollBy(px * k); return
  }
  send({ Wheel: { page: 1, at: p, dx: e.deltaX / 100, dy: e.deltaY / 100 } })
}, { passive: false })

const KEYS: any = { Enter: 66, Backspace: 67, Tab: 61, ArrowUp: 19, ArrowDown: 20, ArrowLeft: 21, ArrowRight: 22, Delete: 112, Home: 122, End: 123, PageUp: 92, PageDown: 93, Space: 62 }
const ime = $('ime') as HTMLTextAreaElement
function togglePanel() { const p = $('panel'); p.style.display = p.style.display === 'block' ? 'none' : 'block'; renderPanel() }
$('bl').onclick = togglePanel; $('br').onclick = () => setMask((S.mask + 1) % 3)
$('toast').onclick = () => $('toast').style.display = 'none'
window.addEventListener('keydown', e => {
  if (e.altKey && e.key.toLowerCase() === 'l') { e.preventDefault(); return togglePanel() }
  if (e.altKey && e.key.toLowerCase() === 'r') { e.preventDefault(); return setMask((S.mask + 1) % 3) }
  if (!S.editable && !e.ctrlKey && !e.altKey && !e.metaKey) { if (e.key === 'l') return togglePanel(); if (e.key === 'r') return setMask((S.mask + 1) % 3) }
  if (e.key === 'Escape') { e.preventDefault(); return void send('Back') }
  if (!S.connected || !S.w) return
  if (e.ctrlKey && !e.altKey && /^[a-z]$/i.test(e.key)) {
    const k = e.key.toLowerCase(); if (k === 'v') return   // 在 paste 事件里处理
    if ('cxa'.includes(k)) { e.preventDefault(); send({ Key: { code: k.charCodeAt(0) - 97 + 29, down: true, meta: 0x1000 } }); send({ Key: { code: k.charCodeAt(0) - 97 + 29, down: false, meta: 0x1000 } }) }
    return
  }
  const code = KEYS[e.code] ?? KEYS[e.key]
  if (code !== undefined && S.editable) { e.preventDefault(); send({ Key: { code, down: true, meta: 0 } }); send({ Key: { code, down: false, meta: 0 } }) }
})
ime.addEventListener('input', () => { const t = ime.value; ime.value = ''; if (t && S.editable) send({ Text: { s: t } }) })
ime.addEventListener('paste', e => { e.preventDefault(); const t = e.clipboardData?.getData('text') || ''
  if (t) { send({ ClipSet: { s: t } }); send({ Key: { code: 50, down: true, meta: 0x1000 } }); send({ Key: { code: 50, down: false, meta: 0x1000 } }) } })
document.addEventListener('visibilitychange', () => { if (!document.hidden) scheduleRender() })

// ───────── l 面板 ─────────
const fmtB = (n: number) => n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' KB' : (n / 1048576).toFixed(2) + ' MB'
const pct = (a: number[], p: number) => { const s = [...a].sort((x, y) => x - y); return s.length ? s[Math.min(s.length - 1, Math.floor(s.length * p))] : 0 }
function renderPanel() {
  const p = $('panel'); if (p.style.display !== 'block') return
  const st = S.stats; const L: any = {}; if (st) for (const [k, v] of st.layers) L[k] = v
  const X: any = {}; if (st) for (const [k, v] of st.extra) X[k] = v
  const tot = (L.bg || 0) + (L.lit || 0) + (L.fg || 0) || 1
  const now = performance.now(); S.rxWin = S.rxWin.filter((x: any) => now - x[0] < 5000); const rate = S.rxWin.reduce((a: number, x: any) => a + x[1], 0) / 5
  const bar = (name: string, c: string) => `<div class="row"><span>${name}</span><span>${fmtB(L[name] || 0)}（${(100 * (L[name] || 0) / tot).toFixed(0)}%）</span></div><div class="bar"><i style="width:${100 * (L[name] || 0) / tot}%;background:${c}"></i></div>`
  const ctl = S.params.map((q: any) => `<div class="row"><span title="${q.key}">${q.label}</span><span><input type="range" data-k="${q.key}" min="${q.min}" max="${q.max}" step="${q.step}" value="${q.val}"> <b>${q.val}</b></span></div>`).join('')
  p.innerHTML = `<h4>三层（会话累计）</h4>${bar('bg', '#4c8')}${bar('lit', '#c4c')}${bar('fg', '#48c')}
    <div class="row"><span>省流分项</span><span>M2 起（滚动 / 页缓存 / 行引用）</span></div>
    <h4>链路</h4>
    <div class="row"><span>下行码率(5s)</span><span>${fmtB(rate)}/s</span></div>
    <div class="row"><span>累计下行 / 帧数</span><span>${fmtB(S.rxBytes)} / ${X.frames ?? 0}</span></div>
    <div class="row"><span>编码耗时(最近/累计)</span><span>${(X.enc_ms ?? 0).toFixed(1)} / ${(X.enc_ms_total ?? 0).toFixed(0)} ms</span></div>
    <div class="row"><span>未确认字节</span><span>${fmtB(X.inflight ?? 0)}</span></div>
    <div class="row"><span>RTT 中位/P95</span><span>${pct(S.rtt, .5).toFixed(0)} / ${pct(S.rtt, .95).toFixed(0)} ms</span></div>
    <div class="row"><span>校验失败</span><span>${S.verifyFail}</span></div>
    <div class="row"><span>显示缩放</span><span>${((S.scale || 0) * 100).toFixed(0)}%${S.scale && S.scale !== 1 ? '（非 1:1，文字会被重采样）' : ''}</span></div>
    <div><button id="pr">网络探针 P5</button> <span>${S.probe}</span></div>
    ${SC ? `<h4>滚动区</h4><div class="row"><span>视口 / 已知</span><span>${Math.round(SC.vy) - 1048576} / ${SC.known ? (SC.known[0] - 1048576) + '…' + (SC.known[1] - 1048576) + (SC.known[2] ? ' 顶' : '') + (SC.known[3] ? ' 底' : '') : '—'}</span></div>
      <div class="row"><span>区域</span><span>${SC.rect.x},${SC.rect.y} ${SC.rect.w}×${SC.rect.h}</span></div><button id="xl">导出长截屏 PNG</button>` : ''}
    <h4>参数</h4>${ctl}<h4>操作</h4><button id="rc">断开重连</button>`
  if ($('xl')) $('xl').onclick = async () => { const u = await exportLong(); if (!u) return toast('还没有内容'); const a = document.createElement('a'); a.href = u; a.download = `${S.pkg || 'page'}-long.png`; a.click() }
  p.querySelectorAll('input[type=range]').forEach((el: any) => el.onchange = () => { send({ Tune: { scope: 'Global', key: el.dataset.k, val: +el.value } }) })
  ;($('pr')).onclick = async () => { S.probe = '测量中…'; for (let i = 0; i < 40; i++) { send({ Ping: { t: Math.round(performance.now() * 1000) } }); await new Promise(r => setTimeout(r, 60)) }
    send({ Probe: { bytes: 4 << 20 } }) }
  ;($('rc')).onclick = () => { try { wt?.close() } catch {} }
}
setInterval(renderPanel, 1000)

connect()
