//! Volume shadow copies (Windows): the earlier states of a volume that the
//! system keeps for restore points and backups.
//!
//! A shadow copy is a read-only volume device. To read it with the same code
//! as the live volume it gets a drive letter for the length of the pass, with
//! `DefineDosDevice`: the mapping lives in memory only, nothing is written to
//! the examined disk and nothing shows up in Explorer. The raw NTFS reader
//! works through the same letter, so `$MFT` and `$UsnJrnl:$J` of each shadow
//! copy can be read too.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShadowCopy {
    /// Shadow copy id, `{GUID}`.
    pub id: String,
    /// `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3`
    pub device: String,
    /// Drive letter of the volume it is a copy of, when that volume has one.
    pub drive: Option<char>,
    pub created_utc: Option<String>,
}

impl ShadowCopy {
    /// Folder name in the output: `HarddiskVolumeShadowCopy3_20261201T101500Z`.
    pub fn label(&self) -> String {
        let name = self.device.rsplit(['\\', '/']).next().unwrap_or("shadow").to_string();
        match &self.created_utc {
            Some(t) => {
                let stamp: String = t.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
                format!("{name}_{stamp}")
            }
            None => name,
        }
    }

    /// `Z:\Windows\x` (as mounted) -> `\\?\GLOBALROOT\Device\...\Windows\x`,
    /// the path that names the file without the temporary letter.
    pub fn source_path(&self, mounted: &Path) -> PathBuf {
        PathBuf::from(format!("{}{}", self.device, after_drive(mounted)))
    }

    /// `Z:\Windows\x` (as mounted) -> `C:\Windows\x`, where the file is on the
    /// live volume.
    pub fn original_path(&self, mounted: &Path) -> PathBuf {
        match self.drive {
            Some(d) => PathBuf::from(format!("{d}:{}", after_drive(mounted))),
            None => self.source_path(mounted),
        }
    }
}

/// What follows the drive letter: `Z:\a\b` and `Z:/a/b` -> `\a\b`.
fn after_drive(p: &Path) -> String {
    let s = p.to_string_lossy();
    let rest = if s.len() >= 2 && s.as_bytes()[1] == b':' { &s[2..] } else { &s[..] };
    rest.replace('/', "\\")
}

/// One shadow copy per line: `device|drive|created|id`, as printed by the
/// PowerShell query in [`list`].
pub fn parse_wmi(text: &str) -> Vec<ShadowCopy> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut f = line.trim().split('|');
        let (Some(device), Some(drive), Some(created), Some(id)) = (f.next(), f.next(), f.next(), f.next()) else {
            continue;
        };
        if !device.contains("HarddiskVolumeShadowCopy") {
            continue;
        }
        out.push(ShadowCopy {
            id: id.trim().to_string(),
            device: device.trim().trim_end_matches('\\').to_string(),
            drive: drive.trim().chars().next().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase()),
            created_utc: Some(created.trim().to_string()).filter(|s| !s.is_empty()),
        });
    }
    out
}

/// `vssadmin list shadows` output, used when PowerShell is not available.
/// Only the parts that do not change with the display language are read, so
/// the creation time (printed in the local format) is left out.
pub fn parse_vssadmin(text: &str) -> Vec<ShadowCopy> {
    let mut out = Vec::new();
    let mut id: Option<String> = None;
    let mut drive: Option<char> = None;
    for line in text.lines() {
        if let Some(at) = line.find(r"\\?\GLOBALROOT") {
            let device = line[at..].split_whitespace().next().unwrap_or("").trim_end_matches('\\');
            if device.contains("HarddiskVolumeShadowCopy") {
                out.push(ShadowCopy { id: id.take().unwrap_or_default(), device: device.to_string(), drive: drive.take(), created_utc: None });
            }
        } else if let Some(at) = line.find(r"\\?\Volume{") {
            // Original volume: `(C:)\\?\Volume{...}\`
            let before = line[..at].trim_end();
            drive = before
                .strip_suffix(":)")
                .and_then(|s| s.chars().last())
                .filter(|c| c.is_ascii_alphabetic())
                .map(|c| c.to_ascii_uppercase());
        } else if let (Some(a), Some(b)) = (line.find('{'), line.rfind('}')) {
            // The set id comes first, the shadow copy id right before its volumes.
            if b > a && b - a == 37 {
                id = Some(line[a..=b].to_string());
            }
        }
    }
    out
}

