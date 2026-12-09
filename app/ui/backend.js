// The real tool backend (TL.6): the adapter tools.js and viewer.js expect (see GLViewer.setToolBackend and
// tests/fakes.js makeBackend), made of Tauri commands (src-tauri/src/markup.rs) and one fetch of the gl
// protocol's layer route (src-tauri/src/protocol.rs). Plain data both ways; no markup text is kept or logged here.
//
//   edit(step) / undo() / redo() -> Promise<{rev, page, relist}>   (rejects {code}: "EditFailed", "NotEditable", ...)
//   annots(page) -> Promise<[{id, data}]>
//   scales() -> Promise<string | null>       (the file's /GCCData text)
//   pageTurn(page) -> Promise<0 | 90 | 180 | 270>   (TL.22: the page's /Rotate, inherited, from the engine's PageInfo)
//   annotIndex({page(page0, items), done({pages, failed}), cancelled(), failed(code)}) -> {stop()}   (TL.11, the comments list:
//                  starts one engine index run; the rows stream in as items {id, kind, measure, text, rect}; a newer call,
//                  stop() or the run's end leaves the older handlers quiet; cancelled(): the engine stopped it)
//   layer({page, zoom, x0, y0, w, h, gen, rev}) -> Promise<{rgba, w, h, rev} | null>
//                  (null: the engine drew nothing, a 204: nothing was ever live on that page)
//
// Also, for the save flow and start-up (TL.7, TL.12), window.GLBackend:
//   saveCopy() -> Promise<{bytes, incremental, old_journal, new_journal}>, saveDone(ok), journalDrop(token),
//   restored() -> Promise<steps>, onSaveProgress(cb), onReload(cb), onRestored(cb) (cb gets {doc, ...}).
(function () {
  "use strict";
  const T = window.__TAURI__;
  const V = window.GLViewer;
  if (!T || !T.core || !V || typeof V.setToolBackend !== "function") return; // (the start-screen tests have no viewer)
  const invoke = T.core.invoke;

  const GL = (() => {
    try {
      const u = T.core.convertFileSrc("", "gl");
      return u.endsWith("/") ? u : u + "/";
    } catch (_) {
      return /^https?:$/.test(location.protocol) ? location.protocol + "//gl.localhost/" : "gl://localhost/";
    }
  })();

  // A rejection is always {code: "<name>"}: the host's own, or "E_ENGINE" when the call itself failed.
  const fail = (e) => ({ code: e && typeof e === "object" && typeof e.code === "string" ? e.code : "E_ENGINE" });
  const call = (cmd, args) => invoke(cmd, args).catch((e) => { throw fail(e); });

  const edited = (r) => {
    if (!r || !Number.isFinite(r.rev)) throw { code: "E_ENGINE" };
    return { rev: r.rev, page: Number.isFinite(r.page) ? r.page : -1, relist: !!r.relist };
  };

  let layerId = 0;
  const int = (v) => Math.round(Number(v));

  async function layer(req) {
    const q = "id=" + (++layerId) + "&page=" + int(req.page) + "&zoom=" + Number(req.zoom) + "&x0=" + int(req.x0) +
      "&y0=" + int(req.y0) + "&w=" + int(req.w) + "&h=" + int(req.h) + "&gen=" + int(req.gen) + "&rev=" + int(req.rev);
    let r;
    try { r = await fetch(GL + "layer?" + q, { cache: "no-store" }); } catch (_) { throw { code: "E_ENGINE" }; }
    if (r.status === 204) return null;
    if (!r.ok) {
      // 422: the engine refused it (X-Gl-Error is its numeric code); 400 / 503 / the rest: the call itself.
      throw { code: r.status === 422 ? "RenderFailed" : "E_ENGINE" };
    }
    const w = Number(r.headers.get("X-Gl-W")), h = Number(r.headers.get("X-Gl-H")), rev = Number(r.headers.get("X-Gl-Rev"));
    let buf;
    try { buf = await r.arrayBuffer(); } catch (_) { throw { code: "E_ENGINE" }; }
    if (!(w > 0) || !(h > 0) || !Number.isFinite(rev) || buf.byteLength !== w * h * 4) throw { code: "E_ENGINE" };
    return { rgba: new Uint8ClampedArray(buf), w, h, rev };
  }

  // TL.11: one index run at a time. The engine answers with events carrying the run's number; the page events
  // (gl-annot-index, gl-annot-index-done) and an engine cancel (gl-cancelled) reach the handlers of the live run only.
  let runSeq = 0, live = null; // live: { run, h }
  function annotIndex(h) {
    const mine = { run: ++runSeq, h };
    live = mine;
    const failed = (code) => { if (live === mine) { live = null; if (h.failed) h.failed(code); } };
    try {
      Promise.resolve(invoke("annot_index", { run: mine.run })).then((ok) => { if (ok === false) failed("E_ENGINE"); }, (e) => failed(fail(e).code));
    } catch (_) { failed("E_ENGINE"); }
    return { stop() { if (live === mine) live = null; } };
  }
  const forLive = (run, f) => { const m = live; if (m && m.run === run) f(m); };

  const adapter = {
    editable: true,
    edit: (step) => call("edit", { step }).then(edited),
    undo: () => call("undo").then(edited),
    redo: () => call("redo").then(edited),
    annots: (page) => call("annots", { page }).then((l) => (Array.isArray(l) ? l : [])),
    annotIndex,
    scales: () => call("doc_data").then((d) => (d && typeof d.gcc === "string" ? d.gcc : null)),
    pageTurn: (page) => call("page_info", { page }).then((r) => (r && Number.isFinite(r.rotate) ? r.rotate : 0)),
    layer,
  };

  const on = (name) => (cb) => {
    try { Promise.resolve(T.event.listen(name, (e) => cb(e.payload))).catch(() => {}); } catch (_) { /* no events */ }
  };

  on("gl-annot-index")((e) => {
    if (!e || !Number.isFinite(e.run) || !Number.isFinite(e.page)) return;
    forLive(e.run, (m) => { if (m.h.page) m.h.page(e.page, Array.isArray(e.items) ? e.items : []); });
  });
  on("gl-annot-index-done")((e) => {
    if (!e || !Number.isFinite(e.run)) return;
    forLive(e.run, (m) => { live = null; if (m.h.done) m.h.done({ pages: e.pages, failed: e.failed }); });
  });
  // Any engine cancel (another page asked for, an open) stops the index: the list starts it again.
  on("gl-cancelled")(() => {
    const m = live;
    if (m) { live = null; if (m.h.cancelled) m.h.cancelled(); }
  });

  window.GLBackend = {
    adapter,
    saveCopy: () => call("save_copy"),
    saveDone: (ok) => call("save_done", { ok: !!ok }),
    journalDrop: (token) => call("journal_drop", { token: String(token) }),
    restored: () => call("restored"),
    onSaveProgress: on("gl-save-progress"),
    onReload: on("gl-reload"),
    onRestored: on("gl-restored"),
  };

  V.setToolBackend(adapter);
})();
