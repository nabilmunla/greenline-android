//! Host test of the app's `gl` protocol (task 2b.6): the pure request -> reply function in
//! `app/src-tauri/src/protocol.rs`, run against the real engine worker on a synthetic sheet.
//!
//! The app crate itself cannot build on the host (Tauri needs webkit2gtk), so this test compiles
//! protocol.rs directly; under `cfg(test)` it leaves out its Tauri glue and needs only std and this
//! crate. Run: `cargo test --release -p greenline-engine -j 8 --test app_protocol`.

mod common;

#[allow(dead_code)]
#[path = "../../app/src-tauri/src/protocol.rs"]
mod protocol;

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{non_white, serial, tiny_pdf};
use greenline_engine::api::{AnnotData, AnnotKind, EditOp, EditStep, Event, Request};
use greenline_engine::worker::{Engine, EngineClient};
use greenline_engine::{Rgba, TILE_SIZE};
use protocol::{handle, Backend, LayerParams, Reply, StoredImage, TileDone, TileParams, TileRouter};

const WAIT: Duration = Duration::from_secs(60);

/// What the app's `Host` is, minus Tauri: the client, the tile router, an image store.
struct TestHost {
    client: EngineClient,
    tiles: TileRouter,
    images: Mutex<Vec<(u64, StoredImage)>>,
}

impl Backend for TestHost {
    fn tile(&self, t: TileParams, done: TileDone) {
        self.tiles.queue(&self.client, t, done);
    }
    fn layer(&self, p: LayerParams, done: TileDone) {
        self.tiles.queue_layer(&self.client, p, done);
    }
    fn take_image(&self, id: u64) -> Option<StoredImage> {
        let mut g = self.images.lock().unwrap();
        let i = g.iter().position(|(k, _)| *k == id)?;
        Some(g.remove(i).1)
    }
}

/// Start the engine with a dispatcher thread like the app's: tile events go to the router, the rest
/// to the returned channel.
fn start() -> (Arc<TestHost>, mpsc::Receiver<Event>) {
    let engine = Engine::start().expect("engine");
    let host = Arc::new(TestHost { client: engine.client(), tiles: TileRouter::default(), images: Mutex::new(Vec::new()) });
    let (tx, rx) = mpsc::channel();
    let h = host.clone();
    std::thread::spawn(move || {
        for ev in engine.events().iter() {
            if let Some(other) = h.tiles.route(ev) {
                if tx.send(other).is_err() {
                    break;
                }
            }
        }
        h.tiles.fail_all();
        // `engine` drops here: Shutdown + join.
    });
    (host, rx)
}

fn open_tiny(host: &TestHost, events: &mpsc::Receiver<Event>) {
    assert!(host.client.send(Request::Open { path: tiny_pdf().to_str().unwrap().into(), journal: None, password: None }));
    match events.recv_timeout(WAIT).expect("no Opened") {
        Event::Opened { pages, .. } => assert_eq!(pages, 3),
        other => panic!("expected Opened, got {other:?}"),
    }
}

/// Run `handle` and wait for its reply (sync replies and engine-answered ones alike).
fn request(host: &TestHost, method: &str, path: &str, query: Option<&str>) -> Reply {
    let (tx, rx) = mpsc::channel();
    handle(method, path, query, host, move |r| {
        let _ = tx.send(r);
    });
    rx.recv_timeout(WAIT).expect("no reply")
}

fn get(host: &TestHost, path: &str, query: &str) -> Reply {
    request(host, "GET", path, Some(query))
}

fn assert_cors(r: &Reply) {
    assert_eq!(r.get("Access-Control-Allow-Origin"), Some("http://tauri.localhost"));
    let exposed: Vec<&str> = r.get("Access-Control-Expose-Headers").expect("expose header").split(", ").collect();
    for h in ["X-Gl-Render-Ms", "X-Gl-W", "X-Gl-H"] {
        assert!(exposed.contains(&h), "{h} not exposed: {exposed:?}");
    }
}

