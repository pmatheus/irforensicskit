//! Facts about the host and the destination volume.

use std::path::{Path, PathBuf};

use serde::Serialize;
use sysinfo::{Disks, System};

#[derive(Debug, Clone, Serialize)]
pub struct HostInfo {
    pub hostname: String,
    pub os: String,
    pub os_version: String,
    pub kernel: String,
    pub arch: String,
    pub total_memory_bytes: u64,
    pub elevated: bool,
}

pub fn host_info() -> HostInfo {
    let total_memory_bytes = System::new()
        .map(|mut s| {
            s.refresh_memory();
            s.total_memory()
        })
        .unwrap_or(0);
    HostInfo {
        hostname: System::host_name().unwrap_or_else(|_| "unknown-host".into()),
        os: System::name().unwrap_or_default(),
        os_version: System::long_os_version().unwrap_or_default(),
        kernel: System::kernel_version().unwrap_or_default(),
        arch: std::env::consts::ARCH.to_string(),
        total_memory_bytes,
        elevated: is_elevated(),
    }
}

/// True when a person can answer a yes/no prompt: stdin is a terminal and the
/// process does not run under WinRM (PowerShell remoting hands child processes
/// a console that nobody can type into, so a prompt would wait forever).
pub fn interactive_console() -> bool {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return false;
    }
    #[cfg(windows)]
    {
        if has_ancestor(&["wsmprovhost.exe", "winrshost.exe"]) {
            return false;
        }
        // Session 0 holds services and scheduled tasks (also `vagrant winrm -e`,
        // PsExec -s): no desktop and nobody to answer. OpenSSH sessions live
        // there too but have a real pseudo-console, so they stay interactive.
        if current_session_id() == Some(0) && !has_ancestor(&["sshd.exe", "sshd-session.exe"]) {
            return false;
        }
    }
    true
}

#[cfg(windows)]
fn current_session_id() -> Option<u32> {
    let mut id = 0u32;
    // SAFETY: plain out-parameter call on our own process id.
    let ok = unsafe {
        windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(windows_sys::Win32::System::Threading::GetCurrentProcessId(), &mut id)
    };
    (ok != 0).then_some(id)
}

#[cfg(windows)]
fn has_ancestor(names: &[&str]) -> bool {
    let Ok(mut sys) = System::new() else { return false };
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let Ok(mut pid) = sysinfo::get_current_pid() else { return false };
    for _ in 0..16 {
        let Some(p) = sys.process(pid) else { return false };
        let name = p.name().to_string_lossy().to_ascii_lowercase();
        if names.iter().any(|n| name == *n) {
            return true;
        }
        match p.parent() {
            Some(parent) if parent != pid => pid = parent,
            _ => return false,
        }
    }
    false
}

#[cfg(unix)]
pub fn is_elevated() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(windows)]
pub fn is_elevated() -> bool {
    // SAFETY: IsUserAnAdmin takes no arguments; deprecated but present on every
    // supported Windows version, including 7 / 2008 R2.
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

#[derive(Debug, Clone, Serialize)]
pub struct DestInfo {
    pub path: PathBuf,
    pub mount_point: Option<PathBuf>,
    pub file_system: Option<String>,
    pub free_bytes: Option<u64>,
    /// The destination is on the volume the operating system runs from,
    /// so writing there overwrites unallocated space that may hold evidence.
    pub on_system_volume: bool,
    /// FAT12/16/32: no single file may exceed 4 GiB - 1.
    pub fat: bool,
}

/// Nearest existing ancestor, so a destination folder that does not exist yet
/// still resolves to its volume.
/// macOS only: whether this process has Full Disk Access. Without it, TCC
/// blocks some system and user files even for root. Elsewhere: always true.
pub fn full_disk_access() -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    match std::fs::File::open("/Library/Application Support/com.apple.TCC/TCC.db") {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::PermissionDenied,
    }
}

/// Bytes an unprivileged writer can still use on the volume holding `p`
/// (the nearest existing ancestor). `None` when the call fails.
pub fn free_space(p: &Path) -> Option<u64> {
    let p = existing_ancestor(p);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        Some(st.f_bavail as u64 * st.f_frsize as u64)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut avail: u64 = 0;
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
        (ok != 0).then_some(avail)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = p;
        None
    }
}

