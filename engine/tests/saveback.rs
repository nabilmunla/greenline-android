//! TL.16: the tail write and the put-back of "Save into the original" (PLAN-TOOLS 3.6). Plain files in
//! the test tmp dir; no MuPDF. The "original" is a base of bytes (as if opened this session), the "new
//! file" the same base followed by a tail (what the engine's snapshot save writes).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

use greenline_engine::saveback::{apply, base_fingerprint, check, recover, ApplyError, FdFile, Plan, Recovery, Refusal, TailFile, MAX_TAIL};

fn tmp(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// Deterministic bytes (a small LCG): no two tests share contents by accident.
fn bytes(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 56) as u8
        })
        .collect()
}

struct Case {
    target: PathBuf,
    temp: PathBuf,
    marker: PathBuf,
    backup: PathBuf,
    base: u64,
    before: Vec<u8>,
    after: Vec<u8>,
}

/// A target of `base` bytes (+ `old_tail` bytes from an earlier save this session) and a new file of
/// the same base + `tail` bytes.
fn case(name: &str, base: usize, old_tail: usize, tail: usize) -> Case {
    let b = bytes(base as u64 + 1, base);
    let mut before = b.clone();
    before.extend(bytes(7, old_tail));
    let mut after = b;
    after.extend(bytes(name.len() as u64 + 99, tail));
    let target = tmp(&format!("sb-{name}-target.pdf"));
    let temp = tmp(&format!("sb-{name}-temp.pdf"));
    std::fs::write(&target, &before).unwrap();
    std::fs::write(&temp, &after).unwrap();
    let marker = tmp(&format!("sb-{name}.marker"));
    let backup = tmp(&format!("sb-{name}.backup"));
    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_file(&backup);
    Case { target, temp, marker, backup, base: base as u64, before, after }
}

fn rw(p: &Path) -> File {
    OpenOptions::new().read(true).write(true).open(p).unwrap()
}

fn fp(p: &Path, base: u64) -> u64 {
    base_fingerprint(&FdFile { fd: File::open(p).unwrap().as_raw_fd() }, base).unwrap()
}

fn plan_for(c: &Case) -> Plan {
    let r = File::open(&c.target).unwrap();
    let w = rw(&c.target);
    check(r.as_raw_fd(), w.as_raw_fd(), c.base, fp(&c.target, c.base), c.before.len() as u64, &c.temp).expect("checks pass")
}

/// A target that counts bytes written below the base and can fail after `fail_after` bytes.
struct Probe {
    inner: FdFile,
    base: u64,
    below: u64,
    written: u64,
    fail_after: Option<u64>,
}

impl TailFile for Probe {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read_at(off, buf)
    }
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<usize> {
        if off < self.base {
            self.below += (self.base - off).min(buf.len() as u64);
        }
        let mut n = buf.len();
        if let Some(k) = self.fail_after {
            if self.written >= k {
                return Err(io::Error::other("disk gone"));
            }
            n = n.min((k - self.written) as usize);
        }
        let n = self.inner.write_at(off, &buf[..n])?;
        self.written += n as u64;
        Ok(n)
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        if self.fail_after.is_some_and(|k| self.written >= k) {
            return Err(io::Error::other("disk gone"));
        }
        self.inner.set_len(len)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.inner.sync()
    }
}

#[test]
fn the_good_path_gives_the_new_file_and_writes_nothing_below_the_base() {
    let c = case("good", 300_000, 0, 5_000);
    let plan = plan_for(&c);
    let w = rw(&c.target);
    let r = File::open(&c.target).unwrap();
    let mut probe = Probe { inner: FdFile { fd: w.as_raw_fd() }, base: c.base, below: 0, written: 0, fail_after: None };
    apply(&mut probe, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &c.marker, &c.backup).expect("applied");
    assert_eq!(std::fs::read(&c.target).unwrap(), c.after, "the target equals the new file byte for byte");
    assert_eq!(probe.below, 0, "zero bytes written below the base length");
    assert!(!c.marker.exists() && !c.backup.exists(), "marker and backup cleared");
}

