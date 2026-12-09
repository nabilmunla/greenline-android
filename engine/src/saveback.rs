//! "Save into the original": the tail write and the put-back (TL.16, PLAN-TOOLS 3.6). Plain file work,
//! no MuPDF, so it is tested on the host.
//!
//! The original is never rewritten: the engine's incremental save is the original's bytes followed by
//! a tail (D4, D8). Here only that tail goes into the original, after its base length (its length when
//! it was opened this session), and a marker plus a backup of whatever lay after the base let the file
//! be put back exactly as it was, now or at the next start after a kill.
//!
//! - [`check`]: the checks of 3.6 on the writable fd, before anything is written.
//! - [`apply`]: backup and marker (synced), tail write at the base, sync, length set, read back; on a
//!   failure the file is put back at once.
//! - [`recover`]: put back from a marker (start-up after a kill). It changes nothing for a marker that
//!   is torn, altered, or does not match the file.
//!
//! Every write to the target goes through [`Target`], which refuses any offset or length below the
//! base. The target is only ever an fd handed in by the caller: nothing here opens it, so nothing here
//! can open it with truncation.

use std::io::{self, Read, Write};
use std::path::Path;

use crate::sha256::{hex, sha256, Sha256};

/// A tail larger than this is refused (3.6: the tail is "a few KB to a few MB").
pub const MAX_TAIL: u64 = 64 << 20;
const EDGE: u64 = 64 * 1024;
const MARKER_MAGIC: &str = "GLSAVEBACK 1";

/// Test hook (TL.20): the order of the last steps of an `apply` or `recover` on this thread, recorded
/// only between [`trace::start`] and [`trace::take`] (off otherwise: nothing grows).
#[doc(hidden)]
pub mod trace {
    use std::cell::RefCell;
    thread_local!(static LOG: RefCell<Option<Vec<&'static str>>> = const { RefCell::new(None) });
    pub fn start() {
        LOG.with(|l| *l.borrow_mut() = Some(Vec::new()));
    }
    pub fn take() -> Vec<&'static str> {
        LOG.with(|l| l.borrow_mut().take().unwrap_or_default())
    }
    pub(super) fn note(e: &'static str) {
        LOG.with(|l| {
            if let Some(v) = l.borrow_mut().as_mut() {
                v.push(e);
            }
        });
    }
}

/// What the target file must support. Implemented for a raw fd ([`FdFile`]); tests wrap it to count
/// writes or fail after k bytes.
pub trait TailFile {
    fn len(&self) -> io::Result<u64>;
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize>;
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<usize>;
    fn set_len(&mut self, len: u64) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
}

/// A borrowed fd (the caller keeps it open and closes it).
pub struct FdFile {
    pub fd: i32,
}

impl TailFile for FdFile {
    fn len(&self) -> io::Result<u64> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(self.fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st.st_size as u64)
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe { libc::pread(self.fd, buf.as_mut_ptr().cast(), buf.len(), off as libc::off_t) };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<usize> {
        let n = unsafe { libc::pwrite(self.fd, buf.as_ptr().cast(), buf.len(), off as libc::off_t) };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        if unsafe { libc::ftruncate(self.fd, len as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        if unsafe { libc::fsync(self.fd) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// The one door for writes to the target: nothing below `base` is ever written or cut.
struct Target<'a, T: TailFile> {
    f: &'a mut T,
    base: u64,
}

impl<T: TailFile> Target<'_, T> {
    fn write_all_at(&mut self, mut off: u64, mut buf: &[u8]) -> io::Result<()> {
        if off < self.base {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "write below the base length"));
        }
        while !buf.is_empty() {
            let n = self.f.write_at(off, buf)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            off += n as u64;
            buf = &buf[n..];
        }
        Ok(())
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        if len < self.base {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "length below the base length"));
        }
        self.f.set_len(len)
    }
}

fn read_exact_at<T: TailFile + ?Sized>(f: &T, mut off: u64, buf: &mut [u8]) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let n = f.read_at(off, &mut buf[done..])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
        off += n as u64;
    }
    Ok(())
}

