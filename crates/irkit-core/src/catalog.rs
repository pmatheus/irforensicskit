//! Artifact catalog: what can be collected, described for humans and agents.
//!
//! Definitions live in YAML files under `artifacts/`. A file may hold a list of
//! `artifacts`, a list of `profiles`, or both:
//!
//! ```yaml
//! artifacts:
//!   - id: win.evtx
//!     name: Windows event logs
//!     category: Event logs
//!     os: [windows]
//!     description: One line shown next to the toggle.
//!     details: |
//!       Longer text: what the files contain, what questions they answer,
//!       typical size, caveats.
//!     default: true
//!     sources:
//!       - path: C:\Windows\System32\winevt\Logs\
//!         mask: "*.evtx"
//! profiles:
//!   - id: triage
//!     name: Quick triage
//!     description: ...
//!     memory: true
//!     artifacts: [win.evtx]
//! ```
//!
//! Path tokens: `%user%` matches every user folder name (KAPE convention),
//! any other `%VAR%` is read from the environment, and on Windows a leading
//! `C:` is replaced by the system drive.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Windows,
    Linux,
    Macos,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::Macos => "macos",
        }
    }
}

/// Built-in collectors that read live system state through native APIs
/// instead of copying files or calling the host's own binaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveCollector {
    SystemInfo,
    Processes,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Source {
    /// Directory (or file) to collect. Wildcards allowed in any component.
    pub path: String,
    /// File-name pattern applied inside `path` when it is a directory.
    #[serde(default = "default_mask")]
    pub mask: String,
    #[serde(default)]
    pub recursive: bool,
    /// Only files modified in the last N days (by modification time), to keep
    /// fast-growing folders such as AI agent transcripts to a useful size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<u32>,
    /// Short label for this source, shown under the artifact (KAPE target name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Why this source matters or caveats (KAPE target comment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

fn default_mask() -> String {
    "*".to_string()
}

/// Kinds of executable content recognised by their first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecKind {
    /// Windows PE (`MZ`): exe, dll, sys, scr, cpl...
    Pe,
    /// Linux/Unix ELF.
    Elf,
    /// macOS Mach-O, including universal binaries.
    Macho,
    /// Text file starting with `#!`.
    Script,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BinaryScan {
    /// Folders to walk recursively (same tokens as `sources.path`).
    pub roots: Vec<String>,
    pub kinds: Vec<ExecKind>,
    /// Files larger than this are listed without fuzzy hashes and not copied.
    #[serde(default = "default_max_size_mb")]
    pub max_size_mb: u64,
    /// Store the files too (deduplicated by SHA-256), not only their hashes.
    #[serde(default)]
    pub copy: bool,
    /// Path fragments to skip, e.g. `\\WinSxS\\`.
    #[serde(default)]
    pub exclude: Vec<String>,
}

fn default_max_size_mb() -> u64 {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub name: String,
    pub category: String,
    pub os: Vec<Os>,
    pub description: String,
    #[serde(default)]
    pub details: String,
    /// Pre-selected when no profile is chosen.
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveCollector>,
    /// Commands run on the live system; their output is stored under `live/<id>/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<crate::commands::LiveCommand>,
    /// Executable scan: hash (and optionally copy) every executable found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan: Option<BinaryScan>,
    /// Repeat the file sources of every selected artifact on each existing
    /// volume shadow copy and keep the versions that differ (Windows).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shadow_copies: bool,
    /// Documentation links for analysts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    /// Where the definition came from (`irkit`, `KapeFiles`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Acquire physical memory before anything else.
    #[serde(default)]
    pub memory: bool,
    #[serde(default)]
    pub artifacts: Vec<String>,
    /// Other profiles whose artifacts are added (e.g. a KAPE compound target).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Shown as a preset card in the GUI/TUI, in file order.
    #[serde(default)]
    pub featured: bool,
    /// One-line summary of what you get, for the preset card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Card text per operating system (`windows`, `linux`, `macos`), for when
    /// the general text names things that system does not have.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub os_text: BTreeMap<String, ProfileText>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileText {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Not a preset card on this system (still usable by id).
    #[serde(default)]
    pub hide: bool,
}

impl Profile {
    fn text(&self, os: Os) -> Option<&ProfileText> {
        self.os_text.get(os.as_str())
    }

    /// Name to show on `os`.
    pub fn name_for(&self, os: Os) -> &str {
        self.text(os).and_then(|t| t.name.as_deref()).unwrap_or(&self.name)
    }

    /// Card summary to show on `os`.
    pub fn summary_for(&self, os: Os) -> Option<&str> {
        self.text(os).and_then(|t| t.summary.as_deref()).or(self.summary.as_deref())
    }

    /// Whether this profile is a preset card on `os`.
    pub fn featured_on(&self, os: Os) -> bool {
        self.featured && !self.text(os).is_some_and(|t| t.hide)
    }
}

#[derive(Debug, Default, Deserialize)]
struct CatalogFile {
    #[serde(default)]
    artifacts: Vec<Artifact>,
    #[serde(default)]
    profiles: Vec<Profile>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Catalog {
    pub artifacts: Vec<Artifact>,
    pub profiles: Vec<Profile>,
}

impl Catalog {
    /// Load every `*.yaml` / `*.yml` below `dir`.
    pub fn load_dir(dir: &Path) -> Result<Catalog> {
        let mut files: Vec<PathBuf> = walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path())
            .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("yaml" | "yml")))
            .collect();
        files.sort();
        if files.is_empty() {
            bail!("no artifact definitions (*.yaml) found in {}", dir.display());
        }
        let mut cat = Catalog::default();
        for f in files {
            let text = std::fs::read_to_string(&f).with_context(|| format!("reading {}", f.display()))?;
            cat.merge_yaml(&text).with_context(|| format!("parsing {}", f.display()))?;
        }
        cat.validate()?;
        Ok(cat)
    }

    pub fn merge_yaml(&mut self, text: &str) -> Result<()> {
        let file: CatalogFile = serde_norway::from_str(text)?;
        self.artifacts.extend(file.artifacts);
        self.profiles.extend(file.profiles);
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        let mut seen = HashSet::new();
        for a in &self.artifacts {
            if !seen.insert(a.id.as_str()) {
                bail!("duplicate artifact id `{}`", a.id);
            }
            if a.sources.is_empty() && a.live.is_none() && a.scan.is_none() && a.commands.is_empty() && !a.shadow_copies {
                bail!("artifact `{}` has no sources, live collector, commands or scan", a.id);
            }
        }
        let mut pseen = HashSet::new();
        for p in &self.profiles {
            if !pseen.insert(p.id.as_str()) {
                bail!("duplicate profile id `{}`", p.id);
            }
            for id in &p.artifacts {
                if !seen.contains(id.as_str()) {
                    bail!("profile `{}` references unknown artifact `{}`", p.id, id);
                }
            }
        }
        for p in &self.profiles {
            for inc in &p.include {
                if !pseen.contains(inc.as_str()) {
                    bail!("profile `{}` includes unknown profile `{}`", p.id, inc);
                }
            }
            self.profile_artifacts(&p.id)?;
        }
        Ok(())
    }

    /// Artifact ids of a profile with its includes expanded, in order, without duplicates.
    pub fn profile_artifacts(&self, id: &str) -> Result<Vec<String>> {
        fn walk(cat: &Catalog, id: &str, stack: &mut Vec<String>, out: &mut Vec<String>) -> Result<()> {
            if stack.iter().any(|s| s == id) {
                bail!("profile include cycle: {} -> {id}", stack.join(" -> "));
            }
            let p = cat.profile(id).with_context(|| format!("unknown profile `{id}`"))?;
            stack.push(id.to_string());
            for inc in &p.include {
                walk(cat, inc, stack, out)?;
            }
            out.extend(p.artifacts.iter().cloned());
            stack.pop();
            Ok(())
        }
        let mut out = Vec::new();
        walk(self, id, &mut Vec::new(), &mut out)?;
        let mut seen = HashSet::new();
        out.retain(|i| seen.insert(i.clone()));
        Ok(out)
    }

    pub fn artifact(&self, id: &str) -> Option<&Artifact> {
        self.artifacts.iter().find(|a| a.id == id)
    }

    /// Whether a profile collects anything on `os` (a KAPE target does nothing on Linux).
    pub fn profile_applies(&self, id: &str, os: Os) -> bool {
        let has_artifacts = self
            .profile_artifacts(id)
            .map(|ids| ids.iter().any(|a| self.artifact(a).is_some_and(|a| a.os.contains(&os))))
            .unwrap_or(false);
        has_artifacts || (os != Os::Macos && self.profile(id).is_some_and(|p| p.memory))
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Artifacts that apply to `os`, in file order.
    pub fn for_os(&self, os: Os) -> impl Iterator<Item = &Artifact> {
        self.artifacts.iter().filter(move |a| a.os.contains(&os))
    }

    /// Artifacts for `os` grouped by category (categories sorted).
    pub fn by_category(&self, os: Os) -> BTreeMap<&str, Vec<&Artifact>> {
        let mut map: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
        for a in self.for_os(os) {
            map.entry(a.category.as_str()).or_default().push(a);
        }
        map
    }

    /// Resolve a selection: profile ids and artifact ids, keeping only those for `os`.
    /// Unknown ids are an error so a typo never silently collects less.
    pub fn resolve(&self, os: Os, profile: Option<&str>, extra: &[String]) -> Result<Selection> {
        let mut ids: Vec<String> = Vec::new();
        let mut memory = false;
        if let Some(pid) = profile {
            let p = self.profile(pid).with_context(|| format!("unknown profile `{pid}`"))?;
            memory = p.memory;
            ids.extend(self.profile_artifacts(pid)?);
        }
        for id in extra {
            if self.artifact(id).is_none() {
                bail!("unknown artifact `{id}`");
            }
            ids.push(id.clone());
        }
        if profile.is_none() && extra.is_empty() {
            ids.extend(self.for_os(os).filter(|a| a.default).map(|a| a.id.clone()));
        }
        let mut seen = HashSet::new();
        ids.retain(|id| seen.insert(id.clone()));
        let applies = |id: &String| self.artifact(id).map(|a| a.os.contains(&os)).unwrap_or(false);
        // Profiles list ids for every OS, so only explicitly requested ids are reported.
        let skipped: Vec<String> = extra.iter().filter(|id| !applies(id)).cloned().collect();
        ids.retain(|id| applies(id));
        Ok(Selection { artifacts: ids, memory, skipped_other_os: skipped })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Selection {
    pub artifacts: Vec<String>,
    pub memory: bool,
    /// Requested ids that exist but do not apply to this OS.
    pub skipped_other_os: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
artifacts:
  - id: a
    name: A
    category: Logs
    os: [windows, linux]
    description: d
    default: true
    sources: [{ path: "/var/log/", mask: "*.log" }]
  - id: b
    name: B
    category: Live
    os: [linux]
    description: d
    live: processes
profiles:
  - id: p
    name: P
    description: d
    memory: true
    artifacts: [a, b]
"#;

    #[test]
    fn parses_and_resolves() {
        let mut c = Catalog::default();
        c.merge_yaml(SAMPLE).unwrap();
        c.validate().unwrap();
        assert_eq!(c.artifacts[0].sources[0].mask, "*.log");
        assert_eq!(c.artifacts[1].live, Some(LiveCollector::Processes));

        let s = c.resolve(Os::Windows, Some("p"), &["b".into()]).unwrap();
        assert!(s.memory);
        assert_eq!(s.artifacts, vec!["a"]);
        assert_eq!(s.skipped_other_os, vec!["b"]);

        let d = c.resolve(Os::Linux, None, &[]).unwrap();
        assert_eq!(d.artifacts, vec!["a"]);
        assert!(!d.memory);
    }

    #[test]
    fn rejects_unknown_reference() {
        let mut c = Catalog::default();
        c.merge_yaml(SAMPLE).unwrap();
        assert!(c.resolve(Os::Linux, None, &["nope".into()]).is_err());
        c.merge_yaml("profiles: [{id: q, name: Q, description: d, artifacts: [zzz]}]").unwrap();
        assert!(c.validate().is_err());
    }
}