#[test]
fn a_write_failing_part_way_is_put_back_exactly() {
    let tail = 5_000u64;
    for k in [0, 1, tail / 2, tail - 1] {
        let c = case(&format!("fail{k}"), 200_000, 0, tail as usize);
        let plan = plan_for(&c);
        let w = rw(&c.target);
        let r = File::open(&c.target).unwrap();
        let mut probe = Probe { inner: FdFile { fd: w.as_raw_fd() }, base: c.base, below: 0, written: 0, fail_after: Some(k) };
        let res = apply(&mut probe, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &c.marker, &c.backup);
        // the put-back goes through the same file, which "works again" (the probe only fails the tail)
        assert!(matches!(res, Err(ApplyError::Unchanged) | Err(ApplyError::PutBackFailed)), "k={k}: {res:?}");
        if res == Err(ApplyError::PutBackFailed) {
            assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::PutBack, "k={k}");
        }
        assert_eq!(std::fs::read(&c.target).unwrap(), c.before, "k={k}: byte-identical to before, same length");
        assert_eq!(probe.below, 0);
    }
}

#[test]
fn a_second_save_over_an_older_tail_failing_part_way_restores_the_older_tail() {
    let c = case("second", 150_000, 3_000, 6_000);
    let plan = plan_for(&c);
    assert_eq!(plan.old_len, c.before.len() as u64);
    let w = rw(&c.target);
    let r = File::open(&c.target).unwrap();
    let mut probe = Probe { inner: FdFile { fd: w.as_raw_fd() }, base: c.base, below: 0, written: 0, fail_after: Some(2_500) };
    let res = apply(&mut probe, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &c.marker, &c.backup);
    if res == Err(ApplyError::PutBackFailed) {
        assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::PutBack);
    } else {
        assert_eq!(res, Err(ApplyError::Unchanged));
    }
    assert_eq!(std::fs::read(&c.target).unwrap(), c.before, "the older tail is back exactly");
}

#[test]
fn every_refusal_writes_nothing() {
    let c = case("refuse", 100_000, 0, 2_000);
    let good_fp = fp(&c.target, c.base);
    let r = File::open(&c.target).unwrap();
    let w = rw(&c.target);
    let len = c.before.len() as u64;
    let same = |refusal: Result<Plan, Refusal>, want: Refusal, what: &str| {
        assert_eq!(refusal.err(), Some(want), "{what}");
        assert_eq!(std::fs::read(&c.target).unwrap(), c.before, "{what}: nothing written");
    };
    same(check(r.as_raw_fd(), w.as_raw_fd(), c.base, good_fp, len + 1, &c.temp), Refusal::Changed, "length differs from the base");
    same(check(r.as_raw_fd(), w.as_raw_fd(), c.base, good_fp ^ 1, len, &c.temp), Refusal::Changed, "fingerprint differs");
    let dir = File::open(env!("CARGO_TARGET_TMPDIR")).unwrap();
    same(check(r.as_raw_fd(), dir.as_raw_fd(), c.base, good_fp, len, &c.temp), Refusal::Storage, "not a regular file");
    let other = tmp("sb-refuse-other.pdf");
    std::fs::write(&other, &c.before).unwrap();
    let ow = rw(&other);
    same(check(r.as_raw_fd(), ow.as_raw_fd(), c.base, good_fp, len, &c.temp), Refusal::NotSameFile, "a different inode from the read fd");
    let wrong = tmp("sb-refuse-wrongtemp.pdf");
    let mut wb = c.after.clone();
    wb[10] ^= 0xff;
    std::fs::write(&wrong, &wb).unwrap();
    same(check(r.as_raw_fd(), w.as_raw_fd(), c.base, good_fp, len, &wrong), Refusal::NotIncremental, "the temp file's first bytes differ");
    let big = tmp("sb-refuse-bigtail.pdf");
    {
        let f = File::create(&big).unwrap();
        use std::io::Write;
        (&f).write_all(&c.before).unwrap();
        f.set_len(c.base + MAX_TAIL + 1).unwrap();
    }
    same(check(r.as_raw_fd(), w.as_raw_fd(), c.base, good_fp, len, &big), Refusal::NotIncremental, "tail over 64 MB");
    let ro = File::open(&c.target).unwrap();
    same(check(r.as_raw_fd(), ro.as_raw_fd(), c.base, good_fp, len, &c.temp), Refusal::Storage, "an fd opened without write");
}

