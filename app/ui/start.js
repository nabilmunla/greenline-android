// Greenline start screen (tasks 2bf.13 / 2bf.14).
// Shows Continue, the Recent list, the Open PDF button, the default-app card, the update card (task 2b.9),
// the Settings sheet and the About sheet. Preferences live in window.GLPrefs (prefs.js).
// It drives the viewer through window.GLViewer (viewer.js) and talks to the app through
// window.__TAURI__.core.invoke. File names are display-only: this file never logs anything.
(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const MAX_RECENTS = 20;
  const DISMISS_KEY = "gl.defaultCard.dismissed";
  const LAST_CHECK_KEY = "gl.update.lastCheck";
  const CHECK_EVERY_MS = 20 * 3600 * 1000;
  const POLL_MS = 500;
  const RECOVER_WAIT_MS = 8000;
  const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  const UNSAVED_TEXT = "Unsaved markups";
  const LAST_SAVE_TEXT = "The last save did not finish. Your markups are still here.";
  const PLACEHOLDER_SVG =
    '<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">' +
    '<path fill="currentColor" fill-rule="evenodd" d="M6 2h8l5 5v15H6V2zm7 1.5V8h4.5L13 3.5z"/>' +
    '<rect x="8.5" y="11" width="7" height="1.6" rx=".8" fill="currentColor"/>' +
    '<rect x="8.5" y="14.5" width="7" height="1.6" rx=".8" fill="currentColor"/>' +
    '<rect x="8.5" y="18" width="4.5" height="1.6" rx=".8" fill="currentColor"/></svg>';

  let recents = [];
  let refreshSeq = 0;
  let dismissedMem = false;
  let incomingCheck = null;  // the running incoming check (a promise: true if it opened a file), or null
  const opensRunning = new Set(); // GLViewer.open calls made from here that have not ended yet
  let busyNote = null;       // the "Still opening..." note on screen (a token), or null
  let sheetOpen = null; // which sheet is open: "about", "settings" or null (only one at a time)
  let sheetPushed = false;
  let menuAnchor = null;
  let lastCheckMem = null;   // last automatic or manual check time, kept here when storage fails
  let autoBusy = false;
  let manualBusy = false;
  let upd = null;            // the update on offer: { version, size } (null: none)
  let updBusy = false;       // a download or install call is running
  let updRun = 0;            // bumped when a download starts and ends, so stale progress polls are ignored
  let updPolling = false;
  let updGo = null;          // what the main card button does right now

  // --- app and viewer access (looked up on every call so fakes and late loads work) -------------

  function invoke(cmd, args) {
    try {
      const t = window.__TAURI__;
      if (!t || !t.core || typeof t.core.invoke !== "function") return Promise.reject(new Error("no app"));
      return Promise.resolve(t.core.invoke(cmd, args));
    } catch (e) {
      return Promise.reject(e);
    }
  }
  const viewer = () => window.GLViewer || null;
  function viewerCall(name, arg) {
    try {
      const v = viewer();
      return v && typeof v[name] === "function" ? v[name](arg) : undefined;
    } catch (_) {
      return undefined;
    }
  }

  // --- small helpers ------------------------------------------------------------------------------

  const pad2 = (n) => (n < 10 ? "0" : "") + n;

  // "Today 14:05", "Yesterday", "12 Nov" (with the year when it is not this year). "" when the time is missing or 0 or less.
  function formatDate(ms, now) {
    if (typeof ms !== "number" || !isFinite(ms) || ms <= 0) return "";
    const d = new Date(ms);
    const n = new Date(now === undefined ? Date.now() : now);
    const day = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
    const diff = Math.round((day(n) - day(d)) / 86400000);
    if (diff === 0) return "Today " + pad2(d.getHours()) + ":" + pad2(d.getMinutes());
    if (diff === 1) return "Yesterday";
    return d.getDate() + " " + MONTHS[d.getMonth()] + (d.getFullYear() !== n.getFullYear() ? " " + d.getFullYear() : "");
  }

  const isInt = (v) => typeof v === "number" && isFinite(v) && Math.floor(v) === v;

  function pageText(page, pages) {
    if (isInt(page) && isInt(pages) && pages > 0) return "Page " + (page + 1) + " of " + pages;
    if (isInt(pages) && pages > 0) return pages + (pages === 1 ? " page" : " pages");
    return "";
  }

  function makeEl(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function makeThumb(src) {
    const t = makeEl("span", "thumb");
    if (typeof src === "string" && src.indexOf("data:image/") === 0) {
      const img = document.createElement("img");
      img.alt = "";
      // A preview that fails to load shows the placeholder, never a broken-image icon.
      img.addEventListener("error", () => { t.textContent = ""; t.innerHTML = PLACEHOLDER_SVG; }, { once: true });
      img.src = src;
      t.appendChild(img);
    } else {
      t.innerHTML = PLACEHOLDER_SVG; // constant markup, never file data
    }
    return t;
  }

  // The tappable body of a card or row: thumbnail, name (one line), then a small line under it.
  function makePick(thumb, name, meta, unsaved) {
    const b = makeEl("button", "pick");
    b.type = "button";
    b.appendChild(makeThumb(thumb));
    const txt = makeEl("span", "txt");
    txt.appendChild(makeEl("span", "nm", name));
    if (meta) txt.appendChild(makeEl("span", "meta", meta));
    if (unsaved) txt.appendChild(makeEl("span", "meta unsaved", UNSAVED_TEXT)); // (TL.12) markups waiting in the journal
    b.appendChild(txt);
    return b;
  }

  // --- messages (friendly one-liners) ---------------------------------------------------------------

  function hideMsg() {
    $("smsg").hidden = true;
  }
  function showMsg(text, action) {
    $("smsg_t").textContent = text;
    const a = $("smsg_act");
    if (action) {
      a.textContent = action.label;
      a.hidden = false;
      a.onclick = () => { hideMsg(); action.run(); };
    } else {
      a.hidden = true;
      a.onclick = null;
    }
    $("smsg").hidden = false;
  }

  // Shows the result of GLViewer.open. rec is the recent entry that was tapped (if any).
  function handleResult(r, rec) {
    if (!r) return; // the viewer was busy
    if (!r.error) {
      hideMsg();
      closeMenu();
      return;
    }
    const code = r.error;
    if (code === "E_PICK_CANCELLED" || code === "E_NONE") return;
    if (code === "E_NO_PERMISSION") {
      showMsg("This file can't be reopened from here any more. Open it again from where it is stored.",
        rec ? { label: "Remove from list", run: () => removeRecent(rec) } : null);
    } else if (code === "E_NOT_SEEKABLE" || code === "E_PICK_OPEN_FAILED" || code === "E_OPEN_FAILED") {
      showMsg("Couldn't open this PDF.", null);
    } else {
      showMsg("Couldn't open this PDF (code " + String(code) + ").", null);
    }
  }

  // --- opening ----------------------------------------------------------------------------------------

  // GLViewer.open, kept in opensRunning until it ends (the "Still opening..." note waits for it).
  function viewerOpen(v, source, startPage) {
    const p = Promise.resolve(v.open(source, startPage));
    opensRunning.add(p);
    const end = () => { opensRunning.delete(p); };
    p.then(end, end);
    return p;
  }

  // DS3.10: a tap while another file is still opening gets a short note (never a file name). It goes when
  // the opens running now have ended, unless their result replaced it with a message of its own.
  const BUSY_NOTE = "Still opening...";
  function showBusyNote() {
    const token = {};
    busyNote = token;
    showMsg(BUSY_NOTE, null);
    Promise.all(Array.from(opensRunning, (p) => p.then(() => {}, () => {}))).then(() => {
      if (busyNote !== token) return;
      busyNote = null;
      if ($("smsg_t").textContent === BUSY_NOTE) hideMsg();
    });
  }

  async function openSource(source, startPage, rec) {
    closeMenu();
    let r = null;
    let busy = false;
    try {
      const v = viewer();
      if (!v || typeof v.open !== "function") return;
      const check = incomingCheck;
      r = await viewerOpen(v, source, startPage);
      // null: the viewer was busy. If that was the incoming check, wait for it and try once more, unless
      // it opened a file (that file is now on screen).
      let opened = false;
      if (!r && check) {
        opened = await check;
        if (!opened) r = await viewerOpen(v, source, startPage);
      }
      busy = !r && !opened;
    } catch (_) {
      r = { error: "E_OPEN_FAILED" };
    }
    if (busy) showBusyNote();
    handleResult(r, rec || null);
  }

  const openRecent = (rec) =>
    openSource({ kind: "recent", id: rec.id }, isInt(rec.last_page) ? rec.last_page : 0, rec);

  function openPicker() {
    return openSource({ kind: "picker" });
  }

  // Something may be waiting from another app (Files, Gmail, Share). E_NONE is the normal answer.
  // Returns the check's promise (also while one is already running); it says whether a file was opened.
  function checkIncoming() {
    if (incomingCheck) return incomingCheck;
    const v = viewer();
    if (!v || typeof v.open !== "function") return Promise.resolve(false);
    const run = (async () => {
      try {
        const r = await viewerOpen(v, { kind: "incoming" });
        handleResult(r, null);
        return !!r && !r.error;
      } catch (_) {
        return false; // nothing to show
      }
    })();
    incomingCheck = run;
    run.then(() => { if (incomingCheck === run) incomingCheck = null; });
    return run;
  }

  function resume() {
    closeMenu();
    if (viewerCall("resume") === false) refresh();
  }

  // --- recents ------------------------------------------------------------------------------------------

  function cleanRecents(list) {
    const out = [];
    if (!Array.isArray(list)) return out;
    for (const r of list) {
      if (!r || typeof r !== "object" || typeof r.id !== "string" || !r.id) continue;
      out.push({
        id: r.id,
        name: typeof r.name === "string" && r.name ? r.name : "PDF document",
        pages: isInt(r.pages) ? r.pages : null,
        last_page: isInt(r.last_page) ? r.last_page : null,
        opened: typeof r.opened === "number" ? r.opened : null,
        thumb: typeof r.thumb === "string" ? r.thumb : null,
      });
      if (out.length >= MAX_RECENTS) break;
    }
    return out;
  }

  async function removeRecent(rec) {
    closeMenu();
    try {
      await invoke("remove_recent", { id: rec.id });
    } catch (_) {
      showMsg("Couldn't remove this file from the list.", null);
      return;
    }
    try { if (window.GLUnsaved) window.GLUnsaved.set(rec.id, false); } catch (_) { /* no mark to clear */ }
    recents = recents.filter((x) => x.id !== rec.id);
    render();
  }

  // The viewer marks a recent id while its file has markups that are not saved (prefs.js, GLUnsaved).
  function hasUnsaved(rec) {
    try { return !!(rec && window.GLUnsaved && window.GLUnsaved.has(rec.id)); } catch (_) { return false; }
  }

  function rowMeta(rec) {
    const parts = [formatDate(rec.opened), pageText(rec.last_page, rec.pages)].filter(Boolean);
    return parts.join(" · ");
  }

  function render() {
    const open = !!viewerCall("isOpen");
    const cur = open ? viewerCall("current") : null;
    const cont = $("cont");
    cont.textContent = "";
    let showCont = false;
    if (open && cur) {
      const rec = recents.find((r) => r.id === cur.recentId) || null;
      const b = makePick(rec && rec.thumb, rec ? rec.name : "PDF document", pageText(cur.page, cur.pages), hasUnsaved(rec));
      b.onclick = resume;
      cont.appendChild(b);
      showCont = true;
    } else if (recents.length) {
      const rec = recents[0];
      const b = makePick(rec.thumb, rec.name, pageText(rec.last_page, rec.pages), hasUnsaved(rec));
      b.onclick = () => openRecent(rec);
      cont.appendChild(b);
      showCont = true;
    }
    $("contsec").hidden = !showCont;

    const list = $("rlist");
    list.textContent = "";
    for (const rec of recents) {
      const li = makeEl("li", "row");
      li.dataset.id = rec.id;
      const b = makePick(rec.thumb, rec.name, rowMeta(rec), hasUnsaved(rec));
      b.onclick = () => openRecent(rec);
      const m = makeEl("button", "iconbtn", "⋮");
      m.type = "button";
      m.setAttribute("aria-label", "Options for " + rec.name);
      m.setAttribute("aria-haspopup", "menu");
      m.onclick = () => openMenu(m, [{ label: "Remove from list", run: () => removeRecent(rec) }]);
      li.appendChild(b);
      li.appendChild(m);
      list.appendChild(li);
    }
    $("recsec").hidden = recents.length === 0;
    $("empty").hidden = recents.length > 0 || showCont;
  }

  async function refreshDefaultCard() {
    let show = false;
    try {
      const r = await invoke("default_pdf_app");
      show = !!r && r.is_default === false && !isDismissed();
    } catch (_) {
      show = false;
    }
    $("defcard").hidden = !show;
  }

  function isDismissed() {
    if (dismissedMem) return true;
    try { return window.localStorage.getItem(DISMISS_KEY) === "1"; } catch (_) { return false; }
  }
  function dismissDefaultCard() {
    dismissedMem = true;
    try { window.localStorage.setItem(DISMISS_KEY, "1"); } catch (_) { /* remembered for this run only */ }
    $("defcard").hidden = true;
  }

  async function refresh() {
    const seq = ++refreshSeq;
    let list = [];
    try {
      list = cleanRecents(await invoke("list_recents"));
    } catch (_) {
      list = [];
    }
    if (seq === refreshSeq) {
      recents = list;
      render();
    }
    await refreshDefaultCard();
  }

  // --- popup menu ---------------------------------------------------------------------------------------

  function openMenu(anchor, items) {
    const menu = $("menu");
    menu.textContent = "";
    for (const it of items) {
      const b = makeEl("button", "", it.label);
      b.type = "button";
      b.setAttribute("role", "menuitem");
      b.onclick = () => { closeMenu(); it.run(); };
      menu.appendChild(b);
    }
    menuAnchor = anchor;
    $("menu_back").hidden = false;
    menu.hidden = false;
    const a = anchor.getBoundingClientRect();
    const w = menu.offsetWidth, h = menu.offsetHeight;
    const vw = document.documentElement.clientWidth, vh = window.innerHeight;
    let left = Math.min(Math.max(a.right - w, 8), Math.max(8, vw - w - 8));
    let top = a.bottom + 4;
    if (top + h > vh - 8) top = Math.max(8, a.top - h - 4);
    menu.style.left = left + "px";
    menu.style.top = top + "px";
    const first = menu.querySelector("button");
    if (first) first.focus();
  }

  function closeMenu() {
    if ($("menu").hidden) return;
    $("menu").hidden = true;
    $("menu_back").hidden = true;
    const a = menuAnchor;
    menuAnchor = null;
    try { if (a && a.isConnected) a.focus(); } catch (_) { /* ignore */ }
  }

  // --- About sheet ----------------------------------------------------------------------------------------

  function mupdfText(i) {
    return "MuPDF " + i.mupdf_version + (i.mupdf_version_ok ? " (verified)" : " (version check FAILED)");
  }

  // The app version comes from the app itself (engine_info.app_version, the Cargo package version), so it
  // cannot go stale in the HTML. Only a plain version token is shown; anything else gets the fixed fallback.
  function versionText(i) {
    const v = i && i.app_version;
    return typeof v === "string" && /^[0-9A-Za-z][0-9A-Za-z.+-]{0,31}$/.test(v) ? "Version " + v : "Version not available";
  }

  async function fillMupdf() {
    try {
      const i = await invoke("engine_info");
      $("a_version").textContent = versionText(i);
      $("a_mupdf").textContent = mupdfText(i);
    } catch (_) {
      $("a_version").textContent = "Version not available";
      $("a_mupdf").textContent = "MuPDF version not available";
    }
  }

  // About and Settings are full-screen sheets that share one history entry, so Android Back closes
  // whichever is open.
  function openSheet(which, id, focusId) {
    closeMenu();
    if (sheetOpen) return false;
    sheetOpen = which;
    $(id).hidden = false;
    $(id).scrollTop = 0;
    try { history.pushState({ glSheet: 1 }, ""); sheetPushed = true; } catch (_) { sheetPushed = false; }
    $(focusId).focus();
    return true;
  }

  // viaBack: true when Android Back already popped the history entry.
  function closeSheet(viaBack) {
    if (!sheetOpen) return;
    $(sheetOpen === "settings" ? "settings" : "about").hidden = true;
    sheetOpen = null;
    if (sheetPushed) {
      sheetPushed = false;
      if (!viaBack) { try { history.back(); } catch (_) { /* ignore */ } }
    }
    try { $("menu_btn").focus(); } catch (_) { /* ignore */ }
  }

  function openAbout() {
    if (!openSheet("about", "about", "about_close")) return;
    $("a_version").textContent = "Version …";
    $("a_mupdf").textContent = "MuPDF …";
    fillMupdf();
  }

  function closeAbout(viaBack) {
    if (sheetOpen === "about") closeSheet(viaBack);
  }

  // --- Settings sheet ---------------------------------------------------------------------------------------

  const prefs = () => window.GLPrefs || null;

  // Shows the saved page direction on the two-choice control.
  function syncSettings() {
    const p = prefs();
    const cur = p ? p.get("pageDirection") : "vertical";
    for (const v of ["vertical", "sideways"]) {
      const b = $("dir_" + v);
      b.setAttribute("aria-checked", v === cur ? "true" : "false");
    }
    const u = p ? p.get("updateCheck") : "on";
    for (const v of ["on", "off"]) {
      $("upd_" + v).setAttribute("aria-checked", v === u ? "true" : "false");
    }
    const s = p ? p.get("saveChoice") : "ask"; // TL.18: When saving
    for (const v of ["ask", "copy", "into"]) {
      $("sv_" + v).setAttribute("aria-checked", v === s ? "true" : "false");
    }
  }

  // "Ask each time" brings the viewer's save sheet back; the other two are the choice the sheet's tick box remembers.
  function setSaveChoice(v) {
    const p = prefs();
    if (p) p.set("saveChoice", v);
    syncSettings();
  }

  function setUpdateCheck(v) {
    const p = prefs();
    if (p) p.set("updateCheck", v);
    syncSettings();
  }

  function setPageDirection(v) {
    const p = prefs();
    if (p) p.set("pageDirection", v);
    syncSettings();
  }

  function openSettings() {
    if (!openSheet("settings", "settings", "settings_close")) return;
    if (!manualBusy) { $("upd_status").hidden = true; $("upd_set_go").hidden = true; }
    syncSettings();
  }

  function closeSettings(viaBack) {
    if (sheetOpen === "settings") closeSheet(viaBack);
  }
  async function engineInfo() {
    $("d_err").hidden = true;
    try {
      const i = await invoke("engine_info");
      const v = mupdfText(i);
      $("a_version").textContent = versionText(i);
      $("a_mupdf").textContent = v;
      $("mupdf").textContent = v;
      $("page").textContent = i.page_size + " bytes";
      $("rss").textContent = (typeof i.rss_mb === "number" ? i.rss_mb.toFixed(1) : "?") + " MB";
      $("out").hidden = false;
    } catch (_) {
      // A fixed code only: the error text of a failed call can carry paths or names.
      $("d_err").textContent = "E_ENGINE_INFO";
      $("d_err").hidden = false;
    }
  }

  // --- updates (task 2b.9) ---------------------------------------------------------------------------------
  // update_check / update_download / update_progress / update_install are native commands. They reject with a
  // fixed code string; the UI only ever shows fixed sentences or that code, never the error text itself.

  function errCode(e) {
    return typeof e === "string" && /^E_[A-Z0-9_]{1,40}$/.test(e) ? e : "E_UPDATE_FAILED";
  }

  function cleanVersion(v) {
    return typeof v === "string" && /^[0-9A-Za-z][0-9A-Za-z.+-]{0,31}$/.test(v) ? v : null;
  }
  function cleanSize(s) {
    return typeof s === "number" && isFinite(s) && s > 0 && s < 100000 ? Math.round(s * 10) / 10 : null;
  }

  function readLastCheck() {
    try {
      const raw = window.localStorage.getItem(LAST_CHECK_KEY);
      const n = raw === null ? NaN : Number(raw);
      if (isFinite(n) && n > 0) return n;
    } catch (_) { /* fall back to the in-memory time */ }
    return lastCheckMem;
  }
  function recordCheck() {
    const now = Date.now();
    lastCheckMem = now;
    try { window.localStorage.setItem(LAST_CHECK_KEY, String(now)); } catch (_) { /* kept for this run only */ }
  }
  // True when no check is recorded, the record is from the future (clock change) or it is over 20 hours old.
  function checkDue() {
    const last = readLastCheck(), now = Date.now();
    return last === null || last > now || now - last > CHECK_EVERY_MS;
  }

  // Asks the app once and records the time even when it fails. -> { available, version, size } or { error: code }
  async function runCheck() {
    recordCheck();
    try {
      const r = await invoke("update_check");
      if (r && r.available === true) return { available: true, version: cleanVersion(r.version), size: cleanSize(r.size_mb) };
      return { available: false };
    } catch (e) {
      return { error: errCode(e) };
    }
  }

  // The automatic check: only when the pref is on, and never more than once per 20 hours. Failures show nothing.
  async function maybeAutoCheck() {
    const p = prefs();
    if ((p ? p.get("updateCheck") : "on") !== "on") return;
    if (autoBusy || !checkDue()) return;
    autoBusy = true;
    try {
      const r = await runCheck();
      if (r.available) offerUpdate(r);
    } finally {
      autoBusy = false;
    }
  }

  function paintUpd(text, goLabel, goDisabled, laterDisabled) {
    $("upd_text").textContent = text;
    const g = $("upd_go");
    g.hidden = goLabel === null;
    if (goLabel !== null) { g.textContent = goLabel; g.disabled = goDisabled; }
    $("upd_later").disabled = laterDisabled;
    $("updcard").hidden = false;
  }
  function offerText() {
    if (!upd.version) return "A new version is available.";
    return "Version " + upd.version + (upd.size ? " (" + upd.size + " MB)" : "");
  }
  function paintOffer() { updGo = startUpdate; paintUpd(offerText(), "Update", false, false); }
  function paintProgress(pct) { paintUpd(offerText(), "Downloading\u2026 " + pct + " %", true, true); }
  function paintError(code) {
    let t = "Update failed (" + code + ").";
    if (code === "E_UPDATE_NETWORK") t = "No connection. Try again later.";
    else if (code === "E_UPDATE_SIGNATURE") t = "The download failed the safety check and was deleted.";
    updGo = startUpdate;
    paintUpd(t, "Try again", false, false);
  }

  // Shows the card for an update found by a check. A download or install already under way is left alone.
  function offerUpdate(r) {
    if (updBusy) return;
    upd = { version: r.version, size: r.size };
    paintOffer();
  }

  function dismissUpdateCard() {
    if (updBusy) return;
    $("updcard").hidden = true;
  }

  function progressPct(r) {
    const d = r && r.done, t = r && r.total;
    if (typeof d !== "number" || typeof t !== "number" || !(t > 0) || !(d >= 0)) return 0;
    return Math.max(0, Math.min(100, Math.floor((d / t) * 100)));
  }

  async function pollProgress(run) {
    if (updPolling) return;
    updPolling = true;
    try {
      const r = await invoke("update_progress");
      if (run === updRun) paintProgress(progressPct(r));
    } catch (_) {
      /* a missed reading is fine: the next one follows */
    } finally {
      updPolling = false;
    }
  }

  async function installUpdate() {
    paintUpd(offerText(), "Install", true, true);
    let r = null;
    try {
      r = await invoke("update_install");
    } catch (e) {
      paintError(errCode(e));
      return;
    }
    if (r && r.opened === true) {
      paintUpd("Follow Android's prompt to install. Your files and settings stay.", null, false, false);
    } else if (r && r.opened === false) {
      updGo = installAgain;
      paintUpd("Allow Greenline to install updates in the screen that opened, then tap Install.", "Install", false, false);
    } else {
      paintError("E_UPDATE_FAILED");
    }
  }

  async function installAgain() {
    if (updBusy) return;
    updBusy = true;
    try { await installUpdate(); } finally { updBusy = false; }
  }

  async function startUpdate() {
    if (updBusy || !upd) return;
    updBusy = true;
    const run = ++updRun;
    paintProgress(0);
    const timer = setInterval(() => { pollProgress(run); }, POLL_MS);
    try {
      let failed = null;
      try {
        await invoke("update_download");
      } catch (e) {
        failed = errCode(e);
      } finally {
        clearInterval(timer);
        updRun++;
      }
      if (failed !== null) paintError(failed);
      else await installUpdate();
    } finally {
      updBusy = false;
    }
  }

  // Settings "Check now": shows one of three fixed status lines.
  async function checkNow() {
    if (manualBusy) return;
    manualBusy = true;
    const st = $("upd_status");
    $("upd_check").disabled = true;
    st.textContent = "Checking\u2026";
    $("upd_set_go").hidden = true;
    st.hidden = false;
    try {
      const r = await runCheck();
      if (r.error) {
        st.textContent = "Could not check (" + r.error + ").";
      } else if (r.available) {
        st.textContent = r.version ? "Version " + r.version + " is available." : "A new version is available.";
        offerUpdate(r);
        $("upd_set_go").hidden = false;
      } else {
        st.textContent = "You have the latest version.";
      }
    } finally {
      $("upd_check").disabled = false;
      manualBusy = false;
    }
  }

  // --- wiring -----------------------------------------------------------------------------------------------

  function onViewerExit() {
    closeMenu();
    refresh();
    maybeAutoCheck();
    // A file that came from another app: go back to that app instead of staying here.
    const cur = viewerCall("current");
    if (cur && cur.incoming) {
      invoke("move_to_back").catch(() => {});
      viewerCall("clearIncoming"); // only the first time (2bf review finding 4)
    }
  }

  function init() {
    $("open_pdf").addEventListener("click", openPicker);
    $("menu_btn").addEventListener("click", () => openMenu($("menu_btn"), [
      { label: "Settings", run: openSettings },
      { label: "About", run: openAbout },
    ]));
    $("menu_back").addEventListener("click", closeMenu);
    $("smsg_ok").addEventListener("click", hideMsg);
    $("def_dismiss").addEventListener("click", dismissDefaultCard);
    $("about_close").addEventListener("click", () => closeAbout(false));
    $("settings_close").addEventListener("click", () => closeSettings(false));
    $("dir_vertical").addEventListener("click", () => setPageDirection("vertical"));
    $("dir_sideways").addEventListener("click", () => setPageDirection("sideways"));
    $("upd_on").addEventListener("click", () => setUpdateCheck("on"));
    $("upd_off").addEventListener("click", () => setUpdateCheck("off"));
    for (const v of ["ask", "copy", "into"]) $("sv_" + v).addEventListener("click", () => setSaveChoice(v));
    $("upd_check").addEventListener("click", checkNow);
    $("upd_later").addEventListener("click", dismissUpdateCard);
    // Settings "Update": back to the start screen, where the card shows the download and Install.
    $("upd_set_go").addEventListener("click", () => { closeSettings(false); startUpdate(); });
    $("upd_go").addEventListener("click", () => { if (updGo) updGo(); });
    $("d_info").addEventListener("click", engineInfo);
    $("d_measure").addEventListener("click", () => { location.href = "measure.html"; });

    // Android Back closes the open sheet (About or Settings). When the viewer was opened on top of the sheet and has just been
    // closed again, the entry we land on is the sheet's own: leave it open then.
    window.addEventListener("popstate", (e) => {
      if (!sheetOpen) return;
      if (e.state && e.state.glSheet) return;
      closeSheet(true);
    });
    document.addEventListener("keydown", (e) => {
      if (e.key !== "Escape") return;
      if (!$("menu").hidden) closeMenu();
      else if (sheetOpen) closeSheet(false);
    });

    viewerCall("onExit", onViewerExit);
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "visible") {
        checkIncoming(); refresh();
        if (!viewerCall("isOpen")) maybeAutoCheck();
      }
    });
    try {
      const t = window.__TAURI__;
      if (t && t.event && typeof t.event.listen === "function") {
        Promise.resolve(t.event.listen("gl-incoming", () => { checkIncoming(); })).catch(() => {});
      }
    } catch (_) { /* no events: load and visibility still cover it */ }
    // Nothing emits "gl-incoming" yet (the Kotlin plugin event does not reach this page; 2bf review
    // finding 2), and a file sent while Greenline stays visible (split screen, a download
    // notification) changes neither visibility nor focus reliably. So look every 2 s while visible:
    // one cheap call that answers E_NONE when nothing waits.
    window.addEventListener("focus", () => checkIncoming());
    setInterval(() => { if (document.visibilityState === "visible") checkIncoming(); }, 2000);

    // A save the app was killed in is finished or undone before anything is opened (TL.12, TL.18): first a save into the
    // original (save_into_recover), then the copy save (save_recover); their sentences show once.
    return recoverSave().then(() => Promise.all([refresh(), checkIncoming(), maybeAutoCheck()]));
  }

  // save_into_recover's answers (PLAN-TOOLS 3.6). PUT_BACK is the plan's sentence; LEFT_ALONE and RETRY are not in its words.
  const INTO_RECOVER_TEXT = {
    PUT_BACK: "The last save did not finish. The original is unchanged. Your markups are still here.",
    LEFT_ALONE: "A save into a file could not be checked. The file was left as it is.",
    RETRY: "The last save did not finish. The app will try again at the next start.",
  };
  const DID_NOT_FINISH = "The last save did not finish. ";

  // Waits at most RECOVER_WAIT_MS for both answers, so a stuck call cannot leave the start screen empty (the sentence still
  // shows if it comes later).
  function recoverSave() {
    const call = invoke("save_into_recover").then((code) => (typeof code === "string" && INTO_RECOVER_TEXT[code]) || "", () => "")
      .then((first) => invoke("save_recover").then((code) => {
        let second = code === "LAST_SAVE_DID_NOT_FINISH" ? LAST_SAVE_TEXT : "";
        // PUT_BACK already says the markups are still here; "The last save did not finish." is said once.
        if (first === INTO_RECOVER_TEXT.PUT_BACK) second = "";
        else if (second && first.indexOf(DID_NOT_FINISH) === 0) second = second.slice(DID_NOT_FINISH.length);
        return [first, second].filter(Boolean).join(" ");
      }, () => first)) // nothing to recover, or no app: start-up goes on
      .then((text) => { if (text) showMsg(text, null); });
    return Promise.race([call, new Promise((res) => setTimeout(res, RECOVER_WAIT_MS))]);
  }

  window.GLStart = {
    refresh, render, checkIncoming, formatDate, openAbout, closeAbout, openSettings, closeSettings, openMenu, closeMenu, hideMsg,
    // TL.24: the viewer, closed after a failed reopen, says its fixed sentence here
    showMsg: (text) => showMsg(text, null),
    ready: init(),
  };
})();
