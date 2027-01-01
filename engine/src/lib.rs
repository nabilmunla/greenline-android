//! greenline-engine: a small, synchronous API over MuPDF (the `mupdf` 0.8 crate).
//!
//! This is the MuPDF path of the phase 1 spike (`spike/src/main.rs`: `mu`, `dl`, `walk`) turned into a
//! library. The MuPDF calls are the ones that were measured on the phone; nothing here prints or logs,
//! and the only JSON is [`results`]' numbers-only measurement lines (typed so they cannot hold text).
//! Anything glspike measured is returned to the caller in a small timings struct.
//!
//! Output is always straight RGBA, 4 bytes per pixel, alpha 255 (what the WebView's `ImageData` takes).
//! MuPDF renders into RGB pixmaps (the proven path); the RGB to RGBA step is timed separately
//! (`convert_ms`).
//!
//! # Threading
//!
//! Only [`worker`] starts threads; everything else is synchronous. MuPDF's context is thread-local (`mupdf::Context::get()` clones
//! a base context per thread, sharing the object store), so a [`Doc`] or a [`DisplayList`] must be
//! created, used and dropped on one thread. Both types are deliberately `!Send` and `!Sync`, even
//! though the `mupdf` crate marks its own `DisplayList` as `Send + Sync`. The engine worker thread
//! ([`worker::Engine`]) owns all of them.
//!
//! ```compile_fail
//! fn needs_send<T: Send>() {}
//! needs_send::<greenline_engine::Doc>();
//! ```
//! ```compile_fail
//! fn needs_send<T: Send>() {}
//! needs_send::<greenline_engine::DisplayList>();
//! ```

pub mod api;
pub mod diag;
mod draw;
pub mod edit;
pub mod guard;
pub mod journal;
pub mod mappear;
pub mod mem;
pub mod view;
pub mod worker;
pub mod open;
pub mod results;
pub mod saveback;
pub mod sha256;

/// Test hooks (TL.4b belt). Off unless a test turns them on; nothing in the app touches them.
#[doc(hidden)]
pub mod test_hooks {
    use std::sync::atomic::{AtomicBool, Ordering};

    pub(crate) static DROP_ONE: AtomicBool = AtomicBool::new(false);

    /// After the next saves' mark / clear, take one live annotation out of the open document (a lost
    /// session object), so the belt check after the save must catch it.
    pub fn drop_one_after_clear(on: bool) {
        DROP_ONE.store(on, Ordering::SeqCst);
    }
}

use std::fmt;
use std::marker::PhantomData;
use std::path::Path;
use std::time::Instant;

use mupdf::pdf::PdfDocument;
use mupdf::{Colorspace, Device, Document, IRect, Matrix, Pixmap, Rect};

/// Re-exported so callers of [`Doc::build_display_list_with_cookie`] can name it.
pub use mupdf::Cookie;

/// Width of the whole-page fit view, in pixels (glspike `FIT_W`).
pub const FIT_WIDTH: u32 = 1600;
/// Most pixels in a fit image (DS2.2): 16 Mpx, the same as the largest region (4096 x 4096).
pub const FIT_MAX_PX: u64 = 16 << 20;
/// Longest side of a fit image (DS2.2): a margin for the WebView, not a measured limit.
pub const FIT_MAX_SIDE: u32 = 16384;
/// Tile edge, in pixels (glspike `TILE`). Tiles are always `TILE_SIZE` x `TILE_SIZE`.
pub const TILE_SIZE: u32 = 1024;
/// The 400 % zoom glspike measured (glspike `ZOOM`).
pub const TILE_ZOOM: f32 = 4.0;

// ---------------------------------------------------------------------------------------------
// errors

#[derive(Debug)]
pub enum Error {
    /// An error from MuPDF (open, load, render, ...). Its text may contain the file path: do not log it
    /// where file names are confidential.
    Mupdf(mupdf::Error),
    /// Page index outside 0..page_count.
    PageOutOfRange { page: i32, count: i32 },
    /// A request the engine refuses (zero width, degenerate page, unsupported pixmap, ...).
    Invalid(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Mupdf(e) => write!(f, "mupdf: {e}"),
            Error::PageOutOfRange { page, count } => write!(f, "page {page} out of range (0..{count})"),
            Error::Invalid(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<mupdf::Error> for Error {
    fn from(e: mupdf::Error) -> Self {
        Error::Mupdf(e)
    }
}

// ---------------------------------------------------------------------------------------------
// plain data

/// A page rectangle in page units (points), as MuPDF reports it (origin normally 0,0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Bounds {
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }
    /// Top-left pixel of a 1024 px tile centred at fraction (`fx`, `fy`) of the page at `zoom`
    /// (the positions glspike `dl` used: (0.5,0.5), (0.25,0.25), (0.75,0.6), (0.4,0.8)).
    pub fn tile_origin_at(&self, zoom: f32, fx: f32, fy: f32) -> (i32, i32) {
        let half = (TILE_SIZE / 2) as i32;
        (
            (self.width() * zoom * fx) as i32 - half,
            (self.height() * zoom * fy) as i32 - half,
        )
    }
}

impl From<Rect> for Bounds {
    fn from(r: Rect) -> Self {
        Bounds { x0: r.x0, y0: r.y0, x1: r.x1, y1: r.y1 }
    }
}

/// A rendered image: `data.len() == width * height * 4`, rows top to bottom, R G B A, alpha 255.
#[derive(Clone, Debug)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Where the time of one render went, in milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderTimings {
    /// `Document::load_page` plus `Page::bounds` (0 for renders from a display list: the page is not touched).
    pub load_ms: f64,
    /// Pixmap allocation, white fill, and drawing (direct: reading the page content; list: replaying it).
    pub render_ms: f64,
    /// RGB pixmap to RGBA bytes.
    pub convert_ms: f64,
}

