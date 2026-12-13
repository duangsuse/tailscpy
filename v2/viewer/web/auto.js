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
      const wh = (dy) => { app.x.hj_wheel(app.W / 2, app.H * 0.7, 0, dy, Math.round(performance.now()) >>> 0); app.x.hj_input_flush(); app.drain(); if (app.cli.predict) app.predStart(); };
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
    try {
      app.x.hj_trace(1);
      await app.step('wire-probe', app.scroll(app.W / 2, app.H * 0.6, -app.H * 0.08, 120), 800);
      wire = { rects: Math.floor(app.x.hj_oprects_len() / 5) };
      app.x.hj_trace(0);
    } catch (e) { wire = { error: String(e) }; }

    // 分应用参数：改一项 → 服务端的"该 App 的值"要跟着变，全局值不能被污染
    let tune = null;
    try {
      const pkg = app.curPkg();
      const before = await (await fetch(`/tune?app=${encodeURIComponent(pkg)}`)).json();
      const old = before.params.find((p) => p.key === 'zstd_level').val;
      const want = old === 1 ? 19 : 1;
      await app.tuneCall('zstd_level', want);
      await sleep(300);
      const after = await (await fetch(`/tune?app=${encodeURIComponent(pkg)}`)).json();
      const g = await (await fetch('/tune')).json();
      tune = {
        app: pkg, key: 'zstd_level', old, want,
        appVal: after.params.find((p) => p.key === 'zstd_level').val,
        globalVal: g.params.find((p) => p.key === 'zstd_level').val,
      };
      await app.tuneCall('zstd_level', old);   // 改回去，别留下副作用
    } catch (e) { tune = { error: String(e) }; }

    app.showHud();
    const rep = {
      hud: document.getElementById('hud').textContent, stack: app.stack, kind, app: app.params.get('app'),
      w: app.W, h: app.H, steps, rx_frames: app.rx.frames, rx_kbytes: +(app.rx.bytes / 1024).toFixed(1),
      final_hash: [app.x.hj_fb_hash(1), app.x.hj_fb_hash(0)], ua: navigator.userAgent, wire, tune, keys: app._keyChecks || null,
    };
    await new Promise((r) => document.getElementById('cv').toBlob((b) => fetch('/shot', { method: 'POST', body: b }).then(r, r), 'image/png'));
    // 长截图：A 端从自己的 tile 地图拼出内容空间（= tile 地图的内部状态），交给 e2e 比对
    try {
      if (app.x.hj_longshot()) {
        const lw = app.x.hj_shot_w(), lh = app.x.hj_shot_rows();
        const px = new Uint8ClampedArray(app.x.memory.buffer, app.x.hj_shot_ptr(), lw * lh * 4);
        // 视口部分（内容空间里 origin 起的 H 行）必须与实时帧缓冲逐像素相同 —— 这就是"长截图 = tile 地图"的验收
        // 注意：比对必须在**同一个 tick** 里做完（先抓帧缓冲，再 await 存 PNG），
        // 否则中间来一帧，实时画面就变了，比对会偶发地失败。
        const meta = JSON.parse(app.str(app.x.hj_shot_meta_ptr(), app.x.hj_shot_meta_len()));
        const voff = meta.origin - meta.lo;      // 视口第一行在长截图里的行号
        let diff = -1;
        if (voff >= 0 && voff + app.H <= lh) {
          const fb = new Uint8ClampedArray(app.x.memory.buffer, app.x.hj_fb_ptr(), app.W * app.H * 4);
          diff = 0;
          for (let y = 0; y < app.H; y++) {
            const o = (voff + y) * lw * 4;
            let row = 0;
            for (let i = 0; i < lw * 4; i++) if (px[o + i] !== fb[y * lw * 4 + i]) { row = 1; break; }
            diff += row;
          }
        }
        const lc = document.createElement('canvas'); lc.width = lw; lc.height = lh;
        lc.getContext('2d').putImageData(new ImageData(px, lw, lh), 0, 0);
        await new Promise((r) => lc.toBlob((b) => fetch('/shot-long', { method: 'POST', body: b }).then(r, r), 'image/png'));
        rep.longshot = { w: lw, rows: lh, viewport_off: voff, viewport_diff_rows: diff, meta: app.str(app.x.hj_shot_meta_ptr(), app.x.hj_shot_meta_len()) };
      }
    } catch (e) { rep.longshot_error = String(e); }
    // 同一时刻取一次 B 端的 tile 地图状态（换 App 之后 B 端就变了，所以要在这里取）
    try { rep.tilemapB = await (await fetch('/tilemap')).json(); } catch (e) { rep.tilemapB = { error: String(e) }; }

    // 换 App：下拉框要真的换会话（B 端的 pkg 跟着变），再换回来
    let appSwitch = null;
    try {
      const sel = document.getElementById('app');
      const fromApp = app.curApp;
      const other = Array.from(sel.options).map((o) => o.value).find((v) => v && v !== fromApp);
      if (other) {
        sel.value = other;
        sel.dispatchEvent(new Event('change'));
        await sleep(1800);
        const st = await (await fetch('/stats')).json();
        appSwitch = { from: fromApp, to: other, serverPkg: st.pkg };
        sel.value = fromApp;
        sel.dispatchEvent(new Event('change'));
        await sleep(1500);
      }
    } catch (e) { appSwitch = { error: String(e) }; }

    rep.appSwitch = appSwitch;
    rep.pred = app.predStats || null;
    rep.transport = app.transport || '';
    await fetch('/report', { method: 'POST', body: JSON.stringify(rep) });
    document.title = 'DONE';
    console.log('REPORT ' + JSON.stringify(rep));
  };
};
