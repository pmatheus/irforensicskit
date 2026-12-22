//! `irkit`: live-response collection from a USB stick.
//!
//! Built for people and for agents: every command takes `--json`, `plan` is a
//! side-effect-free dry run, `collect` never prompts when `--yes` is given, and
//! exit codes are stable (see `ExitCode`).

mod tui;

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use irkit_core::{collect, plan, system, Catalog, CollectOptions, Event, Os};

/// Stable exit codes.
#[repr(u8)]
#[derive(Clone, Copy)]
enum ExitCode {
    Ok = 0,
    Failure = 1,
    /// Collection finished but some items failed (see manifest.json).
    PartialErrors = 2,
    /// Refused before starting: no space, no confirmation, bad selection.
    Refused = 3,
    Cancelled = 4,
}

#[derive(Parser)]
#[command(name = "irkit", version, about = "Live-response triage and memory collection")]
struct Cli {
    /// Folder with artifact definitions (default: `artifacts/` next to the binary).
    #[arg(long = "artifacts", global = true, value_name = "DIR")]
    catalog: Option<PathBuf>,
    /// Folder with memory tools (default: `tools/` next to the binary).
    #[arg(long, global = true)]
    tools: Option<PathBuf>,
    /// Machine-readable output (JSON; NDJSON events for `collect`).
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Clone)]
enum Cmd {
    /// List artifacts and profiles for this OS (or all with --all-os).
    List {
        #[arg(long)]
        all_os: bool,
    },
    /// Show the full description of an artifact or profile.
    Show { id: String },
    /// Dry run: files, sizes, memory size and free space at the destination.
    Plan(SelectArgs),
    /// Collect memory, live state and files into the destination.
    Collect {
        #[command(flatten)]
        sel: SelectArgs,
        /// Case identifier used in the output folder name.
        #[arg(long, default_value = "case")]
        case: String,
        /// Name of the person collecting, stored in the manifest.
        #[arg(long)]
        examiner: Option<String>,
        /// Do not ask for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Start even if the plan says the destination is too small.
        #[arg(long)]
        ignore_space: bool,
        #[command(flatten)]
        pack: PackArgs,
    },
    /// Re-read a collection (folder or packed archive) and compare every
    /// file with the manifest. Exit code 0 only when nothing is missing or different.
    Verify {
        /// The collection folder, or the `.zip` made by `--pack` / `irkit pack`.
        path: PathBuf,
        /// File whose first line is the password of an encrypted archive.
        #[arg(long, value_name = "FILE")]
        password_file: Option<PathBuf>,
    },
    /// Close a collection folder into one zip archive, checked against the
    /// manifest before the folder is removed.
    Pack {
        /// The collection folder.
        dir: PathBuf,
        #[command(flatten)]
        pack: PackArgs,
    },
    /// Write `report.html` again from the manifest of a collection folder.
    Report {
        /// The collection folder.
        dir: PathBuf,
    },
    /// Interactive terminal UI (works over SSH and on Server Core).
    Tui,
    /// Convert KapeFiles `.tkape` targets into an irkit YAML catalog.
    ImportKape {
        /// The `Targets` folder of a KapeFiles checkout.
        targets: PathBuf,
        #[arg(long, default_value = "artifacts/windows/kapefiles.yaml")]
        out: PathBuf,
    },
}

#[derive(Args, Clone, Default)]
struct PackArgs {
    /// Close the collection into one zip archive (`<folder>.zip`) and remove the folder.
    #[arg(long)]
    pack: bool,
    /// Pack and encrypt with AES-256. The password comes from --password-file,
    /// the IRKIT_PASSWORD environment variable, or a prompt: never from the
    /// command line, which the collection itself records.
    #[arg(long)]
    encrypt: bool,
    /// File whose first line is the password (implies --encrypt).
    #[arg(long, value_name = "FILE")]
    password_file: Option<PathBuf>,
    /// Keep the folder beside the archive.
    #[arg(long)]
    keep_folder: bool,
}

