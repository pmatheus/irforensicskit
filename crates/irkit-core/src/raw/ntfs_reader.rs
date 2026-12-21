//! Windows implementation of the raw reader.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, SeekFrom, Write};
use std::path::{Component, Path, Prefix};

use anyhow::{anyhow, bail, Context, Result};
use ntfs::indexes::NtfsFileNameIndex;
use ntfs::attribute_value::NtfsAttributeValue;
use ntfs::{Ntfs, NtfsFile, NtfsReadSeek};
use sha2::{Digest, Sha256};

use super::sector_reader::SectorReader;
use super::{split_stream, RawCopy};

type Fs = BufReader<SectorReader<File>>;

struct Volume {
    fs: Fs,
    ntfs: Ntfs,
}

/// Skip a leading sparse region only when it is at least this large.
const SPARSE_SKIP_MIN: u64 = 1 << 20;

#[derive(Default)]
pub struct Volumes {
    open: HashMap<char, Volume>,
}

impl Volumes {
    fn volume(&mut self, drive: char) -> Result<&mut Volume> {
        use std::collections::hash_map::Entry;
        match self.open.entry(drive) {
            Entry::Occupied(e) => Ok(e.into_mut()),
            Entry::Vacant(v) => {
                let dev = format!(r"\\.\{drive}:");
                let f = File::open(&dev).with_context(|| format!("opening volume {dev} (administrator rights needed)"))?;
                // 4096 is a multiple of every common sector size (512, 4096).
                let sr = SectorReader::new(f, 4096)?;
                let mut fs = BufReader::with_capacity(1 << 20, sr);
                let mut ntfs = Ntfs::new(&mut fs).with_context(|| format!("{dev} is not an NTFS volume"))?;
                ntfs.read_upcase_table(&mut fs)?;
                Ok(v.insert(Volume { fs, ntfs }))
            }
        }
    }

    pub fn size(&mut self, path: &Path) -> Result<u64> {
        let (drive, parts, stream) = parse(path)?;
        let vol = self.volume(drive)?;
        let file = resolve(&vol.ntfs, &mut vol.fs, &parts)?;
        let item = file
            .data(&mut vol.fs, &stream)
            .ok_or_else(|| anyhow!("no data stream `{stream}` in {}", path.display()))??;
        let attr = item.to_attribute()?;
        Ok(attr.value_length())
    }

    pub fn copy(&mut self, path: &Path, dst: &Path) -> Result<RawCopy> {
        let (drive, parts, stream) = parse(path)?;
        let vol = self.volume(drive)?;
        let fs = &mut vol.fs;
        let file = resolve(&vol.ntfs, fs, &parts)?;
        let item = file
            .data(fs, &stream)
            .ok_or_else(|| anyhow!("no data stream `{stream}` in {}", path.display()))??;
        let attr = item.to_attribute()?;
        let mut value = attr.value(fs)?;
        let len = value.len();

        let mut sparse_prefix = 0u64;
        if let NtfsAttributeValue::NonResident(nr) = &value {
            for run in nr.data_runs() {
                let run = run?;
                if run.data_position().value().is_some() {
                    break;
                }
                sparse_prefix += run.allocated_size();
            }
            sparse_prefix = sparse_prefix.min(len);
            if sparse_prefix < SPARSE_SKIP_MIN {
                sparse_prefix = 0;
            }
        }
        if sparse_prefix > 0 {
            value.seek(fs, SeekFrom::Start(sparse_prefix))?;
        }

        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut out = BufWriter::new(File::create(dst).with_context(|| format!("creating {}", dst.display()))?);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut total = 0u64;
        loop {
            let n = value.read(fs, &mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            total += n as u64;
        }
        out.flush()?;
        Ok(RawCopy { size: total, sha256: hex::encode(hasher.finalize()), sparse_prefix })
    }
}

/// `C:\Windows\System32\config\SAM` -> ('C', ["Windows","System32","config","SAM"], "").
fn parse(path: &Path) -> Result<(char, Vec<String>, String)> {
    let s = path.to_string_lossy().replace('/', "\\");
    let (file_part, stream) = split_stream(&s);
    let p = Path::new(file_part);
    let mut drive = None;
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Prefix(pre) => match pre.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => drive = Some((d as char).to_ascii_uppercase()),
                _ => bail!("raw access needs a drive-letter path: {}", path.display()),
            },
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => bail!("`..` not allowed in raw path {}", path.display()),
            Component::Normal(n) => parts.push(n.to_string_lossy().to_string()),
        }
    }
    let drive = drive.ok_or_else(|| anyhow!("no drive letter in {}", path.display()))?;
    Ok((drive, parts, stream.to_string()))
}

fn resolve<'n>(ntfs: &'n Ntfs, fs: &mut Fs, parts: &[String]) -> Result<NtfsFile<'n>> {
    let mut current = ntfs.root_directory(fs)?;
    for part in parts {
        let next = {
            let index = current.directory_index(fs)?;
            let mut finder = index.finder();
            let entry = NtfsFileNameIndex::find(&mut finder, ntfs, fs, part)
                .ok_or_else(|| anyhow!("`{part}` not found"))??;
            entry.to_file(ntfs, fs)?
        };
        current = next;
    }
    Ok(current)
}