#[test]
fn tile_is_raw_rgba_4mib_with_headers_and_gen() {
    let _g = serial();
    let (host, events) = start();
    open_tiny(&host, &events);

    // Zoom 4 of the 612 x 792 pt page 1: this tile covers the blue rectangle.
    let r = get(&host, "/tile", "page=0&zoom=4&x0=1024&y0=2048&gen=7");
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), 1024 * 1024 * 4, "4 MiB body");
    assert_cors(&r);
    assert_eq!(r.get("X-Gl-W"), Some("1024"));
    assert_eq!(r.get("X-Gl-H"), Some("1024"));
    assert_eq!(r.get("X-Gl-Gen"), Some("7"), "gen passed through the engine and back");
    assert_eq!(r.get("Content-Type"), Some("application/octet-stream"));
    let render_ms: f64 = r.get("X-Gl-Render-Ms").expect("render ms").parse().expect("render ms is a number");
    let wait_ms: f64 = r.get("X-Gl-Wait-Ms").expect("wait ms").parse().expect("wait ms is a number");
    assert!(render_ms >= 0.0 && wait_ms >= render_ms, "render {render_ms} ms, wait {wait_ms} ms");
    let img = Rgba { width: TILE_SIZE, height: TILE_SIZE, data: r.body };
    assert!(img.data.chunks_exact(4).all(|p| p[3] == 255), "opaque RGBA");
    assert!(non_white(&img) > 10_000, "the tile shows the page content");
    eprintln!("  tile: {} bytes, render {render_ms:.1} ms, handler->answer {wait_ms:.1} ms", img.data.len());

    // A second gen is passed through as well.
    let r = get(&host, "/tile", "page=2&zoom=1.5&x0=-10&y0=0&gen=123456789012");
    assert_eq!((r.status, r.body.len()), (200, 1024 * 1024 * 4));
    assert_eq!(r.get("X-Gl-Gen"), Some("123456789012"));

    // A tile of an older view generation is skipped unrendered: 204, its gen echoed.
    let r = get(&host, "/tile", "page=0&zoom=4&x0=0&y0=0&gen=8");
    assert_eq!((r.status, r.get("X-Gl-Gen")), (204, Some("8")));
    assert!(r.body.is_empty());
    assert_cors(&r);

    // Engine refusals come back as 422 with the fixed code (3 = PageOutOfRange), never text.
    let r = get(&host, "/tile", "page=99&zoom=4&x0=0&y0=0&gen=123456789013");
    assert_eq!(r.status, 422);
    assert_eq!(r.get("X-Gl-Error"), Some("3"));
    assert!(r.body.is_empty());
    assert_cors(&r);
    assert_eq!(host.tiles.waiting(), 0, "every tile answered exactly once");
}

/// 2c.2: a region of any size up to 4096 per side comes back at that size, and its pixels match the
/// 1024 tile at the same origin (it is the same render, just larger).
#[test]
fn region_is_served_at_its_size_and_matches_the_tile() {
    let _g = serial();
    let (host, events) = start();
    open_tiny(&host, &events);
    let tile = get(&host, "/tile", "page=0&zoom=4&x0=1024&y0=2048&gen=30");
    assert_eq!(tile.status, 200);
    let r = get(&host, "/tile", "page=0&zoom=4&x0=1024&y0=2048&w=1080&h=2400&gen=31");
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), 1080 * 2400 * 4);
    assert_eq!((r.get("X-Gl-W"), r.get("X-Gl-H")), (Some("1080"), Some("2400")));
    for y in 0..1024usize {
        let a = &tile.body[y * 1024 * 4..(y + 1) * 1024 * 4];
        let b = &r.body[y * 1080 * 4..y * 1080 * 4 + 1024 * 4];
        assert!(a == b, "row {y} differs between the region and the tile");
    }
    assert_eq!(host.tiles.waiting(), 0);
}

#[test]
fn malformed_requests_get_400_without_touching_the_engine() {
    // No document is open and no engine call is made: these are answered by the parser.
    let (host, _events) = start();
    for q in [
        "",
        "page=0&zoom=4&x0=0&y0=0",              // gen missing
        "page=0&zoom=4&x0=0&y0=0&gen=abc",      // not a number
        "page=0&zoom=4&x0=0&y0=0&gen=-1",       // gen is unsigned
        "page=-1&zoom=4&x0=0&y0=0&gen=1",       // negative page
        "page=0&zoom=0&x0=0&y0=0&gen=1",        // zoom must be > 0
        "page=0&zoom=NaN&x0=0&y0=0&gen=1",      // not finite
        "page=0&zoom=1000&x0=0&y0=0&gen=1",     // above MAX_ZOOM
        "page=0&zoom=4&x0=0.5&y0=0&gen=1",      // pixel origin is an integer
        "page=0&zoom=4&x0=0&y0=0&gen=1&gen=2",  // repeated key
        "page=0&zoom=4&x0&y0=0&gen=1",          // pair without '='
        "page=0&zoom=4&x0=%30&y0=0&gen=1",      // percent-encoding is not accepted
        "page=0&zoom=4&x0=0&y0=0&gen=1&w=0",    // region side 0 (2c.2)
        "page=0&zoom=4&x0=0&y0=0&gen=1&h=4097", // region side above 4096
        "page=0&zoom=4&x0=0&y0=0&gen=1&w=-5",   // region side is unsigned
    ] {
        let r = get(&host, "/tile", q);
        assert_eq!(r.status, 400, "query {q:?}");
        assert!(r.body.is_empty());
        assert_cors(&r);
    }
    assert_eq!(request(&host, "GET", "/tile", None).status, 400);
    // DS.5 / BUG-08: an origin far outside any page is refused at the boundary.
    assert_eq!(get(&host, "/tile", "page=0&zoom=1&x0=2147482624&y0=0&w=4096&h=16&gen=1").status, 400);
    assert_eq!(get(&host, "/tile", "page=0&zoom=1&x0=0&y0=-2147482624&w=16&h=16&gen=1").status, 400);
    // DS.5 / BUG-20: replies are readable by the app's own page only, not by any origin.
    assert_eq!(get(&host, "/img", "id=x").get("Access-Control-Allow-Origin"), Some("http://tauri.localhost"));
    assert_eq!(get(&host, "/img", "id=x").status, 400);
    assert_eq!(get(&host, "/img", "").status, 400);
    assert_eq!(get(&host, "/nope", "id=1").status, 404);
    assert_eq!(request(&host, "POST", "/tile", Some("page=0&zoom=4&x0=0&y0=0&gen=1")).status, 405);
    assert_eq!(request(&host, "OPTIONS", "/tile", None).status, 204);
    assert_eq!(host.tiles.waiting(), 0);
}

