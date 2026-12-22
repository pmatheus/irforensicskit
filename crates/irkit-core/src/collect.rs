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
//!   report.html     the manifest as a page to read and print
//! ```
//!
//! With `CollectOptions::pack` the folder is then closed into
//! `<case>_<host>_<time>.zip` (see `pack`).

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};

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
    /// Something worth a line in the log that is neither a problem nor progress.
    Info { message: String },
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
    /// Earlier versions of the selected files, one entry per shadow copy.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shadow_copies: Vec<ShadowRecord>,
    pub cancelled: bool,
}

/// What one volume shadow copy added to the collection.
#[derive(Debug, Serialize)]
pub struct ShadowRecord {
    pub id: String,
    pub device: String,
    /// Volume it is a copy of, e.g. `C:`.
    pub volume: Option<String>,
    pub created_utc: Option<String>,
    /// Files of the selection found in this shadow copy.
    pub examined: usize,
    /// Versions not collected before, stored under `shadow/<name>/`.
    pub stored: usize,
    /// Same content as a copy already collected: listed, not stored again.
    pub identical: usize,
    pub errors: usize,
    pub bytes_stored: u64,
    /// `identical.csv`: path, size, modification time and SHA-256 of every
    /// file whose content was already collected.
    pub identical_list: Option<FileRecord>,
    pub error: Option<String>,
    pub files: Vec<FileRecord>,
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
    /// Close the folder into one archive when the collection ends.
    pub pack: Option<crate::pack::PackOptions>,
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
    let mut memory_hash: Option<std::thread::JoinHandle<Result<(u64, String)>>> = None;
    if sel.memory && !cancel.load(Ordering::Relaxed) {
        emit(Event::Phase { name: "memory".into() });
        match short_of(plan.memory_bytes).map_or_else(|| memory_phase(&out, opts, total, &mut emit), |free| {
            Err(anyhow::anyhow!("{}: memory image of {} not written", full_msg(free), crate::system::human_bytes(plan.memory_bytes)))
        }) {
            Ok((rec, image)) => {
                done += rec.size;
                memory_record = Some(rec);
                // Reading the image back to hash it takes as long as writing it:
                // it runs while the rest is collected and is joined at the end.
                memory_hash = Some(std::thread::spawn(move || hash_file(&image)));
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
        // The commands do not depend on each other: a few run at a time and
        // the results are recorded in catalog order.
        let jobs: Vec<(&crate::catalog::Artifact, &crate::commands::LiveCommand, PathBuf)> = cmd_arts
            .iter()
            .flat_map(|a| {
                let dir = PathBuf::from("live").join(a.id.replace(['/', '\\'], "_"));
                a.commands.iter().map(move |c| (*a, c, dir.clone()))
            })
            .collect();
        let mut results: Vec<Option<Result<Option<crate::commands::CommandResult>>>> =
            jobs.iter().map(|_| None).collect();
        let next = AtomicUsize::new(0);
        let halt = AtomicBool::new(false);
        let mut finished = 0usize;
        std::thread::scope(|sc| {
            let (tx, rx) = mpsc::channel();
            for _ in 0..worker_count().min(jobs.len()) {
                let tx = tx.clone();
                let (jobs, next, halt, out) = (&jobs, &next, &halt, &out);
                sc.spawn(move || loop {
                    if cancel.load(Ordering::Relaxed) || halt.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((_, c, dir)) = jobs.get(i) else { break };
                    if tx.send((i, crate::commands::run(c, &out.join(dir)))).is_err() {
                        break;
                    }
                });
            }
            drop(tx);
            for (i, r) in rx {
                finished += 1;
                results[i] = Some(r);
                let (a, c, _) = &jobs[i];
                emit(Event::Progress {
                    done_bytes: done,
                    total_bytes: total,
                    current: format!("live state {finished}/{}: {} {}", jobs.len(), a.id, c.name),
                });
                if !halt.load(Ordering::Relaxed) {
                    if let Some(free) = short_of(0) {
                        halt.store(true, Ordering::Relaxed);
                        errors += 1;
                        emit(Event::Error { message: format!("{}: remaining live commands skipped", full_msg(free)) });
                    }
                }
            }
        });
        for ((a, c, rel_dir), r) in jobs.iter().zip(results) {
            match r {
                None | Some(Ok(None)) => {}
                Some(Ok(Some(r))) => {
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
                Some(Err(e)) => {
                    errors += 1;
                    emit(Event::Error { message: format!("{}: {}: {e:#}", a.id, c.name) });
                }
            }
        }
    }

    // 3. files
    let mut slots: Vec<Option<FileRecord>> = plan.files.iter().map(|_| None).collect();
    let mut raw = crate::raw::RawReader::new();
    let mut skipped_full = 0usize;
    if !plan.files.is_empty() {
        emit(Event::Phase { name: "files".into() });
    }
    // Workers copy and hash; this thread keeps the records, the events and
    // the raw NTFS fallback, so the manifest lists files in plan order.
    let next = AtomicUsize::new(0);
    let in_flight = AtomicU64::new(0);
    let big = Mutex::new(());
    std::thread::scope(|sc| {
        let (tx, rx) = mpsc::channel::<Outcome>();
        for _ in 0..worker_count().min(plan.files.len()) {
            let tx = tx.clone();
            let (files, next, in_flight, big, out, short_of) = (&plan.files, &next, &in_flight, &big, &out, &short_of);
            sc.spawn(move || {
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(pf) = files.get(i) else { break };
                    let times = file_times(&pf.path);
                    let dst = out.join("files").join(crate::expand::relative_dest(&pf.path));
                    // count what the other workers are still writing
                    let need = pf.size.saturating_add(in_flight.load(Ordering::Relaxed));
                    let result = if let Some(free) = short_of(need) {
                        Copied::Full(free)
                    } else {
                        in_flight.fetch_add(pf.size, Ordering::Relaxed);
                        let one_at_a_time = (pf.size >= BIG_FILE).then(|| big.lock().unwrap_or_else(|e| e.into_inner()));
                        let r = copy_hashed_with(&pf.path, &dst, &mut buf);
                        drop(one_at_a_time);
                        in_flight.fetch_sub(pf.size, Ordering::Relaxed);
                        match r {
                            Ok((n, sha)) => Copied::Done(n, sha),
                            Err(e) => Copied::Failed(e),
                        }
                    };
                    if tx.send(Outcome { index: i, times, result }).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for o in rx {
            let pf = &plan.files[o.index];
            let rel = PathBuf::from("files").join(crate::expand::relative_dest(&pf.path));
            let dst = out.join(&rel);
            let mut rec = FileRecord { size: pf.size, ..FileRecord::new(&pf.artifact, pf.path.clone()) };
            [rec.modified_utc, rec.accessed_utc, rec.created_utc] = o.times;
            let result = match o.result {
                Copied::Full(free) => {
                    // Skip this file but keep going: smaller files after it may still fit.
                    errors += 1;
                    skipped_full += 1;
                    rec.error = Some(format!("not copied: {}", full_msg(free)));
                    slots[o.index] = Some(rec);
                    continue;
                }
                Copied::Done(size, sha) => Ok(((size, sha), None)),
                // Locked (registry hives in use, $MFT, $J, pagefile) or not listable
                // (NTFS metadata files): read the NTFS volume directly.
                Copied::Failed(e) if cfg!(windows) => match raw.copy(&pf.path, &dst) {
                    Ok(c) => Ok(((c.size, c.sha256), Some(c.sparse_prefix))),
                    Err(raw_err) => Err(anyhow::anyhow!("{e:#}; raw read: {raw_err:#}")),
                },
                Copied::Failed(e) => Err(e),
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
            slots[o.index] = Some(rec);
            emit(Event::Progress { done_bytes: done, total_bytes: total, current: pf.path.display().to_string() });
        }
    });
    let file_records: Vec<FileRecord> = slots.into_iter().flatten().collect();

    if skipped_full > 0 {
        emit(Event::Error {
            message: format!(
                "{skipped_full} files not copied: the destination ran low on space (see manifest errors)"
            ),
        });
    }

    // 3b. earlier versions of the selected files, from volume shadow copies
    let mut shadow_records = Vec::new();
    let wants_shadow = sel.artifacts.iter().any(|id| catalog.artifact(id).is_some_and(|a| a.shadow_copies));
    if wants_shadow && !cancel.load(Ordering::Relaxed) {
        emit(Event::Phase { name: "shadow".into() });
        let known: HashSet<String> = file_records.iter().filter_map(|r| r.sha256.clone()).collect();
        let pass = ShadowPass { catalog, sel, out: &out, cancel, short_of: &short_of, full_msg: &full_msg, total };
        let (records, failed) = pass.run(known, &mut done, &mut emit);
        errors += failed;
        shadow_records = records;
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

    if let (Some(handle), Some(rec)) = (memory_hash, memory_record.as_mut()) {
        if !handle.is_finished() {
            emit(Event::Progress { done_bytes: done, total_bytes: total, current: "hashing the memory image".into() });
        }
        match handle.join() {
            Ok(Ok((size, sha))) => {
                rec.size = size;
                rec.sha256 = Some(sha);
            }
            Ok(Err(e)) => {
                errors += 1;
                rec.error = Some(format!("image written but not hashed: {e:#}"));
                emit(Event::Error { message: format!("memory image could not be hashed: {e:#}") });
            }
            Err(_) => {
                errors += 1;
                rec.error = Some("image written but not hashed".into());
                emit(Event::Error { message: "memory image could not be hashed".into() });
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
        shadow_copies: shadow_records,
        cancelled,
    };
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    let (_, sha) = write_hashed(&out.join("manifest.json"), &bytes)?;
    std::fs::write(out.join("manifest.json.sha256"), format!("{sha}  manifest.json\n"))?;
    // The report is a view of the manifest: a failure to write it loses no evidence.
    let report = serde_json::from_slice(&bytes).map(|m| crate::report::render(&m, &sha));
    if let Err(e) = report.map_err(anyhow::Error::from).and_then(|html| Ok(std::fs::write(out.join("report.html"), html)?)) {
        emit(Event::Warning { message: format!("report.html not written: {e:#}") });
    }

    let stored = manifest.files.iter().filter(|f| f.stored.is_some()).count()
        + manifest.binaries.iter().map(|b| b.executables).sum::<usize>()
        + manifest.shadow_copies.iter().map(|c| c.stored).sum::<usize>()
        + manifest.live.len()
        + usize::from(manifest.memory.is_some());
    let Some(pack) = opts.pack.as_ref().filter(|_| !cancelled) else {
        emit(Event::Finished { output_dir: out.clone(), files: stored, errors, bytes: done, cancelled });
        return Ok(out);
    };

    // The folder is complete: its log ends here, with the collection's own
    // result, and is closed before the folder goes into the archive. What
    // packing reports reaches the caller only.
    emit(Event::Phase { name: "pack".into() });
    let line = serde_json::to_string(&Event::Finished { output_dir: out.clone(), files: stored, errors, bytes: done, cancelled });
    if let Ok(line) = line {
        let _ = writeln!(log, "{line}");
    }
    log.flush()?;
    drop(log);
    let mut relay = |e: &Event| {
        // `pack` announces its phase itself; it was already logged and sent.
        if !matches!(e, Event::Phase { .. }) {
            on_event(e);
        }
    };
    let (result, errors) = match crate::pack::pack(&out, pack, cancel, &mut relay) {
        Ok(packed) => (packed.archive, errors),
        Err(e) => {
            on_event(&Event::Error { message: format!("{e:#}") });
            (out, errors + 1)
        }
    };
    let cancelled = cancel.load(Ordering::Relaxed);
    on_event(&Event::Finished { output_dir: result.clone(), files: stored, errors, bytes: done, cancelled });
    Ok(result)
}

/// What happened to one file of a shadow copy.
enum Shadowed {
    /// Same content as a copy already collected (live, or a newer shadow copy).
    Identical(u64, String),
    Stored(u64, String),
    /// Could not be opened as a file (NTFS metadata): the raw reader gets a try.
    Unreadable,
    Failed(anyhow::Error),
    /// Not stored: the destination is nearly full (free bytes seen).
    Full(u64),
}

/// The selection, repeated on every volume shadow copy: each file is hashed
/// where it is, and stored only when that content was not collected before.
struct ShadowPass<'a> {
    catalog: &'a Catalog,
    sel: &'a Selection,
    out: &'a Path,
    cancel: &'a AtomicBool,
    short_of: &'a (dyn Fn(u64) -> Option<u64> + Sync),
    full_msg: &'a (dyn Fn(u64) -> String + Sync),
    total: u64,
}

impl ShadowPass<'_> {
    /// `known` holds the SHA-256 of what the live collection stored. Returns
    /// the records and the number of errors.
    fn run(&self, known: HashSet<String>, done: &mut u64, emit: &mut dyn FnMut(Event)) -> (Vec<ShadowRecord>, usize) {
        let copies = match crate::shadow::list() {
            Ok(c) => c,
            Err(e) => {
                emit(Event::Error { message: format!("shadow copies not collected: {e:#}") });
                return (Vec::new(), 1);
            }
        };
        if copies.is_empty() {
            emit(Event::Info { message: "no volume shadow copies on this system".into() });
            return (Vec::new(), 0);
        }
        let known = Mutex::new(known);
        let mut records = Vec::new();
        let mut errors = 0usize;
        for (n, copy) in copies.iter().enumerate() {
            if self.cancel.load(Ordering::Relaxed) {
                break;
            }
            let position = format!("shadow copy {}/{}", n + 1, copies.len());
            let (rec, full) = self.one(copy, &position, &known, done, emit);
            errors += rec.errors + usize::from(rec.error.is_some());
            records.push(rec);
            if full {
                let left = copies.len() - n - 1;
                if left > 0 {
                    errors += 1;
                    emit(Event::Error { message: format!("{left} older shadow copies not examined: the destination ran low on space") });
                }
                break;
            }
        }
        (records, errors)
    }

    /// One shadow copy. The second value is true when the destination filled up.
    fn one(
        &self,
        copy: &crate::shadow::ShadowCopy,
        position: &str,
        known: &Mutex<HashSet<String>>,
        done: &mut u64,
        emit: &mut dyn FnMut(Event),
    ) -> (ShadowRecord, bool) {
        let label = copy.label();
        let mut rec = ShadowRecord {
            id: copy.id.clone(),
            device: copy.device.clone(),
            volume: copy.drive.map(|d| format!("{d}:")),
            created_utc: copy.created_utc.clone(),
            examined: 0,
            stored: 0,
            identical: 0,
            errors: 0,
            bytes_stored: 0,
            identical_list: None,
            error: None,
            files: Vec::new(),
        };
        let Some(drive) = copy.drive else {
            emit(Event::Info { message: format!("{label}: the volume it was taken of has no drive letter, not examined") });
            return (rec, false);
        };
        let mount = match crate::shadow::Mount::new(copy) {
            Ok(m) => m,
            Err(e) => {
                rec.error = Some(format!("{e:#}"));
                emit(Event::Error { message: format!("{label}: {e:#}") });
                return (rec, false);
            }
        };
        let when = copy.created_utc.as_deref().unwrap_or("creation time unknown");
        emit(Event::Progress {
            done_bytes: *done,
            total_bytes: self.total.max(*done),
            current: format!("{position} ({when}): listing the selected files"),
        });

        // An output folder of an earlier run kept inside the shadow copy is not evidence.
        let exclude = self
            .out
            .parent()
            .and_then(|d| d.canonicalize().ok())
            .and_then(|d| crate::expand::rebase_drive(&crate::simplify_path(&d).to_string_lossy(), drive, mount.letter))
            .map(PathBuf::from);
        let mut listed: HashSet<String> = HashSet::new();
        let mut wanted: Vec<(&str, PathBuf)> = Vec::new();
        'sources: for id in &self.sel.artifacts {
            let Some(a) = self.catalog.artifact(id) else { continue };
            for src in &a.sources {
                if self.cancel.load(Ordering::Relaxed) {
                    break 'sources;
                }
                for p in crate::expand::expand_source_on(src, exclude.as_deref(), drive, mount.letter) {
                    if listed.insert(crate::plan::dedupe_key(&p)) {
                        wanted.push((a.id.as_str(), p));
                    }
                }
            }
        }
        drop(listed);

        let base = PathBuf::from("shadow").join(&label);
        let stored_at = |mounted: &Path| base.join(crate::expand::relative_dest(&copy.original_path(mounted)));
        // A reader of its own: the letter names another volume on the next copy.
        // Declared after `mount`, so its volume handle is closed before the
        // letter that names the volume is released.
        let mut raw = crate::raw::RawReader::new();
        let mut identical_rows: Vec<String> = Vec::new();
        let mut full: Option<u64> = None;
        let mut not_stored = 0usize;
        let next = AtomicUsize::new(0);
        let in_flight = AtomicU64::new(0);
        let big = Mutex::new(());
        std::thread::scope(|sc| {
            let (tx, rx) = mpsc::channel::<(usize, [Option<String>; 3], Shadowed)>();
            for _ in 0..worker_count().min(wanted.len()) {
                let tx = tx.clone();
                let (wanted, next, in_flight, big, stored_at) = (&wanted, &next, &in_flight, &big, &stored_at);
                sc.spawn(move || {
                    let mut buf = vec![0u8; 1 << 20];
                    loop {
                        if self.cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((_, path)) = wanted.get(i) else { break };
                        let times = file_times(path);
                        let dst = self.out.join(stored_at(path));
                        let result = self.file(path, &dst, known, in_flight, big, &mut buf);
                        if tx.send((i, times, result)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            for (i, times, result) in rx {
                let (artifact, path) = &wanted[i];
                let rel = stored_at(path);
                let dst = self.out.join(&rel);
                let mut identical = |size: u64, sha: &str, rec: &mut ShadowRecord| {
                    rec.identical += 1;
                    identical_rows.push(format!(
                        "\"{}\",{size},{},{sha}",
                        copy.original_path(path).to_string_lossy().replace('"', "\"\""),
                        times[0].as_deref().unwrap_or("")
                    ));
                };
                let mut stored: Option<(u64, String, Option<u64>)> = None;
                match result {
                    Shadowed::Identical(size, sha) => identical(size, &sha, &mut rec),
                    Shadowed::Stored(size, sha) => stored = Some((size, sha, None)),
                    Shadowed::Full(free) => {
                        full = Some(free);
                        not_stored += 1;
                    }
                    Shadowed::Failed(e) => {
                        rec.errors += 1;
                        emit(Event::Warning { message: format!("{}: {e:#}", copy.source_path(path).display()) });
                    }
                    // `$MFT`, `$UsnJrnl:$J` and the like: read from the volume itself.
                    Shadowed::Unreadable => match raw.size(path) {
                        // Not in this shadow copy: nothing to examine.
                        Err(_) => continue,
                        Ok(size) => {
                            if let Some(free) = (self.short_of)(size) {
                                full = Some(free);
                                not_stored += 1;
                            } else {
                                match raw.copy(path, &dst) {
                                    Ok(c) => {
                                        let fresh = known.lock().unwrap_or_else(|e| e.into_inner()).insert(c.sha256.clone());
                                        if fresh {
                                            stored = Some((c.size, c.sha256, Some(c.sparse_prefix)));
                                        } else {
                                            let _ = std::fs::remove_file(&dst);
                                            identical(c.size, &c.sha256, &mut rec);
                                        }
                                    }
                                    Err(e) => {
                                        let _ = std::fs::remove_file(&dst);
                                        rec.errors += 1;
                                        emit(Event::Warning { message: format!("{}: raw read: {e:#}", copy.source_path(path).display()) });
                                    }
                                }
                            }
                        }
                    },
                }
                rec.examined += 1;
                if let Some((size, sha, sparse)) = stored {
                    let mut f = FileRecord { stored: Some(rel), size, sha256: Some(sha), ..FileRecord::new(artifact, copy.source_path(path)) };
                    [f.modified_utc, f.accessed_utc, f.created_utc] = times;
                    if let Some(sp) = sparse {
                        f.method = Some("raw");
                        f.sparse_prefix_bytes = (sp > 0).then_some(sp);
                    }
                    rec.stored += 1;
                    rec.bytes_stored += size;
                    *done += size;
                    rec.files.push(f);
                }
                emit(Event::Progress {
                    done_bytes: *done,
                    total_bytes: self.total.max(*done),
                    current: format!(
                        "{position} ({when}): {} of {} compared, {} earlier versions stored",
                        rec.examined,
                        wanted.len(),
                        rec.stored
                    ),
                });
            }
        });
        rec.files.sort_by(|a, b| a.source.cmp(&b.source));
        if !identical_rows.is_empty() {
            identical_rows.sort();
            let rel = base.join("identical.csv");
            let text = format!("path,size,modified_utc,sha256\n{}\n", identical_rows.join("\n"));
            match write_hashed(&self.out.join(&rel), text.as_bytes()) {
                Ok((size, sha)) => {
                    *done += size;
                    rec.identical_list = Some(FileRecord {
                        stored: Some(rel),
                        size,
                        sha256: Some(sha),
                        ..FileRecord::new("shadow", PathBuf::from("list:identical"))
                    });
                }
                Err(e) => {
                    rec.errors += 1;
                    emit(Event::Warning { message: format!("{label}: identical.csv: {e:#}") });
                }
            }
        }
        if let Some(free) = full {
            rec.errors += 1;
            rec.error = Some(format!("{not_stored} earlier versions not stored: {}", (self.full_msg)(free)));
            emit(Event::Error { message: format!("{label}: {not_stored} earlier versions not stored: {}", (self.full_msg)(free)) });
        }
        emit(Event::Info {
            message: format!(
                "{label} ({}, {when}): {} files compared, {} earlier versions stored ({}), {} identical",
                rec.volume.as_deref().unwrap_or("?"),
                rec.examined,
                rec.stored,
                crate::system::human_bytes(rec.bytes_stored),
                rec.identical
            ),
        });
        (rec, full.is_some())
    }

    /// Worker side: hash the file where it is; store it when the content is new.
    fn file(&self, path: &Path, dst: &Path, known: &Mutex<HashSet<String>>, in_flight: &AtomicU64, big: &Mutex<()>, buf: &mut [u8]) -> Shadowed {
        let Ok((size, sha)) = hash_file_with(path, buf) else { return Shadowed::Unreadable };
        if known.lock().unwrap_or_else(|e| e.into_inner()).contains(&sha) {
            return Shadowed::Identical(size, sha);
        }
        if let Some(free) = (self.short_of)(size.saturating_add(in_flight.load(Ordering::Relaxed))) {
            return Shadowed::Full(free);
        }
        // Claimed before the copy, so two workers never store the same new content.
        if !known.lock().unwrap_or_else(|e| e.into_inner()).insert(sha.clone()) {
            return Shadowed::Identical(size, sha);
        }
        in_flight.fetch_add(size, Ordering::Relaxed);
        let one_at_a_time = (size >= BIG_FILE).then(|| big.lock().unwrap_or_else(|e| e.into_inner()));
        let copied = copy_hashed_with(path, dst, buf);
        drop(one_at_a_time);
        in_flight.fetch_sub(size, Ordering::Relaxed);
        match copied {
            Ok((n, stored_sha)) => Shadowed::Stored(n, stored_sha),
            Err(e) => {
                known.lock().unwrap_or_else(|e| e.into_inner()).remove(&sha);
                let _ = std::fs::remove_file(dst);
                Shadowed::Failed(e)
            }
        }
    }
}

/// Acquire the image. The record comes back without its SHA-256: the caller
/// hashes the image (second value) while it collects the rest.
fn memory_phase(
    out: &Path,
    opts: &CollectOptions,
    total: u64,
    emit: &mut impl FnMut(Event),
) -> Result<(FileRecord, PathBuf)> {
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

    let size = std::fs::metadata(&image).map(|m| m.len()).unwrap_or(0);
    let rec = FileRecord { stored: Some(rel), size, ..FileRecord::new("memory", PathBuf::from("physical-memory")) };
    Ok((rec, image))
}

/// Threads used for live commands and for copying small files: enough to
/// keep the destination busy without starving the machine being examined.
/// `IRKIT_WORKERS=1` makes it strictly one at a time (a fragile host, or to
/// compare timings).
fn worker_count() -> usize {
    if let Some(n) = std::env::var("IRKIT_WORKERS").ok().and_then(|v| v.parse::<usize>().ok()) {
        return n.clamp(1, 16);
    }
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4)
}

/// Files this large are copied one at a time: parallel streams of big files
/// make a spinning source disk seek back and forth.
const BIG_FILE: u64 = 64 * 1024 * 1024;

/// What a copy worker did with one planned file.
enum Copied {
    Done(u64, String),
    Failed(anyhow::Error),
    /// Not attempted: the destination is nearly full (free bytes seen).
    Full(u64),
}

struct Outcome {
    index: usize,
    /// modified, accessed, created
    times: [Option<String>; 3],
    result: Copied,
}

fn file_times(path: &Path) -> [Option<String>; 3] {
    match std::fs::metadata(path) {
        Ok(m) => [
            m.modified().ok().map(crate::system_time_utc),
            m.accessed().ok().map(crate::system_time_utc),
            m.created().ok().map(crate::system_time_utc),
        ],
        Err(_) => [None, None, None],
    }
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
    copy_hashed_with(src, dst, &mut vec![0u8; 1 << 20])
}

/// [`copy_hashed`] with a buffer the caller keeps between files.
pub fn copy_hashed_with(src: &Path, dst: &Path, buf: &mut [u8]) -> Result<(u64, String)> {
    let mut input = File::open(src).with_context(|| format!("opening {}", src.display()))?;
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p)?;
    }
    // The buffer is already 1 MiB: write straight through, no second copy.
    let mut output = File::create(dst).with_context(|| format!("creating {}", dst.display()))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let n = input.read(buf)?;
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
    hash_file_with(p, &mut vec![0u8; 1 << 20])
}

/// [`hash_file`] with a buffer the caller keeps between files.
pub fn hash_file_with(p: &Path, buf: &mut [u8]) -> Result<(u64, String)> {
    let mut f = File::open(p)?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let n = f.read(buf)?;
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
            pack: None,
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

    #[test]
    fn parallel_copy_keeps_plan_order_and_hashes() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        for i in 0..300 {
            std::fs::write(src.path().join(format!("f{i:03}.log")), format!("content {i}").repeat(i + 1)).unwrap();
        }
        let yaml = format!(
            "artifacts:\n  - id: t\n    name: T\n    category: C\n    os: [windows, linux, macos]\n    description: d\n    sources: [{{ path: '{}', mask: '*.log' }}]\n",
            src.path().display()
        );
        let mut cat = Catalog::default();
        cat.merge_yaml(&yaml).unwrap();
        let sel = cat.resolve(Os::current(), None, &["t".into()]).unwrap();
        let plan = crate::plan::build(&cat, &sel, dst.path(), None);
        assert_eq!(plan.files.len(), 300);
        let opts = CollectOptions {
            dest: dst.path().to_path_buf(),
            case: "P".into(),
            examiner: None,
            tools_dir: PathBuf::from("/nonexistent"),
            pack: None,
        };
        let out = run(&cat, &sel, &plan, &opts, &AtomicBool::new(false), |_| {}).unwrap();
        let m: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).unwrap();
        let files = m["files"].as_array().unwrap();
        assert_eq!(files.len(), 300);
        for (rec, planned) in files.iter().zip(&plan.files) {
            // same order as the plan, and the stored copy matches the recorded hash
            assert_eq!(rec["source"].as_str().unwrap(), planned.path.to_str().unwrap());
            let stored = out.join(rec["stored"].as_str().unwrap());
            let (size, sha) = hash_file(&stored).unwrap();
            assert_eq!(size, planned.size);
            assert_eq!(sha, rec["sha256"].as_str().unwrap());
            assert_eq!(sha, hash_file(&planned.path).unwrap().1);
        }
    }
    #[test]
    fn a_collection_gets_a_report_and_can_end_as_an_encrypted_archive() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("a.log"), b"hello").unwrap();
        let yaml = format!(
            "artifacts:\n  - id: t\n    name: T\n    category: C\n    os: [windows, linux, macos]\n    description: d\n    sources: [{{ path: '{}', mask: '*.log' }}]\n",
            src.path().display()
        );
        let mut cat = Catalog::default();
        cat.merge_yaml(&yaml).unwrap();
        let sel = cat.resolve(Os::current(), None, &["t".into()]).unwrap();
        let plan = crate::plan::build(&cat, &sel, dst.path(), None);
        let mut opts = CollectOptions {
            dest: dst.path().to_path_buf(),
            case: "REPORT".into(),
            examiner: Some("ana".into()),
            tools_dir: PathBuf::from("/nonexistent"),
            pack: None,
        };
        let out = run(&cat, &sel, &plan, &opts, &AtomicBool::new(false), |_| {}).unwrap();
        let html = std::fs::read_to_string(out.join("report.html")).unwrap();
        assert!(html.contains("Collection report: REPORT") && html.contains("Finished with no failures"));
        let v = crate::verify::verify(&mut crate::verify::Store::open(&out, None).unwrap(), &out, |_, _, _| {}).unwrap();
        assert!(v.passed() && v.unlisted.is_empty(), "{v:?}");
        std::fs::remove_dir_all(&out).unwrap();

        opts.pack = Some(crate::pack::PackOptions { password: Some("pw-for-the-test".into()), keep_folder: false });
        let mut events = Vec::new();
        let archive = run(&cat, &sel, &plan, &opts, &AtomicBool::new(false), |e| events.push(e.clone())).unwrap();
        assert_eq!(archive.extension().and_then(|e| e.to_str()), Some("zip"));
        assert!(!archive.with_extension("").exists(), "the folder must be gone");
        assert!(matches!(events.last(), Some(Event::Finished { errors: 0, output_dir, .. }) if *output_dir == archive));
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Finished { .. })).count(), 1);
        let mut store = crate::verify::Store::open(&archive, Some("pw-for-the-test")).unwrap();
        let v = crate::verify::verify(&mut store, &archive, |_, _, _| {}).unwrap();
        assert!(v.passed() && v.unlisted.is_empty(), "{v:?}");
        // the log inside the archive ends with the collection's own result
        let mut log = Vec::new();
        store.read("events.ndjson", &mut |b| log.extend_from_slice(b)).unwrap().unwrap();
        assert!(String::from_utf8(log).unwrap().trim_end().lines().last().unwrap().contains("\"event\":\"finished\""));
    }

}
