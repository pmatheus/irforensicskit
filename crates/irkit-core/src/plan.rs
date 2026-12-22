//! Dry run: what would be collected, how big it is, and whether it fits.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::catalog::{Catalog, Selection};
use crate::system::{self, DestInfo, FAT_MAX_FILE};

#[derive(Debug, Clone, Serialize)]
pub struct PlannedFile {
    pub artifact: String,
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArtifactEstimate {
    pub id: String,
    pub name: String,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub artifacts: Vec<ArtifactEstimate>,
    pub memory: bool,
    /// Physical RAM size; the raw image is about this big.
    pub memory_bytes: u64,
    pub file_bytes: u64,
    pub total_bytes: u64,
    pub destination: DestInfo,
    /// `None` when the free space of the destination is unknown.
    pub fits: Option<bool>,
    pub warnings: Vec<String>,
    #[serde(skip)]
    pub files: Vec<PlannedFile>,
}

/// Free space kept in reserve for the manifest, logs and filesystem overhead.
const HEADROOM: u64 = 64 * 1024 * 1024;
/// Reserve when writing to the system volume: a full system disk can hang the
/// host being examined.
const SYSTEM_RESERVE: u64 = 2 * 1024 * 1024 * 1024;

/// Free space a collection must leave untouched on `dest`.
pub fn reserve_bytes(dest: &system::DestInfo) -> u64 {
    if dest.on_system_volume { SYSTEM_RESERVE } else { HEADROOM }
}

/// Time allowed for walking folders to estimate an executable copy.
const SCAN_ESTIMATE_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

pub fn build(catalog: &Catalog, sel: &Selection, dest: &Path, exclude: Option<&Path>) -> Plan {
    let destination = system::dest_info(dest);
    // Never collect our own output: the destination is always excluded from walks.
    let dest_abs = dest.canonicalize().map(|p| crate::simplify_path(&p)).unwrap_or_else(|_| std::env::current_dir().map(|c| c.join(dest)).unwrap_or_else(|_| dest.to_path_buf()));
    let exclude = Some(exclude.unwrap_or(&dest_abs));
    let mut warnings = Vec::new();
    // Same file reached by two artifacts (e.g. a curated entry and a KAPE target)
    // is collected once; the key ignores separator style and, on Windows/macOS, case.
    let mut seen: HashSet<String> = HashSet::new();
    let mut files = Vec::new();
    let mut estimates = Vec::new();
    let mut raw = crate::raw::RawReader::new();

    for id in &sel.artifacts {
        let Some(a) = catalog.artifact(id) else { continue };
        let mut est = ArtifactEstimate { id: a.id.clone(), name: a.name.clone(), files: 0, bytes: 0 };
        for src in &a.sources {
            for path in crate::expand::expand_source(src, exclude) {
                if seen.contains(&dedupe_key(&path)) {
                    continue;
                }
                let size = match std::fs::metadata(&path) {
                    Ok(m) => m.len(),
                    // Locked or NTFS metadata file: ask the volume directly.
                    // A file the volume does not have (e.g. `$Tops:$T`) is dropped.
                    Err(_) => match raw.size(&path) {
                        Ok(n) => n,
                        Err(e) if cfg!(windows) && is_missing(&e) => continue,
                        Err(_) => 0,
                    },
                };
                seen.insert(dedupe_key(&path));
                est.files += 1;
                est.bytes += size;
                if destination.fat && size > FAT_MAX_FILE {
                    warnings.push(format!(
                        "{} is {} and cannot be written to a FAT destination",
                        path.display(),
                        system::human_bytes(size)
                    ));
                }
                files.push(PlannedFile { artifact: a.id.clone(), path, size });
            }
        }
        if a.shadow_copies {
            warnings.push(
                "shadow copies are not in the size estimate: each earlier version that differs from what was already collected is stored"
                    .to_string(),
            );
        }
        for c in &a.commands {
            // Output is small; the program may not exist here.
            if c.run.first().and_then(|p| crate::commands::resolve_program(p)).is_some() {
                est.files += 1;
                est.bytes += 256 * 1024;
            }
        }
        if let Some(scan) = &a.scan {
            if scan.copy {
                // Walk with a time budget: the estimate is a guide, not a promise.
                let deadline = std::time::Instant::now() + SCAN_ESTIMATE_BUDGET;
                let (cands, partial) = crate::binaries::candidates_until(scan, exclude, Some(deadline), None, &mut |_, _| {});
                let max = scan.max_size_mb.saturating_mul(1024 * 1024);
                for (p, size) in cands {
                    if size <= max && crate::binaries::likely_executable(&p, &scan.kinds) {
                        est.files += 1;
                        est.bytes += size;
                    }
                }
                if partial {
                    warnings.push(format!(
                        "{}: size estimate stopped after {} s ({} so far); the copy may be larger",
                        a.id,
                        SCAN_ESTIMATE_BUDGET.as_secs(),
                        system::human_bytes(est.bytes)
                    ));
                }
            } else {
                // Hash-only inventory: a CSV and a JSONL of a few MB.
                est.bytes += 8 * 1024 * 1024;
            }
        }
        estimates.push(est);
    }

    for id in &sel.skipped_other_os {
        warnings.push(format!("artifact `{id}` does not apply to this operating system and was skipped"));
    }

    let memory_possible = crate::Os::current() != crate::Os::Macos;
    if sel.memory && !memory_possible {
        warnings.push("physical memory cannot be captured on macOS; the memory step is skipped".into());
    }
    let memory_bytes = if sel.memory && memory_possible { system::host_info().total_memory_bytes } else { 0 };
    if sel.memory && destination.fat && memory_bytes > FAT_MAX_FILE {
        warnings.push(format!(
            "memory image (~{}) exceeds the 4 GiB FAT file limit: use an exFAT or NTFS destination",
            system::human_bytes(memory_bytes)
        ));
    }
    if destination.file_system.is_none() && destination.free_bytes.is_none() {
        warnings.push(
            "cannot identify the destination volume or its free space (CD/DVD, network path or no access): make sure it is writable".into(),
        );
    }
    if destination.on_system_volume {
        warnings.push(
            "destination is on the system volume: writing there can overwrite deleted-file evidence".into(),
        );
    }
    if !system::is_elevated() {
        warnings.push(
            match crate::Os::current() {
                crate::Os::Windows => "not running as administrator: locked files and memory will fail",
                crate::Os::Linux => "not running as root: protected files and memory will fail",
                crate::Os::Macos => "not running as root: protected files will fail",
            }
            .into(),
        );
    }
    if !system::full_disk_access() {
        warnings.push(
            "no Full Disk Access: macOS privacy protection blocks some files even for root (System Settings > Privacy & Security > Full Disk Access: add the terminal it is started from, or irkit when it is opened from Finder)".into(),
        );
    }

    let file_bytes: u64 = estimates.iter().map(|e| e.bytes).sum();
    let total_bytes = file_bytes + memory_bytes;
    let reserve = reserve_bytes(&destination);
    let fits = destination.free_bytes.map(|free| total_bytes + reserve <= free);
    if fits == Some(false) {
        warnings.push(format!(
            "not enough space: needs ~{} (including {} kept free), destination has {}",
            system::human_bytes(total_bytes + reserve),
            system::human_bytes(reserve),
            system::human_bytes(destination.free_bytes.unwrap_or(0))
        ));
    }

    Plan {
        artifacts: estimates,
        memory: sel.memory,
        memory_bytes,
        file_bytes,
        total_bytes,
        destination,
        fits,
        warnings,
        files,
    }
}

pub(crate) fn is_missing(e: &anyhow::Error) -> bool {
    let m = format!("{e:#}");
    m.contains("not found") || m.contains("no data stream")
}

pub(crate) fn dedupe_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if cfg!(any(windows, target_os = "macos")) {
        s.to_lowercase()
    } else {
        s
    }
}

#[cfg(test)]
mod dedupe_tests {
    #[test]
    fn same_file_different_spelling() {
        let a = super::dedupe_key(std::path::Path::new("C:/Windows/System32/config\\SYSTEM"));
        let b = super::dedupe_key(std::path::Path::new("C:/Windows/System32/config/SYSTEM"));
        assert_eq!(a, b);
    }
}