/// Shadow copies on this system, newest first.
#[cfg(windows)]
pub fn list() -> Result<Vec<ShadowCopy>> {
    use anyhow::{bail, Context};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if !crate::system::is_elevated() {
        bail!("administrator rights are needed to read volume shadow copies");
    }
    let run = |program: &str, args: &[&str]| -> Result<String> {
        let exe = crate::commands::resolve_program(program).with_context(|| format!("{program} not found"))?;
        let out = Command::new(&exe)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .with_context(|| format!("starting {}", exe.display()))?;
        if !out.status.success() {
            bail!("{program} ended with {}", out.status);
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    };
    // Works from PowerShell 2 (Windows 7) on; the time is converted to UTC there.
    const QUERY: &str = "$ErrorActionPreference='Stop'; $v=@{}; \
        Get-WmiObject Win32_Volume | ForEach-Object { if ($_.DriveLetter) { $v[$_.DeviceID] = $_.DriveLetter } }; \
        Get-WmiObject Win32_ShadowCopy | ForEach-Object { '{0}|{1}|{2}|{3}' -f $_.DeviceObject, $v[$_.VolumeName], \
        [Management.ManagementDateTimeConverter]::ToDateTime($_.InstallDate).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ'), $_.ID }";
    let mut copies = match run("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", QUERY]) {
        Ok(text) => parse_wmi(&text),
        Err(first) => match run("vssadmin.exe", &["list", "shadows"]) {
            Ok(text) => parse_vssadmin(&text),
            Err(second) => bail!("listing shadow copies: {first:#}; {second:#}"),
        },
    };
    copies.sort_by(|a, b| b.created_utc.cmp(&a.created_utc).then_with(|| number(&b.device).cmp(&number(&a.device))));
    Ok(copies)
}

#[cfg(not(windows))]
pub fn list() -> Result<Vec<ShadowCopy>> {
    Ok(Vec::new())
}

/// The number at the end of the device name: later copies get higher numbers.
#[cfg_attr(not(windows), allow(dead_code))]
fn number(device: &str) -> u32 {
    let digits: String = device.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
    digits.chars().rev().collect::<String>().parse().unwrap_or(0)
}

/// A shadow copy reachable through a drive letter until this is dropped.
pub struct Mount {
    pub letter: char,
    #[cfg(windows)]
    target: Vec<u16>,
}

impl Mount {
    #[cfg(windows)]
    pub fn new(copy: &ShadowCopy) -> Result<Mount> {
        use anyhow::{bail, Context};
        use windows_sys::Win32::Storage::FileSystem::{
            DefineDosDeviceW, GetLogicalDrives, QueryDosDeviceW, DDD_NO_BROADCAST_SYSTEM, DDD_RAW_TARGET_PATH,
        };
        // `\\?\GLOBALROOT\Device\X` is the object `\Device\X`.
        let object = copy.device.strip_prefix(r"\\?\GLOBALROOT").with_context(|| format!("unexpected shadow copy device `{}`", copy.device))?;
        let target: Vec<u16> = object.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: no arguments.
        let used = unsafe { GetLogicalDrives() };
        for letter in ('D'..='Z').rev() {
            if used & (1 << (letter as u8 - b'A')) != 0 {
                continue;
            }
            let name: Vec<u16> = format!("{letter}:").encode_utf16().chain(std::iter::once(0)).collect();
            // A letter can be taken without being a logical drive (a pending
            // network mapping): defining it again would hide that mapping.
            let mut existing = [0u16; 512];
            // SAFETY: `name` is NUL-terminated and the buffer length is passed.
            if unsafe { QueryDosDeviceW(name.as_ptr(), existing.as_mut_ptr(), existing.len() as u32) } != 0 {
                continue;
            }
            // SAFETY: both strings are NUL-terminated UTF-16.
            if unsafe { DefineDosDeviceW(DDD_RAW_TARGET_PATH | DDD_NO_BROADCAST_SYSTEM, name.as_ptr(), target.as_ptr()) } == 0 {
                continue;
            }
            let mount = Mount { letter, target };
            if let Err(e) = std::fs::read_dir(mount.root()) {
                // dropped here: the letter is released
                bail!("{} cannot be read: {e}", copy.device);
            }
            return Ok(mount);
        }
        bail!("no free drive letter to reach {}", copy.device)
    }