impl PackArgs {
    fn wanted(&self) -> bool {
        self.pack || self.encrypt || self.password_file.is_some()
    }

    /// `None` when no archive was asked for. The password is settled here,
    /// before anything is collected.
    fn options(&self) -> Result<Option<irkit_core::pack::PackOptions>> {
        if !self.wanted() {
            return Ok(None);
        }
        let password = if self.encrypt || self.password_file.is_some() {
            Some(password(self.password_file.as_deref(), true)?.context(
                "--encrypt needs a password: use --password-file, set IRKIT_PASSWORD, or run in a terminal to be asked",
            )?)
        } else {
            None
        };
        Ok(Some(irkit_core::pack::PackOptions { password, keep_folder: self.keep_folder }))
    }
}

/// The password for an archive: a file, the environment, or a prompt without
/// echo when there is a terminal. `confirm` asks twice (for a new archive).
fn password(file: Option<&std::path::Path>, confirm: bool) -> Result<Option<String>> {
    if let Some(f) = file {
        let text = std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?;
        let line = text.lines().next().unwrap_or("").trim_end_matches('\r').to_string();
        if line.is_empty() {
            bail!("{} has no password on its first line", f.display());
        }
        return Ok(Some(line));
    }
    if let Ok(p) = std::env::var("IRKIT_PASSWORD") {
        if !p.is_empty() {
            return Ok(Some(p));
        }
    }
    if !irkit_core::system::interactive_console() {
        return Ok(None);
    }
    let first = rpassword::prompt_password("Archive password: ")?;
    if first.is_empty() {
        return Ok(None);
    }
    if confirm && rpassword::prompt_password("Again: ")? != first {
        bail!("the two passwords are different");
    }
    Ok(Some(first))
}

#[derive(Args, Clone)]
struct SelectArgs {
    /// Profile id (see `irkit list`).
    #[arg(long, short = 'p')]
    profile: Option<String>,
    /// Extra artifact ids; repeat or separate with commas.
    #[arg(long = "artifact", short = 'a', value_delimiter = ',')]
    artifacts: Vec<String>,
    /// Acquire physical memory (overrides the profile).
    #[arg(long, conflicts_with = "no_memory")]
    memory: bool,
    /// Skip memory even if the profile includes it.
    #[arg(long)]
    no_memory: bool,
    /// Windows: also look up the selection in every volume shadow copy and
    /// keep the earlier versions that differ (same as `-a win.shadow_copies`).
    #[arg(long)]
    vss: bool,
    /// Where to write the evidence (default: `evidencias/` next to the binary).
    #[arg(long, short = 'd')]
    dest: Option<PathBuf>,
}

fn main() {
    // Piping into `head` or `grep -q` must end quietly, not panic.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::Failure
        }
    };
    std::process::exit(code as i32);
}

fn load_catalog(cli: &Cli) -> Result<Catalog> {
    let dir = match &cli.catalog {
        Some(d) => d.clone(),
        None => irkit_core::find_resource_dir("artifacts")
            .context("artifacts folder not found next to the binary; pass --artifacts")?,
    };
    Catalog::load_dir(&dir)
}

