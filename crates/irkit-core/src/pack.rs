//! Close a finished collection into one zip archive, optionally encrypted.
//!
//! The archive is `<collection folder>.zip` beside the folder, with every
//! file under `<collection folder>/`. With a password each file is encrypted
//! with AES-256 (the WinZip AE-2 format, which 7-Zip and most forensic tools
//! open); file names stay readable, the contents do not.
//!
//! The folder is only removed after the archive was read back and every file
//! in it matched the manifest. When the archive is encrypted, the files of
//! the folder are overwritten before they are deleted, so the plain copies
//! are not left in the free space of the destination. On flash media that
//! overwrite is best effort: the controller may keep old blocks.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use zip::write::SimpleFileOptions;

use crate::collect::Event;
use crate::system::{free_space, human_bytes};
use crate::verify::{self, Store};

#[derive(Debug, Clone, Default)]
pub struct PackOptions {
    /// Encrypt with AES-256 when set.
    pub password: Option<String>,
    /// Leave the folder in place beside the archive.
    pub keep_folder: bool,
}

/// What `pack` produced.
#[derive(Debug, Clone)]
pub struct Packed {
    pub archive: PathBuf,
    pub files: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub encrypted: bool,
    pub folder_removed: bool,
}

/// Free space kept at the destination while packing.
const HEADROOM: u64 = 64 << 20;

/// Pack `dir` (a collection folder) into `<dir>.zip`.
pub fn pack(dir: &Path, opts: &PackOptions, cancel: &AtomicBool, on_event: &mut dyn FnMut(&Event)) -> Result<Packed> {
    if !dir.join("manifest.json").is_file() {
        bail!("{} has no manifest.json: not a collection folder", dir.display());
    }
    if opts.password.as_deref().is_some_and(str::is_empty) {
        bail!("the password is empty");
    }
    let name = dir.file_name().context("the collection folder has no name")?.to_string_lossy().into_owned();
    let parent = dir.parent().unwrap_or(Path::new("."));
    let archive = parent.join(format!("{name}.zip"));
    let part = parent.join(format!("{name}.zip.part"));
    if archive.exists() {
        bail!("{} already exists", archive.display());
    }

    // Anything that cannot be listed stops the packing: a folder must never
    // be replaced by an archive that silently lacks part of it.
    let mut files: Vec<(PathBuf, String, u64)> = Vec::new();
    for entry in walkdir::WalkDir::new(dir).sort_by_file_name() {
        let e = entry.context("listing the collection folder (it is untouched)")?;
        if !e.file_type().is_file() {
            continue;
        }
        let rel = e.path().strip_prefix(dir)?.to_string_lossy().replace('\\', "/");
        let size = e.metadata().with_context(|| format!("reading {}", e.path().display()))?.len();
        files.push((e.path().to_path_buf(), rel, size));
    }
    // The manifest first: a reader finds what the archive is without listing it all.
    files.sort_by_key(|(_, rel, _)| !verify::OWN_FILES.contains(&rel.as_str()));
    let total: u64 = files.iter().map(|f| f.2).sum();

    // Worst case the data does not compress at all.
    if let Some(free) = free_space(parent) {
        if free < total.saturating_add(HEADROOM) {
            bail!(
                "not packed: the archive may need {} and the destination has {} free (the folder is untouched)",
                human_bytes(total),
                human_bytes(free)
            );
        }
    }

    on_event(&Event::Phase { name: "pack".into() });
    let written = write_archive(&part, &name, &files, total, opts.password.as_deref(), cancel, on_event);
    let bytes_out = match written {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };

    // Read it back before anything is deleted.
    let checked = (|| -> Result<verify::Verification> {
        let mut store = Store::open(&part, opts.password.as_deref())?;
        verify::verify(&mut store, &part, |done, all, path| {
            on_event(&Event::Progress {
                done_bytes: done,
                total_bytes: all,
                current: if path.is_empty() { "archive checked".into() } else { format!("checking the archive: {path}") },
            });
        })
    })();
    let v = match checked {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e.context("the archive could not be read back (the folder is untouched)"));
        }
    };
    if !v.missing.is_empty() || !v.changed.is_empty() || !v.unreadable.is_empty() {
        let _ = std::fs::remove_file(&part);
        let first: Vec<&str> = v
            .missing
            .iter()
            .map(String::as_str)
            .chain(v.changed.iter().map(|c| c.path.as_str()))
            .chain(v.unreadable.iter().map(|(p, _)| p.as_str()))
            .take(3)
            .collect();
        bail!(
            "the archive does not match the manifest ({} missing, {} different, {} unreadable; first: {}): the folder is untouched",
            v.missing.len(),
            v.changed.len(),
            v.unreadable.len(),
            first.join(", ")
        );
    }
    std::fs::rename(&part, &archive).with_context(|| format!("renaming to {}", archive.display()))?;

    let encrypted = opts.password.is_some();
    let mut folder_removed = false;
    if !opts.keep_folder {
        if encrypted {
            let mut done = 0u64;
            for (path, rel, size) in &files {
                on_event(&Event::Progress { done_bytes: done, total_bytes: total, current: format!("overwriting the plain copy: {rel}") });
                if let Err(e) = overwrite(path, *size) {
                    on_event(&Event::Warning { message: format!("{rel} not overwritten before deletion: {e:#}") });
                }
                done += size;
            }
            // The zeros must reach the disk before the files are deleted, or
            // the system may drop them with the files. One flush for all of
            // them: flushing file by file costs a disk round trip each.
            on_event(&Event::Progress { done_bytes: total, total_bytes: total, current: "writing the overwrite to disk".into() });
            flush_to_disk(&files);
        }
        match std::fs::remove_dir_all(dir) {
            Ok(()) => folder_removed = true,
            Err(e) => on_event(&Event::Warning {
                message: format!("the archive is complete but {} could not be removed: {e}", dir.display()),
            }),
        }
    }

    on_event(&Event::Info {
        message: format!(
            "packed {} files, {} -> {} ({}), every file checked against the manifest: {}",
            files.len(),
            human_bytes(total),
            human_bytes(bytes_out),
            if encrypted { "AES-256" } else { "not encrypted" },
            archive.display()
        ),
    });
    Ok(Packed { archive, files: files.len(), bytes_in: total, bytes_out, encrypted, folder_removed })
}

