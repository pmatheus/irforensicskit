//! irkit core: artifact catalog, collection planning, file, live-state and
//! memory acquisition. Shared by the CLI/TUI and the GUI.

pub mod binaries;
pub mod catalog;
pub mod collect;
pub mod commands;
pub mod expand;
pub mod kape;
pub mod live;
pub mod memory;
pub mod pack;
pub mod plan;
pub mod raw;
pub mod report;
pub mod shadow;
pub mod system;
pub mod verify;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub use catalog::{Artifact, Catalog, Os, Profile, Selection};
pub use collect::{CollectOptions, Event};
pub use plan::Plan;

pub fn now_utc() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn system_time_utc(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Find a resource folder (`artifacts`, `tools`) the way the USB stick is laid
/// out: next to the executable, one level up, then the current directory
/// (development checkout).
pub fn find_resource_dir(name: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            candidates.push(dir.join("..").join(name));
            // target/<profile>/ or target/<triple>/<profile>/ in a dev checkout
            candidates.push(dir.join("../..").join(name));
            candidates.push(dir.join("../../..").join(name));
            // macOS: <stick>/macos/irkit.app/Contents/MacOS/irkit-gui
            candidates.push(dir.join("../../../..").join(name));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(name));
    }
    candidates.into_iter().find(|p| p.is_dir()).map(|p| p.canonicalize().map(|c| simplify_path(&c)).unwrap_or(p))
}

/// Default destination: `evidencias/` at the root of the stick, i.e. beside the
/// `artifacts/` folder the binary uses (or beside the binary as a fallback).
pub fn default_destination() -> PathBuf {
    let p = if let Some(root) = find_resource_dir("artifacts").and_then(|a| a.parent().map(Path::to_path_buf)) {
        root.join("evidencias")
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("evidencias")
    };
    simplify_path(&p)
}

/// `\\?\D:\x` -> `D:\x` (the verbatim form `canonicalize` returns on Windows),
/// so paths shown to people and passed to tools look normal.
pub fn simplify_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    p.to_path_buf()
}
