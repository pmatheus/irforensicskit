//! Volatile state read through native APIs. Nothing here runs the host's own
//! binaries (`tasklist`, `ps`, `netstat`), which an intruder may have replaced.

use serde::Serialize;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::system::{host_info, HostInfo};

#[derive(Debug, Serialize)]
pub struct SystemSnapshot {
    pub host: HostInfo,
    pub boot_time_unix: u64,
    pub uptime_seconds: u64,
    pub captured_utc: String,
}

pub fn system_info() -> SystemSnapshot {
    SystemSnapshot {
        host: host_info(),
        boot_time_unix: System::boot_time().unwrap_or(0),
        uptime_seconds: System::uptime().unwrap_or(0),
        captured_utc: crate::now_utc(),
    }
}

#[derive(Debug, Serialize)]
pub struct ProcessRecord {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub exe: Option<String>,
    pub cmd: Vec<String>,
    pub cwd: Option<String>,
    pub start_time_unix: u64,
    pub user_id: Option<String>,
    pub memory_bytes: u64,
}

pub fn processes() -> Vec<ProcessRecord> {
    let Ok(mut sys) = System::new() else { return Vec::new() };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_user(UpdateKind::Always),
    );
    let mut out: Vec<ProcessRecord> = sys
        .processes()
        .iter()
        .map(|(pid, p)| ProcessRecord {
            pid: pid.as_u32(),
            ppid: p.parent().map(|x| x.as_u32()),
            name: p.name().to_string_lossy().to_string(),
            exe: p.exe().map(|e| e.display().to_string()),
            cmd: p.cmd().iter().map(|c| c.to_string_lossy().to_string()).collect(),
            cwd: p.cwd().map(|c| c.display().to_string()),
            start_time_unix: p.start_time(),
            user_id: p.user_id().map(|u| u.to_string()),
            memory_bytes: p.memory(),
        })
        .collect();
    out.sort_by_key(|p| p.pid);
    out
}