fn tools_dir(cli: &Cli) -> PathBuf {
    cli.tools.clone().or_else(|| irkit_core::find_resource_dir("tools")).unwrap_or_else(|| PathBuf::from("tools"))
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd.clone() {
        None | Some(Cmd::Tui) => {
            let cat = load_catalog(&cli)?;
            tui::run(cat, tools_dir(&cli))?;
            Ok(ExitCode::Ok)
        }
        Some(Cmd::List { all_os }) => {
            let cat = load_catalog(&cli)?;
            let os = Os::current();
            let arts: Vec<_> = cat.artifacts.iter().filter(|a| all_os || a.os.contains(&os)).collect();
            if cli.json {
                let v = serde_json::json!({ "os": os, "artifacts": arts, "profiles": cat.profiles });
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                println!("Presets:");
                // names and summaries as they apply to this operating system
                let mem_here = os != Os::Macos;
                for p in cat.profiles.iter().filter(|p| p.featured_on(os)) {
                    let mem = if p.memory && mem_here { " [+memory]" } else { "" };
                    println!("  {:<22} {} - {}{mem}", p.id, p.name_for(os), p.summary_for(os).unwrap_or(""));
                }
                println!("\nOther profiles:");
                for p in cat.profiles.iter().filter(|p| !p.featured_on(os) && (all_os || cat.profile_applies(&p.id, os))) {
                    let mem = if p.memory && mem_here { " [+memory]" } else { "" };
                    println!("  {:<30} {}{mem}", p.id, p.name_for(os));
                }
                let mut last = "";
                for a in arts {
                    if a.category != last {
                        println!("\n{}:", a.category);
                        last = &a.category;
                    }
                    let def = if a.default { "*" } else { " " };
                    println!("  {def} {:<26} {}", a.id, a.description);
                }
                println!("\n(* = selected by default)  `irkit show <id>` for details");
            }
            Ok(ExitCode::Ok)
        }
        Some(Cmd::Show { id }) => {
            let cat = load_catalog(&cli)?;
            if let Some(a) = cat.artifact(&id) {
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(a)?);
                } else {
                    println!("{} ({})\n{}\n\n{}\n", a.name, a.id, a.description, a.details.trim());
                    for s in &a.sources {
                        let r = if s.recursive { " (recursive)" } else { "" };
                        println!("  {}  {}{r}", s.path, s.mask);
                    }
                }
            } else if let Some(p) = cat.profile(&id) {
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(p)?);
                } else {
                    println!(
                        "{} ({})\n{}\nmemory: {}\nartifacts: {}",
                        p.name,
                        p.id,
                        p.description.trim(),
                        p.memory,
                        cat.profile_artifacts(&p.id)?.join(", ")
                    );
                }
            } else {
                bail!("no artifact or profile `{id}`");
            }
            Ok(ExitCode::Ok)
        }
        Some(Cmd::Plan(sel)) => {
            let cat = load_catalog(&cli)?;
            let (selection, dest) = resolve(&cat, &sel)?;
            let p = plan::build(&cat, &selection, &dest, None);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "selection": selection, "plan": p }))?);
            } else {
                print_plan(&p);
            }
            Ok(if p.fits == Some(false) { ExitCode::Refused } else { ExitCode::Ok })
        }
        Some(Cmd::Collect { sel, case, examiner, yes, ignore_space, pack }) => {
            let cat = load_catalog(&cli)?;
            let (selection, dest) = resolve(&cat, &sel)?;
            let pack = match pack.options() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("refusing: {e:#}");
                    return Ok(ExitCode::Refused);
                }
            };
            if selection.artifacts.is_empty() && !selection.memory {
                eprintln!("nothing selected");
                return Ok(ExitCode::Refused);
            }
            let p = plan::build(&cat, &selection, &dest, None);
            if !cli.json {
                print_plan(&p);
                if pack.is_some() {
                    println!("  ! packing needs free space for the archive too: up to the size of the collection again");
                }
            }
            if p.fits == Some(false) && !ignore_space {
                eprintln!("refusing: destination too small (use --ignore-space to try anyway)");
                return Ok(ExitCode::Refused);
            }
            if !yes {
                if !irkit_core::system::interactive_console() {
                    eprintln!("refusing: no interactive terminal (pipe, service or WinRM) and --yes not given");
                    return Ok(ExitCode::Refused);
                }
                eprint!("Start collection into {}? [y/N] ", dest.display());
                std::io::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "s" | "S" | "yes" | "sim") {
                    return Ok(ExitCode::Refused);
                }
            }
            let opts = CollectOptions { dest, case, examiner, tools_dir: tools_dir(&cli), pack };
            let cancel = AtomicBool::new(false);
            let json = cli.json;
            let mut result = (0usize, false);
            collect::run(&cat, &selection, &p, &opts, &cancel, |e| {
                if let Event::Finished { errors, cancelled, .. } = e {
                    result = (*errors, *cancelled);
                }
                if json {
                    println!("{}", serde_json::to_string(e).unwrap_or_default());
                } else {
                    print_event(e);
                }
            })?;
            Ok(match result {
                (_, true) => ExitCode::Cancelled,
                (0, _) => ExitCode::Ok,
                _ => ExitCode::PartialErrors,
            })
        }
        Some(Cmd::Verify { path, password_file }) => {
            use irkit_core::verify::{self, Store};
            // An archive that is not encrypted opens without a password; the
            // prompt only appears when one is really needed.
            let mut store = match Store::open(&path, None) {
                Ok(s) => s,
                Err(e) if format!("{e:#}").contains("password is needed") => {
                    let pw = password(password_file.as_deref(), false)?
                        .context("the archive is encrypted: use --password-file, IRKIT_PASSWORD, or a terminal")?;
                    Store::open(&path, Some(&pw))?
                }
                Err(e) => return Err(e),
            };
            let json = cli.json;
            let mut last = std::time::Instant::now();
            let v = verify::verify(&mut store, &path, |done, total, name| {
                if !json && !name.is_empty() && last.elapsed().as_millis() >= 500 {
                    last = std::time::Instant::now();
                    let pct = (done * 100).checked_div(total).unwrap_or(0);
                    eprint!("\r  {pct:>3}%  {:<60.60}", name);
                    let _ = std::io::stderr().flush();
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "passed": v.passed(), "result": v }))?);
            } else {
                eprint!("\r{:<70}\r", "");
                print_verification(&v);
            }
            Ok(if v.passed() { ExitCode::Ok } else { ExitCode::Failure })
        }
        Some(Cmd::Pack { dir, pack }) => {
            let opts = pack.options()?.unwrap_or_default();
            let json = cli.json;
            let cancel = AtomicBool::new(false);
            let packed = irkit_core::pack::pack(&dir, &opts, &cancel, &mut |e| {
                if json {
                    println!("{}", serde_json::to_string(e).unwrap_or_default());
                } else {
                    print_event(e);
                }
            })?;
            if !json {
                println!("{}", packed.archive.display());
            }
            Ok(ExitCode::Ok)
        }
        Some(Cmd::Report { dir }) => {
            let mut store = irkit_core::verify::Store::open(&dir, None)?;
            if store.is_archive() {
                bail!("{} is an archive: the report is already inside it", dir.display());
            }
            let (manifest, sha) = store.manifest()?;
            let out = dir.join("report.html");
            std::fs::write(&out, irkit_core::report::render(&manifest, &sha))
                .with_context(|| format!("writing {}", out.display()))?;
            println!("{}", out.display());
            Ok(ExitCode::Ok)
        }
        Some(Cmd::ImportKape { targets, out }) => {
            let imp = irkit_core::kape::import_dir(&targets)?;
            let header = "# Generated by `irkit import-kape` from KapeFiles targets (https://github.com/EricZimmerman/KapeFiles).\n# Edit descriptions freely; re-running the import overwrites this file.\n";
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::write(&out, format!("{header}{}", serde_norway::to_string(&imp)?))?;
            for s in &imp.skipped {
                eprintln!("skipped: {s}");
            }
            println!(
                "{} artifacts, {} profiles written to {} ({} items skipped)",
                imp.artifacts.len(),
                imp.profiles.len(),
                out.display(),
                imp.skipped.len()
            );
            Ok(ExitCode::Ok)
        }
    }
}