#[test]
fn a_damaged_marker_or_another_file_is_left_alone() {
    // a marker from a save that was cut short
    let c = case("marker", 120_000, 0, 4_000);
    let plan = plan_for(&c);
    let w = rw(&c.target);
    let r = File::open(&c.target).unwrap();
    let mut probe = Probe { inner: FdFile { fd: w.as_raw_fd() }, base: c.base, below: 0, written: 0, fail_after: None };
    apply(&mut probe, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &c.marker, &c.backup).unwrap();
    // rebuild the situation "killed after the tail write": a marker and backup for this file
    let m = greenline_engine::saveback::Marker {
        file: "recent-7".into(),
        base: c.base,
        base_fp: fp(&c.target, c.base),
        old_tail_len: 0,
        old_tail_sha: greenline_engine::sha256::sha256(&[]),
        new_tail_len: 4_000,
        new_tail_sha: greenline_engine::sha256::sha256(&c.after[c.base as usize..]),
    };
    m.write(&c.marker).unwrap();
    std::fs::write(&c.backup, b"").unwrap();
    let now = std::fs::read(&c.target).unwrap();
    // torn
    let text = std::fs::read(&c.marker).unwrap();
    std::fs::write(&c.marker, &text[..text.len() / 2]).unwrap();
    assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::MarkerDamaged);
    assert_eq!(std::fs::read(&c.target).unwrap(), now);
    // altered (a digit changed)
    let mut alt = text.clone();
    let i = alt.iter().position(|b| b.is_ascii_digit()).unwrap();
    alt[i] = if alt[i] == b'1' { b'2' } else { b'1' };
    std::fs::write(&c.marker, &alt).unwrap();
    assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::MarkerDamaged);
    assert_eq!(std::fs::read(&c.target).unwrap(), now);
    // a target that does not match the marker
    std::fs::write(&c.marker, &text).unwrap();
    let other = case("marker-other", 120_001, 0, 10); // other bytes (the generator is seeded by the size)
    let ow = rw(&other.target);
    assert_eq!(recover(&mut FdFile { fd: ow.as_raw_fd() }, &c.marker, &c.backup), Recovery::NotTheFile);
    assert_eq!(std::fs::read(&other.target).unwrap(), other.before);
    // and the right file is put back (twice gives the same as once)
    assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::PutBack);
    assert_eq!(std::fs::read(&c.target).unwrap(), c.before);
}

#[test]
fn recover_twice_is_the_same_as_once() {
    let c = case("twice", 80_000, 1_000, 3_000);
    let plan = plan_for(&c);
    let w = rw(&c.target);
    let r = File::open(&c.target).unwrap();
    let mut probe = Probe { inner: FdFile { fd: w.as_raw_fd() }, base: c.base, below: 0, written: 0, fail_after: Some(1_500) };
    let _ = apply(&mut probe, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &c.marker, &c.backup);
    let first = recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup);
    let after_first = std::fs::read(&c.target).unwrap();
    let second = recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup);
    assert_eq!(std::fs::read(&c.target).unwrap(), after_first);
    assert!(matches!(first, Recovery::Nothing | Recovery::PutBack) && second == Recovery::Nothing, "{first:?} {second:?}");
    assert_eq!(after_first, c.before);
}

// ---------------------------------------------------------------------------------------------
// kill test: a child process applies a save and is killed (SIGKILL) at a random point

/// The child: apply slowly (4 KB writes with a short sleep), so the kill lands anywhere inside.
struct Slow(FdFile);

impl TailFile for Slow {
    fn len(&self) -> io::Result<u64> {
        self.0.len()
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read_at(off, buf)
    }
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<usize> {
        std::thread::sleep(std::time::Duration::from_micros(300));
        let n = buf.len().min(4096);
        self.0.write_at(off, &buf[..n])
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.0.sync()
    }
}

