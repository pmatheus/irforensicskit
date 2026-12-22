//! Check a finished collection against its manifest.
//!
//! A collection is a folder, or the single archive `irkit pack` makes of it.
//! Every file the manifest lists is read again and its size and SHA-256 are
//! compared with what was recorded when it was collected; `manifest.json`
//! itself is compared with `manifest.json.sha256`. Nothing is written.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Files irkit writes about the collection, not part of what the manifest lists.
pub const OWN_FILES: [&str; 4] = ["manifest.json", "manifest.json.sha256", "events.ndjson", "report.html"];

/// Where the files of a collection are read from.
pub struct Store {
    kind: Kind,
    /// Lower-case name -> name as stored, built the first time a listed file
    /// is not found under the exact name the manifest gives.
    ///
    /// Windows names are not case-sensitive: two sources can spell a folder
    /// differently (`AppCompat`, `appcompat`), the folder is created once,
    /// and the manifest keeps both spellings. Inside an archive, or once the
    /// folder is copied to a case-sensitive file system, the other spelling
    /// would look like a missing file.
    folded: Option<HashMap<String, String>>,
}

enum Kind {
    Dir(PathBuf),
    Zip {
        archive: Box<zip::ZipArchive<BufReader<File>>>,
        /// The folder every entry is under, with its trailing `/` (or empty).
        prefix: String,
        password: Option<String>,
    },
}

impl Store {
    /// Open a collection folder or a packed archive. A password is only
    /// needed for an archive that was encrypted.
    pub fn open(path: &Path, password: Option<&str>) -> Result<Store> {
        if path.is_dir() {
            if !path.join("manifest.json").is_file() {
                bail!("{} has no manifest.json: not a collection folder", path.display());
            }
            return Ok(Store { kind: Kind::Dir(path.to_path_buf()), folded: None });
        }
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let archive = zip::ZipArchive::new(BufReader::new(file))
            .with_context(|| format!("{} is neither a collection folder nor a zip archive", path.display()))?;
        let prefix = archive
            .file_names()
            .filter_map(|n| n.strip_suffix("manifest.json"))
            .filter(|p| p.is_empty() || (p.ends_with('/') && p.matches('/').count() == 1))
            .min_by_key(|p| p.len())
            .map(str::to_string)
            .with_context(|| format!("{} has no manifest.json: not a packed collection", path.display()))?;
        let kind = Kind::Zip { archive: Box::new(archive), prefix, password: password.map(str::to_string) };
        let mut store = Store { kind, folded: None };
        // Fail here, with a clear reason, rather than on every file.
        store.read("manifest.json", &mut |_| {})?;
        Ok(store)
    }

    pub fn is_archive(&self) -> bool {
        matches!(self.kind, Kind::Zip { .. })
    }

    /// Every file, as a path relative to the collection with `/` separators.
    pub fn names(&self) -> Vec<String> {
        match &self.kind {
            Kind::Dir(dir) => walkdir::WalkDir::new(dir)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .filter_map(|e| e.path().strip_prefix(dir).ok().map(slashes))
                .collect(),
            Kind::Zip { archive, prefix, .. } => archive
                .file_names()
                .filter(|n| !n.ends_with('/'))
                .filter_map(|n| n.strip_prefix(prefix.as_str()))
                .map(str::to_string)
                .collect(),
        }
    }

    /// Read one file through `sink`. `Ok(None)` when it is not there,
    /// otherwise its size. A name that differs only in upper and lower case
    /// from the one asked for is accepted when there is no exact match.
    pub fn read(&mut self, rel: &str, sink: &mut dyn FnMut(&[u8])) -> Result<Option<u64>> {
        if let Some(size) = self.read_exact(rel, sink)? {
            return Ok(Some(size));
        }
        if self.folded.is_none() {
            self.folded = Some(self.names().into_iter().map(|n| (n.to_lowercase(), n)).collect());
        }
        match self.folded.as_ref().and_then(|m| m.get(&rel.to_lowercase())).filter(|n| n.as_str() != rel).cloned() {
            Some(other) => self.read_exact(&other, sink),
            None => Ok(None),
        }
    }