fn existing_ancestor(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|c| c.join(p)).unwrap_or_else(|_| p.to_path_buf())
    };
    let mut cur = abs.as_path();
    loop {
        if cur.exists() {
            return cur.canonicalize().map(|c| crate::simplify_path(&c)).unwrap_or_else(|_| cur.to_path_buf());
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => return abs,
        }
    }
}

fn system_mounts() -> Vec<PathBuf> {
    if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        vec![PathBuf::from(format!("{drive}\\"))]
    } else if cfg!(target_os = "macos") {
        vec![PathBuf::from("/"), PathBuf::from("/System/Volumes/Data")]
    } else {
        vec![PathBuf::from("/")]
    }
}

/// A mounted volume the examiner could write evidence to.
#[derive(Debug, Clone, Serialize)]
pub struct Volume {
    pub mount_point: PathBuf,
    pub name: String,
    pub file_system: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
    pub system: bool,
}

/// Writable-looking volumes: removable ones first, the system volume last,
/// larger free space first within each group.
pub fn volumes() -> Vec<Volume> {
    const HIDDEN: [&str; 9] =
        ["/System/Volumes", "/private/var", "/boot", "/snap", "/run", "/sys", "/proc", "/dev", "/var/lib"];
    let Ok(disks) = Disks::new_with_refreshed_list() else { return Vec::new() };
    let sys = system_mounts();
    let mut out: Vec<Volume> = Vec::new();
    for d in disks.iter() {
        let mount = d.mount_point();
        if d.total_space() == 0 || HIDDEN.iter().any(|h| mount.starts_with(h)) {
            continue;
        }
        if out.iter().any(|v| same_path(&v.mount_point, mount)) {
            continue;
        }
        let free = free_space(mount).map_or(d.available_space(), |f| f.min(d.available_space()));
        out.push(Volume {
            mount_point: mount.to_path_buf(),
            name: d.name().to_string_lossy().to_string(),
            file_system: d.file_system().to_string_lossy().to_string(),
            total_bytes: d.total_space(),
            free_bytes: free,
            removable: d.is_removable(),
            system: sys.iter().any(|s| same_path(s, mount)),
        });
    }
    out.sort_by_key(|v| (v.system, !v.removable, std::cmp::Reverse(v.free_bytes)));
    out
}

pub fn dest_info(dest: &Path) -> DestInfo {
    let resolved = existing_ancestor(dest);
    let disks = Disks::new_with_refreshed_list().ok();
    let best = disks.as_ref().and_then(|disks| disks
        .iter()
        .filter(|d| path_starts_with(&resolved, d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len()));
    let (mount, fs, free) = match best {
        Some(d) => (
            Some(d.mount_point().to_path_buf()),
            Some(d.file_system().to_string_lossy().to_string()),
            Some(d.available_space()),
        ),
        None => (None, None, None),
    };
    // macOS reports purgeable space as available; it may never be released.
    // Trust the smaller of the two numbers.
    let free = match (free, free_space(&resolved)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let fat = fs
        .as_deref()
        .map(|f| {
            let f = f.to_ascii_lowercase();
            (f.contains("fat") && !f.contains("exfat")) || f == "msdos"
        })
        .unwrap_or(false);
    let on_system_volume = mount
        .as_ref()
        .map(|m| system_mounts().iter().any(|s| same_path(s, m)))
        .unwrap_or(false);
    DestInfo { path: dest.to_path_buf(), mount_point: mount, file_system: fs, free_bytes: free, on_system_volume, fat }
}

fn path_starts_with(p: &Path, prefix: &Path) -> bool {
    if cfg!(windows) {
        let a = p.to_string_lossy().to_ascii_lowercase().replace(r"\\?\", "");
        let b = prefix.to_string_lossy().to_ascii_lowercase();
        a.starts_with(&b)
    } else {
        p.starts_with(prefix)
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

pub const FAT_MAX_FILE: u64 = 4 * 1024 * 1024 * 1024 - 1;

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}
