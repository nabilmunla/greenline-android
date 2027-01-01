//! Scratch: open a real sheet the way the app does (Open, ShowPage, a region), print events and RSS.
//! Run: GL_REAL_DIR=<folder of test sheets> GL_REAL_ONLY=<name without .pdf> cargo test --release -p greenline-engine --test real_open -- --ignored --nocapture
mod common;
use std::time::Duration;
use common::serial;
use greenline_engine::api::{Event, Request};
use greenline_engine::guard::GuardConfig;
use greenline_engine::worker::Engine;
use greenline_engine::{mem, FIT_WIDTH};

fn short(e: &Event) -> String {
    match e {
        Event::LowRes { page, w, h, ms, .. } => format!("LowRes{{page {page}, {w}x{h}, {ms:.1} ms}}"),
        Event::Fit { page, w, h, ms, list_ms, total_ms, pt_w, pt_h, .. } => format!("Fit{{page {page}, {w}x{h}, {ms:.1} ms, list {list_ms:.0}, total {total_ms:.0}, pt {pt_w}x{pt_h}}}"),
        Event::Tile { id, w, h, render_ms, .. } => format!("Tile{{id {id}, {w}x{h}, {render_ms:.1} ms}}"),
        other => format!("{other:?}"),
    }
}

#[test]
#[ignore = "needs GL_REAL_DIR"]
fn real_open() {
    let _g = serial();
    let dir = std::env::var("GL_REAL_DIR").expect("GL_REAL_DIR");
    let label = std::env::var("GL_REAL_ONLY").unwrap_or_else(|_| "f06".into());
    let path = std::path::Path::new(&dir).join(format!("{label}.pdf"));
    let e = Engine::start_with(GuardConfig::for_ram_mb(Some(15_600))).expect("start");
    let trim_ms: u64 = std::env::var("GL_TRIM_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let trim_kind: i32 = std::env::var("GL_TRIM_KIND").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if trim_ms > 0 {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(trim_ms));
                eprintln!("  -- trim kind {trim_kind}");
                greenline_engine::guard::request_trim(greenline_engine::guard::TrimKind::from_i32(trim_kind));
            }
        });
    }
    let file = std::fs::File::open(&path).expect("file");
    let open_path = if std::env::var("GL_FD").is_ok() {
        use std::os::fd::AsRawFd;
        format!("/proc/self/fd/{}", file.as_raw_fd())
    } else {
        path.to_str().unwrap().into()
    };
    eprintln!("open {}", if open_path.starts_with("/proc") { "by fd" } else { "by path" });
    assert!(e.send(Request::Open { path: open_path, journal: None, password: None }));
    assert!(e.send(Request::ShowPage { page: 0, fit_width: FIT_WIDTH }));
    let mut fit = None;
    loop {
        let ev = e.events().recv_timeout(Duration::from_secs(300)).expect("event");
        eprintln!("{label}: {}  rss {:.0} MB", short(&ev), mem::rss_mb());
        if let Event::Fit { pt_w, pt_h, .. } = ev { fit = Some((pt_w, pt_h)); break; }
        if let Event::Error { .. } = ev { break; }
    }
    if let Some((pw, ph)) = fit {
        for (i, z) in [2.0f32, 4.0, 16.0].into_iter().enumerate() {
            let x0 = ((pw * z - 1080.0) / 2.0).max(0.0) as i32;
            let y0 = ((ph * z - 2400.0) / 2.0).max(0.0) as i32;
            assert!(e.send(Request::Region { id: i as u64 + 1, page: 0, zoom: z, x0, y0, w: 1080, h: 2400, gen: i as u64 + 1 }));
            let ev = e.events().recv_timeout(Duration::from_secs(300)).expect("event");
            eprintln!("{label}: z{z} {}  rss {:.0} MB", short(&ev), mem::rss_mb());
        }
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    e.shutdown();
}