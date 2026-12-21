//! Import KAPE target definitions (`.tkape`, from the public KapeFiles
//! repository, MIT) into the irkit catalog format. KAPE itself is not used.
//!
//! - A `.tkape` with its own paths becomes one artifact; each path becomes a
//!   source carrying the target's name and comment.
//! - A compound `.tkape` (entries pointing at other `.tkape` files, such as
//!   `!SANS_Triage`, `!BasicCollection`, `KapeTriage`) becomes a profile listing
//!   every artifact it expands to, recursively.
//! - `# Documentation` links at the end of a file become `references`.
//! - Files under `!Disabled` and `!Local` are ignored, as KAPE does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::catalog::{Artifact, Os, Profile, Source};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TkapeFile {
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    targets: Vec<TkapeTarget>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TkapeTarget {
    #[serde(default)]
    name: String,
    #[serde(default)]
    category: String,
    path: String,
    #[serde(default)]
    file_mask: Option<String>,
    #[serde(default)]
    recursive: Option<bool>,
    #[serde(default)]
    comment: Option<String>,
}

struct Parsed {
    file: TkapeFile,
    folder: String,
    references: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct Imported {
    pub artifacts: Vec<Artifact>,
    pub profiles: Vec<Profile>,
    #[serde(skip)]
    pub skipped: Vec<String>,
}

/// `!SANS_Triage` -> `kape.sans_triage`.
pub fn artifact_id(stem: &str) -> String {
    let slug: String = stem
        .trim_start_matches('!')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect();
    format!("kape.{slug}")
}

fn is_ref(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".tkape")
}

fn ref_stem(path: &str) -> String {
    path[..path.len() - ".tkape".len()].to_string()
}

fn documentation_links(text: &str) -> Vec<String> {
    let mut in_docs = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.to_ascii_lowercase().starts_with("# documentation") {
            in_docs = true;
            continue;
        }
        if in_docs {
            if let Some(rest) = l.strip_prefix('#') {
                let rest = rest.trim();
                if rest.starts_with("http://") || rest.starts_with("https://") {
                    out.push(rest.to_string());
                }
            }
        }
    }
    out
}

/// Read every `.tkape` below `dir` (typically `KapeFiles/Targets`).
pub fn import_dir(dir: &Path) -> Result<Imported> {
    let mut parsed: BTreeMap<String, Parsed> = BTreeMap::new();
    let mut skipped = Vec::new();
    let walker = walkdir::WalkDir::new(dir).into_iter().filter_entry(|e| {
        let n = e.file_name().to_string_lossy();
        !(e.file_type().is_dir() && (n.eq_ignore_ascii_case("!Disabled") || n.eq_ignore_ascii_case("!Local")))
    });
    for entry in walker.filter_map(|e| e.ok()) {
        let p = entry.path();
        if !entry.file_type().is_file() || p.extension().and_then(|e| e.to_str()) != Some("tkape") {
            continue;
        }
        let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let folder = p
            .parent()
            .and_then(|d| d.strip_prefix(dir).ok())
            .and_then(|r| r.components().next())
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .unwrap_or_default();
        let text = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
        match serde_norway::from_str::<TkapeFile>(&text) {
            Ok(file) => {
                parsed.insert(stem, Parsed { file, folder, references: documentation_links(&text) });
            }
            Err(e) => skipped.push(format!("{}: {e}", p.display())),
        }
    }

    let lower: HashMap<String, String> = parsed.keys().map(|k| (k.to_ascii_lowercase(), k.clone())).collect();
    let mut out = Imported { skipped, ..Default::default() };

    for (stem, p) in &parsed {
        let f = &p.file;
        let mut sources = Vec::new();
        let mut has_refs = false;
        for t in &f.targets {
            if is_ref(&t.path) {
                has_refs = true;
                continue;
            }
            sources.push(Source {
                path: t.path.clone(),
                mask: t.file_mask.clone().unwrap_or_else(|| "*".into()),
                recursive: t.recursive.unwrap_or(false),
                max_age_days: None,
                label: (!t.name.is_empty()).then(|| t.name.clone()),
                comment: t.comment.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string),
            });
        }
        let category = f
            .targets
            .iter()
            .find(|t| !t.category.is_empty() && !is_ref(&t.path))
            .map(|t| t.category.clone())
            .unwrap_or_else(|| p.folder.clone());
        if !sources.is_empty() {
            let mut details = String::new();
            if !f.author.is_empty() {
                details.push_str(&format!("KapeFiles target `{stem}` by {}.", f.author));
            }
            out.artifacts.push(Artifact {
                id: artifact_id(stem),
                name: stem.trim_start_matches('!').replace('_', " "),
                category: humanize_category(&category),
                os: vec![Os::Windows],
                description: f.description.clone(),
                details,
                default: false,
                sources,
                live: None,
                commands: Vec::new(),
                scan: None,
                shadow_copies: false,
                references: p.references.clone(),
                origin: Some("KapeFiles".into()),
            });
        }
        if has_refs {
            out.profiles.push(Profile {
                id: artifact_id(stem),
                name: format!("{} (KAPE)", stem.trim_start_matches('!').replace('_', " ")),
                description: f.description.clone(),
                memory: false,
                artifacts: Vec::new(),
                include: Vec::new(),
                featured: false,
                summary: None,
                os_text: Default::default(),
            });
        }
    }

    // Flatten compound targets now that every artifact id is known.
    let artifact_ids: HashSet<String> = out.artifacts.iter().map(|a| a.id.clone()).collect();
    for prof in &mut out.profiles {
        let root = parsed
            .keys()
            .find(|k| artifact_id(k) == prof.id)
            .cloned()
            .unwrap_or_default();
        let mut ids = Vec::new();
        let mut stack = vec![root];
        let mut visited = HashSet::new();
        while let Some(name) = stack.pop() {
            let Some(real) = lower.get(&name.to_ascii_lowercase()) else {
                out.skipped.push(format!("{}: references missing `{name}.tkape`", prof.name));
                continue;
            };
            if !visited.insert(real.clone()) {
                continue;
            }
            let id = artifact_id(real);
            if artifact_ids.contains(&id) && !ids.contains(&id) {
                ids.push(id);
            }
            // push in reverse so the expansion keeps file order
            for t in parsed[real].file.targets.iter().rev() {
                if is_ref(&t.path) {
                    stack.push(ref_stem(&t.path));
                }
            }
        }
        prof.artifacts = ids;
    }
    out.profiles.retain(|p| !p.artifacts.is_empty());
    for p in &mut out.profiles {
        if artifact_ids.contains(&p.id) {
            p.id.push_str(".all");
        }
    }
    Ok(out)
}