#[test]
fn img_is_served_once() {
    let (host, _events) = start();
    let (w, h) = (600u32, 776u32);
    host.images.lock().unwrap().push((5, StoredImage { rgba: vec![255; (w * h * 4) as usize], w, h, ms: 12.0 }));
    let r = get(&host, "/img", "id=5");
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), (w * h * 4) as usize);
    assert_eq!((r.get("X-Gl-W"), r.get("X-Gl-H"), r.get("X-Gl-Render-Ms")), (Some("600"), Some("776"), Some("12.0")));
    assert_cors(&r);
    assert_eq!(get(&host, "/img", "id=5").status, 404, "taken on the first fetch");
}

#[test]
fn tiles_without_a_document_are_answered() {
    let _g = serial();
    let (host, _events) = start();
    // 1 = NoDocument. The app's close fence relies on exactly this: an answer after Close.
    let r = get(&host, "/tile", "page=0&zoom=1&x0=0&y0=0&gen=0");
    assert_eq!((r.status, r.get("X-Gl-Error")), (422, Some("1")));
}

// ---------------------------------------------------------------------------------------------
// TL.6: the layer route, and one id space for Tile, Region and Layer requests.

/// A well-formed layer query; `extra` is appended.
fn layer_q(extra: &str) -> String {
    format!("id=1&page=0&zoom=1&x0=0&y0=0&w=612&h=792&gen=5&rev=1{extra}")
}

/// Add a red filled square at page points [100, 100, 300, 300] of page 0 and wait for `Edited`.
fn add_square(host: &TestHost, events: &mpsc::Receiver<Event>) -> u64 {
    let mut d = AnnotData::new(AnnotKind::Square);
    d.rect = [100.0, 100.0, 300.0, 300.0];
    d.color = [1.0, 0.0, 0.0];
    d.fill = Some([1.0, 0.0, 0.0]);
    d.width = 2.0;
    let step = EditStep { ops: vec![EditOp::Add { page: 0, name: String::new(), data: d }] };
    assert!(host.client.send(Request::Edit { seq: 1, step }));
    match events.recv_timeout(WAIT).expect("no Edited") {
        Event::Edited { seq: 1, page: 0, rev, .. } => rev,
        other => panic!("expected Edited, got {other:?}"),
    }
}

