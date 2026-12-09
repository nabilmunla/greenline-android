//! The journal of unsaved work (TL.3, PLAN-TOOLS 3.5).
//!
//! - One file per document in a folder the app gives (app-private storage), named by the document's
//!   fingerprint ([`Fingerprint`]: size + a hash of the first and last 64 KB), never by its name or Uri.
//!   So a mail attachment that comes back under a new Uri finds its work again.
//! - Every applied step (and every undo and redo) is appended as one record and synced before the
//!   engine answers. A record is `[len u32][check u32][payload]`; a record cut short or with a wrong
//!   check (the app or phone died while writing) ends the journal: it and anything after it are
//!   ignored, and cut off when the journal is opened again.
//! - On open, a journal whose header matches the document's fingerprint is replayed through the edit
//!   log (same steps, same undo history). A different file, even of the same size, gets nothing.
//! - After a good save the work is in the saved file: [`Journal::rekey`] starts an empty journal keyed
//!   to the saved bytes (the old one is left for the caller to delete once the save has fully finished).
//! - The journal holds comment text: it is only ever written to its own file, never logged or put in
//!   an error. Format: magic `GLJ`, version 1; little-endian; no new dependency.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::api::{AnnotData, AnnotId, AnnotKind, EditOp, EditStep, Measure};

const MAGIC: &[u8; 4] = b"GLJ\0";
/// The journal format version (header byte 4..6).
pub const VERSION: u16 = 1;
const HEADER_LEN: u64 = 4 + 2 + 2 + 8 + 8;
/// Most bytes in one record (a step of 200 pen annotations at the 5,000-point cap stays far below).
const MAX_RECORD: u32 = 64 << 20;
const EDGE: u64 = 64 * 1024;

/// Identity of a document's bytes: its size and an FNV-1a 64 hash of its first and last 64 KB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub size: u64,
    pub hash: u64,
}

fn fnv(h: &mut u64, b: &[u8]) {
    for &x in b {
        *h ^= x as u64;
        *h = h.wrapping_mul(0x100000001b3);
    }
}

fn pread_full(fd: i32, buf: &mut [u8], off: u64) -> std::io::Result<()> {
    let mut done = 0usize;
    while done < buf.len() {
        // SAFETY: the buffer is valid for its length; pread does not move the fd's offset.
        let n = unsafe { libc::pread(fd, buf[done..].as_mut_ptr().cast(), buf.len() - done, (off + done as u64) as libc::off_t) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        done += n as usize;
    }
    Ok(())
}

impl Fingerprint {
    /// The fingerprint of an open file descriptor (read with `pread`: the fd's offset does not move).
    pub fn of_fd(fd: i32) -> std::io::Result<Fingerprint> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let size = st.st_size as u64;
        let mut h: u64 = 0xcbf29ce484222325;
        fnv(&mut h, &size.to_le_bytes());
        let head = size.min(EDGE);
        let mut buf = vec![0u8; head as usize];
        pread_full(fd, &mut buf, 0)?;
        fnv(&mut h, &buf);
        let tail = size.min(EDGE);
        buf.resize(tail as usize, 0);
        pread_full(fd, &mut buf, size - tail)?;
        fnv(&mut h, &buf);
        Ok(Fingerprint { size, hash: h })
    }

    /// The fingerprint of `path` (`/proc/self/fd/N` is read through that fd, never reopened).
    pub fn of_path(path: &Path) -> std::io::Result<Fingerprint> {
        if let Some(fd) = path.to_str().and_then(|s| s.strip_prefix("/proc/self/fd/")).and_then(|n| n.parse().ok()) {
            return Fingerprint::of_fd(fd);
        }
        let f = File::open(path)?;
        use std::os::fd::AsRawFd;
        Fingerprint::of_fd(f.as_raw_fd())
    }

    fn file_name(&self) -> String {
        format!("{:016x}-{:016x}.gljournal", self.size, self.hash)
    }

    /// The numbers-only token of this fingerprint's journal (32 hex digits), for the app's save marker.
    pub fn token(&self) -> String {
        format!("{:016x}{:016x}", self.size, self.hash)
    }

    /// The fingerprint a token names; None unless it is exactly 32 hex digits.
    pub fn from_token(t: &str) -> Option<Fingerprint> {
        if t.len() != 32 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Fingerprint { size: u64::from_str_radix(&t[..16], 16).ok()?, hash: u64::from_str_radix(&t[16..], 16).ok()? })
    }
}

