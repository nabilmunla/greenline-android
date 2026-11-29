//! Crash notes (added in 0.1.13): the phone closed the app with exit code 1 on a heavy sheet
//! (Android: EXIT_SELF, status 1), which is what MuPDF does on an error nothing catches. To find where,
//! the engine writes short notes to the system log (tag `GLDIAG`, read from an Android bug report):
//! - at process exit: the thread that called exit and its call stack (module + offset per frame);
//! - any Rust panic;
//! - debug builds only: every MuPDF error message on the engine thread (the text can carry words from
//!   the document, so release builds leave it out).
//! Nothing is written anywhere else and no file contents are logged.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::Once;

/// One line to the system log (Android) or stderr (elsewhere).
pub fn log(msg: &str) {
    #[cfg(target_os = "android")]
    {
        #[link(name = "log")]
        extern "C" {
            fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
        }
        let text = std::ffi::CString::new(msg.replace('\0', " ")).unwrap_or_default();
        // 6 = ANDROID_LOG_ERROR, so the lines survive the usual log filters.
        unsafe { __android_log_write(6, c"GLDIAG".as_ptr(), text.as_ptr()) };
    }
    #[cfg(not(target_os = "android"))]
    eprintln!("GLDIAG {msg}");
}

fn thread_label() -> String {
    let t = std::thread::current();
    let tid = unsafe { libc::gettid() };
    format!("{} tid {tid}", t.name().unwrap_or("?"))
}

extern "C" {
    fn _Unwind_Backtrace(trace: extern "C" fn(*mut c_void, *mut c_void) -> c_int, arg: *mut c_void) -> c_int;
    fn _Unwind_GetIP(ctx: *mut c_void) -> usize;
    fn atexit(cb: extern "C" fn()) -> c_int;
}

extern "C" fn collect(ctx: *mut c_void, arg: *mut c_void) -> c_int {
    let v = unsafe { &mut *(arg as *mut Vec<usize>) };
    let ip = unsafe { _Unwind_GetIP(ctx) };
    if ip != 0 {
        v.push(ip);
    }
    // 0 = _URC_NO_REASON (go on); 5 = _URC_END_OF_STACK (stop).
    if v.len() >= 48 { 5 } else { 0 }
}

/// The calling thread's stack, one frame per line: `#N module+0xOFFSET (symbol)`.
pub fn backtrace_lines() -> Vec<String> {
    let mut ips: Vec<usize> = Vec::with_capacity(48);
    unsafe { _Unwind_Backtrace(collect, &mut ips as *mut Vec<usize> as *mut c_void) };
    ips.iter()
        .enumerate()
        .map(|(i, &ip)| {
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            if unsafe { libc::dladdr(ip as *const c_void, &mut info) } != 0 && !info.dli_fname.is_null() {
                let path = unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy();
                let module = path.rsplit('/').next().unwrap_or("?").to_string();
                let off = ip.wrapping_sub(info.dli_fbase as usize);
                let sym = if info.dli_sname.is_null() {
                    String::new()
                } else {
                    format!(" ({})", unsafe { CStr::from_ptr(info.dli_sname) }.to_string_lossy())
                };
                format!("#{i:02} {module}+{off:#x}{sym}")
            } else {
                format!("#{i:02} {ip:#x}")
            }
        })
        .collect()
}

extern "C" fn at_exit() {
    log(&format!("exit called on thread {}", thread_label()));
    for l in backtrace_lines() {
        log(&l);
    }
}

unsafe extern "C" fn mupdf_error(_user: *mut c_void, message: *const c_char) {
    if message.is_null() {
        return;
    }
    let m = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    log(&format!("mupdf error on {}: {m}", thread_label()));
}

/// Once per process: the exit note and the panic note.
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        unsafe { atexit(at_exit) };
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log(&format!("panic on {}: {info}", thread_label()));
            prev(info);
        }));
    });
}

/// MuPDF error messages of the calling thread's context go to the log (call on each MuPDF thread).
pub fn watch_mupdf_errors() {
    unsafe { mupdf_sys::fz_set_error_callback(crate::guard::ctx(), Some(mupdf_error), std::ptr::null_mut()) };
}

#[cfg(test)]
mod tests {
    #[test]
    fn backtrace_names_this_module() {
        let lines = super::backtrace_lines();
        assert!(lines.len() >= 3, "{lines:?}");
        assert!(lines.iter().all(|l| l.starts_with('#')));
    }
}
