// Greenline tool mode (tasks TL.8 and TL.9): the state machine behind the pencil, the tool bar, the loupe, the
// shapes being drawn and the markups being edited. No DOM, no timers, no clock of its own: the viewer passes
// pointer events (with a timestamp in ms) and a geometry object, the tests pass fakes. One global, GLTools.
//
//   GLTools.create({ geom, backend }) -> machine
//     geom: { ready() -> bool (the sheet's fit image is in), page() -> int, scale() -> CSS px per page point,
//             size() -> [ptW, ptH], toPage(x, y) -> [X, Y] } (screen CSS px in, page points out, origin top-left;
//             the view is a plain scale and offset, so the machine derives page -> screen from toPage(0, 0);
//             optional, TL.10: pages() -> page count, rot() / pageInfo(page) -> the page's turn / { w, h, rot } for the
//             scale lookup (turn 0 / the page on screen when absent))
//     backend() -> the adapter, or null: { edit(step) -> Promise<{rev}>, undo() / redo() -> Promise<{rev}>,
//             layer(req) -> Promise<{rgba, w, h, rev} | null>, annots(page) -> Promise<[{id, data}]>,
//             scales() -> Promise<string | null> (TL.10: the file's whole /GCCData JSON text, null when it has none),
//             annotIndex(h) -> { stop() } (TL.11, the comments list: streams every markup of the file page by page into
//             h.page(page0, [{id, kind, measure, text, rect}]) then h.done({pages, failed}); h.cancelled() when the engine stopped it
//             (the machine starts it again), h.failed(code) when it could not run; stop() ends the run quietly),
//             allAnnots()? -> Promise<[{page, id, data}]> (optional: a scale change for All sheets looks at every sheet
//             with it, else with annots(page) for each of geom.pages() pages),
//             pageTurn(page)? -> Promise<0 | 90 | 180 | 270> (TL.22: the page's turn from the engine; read once per page,
//             a measurement or a scale change waits for it; absent: turn 0) }.
//             Steps are plain data, the engine API's mirror: { ops: [op, ...] } with op
//               { op: "add", page, name: "", data } | { op: "change", page, id, data } | { op: "delete", page, id }
//               | { op: "set_scales", json } (TL.10: the `scales` object as JSON text; the rest of /GCCData is kept)
//             (id: { name: "gl-..." } for a markup of this session, { obj: N } for one that was in the file;
//             data: { kind, rect, points, ink, color (RGB 0..1), fill, width (page points), opacity, arrow,
//             arrow_start, cloud, text, font_size, measure }). The adapter must not change a step it was given:
//             the pending shape shares its data.
//
// What it does:
// - Tool mode on / off, the current tool (pen is the first), colour, 0/45/90 lock, one open sheet at a time.
// - One finger draws: begin / move / up from the first finger. A second finger within 150 ms cancels the
//   stroke (second() answers "cancel": the viewer then pans and pinches); later than that it answers
//   "ignore" and the stroke goes on. Pen strokes are thinned (0.5 screen px) and capped at 5,000 points.
//   The other tools place a point on LIFT, at the cross of the loupe (which sits above the finger): the cross
//   is the page point under the finger, or that point put on the 0/45/90 lock from the previous point.
// - Markup tools (TL.9): pen (Ink), line, arrow (Line with an arrow head), rect (Square), cloud (Polygon through
//   the four corners, cloud flag), text (FreeText: one tap places it, the text comes from the sheet: typeText /
//   submitText / cancelText; Latin only) and note (Text, a 20 x 20 pt icon with any text). Line width is 3 screen
//   px at the zoom of the moment, converted to page points; the text size is 12 screen px (2..72 pt).
// - The select tool: a tap picks the markup under the finger (hit test on annots(page), reach 24 px, so a touch
//   target is at least 48 px, the newest markup wins). The selection has a move handle of at least 48 x 48 px
//   (selection()): dragging it sends ONE Change step on lift; setColor() with a selection sends one Change for
//   the colour; deleteSelected() sends one Delete. Undo / redo are the engine's (one user action = one step).
// - A shape the user finished stays "pending" (the UI draws it) until a layer of the engine with a revision >=
//   the edit's revision arrives (layerArrived). "Tools are off until the fit image has arrived": ready().
// - Measure (TL.10; the maths is mgeom.js, a port of the desktop's): length (two points), polylength (Finish), area and
//   perimeter (Finish, or a tap on the first point). The number is the desktop's text, written as the markup's text
//   with measure { kind, fmt, size, auto_label: true, group, subject }; a measured length has arrow heads at both ends. The
//   label is 12 screen px converted to page points (2..72). The file's scales are read on entering (scales()); until
//   then a measurement waits. Set scale / Calibrate (chooseScale, submitCalibration; This sheet or All sheets = "*") send
//   ONE step: set_scales plus a Change for each measurement whose label is the app's own number (a hand-typed one stays).
// - Comments list (TL.11): openComments() shows the sheet "comments" and starts the index (backend.annotIndex); comments() is 
//   { rows: [{ kind, text, page }], loading, failed } (page from 1; kind named like the tools, a measurement by its measure,
//   nothing else per row); openComment(i) closes the sheet and asks the viewer to go to the page and centre the markup
//   (geom.goTo(page0, rect)). The run stops when the sheet closes and is started again if the engine cancels it.
// - Back (back()): sheet (the text sheet and the calibration length sheet too), then open shape (placed points, or a selected markup), then tool
//   mode; null after that, so the viewer goes on with zoom, then exits.
//
// Confidentiality: nothing here logs (no console calls); the text a user types stays in the step it is sent in.
(function (root) {
  "use strict";

  const SECOND_FINGER_MS = 150;   // a second finger this soon after the first cancels the stroke
  const MIN_STEP_PX = 0.5;        // pen thinning, screen px
  const MAX_STROKE_POINTS = 5000;
  const MIN_SEP_PX = 2;           // a placed point this close to the last one is the same touch twice: ignored
  const WIDTH_PX = 3;             // stroke width as it looks on screen, at any zoom
  const FONT_SIZE = 12;           // text size as it looks on screen (px), clamped to 2..72 pt on the page
  const FONT_MIN = 2, FONT_MAX = 72;
  const HIT_PX = 24;              // a touch reaches this far from a markup (and the move handle is this much wider)
  const TAP_SLOP_PX = 10;         // a select touch that moves this far is not a tap
  const MOVE_SLOP_PX = 3;         // a drag of the handle under this is not a move
  const NOTE_PT = 20;             // the note icon, page points
  const TEXT_BOX_PX = 200;        // a new text box is this wide on screen
  const MAX_TEXT = 1000;
  const MAX_COMMENTS = 2000;      // rows the comments list keeps
  const MAX_STEPS = 200;          // the engine keeps this many steps of undo
  const NOT_LATIN = "Use a comment for this text";
  const LOUPE = { size: 96, zoom: 3, gap: 80, near: 150, margin: 8 };
  const MEASURE_FMT = "{}";       // the desktop's default number format (units and decimals), stored as JSON text
  const MAX_REAL_M = 1e7;         // the longest real length a calibration takes (desktop: typedNumber(real, 0, 1e7))

  // Markup colours (RGB 0..1, the engine's convention); the first is the default.
  const COLORS = [
    { name: "Red", rgb: [0.86, 0.15, 0.15] },
    { name: "Black", rgb: [0.1, 0.1, 0.1] },
    { name: "Blue", rgb: [0.08, 0.4, 0.75] },
    { name: "Green", rgb: [0.18, 0.49, 0.2] },
    { name: "Orange", rgb: [0.96, 0.49, 0] },
    { name: "Purple", rgb: [0.48, 0.12, 0.64] },
  ];

  // input "stroke": the finger draws. input "points": a point per touch, placed on lift; n points complete
  // the shape (n 0: until Finish, with at least `min`). input "select": a tap picks, a drag of the handle moves.
  // text: the tool asks for text (a sheet) once its point is placed. family decides which picker lists the tool.
  const TOOLS = {
    pen: { label: "Pen", family: "markup", kind: "Ink", input: "stroke" },
    line: { label: "Line", family: "markup", kind: "Line", input: "points", n: 2 },
    arrow: { label: "Arrow", family: "markup", kind: "Line", input: "points", n: 2, arrow: true },
    rect: { label: "Rect", family: "markup", kind: "Square", input: "points", n: 2 },
    cloud: { label: "Cloud", family: "markup", kind: "Polygon", input: "points", n: 2, cloud: true },
    text: { label: "Text", family: "markup", kind: "FreeText", input: "points", n: 1, text: true },
    note: { label: "Note", family: "markup", kind: "Text", input: "points", n: 1, text: true },
    select: { label: "Select", family: "markup", kind: null, input: "select" },
    // The plain multi-point shapes of TL.8 (no number, no picker lists them): the machine's own tests use them.
    polyline: { label: "Polyline", family: "poly", kind: "PolyLine", input: "points", n: 0, min: 2 },
    polygon: { label: "Area", family: "poly", kind: "Polygon", input: "points", n: 0, min: 3 },
    // Measure (TL.10). measure: the desktop's measure kind; subject: its /Subj; closes: a tap on the first point closes it.
    // m-calibrate places two points and opens the length sheet instead of adding anything.
    "m-length": { label: "Length", family: "measure", kind: "Line", input: "points", n: 2, measure: "length", subject: "Length" },
    "m-polylength": { label: "Polylength", family: "measure", kind: "PolyLine", input: "points", n: 0, min: 2, measure: "polylength", subject: "Polylength" },
    "m-area": { label: "Area", family: "measure", kind: "Polygon", input: "points", n: 0, min: 3, measure: "area", subject: "Area", closes: true },
    "m-perimeter": { label: "Perimeter", family: "measure", kind: "Polygon", input: "points", n: 0, min: 3, measure: "perimeter", subject: "Perimeter", closes: true },
    "m-calibrate": { label: "Calibrate", family: "measure", kind: "Line", input: "points", n: 2, calibrate: true },
  };

  // The comments list's names for a markup (the tools' own labels; a measurement is named by its measure).
  const KIND_LABEL = { Ink: "Pen", Line: "Line", Square: "Rect", Polygon: "Shape", PolyLine: "Polyline", FreeText: "Text", Text: "Note" };
  const MEASURE_LABEL = { "measure-length": "Length", "measure-polylength": "Polylength", "measure-area": "Area", "measure-perimeter": "Perimeter" };

  const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
  const clone = (v) => JSON.parse(JSON.stringify(v));

  // Text boxes take Latin text only (owner, 0.2.0): Basic Latin, Latin-1, and the smart punctuation of a phone
  // keyboard that the standard font (WinAnsi) has. Anything else (Arabic, CJK, emoji, Cyrillic ...) is a comment.
  const LATIN_EXTRA = "€‘’‚“”„–—•…™†‡‰‹›ŒœŠšŸŽžƒˆ˜";
  function isLatin(s) {
    for (const ch of String(s)) {
      const c = ch.codePointAt(0);
      if (c === 10 || c === 13 || c === 9) continue;
      if (c >= 0x20 && c <= 0x7e) continue;
      if (c >= 0xa0 && c <= 0xff) continue;
      if (LATIN_EXTRA.indexOf(ch) >= 0) continue;
      return false;
    }
    return true;
  }

  // The loupe's box for a finger at (x, y) in a viewport of vw x vh (CSS px): 96 px, centred 80 px above the
  // finger; within 150 px of the top it goes beside the finger instead (away from the nearer side edge); it
  // always stays 8 px inside the screen. Returns { x, y, cx, cy, size, side } (x, y: top-left).
  function loupePos(x, y, vw, vh) {
    const s = LOUPE.size, h = s / 2, m = LOUPE.margin;
    let cx = x, cy = y - LOUPE.gap, side = "above";
    if (y < LOUPE.near) {
      side = x < vw / 2 ? "right" : "left";
      cx = x + (side === "right" ? LOUPE.gap : -LOUPE.gap);
      cy = y;
    }
    cx = clamp(cx, m + h, Math.max(m + h, vw - m - h));
    cy = clamp(cy, m + h, Math.max(m + h, vh - m - h));
    return { x: cx - h, y: cy - h, cx, cy, size: s, side };
  }

  // `p` put on the nearest of the 0 / 45 / 90 ... degree lines through `prev` (page points). The distance is
  // the finger's reach along that line.
  function lockPoint(prev, p) {
    const dx = p[0] - prev[0], dy = p[1] - prev[1];
    const q = Math.PI / 4, a = Math.round(Math.atan2(dy, dx) / q) * q;
    let ux = Math.cos(a), uy = Math.sin(a);
    if (Math.abs(ux) < 1e-12) ux = 0;
    if (Math.abs(uy) < 1e-12) uy = 0;
    const d = dx * ux + dy * uy;
    return [prev[0] + d * ux, prev[1] + d * uy];
  }

  // ---- geometry of markups (page points)

  function segDist(p, a, b) {
    const dx = b[0] - a[0], dy = b[1] - a[1], l2 = dx * dx + dy * dy;
    const t = l2 ? clamp(((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2, 0, 1) : 0;
    return Math.hypot(p[0] - (a[0] + t * dx), p[1] - (a[1] + t * dy));
  }
  function pathDist(p, pts, close) {
    if (!pts || !pts.length) return Infinity;
    if (pts.length === 1) return Math.hypot(p[0] - pts[0][0], p[1] - pts[0][1]);
    let best = Infinity;
    for (let i = 0; i + 1 < pts.length; i++) best = Math.min(best, segDist(p, pts[i], pts[i + 1]));
    if (close && pts.length > 2) best = Math.min(best, segDist(p, pts[pts.length - 1], pts[0]));
    return best;
  }
  function inPoly(p, pts) {
    let c = false;
    for (let i = 0, j = pts.length - 1; i < pts.length; j = i++) {
      if ((pts[i][1] > p[1]) !== (pts[j][1] > p[1]) &&
          p[0] < (pts[j][0] - pts[i][0]) * (p[1] - pts[i][1]) / (pts[j][1] - pts[i][1]) + pts[i][0]) c = !c;
    }
    return c;
  }
  const rectCorners = (r) => [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]];
  const inRect = (p, r) => p[0] >= r[0] && p[0] <= r[2] && p[1] >= r[1] && p[1] <= r[3];
  const rectDist = (p, r) => Math.hypot(Math.max(r[0] - p[0], 0, p[0] - r[2]), Math.max(r[1] - p[1], 0, p[1] - r[3]));
  const validRect = (r) => Array.isArray(r) && r.length === 4 && r.every(Number.isFinite);

  // The bounding box [x0, y0, x1, y1] of a markup: its rect, or worked out from its points.
  function bboxOf(d) {
    if (validRect(d.rect)) return [Math.min(d.rect[0], d.rect[2]), Math.min(d.rect[1], d.rect[3]), Math.max(d.rect[0], d.rect[2]), Math.max(d.rect[1], d.rect[3])];
    const all = [];
    for (const p of d.points || []) all.push(p);
    for (const s of d.ink || []) for (const p of s) all.push(p);
    if (!all.length) return [0, 0, 0, 0];
    const xs = all.map((p) => p[0]), ys = all.map((p) => p[1]);
    return [Math.min(...xs), Math.min(...ys), Math.max(...xs), Math.max(...ys)];
  }

  // How far page point P is from a markup's drawn shape (0: on it), or Infinity when the kind is not one we edit.
  function hitDist(d, P) {
    const w2 = (+d.width || 0) / 2, less = (v) => Math.max(0, v - w2);
    switch (d.kind) {
      case "Ink": {
        let best = Infinity;
        for (const s of d.ink || []) best = Math.min(best, pathDist(P, s, false));
        return less(best);
      }
      case "Line": case "PolyLine": return less(pathDist(P, d.points, false));
      case "Polygon":
        if (d.fill && d.points && d.points.length > 2 && inPoly(P, d.points)) return 0;
        return less(pathDist(P, d.points, true));
      case "Square":
        if (!validRect(d.rect)) return Infinity;
        if (d.fill && inRect(P, bboxOf(d))) return 0;
        return less(pathDist(P, rectCorners(bboxOf(d)), true));
      case "FreeText": case "Text":
        return validRect(d.rect) ? rectDist(P, bboxOf(d)) : Infinity;
      default: return Infinity;
    }
  }

  // A copy of a markup moved by (dx, dy) page points.
  function translate(d, dx, dy) {
    const o = clone(d);
    if (validRect(o.rect)) o.rect = [o.rect[0] + dx, o.rect[1] + dy, o.rect[2] + dx, o.rect[3] + dy];
    if (o.points) o.points = o.points.map((p) => [p[0] + dx, p[1] + dy]);
    if (o.ink) o.ink = o.ink.map((s) => s.map((p) => [p[0] + dx, p[1] + dy]));
    return o;
  }

  // A text box at page point P: `scale` screen px wide as TEXT_BOX_PX, tall enough for the text (an estimate of
  // the wrapped lines: the engine wraps inside the rect), kept on the page.
  function textRect(P, text, fs, scale, pageW, pageH) {
    const w = Math.min(TEXT_BOX_PX / scale, pageW), per = Math.max(1, Math.floor((w - 4) / (fs * 0.55)));
    let lines = 0;
    for (const para of text.split("\n")) lines += Math.max(1, Math.ceil(para.length / per));
    const h = Math.min(lines * fs * 1.25 + 4, pageH);
    const x0 = clamp(P[0], 0, Math.max(0, pageW - w)), y0 = clamp(P[1], 0, Math.max(0, pageH - h));
    return [x0, y0, x0 + w, y0 + h];
  }

  function create(opts) {
    const geom = opts.geom;
    const backendOf = opts.backend || (() => null);
    const st = {
      on: false, tool: "pen", color: COLORS[0].rgb.slice(), lock: false, sheet: null,
      draft: null,      // { tool, page, pts }: placed points of a shape that is not complete
      selected: null,   // { id, page, data }: the selected markup (select tool); Back deselects it
      text: null,       // { tool, page, pt, value, error, ok }: the text sheet is open for a placed text box / note
      pending: [],      // { id, page, shape (annotation data), rev (null until the edit answered) }
      undoS: [], redoS: [], // steps of the engine's undo log, as this side knows them: { pend }
      liveRev: 0, seq: 0, pickSeq: 0,
      // Measure (TL.10)
      gcc: { scales: {}, viewports: {} }, // the file's scales and detail areas as last read (and as just set)
      scalesOk: false, scalesP: Promise.resolve(), scalesSeq: 0, // the read of them: done? / its promise / which read
      turns: {}, turnP: {}, turnGen: 0, // TL.22: each page's turn as the engine reported it / reads in flight / document
      scaleWhere: "page",   // "page" (This sheet) | "all" (All sheets): for the next scale picked or calibrated
      calib: null,          // { page, a, b, value, unit, ok, read, label, m }: the length sheet of a calibration
      flight: new Set(),    // steps sent whose answer has not come yet (a scale change waits for them)
      scaleJob: Promise.resolve(),
      list: null, indexSeq: 0, // Comments (TL.11): { rows, items, loading, failed } while the sheet is open; which run
    };
    let g = null;       // the gesture of the first finger: { kind, id, t0, ... }
    const subs = [];
    const emit = (ev, d) => { for (const f of subs.slice()) f(ev, d); };
    let idx = null;     // the comments index run: { stop }
    const change = () => { if (st.list && st.sheet !== "comments") stopIndex(); emit("change"); };

    const def = () => TOOLS[st.tool];
    const widthPt = () => WIDTH_PX / geom.scale();
    const dropSelection = () => { st.selected = null; st.pickSeq++; };

    // The page point of a screen point, kept on the page.
    function pagePoint(x, y) {
      const P = geom.toPage(x, y), sz = geom.size();
      return [clamp(P[0], 0, sz[0]), clamp(P[1], 0, sz[1])];
    }
    // Where a placed point would go for a finger at (x, y): the lock applies from the previous point.
    function cross(x, y) {
      let P = pagePoint(x, y);
      if (st.lock && st.draft && st.draft.pts.length) {
        const sz = geom.size(), L = lockPoint(st.draft.pts[st.draft.pts.length - 1], P);
        P = [clamp(L[0], 0, sz[0]), clamp(L[1], 0, sz[1])];
      }
      return P;
    }

    // ---- the file's scales (Measure, TL.10)

    const MG = () => root.GLMGeom;
    const isObj = (v) => !!v && typeof v === "object" && !Array.isArray(v);
    const emptyGcc = () => ({ scales: {}, viewports: {} });
    // TL.22: a page's turn (0 / 90 / 180 / 270) from the engine (backend pageTurn(page), the page's /Rotate), read once
    // per page and document. undefined while not read. An adapter without pageTurn: turn 0 (or geom.rot()), as before.
    const turnOf = (page) => (Object.prototype.hasOwnProperty.call(st.turns, page) ? st.turns[page] : undefined);
    function needTurn(page) {
      if (turnOf(page) !== undefined) return Promise.resolve();
      if (st.turnP[page]) return st.turnP[page];
      const be = backendOf();
      if (!be || !be.pageTurn) { st.turns[page] = page === geom.page() && geom.rot ? geom.rot() : 0; return Promise.resolve(); }
      const gen = st.turnGen;
      let pr;
      try { pr = Promise.resolve(be.pageTurn(page)); } catch (_) { pr = Promise.reject(null); }
      // (a turn the engine could not give counts as 0: the engine has then failed for the edit as well)
      st.turnP[page] = pr.then((r) => { const n = Math.round(Number(r)); return Number.isFinite(n) ? (((n % 360) + 360) % 360) : 0; }, () => 0)
        .then((r) => { if (gen === st.turnGen) { st.turns[page] = r; delete st.turnP[page]; change(); } });
      return st.turnP[page];
    }
    // The page as shown (what the desktop's scale lookup needs): { w, h, rot }. geom.pageInfo(page) may say more; else
    // the page on screen with its turn; another page: its turn only (its size is not known here), null until read.
    function pageInfo(page) {
      if (geom.pageInfo) { const i = geom.pageInfo(page); if (i) return i; }
      const t = turnOf(page);
      if (page !== geom.page()) return t === undefined ? null : { w: NaN, h: NaN, rot: t };
      const sz = geom.size();
      return { w: sz[0], h: sz[1], rot: t !== undefined ? t : (geom.rot ? geom.rot() : 0) };
    }
    // A detail area of `page` drawn at another turn than the page has now: which of its points lie in it needs the
    // page's size (desktop inViewport). Unknown for a page not on screen: its labels are then left as they are.
    function unsureDetails(gcc, page, pg) {
      if (!pg || Number.isFinite(pg.w)) return false;
      const vps = (gcc && gcc.viewports && gcc.viewports[String(page)]) || [];
      return Array.isArray(vps) && vps.some((v) => v && v.scale && v.scale.rot != null && ((((pg.rot - v.scale.rot) % 360) + 360) % 360) !== 0);
    }
    // The scale at a point of a page (desktop PdfDoc.scaleAt): a detail area holding the point, else the page's, else "*".
    function scaleAtPage(page, P, gcc) {
      const pages = [];
      pages[page] = pageInfo(page);
      return MG().scaleAt(gcc || st.gcc, pages, page, P ? P[0] : undefined, P ? P[1] : undefined);
    }
    // Read the file's scales again (on entering tool mode; after an Undo / Redo of a scale step). Until it has answered,
    // a measurement waits (st.scalesOk) rather than being written as paper millimetres.
    function loadScales() {
      const seq = ++st.scalesSeq;
      const be = backendOf();
      if (!be || !be.scales) { st.gcc = emptyGcc(); st.scalesOk = true; st.scalesP = Promise.resolve(); return st.scalesP; }
      st.scalesOk = false;
      const parse = (text) => {
        try {
          const o = JSON.parse(text);
          return { scales: isObj(o && o.scales) ? o.scales : {}, viewports: isObj(o && o.viewports) ? o.viewports : {} };
        } catch (_) { return emptyGcc(); }
      };
      st.scalesP = new Promise((res) => {
        let pr;
        try { pr = Promise.resolve(be.scales()); } catch (_) { pr = Promise.reject(null); }
        pr.then((text) => parse(text), () => emptyGcc()).then((g) => {
          if (seq === st.scalesSeq) { st.gcc = g; st.scalesOk = true; change(); }
          res();
        });
      });
      return st.scalesP;
    }

    // The number a measure tool writes for `pts` on `page`.
    const measureText = (d, page, pts) => MG().measureValue(d.measure, pts, scaleAtPage(page, pts[0]), JSON.parse(MEASURE_FMT));

    // The annotation data of the current tool through `pts` (page points) on `page`.
    function buildData(d, pts, page) {
      const xs = pts.map((p) => p[0]), ys = pts.map((p) => p[1]);
      const out = {
        kind: d.kind, rect: [Math.min(...xs), Math.min(...ys), Math.max(...xs), Math.max(...ys)],
        points: [], ink: [], color: st.color.slice(), fill: null, width: widthPt(), opacity: 1,
        arrow: !!d.arrow, arrow_start: false, cloud: !!d.cloud, text: "", font_size: FONT_SIZE, measure: null,
      };
      const r = out.rect;
      if (d.kind === "Ink") out.ink = [pts.map((p) => p.slice())];
      else if (d.cloud) out.points = pts.length < 2 ? [pts[0].slice()] : [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]];
      else if (d.kind !== "Square") out.points = pts.map((p) => p.slice());
      if (d.measure) {
        // the label: 12 pt as it looks at this zoom (page points, 2..72), the number the desktop would write
        const size = clamp(FONT_SIZE / geom.scale(), FONT_MIN, FONT_MAX);
        out.text = pts.length >= 2 ? measureText(d, page === undefined ? geom.page() : page, pts) : ""; // (one point: nothing to measure yet)
        out.font_size = size;
        out.arrow = out.arrow_start = d.measure === "length"; // a measured length has arrow heads at both ends
        out.measure = { kind: "measure-" + d.measure, fmt: MEASURE_FMT, size, auto_label: true, group: "", subject: d.subject };
      }
      return out;
    }

    // ---- sending steps, undo / redo (the backend does the work, the pending shape bridges the gap)

    // One user action, one step. `shape`: what the UI draws until the engine's layer holds it (null: nothing, a
    // delete). `rollback`: puts the UI's own state back when the engine refuses. `meta.scales`: the step changes the
    // file's scales (an Undo or Redo of it reads them again). Returns a promise of true (the engine took it) or false.
    function send(ops, page, shape, rollback, meta) {
      const pend = shape ? { id: ++st.seq, page, shape, rev: null } : null;
      const entry = { pend, scales: !!(meta && meta.scales) };
      if (pend) st.pending.push(pend);
      st.undoS.push(entry);
      if (st.undoS.length > MAX_STEPS) st.undoS.shift();
      st.redoS = [];
      change();
      const be = backendOf();
      const fail = (e) => {
        if (pend) { const i = st.pending.indexOf(pend); if (i >= 0) st.pending.splice(i, 1); }
        const j = st.undoS.indexOf(entry);
        if (j >= 0) st.undoS.splice(j, 1);
        if (rollback) rollback();
        emit("failed", { code: e && e.code ? String(e.code) : "EditFailed" });
        change();
      };
      if (!be || !be.edit) { fail(null); return Promise.resolve(false); }
      let p;
      try { p = Promise.resolve(be.edit({ ops })); } catch (e) { fail(e); return Promise.resolve(false); }
      const done = p.then((r) => {
        if (!r || !Number.isFinite(r.rev)) { fail(null); return false; }
        if (pend) pend.rev = r.rev;
        st.liveRev = Math.max(st.liveRev, r.rev);
        emit("edited", { rev: r.rev });
        change();
        return true;
      }, (e) => { fail(e); return false; });
      st.flight.add(done);
      done.then(() => { st.flight.delete(done); }, (e) => { st.flight.delete(done); throw e; }); // (as before: a throwing listener stays loud)
      return done;
    }

    const commit = (data, page) => send([{ op: "add", page, name: "", data }], page, data);

    function undo() {
      if (st.draft && st.draft.pts.length) {
        st.draft.pts.pop();
        if (!st.draft.pts.length) st.draft = null;
        change();
        return Promise.resolve(true);
      }
      const be = backendOf();
      if (!st.undoS.length || !be || !be.undo) return Promise.resolve(false);
      const e = st.undoS.pop();
      st.redoS.push(e);
      if (e.pend) { const i = st.pending.indexOf(e.pend); if (i >= 0) st.pending.splice(i, 1); } // it goes at once
      dropSelection();
      change();
      return Promise.resolve(be.undo()).then((r) => {
        if (r && Number.isFinite(r.rev)) st.liveRev = Math.max(st.liveRev, r.rev);
        if (e.scales) loadScales(); // the file's scales are what they were: read them again
        emit("edited", { rev: st.liveRev });
        change();
        return true;
      }, (err) => {
        const i = st.redoS.lastIndexOf(e);
        if (i >= 0) st.redoS.splice(i, 1);
        st.undoS.push(e);
        if (e.pend) st.pending.push(e.pend);
        emit("failed", { code: err && err.code ? String(err.code) : "EditFailed" });
        change();
        return false;
      });
    }

    function redo() {
      const be = backendOf();
      if (!st.redoS.length || !be || !be.redo) return Promise.resolve(false);
      const e = st.redoS.pop();
      st.undoS.push(e);
      dropSelection();
      change();
      return Promise.resolve(be.redo()).then((r) => {
        if (r && Number.isFinite(r.rev)) st.liveRev = Math.max(st.liveRev, r.rev);
        if (e.scales) loadScales();
        emit("edited", { rev: st.liveRev });
        change();
        return true;
      }, (err) => {
        const i = st.undoS.lastIndexOf(e);
        if (i >= 0) st.undoS.splice(i, 1);
        st.redoS.push(e);
        emit("failed", { code: err && err.code ? String(err.code) : "EditFailed" });
        change();
        return false;
      });
    }

    // A layer of the engine for `page` at revision `rev` is on screen: shapes whose edit it contains go.
    function layerArrived(page, rev) {
      const n = st.pending.length;
      st.pending = st.pending.filter((e) => !(e.page === page && e.rev !== null && e.rev <= rev));
      if (st.pending.length !== n) change();
      return n - st.pending.length;
    }

    // ---- placing points

    const canFinish = () => !!(st.draft && def().input === "points" && def().n === 0 && st.draft.pts.length >= def().min);

    // A finished shape (`dr`: { tool, page, pts }): the text sheet, the length sheet of a calibration, or the step. A
    // measurement waits until the file's scales have been read (else it would be written as paper millimetres).
    function complete(dr) {
      const d = TOOLS[dr.tool];
      if (d.text) { startText(dr); return; }
      if (d.calibrate) { startCalibration(dr); return; }
      // (and until the page's turn is known: a ky scale or a detail area depends on it, TL.22)
      if (d.measure) {
        const tp = needTurn(dr.page); // (known at once with an adapter that has no pageTurn)
        if (!st.scalesOk || turnOf(dr.page) === undefined) {
          Promise.all([st.scalesP, tp]).then(() => commit(buildData(d, dr.pts, dr.page), dr.page));
          return;
        }
      }
      commit(buildData(d, dr.pts, dr.page), dr.page);
    }

    // `P`: the point to place; `raw`: the page point under the finger (P put on the 0/45/90 lock may differ from it).
    function place(P, raw) {
      const d = def();
      if (!st.draft) st.draft = { tool: st.tool, page: geom.page(), pts: [] };
      const pts = st.draft.pts, last = pts[pts.length - 1];
      // an area / perimeter is closed by a tap on its first point (24 px reach); with fewer than three points that tap
      // does nothing
      if (d.closes && pts.length >= 2) {
        const first = pts[0], near = (Q) => !!Q && Math.hypot(Q[0] - first[0], Q[1] - first[1]) * geom.scale() <= HIT_PX;
        if (near(P) || near(raw)) {
          if (pts.length < d.min) return "ignored";
          const dr = st.draft;
          st.draft = null;
          complete(dr);
          return "done";
        }
      }
      if (last && Math.hypot(P[0] - last[0], P[1] - last[1]) * geom.scale() < MIN_SEP_PX) return "ignored";
      pts.push(P);
      if (d.n && pts.length >= d.n) {
        const dr = st.draft;
        st.draft = null;
        complete(dr);
        return "done";
      }
      change();
      return "placed";
    }

    function finish() {
      if (!canFinish()) return false;
      const dr = st.draft;
      st.draft = null;
      complete(dr);
      return true;
    }

    // ---- calibrate: two points on a known dimension, then its real length

    function startCalibration(dr) {
      st.sheet = null;
      st.calib = { page: dr.page, a: dr.pts[0].slice(), b: dr.pts[1].slice(), value: "", unit: "auto", ok: false, read: "", label: "", m: 0 };
      change();
    }

    // What `value` would be as the real length of the marked line (unit: "auto" | "m" | "mm"; with a unit a plain number
    // takes it, "auto" reads a bare whole number of 100 or more as mm). Returns ok; the sheet's state follows.
    function typeCalibration(value, unit) {
      const c = st.calib;
      if (!c) return false;
      const u = unit === "m" || unit === "mm" ? unit : "auto";
      const raw = String(value === null || value === undefined ? "" : value).trim();
      const text = u !== "auto" && /^[\d.,]+$/.test(raw) ? raw + u : raw;
      const r = MG().parseTypedLength(text, false);
      const good = !!r && r.m > 0 && r.m <= MAX_REAL_M && MG().dist(c.a, c.b) > 0;
      c.value = raw; c.unit = u;
      c.ok = good; c.read = good ? r.read : ""; c.m = good ? r.m : 0;
      c.label = good ? MG().scaleFromCalibration(c.a, c.b, r.m, "m").label : "";
      change();
      return good;
    }

    // Set the scale from the typed length for This sheet / All sheets (setScaleWhere). Resolves like chooseScale; null when
    // the length is not usable (the sheet stays open).
    function submitCalibration(value, unit) {
      if (!st.calib) return Promise.resolve(null);
      if (!typeCalibration(value, unit)) return Promise.resolve(null);
      const c = st.calib;
      st.calib = null;
      const pick = MG().scaleFromCalibration(c.a, c.b, c.m, "m");
      return applyScale(pick, st.scaleWhere, c.page);
    }

    function cancelCalibration() {
      if (!st.calib) return;
      st.calib = null;
      change();
    }

    // ---- setting the scale (the standard list, or a calibration)

    // Every markup of the pages a scale change can touch ({ page, id, data }). One page, or all of them: the engine's
    // allAnnots() when the adapter has it, else its annots(page) for each page.
    async function annotsOfPages(page, all) {
      const be = backendOf();
      if (!be || !be.annots) return [];
      if (all && be.allAnnots) return (await be.allAnnots()) || [];
      const pages = [];
      if (all && geom.pages) for (let i = 0, n = geom.pages(); i < n; i++) pages.push(i);
      else pages.push(page); // (an adapter without a page count: the sheet on screen only)
      const out = [];
      for (const p of pages) {
        for (const a of (await be.annots(p)) || []) if (a && a.data && a.id) out.push({ page: p, id: a.id, data: a.data });
      }
      return out;
    }

    // The Change data of a measurement whose label is the app's own number, worked out at the file's scales `gcc`; null
    // when it stays (a number typed by hand, a count mark, nothing to measure, or the same number). The app's own number: the
    // file says so (/GCCLabel /auto) or - a markup from before that mark, or one the desktop never marked - the label is the
    // number the shape gave at the scales `was` (before the change), to its last digit (desktop relabel.ts:36-44 isAutoLabel,
    // used by Dialogs.tsx:270; the desktop reads "no key" and "a key that is not /auto" alike, and so does auto_label: false).
    function renumbered(a, gcc, was) {
      const d = a.data, md = d.measure;
      if (!md || md.kind === "measure-count") return null;
      if (typeof d.text !== "string" || !d.text.trim()) return null;
      const pts = d.points;
      if (!Array.isArray(pts) || !pts.length) return null;
      if (unsureDetails(gcc, a.page, pageInfo(a.page))) return null; // (TL.22: kept rather than maybe wrong)
      const fmt = MG().parseFmt(md.fmt);
      const now = MG().measureValue(md.kind, pts, scaleAtPage(a.page, pts[0], gcc), fmt);
      if (!now || now === d.text.trim()) return null;
      if (!md.auto_label && !(was && MG().sameMeasure(d.text, MG().measureValue(md.kind, pts, scaleAtPage(a.page, pts[0], was), fmt)))) return null;
      const nd = clone(d);
      nd.text = now;
      nd.measure.auto_label = true;
      return nd;
    }

    // Set `pick` ({ k, label, imperial? }) as the scale of `page` (where "page") or of every sheet ("all": the star alone,
    // the sheets' own scales go, as on the desktop). The new scale shows at once; ONE step carries set_scales and a Change
    // per auto-labelled measurement whose number is now different (a hand-typed label stays). Resolves to how many were
    // renumbered, or null when the engine refused (the old scale is back).
    function applyScale(pick, where, page) {
      page = page === undefined ? geom.page() : page;
      // (the file's scales are still being read: that answer must not land on top of this one)
      // (nor before the page's turn is known: the scale keeps the turn it was set at, TL.22)
      const tp = needTurn(page);
      if (!st.scalesOk || turnOf(page) === undefined) return Promise.all([st.scalesP, tp]).then(() => applyScaleNow(pick, where, page));
      return applyScaleNow(pick, where, page);
    }
    function applyScaleNow(pick, where, page) {
      const all = where === "all";
      const before = st.gcc;
      const scales = all ? {} : Object.assign({}, before.scales);
      const entry = { k: pick.k, label: pick.label };
      if (pick.imperial) entry.imperial = true;
      const pg = pageInfo(page);
      entry.rot = pg && Number.isFinite(pg.rot) ? pg.rot : 0; // the page's turn when it was set (desktop applyScale)
      scales[all ? "*" : String(page)] = entry;
      const after = Object.assign({}, before, { scales });
      st.gcc = after;
      change();
      const undoShow = () => { if (st.gcc === after) { st.gcc = before; change(); } };
      const job = st.scaleJob.then(async () => {
        try {
          // (steps still on their way: their markups have to be in the engine before they are looked at)
          await Promise.all(Array.from(st.flight).map((f) => f.catch(() => false)));
          const ops = [{ op: "set_scales", json: JSON.stringify(scales) }];
          const list = await annotsOfPages(page, all);
          // every sheet's own turn (TL.22): read before its labels are worked out
          await Promise.all(Array.from(new Set(list.map((a) => a.page))).map(needTurn));
          for (const a of list) {
            const nd = renumbered(a, after, before);
            if (nd) ops.push({ op: "change", page: a.page, id: a.id, data: nd });
          }
          const took = await send(ops, page, null, undoShow, { scales: true });
          return took ? ops.length - 1 : null;
        } catch (_) {
          undoShow();
          emit("failed", { code: "EditFailed" });
          return null;
        }
      });
      st.scaleJob = job;
      return job;
    }

    function chooseScale(pick) {
      if (!pick || !(pick.k > 0) || typeof pick.label !== "string") return Promise.resolve(null);
      return applyScale({ k: pick.k, label: pick.label, imperial: !!pick.imperial }, st.scaleWhere);
    }
    function setScaleWhere(w) { st.scaleWhere = w === "all" ? "all" : "page"; change(); }

    // ---- text for a text box or a note (the sheet is the viewer's; the state is here)

    function startText(dr) {
      st.sheet = null;
      st.text = { tool: dr.tool, page: dr.page, pt: dr.pts[0].slice(), value: "", error: "", ok: false };
      change();
    }

    // What `value` would be as the text of the open text box / note: { text, ok, error }. A text box takes Latin
    // only; a note (a comment) takes any text. Blank is not sendable.
    function checkText(value) {
      let s = String(value === null || value === undefined ? "" : value).replace(/\r\n?/g, "\n");
      try { s = s.normalize("NFC"); } catch (_) { /* keep as typed */ }
      if (s.length > MAX_TEXT) s = s.slice(0, MAX_TEXT);
      const blank = s.trim() === "";
      const error = !blank && st.text && st.text.tool === "text" && !isLatin(s) ? NOT_LATIN : "";
      return { text: s, ok: !blank && !error, error };
    }

    // The sheet's text changed: validate it (the line "Use a comment for this text" for a text box that is not Latin).
    function typeText(value) {
      if (!st.text) return false;
      const r = checkText(value);
      st.text.value = r.text; st.text.error = r.error; st.text.ok = r.ok;
      change();
      return r.ok;
    }

    // Add: sends the FreeText / Text step when the text is fine; { ok, error } either way, the sheet stays open
    // when it is not.
    function submitText(value) {
      if (!st.text) return { ok: false, error: "" };
      typeText(value);
      const t = st.text;
      if (!t.ok) return { ok: false, error: t.error };
      st.text = null;
      const sz = geom.size(), sc = geom.scale();
      const fs = clamp(FONT_SIZE / sc, FONT_MIN, FONT_MAX);
      let rect;
      if (t.tool === "note") {
        const x0 = clamp(t.pt[0], 0, Math.max(0, sz[0] - NOTE_PT)), y0 = clamp(t.pt[1], 0, Math.max(0, sz[1] - NOTE_PT));
        rect = [x0, y0, x0 + NOTE_PT, y0 + NOTE_PT];
      } else {
        rect = textRect(t.pt, t.value, fs, sc, sz[0], sz[1]);
      }
      commit({
        kind: TOOLS[t.tool].kind, rect, points: [], ink: [], color: st.color.slice(), fill: null, width: 0, opacity: 1,
        arrow: false, arrow_start: false, cloud: false, text: t.value, font_size: fs, measure: null,
      }, t.page);
      return { ok: true, error: "" };
    }

    function cancelText() {
      if (!st.text) return;
      st.text = null;
      change();
    }

    // ---- selecting, moving, recolouring, deleting

    // The selected markup's box and handles, in screen px (follows the finger while it is dragged), or null.
    function selection() {
      const s = st.selected;
      if (!s || s.page !== geom.page()) return null;
      const d = g && g.kind === "move" && g.moved ? translate(s.data, g.dx, g.dy) : s.data;
      const bb = bboxOf(d), o = geom.toPage(0, 0), sc = geom.scale();
      const b = [(bb[0] - o[0]) * sc, (bb[1] - o[1]) * sc, (bb[2] - o[0]) * sc, (bb[3] - o[1]) * sc];
      return {
        page: s.page, kind: d.kind, box: b,
        handles: [{ kind: "move", x: b[0] - HIT_PX, y: b[1] - HIT_PX, w: b[2] - b[0] + 2 * HIT_PX, h: b[3] - b[1] + 2 * HIT_PX }],
      };
    }

    // A tap at page point P: ask the engine for the page's markups and select the one under the finger.
    function pick(page, P) {
      const be = backendOf();
      if (!be || !be.annots) return;
      const seq = ++st.pickSeq, tol = HIT_PX / geom.scale();
      let pr;
      try { pr = Promise.resolve(be.annots(page)); } catch (_) { return; }
      pr.then((list) => {
        if (seq !== st.pickSeq || !st.on || geom.page() !== page) return;
        let best = null, bd = Infinity;
        for (const a of Array.isArray(list) ? list : []) {
          if (!a || !a.data || !a.id) continue;
          const dist = hitDist(a.data, P);
          if (dist <= tol && dist <= bd) { best = a; bd = dist; } // the later one (painted on top) wins a tie
        }
        st.selected = best ? { id: clone(best.id), page, data: clone(best.data) } : null;
        change();
      }, () => { /* no list: nothing is selected */ });
    }

    // The selected markup in a new state: one Change step, the UI shows `data` until the engine's layer has it.
    function changeSelected(data) {
      const s = st.selected;
      st.selected = { id: s.id, page: s.page, data };
      send([{ op: "change", page: s.page, id: s.id, data }], s.page, data, () => {
        if (st.selected && st.selected.id === s.id) st.selected = { id: s.id, page: s.page, data: s.data };
      });
    }

    // One Delete step for the selected markup. False when nothing is selected.
    function deleteSelected() {
      const s = st.selected;
      if (!s || g) return false;
      dropSelection();
      send([{ op: "delete", page: s.page, id: s.id }], s.page, null);
      return true;
    }

    // ---- gestures (first finger; the viewer keeps the view gestures for everything else)

    // The first finger went down at (x, y). True: it draws (stroke or point) or selects / moves. False: not this
    // touch (tool mode off, tools not ready, a sheet open, or the touch only closed a sheet): the viewer pans.
    function begin(id, x, y, t) {
      if (!st.on || g) return false;
      if (st.text || st.calib) return false;
      if (st.sheet) { st.sheet = null; change(); return false; }
      if (!geom.ready()) return false;
      const d = def();
      if (d.input === "stroke") {
        g = { kind: "stroke", id, t0: t, pts: [pagePoint(x, y)], last: [x, y], page: geom.page() };
      } else if (d.input === "select") {
        const sel = selection(), h = sel && sel.handles[0];
        if (h && x >= h.x && x <= h.x + h.w && y >= h.y && y <= h.y + h.h) {
          g = { kind: "move", id, t0: t, start: [x, y], sel: st.selected, moved: false, dx: 0, dy: 0 };
        } else {
          g = { kind: "tap", id, t0: t, start: [x, y], P: pagePoint(x, y), page: geom.page(), moved: false };
        }
      } else {
        g = { kind: "point", id, t0: t, finger: [x, y], cross: cross(x, y) };
      }
      change();
      return true;
    }

    function move(id, x, y) {
      if (!g || id !== g.id) return false;
      if (g.kind === "stroke") {
        if (g.pts.length < MAX_STROKE_POINTS - 1 && Math.hypot(x - g.last[0], y - g.last[1]) >= MIN_STEP_PX) {
          g.pts.push(pagePoint(x, y));
          g.last = [x, y];
        }
      } else if (g.kind === "move") {
        if (!g.moved && Math.hypot(x - g.start[0], y - g.start[1]) < MOVE_SLOP_PX) return true;
        g.moved = true;
        const sc = geom.scale(), sz = geom.size(), bb = bboxOf(g.sel.data);
        // the markup stays on the page
        const lim = (v, lo, hi, W) => (W - hi < -lo ? 0 : clamp(v, -lo, W - hi));
        g.dx = lim((x - g.start[0]) / sc, bb[0], bb[2], sz[0]);
        g.dy = lim((y - g.start[1]) / sc, bb[1], bb[3], sz[1]);
      } else if (g.kind === "tap") {
        if (Math.hypot(x - g.start[0], y - g.start[1]) >= TAP_SLOP_PX) g.moved = true;
      } else {
        g.finger = [x, y];
        g.cross = cross(x, y);
      }
      return true;
    }

    // A second finger went down. "cancel": within 150 ms of the first, the stroke is dropped and the fingers
    // pan and pinch. "ignore": later, the stroke goes on and the extra finger does nothing.
    function second(id, t) {
      if (!g) return "pan";
      if (t - g.t0 <= SECOND_FINGER_MS) { g = null; change(); return "cancel"; }
      return "ignore";
    }

    // The drawing finger lifted at (x, y). Returns "stroke" | "placed" | "done" | "ignored" | "tap" | "moved" | "none".
    function up(id, x, y) {
      if (!g || id !== g.id) return "none";
      const k = g;
      g = null;
      let r = "none";
      if (k.kind === "stroke") {
        if (k.pts.length < MAX_STROKE_POINTS && (x !== k.last[0] || y !== k.last[1])) k.pts.push(pagePoint(x, y));
        if (k.pts.length >= 2) { commit(buildData(def(), k.pts), k.page); r = "stroke"; }
      } else if (k.kind === "move") {
        if (k.moved && (Math.abs(k.dx) > 1e-9 || Math.abs(k.dy) > 1e-9)) {
          changeSelected(translate(k.sel.data, k.dx, k.dy));
          r = "moved";
        }
      } else if (k.kind === "tap") {
        if (!k.moved) { pick(k.page, k.P); r = "tap"; }
      } else {
        r = place(k.cross, pagePoint(k.finger[0], k.finger[1]));
      }
      change();
      return r;
    }

    // The touch was taken away (pointercancel): nothing is drawn, placed or moved.
    function abort() {
      if (!g) return;
      g = null;
      change();
    }

    // ---- what the viewer draws now

    // The shape being drawn (pen: the live stroke; point tools: the placed points through the cross; select: the
    // markup being dragged, moved), as annotation data, or null.
    function preview() {
      if (st.calib) return buildData(TOOLS["m-calibrate"], [st.calib.a, st.calib.b], st.calib.page); // the marked line stays up
      if (g && g.kind === "stroke") return buildData(def(), g.pts);
      if (g && g.kind === "move") return g.moved ? translate(g.sel.data, g.dx, g.dy) : null;
      const d = def();
      if (d.input !== "points" || d.text) return null;
      const pts = st.draft ? st.draft.pts.map((p) => p.slice()) : [];
      if (g && g.kind === "point") pts.push(g.cross);
      return pts.length ? buildData(d, pts, st.draft ? st.draft.page : geom.page()) : null;
    }

    // The loupe while a point is being placed: { pos (loupePos), cross (page point), finger (screen) }, or null.
    function loupe() {
      if (!g || g.kind !== "point") return null;
      return { pos: loupePos(g.finger[0], g.finger[1], opts.viewW ? opts.viewW() : 1e9, opts.viewH ? opts.viewH() : 1e9), cross: g.cross.slice(), finger: g.finger.slice() };
    }

    // ---- the comments list (TL.11)

    function stopIndex() {
      const i = idx;
      idx = null; st.list = null; st.indexSeq++;
      try { if (i && i.stop) i.stop(); } catch (_) { /* gone already */ }
    }
    // Start (or start again) the index of every markup of the file; rows arrive page by page.
    function startIndex() {
      const be = backendOf();
      const old = idx;
      idx = null;
      try { if (old && old.stop) old.stop(); } catch (_) { /* gone already */ }
      const seq = ++st.indexSeq;
      const list = st.list = { rows: [], items: [], loading: true, failed: false };
      const cur = () => seq === st.indexSeq && st.list === list;
      const fail = () => { list.loading = false; list.failed = true; change(); };
      const h = {
        page(page, items) {
          if (!cur()) return;
          for (const it of Array.isArray(items) ? items : []) {
            if (!it || list.rows.length >= MAX_COMMENTS) continue;
            // (the desktop writes a /GCCKind on its text boxes, clouds and typewriter lines too: no measurements; TL.14-F4)
            const kind = /^measure-/.test(it.measure || "") ? (MEASURE_LABEL[it.measure] || "Measure") : it.measure === "cloud" ? "Cloud" : (KIND_LABEL[it.kind] || "Markup");
            list.rows.push({ kind, text: typeof it.text === "string" ? it.text : "", page: page + 1 });
            list.items.push({ page, rect: validRect(it.rect) ? it.rect.slice() : [0, 0, 0, 0] });
          }
          change();
        },
        done() { if (cur()) { list.loading = false; change(); } },
        cancelled() { if (cur()) { startIndex(); change(); } }, // the engine stopped it (a page change cancels everything): again
        failed() { if (cur()) fail(); },
      };
      try { idx = be.annotIndex(h) || {}; } catch (_) { fail(); }
    }
    // Show the list of comments and measurements. False outside tool mode, with a sheet in the way, or without an index.
    function openComments() {
      if (!st.on || st.text || st.calib) return false;
      const be = backendOf();
      if (!be || !be.annotIndex) return false;
      if (st.sheet === "comments") { st.sheet = null; change(); return true; }
      st.sheet = "comments";
      startIndex();
      change();
      return true;
    }
    // A tap on row `i`: the sheet closes and the viewer goes to the page, centring the markup.
    function openComment(i) {
      const it = st.list && st.list.items[i];
      if (!it) return false;
      st.sheet = null;
      change();
      if (geom.goTo) geom.goTo(it.page, it.rect.slice());
      return true;
    }
    // { rows: [{ kind, text, page }], loading, failed } while the list is open, else null. (The rows are the live array.)
    const comments = () => (st.list ? { rows: st.list.rows, loading: st.list.loading, failed: st.list.failed } : null);
    // ---- mode, sheets, Back

    function enter() {
      if (st.on || !geom.ready()) return false;
      st.on = true;
      loadScales(); // the file's scales, for the measure tools and the chip
      needTurn(geom.page()); // and the sheet's turn (TL.22)
      change();
      return true;
    }
    function exit() {
      if (!st.on && !st.sheet && !st.draft && !st.text && !st.calib && !g) return;
      st.on = false; st.sheet = null; st.draft = null; st.text = null; st.calib = null; g = null;
      dropSelection();
      change();
    }
    function done() { exit(); emit("done"); }
    function setTool(id) {
      if (!TOOLS[id] || g) return false;
      if (st.draft && st.draft.tool !== id) st.draft = null;
      if (id !== "select") dropSelection();
      st.text = null; st.calib = null;
      st.tool = id;
      change();
      return true;
    }
    // With a markup selected, a colour is also a Change step for it (and the colour of the next shape).
    function setColor(rgb) {
      st.color = rgb.slice();
      const s = st.selected;
      if (s && !g && s.page === geom.page() && Array.isArray(s.data.color) && s.data.color.join() !== rgb.join()) {
        const nd = clone(s.data);
        nd.color = rgb.slice();
        changeSelected(nd);
        return;
      }
      change();
    }
    function setLock(b) { st.lock = !!b; change(); }
    function openSheet(name) { if (st.text || st.calib) return; st.sheet = st.sheet === name ? null : name; change(); }
    function closeSheet() { if (st.sheet) { st.sheet = null; change(); } }

    // Android Back: closes the topmost thing. Returns "sheet" | "shape" | "tool" or null (nothing of ours).
    function back() {
      if (!st.on) return null;
      if (st.text) { st.text = null; change(); return "sheet"; }
      if (st.calib) { st.calib = null; change(); return "sheet"; }
      if (st.sheet) { st.sheet = null; change(); return "sheet"; }
      if (st.draft || st.selected !== null) { st.draft = null; dropSelection(); change(); return "shape"; }
      exit();
      return "tool";
    }

    // The page on screen changed: the open shape, a finger in progress and any sheet belong to the old page.
    function pageChanged() {
      if (st.on) needTurn(geom.page()); // (the new sheet's turn, for the chip and the measure tools: TL.22)
      if (!st.draft && !g && st.selected === null && !st.sheet && !st.text && !st.calib) return;
      st.draft = null; st.sheet = null; st.text = null; st.calib = null; g = null;
      dropSelection();
      change();
    }

    // A new document (or none): everything goes.
    function reset() {
      stopIndex();
      st.on = false; st.sheet = null; st.draft = null; st.text = null; st.calib = null; st.pending = [];
      st.liveRev = 0; st.undoS = []; st.redoS = []; g = null;
      st.gcc = emptyGcc(); st.scalesOk = false; st.scalesSeq++; st.scalesP = Promise.resolve(); st.scaleWhere = "page";
      st.turns = {}; st.turnP = {}; st.turnGen++;
      dropSelection();
      change();
    }

    function snapshot() {
      return {
        on: st.on, tool: st.tool, color: st.color.slice(), lock: st.lock, sheet: st.sheet,
        drawing: !!g, draft: st.draft ? { tool: st.draft.tool, page: st.draft.page, pts: st.draft.pts.map((p) => p.slice()) } : null,
        pending: st.pending.length, liveRev: st.liveRev,
        selected: st.selected ? { id: clone(st.selected.id), page: st.selected.page, kind: st.selected.data.kind, color: (st.selected.data.color || []).slice() } : null,
        text: st.text ? { tool: st.text.tool, page: st.text.page, pt: st.text.pt.slice(), error: st.text.error, ok: st.text.ok } : null,
        canUndo: !!(st.draft && st.draft.pts.length) || st.undoS.length > 0, canRedo: st.redoS.length > 0, canFinish: canFinish(),
        ready: geom.ready(),
        // Measure: is the tool a measure one; the scale of the sheet on screen (text: "1:100", "X 1:100 · Y 1:50", or ""
        // when it has none: the chip then says "Set scale"); This sheet / All sheets; the length sheet of a calibration.
        measure: !!(def().measure || def().calibrate),
        scale: scaleChip(),
        scaleWhere: st.scaleWhere,
        calib: st.calib ? {
          page: st.calib.page, paperMm: MG().dist(st.calib.a, st.calib.b) / 72 * 25.4, value: st.calib.value, unit: st.calib.unit,
          ok: st.calib.ok, read: st.calib.read, label: st.calib.label,
        } : null,
      };
    }
    function scaleChip() {
      if (!MG()) return { has: false, text: "", label: "" };
      const s = scaleAtPage(geom.page());
      return { has: !!s, text: s ? MG().scaleText(s) : "", label: s ? s.label : "" };
    }

    return {
      subscribe: (f) => { subs.push(f); },
      snapshot, isOn: () => st.on, liveRev: () => st.liveRev, pending: () => st.pending,
      // Steps the journal brought back are live in the engine although this side sent none: from now on the viewer asks for
      // the engine's layer (TL.14-F1: they were restored but not drawn until the next edit).
      restored: () => { st.liveRev = Math.max(st.liveRev, 1); },
      enter, exit, done, setTool, setColor, setLock, openSheet, closeSheet, back, pageChanged, reset,
      begin, move, second, up, abort, finish, undo, redo, layerArrived, preview, loupe,
      selection, deleteSelected, typeText, submitText, cancelText,
      // Measure (TL.10)
      scalesLoaded: () => st.scalesP, chooseScale, setScaleWhere, typeCalibration, submitCalibration, cancelCalibration,
      // Comments list (TL.11)
      openComments, openComment, comments,
    };
  }

  root.GLTools = { create, loupePos, lockPoint, TOOLS, COLORS, LOUPE, SECOND_FINGER_MS, WIDTH_PX, HIT_PX, NOT_LATIN, isLatin };
})(typeof window !== "undefined" ? window : this);