impl RenderTimings {
    pub fn total_ms(&self) -> f64 {
        self.load_ms + self.render_ms + self.convert_ms
    }
}

#[derive(Clone, Debug)]
pub struct Rendered {
    pub image: Rgba,
    pub timings: RenderTimings,
}

/// Where the time of building a display list went, in milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListTimings {
    /// `Document::load_page` plus `Page::bounds`.
    pub load_ms: f64,
    /// Reading and interpreting the whole page content into the list (`Page::to_display_list`).
    pub list_ms: f64,
}

pub struct BuiltList {
    pub list: DisplayList,
    pub timings: ListTimings,
}

/// One page of a [`Doc::walk`]: `page` is 0-based, `ms` covers load, bounds and the fit render
/// (the pixmap is dropped, not converted: glspike `walk` and the 20-page browse).
#[derive(Clone, Copy, Debug)]
pub struct WalkStep {
    pub page: i32,
    pub ms: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct WalkSummary {
    /// Pages rendered.
    pub pages: i32,
    pub total_ms: f64,
    /// True if the visitor asked to stop early.
    pub stopped: bool,
}

/// `k` page indexes spread evenly over `0..n`, first and last included (glspike `spread`; k=20 for the browse).
pub fn spread_pages(n: i32, k: i32) -> Vec<i32> {
    if n <= k {
        return (0..n).collect();
    }
    if k <= 1 {
        return vec![0];
    }
    (0..k).map(|i| ((i as i64 * (n as i64 - 1)) / (k as i64 - 1)) as i32).collect()
}

/// Set MuPDF's anti-aliasing level (0, 2, 4, 6, 8; MuPDF default 8). glspike's `GL_AA` experiment.
/// Applies to the calling thread's MuPDF context only.
pub fn set_aa_level(bits: i32) {
    mupdf::Context::get().set_aa_level(bits);
}

/// The fd number in a `/proc/self/fd/N` path.
fn fd_of_proc_path(path: &Path) -> Option<i32> {
    path.to_str()?.strip_prefix("/proc/self/fd/")?.parse().ok()
}

extern "C" {
    /// engine/csrc/fdstream.c: a PDF document over a pread-backed fz_stream on `fd`; NULL on error.
    fn gl_open_fd_document(ctx: *mut mupdf_sys::fz_context, fd: i32, size: i64) -> *mut mupdf_sys::fz_document;
}

// `mupdf::Document` is `struct Document { inner: *mut fz_document }` (mupdf 0.8.0, src/document.rs)
// and its Drop calls fz_drop_document: the pointer is its only field, so it can take ownership of a
// document opened in C.
const _: () = assert!(std::mem::size_of::<Document>() == std::mem::size_of::<*mut mupdf_sys::fz_document>());

/// Open `fd` (not taken: the caller keeps it open while the document lives) as a PDF that MuPDF reads
/// with `pread`, in pieces. No copy of the file is made and the fd's own offset is not moved.
pub fn open_fd_document(fd: i32) -> Result<Document> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 || st.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(Error::Invalid("E_FD_NOT_REGULAR"));
    }
    // SAFETY: a valid context for this thread; the C side catches every MuPDF error and returns NULL.
    let p = unsafe { gl_open_fd_document(guard::ctx(), fd, st.st_size as i64) };
    if p.is_null() {
        return Err(Error::Invalid("E_OPEN_FAILED"));
    }
    // SAFETY: see the size assert above; the new Document owns the one reference C handed back.
    Ok(unsafe { std::mem::transmute::<*mut mupdf_sys::fz_document, Document>(p) })
}

extern "C" {
    /// engine/csrc/save.c: `pdf_save_snapshot` inside fz_try. 0 ok, 1 not a PDF, 2 repaired (no
    /// incremental save), 3 MuPDF error.
    fn gl_pdf_save_snapshot(ctx: *mut mupdf_sys::fz_context, doc: *mut mupdf_sys::fz_document, path: *const std::ffi::c_char) -> i32;
}

/// The incremental save of the engine (TL.0, AUDIT D8): the original's bytes, then one tail with every
/// change of the session, written to `path`, which must be a new or EMPTY file (the save copies the
/// original into it first, then appends). Uses MuPDF's snapshot save, which leaves the open document's
/// save base where it was, so any number of saves from one open document each give a clean file whose
/// tail starts at the original's length. A plain incremental save must never be used (it moves the base:
/// every file after the first would open only by repair). The document stays "dirty" for MuPDF.
///
/// Errors carry no text from MuPDF (it may hold the path): `E_NOT_PDF`, `E_REPAIRED` (a file repaired on
/// open cannot be saved incrementally, D6), `E_SAVE_FAILED`, `E_PATH`.
pub fn save_incremental(doc: &Document, path: &Path) -> Result<()> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| Error::Invalid("E_PATH"))?;
    // SAFETY: `Document` is exactly its `*mut fz_document` (size assert above); the pointer is read, not
    // taken, and stays owned by `doc`, which outlives the call. The context is this thread's.
    let raw = unsafe { *(doc as *const Document as *const *mut mupdf_sys::fz_document) };
    match unsafe { gl_pdf_save_snapshot(guard::ctx(), raw, c.as_ptr()) } {
        0 => Ok(()),
        1 => Err(Error::Invalid("E_NOT_PDF")),
        2 => Err(Error::Invalid("E_REPAIRED")),
        _ => Err(Error::Invalid("E_SAVE_FAILED")),
    }
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

// ---------------------------------------------------------------------------------------------
// Doc

