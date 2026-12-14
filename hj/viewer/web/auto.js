// 活镜 mm1 · e2e 自动脚本（只在 URL 带 ?auto= 时才按需加载）。
// 量"触摸 → 画面变化"的延迟，并把报告 POST 到 /report。

export const installAuto = (app) => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  // 下一帧到达（超时返回 null）
  app.nextFrame = (ms) =>
    new Promise((res) => {
      const to = setTimeout(() => res(null), ms);
      app.frameWaiters.push((t) => { clearTimeout(to); res(t); });
    });

  // 画面安静下来（连续 quiet 毫秒没有新帧）
  app.settle = async (quiet = 300, max = 4000) => {
    const t0 = performance.now();
    let last = app.rx.frames;
    for (;;) {
      await sleep(quiet);
      if (app.rx.frames === last || performance.now() - t0 > max) return;
      last = app.rx.frames;
    }
  };

  // 一步：记录这一段的延迟/帧数/字节
  app.step = async (name, act, wait = 2500) => {
    const f0 = app.rx.frames, b0 = app.rx.bytes, fid0 = app.x.hj_fid(), t0 = performance.now();
    const p = app.nextFrame(wait);
    await act();
    app.drain();
    const t1 = await p;
    await app.settle(250);
    return {
      name, lat_ms: t1 == null ? null : +(t1 - t0).toFixed(1), frames: app.rx.frames - f0,
      kbytes: +((app.rx.bytes - b0) / 1024).toFixed(1), total_ms: +(performance.now() - t0).toFixed(0),
      fid0, fid1: app.x.hj_fid(),
    };
  };

  app.tap = (x, y) => () => { app.x.hj_gesture(0, x, y, 0, 0, 0); app.x.hj_input_flush(); };
  app.scroll = (x, y, dy, ms) => () => { app.x.hj_gesture(2, x, y, 0, dy, ms); app.x.hj_input_flush(); };

  app.rawDrag = (x, y0, y1, n) => () => {
    const t = performance.now();
    app.touch(0, 0, x, y0, 1, t);
    for (let i = 1; i <= n; i++) app.touch(1, 0, x, y0 + (y1 - y0) * i / n, 1, t + i * 8);
    app.touch(2, 0, x, y1, 0, t + n * 8 + 8);
    app.x.hj_input_flush();
  };

  app.auto = async (kind) => {
    const steps = [];
    await app.settle(500, 6000);
    steps.push({ name: 'first-paint', frames: app.rx.frames, kbytes: +(app.rx.bytes / 1024).toFixed(1) });

    if (kind === 'back') {
      const back = () => { app.x.hj_gesture(3, 0, 0, 0, 0, 0); app.x.hj_input_flush(); };
      const rec = async (name, act, wait = 2500) => {
        const st = await app.step(name, act, wait);
        await sleep(900);
        st.depth = app.stack.depth;
        st.top = app.stack.top;
        steps.push(st);
      };
      await sleep(900);
      steps.push({ name: 'start', depth: app.stack.depth, top: app.stack.top, kbytes: 0 });
      await rec('push-1', app.tap(app.W * 0.5, app.H * 0.5));
      for (let i = 0; i < 6; i++) {
        await rec(`scroll-in-${i}`, app.scroll(app.W / 2, app.H * (i < 3 ? 0.7 : 0.4), app.H * (i < 3 ? -0.2 : 0.2), 250), 1500);
      }
      for (let i = 0; i < 2; i++) {
        if (app.stack.depth <= 1) {
          steps.push({ name: `back-${i + 1}`, skipped: '已在根页面', depth: app.stack.depth, kbytes: 0 });
          continue;
        }
        await rec(`back-${i + 1}`, back);
      }
    } else if (kind === 'wheel' || kind === 'canvas') {
      const wh = (dy) => { if (app.trace) app.trace.in.push([performance.now(), 9, dy]); app.x.hj_wheel(app.W / 2, app.H * 0.7, 0, dy, Math.round(performance.now()) >>> 0); app.x.hj_input_flush(); app.drain(); if (app.cli.predict) app.predStart(); };
      const burst = (dy) => async () => { for (let i = 0; i < 30; i++) { wh(dy); await sleep(16); } };
      if (kind === 'wheel') {
        for (let k = 0; k < 3; k++) steps.push(await app.step(`wheel-down-${k}`, async () => { for (let i = 0; i < 30; i++) { wh(-50); await sleep(16); } }, 3000));
        for (let k = 0; k < 2; k++) steps.push(await app.step(`wheel-up-${k}`, async () => { for (let i = 0; i < 30; i++) { wh(50); await sleep(16); } }, 3000));
      } else {
        const leg = (name, dy) => app.step(name, async () => { for (let k = 0; k < 4; k++) await burst(dy)(); await app.settle(900, 6000); }, 3000);
        for (const dy of [50, -50]) steps.push(await leg(`scroll-${dy}`, dy));
      }
    } else if (kind === 'fling') {
      const flick = (x, y0, y1, n = 8, dt = 8) => async () => {
        app.touch(0, 0, x, y0, 1, performance.now());
        app.x.hj_input_flush();
        app.drain();
        for (let i = 1; i <= n; i++) { await sleep(dt); app.touch(1, 0, x, y0 + (y1 - y0) * i / n, 1, performance.now()); app.x.hj_input_flush(); app.drain(); }
        app.touch(2, 0, x, y1, 0, performance.now());
        app.x.hj_input_flush();
        app.drain();
      };
      for (let i = 0; i < 3; i++) {
        for (const [nm, y0, y1] of [['up', 0.8, 0.45], ['down', 0.45, 0.8]]) {
          steps.push(await app.step(`fling-${nm}-${i}`, flick(app.W / 2, app.H * y0, app.H * y1), 5000));
        }
      }
    } else if (kind === 'edge') {
      // 到边回弹（P0 补测）：先用滚轮（-50，往顶部）连发把列表滚到顶，再在边缘继续向下拉 600 ms、停 300 ms、松手；?trace=1 时多留尾段看过冲 / 回弹期间的帧。分析见 bench/p0_scen.py
      const wh = (dy) => { if (app.trace) app.trace.in.push([performance.now(), 9, dy]); app.x.hj_wheel(app.W / 2, app.H * 0.7, 0, dy, Math.round(performance.now()) >>> 0); app.x.hj_input_flush(); app.drain(); };
      steps.push(await app.step('edge-reach', async () => { for (let k = 0; k < 10; k++) { for (let i = 0; i < 30; i++) { wh(-50); await sleep(16); } await sleep(150); } }, 3000));
      await app.settle(600, 4000);
      const x = app.W / 2, ya = app.H * 0.35, yb = app.H * 0.75;   // wheel -50 是往顶部滚 → 到顶后手指继续向下拉（同向过拉）
      const st = await app.step('edge-push', async () => {
        const st_t0 = performance.now();
        app.touch(0, 0, x, ya, 1, st_t0); app.x.hj_input_flush(); app.drain();
        for (let i = 1; i <= 75; i++) { await sleep(8); app.touch(1, 0, x, ya + (yb - ya) * i / 75, 1, performance.now()); app.x.hj_input_flush(); app.drain(); }
        await sleep(300);
        app.touch(2, 0, x, yb, 0, performance.now()); app.x.hj_input_flush(); app.drain();
      }, 3000);
      steps.push(st);
      if (app.trace) { st.up_t = performance.now(); await sleep(+(app.params.get('tail') || 2200)); }
    } else if (kind === 'drag3s') {
      // 持续拖动 3 s（触摸点沿三角波来回，每 8 ms 一个 move）：量拖动期间页面收到的帧率（doc/70-tasks N0.6 的 fps）
      const x = app.W / 2, ya = app.H * 0.75, yb = app.H * 0.35, T = 3000, per = 1500;
      let fr = 0, ms = 0;
      const st = await app.step('drag3s', async () => {
        const f0 = app.rx.frames, t0 = performance.now();
        app.touch(0, 0, x, ya, 1, t0); app.x.hj_input_flush(); app.drain();
        for (;;) {
          await sleep(8);
          const el = performance.now() - t0;
          if (el >= T) break;
          const ph = (el % per) / per, k = ph < 0.5 ? ph * 2 : 2 - ph * 2;
          app.touch(1, 0, x, ya + (yb - ya) * k, 1, performance.now()); app.x.hj_input_flush(); app.drain();
        }
        app.touch(2, 0, x, ya, 0, performance.now()); app.x.hj_input_flush(); app.drain();
        fr = app.rx.frames - f0; ms = performance.now() - t0;
      }, 3000);
      st.fps = +(fr * 1000 / ms).toFixed(1); st.drag_ms = Math.round(ms); st.drag_frames = fr;
      steps.push(st);
      // P0：?trace=1 时抬手后多留一段，让 1 s 后的 Exact 修复帧落进逐帧记录（?tail=毫秒，默认 2200）
      if (app.trace) { st.up_t = performance.now(); await sleep(+(app.params.get('tail') || 2200)); }
    } else if (kind === 'watch') {
      // 只看流：不注入输入，等 watch 毫秒（默认 8000）。用来测 B 端回放（REPLAY=…）时各 rndr 的浏览器端解码 / 上传
      await sleep(+(app.params.get('watch') || 8000));
      steps.push({ name: 'watch', kbytes: 0, frames: 0 });
    } else if (kind === 'keys') {
      // 键盘 / 文字 / 剪贴板：真的派发键盘事件、输入法提交、paste 事件，走 wasm → WS → 假 B 端（它把收到的注入打到 mock.log，viewer/test.sh 据此核对）
      const checks = (app._keyChecks = []);
      const check = (name, ok, detail = '') => checks.push({ name, ok: !!ok, detail: String(detail) });
      const kd = (init) => { const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }); window.dispatchEvent(e); return e; };
      const ku = (init) => window.dispatchEvent(new KeyboardEvent('keyup', { bubbles: true, cancelable: true, ...init }));
      const ime = document.getElementById('ime');
      let local = null;
      app.writeLocalClip = async (t) => { local = t; return true; };   // 无头浏览器没有剪贴板权限：截下要写进本机剪贴板的文字
      const toasts = [];
      const toast0 = app.toast.bind(app);
      app.toast = (t, ms) => { toasts.push(t); toast0(t, ms); };

      // 1) 特殊键：回车（按下 + 抬起）、Shift+方向键（带 meta）、按住退格重复
      let e = kd({ code: 'Enter', key: 'Enter' }); ku({ code: 'Enter', key: 'Enter' });
      check('Enter 被拦下（不让输入框换行）', e.defaultPrevented);
      kd({ code: 'ArrowLeft', key: 'ArrowLeft', shiftKey: true }); ku({ code: 'ArrowLeft', key: 'ArrowLeft', shiftKey: true });
      kd({ code: 'Backspace', key: 'Backspace' }); kd({ code: 'Backspace', key: 'Backspace', repeat: true }); ku({ code: 'Backspace', key: 'Backspace' });
      // 2) 可打印字符：输入框收到文字 → Text；输入法：组合期间不发，提交时发
      ime.value = 'ab'; ime.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: 'b' }));
      ime.value = 'ni'; ime.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertCompositionText', isComposing: true }));
      check('输入法组合期间没有发出文字', ime.value === 'ni');
      ime.value = '你好'; ime.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '你好' }));
      check('提交后输入框已清空', ime.value === '');
      // 3) Ctrl+A / Ctrl+C：Ctrl+C 之后自动向 B 要剪贴板并写回本机
      e = kd({ code: 'KeyA', key: 'a', ctrlKey: true });
      check('Ctrl+A 被转发（不触发浏览器全选）', e.defaultPrevented);
      e = kd({ code: 'KeyC', key: 'c', ctrlKey: true });
      check('Ctrl+C 被转发', e.defaultPrevented);
      await sleep(700);
      check('Ctrl+C 后本机剪贴板拿到 B 的选中文字', local === 'mock-selected-text 选中的文字', local);
      // 4) Ctrl+V 不拦（让浏览器出 paste 事件）；paste 事件 → 写 B 剪贴板 + Ctrl+V
      e = kd({ code: 'KeyV', key: 'v', ctrlKey: true });
      check('Ctrl+V 没被拦（浏览器要自己出 paste 事件）', !e.defaultPrevented);
      const dt = new DataTransfer(); dt.setData('text/plain', '来自A的剪贴板\nline2');
      window.dispatchEvent(new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: dt }));
      // 5) 面板按钮同样的通路：B→本机
      local = null; app.pullClip(); await sleep(400);
      check('B→本机：读回刚才粘贴的文字', local === '来自A的剪贴板\nline2', local);
      // 6) 其它 Ctrl 组合归浏览器（Ctrl+R 不能被吞）
      e = kd({ code: 'KeyR', key: 'r', ctrlKey: true });
      check('Ctrl+R 留给浏览器', !e.defaultPrevented);
      // 7) Alt+R 是面板热键（线框），不发给 B；单独的 r 现在是文字
      const w0 = app.wire; e = kd({ code: 'KeyR', key: 'r', altKey: true });
      check('Alt+R 切换线框、不发给 B', app.wire !== w0 && e.defaultPrevented);
      app.toggleWire();
      const dock = document.getElementById('dock');
      const altL = () => kd({ code: 'KeyL', key: 'l', altKey: true });
      check('默认隐藏图层面板', dock.hidden);
      e = altL();
      for (let i = 0; i < 40 && !app.layers.length; i++) await sleep(50);
      const stat = document.getElementById('dstat').textContent;
      check('Alt+L 显示图层统计', e.defaultPrevented && !dock.hidden && document.querySelector('#layers .ly'));
      check('帧率、协议、主机', stat.includes('fps') && stat.includes(app.transport) && stat.includes(location.host), stat);
      check('左下角只显示下行 KB/s', /^↓\d+KB\/s$/.test(document.getElementById('hud').textContent));
      check('Alt+L 面板 fps 后跟 kbit/s', /\d+ fps · \d+ kbit\/s/.test(stat), stat);
      altL();
      check('Alt+L 收起', dock.hidden);
      // 8) B 端守门：HOME（3）、音量（24）、电源（26）被拦，回 Fault → 页面提示
      toasts.length = 0;
      app.x.hj_key(3, 1, 0, 0); app.flushInput(); await sleep(300);
      check('B 拦下 HOME 键并回报', toasts.some((t) => t.includes('不在放行列表')), toasts.join(' | '));
      toasts.length = 0;
      app.x.hj_key(26, 1, 0, 0); app.x.hj_key(24, 1, 0, 0); app.flushInput(); await sleep(300);
      check('B 拦下电源 / 音量键并回报', toasts.some((t) => t.includes('不在放行列表')), toasts.join(' | '));
      // 9) 超长剪贴板在 A 端就拒绝，不发
      toasts.length = 0;
      check('超长剪贴板被页面拒绝', app.pushClip('x'.repeat(61000)) === false && toasts.some((t) => t.includes('太长')), toasts.join(' | '));
      await sleep(300);
      steps.push({ name: 'keys', kbytes: 0, checks: checks.length, failed: checks.filter((c) => !c.ok).length });
    } else if (kind === 'calc') {
      for (const r of [0.678, 0.755, 0.833, 0.911]) {
        for (const c of [0.32, 0.5, 0.67, 0.83]) steps.push(await app.step(`tap(${c},${r})`, app.tap(app.W * c, app.H * r)));
      }
    } else {
      for (let i = 0; i < 6; i++) steps.push(await app.step(`scroll-down-${i}`, app.scroll(app.W / 2, app.H * 0.7, -app.H * 0.3, 250), 3000));
      for (let i = 0; i < 6; i++) steps.push(await app.step(`scroll-up-${i}`, app.scroll(app.W / 2, app.H * 0.4, app.H * 0.3, 250), 3000));
      for (let i = 0; i < 3; i++) steps.push(await app.step(`drag-${i}`, app.rawDrag(app.W / 2, app.H * 0.75, app.H * 0.45, 20), 3000));
    }

    // r 键线框：A 端要能拿到这一帧执行过的操作矩形（层号 + 矩形）
    // 做法：打开 trace → 制造一点新画面（滚一下）→ 等一帧 → 读矩形数 → 关掉
    let wire = null;
    if (!app.trace) try {   // ?trace=1（cmp 基线）不做：它会在量完之后再滚出几帧
      app.x.hj_trace(1);
      await app.step('wire-probe', app.scroll(app.W / 2, app.H * 0.6, -app.H * 0.08, 120), 800);
      wire = { rects: Math.floor(app.x.hj_oprects_len() / 5) };
      app.x.hj_trace(0);
    } catch (e) { wire = { error: String(e) }; }

    app.showHud();
    const rep = {
      hud: document.getElementById('hud').textContent, stack: app.stack, kind, app: app.params.get('app'),
      w: app.W, h: app.H, steps, rx_frames: app.rx.frames, rx_kbytes: +(app.rx.bytes / 1024).toFixed(1),
      final_hash: [app.x.hj_fb_hash(1), app.x.hj_fb_hash(0)], ua: navigator.userAgent, wire, keys: app._keyChecks || null,
    };
    await new Promise((r) => document.getElementById('cv').toBlob((b) => fetch('/shot', { method: 'POST', body: b }).then(r, r), 'image/png'));
    // 换 App：下拉框要真的换会话（B 端的 pkg 跟着变），再换回来
    let appSwitch = null;
    try {
      const sel = document.getElementById('app');
      const fromApp = app.curApp;
      const other = Array.from(sel.options).map((o) => o.value).find((v) => v && v !== fromApp);
      if (other && app.params.get('trace') !== '1') {   // cmp 基线（?trace=1）：不换 App，免得新会话清掉 /stats 与 /frames
        // 轮询 B 的 pkg 直到换成目标（以前固定睡 1.8 s + 1.5 s，两趟白等 ≈ 3 s）
        const until = async (pkg, max = 4000) => {
          const t0 = performance.now();
          for (;;) {
            const st = await (await fetch('/stats')).json();
            if (st.pkg === pkg || performance.now() - t0 > max) return st;
            await sleep(60);
          }
        };
        sel.value = other;
        sel.dispatchEvent(new Event('change'));
        const st = await until(other);
        appSwitch = { from: fromApp, to: other, serverPkg: st.pkg };
        sel.value = fromApp;
        sel.dispatchEvent(new Event('change'));
        await until(fromApp);
        await app.settle(300, 3000);   // 回到原 App 的新会话要出几帧、B 要对完账，报告才有 0px 校验可看
      }
    } catch (e) { appSwitch = { error: String(e) }; }

    rep.appSwitch = appSwitch;
    rep.pred = app.predStats || null;
    rep.trace = app.trace ? { rx: app.trace.rx, pred: app.trace.pred, in: app.trace.in, raf: app.trace.raf, errs: app.trace.errs || [], origin_ms: performance.timeOrigin } : null;
    if (app.trace) {   // P0 / §4B：静止后画布像素 == 解码帧缓冲（显示层的预测 / 平滑不能留残影）
      try {
        const id = app.ctx.getImageData(0, 0, app.W, app.H).data, fb = new Uint8ClampedArray(app.x.memory.buffer, app.x.hj_fb_ptr(), app.W * app.H * 4);
        let bad = 0;
        for (let i = 0; i < fb.length; i += 4) if (id[i] !== fb[i] || id[i + 1] !== fb[i + 1] || id[i + 2] !== fb[i + 2]) bad++;
        rep.canvas_bad_px = bad;
      } catch (e) { rep.canvas_bad_px = -1; }
    }
    if (app.trace) rep.mem = { wasm_mb: +(app.x.memory.buffer.byteLength / 1048576).toFixed(1), js_heap_mb: performance.memory ? +(performance.memory.usedJSHeapSize / 1048576).toFixed(1) : null, smooth: app.cli.smooth ? [...Array(12).keys()].map((i) => app.x.hj_smooth_stat(i)).concat([app.smoothOffs || 0]) : null };   // P0：A 端内存（仅 ?trace=1）
    rep.transport = app.transport || '';
    await fetch('/report', { method: 'POST', body: JSON.stringify(rep) });
    document.title = 'DONE';
    console.log('REPORT ' + JSON.stringify(rep));
  };
};
