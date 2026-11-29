//! 0.1.13 diagnostic: an error MuPDF does not catch ends the process with exit code 1 (what the phone
//! recorded); the exit note must name the thread and its stack.
use std::process::Command;

#[test]
fn uncaught_mupdf_error_is_noted_at_exit() {
    if std::env::var("GL_DIAG_CHILD").is_ok() {
        greenline_engine::diag::install();
        std::thread::Builder::new()
            .name("gl-child".into())
            .spawn(move || {
                // SAFETY: the context pointer is the only field of mupdf::Context (asserted in guard.rs);
                // fz_throw outside any fz_try is exactly the uncaught case.
                let c = mupdf::Context::get();
                let r: *mut mupdf_sys::fz_context = unsafe { std::mem::transmute(c) };
                unsafe { mupdf_sys::fz_throw(r, 1, c"test error".as_ptr()) };
            })
            .unwrap()
            .join()
            .unwrap();
        unreachable!();
    }
    let exe = std::env::current_exe().unwrap();
    let out = Command::new(exe)
        .args(["uncaught_mupdf_error_is_noted_at_exit", "--exact", "--nocapture", "--test-threads=1"])
        .env("GL_DIAG_CHILD", "1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    eprintln!("{err}");
    assert_eq!(out.status.code(), Some(1), "MuPDF's uncaught error exits with 1");
    assert!(err.contains("GLDIAG exit called on thread gl-child"), "the note names the thread");
    assert!(err.contains("GLDIAG #"), "with stack frames");
}