#[test]
fn killed_at_random_points_the_file_is_always_old_or_new() {
    if let Ok(dir) = std::env::var("GL_SAVEBACK_CHILD") {
        let d = Path::new(&dir);
        let target = d.join("target.pdf");
        let base: u64 = std::fs::read_to_string(d.join("base")).unwrap().trim().parse().unwrap();
        let r = File::open(&target).unwrap();
        let w = rw(&target);
        let plan = check(r.as_raw_fd(), w.as_raw_fd(), base, fp(&target, base), std::fs::metadata(&target).unwrap().len(), &d.join("temp.pdf")).unwrap();
        let mut slow = Slow(FdFile { fd: w.as_raw_fd() });
        let _ = apply(&mut slow, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-1", &d.join("marker"), &d.join("backup"));
        println!("CHILD-DONE");
        return;
    }
    let mut seed: u64 = 12345;
    let mut kinds = [0u32; 2];
    for run in 0..50 {
        let d = tmp(&format!("sb-kill-{run}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let c = case(&format!("kill{run}"), 100_000, if run % 2 == 0 { 0 } else { 6_000 }, 120_000);
        std::fs::copy(&c.target, d.join("target.pdf")).unwrap();
        std::fs::copy(&c.temp, d.join("temp.pdf")).unwrap();
        std::fs::write(d.join("base"), c.base.to_string()).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["killed_at_random_points_the_file_is_always_old_or_new", "--exact", "--nocapture", "--test-threads=1"])
            .env("GL_SAVEBACK_CHILD", &d)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let wait_ms = 5 + (seed >> 33) % 60;
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
        unsafe { libc::kill(child.id() as i32, libc::SIGKILL) };
        let _ = child.wait();
        let target = d.join("target.pdf");
        let w = rw(&target);
        let rec = recover(&mut FdFile { fd: w.as_raw_fd() }, &d.join("marker"), &d.join("backup"));
        let now = std::fs::read(&target).unwrap();
        assert!(rec != Recovery::Failed && rec != Recovery::NotTheFile, "run {run}: {rec:?}");
        if now == c.before {
            kinds[0] += 1;
        } else if now == c.after {
            kinds[1] += 1;
        } else {
            panic!("run {run} (killed after {wait_ms} ms, {rec:?}): the file is neither the old nor the new one");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    eprintln!("TL16 kill test: 50 runs, old {} / new {}", kinds[0], kinds[1]);
}

// ---------------------------------------------------------------------------------------------
// TL.20 (R4, R5, R8): put-back leaves alone what is not ours

/// A marker and an empty backup as left by a kill after the tail write of a first save (no older tail).
fn killed_after_tail(c: &Case) {
    let m = greenline_engine::saveback::Marker {
        file: "recent-7".into(),
        base: c.base,
        base_fp: fp(&c.target, c.base),
        old_tail_len: 0,
        old_tail_sha: greenline_engine::sha256::sha256(&[]),
        new_tail_len: (c.after.len() as u64) - c.base,
        new_tail_sha: greenline_engine::sha256::sha256(&c.after[c.base as usize..]),
    };
    m.write(&c.marker).unwrap();
    std::fs::write(&c.backup, b"").unwrap();
    std::fs::write(&c.target, &c.after).unwrap();
}

fn sha_of(p: &Path) -> [u8; 32] {
    greenline_engine::sha256::sha256(&std::fs::read(p).unwrap())
}

#[test]
fn recover_leaves_alone_a_file_longer_than_base_and_the_longer_tail() {
    let c = case("longer", 110_000, 0, 4_000);
    killed_after_tail(&c);
    // another app added bytes after the kill
    let mut grown = c.after.clone();
    grown.extend(bytes(5, 1));
    std::fs::write(&c.target, &grown).unwrap();
    let before = sha_of(&c.target);
    let w = rw(&c.target);
    assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::NotTheFile);
    assert_eq!(sha_of(&c.target), before, "SHA-256 unchanged");
    // exactly base + the longer tail is still ours
    std::fs::write(&c.target, &c.after).unwrap();
    assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::PutBack);
    assert_eq!(std::fs::read(&c.target).unwrap(), c.before);
}

/// A target whose reads fail (storage gone), writes counted.
struct NoRead {
    inner: FdFile,
    writes: u64,
}

impl TailFile for NoRead {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("storage gone"))
    }
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.inner.write_at(off, buf)
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.writes += 1;
        self.inner.set_len(len)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.inner.sync()
    }
}