/// An open document. Not `Send`, not `Sync`: keep it on the thread that opened it.
pub struct Doc {
    inner: Document,
    /// The same document seen as a PDF (its own reference to it), for annotations and saving (TL.1).
    /// None for other formats.
    pdf: Option<PdfDocument>,
    /// Live annotations by page (TL.2): object numbers drawn in the layer, left out of lists and tiles.
    live: std::cell::RefCell<std::collections::HashMap<i32, Vec<i32>>>,
    /// The path it was opened from (`/proc/self/fd/N` for an fd) and the file's size then.
    path: String,
    size: u64,
    rgb: Colorspace,
    page_count: i32,
    open_ms: f64,
    /// The password that opened it (None: it needed none). In memory only, for `check_saved`.
    password: Option<api::Password>,
    _not_send: PhantomData<*const ()>,
}

/// A second owning handle on `doc`'s fz_document (one more reference), as a `PdfDocument` if it is a PDF.
fn pdf_view(doc: &Document) -> Option<PdfDocument> {
    // SAFETY: `Document` is exactly its pointer (size assert above). fz_keep_document adds the reference
    // the new `Document` owns and drops; the original keeps its own.
    unsafe {
        let raw = *(doc as *const Document as *const *mut mupdf_sys::fz_document);
        if mupdf_sys::pdf_specifics(guard::ctx(), raw).is_null() {
            return None;
        }
        let kept = mupdf_sys::fz_keep_document(guard::ctx(), raw);
        let second = std::mem::transmute::<*mut mupdf_sys::fz_document, Document>(kept);
        PdfDocument::try_from(second).ok()
    }
}

/// Unlock a just opened document. The password it took, None if it needed none.
fn unlock(doc: &mut Document, password: Option<&api::Password>) -> Result<Option<api::Password>> {
    if !doc.needs_password()? {
        return Ok(None);
    }
    let p = password.ok_or(Error::Invalid("E_NEEDS_PASSWORD"))?;
    match doc.authenticate(p.as_str()) {
        Ok(true) => Ok(Some(p.clone())),
        _ => Err(Error::Invalid("E_WRONG_PASSWORD")),
    }
}

impl Doc {
    /// Open by path (`/proc/self/fd/N` works too). MuPDF reads the file lazily, in pieces, as it would
    /// an SAF file descriptor; `open_ms` and `page_count` are what glspike reported as `open_ms` / `pages`.
    /// A locked file is refused: `E_NEEDS_PASSWORD`.
    pub fn open(path: impl AsRef<Path>) -> Result<Doc> {
        Doc::open_with(path, None)
    }