#[test]
fn layer_route_refuses_bad_queries_with_400() {
    let _g = serial();
    // No document and no engine call: the parser answers.
    let (host, _events) = start();
    for q in [
        "",
        "page=0&zoom=1&x0=0&y0=0&w=612&h=792&gen=5",            // rev missing
        "page=0&zoom=1&x0=0&y0=0&w=612&h=792&rev=1",            // gen missing
        "page=0&zoom=1&x0=0&y0=0&h=792&gen=5&rev=1",            // w missing (a layer has no default size)
        "page=0&zoom=1&x0=0&y0=0&w=612&gen=5&rev=1",            // h missing
        "zoom=1&x0=0&y0=0&w=612&h=792&gen=5&rev=1",             // page missing
        "page=0&x0=0&y0=0&w=612&h=792&gen=5&rev=1",             // zoom missing
        "page=0&zoom=1&y0=0&w=612&h=792&gen=5&rev=1",           // x0 missing
        "page=0&zoom=1&x0=0&w=612&h=792&gen=5&rev=1",           // y0 missing
        "page=0&zoom=1&x0=0&y0=0&w=0&h=792&gen=5&rev=1",        // w = 0
        "page=0&zoom=1&x0=0&y0=0&w=612&h=0&gen=5&rev=1",        // h = 0
        "page=0&zoom=1&x0=0&y0=0&w=4097&h=792&gen=5&rev=1",     // w above 4096
        "page=0&zoom=1&x0=0&y0=0&w=612&h=4097&gen=5&rev=1",     // h above 4096
        "page=0&zoom=1&x0=0&y0=0&w=-1&h=792&gen=5&rev=1",       // w is unsigned
        "page=-1&zoom=1&x0=0&y0=0&w=612&h=792&gen=5&rev=1",     // negative page
        "page=0&zoom=0&x0=0&y0=0&w=612&h=792&gen=5&rev=1",      // zoom > 0
        "page=0&zoom=NaN&x0=0&y0=0&w=612&h=792&gen=5&rev=1",    // finite
        "page=0&zoom=1000&x0=0&y0=0&w=612&h=792&gen=5&rev=1",   // above MAX_ZOOM
        "page=0&zoom=1&x0=0.5&y0=0&w=612&h=792&gen=5&rev=1",    // integer origin
        "page=0&zoom=1&x0=2147482624&y0=0&w=612&h=792&gen=5&rev=1", // origin far outside any page
        "page=0&zoom=1&x0=0&y0=0&w=612&h=792&gen=5&rev=-1",     // rev is unsigned
        "page=0&zoom=1&x0=0&y0=0&w=612&h=792&gen=5&rev=1&rev=2", // repeated key
        "id=abc&page=0&zoom=1&x0=0&y0=0&w=612&h=792&gen=5&rev=1", // id, when given, is a number
    ] {
        let r = get(&host, "/layer", q);
        assert_eq!(r.status, 400, "query {q:?}");
        assert!(r.body.is_empty());
        assert_cors(&r);
    }
    assert_eq!(request(&host, "GET", "/layer", None).status, 400);
    assert_eq!(request(&host, "POST", "/layer", Some(&layer_q(""))).status, 405);
    assert_eq!(request(&host, "OPTIONS", "/layer", None).status, 204);
    // The edges that are fine reach the engine (no document: 422, code 1), never 400.
    for q in ["page=0&zoom=1&x0=0&y0=0&w=1&h=1&gen=0&rev=0", "page=0&zoom=64&x0=-5&y0=0&w=4096&h=4096&gen=0&rev=0"] {
        let r = get(&host, "/layer", q);
        assert_eq!((r.status, r.get("X-Gl-Error")), (422, Some("1")), "query {q:?}");
    }
    assert_eq!(host.tiles.waiting(), 0);
}

#[test]
fn layer_route_skips_then_replies_with_pixels_after_an_edit() {
    let _g = serial();
    let (host, events) = start();
    open_tiny(&host, &events);

    // Nothing live yet: the engine skips the layer; the page reads 204 as "no layer".
    let r = get(&host, "/layer", &layer_q(""));
    assert_eq!((r.status, r.get("X-Gl-Gen")), (204, Some("5")));
    assert!(r.body.is_empty());
    assert_cors(&r);

    let rev = add_square(&host, &events);
    assert_eq!(rev, 1);
    let r = get(&host, "/layer", &layer_q(""));
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), 612 * 792 * 4);
    assert_cors(&r);
    assert_eq!((r.get("X-Gl-W"), r.get("X-Gl-H")), (Some("612"), Some("792")));
    assert_eq!((r.get("X-Gl-Gen"), r.get("X-Gl-Rev"), r.get("X-Gl-Id")), (Some("5"), Some("1"), Some("1")));
    assert_eq!(r.get("Content-Type"), Some("application/octet-stream"));
    assert!(r.get("Access-Control-Expose-Headers").unwrap().contains("X-Gl-Rev"));
    let px = |x: usize, y: usize| &r.body[(y * 612 + x) * 4..(y * 612 + x) * 4 + 4];
    assert_eq!(px(5, 5)[3], 0, "see-through where nothing is drawn");
    assert_eq!(px(200, 200), [255, 0, 0, 255], "straight-alpha red inside the square");
    let covered = r.body.chunks_exact(4).filter(|p| p[3] > 0).count();
    assert!((38_000..48_000).contains(&covered), "about the 200 x 200 square: {covered} pixels");

    // A sub-area at another zoom: x0 / y0 are device pixels at that zoom (point 100 at zoom 2 = pixel 200).
    let r = get(&host, "/layer", "page=0&zoom=2&x0=200&y0=200&w=300&h=300&gen=6&rev=1");
    assert_eq!((r.status, r.body.len()), (200, 300 * 300 * 4));
    assert_eq!(&r.body[(10 * 300 + 10) * 4..(10 * 300 + 10) * 4 + 4], [255, 0, 0, 255]);
    assert_eq!(host.tiles.waiting(), 0);
}
/// Start `handle` for one request and give back the receiver of its reply, without waiting.
fn request_async(host: &TestHost, path: &str, query: &str) -> mpsc::Receiver<Reply> {
    let (tx, rx) = mpsc::channel();
    handle("GET", path, Some(query), host, move |r| {
        let _ = tx.send(r);
    });
    rx
}

