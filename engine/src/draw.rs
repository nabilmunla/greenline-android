//! Drawing into a pixmap with the device closed inside a MuPDF try (0.1.14 fix, see `csrc/draw.c`).
//!
//! `mupdf::Device` closes itself in `Drop` with no try: if closing throws (a draw aborted while a
//! clip was open), MuPDF ends the process. Every draw into a pixmap goes through [`draw`] instead,
//! which returns that throw as an ordinary error.
//!
//! TL.2: a page can be drawn (or recorded into a list) without its live annotations, or with only
//! them (the layer). With no live annotation the calls are exactly the ones before TL.2.

use std::ffi::{c_char, c_int, CStr};

use mupdf::{Cookie, DisplayList, Matrix, Page, Pixmap, Rect};
use mupdf_sys as sys;

extern "C" {
    fn gl_draw(
        ctx: *mut sys::fz_context,
        list: *mut sys::fz_display_list,
        page: *mut sys::fz_page,
        pix: *mut sys::fz_pixmap,
        ctm: sys::fz_matrix,
        area: sys::fz_rect,
        cookie: *mut sys::fz_cookie,
        nums: *const c_int,
        n: c_int,
        mode: c_int,
        msg: *mut c_char,
        msg_len: usize,
    ) -> c_int;
    fn gl_record_page(
        ctx: *mut sys::fz_context,
        list: *mut sys::fz_display_list,
        page: *mut sys::fz_page,
        cookie: *mut sys::fz_cookie,
        nums: *const c_int,
        n: c_int,
        msg: *mut c_char,
        msg_len: usize,
    ) -> c_int;
}

// Each wrapper's only field is its MuPDF pointer (mupdf 0.8.0: `Pixmap { inner: *mut fz_pixmap }`,
// `DisplayList { inner: NonNull<..> }`, `Page { inner: NonNull<..> }`, `Cookie { inner: *mut .. }`).
// Same size as a pointer means that pointer is the whole value.
const _: () = {
    use std::mem::size_of;
    assert!(size_of::<Pixmap>() == size_of::<*mut sys::fz_pixmap>());
    assert!(size_of::<DisplayList>() == size_of::<*mut sys::fz_display_list>());
    assert!(size_of::<Page>() == size_of::<*mut sys::fz_page>());
    assert!(size_of::<Cookie>() == size_of::<*mut sys::fz_cookie>());
};

/// The MuPDF pointer inside a one-pointer `mupdf` wrapper (see the asserts above). Borrowed: the
/// wrapper keeps ownership.
fn raw<T, P>(v: &T) -> *mut P {
    // SAFETY: `T` is one of the wrappers asserted above: exactly one pointer.
    unsafe { std::mem::transmute_copy::<T, *mut P>(v) }
}

/// What to draw: a recorded display list (with the area to replay), or a page straight from its file
/// without the annotations numbered in the slice (the live ones; empty: the whole page, as before), or
/// only those annotations (the layer).
pub(crate) enum Source<'a> {
    List(&'a DisplayList, Rect),
    Page(&'a Page, &'a [i32]),
    Annots(&'a Page, &'a [i32]),
}

fn mupdf_error(code: c_int, msg: &[c_char]) -> crate::Error {
    let message = unsafe { CStr::from_ptr(msg.as_ptr()) }.to_string_lossy().into_owned();
    crate::Error::Mupdf(mupdf::Error::MuPdf(mupdf::error::MuPdfError { code, message }))
}

/// Draw `src` into `pix` at `ctm`, with an optional cookie (progress and abort). An aborted draw may
/// return `Ok` (partly drawn) or `Err` (the device could not close cleanly); either way the caller
/// checks its own abort flag first.
pub(crate) fn draw(src: Source<'_>, pix: &Pixmap, ctm: &Matrix, cookie: Option<&Cookie>) -> crate::Result<()> {
    let (list, page, area, nums, mode): (*mut sys::fz_display_list, *mut sys::fz_page, Rect, &[i32], c_int) = match src {
        Source::List(l, area) => (raw(l), std::ptr::null_mut(), area, &[], 0),
        Source::Page(p, skip) => (std::ptr::null_mut(), raw(p), Rect::INF, skip, 0),
        Source::Annots(p, only) => (std::ptr::null_mut(), raw(p), Rect::INF, only, 1),
    };
    let cookie: *mut sys::fz_cookie = cookie.map_or(std::ptr::null_mut(), raw);
    let mut msg = [0 as c_char; 256];
    // SAFETY: every pointer is live for the call (borrowed above) and the context is this thread's.
    let code = unsafe {
        gl_draw(
            crate::guard::ctx(),
            list,
            page,
            raw(pix),
            ctm.clone().into(),
            area.into(),
            cookie,
            nums.as_ptr(),
            nums.len() as c_int,
            mode,
            msg.as_mut_ptr(),
            msg.len(),
        )
    };
    if code == 0 {
        return Ok(());
    }
    Err(mupdf_error(code, &msg))
}

/// Record `page` into `list` without the annotations numbered in `skip` (the device is closed inside a
/// MuPDF try). Like `Page::run_with_cookie` on a list device, which the engine keeps using when nothing
/// on the page is live.
pub(crate) fn record(list: &DisplayList, page: &Page, cookie: &Cookie, skip: &[i32]) -> crate::Result<()> {
    let mut msg = [0 as c_char; 256];
    // SAFETY: as in `draw`.
    let code = unsafe {
        gl_record_page(crate::guard::ctx(), raw(list), raw(page), raw(cookie), skip.as_ptr(), skip.len() as c_int, msg.as_mut_ptr(), msg.len())
    };
    if code == 0 {
        return Ok(());
    }
    Err(mupdf_error(code, &msg))
}