fn resolve(cat: &Catalog, sel: &SelectArgs) -> Result<(irkit_core::Selection, PathBuf)> {
    let mut ids = sel.artifacts.clone();
    if sel.vss {
        ids.push("win.shadow_copies".into());
    }
    let mut s = cat.resolve(Os::current(), sel.profile.as_deref(), &ids)?;
    if sel.memory {
        s.memory = true;
    }
    if sel.no_memory {
        s.memory = false;
    }
    let dest = sel.dest.clone().unwrap_or_else(irkit_core::default_destination);
    Ok((s, dest))
}

fn print_plan(p: &irkit_core::Plan) {
    let h = system::human_bytes;
    println!("Plan:");
    if p.memory {
        println!("  {:<34} {:>10}", "physical memory", h(p.memory_bytes));
    }
    for a in &p.artifacts {
        println!("  {:<34} {:>10}  {} files", a.id, h(a.bytes), a.files);
    }
    let d = &p.destination;
    println!(
        "Total ~{}  ->  {} ({}; {} free)",
        h(p.total_bytes),
        d.path.display(),
        d.file_system.as_deref().unwrap_or("unknown fs"),
        d.free_bytes.map(h).unwrap_or_else(|| "?".into())
    );
    for w in &p.warnings {
        println!("  ! {w}");
    }
}