    /// As [`Doc::open`], with the password of a locked file (`E_NEEDS_PASSWORD`, `E_WRONG_PASSWORD`).
    pub fn open_with(path: impl AsRef<Path>, password: Option<&api::Password>) -> Result<Doc> {
        let t = Instant::now();
        // Android refuses to reopen an SAF fd by its /proc/self/fd path (seen on the phone, 25 Nov
        // 2026), so such a path is never reopened: MuPDF reads the fd itself (task 2bf.4).
        let mut inner = match fd_of_proc_path(path.as_ref()) {
            Some(fd) => open_fd_document(fd)?,
            None => Document::open(path.as_ref())?,
        };
        // PW.1: before anything is read from the file: objects read with the wrong key stay cached. MuPDF
        // does not refuse a locked file by itself, it draws blank pages. Asked once only: the question
        // itself tries the empty password and so replaces the key of an open document.
        let password = unlock(&mut inner, password)?;
        let page_count = inner.page_count()?;
        let pdf = pdf_view(&inner);
        let size = match fd_of_proc_path(path.as_ref()) {
            Some(fd) => {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(fd, &mut st) } == 0 {
                    st.st_size as u64
                } else {
                    0
                }
            }
            None => std::fs::metadata(path.as_ref()).map(|m| m.len()).unwrap_or(0),
        };
        let open_ms = ms_since(t);
        Ok(Doc {
            inner,
            pdf,
            live: Default::default(),
            path: path.as_ref().to_string_lossy().into_owned(),
            size,
            rgb: Colorspace::device_rgb(),
            page_count,
            open_ms,
            password,
            _not_send: PhantomData,
        })
    }

    /// True if the file needed its password to open.
    pub fn is_locked(&self) -> bool {
        self.password.is_some()
    }

    /// The document as a PDF (annotations, saving). None if it is not a PDF.
    pub fn pdf(&self) -> Option<&PdfDocument> {
        self.pdf.as_ref()
    }

    /// True if this is a PDF whose permissions allow markups (tools are off otherwise).
    pub fn can_annotate(&self) -> bool {
        extern "C" {
            fn gl_pdf_can_annotate(ctx: *mut mupdf_sys::fz_context, doc: *mut mupdf_sys::fz_document) -> i32;
        }
        // SAFETY: see `pdf_view`; the C side catches every MuPDF error.
        unsafe { gl_pdf_can_annotate(guard::ctx(), *(&self.inner as *const Document as *const *mut mupdf_sys::fz_document)) != 0 }
    }

    /// The engine's incremental save of this document (see [`save_incremental`]).
    /// The engine's incremental save of this document (see [`save_incremental`]). TL.4b: every pending
    /// appearance of the pages with live annotations is finished first (nothing may be created during
    /// the save: the clear after it would drop it), then the snapshot save runs between MuPDF's xref
    /// mark and clear (csrc/save.c), so what the writer loaded is let go again.
    pub fn save_incremental(&self, path: &Path) -> Result<()> {
        if let Some(pdf) = self.pdf.as_ref() {
            let pages: Vec<i32> = self.live.borrow().keys().copied().collect();
            for page in pages {
                pdf.load_pdf_page(page)?.update()?;
            }
        }
        let res = save_incremental(&self.inner, path);
        if res.is_ok() && test_hooks::DROP_ONE.load(std::sync::atomic::Ordering::SeqCst) {
            self.drop_one_live_reference();
        }
        res
    }

    /// The `/NM` names (sorted) of every annotation on each page that has live annotations: what the
    /// session made or touched (TL.4b belt: compared before and after a save).
    pub fn session_marks(&self) -> Vec<(i32, Vec<String>)> {
        let Some(pdf) = self.pdf.as_ref() else { return Vec::new() };
        let mut pages: Vec<i32> = self.live.borrow().keys().copied().collect();
        pages.sort();
        pages
            .into_iter()
            .map(|page| {
                let mut v: Vec<String> = Vec::new();
                if let Ok(p) = pdf.load_pdf_page(page) {
                    for a in p.annotations() {
                        v.push(a.object().get_dict("NM").ok().flatten().and_then(|o| o.as_string().ok()).unwrap_or_default());
                    }
                }
                v.sort();
                (page, v)
            })
            .collect()
    }

    /// Test hook only: take the first live annotation's reference out of its page (a lost object).
    fn drop_one_live_reference(&self) {
        let Some(pdf) = self.pdf.as_ref() else { return };
        let first = self.live.borrow().iter().find_map(|(p, v)| v.first().map(|n| (*p, *n)));
        let Some((page, num)) = first else { return };
        let Ok(po) = pdf.find_page(page) else { return };
        if let Ok(Some(mut arr)) = po.get_dict("Annots") {
            let n = arr.len().unwrap_or(0);
            for i in 0..n {
                let hit = arr.get_array(i as i32).ok().flatten().is_some_and(|o| o.as_indirect().ok() == Some(num));
                if hit {
                    let _ = arr.array_delete(i as i32);
                    return;
                }
            }
        }
    }

    /// The size of the file the document was opened from, at open (the base length of 3.6).
    pub fn file_size(&self) -> u64 {
        self.size
    }

    /// Objects in the document (the save need grows with it, TL0-2).
    pub fn object_count(&self) -> u64 {
        self.pdf.as_ref().and_then(|p| p.xref_len().ok()).unwrap_or(0) as u64
    }

    /// False for a file MuPDF repaired on open (D6): it can only be written in full.
    pub fn can_save_incrementally(&self) -> bool {
        self.pdf.as_ref().is_some_and(|p| p.can_be_saved_incrementally())
    }

    /// Write the whole document to `path` (no clean-up, no recompression): only for a repaired file.
    /// The error carries no MuPDF text (it may hold the path).
    pub fn save_full(&self, path: &Path) -> Result<()> {
        let pdf = self.pdf.as_ref().ok_or(Error::Invalid("E_NOT_PDF"))?;
        let p = path.to_str().ok_or(Error::Invalid("E_PATH"))?;
        pdf.save_with_options(p, mupdf::pdf::PdfWriteOptions::default()).map_err(|_| Error::Invalid("E_SAVE_FAILED"))
    }

    /// `len` bytes of the original file at `off` (read with pread on the fd for an fd-opened document).
    fn read_original(&self, off: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        let file;
        let fd = match fd_of_proc_path(Path::new(&self.path)) {
            Some(fd) => fd,
            None => {
                file = std::fs::File::open(&self.path)?;
                std::os::fd::AsRawFd::as_raw_fd(&file)
            }
        };
        let mut done = 0;
        while done < len {
            // SAFETY: the buffer is valid for its length; pread does not move the fd's offset.
            let n = unsafe { libc::pread(fd, buf[done..].as_mut_ptr().cast(), len - done, (off + done as u64) as libc::off_t) };
            if n <= 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += n as usize;
        }
        Ok(buf)
    }

    /// PLAN-TOOLS 3.3 step 3: open the written file fresh as a second document and check it: same page
    /// count; every page with live annotations holds the same annotations (by `/NM`, and as many); when
    /// incremental, at least the original's size and the first and last 64 KB of the original part equal
    /// the original's. Then it is dropped.
    pub fn check_saved(&self, saved: &Path, incremental: bool) -> Result<()> {
        let bad = || Error::Invalid("E_SAVE_CHECK");
        let pdf = self.pdf.as_ref().ok_or_else(bad)?;
        let mut fresh = Document::open(saved.to_str().ok_or_else(bad)?).map_err(|_| bad())?;
        // PW.1: a locked file's save must be locked with the same password (and an open one's must not be).
        if unlock(&mut fresh, self.password.as_ref()).map_err(|_| bad())? != self.password {
            return Err(bad());
        }
        let fresh = PdfDocument::try_from(fresh).map_err(|_| bad())?;
        if fresh.page_count().map_err(|_| bad())? != self.page_count {
            return Err(bad());
        }
        let names = |d: &PdfDocument, page: i32| -> Result<Vec<String>> {
            let p = d.load_pdf_page(page)?;
            let mut v: Vec<String> = Vec::new();
            for a in p.annotations() {
                v.push(a.object().get_dict("NM")?.and_then(|o| o.as_string().ok()).unwrap_or_default());
            }
            v.sort();
            Ok(v)
        };
        let pages: Vec<i32> = self.live.borrow().keys().copied().collect();
        for page in pages {
            if names(pdf, page)? != names(&fresh, page).map_err(|_| bad())? {
                return Err(bad());
            }
        }
        drop(fresh);
        if incremental {
            let len = std::fs::metadata(saved).map_err(|_| bad())?.len();
            if len < self.size {
                return Err(bad());
            }
            let edge = self.size.min(64 * 1024);
            let mut f = std::fs::File::open(saved).map_err(|_| bad())?;
            for off in [0, self.size - edge] {
                use std::io::{Read, Seek, SeekFrom};
                let want = self.read_original(off, edge as usize).map_err(|_| bad())?;
                let mut got = vec![0u8; edge as usize];
                f.seek(SeekFrom::Start(off)).and_then(|_| f.read_exact(&mut got)).map_err(|_| bad())?;
                if got != want {
                    return Err(bad());
                }
            }
        }
        Ok(())
    }

    pub fn page_count(&self) -> i32 {
        self.page_count
    }

    /// Time `Doc::open` took (open plus page count).
    pub fn open_ms(&self) -> f64 {
        self.open_ms
    }

    fn check(&self, page: i32) -> Result<()> {
        if page < 0 || page >= self.page_count {
            return Err(Error::PageOutOfRange { page, count: self.page_count });
        }
        Ok(())
    }

    fn load(&self, page: i32) -> Result<(mupdf::Page, Bounds, f64)> {
        self.check(page)?;
        let t = Instant::now();
        let p = self.inner.load_page(page)?;
        let b: Bounds = p.bounds()?.into();
        if !(b.width() > 0.0 && b.height() > 0.0) {
            return Err(Error::Invalid("page has empty bounds"));
        }
        Ok((p, b, ms_since(t)))
    }

    /// Page size in page units.
    pub fn page_bounds(&self, page: i32) -> Result<Bounds> {
        Ok(self.load(page)?.1)
    }

    /// Whole page scaled to `width` pixels wide, drawn straight from the page (`Page::to_pixmap`).
    /// For `width = 1600` on an ordinary page the result is 1600 px wide; the height follows the aspect
    /// ratio (MuPDF's rounded bbox).
    pub fn render_fit(&self, page: i32, width: u32) -> Result<Rendered> {
        let (p, b, load_ms) = self.load(page)?;
        let s = fit_scale(&b, width)?;
        let t = Instant::now();
        let pm = p.to_pixmap(&Matrix::new_scale(s, s), &self.rgb, false, false)?;
        let render_ms = ms_since(t);
        finish(&pm, load_ms, render_ms)
    }

    /// A 1024 x 1024 tile at `zoom`, tile column `tx`, row `ty` (pixel origin `tx*1024, ty*1024` in the
    /// zoomed page), drawn straight from the page. Parts of the tile outside the page stay white.
    pub fn render_tile(&self, page: i32, zoom: f32, tx: i32, ty: i32) -> Result<Rendered> {
        self.render_tile_at(page, zoom, tx * TILE_SIZE as i32, ty * TILE_SIZE as i32)
    }

    /// Like [`render_tile`](Self::render_tile) with a free pixel origin (`x0`, `y0`) in the zoomed page.
    /// This is glspike's tile: new pixmap over the rect, white fill, draw device, `Page::run`.
    pub fn render_tile_at(&self, page: i32, zoom: f32, x0: i32, y0: i32) -> Result<Rendered> {
        check_zoom(zoom)?;
        let (p, _b, load_ms) = self.load(page)?;
        let t = Instant::now();
        let tile = new_tile(&self.rgb, x0, y0)?;
        let live = self.live(page);
        draw::draw(draw::Source::Page(&p, &live), &tile, &Matrix::new_scale(zoom, zoom), None)?;
        let render_ms = ms_since(t);
        finish(&tile, load_ms, render_ms)
    }

    /// Read the whole page once into a display list (annotations included, live ones left out), as
    /// glspike `dl` did.
    pub fn build_display_list(&self, page: i32) -> Result<BuiltList> {
        let live = self.live(page);
        if !live.is_empty() {
            let cookie = Cookie::new()?;
            return self.build_display_list_with_cookie(page, &cookie);
        }
        let (p, b, load_ms) = self.load(page)?;
        let t = Instant::now();
        let inner = p.to_display_list(true)?;
        let list_ms = ms_since(t);
        Ok(BuiltList {
            list: DisplayList { inner, bounds: b, _not_send: PhantomData },
            timings: ListTimings { load_ms, list_ms },
        })
    }

    /// Same list, built through `DisplayList::new` + a list device + `Page::run_with_cookie`, so the
    /// build reports progress and can be aborted with a [`Cookie`] (`mupdf` 0.8 has no cookie on
    /// `Page::to_display_list`). `Page::run` includes annotations and widgets, like `to_display_list(true)`.
    ///
    /// EXPERIMENTAL: only the same-thread behaviour is tested here. `Cookie` is `!Send` and `abort()`
    /// takes `&mut self`, so aborting from another thread needs an unsafe wrapper; see the engine tests.
    pub fn build_display_list_with_cookie(&self, page: i32, cookie: &Cookie) -> Result<BuiltList> {
        let (p, b, load_ms) = self.load(page)?;
        let t = Instant::now();
        let mut inner = mupdf::DisplayList::new(Rect { x0: b.x0, y0: b.y0, x1: b.x1, y1: b.y1 })?;
        let live = self.live(page);
        if live.is_empty() {
            let dev = Device::from_display_list(&mut inner)?;
            p.run_with_cookie(&dev, &Matrix::IDENTITY, cookie)?;
        } else {
            // TL.2: the live annotations are drawn in the layer, never in the list.
            draw::record(&inner, &p, cookie, &live)?;
        }
        let list_ms = ms_since(t);
        Ok(BuiltList {
            list: DisplayList { inner, bounds: b, _not_send: PhantomData },
            timings: ListTimings { load_ms, list_ms },
        })
    }

    /// Object numbers of the live annotations of `page` (made or changed in this session: drawn in the
    /// layer, left out of the page list and direct draws). Empty when nothing on the page is live.
    pub fn live(&self, page: i32) -> Vec<i32> {
        self.live.borrow().get(&page).cloned().unwrap_or_default()
    }

    /// Mark annotation object `num` on `page` live. True if it was not live before.
    pub(crate) fn mark_live(&self, page: i32, num: i32) -> bool {
        let mut m = self.live.borrow_mut();
        let v = m.entry(page).or_default();
        if v.contains(&num) {
            return false;
        }
        v.push(num);
        true
    }

    /// The live annotations of `page` drawn alone into a see-through `w` x `h` region at `zoom`
    /// (top-left pixel `x0`, `y0`): RGBA with straight (not premultiplied) alpha, transparent where
    /// nothing is drawn. None when nothing on the page is live. Same abort rule as the other draws.
    #[allow(clippy::too_many_arguments)]
    pub fn render_layer(&self, page: i32, zoom: f32, x0: i32, y0: i32, w: u32, h: u32, cookie: Option<&Cookie>) -> Result<Option<Rendered>> {
        check_zoom(zoom)?;
        let live = self.live(page);
        if live.is_empty() {
            return Ok(None);
        }
        let (p, _b, load_ms) = self.load(page)?;
        let t = Instant::now();
        let pm = new_layer(&self.rgb, x0, y0, w, h)?;
        draw::draw(draw::Source::Annots(&p, &live), &pm, &Matrix::new_scale(zoom, zoom), cookie)?;
        let render_ms = ms_since(t);
        let t = Instant::now();
        let mut image = pixmap_to_rgba(&pm)?;
        unpremultiply(&mut image.data);
        Ok(Some(Rendered { image, timings: RenderTimings { load_ms, render_ms, convert_ms: ms_since(t) } }))
    }

    /// Fit-render the given pages in order (`page` indexes, 0-based), calling `visit` after each. The
    /// pixmaps are dropped, not converted. `visit` returns false to stop. The caller samples
    /// [`mem::rss_mb`] inside `visit` if it wants a memory trace.
    pub fn walk_pages(
        &self,
        pages: impl IntoIterator<Item = i32>,
        width: u32,
        mut visit: impl FnMut(WalkStep) -> bool,
    ) -> Result<WalkSummary> {
        let t0 = Instant::now();
        let mut done = 0;
        let mut stopped = false;
        for page in pages {
            let t = Instant::now();
            let (p, b, _) = self.load(page)?;
            let s = fit_scale(&b, width)?;
            let _pm = p.to_pixmap(&Matrix::new_scale(s, s), &self.rgb, false, false)?;
            let ms = ms_since(t);
            done += 1;
            if !visit(WalkStep { page, ms }) {
                stopped = true;
                break;
            }
        }
        Ok(WalkSummary { pages: done, total_ms: ms_since(t0), stopped })
    }

    /// Every page in order (glspike `walk`).
    pub fn walk(&self, width: u32, visit: impl FnMut(WalkStep) -> bool) -> Result<WalkSummary> {
        self.walk_pages(0..self.page_count, width, visit)
    }
}

