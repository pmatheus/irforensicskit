//! Live commands: volatile state that only the running system can report
//! (network connections with their processes, DNS cache, ARP and routes,
//! sessions, services, loaded drivers, firewall rules...).
//!
//! Each command's standard output is stored as `live/<artifact>/<name>`, and its
//! standard error, when there is any, next to it with `.stderr` added. The
//! program is given as one or more alternatives separated by `|`; the first
//! one that exists runs. Absolute paths are preferred over `PATH` lookups so a
//! planted binary earlier in `PATH` is not picked up.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveCommand {
    /// Output file name, e.g. `netstat.txt`.
    pub name: String,
    /// Program and arguments. The program may list alternatives: `/usr/bin/ss|/usr/sbin/ss|ss`.
    pub run: Vec<String>,
    /// Seconds before the command is killed (default 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

impl LiveCommand {
    /// Command as people would type it: first program choice, then the arguments.
    pub fn display(&self) -> String {
        let mut parts = self.run.iter();
        let prog = parts.next().map(|p| p.split('|').next().unwrap_or(p)).unwrap_or_default();
        let prog = prog.rsplit(['\\', '/']).next().unwrap_or(prog);
        let args: Vec<String> = parts
            .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
            .collect();
        if args.is_empty() { prog.to_string() } else { format!("{prog} {}", args.join(" ")) }
    }
}

pub struct CommandResult {
    pub program: PathBuf,
    pub stdout: PathBuf,
    pub stderr: Option<PathBuf>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub seconds: f64,
}

/// Resolve the program: first alternative that exists (absolute) or is on PATH.
pub fn resolve_program(spec: &str) -> Option<PathBuf> {
    for alt in spec.split('|').map(str::trim).filter(|s| !s.is_empty()) {
        let expanded = crate::expand::expand_tokens(alt);
        let p = PathBuf::from(&expanded);
        if p.is_absolute() || expanded.contains('/') {
            if p.is_file() {
                return Some(p);
            }
            continue;
        }
        if let Some(found) = which(&expanded) {
            return Some(found);
        }
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let c = dir.join(name);
        if c.is_file() {
            return Some(c);
        }
        if cfg!(windows) {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

/// Run one command into `dir`. `Ok(None)` when the program is not on this system.
pub fn run(cmd: &LiveCommand, dir: &Path) -> Result<Option<CommandResult>> {
    let Some(first) = cmd.run.first() else { return Ok(None) };
    let Some(program) = resolve_program(first) else { return Ok(None) };
    std::fs::create_dir_all(dir)?;
    let out_path = dir.join(&cmd.name);
    let err_path = dir.join(format!("{}.stderr", cmd.name));
    let stdout = File::create(&out_path).with_context(|| format!("creating {}", out_path.display()))?;
    let stderr = File::create(&err_path)?;

    let mut c = Command::new(&program);
    c.args(&cmd.run[1..]).stdin(Stdio::null()).stdout(Stdio::from(stdout)).stderr(Stdio::from(stderr));
    // English, unpaged, uncoloured output where the tool honours it.
    c.env("LC_ALL", "C").env("PAGER", "cat").env("SYSTEMD_PAGER", "").env("NO_COLOR", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let start = Instant::now();
    let mut child = c.spawn().with_context(|| format!("starting {}", program.display()))?;
    let limit = Duration::from_secs(cmd.timeout_s.unwrap_or(60));
    let mut timed_out = false;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            timed_out = true;
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stderr_kept = if std::fs::metadata(&err_path).map(|m| m.len() > 0).unwrap_or(false) {
        Some(err_path)
    } else {
        let _ = std::fs::remove_file(&err_path);
        None
    };
    Ok(Some(CommandResult {
        program,
        stdout: out_path,
        stderr: stderr_kept,
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        seconds: start.elapsed().as_secs_f64(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn runs_first_available_program_and_captures_output() {
        let d = tempfile::tempdir().unwrap();
        let cmd = LiveCommand {
            name: "echo.txt".into(),
            run: vec!["/nonexistent/tool|/bin/echo".into(), "hello".into()],
            timeout_s: None,
        };
        let r = run(&cmd, d.path()).unwrap().unwrap();
        assert_eq!(r.program, PathBuf::from("/bin/echo"));
        assert_eq!(std::fs::read_to_string(&r.stdout).unwrap(), "hello\n");
        assert_eq!(r.exit_code, Some(0));
        assert!(r.stderr.is_none());
    }

    #[test]
    #[cfg(unix)]
    fn kills_on_timeout_and_skips_missing() {
        let d = tempfile::tempdir().unwrap();
        let slow = LiveCommand { name: "s.txt".into(), run: vec!["/bin/sleep".into(), "5".into()], timeout_s: Some(1) };
        let r = run(&slow, d.path()).unwrap().unwrap();
        assert!(r.timed_out);
        let missing = LiveCommand { name: "m.txt".into(), run: vec!["/no/such/tool".into()], timeout_s: None };
        assert!(run(&missing, d.path()).unwrap().is_none());
    }
}