fn print_verification(v: &irkit_core::verify::Verification) {
    let h = system::human_bytes;
    println!("{} ({})", v.source, if v.archive { "packed archive" } else { "folder" });
    println!("  manifest.json  sha256 {}", v.manifest_sha256);
    match v.manifest_ok {
        Some(true) => println!("  manifest       matches manifest.json.sha256"),
        Some(false) => println!("  manifest       DIFFERENT from manifest.json.sha256"),
        None => println!("  manifest       manifest.json.sha256 is MISSING: the manifest cannot be confirmed"),
    }
    println!("  files          {} of {} match the manifest ({})", v.ok, v.listed, h(v.bytes));
    if v.not_collected > 0 {
        println!("  not collected  {} entries recorded as failed when collecting (reasons in the manifest)", v.not_collected);
    }
    let show = |title: &str, items: &[String]| {
        if items.is_empty() {
            return;
        }
        println!("  {title}: {}", items.len());
        for i in items.iter().take(20) {
            println!("    {i}");
        }
        if items.len() > 20 {
            println!("    ... {} more (use --json for all)", items.len() - 20);
        }
    };
    show("MISSING", &v.missing);
    let changed: Vec<String> = v
        .changed
        .iter()
        .map(|c| format!("{} ({} bytes, expected {}; sha256 {})", c.path, c.found_size, c.expected_size, c.found_sha256))
        .collect();
    show("DIFFERENT", &changed);
    let unreadable: Vec<String> = v.unreadable.iter().map(|(p, e)| format!("{p}: {e}")).collect();
    show("UNREADABLE", &unreadable);
    show("stored without a hash (size checked only)", &v.no_hash);
    show("not listed in the manifest", &v.unlisted);
    println!("{}", if v.passed() { "OK: the collection matches its manifest" } else { "FAILED: the collection does not match its manifest" });
}

fn print_event(e: &Event) {
    match e {
        Event::Started { output_dir } => eprintln!("-> writing to {}", output_dir.display()),
        Event::Phase { name } => eprintln!("== {name}"),
        Event::Progress { .. } => {}
        Event::Info { message } => eprintln!("  {message}"),
        Event::Warning { message } => eprintln!("  warn: {message}"),
        Event::Error { message } => eprintln!("  ERROR: {message}"),
        Event::Finished { output_dir, files, errors, bytes, cancelled } => {
            let c = if *cancelled { " (cancelled)" } else { "" };
            eprintln!(
                "done{c}: {files} items, {}, {errors} errors -> {}",
                system::human_bytes(*bytes),
                output_dir.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_list_and_catalog_dir_do_not_clash() {
        let cli = Cli::try_parse_from([
            "irkit", "--artifacts", "/x", "collect", "-p", "sans", "-a", "a.b,c.d", "--no-memory", "-d", "/out", "-y",
        ])
        .unwrap();
        assert_eq!(cli.catalog.as_deref(), Some(std::path::Path::new("/x")));
        let Some(Cmd::Collect { sel, .. }) = cli.cmd else { panic!("not collect") };
        assert_eq!(sel.artifacts, vec!["a.b".to_string(), "c.d".to_string()]);
    }
}
