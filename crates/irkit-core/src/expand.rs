//! Turn artifact sources into concrete files on the live system.

use std::path::{Component, Path, PathBuf};

use glob::{MatchOptions, Pattern};

use crate::catalog::Source;

const CASE_INSENSITIVE: bool = cfg!(any(windows, target_os = "macos"));

fn match_opts() -> MatchOptions {
    MatchOptions {
        case_sensitive: !CASE_INSENSITIVE,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    }
}

/// Expand `%user%`, `%VAR%` and the KAPE `C:` convention into a glob pattern
/// with `/` separators.
pub fn expand_tokens(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                if name.eq_ignore_ascii_case("user") || name.eq_ignore_ascii_case("users") {
                    out.push('*');
                } else if let Ok(v) = std::env::var(name) {
                    out.push_str(&v);
                } else {
                    // keep unknown tokens literally so the miss is visible in the plan
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    let mut s = out.replace('\\', "/");
    if cfg!(windows) && s.len() >= 2 && s[..2].eq_ignore_ascii_case("c:") {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        s = format!("{drive}{}", &s[2..]);
    }
    s
}

/// All regular files a source refers to. Symlinks and special files
/// (devices, FIFOs, sockets) are never followed or returned.
pub fn expand_source(src: &Source, exclude: Option<&Path>) -> Vec<PathBuf> {
    expand_pattern(expand_tokens(&src.path), src, exclude)
}

/// [`expand_source`] on another copy of a volume: a source on drive `from`
/// is looked up on drive `to` (where a shadow copy of `from` is mounted).
/// A source on any other drive yields nothing.
pub fn expand_source_on(src: &Source, exclude: Option<&Path>, from: char, to: char) -> Vec<PathBuf> {
    match rebase_drive(&expand_tokens(&src.path), from, to) {
        Some(pattern) => expand_pattern(pattern, src, exclude),
        None => Vec::new(),
    }
}

/// `C:/Users/x` with (`C`, `Z`) -> `Z:/Users/x`; `None` for another drive.
pub fn rebase_drive(path: &str, from: char, to: char) -> Option<String> {
    let b = path.as_bytes();
    (b.len() >= 2 && b[1] == b':' && (b[0] as char).eq_ignore_ascii_case(&from)).then(|| format!("{to}{}", &path[1..]))
}

fn expand_pattern(expanded: String, src: &Source, exclude: Option<&Path>) -> Vec<PathBuf> {
    // A path ending in a separator names folders only: a wildcard such as
    // `C:\Windows\SysWOW64\*\` must not pick up the files next to them.
    let dirs_only = expanded.ends_with(['/', '\\']);
    let mut base = expanded.trim_end_matches(['/', '\\']).to_string();
    if base.is_empty() || base.ends_with(':') {
        base.push('/'); // `/` or a drive root such as `C:/`
    }
    let mask = Mask::new(&src.mask);
    let opts = match_opts();

    let mut roots: Vec<PathBuf> = match glob::glob_with(&base, opts) {
        Ok(paths) => paths.filter_map(|p| p.ok()).collect(),
        Err(_) => vec![PathBuf::from(&base)],
    };
    // NTFS system folders such as `$Extend` may not be visible to the glob walk.
    if roots.is_empty() && cfg!(windows) && !base.contains(['*', '?', '[']) && base.contains('$') {
        roots.push(PathBuf::from(&base));
    }

    let mut files = Vec::new();
    // A folder reached through two wildcard roots is listed once; a set keeps
    // that check cheap on sources with tens of thousands of files.
    let mut listed: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for root in roots {
        // NTFS metadata files and alternate data streams (`$MFT`,
        // `$UsnJrnl:$J`, `$Secure:$SDS`) never show up in a directory listing:
        // a literal mask is tried as a path of its own, read raw if needed.
        if let Mask::Literal(name) = &mask {
            let candidate = root.join(name);
            let is_ntfs_meta = name.starts_with('$') || name.contains(':');
            if cfg!(windows) && is_ntfs_meta {
                // Existence is checked by the raw reader at plan time (size) and copy time.
                files.push(candidate);
                continue;
            }
            if std::fs::symlink_metadata(&candidate).map(|m| m.file_type().is_file()).unwrap_or(false) {
                listed.insert(candidate.clone());
                files.push(candidate);
                if !src.recursive {
                    continue;
                }
            }
        }
        let Ok(meta) = std::fs::symlink_metadata(&root) else { continue };
        if meta.file_type().is_file() {
            // A file named by the path itself; the mask still has to accept it.
            let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if !dirs_only && (src.mask == "*" || mask.matches(&name, opts)) {
                files.push(root);
            }
            continue;
        }
        if !meta.file_type().is_dir() {
            continue;
        }
        let depth = if src.recursive { usize::MAX } else { 1 };
        let walker = walkdir::WalkDir::new(&root)
            .min_depth(1)
            .max_depth(depth)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| exclude.map_or(true, |x| !e.path().starts_with(x)));
        for entry in walker.filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            if entry.depth() == 1 && matches!(mask, Mask::Literal(_)) && !src.recursive {
                continue; // already handled above
            }
            let name = entry.file_name().to_string_lossy();
            if mask.matches(&name, opts) {
                let p = entry.into_path();
                if listed.insert(p.clone()) {
                    files.push(p);
                }
            }
        }
    }
    if let Some(days) = src.max_age_days {
        let window = std::time::Duration::from_secs(u64::from(days) * 86_400);
        let cutoff = std::time::SystemTime::now().checked_sub(window);
        if let Some(cutoff) = cutoff {
            files.retain(|f| {
                std::fs::symlink_metadata(f).and_then(|m| m.modified()).map(|t| t >= cutoff).unwrap_or(true)
            });
        }
    }
    files
}

