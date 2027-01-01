// Greenline viewer: touch-first (tasks 2b.6, 2bf.5, 2bf.7). Open a PDF into a canvas; pinch to zoom
// (fit .. 400 %), drag to pan, swipe at fit to change page, double-tap to zoom in / back to fit, tap to
// show or hide the toolbar. View math and gesture rules live in viewmath.js (GLMath, tested on its own).
// Page direction (PD.3): the "pageDirection" pref picks the swipe axis, read each time the viewer is
// shown. "vertical" (default): swipe up = next page, down = previous. "sideways": left = next, right =
// previous. Zoomed in, a drag only pans and never changes page.
//
// Tool mode (TL.8, tools.js holds the state): the pencil turns it on. One finger draws or places a point (on
// lift, at the loupe's cross); a second finger within 150 ms cancels that and the two pan and pinch; swipe and
// double-tap are off. Shapes are drawn here until the engine's layer with their revision arrives. Back closes
// the sheet, then the open shape, then tool mode, then zoom, then the viewer.
//
// Pixels never go through IPC. Commands (open_picked, show_page, cancel, close_doc) and events
// (gl-progress, gl-image, gl-cancelled, gl-error, gl-direct, gl-memory) carry numbers and fixed codes
// only; images and tiles are fetched as raw RGBA over the async `gl` scheme (http://gl.localhost/ on
// Android): fetch -> arrayBuffer -> ImageData -> createImageBitmap -> drawImage.
// Response headers: X-Gl-W, X-Gl-H, X-Gl-Render-Ms (engine render), X-Gl-Wait-Ms (handler -> engine
// answer), X-Gl-Gen. Handoff = fetch total - wait (protocol + WebView transfer + bitmap).
//
// Tiles: nothing is requested while a finger is down. 150 ms after the view settles, the smallest engine
// level in {2, 4} (device px per point) that covers the screen is requested; until then whatever is
// cached (any level) is drawn scaled over the fit image. The view generation `gen` is bumped only when
// the view settles, so the engine skips tiles of views the user has already left.
//
// Confidentiality: this file never logs (no console calls) and never shows a path, URI or name.
"use strict";
(() => {
  const T = window.__TAURI__;
  const invoke = T.core.invoke;
  const $ = (id) => document.getElementById(id);
  const M = window.GLMath;
  const TL = window.GLTools;

  const TILE = M.TILE;
  const LEVELS = M.LEVELS;    // engine tile levels, device px per point (4 = 400 %)
  const FIT_WIDTH = 1600;     // engine FIT_WIDTH (the measured first-view configuration)
  const MAX_TILES = 32;       // raw tiles are up to 4 MiB each: hard cap, bitmap.close() on eviction
  // The engine renders one tile at a time, and on Android each pending gl:// request holds a WebView
  // request thread until it is answered (IPC to http://ipc.localhost, e.g. Cancel, needs one too).
  const MAX_INFLIGHT = 3;
  const OVERLAY_AFTER_MS = 500;
  const SETTLE_MS = 150;      // view still this long -> request tiles
  const CHROME_HIDE_MS = 3000;
  const TAP_WAIT_MS = 260;    // a single tap waits this long for a second one
  const FIT_LRU = 5;          // fit images of recently seen pages kept for instant swipe-back

  const GL = (() => {
    try {
      const u = T.core.convertFileSrc("", "gl");
      return u.endsWith("/") ? u : u + "/";
    } catch (_) {
      return /^https?:$/.test(location.protocol) ? location.protocol + "//gl.localhost/" : "gl://localhost/";
    }
  })();

  const canvas = $("canvas");
  const ctx = canvas.getContext("2d");
  const dprNow = () => window.devicePixelRatio || 1;

  const S = {
    doc: null,          // document serial from open_picked; events of other docs are dropped
    pages: 0,
    page: 0,
    openMs: 0,
    // Current page image: { bmp, rank, w, h, own }. rank 1 low-res, 1.5 a fit image remembered from an
    // earlier visit (replaced by the engine's fresh fit image), 2 fit. `own`: closed when replaced
    // (remembered fit images belong to the LRU instead).
    img: null,
    ptW: 0, ptH: 0,     // page size in points, from the engine (0 until the first image)
    view: { s: 1, ox: 0, oy: 0 }, // GLMath view: CSS px per point, page point at the top-left
    vw: 1, vh: 1,       // viewport, CSS px
    slide: 0,           // page-swipe offset along the page axis (see `axis`), CSS px (fit only)
    directPage: null,   // page the memory guard put in direct mode (gl-direct), until another page
    directReason: "",
    memNote: "",        // last gl-memory release, for the info panel
    gen: 0,             // view generation: bumped when the view settles or the page changes
    level: 0,           // tile level wanted for the settled view (0: the fit image is enough)
    waiting: false,     // show_page sent, no image yet
    showT0: 0,
    lastProgress: 0,    // performance.now() of the last gl-progress for this doc
    progressMs: 0,      // its elapsed_ms
    stopped: false,     // the user cancelled: no new tile requests until the view changes
    // Save, share, restore (TL.12)
    saving: false,      // a copy save is running: the tools are blocked
    reload: false,      // gl-reload: the file is being opened again at the same page: the tools are blocked until that has ended
    unsaved: false,     // markups that are not in a saved copy (steps made here, or brought back from the journal)
    locked: false,      // the file needed its password (PW.1): no picture of it is kept
    editable: true,     // false: the file forbids markups
    copySaved: false,   // the markups are in a copy saved in this session (Share sends it); else Share sends the open file
    workId: null,       // the Recents id of the copy that carries the work since the last save (null: the open file does)
    sizeMb: 0,          // the file's size, for the "about N MB is needed" sentence
    restoredShown: null, // the document serial whose "Unsaved markups restored" note has been dealt with
    stats: { first: null, tiles: 0, last: null, handoffs: [] },
  };

  // ---------------------------------------------------------------------------------------------
  // tile cache (LRU via Map insertion order) and in-flight fetches

  const cache = new Map();     // key -> ImageBitmap
  const inflight = new Map();  // key -> { ctrl, gen }
  const failed = new Set();    // keys the engine refused (not retried until the page is shown again)

  function cachePut(key, bmp) {
    const old = cache.get(key);
    if (old) { cache.delete(key); old.close(); }
    cache.set(key, bmp);
    while (cache.size > MAX_TILES) {
      const [k, b] = cache.entries().next().value;
      cache.delete(k);
      b.close();
    }
  }

  function cacheTouch(key) {
    const b = cache.get(key);
    if (b) { cache.delete(key); cache.set(key, b); }
    return b;
  }

  function cacheClear() {
    for (const b of cache.values()) b.close();
    cache.clear();
  }

  function abortAll() {
    for (const f of inflight.values()) f.ctrl.abort();
    inflight.clear();
  }

  const tileKey = (level, tx, ty) => S.doc + "/" + S.page + "/" + level + "/" + tx + "/" + ty;

  // Fit images of recently seen pages: page -> { bmp, rank: 1.5, w, h, own: false, ptW, ptH }.
  const fitLru = new Map();

  function lruPut(page, bmp, w, h) {
    const old = fitLru.get(page);
    if (old) { fitLru.delete(page); if (old.bmp !== bmp) old.bmp.close(); }
    fitLru.set(page, { bmp, rank: 1.5, w, h, own: false, ptW: S.ptW, ptH: S.ptH });
    while (fitLru.size > FIT_LRU) {
      const [p, e] = fitLru.entries().next().value;
      fitLru.delete(p);
      if (!(S.img && S.img.bmp === e.bmp)) e.bmp.close();
      else S.img.own = true; // still on screen: closed when it is replaced
    }
  }

  function lruClear() {
    for (const e of fitLru.values()) if (!(S.img && S.img.bmp === e.bmp)) e.bmp.close();
    fitLru.clear();
  }

  function setImg(img) {
    if (S.img && S.img.own && (!img || S.img.bmp !== img.bmp)) S.img.bmp.close();
    S.img = img;
  }

  // ---------------------------------------------------------------------------------------------
  // page direction (PD.3): the axis page swipes and slides run along

  let axis = "v"; // "v": pages are stacked up/down (pref "vertical", default); "h": left/right ("sideways")

  // Read the pref (a missing GLPrefs, or a throwing one, means vertical) and update the pill glyphs
  // (CSS turns the one chevron per button by data-glyph). Called each time the viewer is shown.
  function applyDirection() {
    let a = "v";
    try { if (window.GLPrefs && window.GLPrefs.get("pageDirection") === "sideways") a = "h"; } catch (_) { /* vertical */ }
    const changed = a !== axis;
    axis = a;
    $("v_prev").dataset.glyph = a === "v" ? "up" : "left";
    $("v_next").dataset.glyph = a === "v" ? "down" : "right";
    if (changed) { stopAnim(); S.slide = 0; }
  }

  // ---------------------------------------------------------------------------------------------
  // geometry

  function sizeCanvas() {
    const r = canvas.getBoundingClientRect();
    const dpr = dprNow();
    S.vw = Math.max(1, r.width);
    S.vh = Math.max(1, r.height);
    const w = Math.max(1, Math.round(r.width * dpr));
    const h = Math.max(1, Math.round(r.height * dpr));
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
      return true;
    }
    return false;
  }

  const hasPage = () => S.ptW > 0 && S.ptH > 0;
  const fitS = () => (hasPage() ? M.fitScale(S.ptW, S.ptH, S.vw, S.vh) : 1);
  const maxS = () => Math.max(fitS(), M.maxScale(dprNow()));
  const zoomed = () => hasPage() && M.isZoomed(S.view.s, fitS());
  const limits = () => ({ ptW: S.ptW, ptH: S.ptH, viewW: S.vw, viewH: S.vh, fit: fitS(), max: maxS() });
  const clampV = (v) => M.clampOffset({ s: M.clampScale(v.s, fitS(), maxS()), ox: v.ox, oy: v.oy }, S.ptW, S.ptH, S.vw, S.vh);
  const fitView = () => clampV({ s: fitS(), ox: 0, oy: 0 });
  // Device px per point of the current page image (the fit image is FIT_WIDTH wide).
  const imgPxPerPt = () => (S.img && hasPage() ? S.img.w / S.ptW : 0);

  // ---------------------------------------------------------------------------------------------
  // tool mode (task TL.8). tools.js holds the state; this file feeds it the first finger, draws what it
  // holds (the shape being drawn, or waiting for the engine's layer; the loupe) and shows the bar and
  // sheets. The backend (edit / undo / redo / layer) is an adapter set by GLViewer.setToolBackend.

  let toolBackend = null;
  const toolDoneHandlers = [];

  const tm = TL.create({
    geom: {
      // Tools are off until the sheet's fit image (or the one remembered from an earlier visit) is on screen.
      // (a running save or a reopen after gl-reload blocks them too)
      ready: () => S.doc !== null && !$("viewer").hidden && hasPage() && !!S.img && S.img.rank >= 1.5 && !S.saving && !S.reload,
      page: () => S.page,
      scale: () => S.view.s,
      size: () => [S.ptW, S.ptH],
      toPage: (x, y) => [S.view.ox + x / S.view.s, S.view.oy + y / S.view.s],
      pages: () => S.pages, // (Measure: a scale for All sheets looks at every sheet's measurements)
      goTo: (page, rect) => gotoMarkup(page, rect), // (Comments list: show the page, centre the markup)
    },
    backend: () => toolBackend,
    viewW: () => S.vw,
    viewH: () => S.vh,
  });

  // The engine's layer of live markups: a see-through image of the visible area, asked for at the revision of
  // the last edit. { bmp, doc, page, zoom, x0, y0, w, h, rev } (zoom: device px per point, x0 / y0 device px).
  let layer = null;
  let layerSeq = 0;

  function dropLayer() {
    layerSeq++; // an answer still on its way is not wanted any more
    if (layer) { layer.bmp.close(); layer = null; }
  }

  async function requestLayer() {
    const be = toolBackend;
    if (!be || !be.layer || S.doc === null || !S.img || !hasPage() || tm.liveRev() === 0) return;
    const v = S.view, zoom = v.s * dprNow();
    const px0 = Math.max(0, v.ox), py0 = Math.max(0, v.oy);
    const px1 = Math.min(S.ptW, v.ox + S.vw / v.s), py1 = Math.min(S.ptH, v.oy + S.vh / v.s);
    if (px1 <= px0 || py1 <= py0) return;
    const x0 = Math.floor(px0 * zoom), y0 = Math.floor(py0 * zoom);
    const seq = ++layerSeq, doc = S.doc, page = S.page;
    const req = { page, zoom, x0, y0, w: Math.ceil(px1 * zoom) - x0, h: Math.ceil(py1 * zoom) - y0, gen: seq, rev: tm.liveRev() };
    let r = null;
    try { r = await be.layer(req); } catch (_) { return; }
    // null: the engine drew nothing for this request (the real adapter's 204: nothing live on the page). The old layer
    // goes too, unless a newer request or another page has already taken over (TL.6, OPEN-QUESTIONS TL9-1).
    if (r === null && seq === layerSeq && doc === S.doc && page === S.page && layer) { layer.bmp.close(); layer = null; redraw(); return; }
    if (!r || !r.rgba || !(r.w > 0) || !(r.h > 0) || seq !== layerSeq || doc !== S.doc || page !== S.page) return;
    let bmp = null;
    try {
      const px = r.rgba instanceof Uint8ClampedArray ? r.rgba : new Uint8ClampedArray(r.rgba);
      bmp = await createImageBitmap(new ImageData(px, r.w, r.h));
      if (seq !== layerSeq || doc !== S.doc || page !== S.page) return;
      if (layer) layer.bmp.close();
      layer = { bmp, doc, page, zoom, x0, y0, w: r.w, h: r.h, rev: r.rev };
      bmp = null;
      tm.layerArrived(page, r.rev); // the shapes this layer contains are not drawn by us any more
      redraw();
    } catch (_) {
      // the shapes stay drawn by us until a layer arrives
    } finally {
      if (bmp) bmp.close();
    }
  }

  // A cloud: a closed outline of scallops, bulging outward (the engine draws its own; this is the stand-in).
  function cloudPath(pts, w) {
    let area = 0;
    for (let i = 0; i < pts.length; i++) { const j = (i + 1) % pts.length; area += pts[i][0] * pts[j][1] - pts[j][0] * pts[i][1]; }
    const sgn = area >= 0 ? 1 : -1, bump = Math.max(w * 5, 1e-6);
    ctx.beginPath();
    ctx.moveTo(pts[0][0], pts[0][1]);
    for (let i = 0; i < pts.length; i++) {
      const p = pts[i], q = pts[(i + 1) % pts.length], dx = q[0] - p[0], dy = q[1] - p[1], len = Math.hypot(dx, dy);
      if (len < 1e-9) continue;
      const k = Math.max(1, Math.round(len / bump)), nx = dy / len * sgn, ny = -dx / len * sgn, sl = len / k;
      for (let s = 0; s < k; s++) {
        const a = [p[0] + dx * s / k, p[1] + dy * s / k], b = [p[0] + dx * (s + 1) / k, p[1] + dy * (s + 1) / k];
        ctx.quadraticCurveTo((a[0] + b[0]) / 2 + nx * sl * 0.7, (a[1] + b[1]) / 2 + ny * sl * 0.7, b[0], b[1]);
      }
    }
    ctx.closePath();
    ctx.stroke();
  }

  // A text box: the text wrapped inside its rect (page points; the engine draws its own).
  function drawText(d, col) {
    const r = d.rect, fs = d.font_size || 12;
    if (!r || !d.text) return;
    ctx.save();
    ctx.font = fs + "px sans-serif";
    ctx.textBaseline = "top";
    ctx.fillStyle = col;
    const maxW = Math.max(1, r[2] - r[0] - 4);
    let y = r[1] + 2;
    for (const para of String(d.text).split("\n")) {
      let line = "";
      for (const word of para.split(" ")) {
        const t = line ? line + " " + word : word;
        if (line && ctx.measureText(t).width > maxW) { ctx.fillText(line, r[0] + 2, y); y += fs * 1.25; line = word; } else line = t;
      }
      ctx.fillText(line, r[0] + 2, y);
      y += fs * 1.25;
    }
    ctx.restore();
  }

  // A note: the 20 x 20 pt icon.
  function drawNote(d, col) {
    const r = d.rect;
    if (!r) return;
    const w = r[2] - r[0], h = r[3] - r[1];
    ctx.save();
    ctx.fillStyle = "#ffe082";
    ctx.strokeStyle = col;
    ctx.lineWidth = Math.max(w / 14, 0.1);
    ctx.fillRect(r[0], r[1], w, h);
    ctx.strokeRect(r[0], r[1], w, h);
    ctx.beginPath();
    for (const f of [0.32, 0.5, 0.68]) { ctx.moveTo(r[0] + w * 0.2, r[1] + h * f); ctx.lineTo(r[0] + w * 0.8, r[1] + h * f); }
    ctx.stroke();
    ctx.restore();
  }

  // One annotation (tools.js data) with page points mapped by the current transform. Line width is in points.
  function drawShape(d) {
    const col = "rgb(" + d.color.map((c) => Math.round(c * 255)).join(",") + ")";
    ctx.strokeStyle = col;
    ctx.fillStyle = col;
    ctx.lineWidth = d.width;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    const dot = (p) => { ctx.beginPath(); ctx.arc(p[0], p[1], d.width * 1.5, 0, 2 * Math.PI); ctx.fill(); };
    const path = (pts, close) => {
      ctx.beginPath();
      for (let i = 0; i < pts.length; i++) { if (i) ctx.lineTo(pts[i][0], pts[i][1]); else ctx.moveTo(pts[i][0], pts[i][1]); }
      if (close) ctx.closePath();
      ctx.stroke();
    };
    if (d.kind === "Ink") {
      for (const s of d.ink) { if (s.length > 1) path(s, false); else if (s.length) dot(s[0]); }
    } else if (d.kind === "Square") {
      const r = d.rect;
      if (r[2] - r[0] < 1e-6 && r[3] - r[1] < 1e-6) dot([r[0], r[1]]);
      else path([[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]], true);
    } else if (d.kind === "FreeText") {
      drawText(d, col);
    } else if (d.kind === "Text") {
      drawNote(d, col);
    } else if (d.points.length === 1) {
      dot(d.points[0]);
    } else if (d.points.length > 1) {
      if (d.cloud && d.points.length > 2) cloudPath(d.points, d.width);
      else path(d.points, d.kind === "Polygon");
      const head = (a, b) => { // an open arrow head at b, pointing away from a
        const ang = Math.atan2(b[1] - a[1], b[0] - a[0]), len = d.width * 5;
        ctx.beginPath();
        ctx.moveTo(b[0] - len * Math.cos(ang - 0.5), b[1] - len * Math.sin(ang - 0.5));
        ctx.lineTo(b[0], b[1]);
        ctx.lineTo(b[0] - len * Math.cos(ang + 0.5), b[1] - len * Math.sin(ang + 0.5));
        ctx.stroke();
      };
      if (d.arrow) head(d.points[d.points.length - 2], d.points[d.points.length - 1]);
      if (d.arrow_start) head(d.points[1], d.points[0]); // (a measured length has both)
      if (d.measure && d.text) drawMeasureLabel(d, col);
    }
  }

  // A measurement's number (the engine draws its own, in Helvetica-Bold, at the middle of a line or the centroid of an
  // area): in the markup's colour with a white edge so it reads on any drawing. d.font_size is in page points.
  function drawMeasureLabel(d, col) {
    const pts = d.points, fs = d.font_size || 12;
    let cx, cy;
    if (d.kind === "Line" && pts.length >= 2) {
      cx = (pts[0][0] + pts[pts.length - 1][0]) / 2; cy = (pts[0][1] + pts[pts.length - 1][1]) / 2;
    } else {
      let a = 0, sx = 0, sy = 0, mx = 0, my = 0;
      for (let i = 0; i < pts.length; i++) {
        const p = pts[i], q = pts[(i + 1) % pts.length], c = p[0] * q[1] - q[0] * p[1];
        a += c; sx += (p[0] + q[0]) * c; sy += (p[1] + q[1]) * c; mx += p[0]; my += p[1];
      }
      if (d.kind === "Polygon" && Math.abs(a) > 1e-9) { cx = sx / (3 * a); cy = sy / (3 * a); } else { cx = mx / pts.length; cy = my / pts.length; }
    }
    ctx.save();
    ctx.font = "bold " + fs + "px Helvetica, Arial, sans-serif";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.lineJoin = "round";
    ctx.lineWidth = fs / 5;
    ctx.strokeStyle = "rgba(255,255,255,0.9)";
    ctx.strokeText(d.text, cx, cy);
    ctx.fillStyle = col;
    ctx.fillText(d.text, cx, cy);
    ctx.restore();
  }

  // The engine's layer, then the shapes waiting for it, then the shape being drawn: all in page points.
  function drawMarks() {
    const v = S.view, k = v.s * dprNow();
    ctx.setTransform(k, 0, 0, k, -v.ox * k, -v.oy * k);
    ctx.imageSmoothingEnabled = true;
    if (layer && layer.doc === S.doc && layer.page === S.page) {
      ctx.drawImage(layer.bmp, layer.x0 / layer.zoom, layer.y0 / layer.zoom, layer.w / layer.zoom, layer.h / layer.zoom);
    }
    for (const e of tm.pending()) if (e.page === S.page) drawShape(e.shape);
    const pv = tm.preview();
    if (pv) drawShape(pv);
    drawSelection();
  }

  // The selected markup's move handle (at least 48 px, in screen space) and the spot of a text box being typed.
  function drawSelection() {
    const sel = tm.selection(), s = tm.snapshot(), v = S.view, dpr = dprNow();
    if (!sel && !s.text) return;
    ctx.save();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    if (sel) {
      const h = sel.handles[0];
      ctx.fillStyle = "rgba(30,136,229,0.14)";
      ctx.fillRect(h.x, h.y, h.w, h.h);
      ctx.strokeStyle = "#1e88e5";
      ctx.lineWidth = 2;
      ctx.setLineDash([6, 4]);
      ctx.strokeRect(h.x, h.y, h.w, h.h);
    }
    if (s.text && s.text.page === S.page) {
      const x = (s.text.pt[0] - v.ox) * v.s, y = (s.text.pt[1] - v.oy) * v.s;
      ctx.strokeStyle = "#1e88e5";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(x - 10, y); ctx.lineTo(x + 10, y);
      ctx.moveTo(x, y - 10); ctx.lineTo(x, y + 10);
      ctx.stroke();
    }
    ctx.restore();
  }

  // The loupe: 3x of what is under the cross (the canvas as drawn so far, shapes included), with a ring and
  // a cross hair. Its place comes from tools.js (loupePos); drawn in screen space.
  function drawLoupe() {
    const L = tm.loupe();
    if (!L) return;
    const v = S.view, dpr = dprNow(), half = L.pos.size / 2;
    const sx = (L.cross[0] - v.ox) * v.s, sy = (L.cross[1] - v.oy) * v.s;
    const src = half / TL.LOUPE.zoom;
    ctx.save();
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.beginPath();
    ctx.arc(L.pos.cx * dpr, L.pos.cy * dpr, half * dpr, 0, 2 * Math.PI);
    ctx.clip();
    ctx.fillStyle = "#3a3a3a";
    ctx.fillRect((L.pos.cx - half) * dpr, (L.pos.cy - half) * dpr, L.pos.size * dpr, L.pos.size * dpr);
    ctx.imageSmoothingEnabled = false;
    ctx.drawImage(canvas, (sx - src) * dpr, (sy - src) * dpr, 2 * src * dpr, 2 * src * dpr,
      (L.pos.cx - half) * dpr, (L.pos.cy - half) * dpr, L.pos.size * dpr, L.pos.size * dpr);
    ctx.restore();
    ctx.save();
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.lineWidth = 3 * dpr;
    ctx.strokeStyle = "#ffffff";
    ctx.beginPath();
    ctx.arc(L.pos.cx * dpr, L.pos.cy * dpr, (half - 1.5) * dpr, 0, 2 * Math.PI);
    ctx.stroke();
    ctx.lineWidth = 1.5 * dpr;
    ctx.strokeStyle = "#ff1744";
    ctx.beginPath();
    ctx.moveTo((L.pos.cx - 12) * dpr, L.pos.cy * dpr); ctx.lineTo((L.pos.cx + 12) * dpr, L.pos.cy * dpr);
    ctx.moveTo(L.pos.cx * dpr, (L.pos.cy - 12) * dpr); ctx.lineTo(L.pos.cx * dpr, (L.pos.cy + 12) * dpr);
    ctx.stroke();
    ctx.restore();
  }

  // The bar, sheets and buttons follow the state (the machine says "change" after everything it does).
  const cssRgb = (c) => "rgb(" + c.map((v) => Math.round(v * 255)).join(",") + ")";
  let textShown = false;
  function renderTools() {
    const s = tm.snapshot(), view = $("viewer");
    const wasTool = view.classList.contains("tool");
    view.classList.toggle("tool", s.on);
    view.classList.toggle("drawing", s.on && s.drawing);
    if (s.on !== wasTool) showChrome(!s.on); // tool mode shows only its own bar
    $("tbar").hidden = !s.on;
    const showText = !!(s.on && s.text);
    const showCalib = !!(s.on && s.calib);
    $("tsheet").hidden = !(s.on && (s.sheet || s.text || s.calib));
    $("tsheet").classList.toggle("typing", showText || showCalib);
    $("tpick").hidden = s.sheet !== "tool";
    $("tswatch").hidden = s.sheet !== "swatch";
    $("tmeasure").hidden = s.sheet !== "measure";
    $("tscale").hidden = s.sheet !== "scale";
    $("tcomments").hidden = s.sheet !== "comments";
    $("tcalib").hidden = !showCalib;
    $("ttext").hidden = !showText;
    renderMeasure(s, showCalib);
    renderComments(s);
    if (showText) {
      if (!textShown) { $("t_text").value = ""; $("t_text_title").textContent = s.text.tool === "note" ? "Note" : "Text box"; }
      $("t_text_err").textContent = s.text.error;
      $("t_text_err").hidden = !s.text.error;
      $("t_text_ok").disabled = !s.text.ok;
    }
    if (showText !== textShown) {
      textShown = showText;
      if (showText) $("t_text").focus(); else { $("t_text").value = ""; $("t_text").blur(); }
    }
    const d = TL.TOOLS[s.tool];
    $("t_tool").textContent = d.label;
    $("t_tool").setAttribute("aria-label", "Tool: " + d.label);
    $("t_swatch_dot").style.background = cssRgb(s.color);
    $("t_undo").disabled = !s.canUndo;
    const cb = $("t_ctx");
    const ctxLabel = s.canFinish ? "Finish" : (s.selected ? "Delete" : (s.canRedo && !s.draft ? "Redo" : ""));
    cb.textContent = ctxLabel;
    cb.style.visibility = ctxLabel ? "visible" : "hidden"; // an empty slot keeps the bar from jumping
    for (const b of $("tgrid").children) b.setAttribute("aria-pressed", String(b.dataset.tool === s.tool));
    for (const b of $("tmgrid").children) b.setAttribute("aria-pressed", String(b.dataset.tool === s.tool));
    for (const b of $("tcolors").children) b.setAttribute("aria-pressed", String(TL.COLORS[+b.dataset.color].rgb.join() === s.color.join()));
    $("t_lock").setAttribute("aria-pressed", String(s.lock));
    const canEdit = !!toolBackend && toolBackend.editable !== false && S.editable !== false;
    $("v_tool").hidden = !canEdit;
    $("v_tool").disabled = !(canEdit && s.ready);
    $("v_tool").classList.toggle("dirty", S.unsaved);
    $("v_save").hidden = !S.unsaved;
    $("v_share").hidden = S.doc === null;
    $("v_save").disabled = $("v_share").disabled = S.saving || S.reload;
  }

  // Comments list (TL.11): the rows are built once per list and added to as pages arrive (kind, text, page: three cells).
  let shownRows = 0, shownList = null;
  function renderComments(s) {
    const c = s.sheet === "comments" ? tm.comments() : null, box = $("tlist");
    if (!c) {
      if (shownList !== null) { box.textContent = ""; shownRows = 0; shownList = null; }
      $("t_list_status").hidden = true;
      return;
    }
    if (shownList !== c.rows) { box.textContent = ""; shownRows = 0; shownList = c.rows; }
    for (; shownRows < c.rows.length; shownRows++) {
      const r = c.rows[shownRows], b = document.createElement("button");
      b.type = "button";
      b.dataset.i = String(shownRows);
      for (const [cls, txt] of [["ck", r.kind], ["ct", r.text], ["cp", "Page " + r.page]]) {
        const sp = document.createElement("span");
        sp.className = cls;
        sp.textContent = txt;
        b.appendChild(sp);
      }
      box.appendChild(b);
    }
    const msg = c.rows.length ? "" : c.failed ? "Couldn't list the comments" : c.loading ? "Loading..." : "No comments or measurements yet";
    $("t_list_status").textContent = msg;
    $("t_list_status").hidden = !msg;
  }
  // Measure (TL.10): the Set scale chip, the scale list's marks, the length sheet of a calibration.
  let calibShown = false;
  const READ_AS = { mm: "mm", cm: "cm", m: "m", feet: "feet" };
  function renderMeasure(s, showCalib) {
    const chip = $("t_chip");
    chip.hidden = !(s.on && s.measure && !s.sheet && !s.text && !s.calib);
    chip.textContent = s.scale.has ? "Scale " + s.scale.text : "Set scale";
    chip.setAttribute("aria-label", s.scale.has ? "Scale " + s.scale.text + ". Change it" : "Set scale");
    for (const b of document.querySelectorAll("#tsheet [data-where]")) b.setAttribute("aria-pressed", String(b.dataset.where === s.scaleWhere));
    for (const b of document.querySelectorAll("#tsheet [data-scale]")) b.setAttribute("aria-pressed", String(s.scale.has && MGS[+b.dataset.scale].label === s.scale.label));
    if (showCalib) {
      const c = s.calib;
      $("t_cal_title").textContent = "Calibrate: the line is " + c.paperMm.toFixed(1) + " mm on paper";
      $("t_cal_ok").disabled = !c.ok;
      const read = c.ok ? c.read : "";
      $("t_cal_read").hidden = !c.ok;
      if (c.ok) {
        const num = String(c.value).replace(/\s*(mm|cm|m)$/i, "");
        $("t_cal_read").textContent = (read ? "Read as " + num + " " + (READ_AS[read] || read) + ". " : "") + c.label;
      }
      for (const b of $("t_cal_units").children) b.setAttribute("aria-pressed", String(b.dataset.unit === c.unit));
    }
    if (showCalib !== calibShown) {
      calibShown = showCalib;
      if (showCalib) { $("t_cal").value = ""; $("t_cal").focus(); } else { $("t_cal").value = ""; $("t_cal").blur(); }
    }
  }

  const MGS = window.GLMGeom.STANDARD_SCALES;
  (function buildToolSheets() {
    for (const id of Object.keys(TL.TOOLS)) {
      const d = TL.TOOLS[id];
      const grid = d.family === "markup" ? $("tgrid") : d.family === "measure" ? $("tmgrid") : null;
      if (!grid) continue;
      const b = document.createElement("button");
      b.type = "button";
      b.dataset.tool = id;
      b.textContent = d.label;
      b.addEventListener("click", () => { tm.setTool(id); tm.closeSheet(); });
      grid.appendChild(b);
    }
    // the desktop's standard scales: metric first, imperial under More
    MGS.forEach((sc, i) => {
      const b = document.createElement("button");
      b.type = "button";
      b.dataset.scale = String(i);
      b.textContent = sc.label;
      b.addEventListener("click", () => { tm.chooseScale(sc); tm.closeSheet(); });
      $(sc.imperial ? "tscales_imp" : "tscales").appendChild(b);
    });
    TL.COLORS.forEach((c, i) => {
      const b = document.createElement("button");
      b.type = "button";
      b.dataset.color = String(i);
      b.setAttribute("aria-label", c.name);
      b.style.background = cssRgb(c.rgb);
      b.addEventListener("click", () => { tm.setColor(c.rgb); tm.closeSheet(); });
      $("tcolors").appendChild(b);
    });
  })();

  tm.subscribe((ev) => {
    if (ev === "edited") { markUnsaved(); requestLayer(); }
    else if (ev === "failed") showMsg("Couldn't draw that. Try again.", false);
    else if (ev === "done") for (const f of toolDoneHandlers) { try { f(); } catch (_) { /* the save UI's problem */ } }
    renderTools();
    redraw();
  });

  // Visible tiles at `level` for the current view, nearest the centre first (the engine renders in
  // request order).
  function wantedTiles(level) {
    const v = S.view;
    const cx = (v.ox + S.vw / v.s / 2) * level, cy = (v.oy + S.vh / v.s / 2) * level;
    return M.visibleTiles(v, S.vw, S.vh, level, S.ptW, S.ptH, TILE)
      .map((t) => ({ ...t, level, key: tileKey(level, t.tx, t.ty), d: Math.hypot(t.x0 + TILE / 2 - cx, t.y0 + TILE / 2 - cy) }))
      .sort((a, b) => a.d - b.d);
  }

  // ---------------------------------------------------------------------------------------------
  // drawing

  let frame = 0;
  function redraw() {
    if (!frame) frame = requestAnimationFrame(draw);
  }

  // Draw a page image (and, for the current page, its tiles) with page points mapped through `v`,
  // shifted by `off` CSS px along the page axis (right for "h", down for "v").
  function drawPage(img, ptW, ptH, v, off, tiles) {
    const dpr = dprNow(), k = v.s * dpr;
    const dx = axis === "h" ? off : 0, dy = axis === "v" ? off : 0;
    ctx.setTransform(k, 0, 0, k, (dx - v.ox * v.s) * dpr, (dy - v.oy * v.s) * dpr);
    ctx.imageSmoothingEnabled = true;
    ctx.drawImage(img.bmp, 0, 0, ptW, ptH);
    if (!tiles) return;
    const sh = S.sharp;
    if (sh && sh.page === S.page) ctx.drawImage(sh.bmp, sh.x0 / sh.z, sh.y0 / sh.z, sh.w / sh.z, sh.h / sh.z);
    if (!cache.size) return; // no tile cached: nothing to look up
    for (const L of LEVELS) {
      if (L <= imgPxPerPt()) continue; // no sharper than the fit image
      for (const t of M.visibleTiles(v, S.vw, S.vh, L, ptW, ptH, TILE)) {
        const b = cacheTouch(tileKey(L, t.tx, t.ty));
        if (b) ctx.drawImage(b, t.x0 / L, t.y0 / L, b.width / L, b.height / L);
      }
    }
  }

  function draw() {
    frame = 0;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.fillStyle = "#3a3a3a";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    if (!S.img || !hasPage()) return;
    drawPage(S.img, S.ptW, S.ptH, S.view, S.slide, true);
    // While swiping, the neighbour slides in if its fit image is remembered.
    if (S.slide !== 0) {
      const n = S.page + (S.slide < 0 ? 1 : -1);
      const e = fitLru.get(n);
      if (e) {
        const nv = M.clampOffset({ s: M.fitScale(e.ptW, e.ptH, S.vw, S.vh), ox: 0, oy: 0 }, e.ptW, e.ptH, S.vw, S.vh);
        const extent = axis === "v" ? S.vh : S.vw;
        drawPage(e, e.ptW, e.ptH, nv, S.slide + (S.slide < 0 ? extent : -extent), false);
      }
    } else {
      drawMarks();
      drawLoupe();
    }
    ctx.setTransform(1, 0, 0, 1, 0, 0);
  }

  // ---------------------------------------------------------------------------------------------
  // settling and tiles

  let settleTimer = 0;
  function settle() {
    clearTimeout(settleTimer);
    settleTimer = setTimeout(requestTiles, SETTLE_MS);
    redraw();
  }

  function requestTiles() {
    if (gest || anim) return; // still moving: settle() runs again at the end
    requestLayer(); // the engine's layer of live markups for the settled view (nothing before the first edit)
    S.gen++;
    S.stopped = false;
    S.level = 0; // 2c.2: no grid tiles; one sharp region per settled view instead
    abortAll();
    requestSharp();
    showStats();
  }

  // ---------------------------------------------------------------------------------------------
  // sharp view (task 2c.2): one render of the visible area (plus a margin) at the screen's own
  // resolution, instead of a grid of tiles. 2c.1 showed each render's time is mostly one walk of the
  // page's drawing list, so one region costs about one tile: 1.6-3x faster than six tiles on the host.
  // The previous sharp image stays on screen (scaled) until the new one lands.

  const SHARP_MARGIN = 0.12;         // extra on each side, so a small pan stays sharp
  const SHARP_MAX_PX = 8.0e6;        // ~32 MB RGBA at most per region
  const DIRECT_MAX_PX_PER_PT = 4;    // direct mode (no list) stays at the old 400 % limit
  let sharpCtrl = null;
  let regionGen = 0; // every sharp request gets a newer gen; the engine stops older ones (DS.1)

  // Abandon the sharp request in flight: the fetch, and the engine's draw of it (an aborted fetch alone
  // leaves the engine drawing a region nobody will see, and the next view waits behind it).
  function abortSharp() {
    if (!sharpCtrl) return;
    const g = sharpCtrl.glGen;
    sharpCtrl.abort();
    sharpCtrl = null;
    Promise.resolve().then(() => invoke("drop_sharp", { gen: g })).catch(() => { /* engine gone */ });
  }

  function dropSharp() {
    abortSharp();
    if (S.sharp) { S.sharp.bmp.close(); S.sharp = null; }
  }

  // The region to render for the current view, in device pixels at zoom z (px per point), or null when
  // the fit image is already sharp enough.
  function sharpRegion() {
    if (!S.img || !hasPage()) return null;
    const v = S.view, dpr = dprNow();
    let z = v.s * dpr;
    if (S.directPage === S.page) z = Math.min(z, DIRECT_MAX_PX_PER_PT);
    z = Math.min(z, M.MAX_PX_PER_PT);
    if (z <= imgPxPerPt() * 1.1) return null;
    const mx = (S.vw / v.s) * SHARP_MARGIN, my = (S.vh / v.s) * SHARP_MARGIN;
    const px0 = Math.max(0, v.ox - mx), py0 = Math.max(0, v.oy - my);
    const px1 = Math.min(S.ptW, v.ox + S.vw / v.s + mx), py1 = Math.min(S.ptH, v.oy + S.vh / v.s + my);
    if (px1 <= px0 || py1 <= py0) return null;
    // Keep the region within the pixel budget and 4096 per side (zoom drops a little if needed).
    z = Math.min(z, Math.sqrt(SHARP_MAX_PX / ((px1 - px0) * (py1 - py0))), 4096 / (px1 - px0), 4096 / (py1 - py0));
    const x0 = Math.floor(px0 * z), y0 = Math.floor(py0 * z);
    const w = Math.min(4096, Math.ceil(px1 * z) - x0), h = Math.min(4096, Math.ceil(py1 * z) - y0);
    return { z, x0, y0, w, h };
  }

  async function requestSharp() {
    abortSharp();
    if (S.doc === null || S.stopped || gest) return;
    const r = sharpRegion();
    if (!r) return;
    // Already sharp for this view (same zoom, region inside the one on screen): nothing to do.
    const cur = S.sharp;
    if (cur && cur.page === S.page && Math.abs(cur.z - r.z) < 1e-6 &&
        r.x0 >= cur.x0 && r.y0 >= cur.y0 && r.x0 + r.w <= cur.x0 + cur.w && r.y0 + r.h <= cur.y0 + cur.h) return;
    const ctrl = new AbortController();
    const gen = ++regionGen, doc = S.doc, page = S.page;
    ctrl.glGen = gen;
    sharpCtrl = ctrl;
    const url = GL + "tile?page=" + page + "&zoom=" + r.z + "&x0=" + r.x0 + "&y0=" + r.y0 + "&w=" + r.w + "&h=" + r.h + "&gen=" + gen;
    const t0 = performance.now();
    let bmp = null;
    try {
      const resp = await fetch(url, { signal: ctrl.signal, cache: "no-store" });
      if (resp.status === 204) return; // superseded by a newer view
      if (resp.status !== 200) {
        showMsg("Sharp view failed (" + resp.status + (resp.headers.get("X-Gl-Error") ? ", code " + resp.headers.get("X-Gl-Error") : "") + ")", false);
        return;
      }
      const w = +resp.headers.get("X-Gl-W"), h = +resp.headers.get("X-Gl-H");
      const renderMs = +resp.headers.get("X-Gl-Render-Ms"), waitMs = +resp.headers.get("X-Gl-Wait-Ms");
      const buf = await resp.arrayBuffer();
      bmp = await createImageBitmap(new ImageData(new Uint8ClampedArray(buf), w, h));
      if (ctrl.signal.aborted || doc !== S.doc || page !== S.page) return;
      if (S.sharp) S.sharp.bmp.close();
      S.sharp = { bmp, page, z: r.z, x0: r.x0, y0: r.y0, w, h };
      bmp = null;
      noteTile(renderMs, waitMs, performance.now() - t0);
      redraw();
    } catch (_) {
      // aborted by a newer view, or failed: the fit image (and any older sharp image) stays
    } finally {
      if (bmp) bmp.close();
      if (sharpCtrl === ctrl) sharpCtrl = null;
    }
  }

  function updateTiles() {
    if (S.doc === null || !S.level || !hasPage()) { abortAll(); return; }
    const want = wantedTiles(S.level);
    const keys = new Set(want.map((t) => t.key));
    // Abort what is no longer wanted. A still-wanted fetch keeps going: if it is the tile the engine
    // is rendering now it lands; if it was still queued, the newer gen makes the engine skip it (204)
    // and it is re-requested below with the current gen.
    for (const [k, f] of inflight) {
      if (!keys.has(k)) { f.ctrl.abort(); inflight.delete(k); }
    }
    if (S.stopped || gest) return;
    for (const t of want) {
      if (inflight.size >= MAX_INFLIGHT) break;
      if (!cache.has(t.key) && !inflight.has(t.key) && !failed.has(t.key)) fetchTile(t);
    }
  }

  // A fetch finished: start the next wanted tile (not on abort, which the caller already handles).
  function kick() {
    queueMicrotask(() => { if (!gest) updateTiles(); });
  }

  async function fetchTile(t) {
    const ctrl = new AbortController();
    const gen = S.gen, doc = S.doc;
    inflight.set(t.key, { ctrl, gen });
    const url = GL + "tile?page=" + S.page + "&zoom=" + t.level + "&x0=" + t.x0 + "&y0=" + t.y0 + "&gen=" + gen;
    const t0 = performance.now();
    let bmp = null;
    try {
      const r = await fetch(url, { signal: ctrl.signal, cache: "no-store" });
      // 204: skipped, superseded by a newer gen (kick() re-requests it if still wanted) or stopped
      // by a cancel (S.stopped keeps it from being re-requested).
      if (r.status === 204) return;
      if (r.status !== 200) {
        if (doc === S.doc) failed.add(t.key);
        showMsg("Tile failed (" + r.status + (r.headers.get("X-Gl-Error") ? ", code " + r.headers.get("X-Gl-Error") : "") + ")", false);
        return;
      }
      const w = +r.headers.get("X-Gl-W"), h = +r.headers.get("X-Gl-H");
      const renderMs = +r.headers.get("X-Gl-Render-Ms"), waitMs = +r.headers.get("X-Gl-Wait-Ms");
      const buf = await r.arrayBuffer();
      bmp = await createImageBitmap(new ImageData(new Uint8ClampedArray(buf), w, h));
      const total = performance.now() - t0;
      if (doc !== S.doc || inflight.get(t.key)?.ctrl !== ctrl) return; // view moved on
      inflight.delete(t.key);
      cachePut(t.key, bmp);
      bmp = null;
      noteTile(renderMs, waitMs, total);
      redraw();
    } catch (_) {
      // AbortError on a view change; anything else just leaves the tile missing.
    } finally {
      if (bmp) bmp.close();
      if (inflight.get(t.key)?.ctrl === ctrl) inflight.delete(t.key);
      if (!ctrl.signal.aborted && doc === S.doc) kick();
    }
  }

  function noteTile(renderMs, waitMs, total) {
    const st = S.stats;
    const handoff = Math.max(0, total - waitMs);
    st.tiles++;
    st.last = { renderMs, waitMs, total, handoff };
    st.handoffs.push(handoff);
    if (st.handoffs.length > 200) st.handoffs.shift();
    showStats();
  }

  function p95(a) {
    if (!a.length) return 0;
    const s = [...a].sort((x, y) => x - y);
    return s[Math.min(s.length - 1, Math.floor(s.length * 0.95))];
  }

  function showStats() {
    const st = S.stats, f = (v) => v.toFixed(0);
    let s = "first view " + (st.first === null ? "–" : (st.first / 1000).toFixed(2) + " s") +
      " (open " + f(S.openMs) + " ms)";
    // 100 % = 1 device px per point (1600 % is the top).
    const sh = S.sharp && S.sharp.page === S.page ? S.sharp : null;
    s += "\nzoom " + Math.round(S.view.s * dprNow() * 100) + " %, sharp image " +
      (sh ? sh.w + "x" + sh.h + " at " + Math.round(sh.z * 100) + " %" : "none") + (sharpCtrl ? " (drawing…)" : "");
    if (st.last) {
      const l = st.last;
      s += "\nsharp #" + st.tiles + ": render " + f(l.renderMs) + " ms, engine wait " + f(l.waitMs) +
        " ms, handoff " + f(l.handoff) + " ms, total " + f(l.total) + " ms";
    }
    if (S.memNote) s += "\n" + S.memNote;
    $("stats").textContent = s;
  }

  // ---------------------------------------------------------------------------------------------
  // page images (low-res, then fit)

  async function fetchImage(ev) {
    const doc = S.doc, page = S.page, rank = ev.kind === "fit" ? 2 : 1;
    // The fit image of the page on screen failed and no fit image shows: say so, with Retry. A failed
    // low-res image stays silent (the fit image follows).
    const fitFailed = () => {
      if (rank !== 2 || doc !== S.doc || page !== S.page || (S.img && S.img.rank >= 1.5)) return;
      S.waiting = false;
      updateOverlay();
      showMsg("Couldn't load the page", true);
    };
    try {
      const r = await fetch(GL + "img?id=" + ev.id, { cache: "no-store" });
      if (r.status !== 200) { fitFailed(); return; }
      const w = +r.headers.get("X-Gl-W"), h = +r.headers.get("X-Gl-H");
      const buf = await r.arrayBuffer();
      const bmp = await createImageBitmap(new ImageData(new Uint8ClampedArray(buf), w, h));
      if (doc !== S.doc || page !== S.page || (S.img && S.img.rank >= rank)) { bmp.close(); return; }
      const first = !S.img;
      if (ev.pt_w > 0 && ev.pt_h > 0) { S.ptW = ev.pt_w; S.ptH = ev.pt_h; }
      if (rank === 2) {
        lruPut(page, bmp, w, h);
        setImg({ bmp, rank: 2, w, h, own: false });
        saveThumbOnce(bmp, w, h);
      } else {
        setImg({ bmp, rank, w, h, own: true });
      }
      if (first) S.view = fitView();
      applyPendingCentre();
      if (S.stats.first === null) S.stats.first = performance.now() - S.showT0;
      S.waiting = false;
      updateOverlay();
      showStats();
      renderTools(); // the pencil needs the fit image
      settle();
    } catch (_) {
      fitFailed(); // leave the previous image
    }
  }

  // ---------------------------------------------------------------------------------------------
  // recent-file bookkeeping (task 2bf.15): the start screen shows a thumbnail and reopens at the last
  // page. Only the random recent id and numbers go out; the picture stays on the phone.

  let thumbSaved = false;
  function saveThumbOnce(bmp, w, h) {
    if (thumbSaved || !S.recentId || S.locked) return;
    thumbSaved = true;
    try {
      const tw = 160, th = Math.max(1, Math.round(h * tw / w));
      const c = document.createElement("canvas");
      c.width = tw; c.height = Math.min(th, 240);
      const g = c.getContext("2d");
      g.fillStyle = "#fff";
      g.fillRect(0, 0, c.width, c.height);
      g.drawImage(bmp, 0, 0, tw, th);
      const data = c.toDataURL("image/jpeg", 0.6);
      if (data.length < 38000) invoke("save_thumb", { id: S.recentId, data }).catch(() => {});
    } catch (_) {
      // no thumbnail: the start screen shows a placeholder
    }
  }

  function saveLastPage() {
    if (!S.recentId || S.doc === null) return;
    invoke("set_last_page", { id: S.recentId, page: S.page, pages: S.pages }).catch(() => {});
  }

  // ---------------------------------------------------------------------------------------------
  // chrome: toolbar, page pill, info panel (all hide together; a tap brings them back)

  let chromeTimer = 0;
  function showChrome(show) {
    if (tm.isOn()) show = false; // tool mode: the drawing owns the screen, only the tool bar shows
    clearTimeout(chromeTimer);
    $("viewer").classList.toggle("bare", !show);
    if (show && !$("vinfo").classList.contains("open") && $("jump").hidden) {
      chromeTimer = setTimeout(() => showChrome(false), CHROME_HIDE_MS);
    }
  }
  const chromeShown = () => !$("viewer").classList.contains("bare");

  function updatePill() {
    $("pageno").textContent = (S.page + 1) + " / " + S.pages;
    $("v_prev").disabled = S.page <= 0;
    $("v_next").disabled = S.page >= S.pages - 1;
  }

  const REASONS = { list_guard: "list", soft_limit: "soft", trim: "trim" };
  function updateDirectBadge() {
    const on = S.doc !== null && S.directPage === S.page;
    $("v_direct").hidden = !on;
    if (on) $("v_direct").textContent = "direct: " + (REASONS[S.directReason] || S.directReason || "?");
  }

  // ---------------------------------------------------------------------------------------------
  // progress overlay and messages

  function updateOverlay() {
    const now = performance.now();
    const recent = now - S.lastProgress < 600;
    const show = S.doc !== null && ((S.waiting && now - S.showT0 >= OVERLAY_AFTER_MS) || (recent && S.progressMs >= OVERLAY_AFTER_MS));
    $("overlay").hidden = !show;
    if (show) {
      const ms = recent ? S.progressMs : now - S.showT0;
      $("ov_secs").textContent = Math.floor(ms / 1000) + " s";
    }
  }
  setInterval(updateOverlay, 250);

  // retry: true (ask the page again), a function (the Retry button runs it) or falsy (no button). o (TL.12): act { label, run }
  // adds one more button, keep marks a sentence that later notes must not replace, autoHide is a time in ms.
  let msgRetry = null, msgAct = null, msgToken = 0, msgKeep = false;
  function showMsg(text, retry, o) {
    o = o || {};
    msgToken++;
    msgKeep = !!o.keep;
    msgRetry = typeof retry === "function" ? retry : (retry ? () => showPage(S.page) : null);
    msgAct = o.act ? o.act.run : null;
    $("vmsg_t").textContent = text;
    $("vmsg_retry").hidden = !msgRetry;
    $("vmsg_act").hidden = !o.act;
    if (o.act) $("vmsg_act").textContent = o.act.label;
    $("vmsg").hidden = false;
    if (o.autoHide) {
      const token = msgToken;
      setTimeout(() => { if (token === msgToken) $("vmsg").hidden = true; }, o.autoHide);
    }
  }

  // ---------------------------------------------------------------------------------------------
  // engine events (numbers only)

  T.event.listen("gl-progress", (e) => {
    const p = e.payload;
    if (p.doc !== S.doc || p.page !== S.page) return;
    S.lastProgress = performance.now();
    S.progressMs = p.elapsed_ms;
    $("ov_what").textContent = p.stage === "read" ? "Reading page…" : "Rendering page…";
    updateOverlay();
  });
  T.event.listen("gl-image", (e) => {
    const p = e.payload;
    if (p.doc === S.doc && p.page === S.page) fetchImage(p);
  });
  T.event.listen("gl-error", (e) => {
    const p = e.payload;
    if (p.doc !== S.doc) return;
    S.waiting = false;
    updateOverlay();
    showMsg("Engine error (code " + p.code + ")", true);
  });
  T.event.listen("gl-cancelled", (e) => {
    if (e.payload.doc !== S.doc) return;
    updateOverlay();
  });
  // Memory guard: the page is drawn without a display list (slower, far less memory) until another
  // page is shown. The badge names the reason (list guard, soft limit or trim).
  T.event.listen("gl-direct", (e) => {
    const p = e.payload;
    if (p.doc !== S.doc) return;
    S.directPage = p.page;
    S.directReason = p.reason;
    updateDirectBadge();
  });
  T.event.listen("gl-memory", (e) => {
    const p = e.payload;
    if (p.doc !== S.doc) return;
    S.memNote = "memory released (" + p.reason + "), RSS " + p.rss_mb.toFixed(0) + " MB";
    showStats();
  });

  // ---------------------------------------------------------------------------------------------
  // save, share and restore (TL.12; PLAN-TOOLS 3.3, 3.4, 3.5) and the save choice (TL.18; 3.3 step 0, 3.6). The app's
  // calls run in this order: save_begin (space, marker), save_copy (the engine writes the private temp file; progress
  // comes as gl-save-progress), then either publish_copy (the temp file becomes a new item in Downloads/Greenline) or, for
  // "Save into the original", save_into (one code; anything but SAVED is followed by publish_copy from the same temp file),
  // then save_done with ok = whether the save ended well (not sent by the page after a failed save_begin or save_copy: the
  // app's save_copy sends save_done(false) itself then, TL.21 R9), and after a save into the original that ended well
  // save_end (TL.21 R2). Only fixed sentences are shown, never a name or a Uri.

  const SAVED_TEXT = "Saved a marked copy in Downloads/Greenline. The original file is not changed.";
  const COULD_NOT_TEXT = "Could not save. Your markups are still here.";
  const TOO_LARGE_TEXT = "This file is too large to save on this phone. Your markups are kept on the phone.";
  const SHARE_FAILED_TEXT = "Could not share the copy.";
  const SHARE_FILE_FAILED_TEXT = "Could not share the file.";
  const RESTORED_TEXT = "Unsaved markups restored";
  // 3.6, word for word: what save_into answered -> the sentence (a copy was saved instead).
  const INTO_SAVED_TEXT = "Saved into the original.";
  const OTHER_APP_TEXT = "This file came from another app and cannot be saved into. Saved a marked copy instead.";
  const INTO_TEXT = {
    FROM_OTHER_APP: OTHER_APP_TEXT,
    GRANT_GONE: OTHER_APP_TEXT,
    READ_GRANT_ONLY: "Open this file once more with Open to allow saving into it. Saved a marked copy instead.",
    STORAGE: "This file's storage does not allow saving into it. Saved a marked copy instead.",
    CHANGED: "The original was changed by another app since you opened it. Saved a marked copy instead.",
    DAMAGED: "This file is damaged and cannot be saved into. Saved a marked copy instead.",
    UNCHANGED: "Could not save into the original. It is unchanged. Saved a marked copy instead.",
  };
  // Not in the plan's words (3.6 gives none): a save_into that failed outright or answered a code this page does not know,
  // and the put-back that failed (the marker stays; the app tries again at each start).
  const INTO_ERROR_TEXT = "Could not save into the original. Saved a marked copy instead.";
  // (TL.21, the Engineer's TL18-1 decision: the note says only this; the copy's sentence shows under it)
  const PUT_BACK_FAILED_TEXT = "Could not put the original back yet. The app will try again when it next starts.";
  // save_into's own codes; any other answer (WAITING: a put-back waits or recovery runs; a code this page does not
  // know; a rejected call) stops saves into an original for the rest of this run (TL.21, TL18-1).
  const INTO_KNOWN = ["SAVED", "PUT_BACK_FAILED"].concat(Object.keys(INTO_TEXT));
  const codeOf = (e) => (e && typeof e === "object" && typeof e.code === "string" ? e.code : "E_ENGINE");
  // The Recents row that says "Unsaved markups" is the file the work will come back in (its journal's): the open file, and
  // after a copy was saved that copy (3.5: the copy carries the work, the original opens clean; TL.14-F2).
  const markFile = (on) => { try { const id = S.workId || S.recentId; if (id && window.GLUnsaved) window.GLUnsaved.set(id, on); } catch (_) { /* no mark */ } };

  // Twice the file plus 32 MB (what save_begin checks); the file's size comes with the open.
  const needMb = () => Math.ceil(2 * S.sizeMb + 32);
  function failText(code) {
    if (code === "NO_SPACE" || code === "NoSpace") return "Not enough free space to save. About " + needMb() + " MB is needed.";
    if (code === "TooLarge") return TOO_LARGE_TEXT;
    return COULD_NOT_TEXT;
  }

  function markUnsaved() {
    S.unsaved = true;
    markFile(true);
  }

  let saveP = null;
  function showSaving(bytes) {
    $("vsaving_t").textContent = "Saving…" + (bytes > 0 ? " " + (bytes / 1048576).toFixed(1) + " MB" : "");
    $("vsaving").hidden = false;
  }

  // The report of a put-back that failed (3.6): it stays up for the rest of this run (a page change, a later save or another
  // file does not take it down; it has no close button). The app tries the put-back again at its next start.
  function showPutBackFailed() {
    $("vnote_t").textContent = PUT_BACK_FAILED_TEXT;
    $("vnote").hidden = false;
    $("viewer").classList.add("vnoted");
  }

  // Save: mode "copy" (3.3) or "into" (3.6). Resolves to true when the markups are saved (into the original, or in a published
  // copy). A save already running is joined, not started twice.
  function save(mode) {
    if (saveP) return saveP;
    if (S.doc === null || S.reload) return Promise.resolve(false);
    // While a put-back waits for the next start, nothing more is written into an original in this run.
    if (mode !== "into" || intoBlocked) mode = "copy";
    S.saving = true;
    tm.exit(); // the tools are off while it runs; no edit goes in between the engine's Saved and our save_done
    msgToken++;
    $("vmsg").hidden = true;
    showSaving(0);
    renderTools();
    saveP = (async () => {
      let written = false, ok = false, code = "", copyId = null, into = ""; // into: what save_into answered ("" = not asked)
      try {
        await invoke("save_begin");
        const r = await invoke("save_copy");
        written = true;
        if (mode === "into") {
          try {
            const c = await invoke("save_into");
            into = typeof c === "string" && c ? c : "E_INTO";
          } catch (_) {
            into = "E_INTO";
          }
        }
        // Every answer but SAVED means the original did not take the markups: a copy is published from the same temp file.
        if (into !== "SAVED") copyId = await invoke("publish_copy", { oldJournal: String(r && r.old_journal), newJournal: String(r && r.new_journal) });
        ok = true;
      } catch (e) {
        code = codeOf(e);
      }
      // The engine has written the temp file (it waits for the answer): a good end says ok, anything else not.
      if (written) { try { await invoke("save_done", { ok }); } catch (_) { /* the engine has gone */ } }
      // TL.21 (R2): saved into the original: the copy-save marker and the temp file go (the next start says nothing)
      if (ok && into === "SAVED") { try { await invoke("save_end"); } catch (_) { /* the next start cleans up */ } }
      saveP = null;
      S.saving = false;
      $("vsaving").hidden = true;
      if (into === "PUT_BACK_FAILED") {
        intoBlocked = true;
        showPutBackFailed();
      } else if (into && INTO_KNOWN.indexOf(into) < 0) {
        intoBlocked = true;
      }
      if (ok) {
        S.unsaved = false;
        markFile(false);
        S.workId = into === "SAVED" ? null : typeof copyId === "string" && copyId ? copyId : S.workId;
        if (into === "SAVED") {
          S.copySaved = false; // an older copy of this session lacks these markups: Share sends the original
          showMsg(INTO_SAVED_TEXT, false);
        } else {
          S.copySaved = true;
          const act = { label: "Share", run: () => { share(); } };
          if (!into) showMsg(SAVED_TEXT, false, { act });
          else showMsg(INTO_TEXT[into] || INTO_ERROR_TEXT, false, { act, keep: true });
        }
      } else {
        // After save_into was asked, a retry saves a copy (the original said no, or was put back).
        const again = into ? "copy" : mode;
        showMsg(failText(code), code === "TooLarge" ? false : () => { save(again); }, { keep: true });
      }
      renderTools();
      if (S.reload) runReload(); // gl-reload came while it ran
      return ok;
    })();
    return saveP;
  }

  // The save sheet (3.3 step 0): "Save a copy" selected, "Remember my choice" unticked, each time it opens. Resolves to the
  // mode picked, or null (Cancel, Back, the file closed). With Remember ticked the choice goes into GLPrefs "saveChoice".
  let intoBlocked = false; // a put-back failed in this run
  let choiceDone = null, choicePending = null; // the open sheet's resolve, and its promise
  function storedChoice() {
    let v = "ask";
    try { if (window.GLPrefs) v = window.GLPrefs.get("saveChoice"); } catch (_) { /* ask */ }
    return v === "copy" || v === "into" ? v : "ask";
  }
  function pickChoice(which) {
    $("vchoice_copy").setAttribute("aria-checked", which === "copy" ? "true" : "false");
    $("vchoice_into").setAttribute("aria-checked", which === "into" ? "true" : "false");
  }
  function askChoice() {
    if (choiceDone) return choicePending;
    pickChoice("copy");
    $("vchoice_remember").checked = false;
    $("vchoice").hidden = false;
    choicePending = new Promise((res) => { choiceDone = res; });
    return choicePending;
  }
  function closeChoice(mode) {
    const done = choiceDone;
    choiceDone = null;
    choicePending = null;
    $("vchoice").hidden = true;
    if (done) done(mode);
  }
  function choiceSave() {
    if (!choiceDone) return;
    const mode = $("vchoice_into").getAttribute("aria-checked") === "true" ? "into" : "copy";
    if ($("vchoice_remember").checked) {
      try { if (window.GLPrefs) window.GLPrefs.set("saveChoice", mode); } catch (_) { /* asked again next time */ }
    }
    closeChoice(mode);
  }

  // Save through the choice: a remembered one runs at once, otherwise the sheet asks.
  async function requestSave() {
    if (saveP) return saveP;
    if (S.doc === null || S.reload) return false;
    const c = storedChoice();
    const mode = c === "ask" ? await askChoice() : c;
    return mode ? save(mode) : false;
  }

  // Share: with unsaved markups it saves first (through the same choice). Then the file that holds the markups goes out: the
  // copy of this session, or the open file itself (no markups, or they were saved into it).
  // Only the file on screen is sent: while another one is opening the app may already hold that one. One share at a time.
  let sharing = false;
  async function share() {
    const doc = S.doc;
    if (doc === null || S.saving || S.reload || opening || sharing) return false;
    sharing = true;
    let copy = false;
    try {
      if (S.unsaved && !(await requestSave())) return false;
      if (S.doc !== doc || opening || S.reload) return false;
      copy = S.copySaved;
      await invoke(copy ? "share_copy" : "share_original");
      return true;
    } catch (_) {
      if (S.doc === doc) showMsg(copy ? SHARE_FAILED_TEXT : SHARE_FILE_FAILED_TEXT, false, { keep: true });
      return false;
    } finally {
      sharing = false;
    }
  }

  T.event.listen("gl-save-progress", (e) => {
    const p = e.payload;
    if (!S.saving || p.doc !== S.doc) return;
    showSaving(Number(p.bytes));
  });

  // The engine lost a markup during a save (TL.4b): open the file again at the same page (once, however often it is told);
  // the journal brings the markups back. The tools stay blocked until that open has ended.
  T.event.listen("gl-reload", (e) => {
    if (e.payload.doc !== S.doc || S.reload) return;
    S.reload = true;
    tm.exit();
    closeChoice(null); // a save sheet that was up: the file is opened again first
    showMsg(COULD_NOT_TEXT, false, { keep: true });
    renderTools();
    if (!S.saving) runReload();
  });
  // TL.24: the app opens the same document again from the fd it holds ("reopen"), with or without a Recents id; the
  // journal brings the unsaved steps back. A reopen that fails closes the viewer with the fixed sentence; the journal
  // is left as it is (the next open of the file brings the work back).
  async function runReload() {
    const page = S.page;
    let r = null;
    try {
      r = await openFrom({ kind: "reopen" }, page);
    } catch (_) {
      r = null;
    } finally {
      S.reload = false;
      if (!r || r.error) {
        if (S.doc !== null) closeLocal();
        enterViewer(false);
        try { if (window.GLStart && window.GLStart.showMsg) window.GLStart.showMsg(COULD_NOT_TEXT); } catch (_) { /* no start screen */ }
      } else if (S.doc !== null) {
        showMsg(COULD_NOT_TEXT, false, { keep: true }); // (showing the page took the sentence down)
      }
      renderTools();
    }
  }

  // Steps the journal brought back when the file opened (the gl-restored event, or the restored call after the open).
  function noteRestored(steps) {
    if (S.doc === null || !(steps > 0)) return;
    tm.restored(); // they are in the engine's layer only, not in the sheet's own image: ask for it
    requestLayer();
    markUnsaved();
    renderTools();
    if (S.restoredShown === S.doc) return; // once per open
    S.restoredShown = S.doc;
    if (S.reload || (!$("vmsg").hidden && msgKeep)) return; // a failed save's sentence matters more
    showMsg(RESTORED_TEXT, false, { autoHide: 6000 });
  }
  T.event.listen("gl-restored", (e) => {
    const p = e.payload;
    if (p.doc === S.doc) noteRestored(p.steps);
  });

  // The leave sheet: only for a file another app sent (it may not come back) that has unsaved markups.
  const leaveAsked = () => S.doc !== null && !!S.incoming && S.unsaved && !S.saving && !S.reload;
  const hideLeave = () => { $("vleave").hidden = true; };
  const showLeave = () => { $("vleave").hidden = false; };
  // ---------------------------------------------------------------------------------------------
  // commands

  async function showPage(page) {
    if (S.doc === null) return;
    abortAll();
    dropSharp();
    failed.clear();
    stopAnim();
    if (pendingCentre && pendingCentre.page !== page) pendingCentre = null;
    S.page = page;
    S.gen++;
    S.level = 0;
    S.slide = 0;
    dropLayer();
    tm.pageChanged(); // an open shape, a finger in progress and a sheet belong to the old page
    const hit = fitLru.get(page);
    if (hit) {
      // Seen recently: show the remembered fit image at once; the engine's fresh one replaces it.
      fitLru.delete(page); fitLru.set(page, hit);
      setImg(hit);
      S.ptW = hit.ptW; S.ptH = hit.ptH;
      S.view = fitView();
    } else {
      setImg(null);
      S.ptW = S.ptH = 0;
    }
    if (S.directPage !== page) { S.directPage = null; S.directReason = ""; } // the engine leaves direct mode on another page
    S.stopped = false;
    S.waiting = !hit;
    S.showT0 = performance.now();
    S.lastProgress = 0;
    S.stats.first = null;
    $("vmsg").hidden = true;
    saveLastPage();
    updatePill();
    updateDirectBadge();
    renderTools();
    showChrome(true);
    redraw();
    showStats();
    let sent = false; // the host answers false when the engine thread is gone
    try {
      sent = (await invoke("show_page", { page, fitWidth: FIT_WIDTH })) !== false;
    } catch (_) { /* not sent */ }
    if (!sent) {
      S.waiting = false;
      showMsg("Engine not available", true);
    }
  }

  async function cancel() {
    S.waiting = false;
    S.stopped = true;
    S.lastProgress = 0;
    S.gen++;
    abortAll();
    if (sharpCtrl) { sharpCtrl.abort(); sharpCtrl = null; }
    updateOverlay();
    try { await invoke("cancel"); } catch (_) { /* engine gone */ }
    if (!S.img) showMsg("Cancelled", true);
  }

  // ---------------------------------------------------------------------------------------------
  // animation (double-tap zoom, page slide, spring-back)

  let anim = null; // { raf }
  let pendingPage = null; // page a running slide-out will show (cleared by stopAnim / showPage)
  function stopAnim() {
    if (anim) { cancelAnimationFrame(anim.raf); anim = null; }
    pendingPage = null;
  }

  // Animate the view to `to` (and the slide to `slideTo`) over `ms`, then run `done`.
  function animate(to, slideTo, ms, done) {
    stopAnim();
    const from = { ...S.view }, slide0 = S.slide, t0 = performance.now();
    const step = (now) => {
      const k = Math.min(1, (now - t0) / ms), e = 1 - Math.pow(1 - k, 3);
      if (to) {
        S.view = {
          s: from.s * Math.pow(to.s / from.s, e),
          ox: from.ox + (to.ox - from.ox) * e,
          oy: from.oy + (to.oy - from.oy) * e,
        };
      }
      S.slide = slide0 + (slideTo - slide0) * e;
      draw();
      if (k < 1) { anim.raf = requestAnimationFrame(step); return; }
      anim = null;
      if (done) done(); else settle();
    };
    anim = { raf: requestAnimationFrame(step) };
  }

  // The comments list: go to a markup. The view that centres `rect` (page points): twice the fit, or less when the markup
  // is bigger than 60 % of the screen at that zoom, kept on the page (so a markup near an edge is in view, not centred).
  function centredView(rect) {
    const w = Math.max(rect[2] - rect[0], 1), h = Math.max(rect[3] - rect[1], 1);
    const s = Math.max(fitS(), Math.min(maxS(), fitS() * 2, 0.6 * Math.min(S.vw / w, S.vh / h)));
    return clampV({ s, ox: (rect[0] + rect[2]) / 2 - S.vw / s / 2, oy: (rect[1] + rect[3]) / 2 - S.vh / s / 2 });
  }
  let pendingCentre = null; // { page, rect }: centre this markup once the page it is on has an image
  function applyPendingCentre() {
    const c = pendingCentre;
    if (!c || c.page !== S.page || !S.img || !hasPage()) return;
    pendingCentre = null;
    S.view = centredView(c.rect);
    settle();
  }
  function gotoMarkup(page, rect) {
    if (S.doc === null || !(page >= 0 && page < S.pages) || !Array.isArray(rect) || rect.length !== 4 || !rect.every(Number.isFinite)) return;
    if (page === S.page && S.img && hasPage()) { animate(centredView(rect), 0, 220); return; }
    pendingCentre = { page, rect: rect.slice() };
    showPage(page); // (its first part runs now: a page seen lately has its image and view at once)
    applyPendingCentre();
  }
  function zoomToggleAt(x, y) {
    if (!S.img || !hasPage()) return;
    // Double-tap goes to 400 % (or twice the fit, whichever is closer in); pinch reaches 1600 %.
    const target = Math.min(maxS(), Math.max(fitS() * 2, 4 / dprNow()));
    const to = zoomed() ? fitView() : clampV(M.zoomAt(S.view, target, x, y));
    animate(to, 0, 220);
  }

  function goFit() {
    if (hasPage()) animate(fitView(), 0, 200);
  }

  // Slide the page out along the axis (dir -1: left / up, towards the next page; +1: right / down,
  // towards the previous) and then show page `next` (default: the neighbour in that direction).
  function slidePage(dir, next) {
    if (next === undefined) next = S.page - dir;
    animate(null, dir * (axis === "v" ? S.vh : S.vw), 160, () => showPage(next));
    pendingPage = next; // after animate(): it stops the previous animation, which clears this
  }

  // Pill buttons and jump-to-page: slide to page `n` along the axis. Fast repeated taps add up (they
  // count from the page the running slide will show). Zoomed in, or before the page has an image,
  // there is nothing to slide: show it at once.
  const pageBase = () => (pendingPage === null ? S.page : pendingPage);
  function goToPage(n) {
    if (S.doc === null || n < 0 || n >= S.pages || n === pageBase()) return;
    if (n === S.page) { animate(null, 0, 120); return; } // tapped back mid-slide: return to this page
    if (!S.img || !hasPage() || zoomed()) { showPage(n); return; }
    slidePage(n > S.page ? -1 : 1, n);
  }

  // ---------------------------------------------------------------------------------------------
  // touch: one gesture runs from the first finger down to the last finger up

  const ptrs = new Map();  // pointerId -> { x, y } (viewport CSS px)
  let gest = null;         // { samples, zoomed }
  let lastTap = null;      // { t, x, y } end of the last single tap
  let tapTimer = 0;

  function pt(e) {
    const r = canvas.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  canvas.addEventListener("pointerdown", (e) => {
    if (S.doc === null) return;
    canvas.setPointerCapture(e.pointerId);
    const p = pt(e);
    if (!gest) {
      gest = { samples: [], zoomed: zoomed(), chrome: chromeShown() }; // chrome: showing before this touch
      stopAnim();
      clearTimeout(settleTimer);
      if (tapTimer) { clearTimeout(tapTimer); tapTimer = 0; } // a second tap is on its way
      if (chromeShown()) showChrome(false);
      if (tm.isOn()) {
        // Tool mode: one finger draws or places a point. When it cannot (tools not ready, or the touch only
        // closed a sheet) the finger pans, never swipes.
        gest.tool = true;
        gest.drawing = tm.begin(e.pointerId, p.x, p.y, performance.now());
        if (!gest.drawing) gest.pinched = true;
      }
    } else if (gest.tool && gest.drawing) {
      // A second finger: within 150 ms of the first it cancels the stroke and the two fingers pan and
      // pinch; later it is ignored (a resting palm must not ruin a stroke).
      if (tm.second(e.pointerId, performance.now()) === "ignore") return;
      gest.drawing = false;
      gest.pinched = true;
    }
    ptrs.set(e.pointerId, p);
    gest.samples.push({ t: performance.now(), id: e.pointerId, x: p.x, y: p.y, type: "down" });
  });

  canvas.addEventListener("pointermove", (e) => {
    const prev = ptrs.get(e.pointerId);
    if (!prev || !gest) return;
    const p = pt(e);
    if (gest.tool && gest.drawing) {
      tm.move(e.pointerId, p.x, p.y, performance.now());
      ptrs.set(e.pointerId, p);
      redraw();
      return;
    }
    if (gest.samples.length < 4000) gest.samples.push({ t: performance.now(), id: e.pointerId, x: p.x, y: p.y, type: "move" });
    if (!hasPage() || !S.img) { ptrs.set(e.pointerId, p); return; }
    if (ptrs.size >= 2) {
      // Pinch with the first two fingers; the page point between them stays under them.
      const [ia, ib] = [...ptrs.keys()];
      const oa = ptrs.get(ia), ob = ptrs.get(ib);
      const na = ia === e.pointerId ? p : oa, nb = ib === e.pointerId ? p : ob;
      if (ia === e.pointerId || ib === e.pointerId) {
        S.view = M.pinchClamped(S.view, oa, ob, na, nb, limits());
        gest.pinched = true;
        S.slide = 0;
      }
    } else {
      const dx = p.x - prev.x, dy = p.y - prev.y;
      if (gest.pinched || gest.zoomed || zoomed()) {
        S.view = clampV({ s: S.view.s, ox: S.view.ox - dx / S.view.s, oy: S.view.oy - dy / S.view.s });
      } else {
        S.slide += axis === "v" ? dy : dx; // at fit the page follows the finger along the axis only
      }
    }
    ptrs.set(e.pointerId, p);
    redraw();
  });

  function pointerEnd(e) {
    if (!ptrs.has(e.pointerId) || !gest) return;
    const p = pt(e);
    if (gest.tool) {
      // Tool mode: no classify, so no tap, double-tap or swipe. The drawing finger's lift ends the stroke or
      // places the point; a panning gesture just ends with its last finger.
      const drawing = gest.drawing;
      ptrs.delete(e.pointerId);
      if (!drawing && ptrs.size > 0) return;
      gest = null;
      lastTap = null;
      ptrs.clear();
      if (drawing) {
        if (e.type === "pointercancel") tm.abort(); else tm.up(e.pointerId, p.x, p.y, performance.now());
      }
      settle();
      return;
    }
    gest.samples.push({ t: performance.now(), id: e.pointerId, x: p.x, y: p.y, type: "up" });
    ptrs.delete(e.pointerId);
    if (ptrs.size > 0) return;
    const g = gest;
    gest = null;
    const now = performance.now();
    const kind = e.type === "pointercancel" ? "pan" : M.classify(g.samples, {
      zoomed: g.zoomed,
      axis,
      lastTapT: lastTap ? lastTap.t : null,
      lastTapX: lastTap ? lastTap.x : 0,
      lastTapY: lastTap ? lastTap.y : 0,
    });
    lastTap = kind === "tap" ? { t: now, x: p.x, y: p.y } : null;
    if (kind === "tap") {
      tapTimer = setTimeout(() => { tapTimer = 0; showChrome(!g.chrome); }, TAP_WAIT_MS);
      if (S.slide) animate(null, 0, 120);
    } else if (kind === "double-tap") {
      zoomToggleAt(p.x, p.y);
    } else if ((kind === "swipe-left" || kind === "swipe-up") && S.page < S.pages - 1) {
      slidePage(-1); // classify only returns the pair that belongs to the axis
    } else if ((kind === "swipe-right" || kind === "swipe-down") && S.page > 0) {
      slidePage(1);
    } else if (S.slide) {
      animate(null, 0, 160); // not far or fast enough (or no page there): spring back
    } else {
      settle();
    }
  }
  canvas.addEventListener("pointerup", pointerEnd);
  canvas.addEventListener("pointercancel", pointerEnd);
  // A pointer the canvas loses without an up/cancel (the viewer hid, the system took the gesture)
  // must not stay "down" (2bf review finding 5): end it like a cancel.
  canvas.addEventListener("lostpointercapture", (e) => {
    if (ptrs.has(e.pointerId)) pointerEnd(new PointerEvent("pointercancel", { pointerId: e.pointerId, clientX: e.clientX, clientY: e.clientY }));
  });

  function resetTouch() {
    ptrs.clear();
    gest = null;
    tm.abort();
    lastTap = null;
    if (tapTimer) { clearTimeout(tapTimer); tapTimer = 0; }
    S.slide = 0;
  }
  canvas.addEventListener("contextmenu", (e) => e.preventDefault());

  // ---------------------------------------------------------------------------------------------
  // viewer in and out, Android Back (history: zoomed -> fit -> open screen)

  let backArmed = false;
  const exitHandlers = [];
  function exited() {
    for (const f of exitHandlers) { try { f(); } catch (_) { /* start screen's problem */ } }
  }

  function enterViewer(show) {
    $("viewer").hidden = !show;
    if (show) {
      applyDirection();
      const wasZoomed = zoomed(); // judged at the old size, before the canvas takes the new one
      sizeCanvas();
      if (hasPage()) S.view = wasZoomed ? clampV(S.view) : fitView();
      showChrome(true);
      renderTools();
      redraw();
      if (!backArmed) { history.pushState({ glViewer: 1 }, ""); backArmed = true; }
    } else {
      closeChoice(null);
      abortAll();
      clearTimeout(settleTimer);
      abortSharp();
      stopAnim();
      tm.exit();
      resetTouch();
      if (backArmed) { backArmed = false; history.back(); }
      exited();
    }
  }

  window.addEventListener("popstate", () => {
    if (!backArmed) return;
    backArmed = false;
    if (!$("vpass").hidden) { // Back with the password sheet up is Cancel; while a password is being tried it waits
      if (!endPass(null)) { history.pushState({ glViewer: 1 }, ""); backArmed = true; }
      return;
    }
    if ($("viewer").hidden) return;
    if (!$("vchoice").hidden) { // Back with the save sheet up closes it (nothing saved) and stays
      closeChoice(null);
      history.pushState({ glViewer: 1 }, "");
      backArmed = true;
      return;
    }
    if (!$("vleave").hidden) { // Back with the leave sheet up closes it and stays
      hideLeave();
      history.pushState({ glViewer: 1 }, "");
      backArmed = true;
      return;
    }
    if (tm.back()) { // sheet, then the open shape, then tool mode: one per Back
      history.pushState({ glViewer: 1 }, "");
      backArmed = true;
      redraw();
      return;
    }
    if (zoomed()) {
      goFit();
      history.pushState({ glViewer: 1 }, "");
      backArmed = true;
    } else if (leaveAsked()) {
      showLeave();
      history.pushState({ glViewer: 1 }, "");
      backArmed = true;
    } else {
      abortAll();
      clearTimeout(settleTimer);
      abortSharp();
      stopAnim();
      resetTouch();
      $("viewer").hidden = true;
      exited();
    }
  });

  function closeLocal() {
    hideLeave();
    closeChoice(null);
    abortAll();
    dropSharp();
    cacheClear();
    stopAnim();
    setImg(null);
    lruClear();
    dropLayer();
    tm.reset(); // a new (or no) document: no tool mode, no pending shapes, no undo history
    S.doc = null;
    S.waiting = false;
    S.directPage = null;
    S.memNote = "";
    S.gen++;
    updateOverlay();
    updateDirectBadge();
  }

  // ---------------------------------------------------------------------------------------------
  // open / close (open_picked returns numbers and the provider authority only)

  const num = (v, unit) => (typeof v === "number" ? v.toFixed(1) + " " + unit : "–");
  function showOpen(r, code) {
    $("o_code").textContent = code;
    $("o_pages").textContent = r.pages ?? "–";
    $("o_seek").textContent = r.seekable == null ? "–" : (r.seekable ? "yes" : "no");
    $("o_kind").textContent = r.kind ?? "–";
    $("o_size").textContent = num(r.size_mb, "MB");
    $("o_pick").textContent = num(r.pick_to_fd_ms, "ms");
    $("o_open").textContent = num(r.open_ms, "ms");
    $("o_auth").textContent = r.authority || "–";
    $("openout").hidden = false;
  }

  // ---------------------------------------------------------------------------------------------
  // A locked file (PW.1). The app keeps the file while the sheet is up; the password goes to the engine only and is not
  // kept here. The sheet uses the viewer's own history entry: a good password hands it over, Cancel gives it back.

  const PASS_CODES = ["E_NEEDS_PASSWORD", "E_WRONG_PASSWORD"];
  const asksPass = (e) => !!e && typeof e === "object" && PASS_CODES.indexOf(e.code) >= 0;
  let passDone = null; // the waiting sheet's resolve; null while a password is being tried
  function showPassword(on) {
    $("vpass_in").type = on ? "text" : "password";
    $("vpass_show").textContent = on ? "Hide" : "Show";
    $("vpass_show").setAttribute("aria-pressed", String(on));
  }
  function askPass(wrong) {
    showPassword(false);
    $("vpass_in").value = "";
    $("vpass_err").textContent = wrong ? "Wrong password. Try again." : "";
    $("vpass_open").disabled = $("vpass_cancel").disabled = false;
    $("vpass").hidden = false;
    if (!backArmed) { history.pushState({ glViewer: 1 }, ""); backArmed = true; }
    $("vpass_in").focus();
    return new Promise((r) => { passDone = r; });
  }
  // pw: what was typed, or null (Cancel, Back). False if the sheet is not waiting for an answer.
  function endPass(pw) {
    const done = passDone;
    if (!done) return false;
    passDone = null;
    $("vpass_in").value = "";
    $("vpass_open").disabled = $("vpass_cancel").disabled = true;
    done(pw);
    return true;
  }
  function submitPass() {
    const pw = $("vpass_in").value; // as typed: spaces count
    if (pw) endPass(pw); else $("vpass_in").focus();
  }
  // Ask until the file opens. Resolves to the OpenInfo; rejects like the open itself (given up: E_PICK_CANCELLED).
  async function openLocked() {
    // The engine has let go of the document on screen: its page goes now, its unsaved steps are in the journal.
    if (S.doc !== null) closeLocal();
    clearTimeout(settleTimer);
    abortSharp();
    resetTouch();
    $("viewer").hidden = true;
    const leave = () => { $("vpass").hidden = true; $("vpass_in").blur(); enterViewer(false); };
    for (let wrong = false; ; wrong = true) {
      const pw = await askPass(wrong);
      if (pw === null) {
        leave();
        try { await invoke("cancel_locked"); } catch (_) { /* engine gone */ }
        throw { code: "E_PICK_CANCELLED" };
      }
      try {
        const r = await invoke("open_locked", { password: pw });
        $("vpass").hidden = true;
        $("vpass_in").blur();
        return r;
      } catch (e) {
        if (!asksPass(e)) { leave(); throw e; }
      }
    }
  }

  // Open a document and show it. source: { kind: "picker" } | { kind: "recent", id } | { kind: "incoming" } |
  // { kind: "reopen" } (TL.24: the current document again, from the fd the app holds).
  // Resolves to the OpenInfo (numbers, fixed codes, recent_id) or null; failures resolve to
  // { error: code } (E_PICK_CANCELLED and E_NONE are quiet).
  let opening = false;
  async function openFrom(source, startPage) {
    if (saveP) { try { await saveP; } catch (_) { /* its own failure was shown */ } } // never close the file under a running save
    if (opening) return null;
    opening = true;
    $("v_open").disabled = true;
    // (a reopen, TL.24, is the same file: it keeps its Recents id and where it came from)
    const again = source.kind === "reopen", was = { recentId: S.recentId, incoming: S.incoming };
    try {
      const cmd = again ? "reopen" : source.kind === "recent" ? "open_recent" : source.kind === "incoming" ? "open_incoming" : "open_picked";
      let r;
      try {
        r = await invoke(cmd, source.kind === "recent" ? { id: source.id } : {});
      } catch (e) {
        if (!asksPass(e)) throw e;
        r = await openLocked();
      }
      if (!r || typeof r.doc !== "number" || !(r.pages > 0)) throw { code: "E_BAD_REPLY" };
      closeLocal();
      S.doc = r.doc;
      S.pages = r.pages;
      S.openMs = r.open_ms;
      S.recentId = again ? was.recentId : r.recent_id || null;
      S.incoming = again ? was.incoming : !!r.incoming;
      S.sizeMb = typeof r.size_mb === "number" && r.size_mb > 0 ? r.size_mb : 0;
      S.locked = !!r.locked;
      S.editable = r.editable !== false;
      S.unsaved = false;
      S.copySaved = false;
      S.workId = null; // (a reopen too: it is the original again, with the original's journal)
      S.restoredShown = null;
      thumbSaved = false;
      S.stats = { first: null, tiles: 0, last: null, handoffs: [] };
      showOpen(r, "OK");
      enterViewer(true);
      const p = Number.isInteger(startPage) ? Math.min(Math.max(startPage, 0), r.pages - 1) : 0;
      showPage(p);
      if (!S.editable) showMsg("This file does not allow markups.", false, { autoHide: 6000 });
      askRestored(r.doc);
      return r;
    } catch (e) {
      const f = (e && typeof e === "object") ? e : { code: String(e) };
      // These two mean the engine had already let go of the document on screen (2bf review finding 1):
      // don't leave a dead page up.
      if ((f.code === "E_OPEN_FAILED" || f.code === "E_ENGINE") && S.doc !== null) {
        closeLocal();
        enterViewer(false);
      }
      if (f.code !== "E_PICK_CANCELLED" && f.code !== "E_NONE") {
        showOpen(f, f.code);
        if (!$("viewer").hidden) showMsg("Could not open (" + f.code + ")", false);
      }
      return { error: f.code };
    } finally {
      opening = false;
      $("v_open").disabled = false;
      // A file another app sent while this open ran was not taken: look again (finding 6).
      if (source.kind !== "incoming" && window.GLStart && window.GLStart.checkIncoming) {
        setTimeout(() => window.GLStart.checkIncoming(), 0);
      }
    }
  }

  // Unsaved steps the journal applied when this file opened (the event may have gone by before the page knew the document).
  function askRestored(doc) {
    let p;
    try { p = Promise.resolve(invoke("restored")); } catch (_) { return; }
    p.then((n) => {
      if (S.doc !== doc) return;
      if (n > 0) noteRestored(n);
      else if (!S.unsaved) markFile(false); // nothing came back: an old mark for this file is stale
    }, () => { /* no answer: the event may still come */ });
  }

  async function closeDoc() {
    if (saveP) { try { await saveP; } catch (_) { /* shown already */ } }
    closeLocal();
    enterViewer(false);
    $("o_code").textContent = "closed";
    try { await invoke("close_doc"); } catch (_) { /* engine gone */ }
  }

  // The start screen drives the viewer through this (start.js).
  window.GLViewer = {
    open: openFrom,
    close: closeDoc,
    // Back into the viewer for the document that is still open.
    resume: () => { if (S.doc !== null) { enterViewer(true); settle(); return true; } return false; },
    isOpen: () => S.doc !== null,
    current: () => (S.doc === null ? null : { page: S.page, pages: S.pages, recentId: S.recentId, incoming: S.incoming }),
    onExit: (f) => exitHandlers.push(f),
    // After the first Back to the sending app, later exits stay in Greenline (2bf review finding 4).
    clearIncoming: () => { S.incoming = false; },
    // Tool mode (TL.8, TL.9). The adapter: { edit(step) -> Promise<{rev}> (add / change / delete ops), undo(),
    // redo() -> Promise<{rev}>, layer(req) -> Promise<{rgba, w, h, rev} | null> (an empty see-through image, not
    // null, once the last live markup is gone), annots(page) -> Promise<[{id, data}]> (the select tool's hit
    // test), scales() -> Promise<string | null> (TL.10: the file's /GCCData JSON text), allAnnots()? (optional),
    // editable?: false } (see tools.js). Without one the
    // pencil stays hidden. `tools` is the state machine (snapshot(), setTool(), ...); onToolDone(f): Done was tapped.
    setToolBackend: (b) => { toolBackend = b || null; renderTools(); },
    onToolDone: (f) => toolDoneHandlers.push(f),
    tools: tm,
    // Where the view is (a read-only look for tests): the page, CSS px per point, the fit scale, the page point at the centre of the screen, the screen.
    view: () => ({ page: S.page, scale: S.view.s, fit: fitS(), cx: S.view.ox + S.vw / S.view.s / 2, cy: S.view.oy + S.vh / S.view.s / 2, vw: S.vw, vh: S.vh }),
  };

  function openJump() {
    $("jump_n").value = "";
    $("jump_n").max = String(S.pages);
    $("jump").hidden = false;
    showChrome(true);
    $("jump_n").focus();
  }
  function closeJump() {
    $("jump").hidden = true;
    $("jump_n").blur();
    showChrome(true);
  }

  $("v_open").addEventListener("click", () => openFrom({ kind: "picker" }));
  $("v_back").addEventListener("click", () => { if (leaveAsked()) showLeave(); else enterViewer(false); });
  $("v_save").addEventListener("click", () => { requestSave(); });
  $("v_share").addEventListener("click", () => { share(); });
  $("vleave_no").addEventListener("click", () => { hideLeave(); enterViewer(false); });
  // The leave sheet asks "Save a marked copy before leaving?" (only for a file another app sent): its Save saves a copy.
  $("vleave_save").addEventListener("click", () => {
    hideLeave();
    save("copy").then((ok) => { if (ok && !$("viewer").hidden) enterViewer(false); });
  });
  // The save sheet (TL.18)
  $("vchoice_copy").addEventListener("click", () => pickChoice("copy"));
  $("vchoice_into").addEventListener("click", () => pickChoice("into"));
  $("vchoice_save").addEventListener("click", choiceSave);
  $("vchoice_cancel").addEventListener("click", () => closeChoice(null));
  // The password sheet (PW.1)
  $("vpass_open").addEventListener("click", submitPass);
  $("vpass_in").addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); submitPass(); } });
  $("vpass_cancel").addEventListener("click", () => endPass(null));
  $("vpass_show").addEventListener("click", () => { showPassword($("vpass_in").type === "password"); $("vpass_in").focus(); });
  $("v_prev").addEventListener("click", () => goToPage(pageBase() - 1));
  $("v_next").addEventListener("click", () => goToPage(pageBase() + 1));
  $("v_fit").addEventListener("click", () => { goFit(); showChrome(true); });
  $("v_info").addEventListener("click", () => { $("vinfo").classList.toggle("open"); showStats(); showChrome(true); });
  $("pageno").addEventListener("click", openJump);
  $("jump").addEventListener("submit", (e) => {
    e.preventDefault();
    const n = Math.round(+$("jump_n").value);
    closeJump();
    if (n >= 1 && n <= S.pages) goToPage(n - 1);
  });
  $("jump_cancel").addEventListener("click", closeJump);
  $("ov_cancel").addEventListener("click", cancel);
  $("vmsg_retry").addEventListener("click", () => { if (msgRetry) msgRetry(); });
  $("vmsg_act").addEventListener("click", () => { if (msgAct) msgAct(); });
  $("vmsg_close").addEventListener("click", () => { $("vmsg").hidden = true; });
  $("v_tool").addEventListener("click", () => { tm.enter(); });
  $("t_tool").addEventListener("click", () => tm.openSheet(TL.TOOLS[tm.snapshot().tool].family === "measure" ? "measure" : "tool"));
  // Measure (TL.10): between the two tool sheets, the scale list, the calibration length sheet
  $("t_to_measure").addEventListener("click", () => tm.openSheet("measure"));
  $("t_to_markup").addEventListener("click", () => tm.openSheet("tool"));
  // Comments list (TL.11): from either tool sheet; a tap on a row goes to the markup
  $("t_to_comments").addEventListener("click", () => tm.openComments());
  $("t_to_comments_m").addEventListener("click", () => tm.openComments());
  $("tlist").addEventListener("click", (e) => { const b = e.target.closest("button"); if (b) tm.openComment(+b.dataset.i); });
  $("t_to_scale").addEventListener("click", () => tm.openSheet("scale"));
  $("t_chip").addEventListener("click", () => tm.openSheet("scale"));
  $("t_to_calibrate").addEventListener("click", () => { tm.setTool("m-calibrate"); tm.closeSheet(); });
  $("t_more").addEventListener("click", () => {
    const open = $("tscales_imp").hidden;
    $("tscales_imp").hidden = !open;
    $("t_more").setAttribute("aria-expanded", String(open));
    $("t_more").textContent = open ? "Fewer" : "More";
  });
  for (const b of document.querySelectorAll("#tsheet [data-where]")) b.addEventListener("click", () => tm.setScaleWhere(b.dataset.where));
  const calUnit = () => { const c = tm.snapshot().calib; return c ? c.unit : "auto"; };
  $("t_cal").addEventListener("input", () => tm.typeCalibration($("t_cal").value, calUnit()));
  $("t_cal").addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); tm.submitCalibration($("t_cal").value, calUnit()); } });
  for (const b of $("t_cal_units").children) b.addEventListener("click", () => tm.typeCalibration($("t_cal").value, b.dataset.unit));
  $("t_cal_ok").addEventListener("click", () => { tm.submitCalibration($("t_cal").value, calUnit()); });
  $("t_cal_cancel").addEventListener("click", () => tm.cancelCalibration());
  $("t_swatch").addEventListener("click", () => tm.openSheet("swatch"));
  $("t_lock").addEventListener("click", () => tm.setLock(!tm.snapshot().lock));
  $("t_undo").addEventListener("click", () => { tm.undo(); });
  $("t_ctx").addEventListener("click", () => {
    const s = tm.snapshot();
    if (s.canFinish) tm.finish(); else if (s.selected) tm.deleteSelected(); else tm.redo();
  });
  $("t_text").addEventListener("input", () => tm.typeText($("t_text").value));
  $("t_text_ok").addEventListener("click", () => { tm.submitText($("t_text").value); });
  $("t_text_cancel").addEventListener("click", () => tm.cancelText());
  $("t_done").addEventListener("click", () => tm.done());
  // Any touch on the chrome keeps it up a little longer.
  for (const id of ["vbar", "vpill", "vinfo"]) $(id).addEventListener("pointerdown", () => showChrome(true));

  new ResizeObserver(() => {
    if ($("viewer").hidden) return;
    const wasZoomed = zoomed();
    const cx = S.view.ox + S.vw / S.view.s / 2, cy = S.view.oy + S.vh / S.view.s / 2;
    if (!sizeCanvas()) return;
    if (hasPage()) {
      if (!wasZoomed) S.view = fitView();
      else S.view = clampV({ s: S.view.s, ox: cx - S.vw / S.view.s / 2, oy: cy - S.vh / S.view.s / 2 });
    }
    settle();
  }).observe(canvas);
})();
