//! Run a collection: memory first, then live state, then files.
//!
//! Output layout under the destination:
//!
//! ```text
//! <case>_<host>_<YYYYmmddTHHMMSSZ>/
//!   memory/      image + tool log (+ kernel symbol files on Linux)
//!   live/        system.json, processes.json
//!   files/       copies under their original path (C/Windows/..., etc/...)
//!   events.ndjson   every event of the run, one JSON object per line
//!   manifest.json   host, selection, every file with SHA-256 and original times
//!   manifest.json.sha256
//! ```

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::catalog::{Catalog, LiveCollector, Os, Selection};
use crate::memory;
use crate::plan::Plan;
use crate::system::{host_info, HostInfo};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Started { output_dir: PathBuf },
    Phase { name: String },
    Progress { done_bytes: u64, total_bytes: u64, current: String },
    Warning { message: String },
    Error { message: String },
    Finished { output_dir: PathBuf, files: usize, errors: usize, bytes: u64, cancelled: bool },
}

#[derive(Debug, Clone, Serialize)]
pub struct FileRecord {
    pub artifact: String,
    pub source: PathBuf,
    /// Path relative to the output folder.
    pub stored: Option<PathBuf>,
    pub size: u64,
    pub sha256: Option<String>,
    pub modified_utc: Option<String>,
    pub accessed_utc: Option<String>,
    pub created_utc: Option<String>,
    pub error: Option<String>,
    /// `raw` when the file was locked and read straight from the NTFS volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<&'static str>,
    /// For live commands: program, exit code, duration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Leading sparse bytes not stored (e.g. the unallocated start of `$J`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sparse_prefix_bytes: Option<u64>,
}