    fn read_exact(&mut self, rel: &str, sink: &mut dyn FnMut(&[u8])) -> Result<Option<u64>> {
        let mut buf = vec![0u8; 1 << 20];
        let mut pump = |r: &mut dyn Read| -> Result<u64> {
            let mut total = 0u64;
            loop {
                let n = r.read(&mut buf)?;
                if n == 0 {
                    return Ok(total);
                }
                sink(&buf[..n]);
                total += n as u64;
            }
        };
        match &mut self.kind {
            Kind::Dir(dir) => {
                let p = dir.join(rel);
                match File::open(&p) {
                    Ok(mut f) => Ok(Some(pump(&mut f)?)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(e).with_context(|| format!("opening {}", p.display())),
                }
            }
            Kind::Zip { archive, prefix, password } => {
                use zip::result::ZipError;
                let name = format!("{prefix}{rel}");
                // Asked for without a password first: an archive that is not
                // encrypted must not be read through the decryption path.
                let locked = match archive.by_name(&name) {
                    Ok(mut f) => return Ok(Some(pump(&mut f)?)),
                    Err(ZipError::FileNotFound) => return Ok(None),
                    Err(ZipError::InvalidPassword) => true,
                    Err(ZipError::UnsupportedArchive(m)) if m == ZipError::PASSWORD_REQUIRED => true,
                    Err(e) => return Err(e).with_context(|| format!("reading {name} from the archive")),
                };
                debug_assert!(locked);
                let Some(pw) = password else { bail!("the archive is encrypted: a password is needed") };
                match archive.by_name_decrypt(&name, pw.as_bytes()) {
                    Ok(mut f) => Ok(Some(pump(&mut f)?)),
                    Err(ZipError::InvalidPassword) => bail!("wrong password"),
                    Err(e) => Err(e).with_context(|| format!("reading {name} from the archive")),
                }
            }
        }
    }

    pub fn manifest(&mut self) -> Result<(Value, String)> {
        let mut bytes = Vec::new();
        self.read("manifest.json", &mut |b| bytes.extend_from_slice(b))?.context("manifest.json is missing")?;
        let value = serde_json::from_slice(&bytes).context("manifest.json is not valid JSON")?;
        Ok((value, hex::encode(Sha256::digest(&bytes))))
    }
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// One file the manifest says was stored.
#[derive(Debug, Clone)]
pub struct Listed {
    pub stored: String,
    pub size: u64,
    pub sha256: Option<String>,
}

/// Every stored file of a manifest (memory image, live state, files, the
/// executable inventory and shadow copies) and how many entries were recorded
/// as not collected.
pub fn listed(manifest: &Value) -> (Vec<Listed>, usize) {
    let mut out = Vec::new();
    let mut not_collected = 0usize;
    let mut add = |rec: &Value| {
        if !rec.is_object() {
            return;
        }
        match rec["stored"].as_str() {
            Some(s) => out.push(Listed {
                stored: s.replace('\\', "/"),
                size: rec["size"].as_u64().unwrap_or(0),
                sha256: rec["sha256"].as_str().map(str::to_ascii_lowercase),
            }),
            None => not_collected += 1,
        }
    };
    let each = |v: &Value, f: &mut dyn FnMut(&Value)| v.as_array().into_iter().flatten().for_each(f);
    add(&manifest["memory"]);
    each(&manifest["live"], &mut add);
    each(&manifest["files"], &mut add);
    each(&manifest["binaries"], &mut |b| each(&b["outputs"], &mut add));
    each(&manifest["shadow_copies"], &mut |c| {
        add(&c["identical_list"]);
        each(&c["files"], &mut add);
    });
    (out, not_collected)
}

#[derive(Debug, Clone, Serialize)]
pub struct Changed {
    pub path: String,
    pub expected_sha256: Option<String>,
    pub found_sha256: String,
    pub expected_size: u64,
    pub found_size: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Verification {
    pub source: String,
    /// The collection is a single archive rather than a folder.
    pub archive: bool,
    pub manifest_sha256: String,
    /// `manifest.json` matches `manifest.json.sha256`; `None` when that file is missing.
    pub manifest_ok: Option<bool>,
    /// Stored files the manifest lists.
    pub listed: usize,
    /// Listed files found with the recorded size and SHA-256.
    pub ok: usize,
    pub bytes: u64,
    /// Entries the manifest records as not collected (their error is in the manifest).
    pub not_collected: usize,
    pub missing: Vec<String>,
    pub changed: Vec<Changed>,
    /// Path and reason.
    pub unreadable: Vec<(String, String)>,
    /// Stored without a hash (only size and presence were checked).
    pub no_hash: Vec<String>,
    /// Files in the collection the manifest does not list.
    pub unlisted: Vec<String>,
}

impl Verification {
    /// Nothing is missing or different, and the manifest matches its hash.
    pub fn passed(&self) -> bool {
        self.manifest_ok == Some(true) && self.missing.is_empty() && self.changed.is_empty() && self.unreadable.is_empty()
    }
}

/// Re-read everything the manifest lists. `on_progress(done, total, path)` is
/// called before each file.
pub fn verify(store: &mut Store, source: &Path, mut on_progress: impl FnMut(u64, u64, &str)) -> Result<Verification> {
    let (manifest, manifest_sha256) = store.manifest()?;
    let mut sidecar = Vec::new();
    let manifest_ok = store
        .read("manifest.json.sha256", &mut |b| sidecar.extend_from_slice(b))?
        .map(|_| String::from_utf8_lossy(&sidecar).split_whitespace().next().unwrap_or("").eq_ignore_ascii_case(&manifest_sha256));

    let (records, not_collected) = listed(&manifest);
    let mut v = Verification {
        source: source.display().to_string(),
        archive: store.is_archive(),
        manifest_sha256,
        manifest_ok,
        listed: records.len(),
        not_collected,
        ..Verification::default()
    };
    let total: u64 = records.iter().map(|r| r.size).sum();
    let mut done = 0u64;
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for rec in &records {
        if !seen.insert(rec.stored.as_str()) {
            v.listed -= 1;
            continue;
        }
        on_progress(done, total, &rec.stored);
        let mut hasher = Sha256::new();
        match store.read(&rec.stored, &mut |b| hasher.update(b)) {
            Ok(None) => v.missing.push(rec.stored.clone()),
            Err(e) => v.unreadable.push((rec.stored.clone(), format!("{e:#}"))),
            Ok(Some(size)) => {
                let found = hex::encode(hasher.finalize());
                let same_hash = rec.sha256.as_deref().map_or(true, |h| h == found);
                if size == rec.size && same_hash {
                    v.ok += 1;
                    v.bytes += size;
                    if rec.sha256.is_none() {
                        v.no_hash.push(rec.stored.clone());
                    }
                } else {
                    v.changed.push(Changed {
                        path: rec.stored.clone(),
                        expected_sha256: rec.sha256.clone(),
                        found_sha256: found,
                        expected_size: rec.size,
                        found_size: size,
                    });
                }
            }
        }
        done += rec.size;
    }
    on_progress(total, total, "");

    let seen_folded: BTreeSet<String> = seen.iter().map(|n| n.to_lowercase()).collect();
    v.unlisted = store
        .names()
        .into_iter()
        .filter(|n| !seen.contains(n.as_str()) && !seen_folded.contains(&n.to_lowercase()) && !OWN_FILES.contains(&n.as_str()))
        // what the memory tool writes beside the image: its log, kernel symbols
        .filter(|n| !n.starts_with("memory/"))
        .collect();
    v.unlisted.sort();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collection(dir: &Path) {
        std::fs::create_dir_all(dir.join("files/etc")).unwrap();
        std::fs::write(dir.join("files/etc/hosts"), b"hello").unwrap();
        let manifest = serde_json::json!({
            "files": [
                { "stored": "files\\etc\\hosts", "size": 5,
                  "sha256": "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824" },
                { "stored": null, "size": 0, "sha256": null, "error": "access denied" }
            ]
        });
        let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
        std::fs::write(dir.join("manifest.json"), &bytes).unwrap();
        std::fs::write(dir.join("manifest.json.sha256"), format!("{}  manifest.json\n", hex::encode(Sha256::digest(&bytes))))
            .unwrap();
    }

    #[test]
    fn an_untouched_folder_passes_and_a_changed_file_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        collection(tmp.path());
        let v = verify(&mut Store::open(tmp.path(), None).unwrap(), tmp.path(), |_, _, _| {}).unwrap();
        assert!(v.passed(), "{v:?}");
        assert_eq!((v.listed, v.ok, v.not_collected, v.bytes), (1, 1, 1, 5));

        std::fs::write(tmp.path().join("files/etc/hosts"), b"hellO").unwrap();
        std::fs::write(tmp.path().join("planted.txt"), b"x").unwrap();
        let v = verify(&mut Store::open(tmp.path(), None).unwrap(), tmp.path(), |_, _, _| {}).unwrap();
        assert!(!v.passed());
        assert_eq!(v.changed.len(), 1);
        assert_eq!(v.changed[0].path, "files/etc/hosts");
        assert_eq!(v.unlisted, vec!["planted.txt".to_string()]);

        std::fs::remove_file(tmp.path().join("files/etc/hosts")).unwrap();
        let v = verify(&mut Store::open(tmp.path(), None).unwrap(), tmp.path(), |_, _, _| {}).unwrap();
        assert_eq!(v.missing, vec!["files/etc/hosts".to_string()]);
    }

    #[test]
    fn a_name_spelled_with_another_case_is_the_same_file() {
        // Windows: the folder was created as `appcompat`, the manifest says `AppCompat`.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("files/C/Windows/appcompat")).unwrap();
        std::fs::write(tmp.path().join("files/C/Windows/appcompat/Amcache.hve"), b"hello").unwrap();
        let manifest = serde_json::json!({ "files": [{ "stored": "files\\C\\Windows\\AppCompat\\Amcache.hve", "size": 5,
            "sha256": "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824" }] });
        let bytes = serde_json::to_vec(&manifest).unwrap();
        std::fs::write(tmp.path().join("manifest.json"), &bytes).unwrap();
        std::fs::write(tmp.path().join("manifest.json.sha256"), hex::encode(Sha256::digest(&bytes))).unwrap();
        let v = verify(&mut Store::open(tmp.path(), None).unwrap(), tmp.path(), |_, _, _| {}).unwrap();
        assert!(v.passed() && v.unlisted.is_empty(), "{v:?}");
    }

    #[test]
    fn an_edited_manifest_does_not_pass() {
        let tmp = tempfile::tempdir().unwrap();
        collection(tmp.path());
        let p = tmp.path().join("manifest.json");
        let edited = std::fs::read_to_string(&p).unwrap().replace("access denied", "access granted");
        std::fs::write(&p, edited).unwrap();
        let v = verify(&mut Store::open(tmp.path(), None).unwrap(), tmp.path(), |_, _, _| {}).unwrap();
        assert_eq!(v.manifest_ok, Some(false));
        assert!(!v.passed());
    }
}