/// Start-up recovery (TL4-2): delete the journal a save marker's token names, with no document open.
/// Fine if it is already gone; an error for anything that is not a token (never a path).
pub fn journal_drop(dir: &Path, token: &str) -> std::io::Result<()> {
    let fp = Fingerprint::from_token(token).ok_or(std::io::ErrorKind::InvalidInput)?;
    Journal::remove(dir, fp)
}

/// Start-up: delete every journal in `dir` that holds no record (its header only, or not even that).
/// A journal with steps in it is never deleted. Returns how many were deleted.
pub fn sweep_empty(dir: &Path) -> std::io::Result<u32> {
    let mut n = 0;
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    for entry in rd {
        let p = entry?.path();
        if p.extension().and_then(|e| e.to_str()) != Some("gljournal") {
            continue;
        }
        if std::fs::metadata(&p)?.len() <= HEADER_LEN {
            std::fs::remove_file(&p)?;
            n += 1;
        }
    }
    Ok(n)
}

/// One journal record.
#[derive(Clone, Debug, PartialEq)]
pub enum Record {
    Step(EditStep),
    Undo,
    Redo,
}

/// An open journal file, appended to after each step.
pub struct Journal {
    dir: PathBuf,
    fp: Fingerprint,
    file: File,
}

impl Journal {
    /// The journal of `fp` in `dir`: its intact records (a torn or damaged tail is cut off), and the
    /// journal opened for appending. A new, empty journal when there is none (or its header is not
    /// this document's).
    pub fn open(dir: &Path, fp: Fingerprint) -> std::io::Result<(Journal, Vec<Record>)> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(fp.file_name());
        let mut records = Vec::new();
        let mut good = 0u64;
        if let Ok(mut f) = File::open(&path) {
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            if header_ok(&bytes, fp) {
                good = HEADER_LEN;
                let mut at = HEADER_LEN as usize;
                while let Some((rec, next)) = read_record(&bytes, at) {
                    records.push(rec);
                    at = next;
                    good = at as u64;
                }
            }
        }
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
        if good == 0 {
            file.set_len(0)?;
            file.write_all(&header(fp))?;
            good = HEADER_LEN;
        }
        file.set_len(good)?;
        file.seek(SeekFrom::Start(good))?;
        file.sync_all()?;
        Ok((Journal { dir: dir.to_path_buf(), fp, file }, records))
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fp
    }

    /// The folder this journal lives in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Append one record and sync it to storage.
    pub fn append(&mut self, rec: &Record) -> std::io::Result<()> {
        let payload = encode(rec);
        let mut out = Vec::with_capacity(payload.len() + 8);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&check(&payload).to_le_bytes());
        out.extend_from_slice(&payload);
        self.file.write_all(&out)?;
        self.file.sync_data()
    }

    /// After a good save: an empty journal keyed to the saved bytes (`saved`). The journal of the state
    /// before the save is left in place; [`Journal::remove`] deletes it once the save has fully finished.
    pub fn rekey(&mut self, saved: Fingerprint) -> std::io::Result<()> {
        let path = self.dir.join(saved.file_name());
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path)?;
        file.write_all(&header(saved))?;
        file.sync_all()?;
        self.file = file;
        self.fp = saved;
        Ok(())
    }

    /// Delete the journal of `fp` in `dir` (no error if there is none).
    pub fn remove(dir: &Path, fp: Fingerprint) -> std::io::Result<()> {
        match std::fs::remove_file(dir.join(fp.file_name())) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The journal file of `fp` in `dir` (for tests and the app's clean-up).
    pub fn path_for(dir: &Path, fp: Fingerprint) -> PathBuf {
        dir.join(fp.file_name())
    }
}

fn header(fp: Fingerprint) -> Vec<u8> {
    let mut h = Vec::with_capacity(HEADER_LEN as usize);
    h.extend_from_slice(MAGIC);
    h.extend_from_slice(&VERSION.to_le_bytes());
    h.extend_from_slice(&[0, 0]);
    h.extend_from_slice(&fp.size.to_le_bytes());
    h.extend_from_slice(&fp.hash.to_le_bytes());
    h
}

fn header_ok(b: &[u8], fp: Fingerprint) -> bool {
    b.len() >= HEADER_LEN as usize && b[..HEADER_LEN as usize] == header(fp)[..]
}

/// FNV-1a 32 of the payload: enough to see a record cut or scrambled by a crash.
fn check(b: &[u8]) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for &x in b {
        h ^= x as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

fn read_record(b: &[u8], at: usize) -> Option<(Record, usize)> {
    let len = u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?);
    let sum = u32::from_le_bytes(b.get(at + 4..at + 8)?.try_into().ok()?);
    if len > MAX_RECORD {
        return None;
    }
    let payload = b.get(at + 8..at + 8 + len as usize)?;
    if check(payload) != sum {
        return None;
    }
    let mut r = Reader { b: payload, at: 0 };
    let rec = r.record()?;
    if r.at != payload.len() {
        return None;
    }
    Some((rec, at + 8 + len as usize))
}

// ---------------------------------------------------------------------------------------------
// encoding (little-endian, length-prefixed)

fn encode(rec: &Record) -> Vec<u8> {
    let mut w = Vec::new();
    match rec {
        Record::Step(s) => {
            w.push(1);
            put_u32(&mut w, s.ops.len() as u32);
            for op in &s.ops {
                put_op(&mut w, op);
            }
        }
        Record::Undo => w.push(2),
        Record::Redo => w.push(3),
    }
    w
}

fn put_u32(w: &mut Vec<u8>, v: u32) {
    w.extend_from_slice(&v.to_le_bytes());
}
fn put_i32(w: &mut Vec<u8>, v: i32) {
    w.extend_from_slice(&v.to_le_bytes());
}
fn put_f32(w: &mut Vec<u8>, v: f32) {
    w.extend_from_slice(&v.to_le_bytes());
}
fn put_str(w: &mut Vec<u8>, s: &str) {
    put_u32(w, s.len() as u32);
    w.extend_from_slice(s.as_bytes());
}
fn put_pts(w: &mut Vec<u8>, p: &[[f32; 2]]) {
    put_u32(w, p.len() as u32);
    for q in p {
        put_f32(w, q[0]);
        put_f32(w, q[1]);
    }
}
fn put_id(w: &mut Vec<u8>, id: &AnnotId) {
    match id {
        AnnotId::Name(n) => {
            w.push(1);
            put_str(w, n);
        }
        AnnotId::Obj(n) => {
            w.push(2);
            put_i32(w, *n);
        }
    }
}

fn kind_code(k: AnnotKind) -> u8 {
    match k {
        AnnotKind::Ink => 1,
        AnnotKind::Line => 2,
        AnnotKind::Square => 3,
        AnnotKind::Polygon => 4,
        AnnotKind::PolyLine => 5,
        AnnotKind::FreeText => 6,
        AnnotKind::Text => 7,
        AnnotKind::Other => 8,
    }
}

fn kind_of(c: u8) -> Option<AnnotKind> {
    Some(match c {
        1 => AnnotKind::Ink,
        2 => AnnotKind::Line,
        3 => AnnotKind::Square,
        4 => AnnotKind::Polygon,
        5 => AnnotKind::PolyLine,
        6 => AnnotKind::FreeText,
        7 => AnnotKind::Text,
        8 => AnnotKind::Other,
        _ => return None,
    })
}

fn put_data(w: &mut Vec<u8>, d: &AnnotData) {
    w.push(kind_code(d.kind));
    for v in d.rect {
        put_f32(w, v);
    }
    put_pts(w, &d.points);
    put_u32(w, d.ink.len() as u32);
    for s in &d.ink {
        put_pts(w, s);
    }
    for v in d.color {
        put_f32(w, v);
    }
    match d.fill {
        Some(c) => {
            w.push(1);
            for v in c {
                put_f32(w, v);
            }
        }
        None => w.push(0),
    }
    put_f32(w, d.width);
    put_f32(w, d.opacity);
    w.push(d.arrow as u8 | (d.arrow_start as u8) << 1);
    w.push(d.cloud as u8);
    put_str(w, &d.text);
    put_f32(w, d.font_size);
    match &d.measure {
        Some(m) => {
            w.push(1);
            put_str(w, &m.kind);
            put_str(w, &m.fmt);
            put_f32(w, m.size);
            w.push(m.auto_label as u8);
            put_str(w, &m.group);
            put_str(w, &m.subject);
        }
        None => w.push(0),
    }
}

fn put_op(w: &mut Vec<u8>, op: &EditOp) {
    match op {
        EditOp::Add { page, name, data } => {
            w.push(1);
            put_i32(w, *page);
            put_str(w, name);
            put_data(w, data);
        }
        EditOp::Change { page, id, data } => {
            w.push(2);
            put_i32(w, *page);
            put_id(w, id);
            put_data(w, data);
        }
        EditOp::Delete { page, id } => {
            w.push(3);
            put_i32(w, *page);
            put_id(w, id);
        }
        EditOp::Reinsert { page, obj, index } => {
            w.push(4);
            put_i32(w, *page);
            put_i32(w, *obj);
            put_i32(w, *index);
        }
        EditOp::SetScales { json } => {
            w.push(5);
            put_str(w, json);
        }
        EditOp::SetGccData { data } => {
            w.push(6);
            match data {
                Some(s) => {
                    w.push(1);
                    put_str(w, s);
                }
                None => w.push(0),
            }
        }
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn count(&mut self) -> Option<usize> {
        let n = self.u32()? as usize;
        // a count can never be larger than the bytes left
        (n <= self.b.len() - self.at).then_some(n)
    }
    fn str(&mut self) -> Option<String> {
        let n = self.count()?;
        String::from_utf8(self.bytes(n)?.to_vec()).ok()
    }
    fn pts(&mut self) -> Option<Vec<[f32; 2]>> {
        let n = self.count()?;
        (0..n).map(|_| Some([self.f32()?, self.f32()?])).collect()
    }
    fn id(&mut self) -> Option<AnnotId> {
        match self.u8()? {
            1 => Some(AnnotId::Name(self.str()?)),
            2 => Some(AnnotId::Obj(self.i32()?)),
            _ => None,
        }
    }
    fn data(&mut self) -> Option<AnnotData> {
        let mut d = AnnotData::new(kind_of(self.u8()?)?);
        for i in 0..4 {
            d.rect[i] = self.f32()?;
        }
        d.points = self.pts()?;
        let n = self.count()?;
        d.ink = (0..n).map(|_| self.pts()).collect::<Option<_>>()?;
        for i in 0..3 {
            d.color[i] = self.f32()?;
        }
        d.fill = match self.u8()? {
            0 => None,
            _ => Some([self.f32()?, self.f32()?, self.f32()?]),
        };
        d.width = self.f32()?;
        d.opacity = self.f32()?;
        let arrows = self.u8()?;
        d.arrow = arrows & 1 != 0;
        d.arrow_start = arrows & 2 != 0;
        d.cloud = self.u8()? != 0;
        d.text = self.str()?;
        d.font_size = self.f32()?;
        d.measure = match self.u8()? {
            0 => None,
            _ => Some(Measure {
                kind: self.str()?,
                fmt: self.str()?,
                size: self.f32()?,
                auto_label: self.u8()? != 0,
                group: self.str()?,
                subject: self.str()?,
            }),
        };
        Some(d)
    }
    fn op(&mut self) -> Option<EditOp> {
        Some(match self.u8()? {
            1 => EditOp::Add { page: self.i32()?, name: self.str()?, data: self.data()? },
            2 => EditOp::Change { page: self.i32()?, id: self.id()?, data: self.data()? },
            3 => EditOp::Delete { page: self.i32()?, id: self.id()? },
            4 => EditOp::Reinsert { page: self.i32()?, obj: self.i32()?, index: self.i32()? },
            5 => EditOp::SetScales { json: self.str()? },
            6 => EditOp::SetGccData { data: if self.u8()? != 0 { Some(self.str()?) } else { None } },
            _ => return None,
        })
    }
    fn record(&mut self) -> Option<Record> {
        Some(match self.u8()? {
            1 => {
                let n = self.count()?;
                Record::Step(EditStep { ops: (0..n).map(|_| self.op()).collect::<Option<_>>()? })
            }
            2 => Record::Undo,
            3 => Record::Redo,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip() {
        let mut d = AnnotData::new(AnnotKind::FreeText);
        d.rect = [1.0, 2.0, 3.0, 4.0];
        d.text = "Ü note".into();
        d.fill = Some([0.1, 0.2, 0.3]);
        d.measure = Some(Measure { kind: "measure-area".into(), fmt: "{}".into(), size: 12.0, auto_label: true, group: "G".into(), subject: "Area".into() });
        let mut ink = AnnotData::new(AnnotKind::Ink);
        ink.ink = vec![vec![[1.0, 2.0], [3.0, 4.0]], vec![[5.0, 6.0]]];
        let step = EditStep {
            ops: vec![
                EditOp::Add { page: 3, name: "gl-0123456789abcdef".into(), data: d.clone() },
                EditOp::Change { page: 0, id: AnnotId::Obj(9), data: ink },
                EditOp::Delete { page: 1, id: AnnotId::Name("x".into()) },
                EditOp::Reinsert { page: 1, obj: 12, index: 2 },
                EditOp::SetScales { json: r#"{"*":{"k":0.001,"label":"1:100"}}"#.into() },
            ],
        };
        for rec in [Record::Step(step), Record::Undo, Record::Redo] {
            let p = encode(&rec);
            let mut r = Reader { b: &p, at: 0 };
            assert_eq!(r.record(), Some(rec));
            assert_eq!(r.at, p.len());
        }
    }
}