fn write_archive(
    part: &Path,
    folder: &str,
    files: &[(PathBuf, String, u64)],
    total: u64,
    password: Option<&str>,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(&Event),
) -> Result<u64> {
    let out = File::create(part).with_context(|| format!("creating {}", part.display()))?;
    let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, out));
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    for (path, rel, size) in files {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled while packing (the folder is untouched)");
        }
        on_event(&Event::Progress { done_bytes: done, total_bytes: total, current: format!("packing {rel}") });
        let mut options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            // Fast: memory images and event logs shrink a lot at any level.
            .compression_level(Some(1))
            .large_file(*size >= 0xF000_0000)
            .unix_permissions(0o600);
        if let Some(t) = modified(path) {
            options = options.last_modified_time(t);
        }
        let entry = format!("{folder}/{rel}");
        match password {
            Some(pw) => zip.start_file(&entry, options.with_aes_encryption(zip::AesMode::Aes256, pw))?,
            None => zip.start_file(&entry, options)?,
        }
        let mut src = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            zip.write_all(&buf[..n])?;
            done += n as u64;
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled while packing (the folder is untouched)");
            }
        }
    }
    let mut w = zip.finish().context("finishing the archive")?;
    w.flush()?;
    let file = w.into_inner().map_err(|e| anyhow::anyhow!("writing the archive: {}", e.error()))?;
    file.sync_all()?;
    Ok(file.metadata()?.len())
}