/// File-name filter: glob (`*.evtx`), KAPE `regex:` pattern, or a literal name.
enum Mask {
    Literal(String),
    Glob(Pattern),
    Regex(regex::Regex),
}

impl Mask {
    fn new(raw: &str) -> Mask {
        if let Some(re) = raw.strip_prefix("regex:").or_else(|| raw.strip_prefix("Regex:")) {
            let built = regex::RegexBuilder::new(re).case_insensitive(CASE_INSENSITIVE).build();
            if let Ok(r) = built {
                return Mask::Regex(r);
            }
        }
        if !raw.contains(['*', '?', '[']) {
            return Mask::Literal(raw.to_string());
        }
        Mask::Glob(Pattern::new(raw).unwrap_or_else(|_| Pattern::new("*").unwrap()))
    }

    fn matches(&self, name: &str, opts: MatchOptions) -> bool {
        match self {
            Mask::Literal(l) => {
                if CASE_INSENSITIVE {
                    l.eq_ignore_ascii_case(name)
                } else {
                    l == name
                }
            }
            Mask::Glob(p) => p.matches_with(name, opts),
            Mask::Regex(r) => r.is_match(name),
        }
    }
}

/// Where a source file lands inside the output `files/` folder:
/// `C:\Windows\x` -> `C/Windows/x`, `/etc/passwd` -> `etc/passwd`.
pub fn relative_dest(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy();
                let cleaned: String = s
                    .trim_start_matches(r"\\?\")
                    .trim_start_matches(r"\\.\")
                    .chars()
                    .map(|ch| if matches!(ch, ':' | '\\' | '/' | '?') { '_' } else { ch })
                    .collect();
                out.push(cleaned.trim_end_matches('_'));
            }
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => out.push("_up_"),
            // `$UsnJrnl:$J` -> `$UsnJrnl_$J`: a colon would create an alternate
            // stream on an NTFS destination and is invalid on FAT/exFAT.
            Component::Normal(n) => out.push(n.to_string_lossy().replace(':', "_")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_only_the_matching_drive() {
        assert_eq!(rebase_drive("C:/Users/*/NTUSER.DAT", 'c', 'Z').as_deref(), Some("Z:/Users/*/NTUSER.DAT"));
        assert_eq!(rebase_drive("D:/data", 'C', 'Z'), None);
        assert_eq!(rebase_drive("/etc/passwd", 'C', 'Z'), None);
    }

    #[test]
    fn user_token_becomes_wildcard() {
        let s = expand_tokens(r"C:\Users\%user%\NTUSER.DAT");
        assert!(s.ends_with("/Users/*/NTUSER.DAT"), "{s}");
    }

    #[test]
    fn unknown_token_kept() {
        assert_eq!(expand_tokens("/x/%IRKIT_NOPE%/y"), "/x/%IRKIT_NOPE%/y");
    }

    #[test]
    fn expands_directory_with_mask_and_recursion() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("u1/logs/sub")).unwrap();
        std::fs::create_dir_all(d.path().join("u2/logs")).unwrap();
        std::fs::write(d.path().join("u1/logs/a.log"), "1").unwrap();
        std::fs::write(d.path().join("u1/logs/sub/b.log"), "2").unwrap();
        std::fs::write(d.path().join("u1/logs/c.txt"), "3").unwrap();
        std::fs::write(d.path().join("u2/logs/d.log"), "4").unwrap();

        let base = format!("{}/%user%/logs/", d.path().display());
        let flat = Source { path: base.clone(), mask: "*.log".into(), recursive: false, ..Default::default() };
        let mut got = expand_source(&flat, None);
        got.sort();
        assert_eq!(got.len(), 2);

        let deep = Source { path: base, mask: "*.log".into(), recursive: true, ..Default::default() };
        assert_eq!(expand_source(&deep, None).len(), 3);

        let excl = d.path().join("u1/logs/sub");
        let deep = Source { path: format!("{}/u1/logs", d.path().display()), mask: "*".into(), recursive: true, ..Default::default() };
        let recent = Source { max_age_days: Some(1), ..deep.clone() };
        // Wildcard folder with a trailing separator: files beside the folders stay out.
        std::fs::write(d.path().join("top.dll"), b"MZ").unwrap();
        let wild = Source { path: format!("{}/*/", d.path().display()), mask: "*.log".into(), ..Default::default() };
        assert!(expand_source(&wild, None).iter().all(|p| p.extension().is_some_and(|e| e == "log")));
        assert_eq!(expand_source(&recent, None).len(), expand_source(&deep, None).len());
        assert_eq!(expand_source(&deep, Some(&excl)).len(), 2);
    }

    #[test]
    fn relative_dest_unix() {
        assert_eq!(relative_dest(Path::new("/etc/passwd")), PathBuf::from("etc/passwd"));
    }
}