impl FileRecord {
    fn new(artifact: &str, source: PathBuf) -> FileRecord {
        FileRecord {
            artifact: artifact.to_string(),
            source,
            stored: None,
            size: 0,
            sha256: None,
            modified_utc: None,
            accessed_utc: None,
            created_utc: None,
            error: None,
            method: None,
            note: None,
            sparse_prefix_bytes: None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Manifest {
    pub tool: &'static str,
    pub tool_version: &'static str,
    pub case: String,
    pub examiner: Option<String>,
    pub host: HostInfo,
    pub started_utc: String,
    pub finished_utc: String,
    pub selection: Selection,
    pub memory: Option<FileRecord>,
    pub live: Vec<FileRecord>,
    pub files: Vec<FileRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub binaries: Vec<ScanRecord>,
    pub cancelled: bool,
}

#[derive(Debug, Serialize)]
pub struct ScanRecord {
    pub artifact: String,
    pub executables: usize,
    pub bytes_read: u64,
    pub bytes_stored: u64,
    pub errors: usize,
    /// inventory.jsonl / inventory.csv with their SHA-256.
    pub outputs: Vec<FileRecord>,
}

pub struct CollectOptions {
    pub dest: PathBuf,
    pub case: String,
    pub examiner: Option<String>,
    pub tools_dir: PathBuf,
}

pub fn output_dir_name(case: &str, hostname: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
    };
    format!("{}_{}_{}", clean(case), clean(hostname), chrono::Utc::now().format("%Y%m%dT%H%M%SZ"))
}

/// Collect according to `plan`. `on_event` receives every event (also written
/// to `events.ndjson`). Setting `cancel` stops at the next file boundary.
pub fn run(
    catalog: &Catalog,
    sel: &Selection,
    plan: &Plan,
    opts: &CollectOptions,
    cancel: &AtomicBool,
    mut on_event: impl FnMut(&Event),
) -> Result<PathBuf> {
    let host = host_info();
    let out = opts.dest.join(output_dir_name(&opts.case, &host.hostname));
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    let mut log = BufWriter::new(File::create(out.join("events.ndjson"))?);
    // Progress lines come once per file: writing each one through to a USB
    // stick costs more than the copy of a small file. They reach the disk at
    // most a few times a second; everything else is written at once.
    let mut last_flush = std::time::Instant::now();
    let mut emit = |e: Event| {
        if let Ok(line) = serde_json::to_string(&e) {
            let _ = writeln!(log, "{line}");
            if !matches!(e, Event::Progress { .. }) || last_flush.elapsed().as_millis() >= 250 {
                let _ = log.flush();
                last_flush = std::time::Instant::now();
            }
        }
        on_event(&e);
    };

    let started = crate::now_utc();
    emit(Event::Started { output_dir: out.clone() });
    let total = plan.total_bytes;
    let mut done: u64 = 0;
    let mut errors = 0usize;
    // Never fill the destination: a full system disk can hang the examined host.
    let reserve = crate::plan::reserve_bytes(&plan.destination);
    let short_of = |need: u64| crate::system::free_space(&out).filter(|free| *free < need.saturating_add(reserve));
    let full_msg = |free: u64| {
        format!(
            "destination nearly full ({} free, {} kept in reserve)",
            crate::system::human_bytes(free),
            crate::system::human_bytes(reserve)
        )
    };

    // 1. memory (most volatile)
    let mut memory_record = None;
    if sel.memory && !cancel.load(Ordering::Relaxed) {
        emit(Event::Phase { name: "memory".into() });
        match short_of(plan.memory_bytes).map_or_else(|| memory_phase(&out, opts, total, &mut emit), |free| {
            Err(anyhow::anyhow!("{}: memory image of {} not written", full_msg(free), crate::system::human_bytes(plan.memory_bytes)))
        }) {
            Ok(rec) => {
                done += rec.size;
                memory_record = Some(rec);
            }
            Err(e) => {
                errors += 1;
                emit(Event::Error { message: format!("memory acquisition failed: {e:#}") });
            }
        }
        emit(Event::Progress { done_bytes: done, total_bytes: total, current: "memory".into() });
    }

    // 2. live state
    let mut live_records = Vec::new();
    let live: Vec<(&str, LiveCollector)> = sel
        .artifacts
        .iter()
        .filter_map(|id| catalog.artifact(id).and_then(|a| a.live.map(|l| (a.id.as_str(), l))))
        .collect();
    if !live.is_empty() && !cancel.load(Ordering::Relaxed) {
        emit(Event::Phase { name: "live".into() });
        std::fs::create_dir_all(out.join("live"))?;
        for (id, kind) in live {
            let (name, json) = match kind {
                LiveCollector::SystemInfo => ("system.json", serde_json::to_vec_pretty(&crate::live::system_info())),
                LiveCollector::Processes => ("processes.json", serde_json::to_vec_pretty(&crate::live::processes())),
            };
            let rel = PathBuf::from("live").join(name);
            let rec = match json.map_err(anyhow::Error::from).and_then(|b| write_hashed(&out.join(&rel), &b)) {
                Ok((size, sha)) => FileRecord {
                    stored: Some(rel),
                    size,
                    sha256: Some(sha),
                    ..FileRecord::new(id, PathBuf::from(format!("live:{name}")))
                },
                Err(e) => {
                    errors += 1;
                    emit(Event::Error { message: format!("{id}: {e:#}") });
                    continue;
                }
            };
            live_records.push(rec);
        }
    }

    // 2b. live commands (network, DNS cache, sessions, services...)
    let cmd_arts: Vec<&crate::catalog::Artifact> = sel
        .artifacts
        .iter()
        .filter_map(|id| catalog.artifact(id))
        .filter(|a| !a.commands.is_empty())
        .collect();
    if !cmd_arts.is_empty() && !cancel.load(Ordering::Relaxed) {
        if live_records.is_empty() {
            emit(Event::Phase { name: "live".into() });
        }
        'arts: for a in cmd_arts {
            let rel_dir = PathBuf::from("live").join(a.id.replace(['/', '\\'], "_"));
            for c in &a.commands {
                if cancel.load(Ordering::Relaxed) {
                    break 'arts;
                }
                if let Some(free) = short_of(0) {
                    errors += 1;
                    emit(Event::Error { message: format!("{}: remaining live commands skipped", full_msg(free)) });
                    break 'arts;
                }
                emit(Event::Progress { done_bytes: done, total_bytes: total, current: format!("{}: {}", a.id, c.display()) });
                match crate::commands::run(c, &out.join(&rel_dir)) {
                    Ok(None) => {}
                    Ok(Some(r)) => {
                        let note = format!(
                            "{} -> exit {}{} in {:.1}s",
                            std::iter::once(r.program.display().to_string()).chain(c.run[1..].iter().cloned()).collect::<Vec<_>>().join(" "),
                            r.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
                            if r.timed_out { " (killed: timeout)" } else { "" },
                            r.seconds
                        );
                        for (path, suffix) in [(Some(r.stdout.clone()), ""), (r.stderr.clone(), ".stderr")] {
                            let Some(path) = path else { continue };
                            let name = format!("{}{suffix}", c.name);
                            let rel = rel_dir.join(&name);
                            match hash_file(&path) {
                                Ok((size, sha)) => {
                                    done += size;
                                    let mut rec = FileRecord {
                                        stored: Some(rel),
                                        size,
                                        sha256: Some(sha),
                                        note: Some(note.clone()),
                                        ..FileRecord::new(&a.id, PathBuf::from(format!("cmd:{name}")))
                                    };
                                    if r.timed_out && suffix.is_empty() {
                                        errors += 1;
                                        rec.error = Some("command killed after timeout; output may be partial".into());
                                    }
                                    live_records.push(rec);
                                }
                                Err(e) => {
                                    errors += 1;
                                    emit(Event::Error { message: format!("{}: {name}: {e:#}", a.id) });
                                }
                            }
                        }
                        if r.timed_out {
                            emit(Event::Warning { message: format!("{}: {} timed out", a.id, c.name) });
                        }
                    }
                    Err(e) => {
                        errors += 1;
                        emit(Event::Error { message: format!("{}: {}: {e:#}", a.id, c.name) });
                    }
                }
            }
        }
    }

    // 3. files
    let mut file_records = Vec::with_capacity(plan.files.len());
    let mut raw = crate::raw::RawReader::new();
    let mut skipped_full = 0usize;
    if !plan.files.is_empty() {
        emit(Event::Phase { name: "files".into() });
    }
    for pf in &plan.files {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let rel = PathBuf::from("files").join(crate::expand::relative_dest(&pf.path));
        let mut rec = FileRecord { size: pf.size, ..FileRecord::new(&pf.artifact, pf.path.clone()) };
        if let Ok(m) = std::fs::metadata(&pf.path) {
            rec.modified_utc = m.modified().ok().map(crate::system_time_utc);
            rec.accessed_utc = m.accessed().ok().map(crate::system_time_utc);
            rec.created_utc = m.created().ok().map(crate::system_time_utc);
        }
        let dst = out.join(&rel);
        if let Some(free) = short_of(pf.size) {
            // Skip this file but keep going: smaller files after it may still fit.
            errors += 1;
            skipped_full += 1;
            rec.error = Some(format!("not copied: {}", full_msg(free)));
            file_records.push(rec);
            continue;
        }
        let result = match copy_hashed(&pf.path, &dst) {
            Ok(v) => Ok((v, None)),
            // Locked (registry hives in use, $MFT, $J, pagefile) or not listable
            // (NTFS metadata files): read the NTFS volume directly.
            Err(e) if cfg!(windows) => match raw.copy(&pf.path, &dst) {
                Ok(c) => Ok(((c.size, c.sha256), Some(c.sparse_prefix))),
                Err(raw_err) => Err(anyhow::anyhow!("{e:#}; raw read: {raw_err:#}")),
            },
            Err(e) => Err(e),
        };
        match result {
            Ok(((size, sha), sparse)) => {
                rec.stored = Some(rel);
                rec.size = size;
                rec.sha256 = Some(sha);
                if let Some(sp) = sparse {
                    rec.method = Some("raw");
                    rec.sparse_prefix_bytes = (sp > 0).then_some(sp);
                }
                done += size;
            }
            Err(_) if vanished(&pf.path) => {
                // Listed at plan time, deleted before the copy: SQLite -wal/-shm
                // journals, lock and temp files. Recorded, not an error.
                let _ = std::fs::remove_file(&dst);
                rec.size = 0;
                rec.note = Some("removed by the system before it could be copied (temporary file)".into());
            }
            Err(e) => {
                errors += 1;
                let _ = std::fs::remove_file(&dst);
                let mut msg = format!("{e:#}");
                if cfg!(target_os = "macos") && msg.contains("Operation not permitted") {
                    msg.push_str(" (macOS privacy protection: give Full Disk Access to the app running irkit)");
                }
                emit(Event::Warning { message: format!("{}: {msg}", pf.path.display()) });
                rec.error = Some(msg);
            }
        }
        file_records.push(rec);
        emit(Event::Progress { done_bytes: done, total_bytes: total, current: pf.path.display().to_string() });
    }

    if skipped_full > 0 {
        emit(Event::Error {
            message: format!(
                "{skipped_full} files not copied: the destination ran low on space (see manifest errors)"
            ),
        });
    }

    // 4. executable inventory (slowest, least volatile)
    let mut scan_records = Vec::new();
    let scans: Vec<_> = sel
        .artifacts
        .iter()
        .filter_map(|id| catalog.artifact(id).and_then(|a| a.scan.as_ref().map(|s| (a.id.clone(), s.clone()))))
        .collect();
    if !scans.is_empty() && !cancel.load(Ordering::Relaxed) {
        emit(Event::Phase { name: "binaries".into() });
    }
    for (id, scan) in scans {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if let Some(free) = short_of(0) {
            errors += 1;
            emit(Event::Error { message: format!("{id}: {}: executable inventory skipped", full_msg(free)) });
            continue;
        }
        let base_done = done;
        let res = crate::binaries::run(&id, &scan, &out, Some(&out), cancel, |p| {
            use crate::binaries::ScanProgress;
            let current = match p {
                ScanProgress::Listing { path, files } => format!("listing folders: {files} files so far · {}", path.display()),
                ScanProgress::Hashing { path, executables, bytes_read } => format!(
                    "{executables} executables hashed, {} read · {}",
                    crate::system::human_bytes(bytes_read),
                    path.display()
                ),
            };
            emit(Event::Progress { done_bytes: base_done, total_bytes: total, current });
        });
        match res {
            Ok(sum) => {
                done += sum.bytes_stored;
                let dir = PathBuf::from("binaries").join(id.replace(['/', '\\'], "_"));
                let mut outputs = Vec::new();
                for name in ["inventory.jsonl", "inventory.csv"] {
                    let rel = dir.join(name);
                    if let Ok((size, sha)) = hash_file(&out.join(&rel)) {
                        outputs.push(FileRecord { stored: Some(rel), size, sha256: Some(sha), ..FileRecord::new(&id, PathBuf::from(format!("scan:{name}"))) });
                    }
                }
                emit(Event::Progress {
                    done_bytes: done,
                    total_bytes: total,
                    current: format!("{id}: {} executables hashed", sum.executables),
                });
                errors += sum.errors;
                scan_records.push(ScanRecord {
                    artifact: id,
                    executables: sum.executables,
                    bytes_read: sum.bytes_read,
                    bytes_stored: sum.bytes_stored,
                    errors: sum.errors,
                    outputs,
                });
            }
            Err(e) => {
                errors += 1;
                emit(Event::Error { message: format!("{id}: {e:#}") });
            }
        }
    }

    let cancelled = cancel.load(Ordering::Relaxed);
    let manifest = Manifest {
        tool: "irkit",
        tool_version: env!("CARGO_PKG_VERSION"),
        case: opts.case.clone(),
        examiner: opts.examiner.clone(),
        host,
        started_utc: started,
        finished_utc: crate::now_utc(),
        selection: sel.clone(),
        memory: memory_record,
        live: live_records,
        files: file_records,
        binaries: scan_records,
        cancelled,
    };
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    let (_, sha) = write_hashed(&out.join("manifest.json"), &bytes)?;
    std::fs::write(out.join("manifest.json.sha256"), format!("{sha}  manifest.json\n"))?;

    let stored = manifest.files.iter().filter(|f| f.stored.is_some()).count()
        + manifest.binaries.iter().map(|b| b.executables).sum::<usize>()
        + manifest.live.len()
        + usize::from(manifest.memory.is_some());
    emit(Event::Finished { output_dir: out.clone(), files: stored, errors, bytes: done, cancelled });
    Ok(out)
}

fn memory_phase(out: &Path, opts: &CollectOptions, total: u64, emit: &mut impl FnMut(Event)) -> Result<FileRecord> {
    let os = Os::current();
    if os == Os::Macos {
        anyhow::bail!("physical memory cannot be acquired on a live macOS system");
    }
    let tool = memory::find_tool(&opts.tools_dir, os).with_context(|| {
        format!(
            "no memory tool in {} (expected winpmem_mini_x64*.exe on Windows, avml on Linux)",
            opts.tools_dir.join(os.as_str()).display()
        )
    })?;
    let rel = PathBuf::from("memory").join(format!("memory.{}", tool.kind.file_extension()));
    let image = out.join(&rel);
    emit(Event::Progress { done_bytes: 0, total_bytes: 0, current: format!("running {}", tool.path.display()) });
    memory::acquire(&tool, &image, |written| {
        emit(Event::Progress {
            done_bytes: written,
            total_bytes: total,
            current: format!("memory image: {} written", crate::system::human_bytes(written)),
        });
    })?;

    if os == Os::Linux {
        for src in memory::linux_symbol_sources() {
            let dst = out.join("memory").join("kernel").join(crate::expand::relative_dest(&src));
            if let Err(e) = copy_hashed(&src, &dst) {
                emit(Event::Warning { message: format!("kernel symbols {}: {e:#}", src.display()) });
            }
        }
    }

    let (size, sha) = hash_file(&image)?;
    Ok(FileRecord { stored: Some(rel), size, sha256: Some(sha), ..FileRecord::new("memory", PathBuf::from("physical-memory")) })
}

fn write_hashed(dst: &Path, bytes: &[u8]) -> Result<(u64, String)> {
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(dst, bytes)?;
    Ok((bytes.len() as u64, hex::encode(Sha256::digest(bytes))))
}

/// Copy `src` to `dst` while hashing what was read.
pub fn copy_hashed(src: &Path, dst: &Path) -> Result<(u64, String)> {
    let mut input = File::open(src).with_context(|| format!("opening {}", src.display()))?;
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p)?;
    }
    let mut output = BufWriter::new(File::create(dst).with_context(|| format!("creating {}", dst.display()))?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        total += n as u64;
    }
    output.flush()?;
    Ok((total, hex::encode(hasher.finalize())))
}

