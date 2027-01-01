// Test helpers for the start screen (start.test.html, shot.html). Synthetic data only.
// GLFakes.make(opts) builds a fake window.__TAURI__ and a fake window.GLViewer that record their calls.
// GLFakes.load(opts) loads ../index.html into a fresh iframe of a given size with those fakes installed
// BEFORE start.js runs (viewmath.js and viewer.js are left out), and resolves when start.js is ready.
//
// Updater stubs (task 2b.9), all optional make() options:
//   updateAvailable (false), updateVersion ("0.1.9"), updateSize (13.1)  -> what update_check answers
//   updateCheckReject: a code string (or any value) update_check rejects with
//   downloadReject: value update_download rejects with (default: it succeeds); an array gives one value per call (the last repeats)
//   downloadHold: true -> update_download stays pending until fake.st.finishDownload() / failDownload(value)
//   downloadMs: delay before update_download settles (default 0; ignored with downloadHold)
//   progress: array of {done, total} answers for update_progress, one per call (the last one repeats)
//   installOpened: true (default) | false | an array of them, one per call (the last repeats)
//   installReject: value update_install rejects with
//   manualPoll: true -> the page's 500 ms setInterval (the progress poll) never fires by itself; the test calls
//     await page.tick() to fire it, and fake.timers lists the intervals that are still running (so a stopped poll is visible)
(function () {
  "use strict";

  function make(opts) {
    opts = opts || {};
    const st = {
      recents: (opts.recents || []).map((r) => Object.assign({}, r)),
      isOpen: !!opts.isOpen,
      current: opts.current || null,
      exitCbs: [],
      listeners: {},
    };
    const calls = { invoke: [], open: [], resume: 0, listen: [], seq: [] }; // seq: every invoke ("cmd") and open ("open:kind") in the order made
    const timers = [];
    const seq = (v, i) => (Array.isArray(v) ? v[Math.min(i, v.length - 1)] : v);
    let progressN = 0, installN = 0, downloadN = 0;
    let finish = null, fail = null;
    st.finishDownload = () => { if (finish) finish({}); };
    st.failDownload = (v) => { if (fail) fail(v); };

    function invoke(cmd, args) {
      calls.invoke.push({ cmd: cmd, args: args });
      calls.seq.push(cmd);
      switch (cmd) {
        case "list_recents":
          if (opts.listReject) return Promise.reject(new Error("boom"));
          return Promise.resolve(st.recents.map((r) => Object.assign({}, r)));
        case "remove_recent":
          st.recents = st.recents.filter((r) => r.id !== args.id);
          return Promise.resolve(true);
        case "default_pdf_app":
          if (opts.defaultReject) return Promise.reject(new Error("nope"));
          return Promise.resolve({ is_default: opts.isDefault !== false });
        case "engine_info": {
          if (opts.engineInfoReject) return Promise.reject(new Error("engine_info refused for /storage/emulated/0/SENTINEL-name.pdf"));
          const info = { mupdf_version: "1.26.0", mupdf_version_ok: true, page_size: 4096, rss_mb: 123.456 };
          // app_version comes from the stub (opts.appVersion; null leaves the field out), never from the page.
          if (opts.appVersion !== null) info.app_version = opts.appVersion === undefined ? "0.0.0-stub" : opts.appVersion;
          return Promise.resolve(info);
        }
        case "move_to_back":
          return Promise.resolve(true);
        case "save_into_recover":
          // TL.18: start-up recovery of a "Save into the original" (saveinto.rs): "NOTHING" (default), "PUT_BACK", "LEFT_ALONE", "RETRY"
          // (opts.intoRecover); opts.intoRecoverReject rejects with that value.
          if (opts.intoRecoverReject !== undefined) return Promise.reject(opts.intoRecoverReject);
          return Promise.resolve(opts.intoRecover === undefined ? "NOTHING" : opts.intoRecover);
        case "save_recover":
          // TL.12: what start-up recovery answers: a message code ("LAST_SAVE_DID_NOT_FINISH") or null (opts.recover; opts.recoverReject)
          // recoverHold: true -> it stays pending until fake.st.finishRecover()
          if (opts.recoverHold) return new Promise((res) => { st.finishRecover = () => res(opts.recover === undefined ? null : opts.recover); });
          if (opts.recoverReject !== undefined) return Promise.reject(opts.recoverReject);
          return Promise.resolve(opts.recover === undefined ? null : opts.recover);
        case "update_check": {
          if (opts.updateCheckReject !== undefined) return Promise.reject(opts.updateCheckReject);
          if (!opts.updateAvailable) return Promise.resolve({ available: false });
          return Promise.resolve({
            available: true,
            version: opts.updateVersion === undefined ? "0.1.9" : opts.updateVersion,
            size_mb: opts.updateSize === undefined ? 13.1 : opts.updateSize,
          });
        }
        case "update_download":
          if (opts.downloadHold) return new Promise((res, rej) => { finish = res; fail = rej; });
          return new Promise((res, rej) => {
            const bad = opts.downloadReject === undefined ? undefined : seq(opts.downloadReject, downloadN++);
            setTimeout(() => (bad !== undefined ? rej(bad) : res({})), opts.downloadMs || 0);
          });
        case "update_progress": {
          const list = opts.progress || [{ done: 0, total: 0 }];
          return Promise.resolve(Object.assign({}, list[Math.min(progressN++, list.length - 1)]));
        }
        case "update_install": {
          if (opts.installReject !== undefined) return Promise.reject(opts.installReject);
          const o = seq(opts.installOpened === undefined ? true : opts.installOpened, installN++);
          return Promise.resolve({ opened: o });
        }
        default:
          return Promise.reject(new Error("unknown command"));
      }
    }

    const tauri = {
      core: { invoke: invoke },
      event: {
        listen: function (name, cb) {
          calls.listen.push(name);
          st.listeners[name] = cb;
          return Promise.resolve(function () {});
        },
      },
    };

    const viewer = {
      open: function (source, startPage) {
        calls.open.push({ source: source, startPage: startPage });
        calls.seq.push("open:" + source.kind);
        if (opts.open) return Promise.resolve(opts.open(source, startPage));
        if (source.kind === "incoming") return Promise.resolve({ error: "E_NONE" });
        return Promise.resolve({ pages: 12 });
      },
      resume: function () { calls.resume++; return true; },
      isOpen: function () { return st.isOpen; },
      current: function () { return st.current; },
      onExit: function (cb) { st.exitCbs.push(cb); },
      close: function () { return Promise.resolve(); },
    };

    return { tauri: tauri, viewer: opts.noViewer ? null : viewer, calls: calls, st: st, timers: timers, manualPoll: !!opts.manualPoll };
  }

  function sleep(ms) { return new Promise((r) => setTimeout(r, ms)); }

  let cachedHtml = null;
  function indexHtml() {
    if (cachedHtml === null) {
      const x = new XMLHttpRequest();
      x.open("GET", "../index.html", false);
      x.send();
      cachedHtml = x.responseText;
    }
    return cachedHtml;
  }

  // opts: make() options plus width, height, host (element to append the iframe to).
  async function load(opts) {
    const fake = make(opts);
    window.__F = fake;
    const iframe = document.createElement("iframe");
    iframe.style.cssText = "border:0;display:block;background:#888;width:" + (opts.width || 412) + "px;height:" + (opts.height || 800) + "px";
    (opts.host || document.body).appendChild(iframe);
    const base = new URL("../", location.href).href;
    const pollScript = !opts.manualPoll ? "" :
      "(function(){var F=parent.__F,si=window.setInterval,ci=window.clearInterval,n=0;" +
      "window.setInterval=function(f,ms){if(ms!==500)return si.apply(window,arguments);var id=\"m\"+(++n);F.timers.push({id:id,f:f,ms:ms});return id;};" +
      "window.clearInterval=function(id){for(var i=F.timers.length-1;i>=0;i--)if(F.timers[i].id===id)F.timers.splice(i,1);return ci.call(window,id);};})();";
    const fakeScript = "<script>window.__TAURI__=parent.__F.tauri;" + (opts.noViewer ? "" : "window.GLViewer=parent.__F.viewer;") + pollScript + "<\/script>";
    let html = indexHtml()
      .replace('<script src="viewmath.js"></script>', "")
      .replace('<script src="viewer.js"></script>', "")
      .replace("<head>", '<head><base href="' + base + '">' + fakeScript);
    const d = iframe.contentDocument;
    d.open();
    d.write(html);
    d.close();
    const w = iframe.contentWindow;
    for (let i = 0; i < 150 && !(w.GLStart && w.GLStart.ready); i++) await sleep(20);
    if (!(w.GLStart && w.GLStart.ready)) throw new Error("start.js did not load");
    await w.GLStart.ready;
    // A document written into an iframe has no history entry of its own to go back to, so a real
    // history.back() would replace the page. Fake the two calls: record pushes, and make back() fire
    // popstate for the previous entry, like the browser does.
    const stack = [{ test: 1 }];
    fake.history = stack;
    w.history.pushState = function (s) { stack.push(s); };
    w.history.back = function () {
      if (stack.length < 2) return;
      stack.pop();
      const st = stack[stack.length - 1];
      setTimeout(function () { w.dispatchEvent(new w.PopStateEvent("popstate", { state: st })); }, 0);
    };
    await sleep(20);
    return { iframe: iframe, win: w, doc: w.document, fake: fake };
  }

  // A synthetic drawing-like thumbnail (SVG data URL; the app sends small JPEGs).
  function thumb(hue) {
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="112" height="112" viewBox="0 0 112 112">' +
      '<rect width="112" height="112" fill="#fff"/>' +
      '<g stroke="hsl(' + hue + ',45%,35%)" stroke-width="2" fill="none">' +
      '<rect x="10" y="14" width="92" height="84"/><path d="M10 50h60M70 14v84M70 62h32M30 50v48"/>' +
      '<circle cx="86" cy="32" r="9"/></g></svg>';
    return "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg);
  }

  // Synthetic recents, newest first.
  function recents(n, now) {
    now = now === undefined ? Date.now() : now;
    const names = ["Sample drawing 01.pdf", "Sample drawing 02 Level 1 plan.pdf", "Sample drawing 03.pdf", "Sample drawing 04 Sections.pdf"];
    const out = [];
    for (let i = 0; i < n; i++) {
      out.push({
        id: "id" + (i + 1),
        name: i < names.length && n <= 4 ? names[i] : "Sample drawing " + (i < 9 ? "0" : "") + (i + 1) + ".pdf",
        pages: 5 + i,
        last_page: i % 4,
        opened: now - i * 3 * 3600 * 1000 - (i > 1 ? 86400000 : 0),
        thumb: i % 2 === 0 ? thumb((i * 53) % 360) : null,
      });
    }
    return out;
  }

  // An honest edit and layer fake for the viewer's tool mode (task TL.8): the adapter object
  //   edit(step) -> Promise<{rev}>, undo() / redo() -> Promise<{rev}>, layer(req) -> Promise<{rgba, w, h, rev} | null>
  // It keeps the edits (st.items: {name, page, data}), bumps rev once per step / undo / redo, and answers a
  // layer request with the content and the rev it has WHEN IT ANSWERS (like the engine), drawn into straight-alpha
  // RGBA. Options: editDelay, layerDelay (ms, default 0); editFail (true | array of booleans per call | function(n));
  // tint [r,g,b] 0..1 (layers use this colour instead of the annotation's own); layerNull (layers are skipped).
  // Test controls: holdLayers() makes layer answers wait until releaseLayers(); calls lists every call as a deep copy.
  // TL.9: edit takes add / change / delete ops (undo and redo are honest for each); annots(page) lists the page's
  // markups ({id, data}); seed([{page, data}]) puts in-file markups (ids {obj}) in; option annotsDelay (ms).
  function makeBackend(opts) {
    opts = opts || {};
    const st = {
      rev: 0, items: [], undo: [], redo: [], held: false, waiting: [], nextObj: 7,
      gcc: opts.scales === undefined || opts.scales === null ? null : (typeof opts.scales === "string" ? opts.scales : JSON.stringify(opts.scales)),
    };
    const calls = { edit: [], undo: 0, redo: 0, layer: [], annots: [], scales: 0, index: [], turns: [] };
    const clone = (v) => JSON.parse(JSON.stringify(v));
    const later = (ms, f) => new Promise((res, rej) => setTimeout(() => { try { res(f()); } catch (e) { rej(e); } }, ms || 0));
    const hex = (n) => { let s = ""; while (s.length < n) s += Math.floor(Math.random() * 16).toString(16); return s; };

    function edit(step) {
      calls.edit.push(clone(step));
      const n = calls.edit.length - 1;
      const f = opts.editFail;
      const fail = typeof f === "function" ? f(n) : Array.isArray(f) ? f[n] : f;
      return later(opts.editDelay, () => {
        if (fail || !step || !Array.isArray(step.ops) || !step.ops.length) throw { code: "EditFailed" };
        // A step is a group of ops, applied as one: each op leaves an undo and a redo closure; a bad op rolls the
        // earlier ones back. (Items: {name | obj, page, data}; an id is {name} for a markup of this session and
        // {obj} for one that was in the file.)
        const group = [];
        const rollback = () => { for (let i = group.length - 1; i >= 0; i--) group[i].undo(); };
        for (const op of step.ops) {
          try {
            if (op.op === "add") {
              if (!op.data) throw { code: "EditFailed" };
              const it = { name: op.name || "gl-" + hex(16), page: op.page, data: clone(op.data) };
              st.items.push(it);
              group.push({
                undo: () => { st.items.splice(st.items.indexOf(it), 1); },
                redo: () => { st.items.push(it); },
              });
            } else if (op.op === "change") {
              const it = find(op.id, op.page);
              if (!it || !op.data) throw { code: "EditFailed" };
              const before = it.data, after = clone(op.data);
              it.data = after;
              group.push({ undo: () => { it.data = before; }, redo: () => { it.data = after; } });
            } else if (op.op === "delete") {
              const it = find(op.id, op.page);
              if (!it) throw { code: "EditFailed" };
              const at = st.items.indexOf(it);
              st.items.splice(at, 1);
              group.push({
                undo: () => { st.items.splice(at, 0, it); },
                redo: () => { st.items.splice(st.items.indexOf(it), 1); },
              });
            } else if (op.op === "set_scales") {
              // TL.10: replaces only the `scales` member of the file's GCCData (the rest, viewports too, stays)
              let sc = null;
              try { sc = JSON.parse(op.json); } catch (_) { /* refused below */ }
              if (!sc || typeof sc !== "object" || Array.isArray(sc)) throw { code: "EditFailed" };
              const before = st.gcc;
              let root = {};
              try { root = before ? JSON.parse(before) : {}; } catch (_) { root = {}; }
              root.scales = sc;
              const after = JSON.stringify(root);
              st.gcc = after;
              group.push({ undo: () => { st.gcc = before; }, redo: () => { st.gcc = after; } });
            } else {
              throw { code: "EditFailed" };
            }
          } catch (e) { rollback(); throw e; }
        }
        st.undo.push(group);
        st.redo = [];
        st.rev++;
        return { rev: st.rev };
      });
    }
    function find(id, page) {
      if (!id) return null;
      return st.items.find((it) => it.page === page && (id.obj !== undefined ? it.obj === id.obj : it.name === id.name)) || null;
    }
    function undo() {
      calls.undo++;
      return later(opts.editDelay, () => {
        const g = st.undo.pop();
        if (!g) throw { code: "EditFailed" };
        for (let i = g.length - 1; i >= 0; i--) g[i].undo();
        st.redo.push(g);
        st.rev++;
        return { rev: st.rev };
      });
    }
    function redo() {
      calls.redo++;
      return later(opts.editDelay, () => {
        const g = st.redo.pop();
        if (!g) throw { code: "EditFailed" };
        for (const o of g) o.redo();
        st.undo.push(g);
        st.rev++;
        return { rev: st.rev };
      });
    }
    // annots(page) -> Promise<[{id, data}]>: the markups of a page (a copy), in paint order.
    function annots(page) {
      calls.annots.push(page);
      return later(opts.annotsDelay, () => st.items.filter((it) => it.page === page).map((it) => ({
        id: it.obj !== undefined ? { obj: it.obj } : { name: it.name }, data: clone(it.data),
      })));
    }
    // TL.11: annotIndex({page(page0, items), done({pages, failed}), cancelled(), failed(code)}) -> {stop()}: the comments list's
    // index, streamed page by page (pages with markups only, ascending) like the real adapter; items are
    // {id, kind, measure, text, rect}. Options: indexDelay (ms before each page), indexFail (the run fails at once).
    // calls.index lists the runs ({stopped, ended}); cancelIndex() is the engine stopping the running one (cancelled()).
    let indexLive = null;
    function annotIndex(h) {
      const run = { stopped: false, ended: false, h };
      calls.index.push(run);
      indexLive = run;
      const box = (d) => {
        if (Array.isArray(d.rect) && d.rect.length === 4 && d.rect.some((v) => v !== 0)) return d.rect.slice();
        const all = [].concat(d.points || [], ...(d.ink || []));
        if (!all.length) return [0, 0, 0, 0];
        const xs = all.map((p) => p[0]), ys = all.map((p) => p[1]);
        return [Math.min(...xs), Math.min(...ys), Math.max(...xs), Math.max(...ys)];
      };
      const pages = Array.from(new Set(st.items.map((it) => it.page))).sort((a, b) => a - b);
      let i = 0;
      const step = () => {
        if (run.stopped || run.ended) return;
        if (opts.indexFail) { run.ended = true; if (h.failed) h.failed("E_ENGINE"); return; }
        if (i >= pages.length) { run.ended = true; if (h.done) h.done({ pages: pages.length ? pages[pages.length - 1] + 1 : 0, failed: 0 }); return; }
        const page = pages[i++];
        h.page(page, st.items.filter((it) => it.page === page).map((it) => ({
          id: it.obj !== undefined ? { obj: it.obj } : { name: it.name }, kind: it.data.kind, measure: it.data.measure ? it.data.measure.kind : null,
          text: it.data.text || "", rect: box(it.data),
        })));
        setTimeout(step, opts.indexDelay || 0);
      };
      setTimeout(step, opts.indexDelay || 0);
      return { stop() { run.stopped = true; } };
    }
    function cancelIndex() {
      const r = indexLive;
      if (!r || r.stopped || r.ended) return;
      r.ended = true;
      if (r.h.cancelled) r.h.cancelled();
    }
    // TL.10: scales() -> Promise<string | null>: the file's whole GCCData JSON text (null: the file has none). Options:
    // scales (the GCCData as an object or text), scalesDelay (ms), scalesFail (true: the call is refused).
    function scales() {
      calls.scales++;
      return later(opts.scalesDelay, () => {
        if (opts.scalesFail) throw { code: "ScalesFailed" };
        return st.gcc;
      });
    }
    // TL.22: pageTurn(page) -> Promise<0|90|180|270>, the engine's PageInfo. Options: turns ({page: turn}; absent: 0),
    // turnsDelay (ms). Present only with the `turns` option (else the adapter has no pageTurn, as before TL.22).
    function pageTurn(page) {
      calls.turns.push(page);
      return later(opts.turnsDelay, () => (opts.turns && opts.turns[page]) || 0);
    }
    // Markups that were already in the file (ids {obj: N}): not undoable, no revision change.
    function seed(list) {
      for (const s of list) st.items.push({ obj: s.obj !== undefined ? s.obj : st.nextObj++, page: s.page, data: clone(s.data) });
    }
    // req: { page, zoom (device px per point), x0, y0 (device px of the area's top-left at that zoom), w, h, gen, rev }
    function render(req) {
      const c = new OffscreenCanvas(req.w, req.h);
      const g = c.getContext("2d");
      g.lineJoin = "round";
      g.lineCap = "round";
      const X = (p) => p[0] * req.zoom - req.x0, Y = (p) => p[1] * req.zoom - req.y0;
      for (const it of st.items) {
        if (it.page !== req.page) continue;
        const d = it.data, col = opts.tint || d.color;
        g.strokeStyle = "rgb(" + col.map((v) => Math.round(v * 255)).join(",") + ")";
        g.lineWidth = d.width * req.zoom;
        const path = (pts, close) => {
          g.beginPath();
          pts.forEach((p, i) => (i ? g.lineTo(X(p), Y(p)) : g.moveTo(X(p), Y(p))));
          if (close) g.closePath();
          g.stroke();
        };
        if (d.kind === "Ink") d.ink.forEach((s) => path(s, false));
        else if (d.kind === "Line" || d.kind === "PolyLine") path(d.points, false);
        else if (d.kind === "Polygon") path(d.points, true);
        else if (d.kind === "Square") path([[d.rect[0], d.rect[1]], [d.rect[2], d.rect[1]], [d.rect[2], d.rect[3]], [d.rect[0], d.rect[3]]], true);
      }
      return new Uint8ClampedArray(g.getImageData(0, 0, req.w, req.h).data);
    }
    function layer(req) {
      calls.layer.push(clone(req));
      const answer = () => (opts.layerNull ? null : { rgba: render(req), w: req.w, h: req.h, rev: st.rev });
      if (st.held) return new Promise((res) => st.waiting.push(() => res(answer())));
      return later(opts.layerDelay, answer);
    }
    return {
      edit, undo, redo, layer, annots, annotIndex, cancelIndex, scales, seed, calls, st,
      pageTurn: opts.turns ? pageTurn : undefined,
      get rev() { return st.rev; },
      holdLayers() { st.held = true; },
      releaseLayers() { st.held = false; const w = st.waiting; st.waiting = []; w.forEach((f) => f()); },
    };
  }

  // The app's save, share and restore commands (TL.12; src-tauri/src/savecopy.rs and markup.rs) as one fake that a stub
  // invoke() asks first: app.invoke(cmd, args) -> a promise, or undefined when the command is none of these.
  //   save_begin -> null | rejects {code}    save_copy -> {bytes, incremental, old_journal, new_journal} | rejects {code}
  //   publish_copy {oldJournal, newJournal} -> the recent id | rejects {code}    save_done {ok} -> true
  //   share_original -> null | rejects {code} (opts.shareOriginalFail): the open file itself
  //   share_copy -> null | rejects {code}    restored -> the unsaved steps the journal brought back (once, then 0)
  //   save_into (TL.17/18, src-tauri/src/saveinto.rs) -> one code: "SAVED" (default), a reason code of 3.6, "UNCHANGED",
  //     "PUT_BACK_FAILED" (opts.into) | rejects {code} (opts.intoFail)
  // Options (each a code string, or a function(n) of the call number from 0 returning a code or nothing):
  //   beginFail, copyFail, publishFail, doneFail, shareFail, intoFail; into (the answer, default "SAVED"); restoredSteps (default 0);
  //   journals [old, new] (default "11", "12").
  // Test controls: calls (every call as {cmd, args}), cmds() (their names), count(cmd), hold(cmd) -> {release()}: the next calls of
  // that command wait until released (like a slow phone).
  function makeSaveApp(opts) {
    opts = opts || {};
    const calls = [], held = {}, n = {};
    let steps = opts.restoredSteps | 0;
    const pick = (v, i) => (typeof v === "function" ? v(i) : v);
    const journals = opts.journals || ["11", "12"];
    const answers = {
      save_begin: () => null,
      save_copy: () => ({ bytes: 123456, incremental: true, old_journal: journals[0], new_journal: journals[1] }),
      publish_copy: () => "recent-copy",
      save_done: () => true,
      share_copy: () => null,
      share_original: () => null,
      restored: () => { const s = steps; steps = 0; return s; },
      save_into: () => { const v = pick(opts.into, n.save_into); return v === undefined || v === null ? "SAVED" : v; },
      save_end: () => true, // TL.21 (R2): the clean end of a save into the original
    };
    const failOf = { save_begin: opts.beginFail, save_copy: opts.copyFail, publish_copy: opts.publishFail, save_done: opts.doneFail, share_copy: opts.shareFail,
      share_original: opts.shareOriginalFail,
      save_into: opts.intoFail };
    function invoke(cmd, args) {
      if (!Object.prototype.hasOwnProperty.call(answers, cmd)) return undefined;
      calls.push({ cmd: cmd, args: args === undefined ? undefined : JSON.parse(JSON.stringify(args)) });
      const i = n[cmd] = (n[cmd] === undefined ? 0 : n[cmd] + 1);
      return (async () => {
        if (held[cmd]) await held[cmd].p;
        const code = pick(failOf[cmd], i);
        if (code) throw { code: code };
        return answers[cmd]();
      })();
    }
    return {
      invoke, calls,
      cmds: () => calls.map((c) => c.cmd),
      count: (cmd) => calls.filter((c) => c.cmd === cmd).length,
      hold(cmd) {
        let go;
        const p = new Promise((r) => { go = r; });
        held[cmd] = { p: p, release() { delete held[cmd]; go(); } };
        return held[cmd];
      },
      // TL.24: the journal will bring `n` steps back at the next open (what the engine's Restored event counts).
      setRestored(n) { steps = n | 0; },
    };
  }

  window.GLFakes = { make: make, load: load, sleep: sleep, recents: recents, thumb: thumb, makeBackend: makeBackend, makeSaveApp: makeSaveApp };
})();