/// Identity of the base part of a file: FNV-1a 64 over its length and the first and last 64 KB of
/// its first `base` bytes (the same rule as the journal's fingerprint, on the base range only).
pub fn base_fingerprint<T: TailFile + ?Sized>(f: &T, base: u64) -> io::Result<u64> {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut put = |b: &[u8]| {
        for &x in b {
            h ^= x as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    put(&base.to_le_bytes());
    let e = base.min(EDGE) as usize;
    let mut buf = vec![0u8; e];
    read_exact_at(f, 0, &mut buf)?;
    put(&buf);
    read_exact_at(f, base - e as u64, &mut buf)?;
    put(&buf);
    Ok(h)
}

fn sha_range<T: TailFile + ?Sized>(f: &T, off: u64, len: u64) -> io::Result<[u8; 32]> {
    let mut s = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut at = off;
    let end = off + len;
    while at < end {
        let n = ((end - at) as usize).min(buf.len());
        read_exact_at(f, at, &mut buf[..n])?;
        s.update(&buf[..n]);
        at += n as u64;
    }
    Ok(s.finish())
}

/// Why the original was not written (each maps to a sentence of 3.6; a copy is saved instead).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a regular file, or not opened for writing ("This file's storage does not allow saving into it").
    Storage,
    /// Not the same file as the one being read (device and inode differ).
    NotSameFile,
    /// Length or fingerprint differ from the open session's ("changed by another app").
    Changed,
    /// The new file does not start with the original's bytes, or its tail is over 64 MB ("damaged").
    NotIncremental,
    /// Reading the files failed.
    Io,
}

/// What [`check`] found good: the tail to write.
#[derive(Debug, Clone)]
pub struct Plan {
    pub base: u64,
    pub base_fp: u64,
    /// The target's length now (base plus this session's earlier tail, if any).
    pub old_len: u64,
    pub tail: Vec<u8>,
}

/// The checks of 3.6 on `write_fd` (opened by the app in mode "rw"), before anything is written:
/// a regular file opened for writing; the same device and inode as `read_fd` (the file the viewer
/// reads); its length is `expected_len` (the base length, or base + this session's earlier tail) and
/// its base part has the fingerprint `base_fp`; the new file `temp` starts with the same base and its
/// tail is at most 64 MB. Nothing is written.
pub fn check(read_fd: i32, write_fd: i32, base: u64, base_fp: u64, expected_len: u64, temp: &Path) -> Result<Plan, Refusal> {
    let (mut sr, mut sw): (libc::stat, libc::stat) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    if unsafe { libc::fstat(read_fd, &mut sr) } != 0 || unsafe { libc::fstat(write_fd, &mut sw) } != 0 {
        return Err(Refusal::Storage);
    }
    if sw.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(Refusal::Storage);
    }
    let fl = unsafe { libc::fcntl(write_fd, libc::F_GETFL) };
    // (O_APPEND: every write would land at the end, not at the base; TL.20, R8)
    if fl < 0 || fl & libc::O_ACCMODE != libc::O_RDWR || fl & libc::O_APPEND != 0 {
        return Err(Refusal::Storage);
    }
    if sr.st_dev != sw.st_dev || sr.st_ino != sw.st_ino {
        return Err(Refusal::NotSameFile);
    }
    let target = FdFile { fd: write_fd };
    let len = target.len().map_err(|_| Refusal::Io)?;
    if len != expected_len || len < base {
        return Err(Refusal::Changed);
    }
    if base_fingerprint(&target, base).map_err(|_| Refusal::Io)? != base_fp {
        return Err(Refusal::Changed);
    }
    let t = std::fs::File::open(temp).map_err(|_| Refusal::Io)?;
    let tlen = t.metadata().map_err(|_| Refusal::Io)?.len();
    if tlen < base || tlen - base > MAX_TAIL {
        return Err(Refusal::NotIncremental);
    }
    let tf = FdFile { fd: std::os::fd::AsRawFd::as_raw_fd(&t) };
    if base_fingerprint(&tf, base).map_err(|_| Refusal::Io)? != base_fp {
        return Err(Refusal::NotIncremental);
    }
    let mut tail = vec![0u8; (tlen - base) as usize];
    read_exact_at(&tf, base, &mut tail).map_err(|_| Refusal::Io)?;
    drop(t);
    Ok(Plan { base, base_fp, old_len: len, tail })
}

/// The marker of 3.6 step 4, in app-private storage: which file, the base, what lay after it (its
/// length and SHA-256; the bytes are in the backup file), and the new tail's length and SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    /// The app's Recents id of the file (an opaque token, no name or Uri).
    pub file: String,
    pub base: u64,
    pub base_fp: u64,
    pub old_tail_len: u64,
    pub old_tail_sha: [u8; 32],
    pub new_tail_len: u64,
    pub new_tail_sha: [u8; 32],
}

