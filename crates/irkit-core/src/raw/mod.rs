//! Raw NTFS access for files the running system keeps locked: registry hives
//! in use, `$MFT`, `$LogFile`, `$Extend\$UsnJrnl:$J`, `$Secure:$SDS`,
//! pagefile, Amcache, SRUM... The volume is opened read-only
//! (`\\.\C:`) and parsed with the `ntfs` crate; nothing is written to it.
//!
//! On other operating systems every call returns an error, so callers can use
//! the same code path everywhere.

use std::path::Path;

use anyhow::Result;

#[cfg(windows)]
mod ntfs_reader;
#[cfg(windows)]
mod sector_reader;

/// Result of a raw copy.
#[derive(Debug, Clone)]
pub struct RawCopy {
    /// Bytes written to the destination.
    pub size: u64,
    pub sha256: String,
    /// Leading sparse bytes not written (only for files such as `$J` whose
    /// beginning is a long run of unallocated zeros).
    pub sparse_prefix: u64,
}

/// Raw reader with an open-volume cache. Create one per collection.
#[derive(Default)]
pub struct RawReader {
    #[cfg(windows)]
    inner: ntfs_reader::Volumes,
}

impl RawReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Logical size of `path` (stream included, e.g. `C:\$Extend\$UsnJrnl:$J`).
    #[allow(unused_variables)]
    pub fn size(&mut self, path: &Path) -> Result<u64> {
        #[cfg(windows)]
        {
            self.inner.size(path)
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("raw NTFS access is only available on Windows")
        }
    }

    /// Copy `path` to `dst`, hashing what is written.
    #[allow(unused_variables)]
    pub fn copy(&mut self, path: &Path, dst: &Path) -> Result<RawCopy> {
        #[cfg(windows)]
        {
            self.inner.copy(path, dst)
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("raw NTFS access is only available on Windows")
        }
    }
}

/// Split `C:\dir\file:stream` into (`C:\dir\file`, `stream`).
/// The drive colon is never taken as a stream separator.
pub fn split_stream(path: &str) -> (&str, &str) {
    let start = if path.len() >= 2 && path.as_bytes()[1] == b':' { 2 } else { 0 };
    let last_sep = path.rfind(['\\', '/']).map(|i| i + 1).unwrap_or(start).max(start);
    match path[last_sep..].find(':') {
        Some(i) => (&path[..last_sep + i], &path[last_sep + i + 1..]),
        None => (path, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::split_stream;

    #[test]
    fn splits_streams() {
        assert_eq!(split_stream(r"C:\$Extend\$UsnJrnl:$J"), (r"C:\$Extend\$UsnJrnl", "$J"));
        assert_eq!(split_stream(r"C:\$Secure:$SDS"), (r"C:\$Secure", "$SDS"));
        assert_eq!(split_stream(r"C:\Windows\System32\config\SAM"), (r"C:\Windows\System32\config\SAM", ""));
        assert_eq!(split_stream("C:/$MFT"), ("C:/$MFT", ""));
    }
}