#[test]
fn recover_answers_failed_when_the_base_cannot_be_read() {
    let c = case("noread", 90_000, 0, 3_000);
    killed_after_tail(&c);
    let w = rw(&c.target);
    let mut t = NoRead { inner: FdFile { fd: w.as_raw_fd() }, writes: 0 };
    assert_eq!(recover(&mut t, &c.marker, &c.backup), Recovery::Failed, "try again, not 'not the file'");
    assert_eq!(t.writes, 0);
    assert!(c.marker.exists() && c.backup.exists(), "the marker stays for the next try");
    assert_eq!(std::fs::read(&c.target).unwrap(), c.after);
}

#[test]
fn check_refuses_an_fd_opened_for_append() {
    let c = case("append", 100_000, 0, 2_000);
    let r = File::open(&c.target).unwrap();
    let a = OpenOptions::new().read(true).append(true).open(&c.target).unwrap();
    let res = check(r.as_raw_fd(), a.as_raw_fd(), c.base, fp(&c.target, c.base), c.before.len() as u64, &c.temp);
    assert_eq!(res.err(), Some(Refusal::Storage));
    assert_eq!(std::fs::read(&c.target).unwrap(), c.before);
}

#[test]
fn the_marker_folder_is_synced_after_the_marker_is_deleted() {
    use greenline_engine::saveback::trace;
    // a good apply
    let c = case("dsync-good", 100_000, 0, 3_000);
    let plan = plan_for(&c);
    let w = rw(&c.target);
    let r = File::open(&c.target).unwrap();
    trace::start();
    apply(&mut FdFile { fd: w.as_raw_fd() }, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &c.marker, &c.backup).unwrap();
    let ev = trace::take();
    let del = ev.iter().position(|e| *e == "marker removed").expect("marker removed");
    assert_eq!(ev.last(), Some(&"marker dir synced"), "good apply: {ev:?}");
    assert!(ev.len() - 1 > del, "{ev:?}");
    // a put-back inside apply
    let c = case("dsync-back", 100_000, 0, 3_000);
    let plan = plan_for(&c);
    let w = rw(&c.target);
    let r = File::open(&c.target).unwrap();
    let mut probe = Probe { inner: FdFile { fd: w.as_raw_fd() }, base: c.base, below: 0, written: 0, fail_after: Some(100) };
    trace::start();
    let res = apply(&mut probe, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &c.marker, &c.backup);
    let ev = trace::take();
    if res == Err(ApplyError::Unchanged) {
        let del = ev.iter().position(|e| *e == "marker removed").expect("marker removed");
        assert_eq!(ev.last(), Some(&"marker dir synced"), "put-back: {ev:?}");
        assert!(ev.len() - 1 > del);
    } else {
        assert_eq!(res, Err(ApplyError::PutBackFailed));
    }
    // a put-back at start-up
    let c = case("dsync-recover", 100_000, 0, 3_000);
    killed_after_tail(&c);
    let w = rw(&c.target);
    trace::start();
    assert_eq!(recover(&mut FdFile { fd: w.as_raw_fd() }, &c.marker, &c.backup), Recovery::PutBack);
    let ev = trace::take();
    let del = ev.iter().position(|e| *e == "marker removed").expect("marker removed");
    assert_eq!(ev.last(), Some(&"marker dir synced"), "recover: {ev:?}");
    assert!(ev.len() - 1 > del);
}

#[test]
fn an_apply_that_did_not_start_leaves_no_marker_or_backup() {
    let c = case("nostart", 100_000, 2_000, 3_000);
    let plan = plan_for(&c);
    let w = rw(&c.target);
    let r = File::open(&c.target).unwrap();
    // the marker's folder is missing: the backup is written first, then the marker fails
    let marker = tmp("sb-nostart-missing-dir").join("marker");
    let _ = std::fs::remove_dir_all(tmp("sb-nostart-missing-dir"));
    let res = apply(&mut FdFile { fd: w.as_raw_fd() }, &FdFile { fd: r.as_raw_fd() }, &plan, "recent-7", &marker, &c.backup);
    assert_eq!(res, Err(ApplyError::NotStarted));
    assert!(!marker.exists(), "no marker");
    assert!(!c.backup.exists(), "no backup");
    assert_eq!(std::fs::read(&c.target).unwrap(), c.before, "nothing written");
}