/// Why a marker could not be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerError {
    /// No marker: nothing to do.
    None,
    /// Cut short or altered: the file is left alone.
    Damaged,
}

impl Marker {
    fn body(&self) -> String {
        format!(
            "{MARKER_MAGIC}\nfile {}\nbase {}\nbase_fp {:016x}\nold {} {}\nnew {} {}\n",
            self.file,
            self.base,
            self.base_fp,
            self.old_tail_len,
            hex(&self.old_tail_sha),
            self.new_tail_len,
            hex(&self.new_tail_sha)
        )
    }

    /// Write and sync the marker (with its own check line).
    pub fn write(&self, path: &Path) -> io::Result<()> {
        let body = self.body();
        let text = format!("{body}check {}\n", hex(&sha256(body.as_bytes())));
        let mut f = std::fs::File::create(path)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        if let Some(d) = path.parent() {
            if let Ok(d) = std::fs::File::open(d) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    }

    pub fn read(path: &Path) -> Result<Marker, MarkerError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(MarkerError::None),
            Err(_) => return Err(MarkerError::Damaged),
        };
        let (body, check) = text.rsplit_once("check ").ok_or(MarkerError::Damaged)?;
        if check.trim_end() != hex(&sha256(body.as_bytes())) {
            return Err(MarkerError::Damaged);
        }
        let mut lines = body.lines();
        if lines.next() != Some(MARKER_MAGIC) {
            return Err(MarkerError::Damaged);
        }
        let mut field = |k: &str| -> Result<Vec<String>, MarkerError> {
            let l = lines.next().ok_or(MarkerError::Damaged)?;
            let rest = l.strip_prefix(k).and_then(|r| r.strip_prefix(' ')).ok_or(MarkerError::Damaged)?;
            Ok(rest.split(' ').map(String::from).collect())
        };
        let num = |s: &str| s.parse::<u64>().map_err(|_| MarkerError::Damaged);
        let sha = |s: &str| -> Result<[u8; 32], MarkerError> {
            if s.len() != 64 {
                return Err(MarkerError::Damaged);
            }
            let mut o = [0u8; 32];
            for i in 0..32 {
                o[i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| MarkerError::Damaged)?;
            }
            Ok(o)
        };
        let file = field("file")?.join(" ");
        let base = num(&field("base")?[0])?;
        let base_fp = u64::from_str_radix(&field("base_fp")?[0], 16).map_err(|_| MarkerError::Damaged)?;
        let old = field("old")?;
        let new = field("new")?;
        if old.len() != 2 || new.len() != 2 {
            return Err(MarkerError::Damaged);
        }
        Ok(Marker { file, base, base_fp, old_tail_len: num(&old[0])?, old_tail_sha: sha(&old[1])?, new_tail_len: num(&new[0])?, new_tail_sha: sha(&new[1])? })
    }
}

/// What a failed [`apply`] left behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyError {
    /// Nothing was written to the target (the marker or the backup could not be written).
    NotStarted,
    /// The write failed; the file was put back and checked: it is exactly as it was.
    Unchanged,
    /// The write failed and so did the put-back: the marker stays for the next start.
    PutBackFailed,
}