// ---------------------------------------------------------------------------------------------
// DisplayList

/// One page's drawing commands, read once. Fit views and tiles are replayed from it (only what falls
/// inside the area is drawn). Not `Send`, not `Sync`. Drop it on page change.
pub struct DisplayList {
    inner: mupdf::DisplayList,
    bounds: Bounds,
    _not_send: PhantomData<*const ()>,
}

impl DisplayList {
    /// The page bounds the list was built for.
    pub fn bounds(&self) -> Bounds {
        self.bounds
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Whole page at `width` pixels wide, replayed from the list. Same size and placement as
    /// [`Doc::render_fit`].
    pub fn render_fit(&self, width: u32) -> Result<Rendered> {
        self.render_fit_cookie(width, None)
    }

    /// [`render_fit`](Self::render_fit) with a [`Cookie`] (progress and abort; the engine worker's hook).
    /// An aborted replay still returns `Ok` with a partly drawn image: the caller must check its own
    /// abort flag and discard it.
    pub fn render_fit_cookie(&self, width: u32, cookie: Option<&Cookie>) -> Result<Rendered> {
        let b = self.bounds;
        let s = fit_scale(&b, width)?;
        let r = fit_irect(&b, s)?;
        let rgb = Colorspace::device_rgb();
        let t = Instant::now();
        let mut pm = Pixmap::new_with_rect(&rgb, r, false)?;
        pm.clear_with(255)?;
        self.replay(&pm, &Matrix::new_scale(s, s), irect_to_rect(r), cookie)?;
        let render_ms = ms_since(t);
        finish(&pm, 0.0, render_ms)
    }

    /// 1024 x 1024 tile at `zoom`, column `tx`, row `ty`, replayed from the list. Same placement as
    /// [`Doc::render_tile`].
    pub fn render_tile(&self, zoom: f32, tx: i32, ty: i32) -> Result<Rendered> {
        self.render_tile_at(zoom, tx * TILE_SIZE as i32, ty * TILE_SIZE as i32)
    }

    /// Like [`render_tile`](Self::render_tile) with a free pixel origin (glspike `dl` tile).
    pub fn render_tile_at(&self, zoom: f32, x0: i32, y0: i32) -> Result<Rendered> {
        self.render_tile_at_cookie(zoom, x0, y0, None)
    }

    /// [`render_tile_at`](Self::render_tile_at) with a [`Cookie`]; same abort rule as
    /// [`render_fit_cookie`](Self::render_fit_cookie).
    pub fn render_tile_at_cookie(&self, zoom: f32, x0: i32, y0: i32, cookie: Option<&Cookie>) -> Result<Rendered> {
        self.render_region_cookie(zoom, x0, y0, TILE_SIZE, TILE_SIZE, cookie)
    }

    /// A `w` x `h` region (each side up to [`MAX_REGION`]) at `zoom` with its top-left pixel at
    /// (`x0`, `y0`): one walk of the list, however large the region (task 2c.2; 2c.1 showed the walk,
    /// not the pixels, dominates a tile's time).
    pub fn render_region_cookie(&self, zoom: f32, x0: i32, y0: i32, w: u32, h: u32, cookie: Option<&Cookie>) -> Result<Rendered> {
        check_zoom(zoom)?;
        let rgb = Colorspace::device_rgb();
        let t = Instant::now();
        let tile = new_region(&rgb, x0, y0, w, h)?;
        let area = Rect { x0: x0 as f32, y0: y0 as f32, x1: x0 as f32 + w as f32, y1: y0 as f32 + h as f32 };
        self.replay(&tile, &Matrix::new_scale(zoom, zoom), area, cookie)?;
        let render_ms = ms_since(t);
        finish(&tile, 0.0, render_ms)
    }

    /// Replay the list into `pm` (the device is closed inside a MuPDF try: see [`draw`]).
    fn replay(&self, pm: &Pixmap, ctm: &Matrix, area: Rect, cookie: Option<&Cookie>) -> Result<()> {
        draw::draw(draw::Source::List(&self.inner, area), pm, ctm, cookie)
    }
}

// ---------------------------------------------------------------------------------------------
// helpers

/// Scale for a fit image `width` px wide, lowered when needed so the image stays within
/// [`FIT_MAX_PX`] pixels and [`FIT_MAX_SIDE`] per side (DS2.2: a very tall page would otherwise follow
/// the width alone into hundreds of MB). A page with no usable size is an error, not a panic (#20).
fn fit_scale(b: &Bounds, width: u32) -> Result<f32> {
    if width == 0 {
        return Err(Error::Invalid("fit width is 0"));
    }
    let (bw, bh) = (b.width() as f64, b.height() as f64);
    let finite = [b.x0, b.y0, b.x1, b.y1].iter().all(|v| v.is_finite());
    if !(finite && bw > 0.0 && bh > 0.0) {
        return Err(Error::Invalid("page has no usable size"));
    }
    let mut s = width as f64 / bw;
    // A hair under each limit, so MuPDF's outward rounding of the bbox stays inside it.
    let px = (bw * s) * (bh * s);
    if px > FIT_MAX_PX as f64 {
        s *= (FIT_MAX_PX as f64 / px).sqrt() * 0.999;
    }
    let side = FIT_MAX_SIDE as f64 - 2.0;
    if bw.max(bh) * s > side {
        s = side / bw.max(bh);
    }
    let s = s as f32;
    if !(s.is_finite() && s > 0.0) {
        return Err(Error::Invalid("page has no usable size"));
    }
    Ok(s)
}

fn check_zoom(zoom: f32) -> Result<()> {
    if !(zoom > 0.0 && zoom.is_finite()) {
        return Err(Error::Invalid("zoom must be positive"));
    }
    Ok(())
}

/// The pixel rect MuPDF gives `Page::to_pixmap` for a scale-only matrix (`fz_round_rect` of the
/// transformed bounds), so list renders have exactly the size and origin of direct renders.
/// An origin too far out for i32 pixels, or an empty rect, is an error (#20), not a saturated or
/// zero-width pixmap.
fn fit_irect(b: &Bounds, s: f32) -> Result<IRect> {
    let px = |v: f32| -> Result<i32> {
        if v.is_finite() && v.abs() < (1u32 << 30) as f32 {
            Ok(v as i32)
        } else {
            Err(Error::Invalid("page origin out of range"))
        }
    };
    let r = IRect {
        x0: px((b.x0 * s + 0.001).floor())?,
        y0: px((b.y0 * s + 0.001).floor())?,
        x1: px((b.x1 * s - 0.001).ceil())?,
        y1: px((b.y1 * s - 0.001).ceil())?,
    };
    if r.x1 <= r.x0 || r.y1 <= r.y0 {
        return Err(Error::Invalid("page has no usable size"));
    }
    Ok(r)
}

fn irect_to_rect(r: IRect) -> Rect {
    Rect { x0: r.x0 as f32, y0: r.y0 as f32, x1: r.x1 as f32, y1: r.y1 as f32 }
}

/// A white 1024 x 1024 RGB pixmap whose origin is (x0, y0).
fn new_tile(rgb: &Colorspace, x0: i32, y0: i32) -> Result<Pixmap> {
    new_region(rgb, x0, y0, TILE_SIZE, TILE_SIZE)
}

/// Largest side of a region render (task 2c.2: one render of the visible area per settled view).
pub const MAX_REGION: u32 = 4096;

/// A white `w` x `h` RGB pixmap whose origin is (x0, y0).
fn new_region(rgb: &Colorspace, x0: i32, y0: i32, w: u32, h: u32) -> Result<Pixmap> {
    if w == 0 || h == 0 || w > MAX_REGION || h > MAX_REGION {
        return Err(Error::Invalid("region size out of range"));
    }
    // BUG-08: an origin so large that x0 + w overflows would wrap into a huge white image.
    let x1 = x0.checked_add(w as i32).ok_or(Error::Invalid("region origin out of range"))?;
    let y1 = y0.checked_add(h as i32).ok_or(Error::Invalid("region origin out of range"))?;
    let mut pm = Pixmap::new_with_rect(rgb, IRect { x0, y0, x1, y1 }, false)?;
    pm.clear_with(255)?;
    Ok(pm)
}

/// A transparent `w` x `h` RGB + alpha pixmap whose origin is (x0, y0) (the layer, TL.2). Same limits
/// as [`new_region`]: at most 4096 x 4096 (64 MB), freed as soon as it is converted.
fn new_layer(rgb: &Colorspace, x0: i32, y0: i32, w: u32, h: u32) -> Result<Pixmap> {
    if w == 0 || h == 0 || w > MAX_REGION || h > MAX_REGION {
        return Err(Error::Invalid("region size out of range"));
    }
    let x1 = x0.checked_add(w as i32).ok_or(Error::Invalid("region origin out of range"))?;
    let y1 = y0.checked_add(h as i32).ok_or(Error::Invalid("region origin out of range"))?;
    let mut pm = Pixmap::new_with_rect(rgb, IRect { x0, y0, x1, y1 }, true)?;
    pm.clear()?;
    Ok(pm)
}

/// MuPDF's premultiplied RGBA to straight alpha, in place (what the WebView's `ImageData` takes).
fn unpremultiply(data: &mut [u8]) {
    for p in data.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else if a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

fn finish(pm: &Pixmap, load_ms: f64, render_ms: f64) -> Result<Rendered> {
    let t = Instant::now();
    let image = pixmap_to_rgba(pm)?;
    Ok(Rendered { image, timings: RenderTimings { load_ms, render_ms, convert_ms: ms_since(t) } })
}

/// RGB (or RGBA) MuPDF pixmap to tightly packed RGBA bytes.
fn pixmap_to_rgba(pm: &Pixmap) -> Result<Rgba> {
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    let n = pm.n() as usize;
    let stride = pm.stride() as usize;
    let src = pm.samples();
    if src.len() < stride * h || stride < w * n {
        return Err(Error::Invalid("pixmap samples shorter than stride * height"));
    }
    let mut data = vec![0u8; w * h * 4];
    match n {
        3 => {
            for (drow, srow) in data.chunks_exact_mut(w * 4).zip(src.chunks(stride)) {
                for (d, s) in drow.chunks_exact_mut(4).zip(srow[..w * 3].chunks_exact(3)) {
                    d[0] = s[0];
                    d[1] = s[1];
                    d[2] = s[2];
                    d[3] = 255;
                }
            }
        }
        4 => {
            for (drow, srow) in data.chunks_exact_mut(w * 4).zip(src.chunks(stride)) {
                drow.copy_from_slice(&srow[..w * 4]);
            }
        }
        _ => return Err(Error::Invalid("unsupported pixmap component count")),
    }
    Ok(Rgba { width: w as u32, height: h as u32, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_matches_glspike() {
        assert_eq!(spread_pages(5, 20), vec![0, 1, 2, 3, 4]);
        let s = spread_pages(2000, 20);
        assert_eq!(s.len(), 20);
        assert_eq!((s[0], s[19]), (0, 1999));
        assert!(s.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn fit_irect_rounds_like_mupdf() {
        let b = Bounds { x0: 0.0, y0: 0.0, x1: 3370.0, y1: 2384.0 };
        let s = 1600.0 / 3370.0;
        let r = fit_irect(&b, s).unwrap();
        assert_eq!((r.x0, r.y0, r.x1), (0, 0, 1600));
        // DS2.2: an ordinary sheet keeps exactly the asked width.
        let r = fit_irect(&b, fit_scale(&b, 1600).unwrap()).unwrap();
        assert_eq!((r.x0, r.y0, r.x1), (0, 0, 1600));
    }

    #[test]
    fn fit_of_a_tall_page_stays_within_the_limits() {
        for (w, h) in [(100.0f32, 3000.0f32), (1.0, 8000.0), (3000.0, 100.0), (14400.0, 14400.0)] {
            let b = Bounds { x0: 0.0, y0: 0.0, x1: w, y1: h };
            let r = fit_irect(&b, fit_scale(&b, 1600).unwrap()).unwrap();
            let (pw, ph) = ((r.x1 - r.x0) as u64, (r.y1 - r.y0) as u64);
            assert!(pw * ph <= FIT_MAX_PX && pw.max(ph) <= FIT_MAX_SIDE as u64, "{w} x {h} pt gave {pw} x {ph}");
            assert!(pw > 0 && ph > 0);
        }
        // Up to 6.5 times taller than wide, nothing changes at 1600.
        let b = Bounds { x0: 0.0, y0: 0.0, x1: 1000.0, y1: 6500.0 };
        assert_eq!(fit_irect(&b, fit_scale(&b, 1600).unwrap()).unwrap().x1, 1600);
    }

    #[test]
    fn fit_of_a_page_with_no_usable_size_is_an_error() {
        let bad = [
            Bounds { x0: 0.0, y0: 0.0, x1: 0.0, y1: 792.0 },
            Bounds { x0: 0.0, y0: 0.0, x1: 612.0, y1: 0.0 },
            Bounds { x0: 0.0, y0: 0.0, x1: f32::INFINITY, y1: 792.0 },
            Bounds { x0: 0.0, y0: 0.0, x1: f32::NAN, y1: 792.0 },
            Bounds { x0: 10.0, y0: 0.0, x1: 5.0, y1: 792.0 },
        ];
        for b in bad {
            assert!(fit_scale(&b, 1600).is_err(), "{:?}", (b.x0, b.y0, b.x1, b.y1));
        }
        let far = Bounds { x0: 1e9, y0: 0.0, x1: 1e9 + 612.0, y1: 792.0 };
        assert!(fit_scale(&far, 1600).and_then(|s| fit_irect(&far, s)).is_err());
    }
}
