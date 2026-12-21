//! Executable inventory: find executables by content (not extension), hash
//! them with MD5, SHA-1, SHA-256, TLSH and ssdeep in a single read, and
//! optionally store them deduplicated by SHA-256.
//!
//! Output (inside the collection folder):
//!
//! ```text
//! binaries/<artifact>/inventory.jsonl   one JSON object per executable
//! binaries/<artifact>/inventory.csv     same, for spreadsheets / timeline tools
//! binaries/store/<sha256[..2]>/<sha256> file contents when `copy: true`
//! ```

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use md5::Md5;
use serde::Serialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::catalog::{BinaryScan, ExecKind};

/// What the executable inventory is doing right now.
pub enum ScanProgress<'a> {
    Listing { path: &'a Path, files: usize },
    Hashing { path: &'a Path, executables: usize, bytes_read: u64 },
}

#[derive(Debug, Clone, Serialize)]
pub struct BinaryRecord {
    pub path: PathBuf,
    pub kind: ExecKind,
    pub size: u64,
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
    /// TLSH (T1 format); absent for files under 50 bytes or with too little variety.
    pub tlsh: Option<String>,
    pub ssdeep: Option<String>,
    pub modified_utc: Option<String>,
    pub created_utc: Option<String>,
    /// Relative path of the stored copy, when copying.
    pub stored: Option<PathBuf>,
    pub error: Option<String>,
}

/// Bytes [`sniff`] needs to tell programs from object files and look-alikes.
pub const SNIFF_LEN: usize = 20;

/// Identify executable content from the first bytes of a file (up to
/// [`SNIFF_LEN`]). Only things that can run count: ELF executables and shared
/// libraries but not relocatable objects (`.o`) or core dumps; Mach-O
/// executables, dylibs and bundles but not objects; `#!/...` scripts but not
/// Rust source (`#![...]`); fat Mach-O but not Java classes (same magic).
pub fn sniff(head: &[u8]) -> Option<ExecKind> {
    let u16_at = |i: usize, le: bool| head.get(i..i + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |i: usize, le: bool| {
        head.get(i..i + 4).map(|b| {
            let a = [b[0], b[1], b[2], b[3]];
            if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
        })
    };
    match head {
        [b'M', b'Z', ..] => Some(ExecKind::Pe),
        [0x7f, b'E', b'L', b'F', ..] => {
            let le = head.get(5) != Some(&2);
            // e_type: 2 = executable, 3 = shared object / PIE. Unknown when the file is tiny.
            match u16_at(16, le) {
                Some(2 | 3) | None => Some(ExecKind::Elf),
                _ => None,
            }
        }
        [0xfe, 0xed, 0xfa, 0xce | 0xcf, ..] | [0xce | 0xcf, 0xfa, 0xed, 0xfe, ..] => {
            let le = head[0] != 0xfe;
            // filetype: 1 object, 4 core, 10 dSYM companion are not programs.
            match u32_at(12, le) {
                Some(1 | 4 | 10) => None,
                _ => Some(ExecKind::Macho),
            }
        }
        // Universal binary: small architecture count. Java class files share the
        // magic but carry their version (45 and up) in the same place.
        [0xca, 0xfe, 0xba, 0xbe, ..] => match u32_at(4, false) {
            Some(n) if n < 20 => Some(ExecKind::Macho),
            None => Some(ExecKind::Macho),
            _ => None,
        },
        [b'#', b'!', rest @ ..] => {
            let first = rest.iter().find(|c| **c != b' ' && **c != b'\t');
            matches!(first, Some(b'/')).then_some(ExecKind::Script)
        }
        _ => None,
    }
}

/// Candidate files under the scan roots (no content check yet): used by the
/// plan for counts and sizes, and by the scan itself.
pub fn candidates(scan: &BinaryScan, exclude_dir: Option<&Path>) -> Vec<(PathBuf, u64)> {
    candidates_until(scan, exclude_dir, None, None, &mut |_, _| {}).0
}

/// Like [`candidates`], but stops at `deadline` or when `cancel` is set; the
/// flag says it stopped early. `tick` gets the current path and the number of
/// files listed so far, about twice a second.
pub fn candidates_until(
    scan: &BinaryScan,
    exclude_dir: Option<&Path>,
    deadline: Option<std::time::Instant>,
    cancel: Option<&AtomicBool>,
    tick: &mut dyn FnMut(&Path, usize),
) -> (Vec<(PathBuf, u64)>, bool) {
    let mut last_tick = std::time::Instant::now();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let excl: Vec<String> = scan.exclude.iter().map(|e| e.to_ascii_lowercase().replace('\\', "/")).collect();
    for root in &scan.roots {
        let pattern = crate::expand::expand_tokens(root);
        let pattern = pattern.trim_end_matches('/');
        let roots: Vec<PathBuf> = glob::glob(pattern).map(|g| g.filter_map(|p| p.ok()).collect()).unwrap_or_default();
        for r in roots {
            let walker = walkdir::WalkDir::new(&r).follow_links(false).same_file_system(true).into_iter().filter_entry(|e| {
                if exclude_dir.is_some_and(|x| e.path().starts_with(x)) {
                    return false;
                }
                let p = e.path().to_string_lossy().to_ascii_lowercase().replace('\\', "/");
                !excl.iter().any(|x| p.contains(x.as_str()))
            });
            for e in walker.filter_map(|e| e.ok()) {
                if deadline.is_some_and(|d| std::time::Instant::now() > d)
                    || cancel.is_some_and(|c| c.load(Ordering::Relaxed))
                {
                    return (out, true);
                }
                if last_tick.elapsed().as_millis() >= 400 {
                    last_tick = std::time::Instant::now();
                    tick(e.path(), out.len());
                }
                if !e.file_type().is_file() {
                    continue;
                }
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                if size < 4 {
                    continue;
                }
                if seen.insert(e.path().to_path_buf()) {
                    out.push((e.into_path(), size));
                }
            }
        }
    }
    (out, false)
}

/// Cheap pre-filter for the plan: likely executables by extension (Windows)
/// or execute permission (Unix). The scan itself always checks content.
pub fn likely_executable(path: &Path, kinds: &[ExecKind]) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if kinds.contains(&ExecKind::Pe)
        && matches!(ext.as_str(), "exe" | "dll" | "sys" | "scr" | "cpl" | "ocx" | "com" | "efi" | "drv" | "mui" | "msi" | "node")
    {
        return true;
    }
    if kinds.contains(&ExecKind::Script) && matches!(ext.as_str(), "sh" | "py" | "pl" | "rb" | "ps1" | "bat" | "cmd" | "vbs" | "js")
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::metadata(path) {
            return m.permissions().mode() & 0o111 != 0;
        }
    }
    false
}

