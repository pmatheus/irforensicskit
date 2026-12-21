//! Physical memory acquisition through bundled third-party tools.
//!
//! | OS      | Tool    | License    | Output                     |
//! |---------|---------|------------|----------------------------|
//! | Windows | WinPmem | Apache-2.0 | raw image                  |
//! | Linux   | AVML    | MIT        | LiME format                |
//! | macOS   | —       | —          | not possible on live macOS |
//!
//! Tools are looked up in `tools/<os>/` next to the executable (the USB stick
//! layout) and are never copied onto the host.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use crate::catalog::Os;

#[derive(Debug, Clone)]
pub struct MemoryTool {
    pub path: PathBuf,
    pub kind: ToolKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    WinPmemMini,
    Avml,
}

impl ToolKind {
    pub fn file_extension(self) -> &'static str {
        match self {
            ToolKind::WinPmemMini => "raw",
            ToolKind::Avml => "lime",
        }
    }
}

/// Find the acquisition tool for `os` in `tools_dir`.
pub fn find_tool(tools_dir: &Path, os: Os) -> Option<MemoryTool> {
    let dir = tools_dir.join(os.as_str());
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut names: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    names.sort();
    match os {
        Os::Windows => {
            let want = if cfg!(target_arch = "x86") { "x86" } else { "x64" };
            names
                .into_iter()
                .rfind(|p| {
                    let n = file_name_lower(p);
                    n.starts_with("winpmem") && n.contains("mini") && n.ends_with(".exe") && n.contains(want)
                })
                .map(|path| MemoryTool { path, kind: ToolKind::WinPmemMini })
        }
        Os::Linux => {
            let want = if cfg!(target_arch = "aarch64") { "avml-aarch64" } else { "avml" };
            names
                .into_iter()
                .find(|p| file_name_lower(p) == want)
                .map(|path| MemoryTool { path, kind: ToolKind::Avml })
        }
        Os::Macos => None,
    }
}

fn file_name_lower(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Run the tool and write the image to `out`. Blocks until the tool exits,
/// reporting the size of the image so far about twice a second.
/// The tool's stdout/stderr are saved next to the image as `<image>.tool.log`.
pub fn acquire(tool: &MemoryTool, out: &Path, mut on_progress: impl FnMut(u64)) -> Result<()> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let log_path = out.with_extension(format!("{}.tool.log", tool.kind.file_extension()));
    let log = std::fs::File::create(&log_path).with_context(|| format!("creating {}", log_path.display()))?;
    let log_err = log.try_clone()?;
    let mut cmd = Command::new(&tool.path);
    match tool.kind {
        // winpmem_mini_x64.exe <output>
        ToolKind::WinPmemMini => cmd.arg(out),
        // AVML >= 0.21: `avml acquire <output>`; older: `avml <output>`.
        // LiME format, uncompressed, so Volatility reads it directly.
        ToolKind::Avml => {
            if avml_has_subcommands(&tool.path) {
                cmd.arg("acquire");
            }
            cmd.arg(out)
        }
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .with_context(|| format!("starting {}", tool.path.display()))?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        on_progress(std::fs::metadata(out).map(|m| m.len()).unwrap_or(0));
    };
    let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
    let image_len = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    if log_text.contains("Can not open SCM") || log_text.contains("Are you administrator") {
        bail!("{} needs administrator rights to load its driver; see {}", tool.path.display(), log_path.display());
    }
    if image_len == 0 {
        bail!("{} exited with {status} and wrote no image; see {}", tool.path.display(), log_path.display());
    }
    if !status.success() && !(tool.kind == ToolKind::WinPmemMini && winpmem_completed(&log_text, image_len)) {
        bail!("{} exited with {status}; see {}", tool.path.display(), log_path.display());
    }
    Ok(())
}

/// WinPmem mini v4 exits with code 1 even after a complete image. Treat the run
/// as complete when the image has the size the driver announced
/// (`max_physical_memory_ 0x...`) and the driver was unloaded at the end.
fn winpmem_completed(log: &str, image_len: u64) -> bool {
    let announced = log.lines().find_map(|l| {
        let rest = l.split("max_physical_memory_").nth(1)?;
        let hex = rest.trim().trim_start_matches(':').trim().trim_start_matches("0x");
        u64::from_str_radix(hex.split_whitespace().next()?, 16).ok()
    });
    let unloaded = log.trim_end().lines().last().is_some_and(|l| l.contains("Driver Unloaded"));
    match announced {
        Some(n) => n == image_len && unloaded,
        None => false,
    }
}


/// Files that let Volatility build a symbol table for this exact Linux kernel
/// later on the analysis machine.
pub fn linux_symbol_sources() -> Vec<PathBuf> {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let release = release.trim();
    let mut v = vec![
        PathBuf::from("/proc/version"),
        PathBuf::from("/sys/kernel/btf/vmlinux"),
    ];
    if !release.is_empty() {
        v.push(PathBuf::from(format!("/boot/System.map-{release}")));
        v.push(PathBuf::from(format!("/boot/config-{release}")));
    }
    v
}

fn avml_has_subcommands(avml: &Path) -> bool {
    Command::new(avml)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .map(|o| {
            let text = String::from_utf8_lossy(&o.stdout);
            text.lines().any(|l| l.trim_start().starts_with("acquire"))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod winpmem_tests {
    #[test]
    fn complete_run_with_exit_1_is_accepted() {
        let log = "Will generate a RAW image\nCR3: 0x00001AE002\n 6 memory ranges:\nmax_physical_memory_ 0x120000000\nAcquitision mode PTE Remapping\n88% 0x100000000\nThe system time is: 01:08:42\nDriver Unloaded.\n";
        assert!(super::winpmem_completed(log, 0x120000000));
        assert!(!super::winpmem_completed(log, 0x100000000));
        assert!(!super::winpmem_completed("max_physical_memory_ 0x120000000\n50%\n", 0x120000000));
    }
}