/// TL2-1: Tile, Region and Layer requests share one id counter and one waiter table, so an `Error` or a
/// skip carrying an id always finds its own waiter. Queued together (tile and region first, so they are
/// still waiting when the layers, which the engine serves ahead of tiles, fail and skip): each gets its
/// own answer.
#[test]
fn a_failing_layer_and_a_waiting_tile_each_get_their_own_answer() {
    let _g = serial();
    let (host, events) = start();
    open_tiny(&host, &events);
    let tile = request_async(&host, "/tile", "page=0&zoom=4&x0=1024&y0=2048&gen=41");
    let region = request_async(&host, "/tile", "page=0&zoom=2&x0=0&y0=0&w=500&h=400&gen=41");
    let failing = request_async(&host, "/layer", "page=99&zoom=1&x0=0&y0=0&w=100&h=100&gen=42&rev=0");
    let nothing_live = request_async(&host, "/layer", "page=0&zoom=1&x0=0&y0=0&w=100&h=100&gen=42&rev=0");
    let tile_r = tile.recv_timeout(WAIT).expect("the tile was never answered");
    let region_r = region.recv_timeout(WAIT).expect("the region was never answered");
    let failing_r = failing.recv_timeout(WAIT).expect("the failing layer was never answered");
    let skipped_r = nothing_live.recv_timeout(WAIT).expect("the skipped layer was never answered");
    assert_eq!((tile_r.status, tile_r.body.len()), (200, 1024 * 1024 * 4), "the tile got its tile, not the layer's error");
    assert_eq!((region_r.status, region_r.body.len()), (200, 500 * 400 * 4));
    assert_eq!((failing_r.status, failing_r.get("X-Gl-Error")), (422, Some("3")), "PageOutOfRange, for the layer");
    assert_eq!((skipped_r.status, skipped_r.get("X-Gl-Gen")), (204, Some("42")));
    assert_eq!(host.tiles.waiting(), 0, "every request answered exactly once");
}

/// Ids across kinds never repeat: with the layer taking its id from the router's counter, an `Error`
/// for the layer's id cannot be mistaken for the id of a tile queued before or after it.
#[test]
fn an_error_for_a_layer_does_not_answer_a_tile_with_the_same_number() {
    let _g = serial();
    let (host, events) = start();
    open_tiny(&host, &events);
    // Many alternating requests: if the kinds counted separately, a layer error would meet a tile id.
    let mut waits = Vec::new();
    for i in 0..12u64 {
        // (the same gens throughout: a newer one would make the engine skip the older tile or layer)
        let q = format!("page=0&zoom=1&x0={}&y0=0&gen=100", i * 10);
        waits.push(("tile", request_async(&host, "/tile", &q)));
        let l = "page=99&zoom=1&x0=0&y0=0&w=50&h=50&gen=200&rev=0".to_string();
        waits.push(("layer", request_async(&host, "/layer", &l)));
    }
    for (kind, rx) in waits {
        let r = rx.recv_timeout(WAIT).expect("unanswered");
        match kind {
            "tile" => assert_eq!(r.status, 200, "a tile must get its own tile"),
            _ => assert_eq!((r.status, r.get("X-Gl-Error")), (422, Some("3"))),
        }
    }
    assert_eq!(host.tiles.waiting(), 0);
}

/// An engine that is gone fails a waiting layer request (503), and the table is left empty.
#[test]
fn an_engine_that_is_gone_fails_a_waiting_layer_request() {
    let _g = serial();
    let (host, events) = start();
    open_tiny(&host, &events);
    // Shutdown first, then the layer: the worker stops before it reaches the layer, which is dropped
    // unanswered; the dispatcher's `fail_all` (channel closed) is then the only thing that can answer it.
    assert!(host.client.send(Request::Shutdown));
    let rx = request_async(&host, "/layer", &layer_q(""));
    let r = rx.recv_timeout(WAIT).expect("a layer request waiting on a dead engine was never answered");
    assert_eq!(r.status, 503);
    assert!(r.body.is_empty());
    assert_cors(&r);
    // Once it is gone, a new request is refused at once (the send fails).
    let r = get(&host, "/layer", &layer_q(""));
    assert_eq!(r.status, 503);
    assert_eq!(host.tiles.waiting(), 0);
}
// ---------------------------------------------------------------------------------------------
// TL.17: the app's "save into the original" steps (app/src-tauri/src/saveinto_core.rs), on the host.

#[allow(dead_code)]
#[path = "../../app/src-tauri/src/saveinto_core.rs"]
mod saveinto_core;