pub struct ScanSummary {
    pub executables: usize,
    pub bytes_read: u64,
    pub bytes_stored: u64,
    pub errors: usize,
}

/// Walk, identify, hash and (optionally) store, on several threads.
/// `progress` is called about twice a second, while the folders are being
/// listed and then while the executables are hashed.
pub fn run(
    artifact: &str,
    scan: &BinaryScan,
    out_root: &Path,
    exclude_dir: Option<&Path>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(ScanProgress),
) -> Result<ScanSummary> {
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    use std::sync::{Mutex, mpsc};

    let dir = out_root.join("binaries").join(artifact.replace(['/', '\\'], "_"));
    std::fs::create_dir_all(&dir)?;
    let mut jsonl = BufWriter::new(File::create(dir.join("inventory.jsonl"))?);
    let mut csv = BufWriter::new(File::create(dir.join("inventory.csv"))?);
    writeln!(csv, "path,kind,size,md5,sha1,sha256,tlsh,ssdeep,modified_utc,created_utc,stored,error")?;

    let max = scan.max_size_mb.saturating_mul(1024 * 1024);
    let (list, _) = candidates_until(scan, exclude_dir, None, Some(cancel), &mut |path, files| {
        progress(ScanProgress::Listing { path, files });
    });
    let next = AtomicUsize::new(0);
    let bytes_read = AtomicU64::new(0);
    let bytes_stored = AtomicU64::new(0);
    let stored: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
    // Hashing is CPU-bound (TLSH and ssdeep especially); a few workers keep
    // the disk busy without starving the machine under investigation.
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 6);
    let (tx, rx) = mpsc::channel::<BinaryRecord>();

    let mut summary = ScanSummary { executables: 0, bytes_read: 0, bytes_stored: 0, errors: 0 };
    let mut write_err: Option<anyhow::Error> = None;
    std::thread::scope(|sc| {
        for _ in 0..workers {
            let tx = tx.clone();
            let (list, next, bytes_read, bytes_stored, stored) = (&list, &next, &bytes_read, &bytes_stored, &stored);
            sc.spawn(move || {
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, size)) = list.get(i) else { break };
                    let Some(rec) = examine(path, *size, scan, max, out_root, &mut buf, bytes_read, bytes_stored, stored) else {
                        continue;
                    };
                    if tx.send(rec).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut last = std::time::Instant::now();
        for rec in rx {
            summary.executables += 1;
            if rec.error.is_some() {
                summary.errors += 1;
            }
            if last.elapsed() >= std::time::Duration::from_millis(500) {
                progress(ScanProgress::Hashing {
                    path: &rec.path,
                    executables: summary.executables,
                    bytes_read: bytes_read.load(Ordering::Relaxed),
                });
                last = std::time::Instant::now();
            }
            if write_err.is_none() {
                if let Err(e) = write_record(&mut jsonl, &mut csv, &rec) {
                    write_err = Some(e);
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        }
    });
    if let Some(e) = write_err {
        return Err(e);
    }
    jsonl.flush()?;
    csv.flush()?;
    summary.bytes_read = bytes_read.into_inner();
    summary.bytes_stored = bytes_stored.into_inner();
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn examine(
    path: &Path,
    size: u64,
    scan: &BinaryScan,
    max: u64,
    out_root: &Path,
    buf: &mut [u8],
    bytes_read: &std::sync::atomic::AtomicU64,
    bytes_stored: &std::sync::atomic::AtomicU64,
    stored: &std::sync::Mutex<HashSet<String>>,
) -> Option<BinaryRecord> {
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; SNIFF_LEN];
    let mut got = 0;
    while got < head.len() {
        match f.read(&mut head[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(_) => return None,
        }
    }
    let kind = sniff(&head[..got])?;
    if !scan.kinds.contains(&kind) {
        return None;
    }
    drop(f);
    let meta = std::fs::metadata(path).ok();
    let mut rec = BinaryRecord {
        path: path.to_path_buf(),
        kind,
        size,
        md5: String::new(),
        sha1: String::new(),
        sha256: String::new(),
        tlsh: None,
        ssdeep: None,
        modified_utc: meta.as_ref().and_then(|m| m.modified().ok()).map(crate::system_time_utc),
        created_utc: meta.as_ref().and_then(|m| m.created().ok()).map(crate::system_time_utc),
        stored: None,
        error: None,
    };
    match hash_file(path, size <= max, buf) {
        Ok(h) => {
            bytes_read.fetch_add(size, Ordering::Relaxed);
            rec.md5 = h.md5;
            rec.sha1 = h.sha1;
            rec.sha256 = h.sha256;
            rec.tlsh = h.tlsh;
            rec.ssdeep = h.ssdeep;
            if scan.copy && size <= max {
                let rel = PathBuf::from("binaries/store").join(&rec.sha256[..2]).join(&rec.sha256);
                let first = stored.lock().map(|mut s| s.insert(rec.sha256.clone())).unwrap_or(false);
                if first {
                    match crate::collect::copy_hashed(path, &out_root.join(&rel)) {
                        Ok((n, _)) => {
                            bytes_stored.fetch_add(n, Ordering::Relaxed);
                        }
                        Err(e) => rec.error = Some(format!("copy: {e:#}")),
                    }
                }
                if rec.error.is_none() {
                    rec.stored = Some(rel);
                }
            }
        }
        Err(e) => rec.error = Some(format!("{e:#}")),
    }
    Some(rec)
}

fn write_record(jsonl: &mut impl Write, csv: &mut impl Write, rec: &BinaryRecord) -> Result<()> {
    writeln!(jsonl, "{}", serde_json::to_string(rec)?)?;
    writeln!(
        csv,
        "{},{:?},{},{},{},{},{},{},{},{},{},{}",
        csv_field(&rec.path.display().to_string()),
        rec.kind,
        rec.size,
        rec.md5,
        rec.sha1,
        rec.sha256,
        rec.tlsh.as_deref().unwrap_or(""),
        csv_field(rec.ssdeep.as_deref().unwrap_or("")),
        rec.modified_utc.as_deref().unwrap_or(""),
        rec.created_utc.as_deref().unwrap_or(""),
        rec.stored.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
        csv_field(rec.error.as_deref().unwrap_or("")),
    )?;
    Ok(())
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub struct Hashes {
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
    pub tlsh: Option<String>,
    pub ssdeep: Option<String>,
}

/// One read, five hashes. Fuzzy hashes only when `fuzzy` (size limit).
pub fn hash_file(path: &Path, fuzzy: bool, buf: &mut [u8]) -> Result<Hashes> {
    let mut f = File::open(path)?;
    let mut md5 = Md5::new();
    let mut sha1 = Sha1::new();
    let mut sha256 = Sha256::new();
    let mut tlsh = fuzzy.then(tlsh2::TlshDefaultBuilder::new);
    let mut ssdeep = fuzzy.then(fuzzyhash::FuzzyHash::default);
    loop {
        let n = f.read(buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        md5.update(chunk);
        sha1.update(chunk);
        sha256.update(chunk);
        if let Some(t) = tlsh.as_mut() {
            t.update(chunk);
        }
        if let Some(s) = ssdeep.as_mut() {
            s.update(chunk);
        }
    }
    Ok(Hashes {
        md5: hex::encode(md5.finalize()),
        sha1: hex::encode(sha1.finalize()),
        sha256: hex::encode(sha256.finalize()),
        tlsh: tlsh.and_then(|t| t.build()).map(|h| String::from_utf8_lossy(&h.hash()).to_string()),
        ssdeep: ssdeep.map(|mut s| {
            s.finalize();
            s.to_string()
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_kinds() {
        assert_eq!(sniff(b"MZ\x90\x00"), Some(ExecKind::Pe));
        assert_eq!(sniff(b"\x7fELF"), Some(ExecKind::Elf));
        assert_eq!(sniff(&[0xcf, 0xfa, 0xed, 0xfe]), Some(ExecKind::Macho));
        assert_eq!(sniff(b"#!/b"), Some(ExecKind::Script));
        assert_eq!(sniff(b"PK\x03\x04"), None);
        assert_eq!(sniff(b"#! /usr/bin/env python"), Some(ExecKind::Script));
        assert_eq!(sniff(b"#![allow(dead_code)]"), None, "Rust inner attribute");
        let elf = |t: u8| {
            let mut h = *b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\0\0\0\0";
            h[16] = t;
            h
        };
        assert_eq!(sniff(&elf(1)), None, "relocatable object");
        assert_eq!(sniff(&elf(2)), Some(ExecKind::Elf));
        assert_eq!(sniff(&elf(3)), Some(ExecKind::Elf));
        assert_eq!(sniff(&elf(4)), None, "core dump");
        let mut obj = [0u8; 16];
        obj[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        obj[12] = 1;
        assert_eq!(sniff(&obj), None, "Mach-O object");
        obj[12] = 2;
        assert_eq!(sniff(&obj), Some(ExecKind::Macho));
        assert_eq!(sniff(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2]), Some(ExecKind::Macho), "universal");
        assert_eq!(sniff(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52]), None, "Java class");
    }

    #[test]
    fn hashes_known_input() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x");
        // deterministic pseudo-random content, big enough for TLSH and ssdeep
        let mut v = Vec::new();
        let mut x: u32 = 1;
        for _ in 0..20000 {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            v.push((x >> 16) as u8);
        }
        std::fs::write(&p, &v).unwrap();
        let mut buf = vec![0u8; 4096];
        let h = hash_file(&p, true, &mut buf).unwrap();
        assert_eq!(h.sha256, hex::encode(Sha256::digest(&v)));
        assert!(h.tlsh.as_deref().unwrap().starts_with("T1"));
        assert!(h.ssdeep.as_deref().unwrap().contains(':'));
    }
}
