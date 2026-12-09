// Greenline measuring maths (task TL.10): a port of the desktop's functions, so a sheet measured on the phone reads
// the same on the desktop and back. No DOM, no state, no logging. One global, GLMGeom.
//
// Every function names the desktop source it is ported from (desktop = the GCC PDF Editor repo, src/ui/...). The
// port is checked against a table of the desktop's own results (tests/mgeom.test.html).
//
//   Scale  = { k, label, imperial?, ky?, labelY?, rot? }   k = metres per PDF point (desktop doc.ts:127-139)
//   Fmt    = { unit?: "auto"|"m"|"mm", dm?, dmm?, da?, din?, legacy? }   (desktop geom.ts:119)
//   Pt     = [x, y] in page space (PDF points, origin top-left)
//   data   = the file's GCCData: { scales: { "<page index>" | "*": Scale }, viewports: { "<page index>": [{rect, scale, name}] } }
//   page   = { w, h, rot } as shown now (what the desktop keeps in doc.pages[i])
(function (root) {
  "use strict";

  // desktop geom.ts:5
  const dist = (a, b) => Math.hypot(b[0] - a[0], b[1] - a[1]);

  // ---- measuring (desktop geom.ts:95-113)

  // geom.ts:97-102
  function pathLength(v, closed) {
    let s = 0;
    for (let i = 0; i + 1 < v.length; i++) s += dist(v[i], v[i + 1]);
    if (closed && v.length > 2) s += dist(v[v.length - 1], v[0]);
    return s;
  }
  // geom.ts:103-107 (shoelace)
  function polyArea(v) {
    let a = 0;
    for (let i = 0; i < v.length; i++) {
      const p = v[i], q = v[(i + 1) % v.length];
      a += p[0] * q[1] - q[0] * p[1];
    }
    return Math.abs(a) / 2;
  }
  // geom.ts:108-113
  function angleAt(a, b, c) {
    const u = Math.atan2(a[1] - b[1], a[0] - b[0]), w = Math.atan2(c[1] - b[1], c[0] - b[0]);
    let d = Math.abs(u - w) * 180 / Math.PI;
    if (d > 180) d = 360 - d;
    return d;
  }

  // ---- number format (F8, desktop geom.ts:115-159)

  // geom.ts:120 and :123
  const FMT_DEFAULTS = { dm: 3, dmm: 0, da: 2, din: 2 };
  const LEGACY_FMT = { dm: 2, legacy: true };
  // geom.ts:124: a decimals setting counts only as a number from 0 to 6 (rounded), else the default
  const dec = (v, d) => (typeof v === "number" && v >= 0 && v <= 6 ? Math.round(v) : d);

  // geom.ts:126-131: which unit a length shows in
  function lenUnit(pts, s, f) {
    if (!s) return "paper";
    if (s.imperial) return "in";
    const u = (f && f.unit) || "auto";
    return u === "mm" ? "mm" : u === "m" ? "m" : pts * s.k < 1 ? "mm" : "m";
  }

  // geom.ts:132-151
  function fmtLen(pts, s, f) {
    if (!s) return (pts / 72 * 25.4).toFixed(1) + " mm (paper)";
    const m = pts * s.k;
    if (s.imperial) {
      const inches = m / 0.0254;
      if (f && f.legacy && f.din === undefined) {
        const ft0 = Math.floor(inches / 12), in0 = inches - ft0 * 12;
        return ft0 + "' " + in0.toFixed(in0 < 10 ? 2 : 1) + "\"";
      }
      let ft = Math.floor(inches / 12);
      const d = dec(f && f.din, FMT_DEFAULTS.din);
      let inch = Number((inches - ft * 12).toFixed(d));
      if (inch >= 12) { ft++; inch -= 12; }
      return ft + "' " + inch.toFixed(d) + "\"";
    }
    if (lenUnit(pts, s, f) === "mm") {
      const mm = (m * 1000).toFixed(dec(f && f.dmm, FMT_DEFAULTS.dmm));
      // (0.9996 m in auto: "1000 mm" is a metre - shown as one)
      if (!(f && f.unit === "mm") && Number(mm) >= 1000) return m.toFixed(dec(f && f.dm, FMT_DEFAULTS.dm)) + " m";
      return mm + " mm";
    }
    return m.toFixed(dec(f && f.dm, FMT_DEFAULTS.dm)) + " m";
  }

  // geom.ts:152-159 ("²" is the superscript two the desktop writes)
  function fmtArea(pts2, s, f) {
    if (!s) return (pts2 * Math.pow(25.4 / 72, 2) / 100).toFixed(1) + " cm² (paper)";
    const m2 = pts2 * s.k * s.k;
    const d = dec(f && f.da, FMT_DEFAULTS.da);
    // (1 / 0.09290304 exactly: 10.7639 made 100 ft x 100 ft 9,999.99 sq ft)
    if (s.imperial) return (m2 / 0.09290304).toFixed(d) + " sq ft";
    return m2.toFixed(d) + " m²";
  }

  // ---- scale: turn, viewport, separate vertical scale (F4, desktop geom.ts:160-199, doc.ts:1183-1192)

  // geom.ts:161-165: a scale as it applies to a page turned `rot` now (X and Y swap on a quarter turn)
  function orientScale(s, rot) {
    if (!s || !s.ky || s.rot == null) return s;
    if (((((rot - s.rot) % 180) + 180) % 180) !== 90) return s;
    return Object.assign({}, s, { k: s.ky, label: s.labelY != null ? s.labelY : s.label, ky: s.k, labelY: s.label, rot: rot });
  }

  // geom.ts:172-181: is the point (x, y) of a page (as shown now: turned pg.rot, pg.w x pg.h) in a viewport's box
  function inViewport(v, x, y, pg) {
    let px = x, py = y;
    const vr = v.scale ? v.scale.rot : undefined;
    if (pg && vr != null && Number.isFinite(pg.rot)) {
      let steps = ((Math.round((pg.rot - vr) / 90) % 4) + 4) % 4; // clockwise quarter turns since
      let W = pg.w, H = pg.h;
      while (steps-- > 0) { const t = px; px = py; py = W - t; const h = W; W = H; H = h; } // a quarter turn back
    }
    return px >= v.rect[0] && px <= v.rect[2] && py >= v.rect[1] && py <= v.rect[3];
  }

  // geom.ts:183: how much more (or less) a point counts up/down than across (1: none)
  const yRatio = (s) => (s && s.ky && s.k > 0 && Math.abs(s.ky / s.k - 1) > 1e-9 ? s.ky / s.k : 1);
  // geom.ts:185: points with Y stretched to the X scale
  const stretchY = (pts, s) => { const r = yRatio(s); return r === 1 ? pts : pts.map((p) => [p[0], p[1] * r]); };

  // doc.ts:1183-1192 PdfDoc.scaleAt(page, x, y) on plain data: `data` = the GCCData object, `pages` = [{w, h, rot}].
  // A scale with no usable factor (k null / 0 / not a number, or a bad ky) counts as no scale. A viewport that holds
  // the point wins over the page's own scale, which wins over "*".
  function scaleAt(data, pages, page, x, y) {
    const ok = (sc) => (sc && Number.isFinite(sc.k) && sc.k > 0 && (sc.ky == null || (Number.isFinite(sc.ky) && sc.ky > 0)) ? sc : null);
    const pg = pages && pages[page];
    const rot = pg && pg.rot != null ? pg.rot : 0;
    const d = data || {};
    if (x != null && y != null) {
      const vps = (d.viewports && d.viewports[String(page)]) || [];
      for (const v of vps) if (inViewport(v, x, y, pg) && ok(v.scale)) return orientScale(v.scale, rot);
    }
    const sc = d.scales || {};
    const own = ok(sc[String(page)]);
    return orientScale(own || ok(sc["*"]) || null, rot);
  }

  // geom.ts:189: "1:100", or "X 1:100 . Y 1:20" with a separate vertical scale
  const scaleText = (s) => (yRatio(s) !== 1 ? "X " + s.label + " · Y " + (s.labelY || "1:" + Math.round(s.ky / PT_M)) : s.label);

  // ---- circles (geom.ts:201-232; only what measureValue needs)

  // geom.ts:205-210
  const CIRCLE_N = 128;
  function circlePts(c, r, n, a0) {
    n = n === undefined ? CIRCLE_N : n;
    a0 = a0 === undefined ? 0 : a0;
    const out = [];
    for (let i = 0; i < n; i++) { const t = a0 + (i * 2 * Math.PI) / n; out.push([c[0] + r * Math.cos(t), c[1] + r * Math.sin(t)]); }
    return out;
  }
  // geom.ts:216-227: 48 corners or more, all the same distance (within 0.2 %) from their middle
  function circleOf(v) {
    if (!v || v.length < 48) return null;
    let cx = 0, cy = 0;
    for (const p of v) { cx += p[0]; cy += p[1]; }
    cx /= v.length; cy /= v.length;
    let r = 0;
    for (const p of v) r += Math.hypot(p[0] - cx, p[1] - cy);
    r /= v.length;
    if (!(r > 0)) return null;
    for (const p of v) if (Math.abs(Math.hypot(p[0] - cx, p[1] - cy) - r) > r * 2e-3) return null;
    return { c: [cx, cy], r: r };
  }
  // geom.ts:229-232 (Ramanujan)
  function ellipsePerimeter(a, b) {
    const h = Math.pow((a - b) / (a + b), 2);
    return Math.PI * (a + b) * (1 + (3 * h) / (10 + Math.sqrt(4 - 3 * h)));
  }

  // ---- the number a measurement shows (geom.ts:291-312)

  const PERIM_SEP = " · P "; // geom.ts:293
  // geom.ts:294-312. kind: "measure-length" | "measure-polylength" | "measure-area" | "measure-perimeter" (the desktop
  // also takes "m-" tool names, "calibrate" and "angle").
  function measureValue(kind, pts, s, f) {
    const k = kind.replace(/^(measure-|m-)/, "");
    // a circle (drawn as one): the circle's own number - an ellipse with separate X / Y scales
    if (k === "area" || k === "perimeter") {
      const ci = circleOf(pts);
      if (ci) {
        const ry = yRatio(s);
        const per = fmtLen(ellipsePerimeter(ci.r, ci.r * ry), s, f);
        return k === "area" ? fmtArea(Math.PI * ci.r * ci.r * ry, s, f) + PERIM_SEP + per : per;
      }
    }
    pts = stretchY(pts, s);
    if (k === "length" || k === "calibrate") return pts.length >= 2 ? fmtLen(dist(pts[0], pts[pts.length - 1]), s, f) : "";
    if (k === "polylength") return fmtLen(pathLength(pts), s, f);
    if (k === "area") return fmtArea(polyArea(pts), s, f) + (pts.length >= 2 ? PERIM_SEP + fmtLen(pathLength(pts, true), s, f) : "");
    if (k === "perimeter") return fmtLen(pathLength(pts, true), s, f);
    if (k === "angle") return pts.length >= 3 ? angleAt(pts[0], pts[1], pts[2]).toFixed(1) + "°" : "";
    return "";
  }

  // ---- is a label the number the shape gives? (TL.23: a markup without /GCCLabel /auto is judged by its text)

  // geom.ts:320-333: a measurement's number and its unit apart ("7.056 m" -> 7.056, "m", 3 decimals; feet and inches as decimal
  // feet). Anything else (a label typed by hand) -> null. An area's label: its area part only.
  function splitMeasure(text) {
    let t = String(text === null || text === undefined ? "" : text).replace(/\u00a0/g, " ");
    const i = t.indexOf(PERIM_SEP);
    if (i >= 0) t = t.slice(0, i);
    t = t.trim();
    let m = /^(-?\d+(?:\.(\d+))?) ?(m²|m|mm|sq ft|cm² \(paper\)|mm \(paper\))$/.exec(t);
    if (m) return { v: Number(m[1]), unit: m[3], dec: m[2] ? m[2].length : 0 };
    m = /^(-?\d+(?:\.(\d+))?) ?°$/.exec(t);
    if (m) return { v: Number(m[1]), unit: "°", dec: m[2] ? m[2].length : 0 };
    m = /^(\d+)' (\d+(?:\.\d+)?)"$/.exec(t);
    if (m) return { v: Math.round((Number(m[1]) + Number(m[2]) / 12) * 1e4) / 1e4, unit: "ft", dec: 4 };
    return null;
  }

  // relabel.ts:21-34: two labels are the same number to the last decimal shown (a shape's corners are kept as 32-bit numbers, so
  // the last digit worked out again can differ from the label written while drawing).
  function sameMeasure(label, value) {
    // an area with its perimeter: both parts the same (a label from before 0.8.9 has the area only: that part decides)
    if (label.includes(PERIM_SEP) || value.includes(PERIM_SEP)) {
      const l = label.split(PERIM_SEP), v = value.split(PERIM_SEP);
      return sameMeasure(l[0], v[0]) && (l[1] === undefined || v[1] === undefined || sameMeasure(l[1], v[1]));
    }
    const l = label.trim(), v = value.trim();
    if (l === v) return true;
    const a = splitMeasure(l), b = splitMeasure(v);
    if (!a || !b || a.unit !== b.unit) return false;
    const tol = a.unit === "ft" ? 0.011 / 12 : 1.01 * Math.pow(10, -Math.min(a.dec, b.dec));
    return Math.abs(a.v - b.v) <= tol + 1e-9;
  }

  // ---- a length typed in (calibrate) (geom.ts:259-289)

  // geom.ts:266-289: "4.2" or "4,2" = metres, a whole number of 100 or more = millimetres ("4200"), or with a unit
  // ("4200mm", "420cm", "4.2m"). Imperial: feet ("12.5", "12'6\"", "150\""). Returns { m, read } or null; `read`
  // says how it was read when that is not plain (a comma for the decimal point, millimetres without a unit).
  function parseTypedLength(t, imperial) {
    const s = String(t).trim().toLowerCase().replace(/\s+/g, "");
    if (!s) return null;
    if (imperial) {
      let m = /^(\d+(?:[.,]\d+)?)'(?:(\d+(?:[.,]\d+)?)"?)?$/.exec(s);
      if (m) { const ft = Number(m[1].replace(",", ".")) + Number((m[2] || "0").replace(",", ".")) / 12; return { m: ft * 0.3048, read: "" }; }
      m = /^(\d+(?:[.,]\d+)?)("|in)$/.exec(s);
      if (m) return { m: Number(m[1].replace(",", ".")) * 0.0254, read: "" };
      m = /^(\d+(?:[.,]\d+)?)(ft)?$/.exec(s);
      if (m) return { m: Number(m[1].replace(",", ".")) * 0.3048, read: m[1].includes(",") ? "feet" : "" };
      return null;
    }
    const m = /^(\d*(?:[.,]\d+)?|\d+[.,]?)(mm|cm|m)?$/.exec(s);
    if (!m || !m[1] || m[1] === "." || m[1] === ",") return null;
    const comma = m[1].includes(",");
    const v = Number(m[1].replace(",", "."));
    if (!Number.isFinite(v) || v <= 0) return null;
    if (m[2] === "mm") return { m: v / 1000, read: comma ? "mm" : "" };
    if (m[2] === "cm") return { m: v / 100, read: comma ? "cm" : "" };
    if (m[2] === "m") return { m: v, read: comma ? "m" : "" };
    // no unit: a whole number of 100 or more is millimetres (how drawings are dimensioned)
    if (/^\d+$/.test(m[1]) && v >= 100) return { m: v / 1000, read: "mm" };
    return { m: v, read: comma ? "m" : "" };
  }

  // ---- standard scales (F9, desktop geom.ts:359-368)

  const PT_M = 0.0254 / 72; // geom.ts:360: metres per point of paper at true size
  const IMPERIAL = [
    ["1/16\" = 1'-0\"", 192], ["3/32\" = 1'-0\"", 128], ["1/8\" = 1'-0\"", 96], ["3/16\" = 1'-0\"", 64], ["1/4\" = 1'-0\"", 48],
    ["3/8\" = 1'-0\"", 32], ["1/2\" = 1'-0\"", 24], ["3/4\" = 1'-0\"", 16], ["1\" = 1'-0\"", 12], ["1 1/2\" = 1'-0\"", 8], ["3\" = 1'-0\"", 4],
    ["1\" = 10'", 120], ["1\" = 20'", 240], ["1\" = 50'", 600], ["1\" = 100'", 1200],
  ];
  const STANDARD_SCALES = [].concat(
    [1, 2, 5, 10, 20, 25, 50, 75, 100, 125, 200, 250, 300, 400, 500, 750, 1000, 1250, 2000, 2500, 5000].map((n) => ({ label: "1:" + n, k: PT_M * n })),
    IMPERIAL.map((e) => ({ label: e[0], k: PT_M * e[1], imperial: true }))
  );

  // desktop App.tsx:2019-2024: the scale a calibration gives (real: the typed length in `unit`; a-b: the marked points)
  function scaleFromCalibration(a, b, real, unit) {
    const m = unit === "mm" ? real / 1000 : unit === "cm" ? real / 100 : unit === "ft" ? real * 0.3048 : unit === "in" ? real * 0.0254 : real;
    const k = m / Math.max(1e-9, dist(a, b));
    const ratio = k / PT_M;
    return { k: k, label: "Calibrated (≈" + "1:" + (ratio >= 10 ? Math.round(ratio) : ratio.toFixed(1)) + ")", imperial: unit === "ft" || unit === "in" };
  }

  // The format of a stored measurement (the engine hands /GCCFmt as JSON text): absent or unreadable = the format of
  // measurements made before 0.6.0 (desktop doc / relabel.ts: `a.fmt ?? LEGACY_FMT`).
  function parseFmt(text) {
    if (typeof text !== "string" || !text) return LEGACY_FMT;
    try { const f = JSON.parse(text); return f && typeof f === "object" && !Array.isArray(f) ? f : LEGACY_FMT; } catch (_) { return LEGACY_FMT; }
  }

  root.GLMGeom = {
    dist, pathLength, polyArea, angleAt, FMT_DEFAULTS, LEGACY_FMT, lenUnit, fmtLen, fmtArea, orientScale, inViewport, yRatio,
    stretchY, scaleAt, scaleText, CIRCLE_N, circlePts, circleOf, ellipsePerimeter, PERIM_SEP, measureValue, splitMeasure, sameMeasure, parseTypedLength,
    PT_M, STANDARD_SCALES, scaleFromCalibration, parseFmt,
  };
})(typeof window !== "undefined" ? window : this);