pub fn hash_file(p: &Path) -> Result<(u64, String)> {
    let mut f = File::open(p)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// True when a regular file no longer exists. NTFS metadata files and streams
/// (`$MFT`, `$UsnJrnl:$J`) never show in the namespace, so they never count.
fn vanished(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if name.starts_with('$') || name.contains(':') {
        return false;
    }
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_files_with_hashes_and_manifest() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("a.log"), b"hello").unwrap();
        let yaml = format!(
            "artifacts:\n  - id: t\n    name: T\n    category: C\n    os: [windows, linux, macos]\n    description: d\n    sources: [{{ path: '{}', mask: '*.log' }}]\n  - id: s\n    name: S\n    category: C\n    os: [windows, linux, macos]\n    description: d\n    live: system_info\n",
            src.path().display()
        );
        let mut cat = Catalog::default();
        cat.merge_yaml(&yaml).unwrap();
        let sel = cat.resolve(Os::current(), None, &["t".into(), "s".into()]).unwrap();
        let plan = crate::plan::build(&cat, &sel, dst.path(), None);
        assert_eq!(plan.files.len(), 1);
        let opts = CollectOptions {
            dest: dst.path().to_path_buf(),
            case: "CASE 1".into(),
            examiner: None,
            tools_dir: PathBuf::from("/nonexistent"),
        };
        let mut events = Vec::new();
        let out = run(&cat, &sel, &plan, &opts, &AtomicBool::new(false), |e| events.push(e.clone())).unwrap();

        let m: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(
            m["files"][0]["sha256"],
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(m["live"][0]["stored"], "live/system.json");
        assert!(out.join("events.ndjson").exists());
        assert!(matches!(events.last(), Some(Event::Finished { errors: 0, .. })));
    }
}