fn modified(path: &Path) -> Option<zip::DateTime> {
    use chrono::{Datelike, Timelike};
    let t = chrono::DateTime::<chrono::Utc>::from(std::fs::metadata(path).ok()?.modified().ok()?);
    zip::DateTime::from_date_and_time(
        u16::try_from(t.year()).ok()?,
        t.month() as u8,
        t.day() as u8,
        t.hour() as u8,
        t.minute() as u8,
        t.second().min(58) as u8,
    )
    .ok()
}

/// Replace the contents of a file with zeros, in place.
fn overwrite(path: &Path, size: u64) -> Result<()> {
    let mut f = std::fs::OpenOptions::new().write(true).open(path)?;
    let zeros = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(zeros.len() as u64) as usize;
        f.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    Ok(())
}

fn flush_to_disk(files: &[(PathBuf, String, u64)]) {
    // Linux waits in sync() until everything is written.
    #[cfg(target_os = "linux")]
    {
        let _ = files;
        unsafe { libc::sync() };
    }
    // Elsewhere sync() may return early (macOS) or does not exist (Windows).
    #[cfg(not(target_os = "linux"))]
    for (path, _, _) in files {
        // Windows only flushes a handle that was opened for writing.
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
            let _ = f.sync_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn collection(root: &Path) -> PathBuf {
        let dir = root.join("CASE_host_20260101T000000Z");
        std::fs::create_dir_all(dir.join("files/etc")).unwrap();
        let body = b"secret evidence ".repeat(4096);
        std::fs::write(dir.join("files/etc/hosts"), &body).unwrap();
        let manifest = serde_json::json!({
            "files": [{ "stored": "files/etc/hosts", "size": body.len(), "sha256": hex::encode(Sha256::digest(&body)) }]
        });
        let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
        std::fs::write(dir.join("manifest.json"), &bytes).unwrap();
        std::fs::write(dir.join("manifest.json.sha256"), format!("{}  manifest.json\n", hex::encode(Sha256::digest(&bytes))))
            .unwrap();
        dir
    }

    #[test]
    fn an_encrypted_archive_replaces_the_folder_and_verifies_with_the_password() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = collection(tmp.path());
        let opts = PackOptions { password: Some("correct horse".into()), keep_folder: false };
        let packed = pack(&dir, &opts, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(packed.encrypted && packed.folder_removed && !dir.exists());
        assert_eq!(packed.files, 3);
        assert!(packed.bytes_out < packed.bytes_in, "the repeated text must compress");

        // the contents are not readable in the archive
        let raw = std::fs::read(&packed.archive).unwrap();
        assert!(!raw.windows(15).any(|w| w == b"secret evidence"));

        let v = verify::verify(&mut Store::open(&packed.archive, Some("correct horse")).unwrap(), &packed.archive, |_, _, _| {})
            .unwrap();
        assert!(v.passed() && v.archive, "{v:?}");
        assert_eq!((v.listed, v.ok), (1, 1));

        let wrong = Store::open(&packed.archive, Some("wrong")).err().expect("a wrong password must be refused");
        assert!(format!("{wrong:#}").contains("wrong password"), "{wrong:#}");
        let none = Store::open(&packed.archive, None).err().expect("no password must be refused");
        assert!(format!("{none:#}").contains("password is needed"), "{none:#}");
    }

    #[test]
    fn a_plain_archive_needs_no_password_and_can_keep_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = collection(tmp.path());
        let opts = PackOptions { password: None, keep_folder: true };
        let packed = pack(&dir, &opts, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(!packed.encrypted && !packed.folder_removed && dir.exists());
        // a password offered for an archive that is not encrypted is ignored
        for pw in [None, Some("unused")] {
            let v = verify::verify(&mut Store::open(&packed.archive, pw).unwrap(), &packed.archive, |_, _, _| {}).unwrap();
            assert!(v.passed(), "{v:?}");
        }
        assert!(pack(&dir, &opts, &AtomicBool::new(false), &mut |_| {}).is_err(), "must not overwrite an archive");
    }
}