/// `EventLogs` -> `Event logs`, `WindowsLogs` -> `Windows logs`.
fn humanize_category(c: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = c.chars().collect();
    for (i, ch) in chars.iter().enumerate() {
        if i > 0 && ch.is_uppercase() && chars[i - 1].is_lowercase() {
            out.push(' ');
            out.extend(ch.to_lowercase());
        } else {
            out.push(*ch);
        }
    }
    out.replace('_', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_simple_compound_and_bang_targets() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("Windows")).unwrap();
        std::fs::create_dir_all(d.path().join("Compound")).unwrap();
        std::fs::create_dir_all(d.path().join("!Disabled")).unwrap();
        std::fs::write(
            d.path().join("Windows/EventLogs.tkape"),
            "Description: Event logs\nAuthor: X\nTargets:\n  -\n    Name: Event logs\n    Category: EventLogs\n    Path: C:\\Windows\\System32\\winevt\\logs\\\n    FileMask: '*.evtx'\n    Comment: The main log\n\n# Documentation\n# https://example.org/evtx\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("Compound/!SANS_Triage.tkape"),
            "Description: SANS\nTargets:\n  -\n    Name: Ev\n    Category: EventLogs\n    Path: EventLogs.tkape\n",
        )
        .unwrap();
        std::fs::write(d.path().join("!Disabled/Old.tkape"), "Description: x\nTargets:\n  -\n    Name: a\n    Path: C:\\x\\\n").unwrap();
        let imp = import_dir(d.path()).unwrap();
        assert_eq!(imp.artifacts.len(), 1);
        let a = &imp.artifacts[0];
        assert_eq!(a.id, "kape.eventlogs");
        assert_eq!(a.category, "Event logs");
        assert_eq!(a.sources[0].mask, "*.evtx");
        assert_eq!(a.sources[0].comment.as_deref(), Some("The main log"));
        assert_eq!(a.references, vec!["https://example.org/evtx"]);
        assert_eq!(imp.profiles.len(), 1);
        assert_eq!(imp.profiles[0].id, "kape.sans_triage");
        assert_eq!(imp.profiles[0].artifacts, vec!["kape.eventlogs"]);
    }
}