mod save_into {
    use super::saveinto_core::{may_save_into, recover_answer, recover_start, retry_flag, save_into, unreachable_answer, Gate, IntoBase, IntoOutcome, RecoverStart, WAITING};
    use greenline_engine::saveback::{FdFile, Recovery, TailFile};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};

    fn tmp(name: &str) -> PathBuf {
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
    }

    /// An original of `base` bytes and the engine's new file: the same bytes + a 3,000-byte tail.
    fn files(name: &str) -> (PathBuf, PathBuf, Vec<u8>, Vec<u8>) {
        let before: Vec<u8> = (0..150_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        let mut after = before.clone();
        after.extend((0..3_000u32).map(|i| (i % 251) as u8));
        let (o, t) = (tmp(&format!("si-{name}.pdf")), tmp(&format!("si-{name}-temp.pdf")));
        std::fs::write(&o, &before).unwrap();
        std::fs::write(&t, &after).unwrap();
        (o, t, before, after)
    }

    /// Counts writes and set_len calls; fails every write after `fail_after` bytes (None: never).
    struct Probe {
        inner: FdFile,
        writes: u64,
        written: u64,
        fail_after: Option<u64>,
        fail_put_back: bool,
    }

    impl TailFile for Probe {
        fn len(&self) -> io::Result<u64> {
            self.inner.len()
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read_at(off, buf)
        }
        fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            if let Some(k) = self.fail_after {
                if self.written >= k {
                    if !self.fail_put_back {
                        // the first failure is reported; the storage is back for the put-back
                        self.fail_after = None;
                    }
                    return Err(io::Error::other("gone"));
                }
                let n = buf.len().min((k - self.written) as usize);
                let n = self.inner.write_at(off, &buf[..n])?;
                self.written += n as u64;
                return Ok(n);
            }
            self.inner.write_at(off, buf)
        }
        fn set_len(&mut self, len: u64) -> io::Result<()> {
            if self.fail_put_back && self.fail_after.is_some() {
                return Err(io::Error::other("gone"));
            }
            self.inner.set_len(len)
        }
        fn sync(&mut self) -> io::Result<()> {
            self.inner.sync()
        }
    }

    fn run(name: &str, base_change: impl FnOnce(&mut IntoBase), fail_after: Option<u64>, fail_put_back: bool) -> (IntoOutcome, u64, Vec<u8>, Vec<u8>, Vec<u8>) {
        run_inc(name, base_change, fail_after, fail_put_back, true)
    }

    fn run_inc(name: &str, base_change: impl FnOnce(&mut IntoBase), fail_after: Option<u64>, fail_put_back: bool, incremental: bool) -> (IntoOutcome, u64, Vec<u8>, Vec<u8>, Vec<u8>) {
        let (orig, temp, before, after) = files(name);
        let read = File::open(&orig).unwrap();
        let mut base = IntoBase::of_fd(read.as_raw_fd()).unwrap();
        base_change(&mut base);
        let write = OpenOptions::new().read(true).write(true).open(&orig).unwrap();
        let mut probe = Probe { inner: FdFile { fd: write.as_raw_fd() }, writes: 0, written: 0, fail_after, fail_put_back };
        let (marker, backup) = (tmp(&format!("si-{name}.marker")), tmp(&format!("si-{name}.backup")));
        let _ = (std::fs::remove_file(&marker), std::fs::remove_file(&backup));
        let out = save_into(read.as_raw_fd(), write.as_raw_fd(), &mut probe, base, incremental, &temp, "recent-1", &marker, &backup);
        (out, probe.writes, std::fs::read(&orig).unwrap(), before, after)
    }

    // ---- TL.21

    /// R8: after the engine's `Saved{incremental: false}` (a repaired file written in full) the original is
    /// not written: DAMAGED, and `apply` is never reached (no write, no marker).
    #[test]
    fn a_save_written_in_full_is_damaged_and_never_reaches_apply() {
        let (out, writes, now, before, _) = run_inc("full", |_| {}, None, false, false);
        assert_eq!(out, IntoOutcome::Refused("DAMAGED"));
        assert_eq!(writes, 0, "apply is never called");
        assert_eq!(now, before);
        assert!(!tmp("si-full.marker").exists() && !tmp("si-full.backup").exists(), "no marker, no backup");
    }

    /// R3: while a "save into" marker waits (a put-back for the next start), or while start-up recovery
    /// runs, every save into an original is refused with one fixed code before any file is opened; the
    /// marker and the backup stay byte for byte.
    #[test]
    fn a_waiting_put_back_blocks_every_save_into_before_any_file_is_opened() {
        let (marker, backup) = (tmp("si-wait.marker"), tmp("si-wait.backup"));
        std::fs::write(&marker, b"GLSAVEBACK 1\nfile recent-1\n(synthetic)\n").unwrap();
        std::fs::write(&backup, b"old tail bytes").unwrap();
        let gate = Gate::default();
        assert_eq!(may_save_into(&marker, &gate), Err(WAITING));
        assert_eq!(std::fs::read(&marker).unwrap(), b"GLSAVEBACK 1\nfile recent-1\n(synthetic)\n");
        assert_eq!(std::fs::read(&backup).unwrap(), b"old tail bytes");
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(may_save_into(&marker, &gate), Ok(()));
        assert!(gate.begin(), "recovery starts");
        assert_eq!(may_save_into(&marker, &gate), Err(WAITING), "refused while recovery runs");
        gate.end();
        assert_eq!(may_save_into(&marker, &gate), Ok(()));
    }

    /// R3: a file opened while start-up recovery runs waits for it to end.
    #[test]
    fn a_file_opened_while_recovery_runs_waits_for_it() {
        let gate = std::sync::Arc::new(Gate::default());
        assert!(gate.begin());
        let g = gate.clone();
        let t = std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let done = g.wait(std::time::Duration::from_secs(10));
            (done, t0.elapsed())
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        gate.end();
        let (done, waited) = t.join().unwrap();
        assert!(done, "the wait ended because recovery ended");
        assert!(waited >= std::time::Duration::from_millis(250), "it waited: {waited:?}");
        // nothing running: no wait at all
        assert!(gate.wait(std::time::Duration::from_millis(1)));
    }

    fn marker_pair(name: &str) -> (PathBuf, PathBuf) {
        let (marker, backup) = (tmp(&format!("si-{name}.marker")), tmp(&format!("si-{name}.backup")));
        let m = greenline_engine::saveback::Marker {
            file: "recent-1".into(),
            base: 10,
            base_fp: 1,
            old_tail_len: 0,
            old_tail_sha: greenline_engine::sha256::sha256(&[]),
            new_tail_len: 5,
            new_tail_sha: greenline_engine::sha256::sha256(b"12345"),
        };
        m.write(&marker).unwrap();
        std::fs::write(&backup, b"").unwrap();
        let _ = std::fs::remove_file(retry_flag(&marker));
        (marker, backup)
    }

    /// R6: markers that end. LEFT_ALONE is said once, then the marker and backup are retired; RETRY keeps
    /// the marker, is said at the first start only and tried again quietly after; a removed Recents
    /// entry or a lost write grant is LEFT_ALONE once, then retired.
    #[test]
    fn markers_that_end() {
        // the file does not match the marker
        let (marker, backup) = marker_pair("end-other");
        assert_eq!(recover_answer(Recovery::NotTheFile, &marker, &backup), "LEFT_ALONE");
        assert!(!marker.exists() && !backup.exists(), "retired");
        assert_eq!(recover_start(&marker, &backup), RecoverStart::Nothing, "the next start says nothing");
        // a damaged marker
        let (marker, backup) = marker_pair("end-torn");
        let text = std::fs::read(&marker).unwrap();
        std::fs::write(&marker, &text[..text.len() / 2]).unwrap();
        assert_eq!(recover_start(&marker, &backup), RecoverStart::LeftAlone);
        assert!(!marker.exists() && !backup.exists(), "retired");
        assert_eq!(recover_start(&marker, &backup), RecoverStart::Nothing);
        // the file cannot be reached for now: said once, then tried again quietly; the marker stays
        let (marker, backup) = marker_pair("end-retry");
        assert_eq!(recover_start(&marker, &backup), RecoverStart::Open("recent-1".into()));
        assert_eq!(unreachable_answer("STORAGE", &marker, &backup), "RETRY");
        assert_eq!(recover_answer(Recovery::Failed, &marker, &backup), "RETRY_QUIET");
        assert_eq!(unreachable_answer("STORAGE", &marker, &backup), "RETRY_QUIET");
        assert!(marker.exists() && backup.exists(), "kept for the next try");
        // ... and once it is put back, everything goes
        assert_eq!(recover_answer(Recovery::PutBack, &marker, &backup), "PUT_BACK");
        assert!(!retry_flag(&marker).exists());
        // the Recents entry was removed by the user, or the write grant is gone: said once, retired
        for code in ["NO_ENTRY", "GRANT_GONE"] {
            let (marker, backup) = marker_pair(&format!("end-{code}"));
            assert_eq!(unreachable_answer(code, &marker, &backup), "LEFT_ALONE", "{code}");
            assert!(!marker.exists() && !backup.exists(), "{code}: retired");
            assert_eq!(recover_start(&marker, &backup), RecoverStart::Nothing);
        }
    }

    #[test]
    fn a_failing_check_never_reaches_the_write_and_returns_its_reason() {
        // the file changed since it was opened: a different length than base + this session's tail
        let (out, writes, now, before, _) = run("changed", |b| b.tail = 10, None, false);
        assert_eq!(out, IntoOutcome::Refused("CHANGED"));
        assert_eq!(out.code(), "CHANGED");
        assert_eq!(writes, 0, "apply is never called");
        assert_eq!(now, before);
        // a different fingerprint
        let (out, writes, now, before, _) = run("fp", |b| b.fp ^= 1, None, false);
        assert_eq!((out, writes), (IntoOutcome::Refused("CHANGED"), 0));
        assert_eq!(now, before);
    }

    #[test]
    fn a_failed_apply_is_unchanged_only_after_the_put_back_checked_out() {
        let (out, _, now, before, _) = run("unchanged", |_| {}, Some(1_000), false);
        assert_eq!(out, IntoOutcome::Unchanged);
        assert_eq!(now, before, "byte-identical to before");
        // when the put-back cannot be done either, the answer is not "unchanged"
        let (out, _, _, _, _) = run("putback", |_| {}, Some(1_000), true);
        assert_eq!(out, IntoOutcome::PutBackFailed);
    }

    #[test]
    fn the_good_path_puts_the_tail_into_the_original() {
        let (out, _, now, _, after) = run("good", |_| {}, None, false);
        assert_eq!(out, IntoOutcome::Saved(3_000));
        assert_eq!(now, after);
    }
}
/// TL.21 (R9, TL6-2): the app took a stray `Error` as the answer to its `Save` (save_copy failed), and
/// the engine's real `Saved` comes after it. A failed save_copy always sends `SaveDone{ok: false}`, so
/// the engine does not wait for an answer that never comes: it takes edits again.
#[test]
fn a_failed_save_copy_always_sends_save_done_not_ok() {
    let _g = serial();
    let (host, events) = start();
    open_tiny(&host, &events);
    add_square(&host, &events);
    let out = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("ap-r9-save.pdf");
    let _ = std::fs::remove_file(&out);
    assert!(host.client.send(Request::Save { path: out.to_string_lossy().into_owned() }));
    // (the stray error: save_copy answers the page with it)
    for req in saveinto_core::after_failed_save_copy() {
        assert!(host.client.send(req));
    }
    let saved = loop {
        match events.recv_timeout(WAIT).expect("no Saved") {
            Event::SaveProgress { .. } => continue,
            e => break e,
        }
    };
    assert!(matches!(saved, Event::Saved { .. }), "{saved:?}");
    let mut d = AnnotData::new(AnnotKind::Square);
    d.rect = [10.0, 10.0, 50.0, 50.0];
    d.color = [0.0, 0.0, 1.0];
    d.width = 1.0;
    assert!(host.client.send(Request::Edit { seq: 2, step: EditStep { ops: vec![EditOp::Add { page: 0, name: String::new(), data: d }] } }));
    match events.recv_timeout(WAIT).expect("no answer to the edit") {
        Event::Edited { seq: 2, .. } => {}
        other => panic!("the engine still refuses edits: {other:?}"),
    }
}
/// TL.24: what the app's `reopen` does after the engine's `Reload`, on the real engine: the document is
/// opened again through a duplicate of the fd the app holds (no path, no Recents id), with the same
/// journal folder: the unsaved step comes back and the engine takes edits again.
#[test]
fn a_reopen_through_a_duplicate_fd_brings_the_journal_back() {
    use std::os::fd::AsRawFd;
    let _g = serial();
    let (host, events) = start();
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("ap-tl24-journal");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = Some(dir.to_string_lossy().into_owned());
    let held = std::fs::File::open(tiny_pdf()).unwrap();
    let path_of = |fd: i32| format!("/proc/self/fd/{fd}");
    assert!(host.client.send(Request::Open { path: path_of(held.as_raw_fd()), journal: journal.clone(), password: None }));
    assert!(matches!(events.recv_timeout(WAIT).expect("Opened"), Event::Opened { pages: 3, .. }));
    add_square(&host, &events);
    // (the app's Host::dup_current: OwnedFd::try_clone of the fd it holds)
    let again = held.try_clone().unwrap();
    assert!(host.client.send(Request::Open { path: path_of(again.as_raw_fd()), journal, password: None }));
    assert!(matches!(events.recv_timeout(WAIT).expect("Opened"), Event::Opened { pages: 3, .. }));
    assert_eq!(events.recv_timeout(WAIT).expect("Restored"), Event::Restored { steps: 1 });
    drop(held); // the first fd may go: the engine reads through the duplicate
    let mut d = AnnotData::new(AnnotKind::Square);
    d.rect = [10.0, 10.0, 50.0, 50.0];
    d.color = [0.0, 0.0, 1.0];
    d.width = 1.0;
    assert!(host.client.send(Request::Edit { seq: 3, step: EditStep { ops: vec![EditOp::Add { page: 0, name: String::new(), data: d }] } }));
    match events.recv_timeout(WAIT).expect("no answer to the edit") {
        Event::Edited { seq: 3, .. } => {}
        other => panic!("{other:?}"),
    }
    drop(again);
}