/// 3.6 steps 4-7: backup of what lies after the base (synced), marker (synced), the tail written at
/// the base, sync, the length set, read back (`reader`: the target through a fresh read fd), then the
/// marker and backup deleted. On a failure after the marker the file is put back at once (and checked).
pub fn apply<T: TailFile, R: TailFile>(target: &mut T, reader: &R, plan: &Plan, file_token: &str, marker: &Path, backup: &Path) -> Result<(), ApplyError> {
    let old_tail_len = plan.old_len - plan.base;
    let mut old_tail = vec![0u8; old_tail_len as usize];
    read_exact_at(&*target, plan.base, &mut old_tail).map_err(|_| ApplyError::NotStarted)?;
    let m = Marker {
        file: file_token.to_string(),
        base: plan.base,
        base_fp: plan.base_fp,
        old_tail_len,
        old_tail_sha: sha256(&old_tail),
        new_tail_len: plan.tail.len() as u64,
        new_tail_sha: sha256(&plan.tail),
    };
    (|| -> io::Result<()> {
        let mut b = std::fs::File::create(backup)?;
        b.write_all(&old_tail)?;
        b.sync_all()?;
        m.write(marker)
    })()
    .map_err(|_| {
        // "not started" leaves nothing behind (TL.20, R5)
        clear(marker, backup);
        ApplyError::NotStarted
    })?;

    let written = (|| -> io::Result<()> {
        let mut t = Target { f: &mut *target, base: plan.base };
        t.write_all_at(plan.base, &plan.tail)?;
        t.f.sync()?;
        t.set_len(plan.base + plan.tail.len() as u64)?;
        t.f.sync()?;
        // read back through the fresh reader
        if reader.len()? != plan.base + plan.tail.len() as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if sha_range(reader, plan.base, plan.tail.len() as u64)? != m.new_tail_sha || base_fingerprint(reader, plan.base)? != plan.base_fp {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })();
    match written {
        Ok(()) => {
            clear(marker, backup);
            Ok(())
        }
        Err(_) => match put_back(target, &m, backup) {
            Ok(()) => {
                clear(marker, backup);
                Err(ApplyError::Unchanged)
            }
            Err(_) => Err(ApplyError::PutBackFailed),
        },
    }
}

/// Delete the marker and the backup, then sync their folders, so a kill right after a good save or a
/// put-back cannot bring the marker back (TL.20, R8).
fn clear(marker: &Path, backup: &Path) {
    if std::fs::remove_file(marker).is_ok() {
        trace::note("marker removed");
    }
    let _ = std::fs::remove_file(backup);
    let sync_dir = |p: &Path| {
        if let Some(d) = p.parent() {
            if let Ok(d) = std::fs::File::open(if d.as_os_str().is_empty() { Path::new(".") } else { d }) {
                let _ = d.sync_all();
            }
        }
    };
    if backup.parent() != marker.parent() {
        sync_dir(backup);
    }
    sync_dir(marker);
    trace::note("marker dir synced");
}

/// Write the backup back at the base, set the old length, sync, and check it.
fn put_back<T: TailFile>(target: &mut T, m: &Marker, backup: &Path) -> io::Result<()> {
    let mut old = Vec::new();
    std::fs::File::open(backup)?.read_to_end(&mut old)?;
    if old.len() as u64 != m.old_tail_len || sha256(&old) != m.old_tail_sha {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut t = Target { f: &mut *target, base: m.base };
    t.write_all_at(m.base, &old)?;
    t.set_len(m.base + old.len() as u64)?;
    t.f.sync()?;
    if t.f.len()? != m.base + old.len() as u64 || sha_range(&*t.f, m.base, old.len() as u64)? != m.old_tail_sha {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

/// What [`recover`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// No marker: nothing to do.
    Nothing,
    /// The file was put back exactly as it was before that save; marker cleared.
    PutBack,
    /// The marker is torn or altered: the file was left alone (the marker stays, reported).
    MarkerDamaged,
    /// The file does not match the marker (another file, or its base changed): left alone.
    NotTheFile,
    /// Putting back failed (storage): the marker stays; try again at the next start.
    Failed,
}

/// Start-up recovery after a kill (3.6): with a marker, the file `target` (the app's fd for the file
/// the marker names) is put back exactly as it was before that save. A marker that is damaged, or a
/// file that does not match it, is left alone and reported. Running it twice gives the same result.
pub fn recover<T: TailFile>(target: &mut T, marker: &Path, backup: &Path) -> Recovery {
    let m = match Marker::read(marker) {
        Ok(m) => m,
        Err(MarkerError::None) => return Recovery::Nothing,
        Err(MarkerError::Damaged) => return Recovery::MarkerDamaged,
    };
    let len = match target.len() {
        Ok(l) => l,
        Err(_) => return Recovery::Failed,
    };
    // Longer than the base and the longer of the two tails: bytes were added that are not ours (TL.20, R4).
    if len < m.base || len - m.base > m.old_tail_len.max(m.new_tail_len) {
        return Recovery::NotTheFile;
    }
    match base_fingerprint(&*target, m.base) {
        // the base could not be read: storage, try again (TL.20, R4)
        Err(_) => return Recovery::Failed,
        Ok(fp) if fp != m.base_fp => return Recovery::NotTheFile,
        Ok(_) => {}
    }
    // (even if the new tail was complete when the app died, the file goes back as it was before that
    // save: the app then reports "The original is unchanged" and the journal still has the work)
    match put_back(target, &m, backup) {
        Ok(()) => {
            clear(marker, backup);
            Recovery::PutBack
        }
        Err(_) => Recovery::Failed,
    }
}