    #[cfg(not(windows))]
    pub fn new(copy: &ShadowCopy) -> Result<Mount> {
        anyhow::bail!("{}: shadow copies exist on Windows only", copy.device)
    }

    pub fn root(&self) -> PathBuf {
        PathBuf::from(format!("{}:\\", self.letter))
    }
}

#[cfg(windows)]
impl Drop for Mount {
    fn drop(&mut self) {
        use windows_sys::Win32::Storage::FileSystem::{
            DefineDosDeviceW, DDD_EXACT_MATCH_ON_REMOVE, DDD_NO_BROADCAST_SYSTEM, DDD_RAW_TARGET_PATH, DDD_REMOVE_DEFINITION,
        };
        let name: Vec<u16> = format!("{}:", self.letter).encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: both strings are NUL-terminated UTF-16; only the definition
        // created in `new` (same letter, same target) is removed.
        unsafe {
            DefineDosDeviceW(
                DDD_REMOVE_DEFINITION | DDD_RAW_TARGET_PATH | DDD_EXACT_MATCH_ON_REMOVE | DDD_NO_BROADCAST_SYSTEM,
                name.as_ptr(),
                self.target.as_ptr(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmi_lines() {
        let text = "\\\\?\\GLOBALROOT\\Device\\HarddiskVolumeShadowCopy3|C:|2026-12-01T10:15:00Z|{11111111-2222-3333-4444-555555555555}\r\n\
                    \\\\?\\GLOBALROOT\\Device\\HarddiskVolumeShadowCopy7||2026-12-20T08:00:01Z|{AAAAAAAA-2222-3333-4444-555555555555}\r\n\
                    garbage line\r\n";
        let got = parse_wmi(text);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].drive, Some('C'));
        assert_eq!(got[0].device, r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3");
        assert_eq!(got[0].label(), "HarddiskVolumeShadowCopy3_20261201T101500Z");
        assert_eq!(got[1].drive, None);
        assert_eq!(got[1].id, "{AAAAAAAA-2222-3333-4444-555555555555}");
    }

    #[test]
    fn vssadmin_text_in_any_language() {
        let text = r"vssadmin 1.1 - Ferramenta de linha de comando
Conteúdo da ID do conjunto de cópias de sombra: {0f0f0f0f-1111-2222-3333-444444444444}
   Continha 1 cópias de sombra no momento da criação: 01/12/2026 10:15:00
      ID da Cópia de Sombra: {11111111-2222-3333-4444-555555555555}
         Volume Original: (C:)\\?\Volume{99999999-0000-0000-0000-100000000000}\
         Volume de Cópia de Sombra: \\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy1
         Computador de Origem: host
";
        let got = parse_vssadmin(text);
        assert_eq!(
            got,
            vec![ShadowCopy {
                id: "{11111111-2222-3333-4444-555555555555}".into(),
                device: r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy1".into(),
                drive: Some('C'),
                created_utc: None,
            }]
        );
    }

    #[test]
    fn paths_without_the_temporary_letter() {
        let sc = ShadowCopy {
            id: String::new(),
            device: r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3".into(),
            drive: Some('C'),
            created_utc: None,
        };
        let mounted = Path::new("Z:/Windows/System32/config/SAM");
        assert_eq!(sc.source_path(mounted), PathBuf::from(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3\Windows\System32\config\SAM"));
        assert_eq!(sc.original_path(mounted), PathBuf::from(r"C:\Windows\System32\config\SAM"));
        assert_eq!(number(&sc.device), 3);
    }
}
