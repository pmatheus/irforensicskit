//! irkit GUI. Uses Slint's software renderer, so it opens on VMs without a
//! GPU, over RDP and on old Windows Server builds without OpenGL drivers.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use irkit_core::{collect, plan, system, Artifact, Catalog, CollectOptions, Event, Os, Selection};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

slint::include_modules!();

/// Preset shown first; the user changes it with one click.
const START_PRESET: &str = "basic";

struct Item {
    id: String,
    name: String,
    badge: &'static str,
    haystack: String,
    checked: bool,
    estimate: Option<(usize, u64)>,
}

struct Group {
    name: String,
    items: Vec<usize>,
    collapsed: bool,
}

struct State {
    items: Vec<Item>,
    groups: Vec<Group>,
    search: String,
    only_selected: bool,
    /// Featured profiles (cards) and the rest (combo box), by profile id.
    featured: Vec<String>,
    others: Vec<String>,
}

impl State {
    fn visible(&self, i: usize) -> bool {
        let it = &self.items[i];
        if self.only_selected && !it.checked {
            return false;
        }
        if self.search.is_empty() {
            return true;
        }
        self.search.split_whitespace().all(|w| it.haystack.contains(w))
    }

    fn rows(&self) -> Vec<ArtifactRow> {
        let filtering = !self.search.is_empty() || self.only_selected;
        let mut rows = Vec::new();
        for (gi, g) in self.groups.iter().enumerate() {
            let shown: Vec<usize> = g.items.iter().copied().filter(|&i| self.visible(i)).collect();
            if shown.is_empty() {
                continue;
            }
            let checked = g.items.iter().filter(|&&i| self.items[i].checked).count();
            let collapsed = g.collapsed && !filtering;
            rows.push(ArtifactRow {
                key: -(gi as i32) - 1,
                header: true,
                collapsed,
                name: g.name.as_str().into(),
                count: format!("{checked}/{}", g.items.len()).into(),
                state: if checked == 0 { 0 } else if checked == g.items.len() { 1 } else { 2 },
                ..Default::default()
            });
            if collapsed {
                continue;
            }
            for i in shown {
                let it = &self.items[i];
                rows.push(ArtifactRow {
                    key: i as i32,
                    header: false,
                    name: it.name.as_str().into(),
                    badge: it.badge.into(),
                    size: it.estimate.map(|(f, b)| size_text(f, b)).unwrap_or_default().into(),
                    state: i32::from(it.checked),
                    ..Default::default()
                });
            }
        }
        rows
    }

    fn summary(&self) -> String {
        let n = self.items.iter().filter(|i| i.checked).count();
        format!("{n} of {} selected", self.items.len())
    }

    fn selection(&self, memory: bool) -> Selection {
        Selection {
            artifacts: self.items.iter().filter(|i| i.checked).map(|i| i.id.clone()).collect(),
            memory,
            skipped_other_os: Vec::new(),
        }
    }
}

fn size_text(files: usize, bytes: u64) -> String {
    if files == 0 && bytes == 0 {
        "none found".into()
    } else {
        format!("{} · {} file{}", system::human_bytes(bytes), count(files), if files == 1 { "" } else { "s" })
    }
}

fn badge(a: &Artifact) -> &'static str {
    if a.scan.is_some() {
        "EXE"
    } else if a.live.is_some() || !a.commands.is_empty() {
        "LIVE"
    } else if a.origin.as_deref() == Some("KapeFiles") {
        "KAPE"
    } else {
        ""
    }
}

fn sources_text(a: &Artifact) -> String {
    let mut out = Vec::new();
    for s in &a.sources {
        let mut line = String::new();
        if let Some(l) = &s.label {
            line.push_str(&format!("• {l}\n  "));
        } else {
            line.push_str("• ");
        }
        let sep = if s.path.ends_with(['\\', '/']) { "" } else { "/" };
        if s.mask == "*" {
            line.push_str(&s.path);
        } else {
            line.push_str(&format!("{}{sep}{}", s.path, s.mask));
        }
        if s.recursive {
            line.push_str("   (and subfolders)");
        }
        if let Some(d) = s.max_age_days {
            line.push_str(&format!("   (changed in the last {d} days)"));
        }
        if let Some(c) = &s.comment {
            line.push_str(&format!("\n  {}", c.trim()));
        }
        out.push(line);
    }
    if let Some(scan) = &a.scan {
        let kinds: Vec<String> = scan.kinds.iter().map(|k| format!("{k:?}")).collect();
        out.push(format!(
            "• Executables by content ({}), up to {} MB each, {}:\n  {}{}",
            kinds.join(", "),
            scan.max_size_mb,
            if scan.copy { "copied and hashed" } else { "hashed only" },
            scan.roots.join("\n  "),
            if scan.exclude.is_empty() { String::new() } else { format!("\n  skipping {}", scan.exclude.join(", ")) }
        ));
    }
    if let Some(l) = &a.live {
        out.push(format!("• Live collector: {l:?}"));
    }
    if !a.commands.is_empty() {
        out.push("Commands run on the live system (output saved as text):".into());
        for c in &a.commands {
            let mut cmd = c.display();
            if cmd.chars().count() > 160 {
                cmd = cmd.chars().take(157).collect::<String>() + "...";
            }
            out.push(format!("• {}\n  {cmd}", c.name));
        }
    }
    out.join("\n")
}

fn open_url(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    #[cfg(windows)]
    let r = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    let _ = r;
}

/// Windows places new windows at a cascading offset that can push the
/// bottom-right off a 1024x768 console (iLO, iDRAC, VM consoles). Shrink the
/// window to the work area (screen minus taskbar) when needed and center it.
#[cfg(windows)]
fn fit_to_screen(ui: &AppWindow) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: SPI_GETWORKAREA writes one RECT into the buffer we pass.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut r as *mut RECT).cast(), 0) };
    if ok == 0 {
        return;
    }
    let (area_w, area_h) = ((r.right - r.left).max(1) as f32, (r.bottom - r.top).max(1) as f32);
    let win = ui.window();
    let scale = win.scale_factor();
    // Logical size wanted by the layout; leave room for the title bar and borders.
    let want = slint::LogicalSize::new(1000.0, 700.0);
    let w = (want.width * scale).min(area_w - 16.0);
    let h = (want.height * scale).min(area_h - 40.0);
    win.set_size(slint::PhysicalSize::new(w as u32, h as u32));
    let x = r.left as f32 + (area_w - w) / 2.0;
    let y = r.top as f32 + ((area_h - h - 32.0) / 2.0).max(0.0);
    win.set_position(slint::PhysicalPosition::new(x as i32, y as i32));
}

#[cfg(not(windows))]
fn fit_to_screen(_ui: &AppWindow) {}


fn open_folder(path: &str) {
    // a packed collection is a file: show the folder it is in
    let p = std::path::Path::new(path);
    let path = if p.is_file() { p.parent().unwrap_or(p) } else { p };
    #[cfg(windows)]
    let r = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(path).spawn();
    let _ = r;
}

/// `4699` -> `4,699`.
fn count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn duration_text(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min {:02} s", secs / 60, secs % 60),
        _ => format!("{} h {:02} min", secs / 3600, secs % 3600 / 60),
    }
}

/// What the collection thread tells the window, at most a few times a second.
#[derive(Default)]
struct Update {
    lines: Vec<(i32, String)>,
    phase: Option<String>,
    status: Option<String>,
    bytes: Option<(u64, u64)>,
    items: usize,
    warnings: usize,
    errors: usize,
    /// Warning and error lines so far: what a step is charged with.
    problems: usize,
    finished: Option<Finished>,
}

struct Finished {
    out_dir: String,
    items: usize,
    bytes: u64,
    errors: usize,
    cancelled: bool,
    failed: bool,
}

/// Window-side state of the running collection.
#[derive(Default)]
struct RunState {
    started: Option<Instant>,
    /// Phase key of each step shown, in order.
    step_keys: Vec<&'static str>,
    active: Option<usize>,
    problems_at_phase_start: usize,
    problems: usize,
    samples: VecDeque<(Instant, u64)>,
}

thread_local! {
    static RUN: RefCell<RunState> = RefCell::new(RunState::default());
}

const STEPS: [(&str, &str, &str); 6] = [
    ("memory", "Physical memory", "Capturing physical memory"),
    ("live", "Live state", "Recording live state"),
    ("files", "Files", "Copying files"),
    ("shadow", "Shadow copies", "Comparing shadow copies"),
    ("binaries", "Executables", "Hashing executables"),
    ("pack", "Archive", "Closing into one archive"),
];

fn set_step(ui: &AppWindow, index: usize, state: i32, detail: &str) {
    let model = ui.get_steps();
    if let Some(mut s) = model.row_data(index) {
        s.state = state;
        s.detail = detail.into();
        model.set_row_data(index, s);
    }
}

/// Close the step that was running: done, or done with the errors it had.
fn close_active(ui: &AppWindow, run: &mut RunState) {
    if let Some(i) = run.active.take() {
        // Files that could not be read come as warnings and count as errors
        // in the end: a step is charged with every warning and error it logged.
        let n = run.problems.saturating_sub(run.problems_at_phase_start);
        if n > 0 {
            set_step(ui, i, 3, &format!("{} problem{}", count(n), if n == 1 { "" } else { "s" }));
        } else {
            set_step(ui, i, 2, "done");
        }
    }
}

fn apply_update(ui: &AppWindow, u: Update) {
    RUN.with(|run| {
        let mut run = run.borrow_mut();
        run.problems = u.problems;
        if !u.lines.is_empty() {
            let model = ui.get_log_lines();
            if let Some(log) = model.as_any().downcast_ref::<VecModel<LogLine>>() {
                for (kind, text) in u.lines {
                    log.push(LogLine { kind, text: text.into() });
                }
                // Keep the window light on very noisy runs; events.ndjson has everything.
                if log.row_count() > 4000 {
                    let keep: Vec<LogLine> = log.iter().skip(log.row_count() - 3000).collect();
                    log.set_vec(keep);
                }
            }
        }
        if let Some(phase) = &u.phase {
            close_active(ui, &mut run);
            if let Some(i) = run.step_keys.iter().position(|k| k == phase) {
                run.active = Some(i);
                run.problems_at_phase_start = u.problems;
                set_step(ui, i, 1, "in progress");
            }
            if let Some((_, _, title)) = STEPS.iter().find(|(k, _, _)| k == phase) {
                ui.set_run_title((*title).into());
            }
        }
        if let Some(s) = u.status {
            ui.set_status(s.into());
        }
        if let Some((done, total)) = u.bytes {
            if total > 0 {
                ui.set_progress((done as f32 / total as f32).min(1.0));
            }
            ui.set_stat_size(system::human_bytes(done).into());
            let now = Instant::now();
            run.samples.push_back((now, done));
            while run.samples.front().is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(8)) {
                run.samples.pop_front();
            }
            let mut left = String::new();
            if let (Some((t0, b0)), true) = (run.samples.front().copied(), total > done) {
                let dt = now.duration_since(t0).as_secs_f64();
                if dt >= 2.0 && done > b0 {
                    let rate = (done - b0) as f64 / dt;
                    left = format!("~{}", duration_text(((total - done) as f64 / rate) as u64));
                }
            }
            ui.set_run_rate(left.into());
        }
        ui.set_stat_items(count(u.items).into());
        ui.set_stat_warnings(u.warnings as i32);
        ui.set_stat_errors(u.errors as i32);

        if let Some(f) = u.finished {
            match run.active {
                Some(i) if f.cancelled => {
                    run.active = None;
                    set_step(ui, i, 4, "stopped");
                }
                _ => close_active(ui, &mut run),
            }
            // steps that never started
            let steps = ui.get_steps();
            for i in 0..steps.row_count() {
                if steps.row_data(i).is_some_and(|s| s.state == 0) {
                    set_step(ui, i, 4, "not run");
                }
            }
            let (outcome, title) = if f.failed {
                (4, "Collection failed".to_string())
            } else if f.cancelled {
                (3, "Cancelled: what was collected so far is in the manifest".to_string())
            } else if f.errors > 0 {
                (2, format!("Complete, with {} error{}", count(f.errors), if f.errors == 1 { "" } else { "s" }))
            } else {
                (1, "Collection complete".to_string())
            };
            ui.set_outcome(outcome);
            ui.set_run_title(title.into());
            ui.set_has_report(std::path::Path::new(&f.out_dir).join("report.html").is_file());
            ui.set_out_dir(f.out_dir.into());
            ui.set_stat_items(count(f.items).into());
            ui.set_stat_size(system::human_bytes(f.bytes).into());
            ui.set_stat_errors(f.errors as i32);
            ui.set_run_rate("".into());
            if outcome == 1 || outcome == 2 {
                ui.set_progress(1.0);
            }
            if let Some(t) = run.started.take() {
                ui.set_elapsed(duration_text(t.elapsed().as_secs()).into());
            }
            ui.set_running(false);
        }
    });
}

fn main() -> Result<()> {
    let artifacts = irkit_core::find_resource_dir("artifacts").context("artifacts folder not found next to irkit-gui")?;
    let tools = irkit_core::find_resource_dir("tools").unwrap_or_else(|| PathBuf::from("tools"));
    let cat = Rc::new(Catalog::load_dir(&artifacts)?);
    let os = Os::current();

    let ui = AppWindow::new()?;
    let host = system::host_info();
    // Title bar and taskbar icon (Windows, X11). 64x64 RGBA, straight alpha.
    {
        let rgba = include_bytes!("../../../assets/icon/irkit-64.rgba");
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba, 64, 64);
        ui.set_window_icon(slint::Image::from_rgba8(buf));
    }
    ui.set_version(concat!("v", env!("CARGO_PKG_VERSION")).into());
    ui.set_host_line(
        format!(
            "{}  ·  {}  ·  {} RAM",
            host.hostname,
            // macOS reports "Darwin" as the system name; the version already says macOS
            if os == Os::Macos || host.os_version.starts_with(&host.os) { host.os_version.clone() } else { format!("{} {}", host.os, host.os_version) },
            system::human_bytes(host.total_memory_bytes)
        )
        .into(),
    );
    ui.set_elevated(host.elevated);
    ui.set_privilege_text(
        match (host.elevated, os) {
            (true, Os::Windows) => "Administrator",
            (true, _) => "root",
            (false, Os::Windows) => "Not administrator: locked files and memory will fail",
            (false, Os::Linux) => "Not root: protected files and memory will fail",
            (false, Os::Macos) => "Not root: protected files will fail",
        }
        .into(),
    );
    ui.set_mono_font(
        match os {
            Os::Windows => "Consolas",
            Os::Macos => "Menlo",
            Os::Linux => "DejaVu Sans Mono",
        }
        .into(),
    );
    ui.set_dest(irkit_core::default_destination().display().to_string().into());
    let (search_hint, examples, pick) = match os {
        Os::Windows => (
            "Search: shellbags, bam, evtx, $mft, anydesk, kubernetes…",
            "\"anydesk\", \"bam\", \"$mft\"",
            "Basic covers registry (ShellBags, BAM/DAM, UserAssist, ShimCache, USB), event logs and execution evidence. SANS and KAPE triage add the USN journal, browsers, remote-access tools and more.",
        ),
        Os::Linux => (
            "Search: auth.log, journal, cron, ssh, docker, kubernetes…",
            "\"cron\", \"journal\", \"docker\"",
            "Basic covers auth and system logs, the journal, shell history, SSH, cron, systemd units and other persistence. Extended triage adds all of /var/log, package history, web server logs, browsers and containers.",
        ),
        Os::Macos => (
            "Search: launchd, tcc, quarantine, unified logs, ssh, docker…",
            "\"launchd\", \"tcc\", \"safari\"",
            "Basic covers launch agents and daemons, background items, TCC, quarantine events, shell history, SSH and security settings. Extended triage adds the unified logs, KnowledgeC, FSEvents and browsers.",
        ),
    };
    ui.set_search_hint(search_hint.into());
    let order = if os == Os::Macos {
        "Live state goes first, then files."
    } else {
        "Memory goes first, then live state, then files."
    };
    let tip = |title: &str, text: String| Tip { title: title.into(), text: text.into() };
    ui.set_tips(ModelRc::from(Rc::new(VecModel::from(vec![
        tip("Pick what to collect", format!("{pick} Full adds every executable with MD5, SHA-1, SHA-256, TLSH and ssdeep.")),
        tip(
            "Adjust if you need to",
            format!("Search for anything ({examples}) and tick or untick. Click a name to see exactly which files it takes and why they matter."),
        ),
        tip(
            "Choose where to save, then collect",
            format!("Use a USB or network drive, not the system disk. The size is compared with the free space as you go. {order} Everything is hashed into manifest.json."),
        ),
    ]))));
    let memory_possible = if os == Os::Macos {
        ui.set_memory_note("Physical memory: not available. macOS does not allow capturing it on a live system.".into());
        false
    } else if irkit_core::memory::find_tool(&tools, os).is_none() {
        ui.set_memory_note(
            format!("Physical memory: no capture tool in {}. Run scripts/fetch-tools first.", tools.join(os.as_str()).display()).into(),
        );
        false
    } else {
        true
    };
    ui.set_memory_possible(memory_possible);

    // ── state
    let mut items = Vec::new();
    let mut groups = Vec::new();
    let mut details: Vec<(String, String)> = Vec::new(); // text, sources
    let mut refs: Vec<Vec<String>> = Vec::new();
    for (category, arts) in cat.by_category(os) {
        let mut g = Group { name: category.to_string(), items: Vec::new(), collapsed: true };
        for a in arts {
            g.items.push(items.len());
            let srcs = sources_text(a);
            let haystack =
                format!("{} {} {} {} {} {}", a.id, a.name, a.category, a.description, a.details, srcs).to_lowercase();
            let text = if a.details.trim().is_empty() {
                a.description.clone()
            } else {
                format!("{}\n\n{}", a.description.trim(), a.details.trim())
            };
            details.push((text, srcs));
            refs.push(a.references.clone());
            items.push(Item { id: a.id.clone(), name: a.name.clone(), badge: badge(a), haystack, checked: false, estimate: None });
        }
        groups.push(g);
    }
    let applicable: Vec<_> = cat.profiles.iter().filter(|p| cat.profile_applies(&p.id, os)).collect();
    let featured: Vec<String> = applicable.iter().filter(|p| p.featured_on(os)).map(|p| p.id.clone()).collect();
    let others: Vec<String> = applicable.iter().filter(|p| !p.featured_on(os)).map(|p| p.id.clone()).collect();

    ui.set_presets(ModelRc::from(Rc::new(VecModel::from(
        featured
            .iter()
            .filter_map(|id| cat.profile(id))
            .map(|p| Preset {
                name: p.name_for(os).into(),
                summary: p.summary_for(os).unwrap_or_default().into(),
                memory: p.memory && memory_possible,
            })
            .collect::<Vec<_>>(),
    ))));
    let mut more: Vec<SharedString> = vec!["Choose…".into()];
    more.extend(others.iter().filter_map(|id| cat.profile(id)).map(|p| SharedString::from(p.name_for(os))));
    ui.set_more_presets(ModelRc::from(Rc::new(VecModel::from(more))));

    let state = Rc::new(RefCell::new(State { items, groups, search: String::new(), only_selected: false, featured, others }));
    let details = Rc::new(details);
    let refs = Rc::new(refs);

    // ── size estimate: runs by itself a moment after the last change
    let generation = Rc::new(RefCell::new((0u64, false))); // (latest request, a walk is running)
    let estimate_timer = Rc::new(Timer::default());
    let start_estimate = {
        let cat = cat.clone();
        let state = state.clone();
        let generation = generation.clone();
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_view() != 0 {
                ui.set_estimating(false);
                return;
            }
            if generation.borrow().1 {
                return; // the walk in flight restarts us when it ends
            }
            let sel = state.borrow().selection(ui.get_memory() && memory_possible);
            let dest = PathBuf::from(ui.get_dest().as_str());
            let wanted = generation.borrow().0;
            generation.borrow_mut().1 = true;
            ui.set_estimating(true);
            let cat = (*cat).clone();
            let weak = weak.clone();
            // Walking folders can take seconds (or wait on an OS permission
            // prompt): never on the UI thread.
            std::thread::spawn(move || {
                let p = plan::build(&cat, &sel, &dest, None);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_plan_ready(PlanResult::from(&p, wanted as i64));
                    }
                });
            });
        }
    };
    let schedule_estimate = {
        let generation = generation.clone();
        let timer = estimate_timer.clone();
        let start = start_estimate.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_estimating(true);
            }
            generation.borrow_mut().0 += 1;
            timer.start(TimerMode::SingleShot, Duration::from_millis(500), start.clone());
        }
    };

    let refresh = {
        let state = state.clone();
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = state.borrow();
            ui.set_rows(ModelRc::from(Rc::new(VecModel::from(st.rows()))));
            ui.set_selection_summary(st.summary().into());
            let any = st.items.iter().any(|i| i.checked);
            ui.set_can_collect(any || (ui.get_memory() && memory_possible));
            let key = ui.get_current_key();
            if let Some(it) = usize::try_from(key).ok().and_then(|k| st.items.get(k)) {
                ui.set_detail_checked(it.checked);
                ui.set_detail_size(it.estimate.map(|(f, b)| size_text(f, b)).unwrap_or_default().into());
            }
        }
    };

    let apply_profile = {
        let state = state.clone();
        let cat = cat.clone();
        let weak = ui.as_weak();
        let refresh = refresh.clone();
        let schedule = schedule_estimate.clone();
        move |id: &str| {
            let Ok(ids) = cat.profile_artifacts(id) else { return };
            {
                let mut st = state.borrow_mut();
                for it in st.items.iter_mut() {
                    it.checked = ids.iter().any(|x| x == &it.id);
                }
                // open the groups that have something selected
                let items = &st.items.iter().map(|i| i.checked).collect::<Vec<_>>();
                for g in st.groups.iter_mut() {
                    g.collapsed = !g.items.iter().any(|&i| items[i]);
                }
            }
            if let (Some(ui), Some(p)) = (weak.upgrade(), cat.profile(id)) {
                ui.set_memory(p.memory);
            }
            refresh();
            schedule();
        }
    };

    // start on a sensible preset
    {
        let st = state.borrow();
        let start = st.featured.iter().position(|p| p == START_PRESET).or(if st.featured.is_empty() { None } else { Some(0) });
        drop(st);
        if let Some(i) = start {
            let id = state.borrow().featured[i].clone();
            apply_profile(&id);
            ui.set_preset_index(i as i32);
        } else {
            refresh();
            schedule_estimate();
        }
    }

    ui.on_preset_clicked({
        let state = state.clone();
        let apply = apply_profile.clone();
        let weak = ui.as_weak();
        move |i| {
            let id = state.borrow().featured.get(i as usize).cloned();
            if let Some(id) = id {
                apply(&id);
                if let Some(ui) = weak.upgrade() {
                    ui.set_preset_index(i);
                    ui.set_more_index(0);
                }
            }
        }
    });

    ui.on_more_selected({
        let state = state.clone();
        let apply = apply_profile.clone();
        let weak = ui.as_weak();
        move |i| {
            let id = (i as usize).checked_sub(1).and_then(|j| state.borrow().others.get(j).cloned());
            if let Some(id) = id {
                apply(&id);
                if let Some(ui) = weak.upgrade() {
                    ui.set_preset_index(-1);
                }
            }
        }
    });

    ui.on_toggle({
        let state = state.clone();
        let refresh = refresh.clone();
        let schedule = schedule_estimate.clone();
        let weak = ui.as_weak();
        move |key, checked| {
            {
                let mut st = state.borrow_mut();
                if key >= 0 {
                    if let Some(it) = st.items.get_mut(key as usize) {
                        it.checked = checked;
                    }
                } else {
                    let gi = (-key - 1) as usize;
                    let members = st.groups.get(gi).map(|g| g.items.clone()).unwrap_or_default();
                    let visible: Vec<usize> = members.into_iter().filter(|&i| st.visible(i)).collect();
                    for i in visible {
                        st.items[i].checked = checked;
                    }
                }
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_preset_index(-1);
                ui.set_more_index(0);
            }
            refresh();
            schedule();
        }
    });

    ui.on_header_clicked({
        let state = state.clone();
        let refresh = refresh.clone();
        move |key| {
            if let Some(g) = state.borrow_mut().groups.get_mut((-key - 1) as usize) {
                g.collapsed = !g.collapsed;
            }
            refresh();
        }
    });

    ui.on_row_clicked({
        let state = state.clone();
        let details = details.clone();
        let refs = refs.clone();
        let weak = ui.as_weak();
        move |key| {
            let Some(ui) = weak.upgrade() else { return };
            let st = state.borrow();
            let Some(it) = st.items.get(key as usize) else { return };
            let (text, srcs) = &details[key as usize];
            ui.set_current_key(key);
            ui.set_detail_name(it.name.as_str().into());
            ui.set_detail_id(it.id.as_str().into());
            ui.set_detail_badge(it.badge.into());
            ui.set_detail_checked(it.checked);
            ui.set_detail_size(it.estimate.map(|(f, b)| size_text(f, b)).unwrap_or_default().into());
            ui.set_detail_text(text.as_str().into());
            ui.set_detail_sources(srcs.as_str().into());
            ui.set_detail_refs(ModelRc::from(Rc::new(VecModel::from(
                refs[key as usize].iter().map(|r| SharedString::from(r.as_str())).collect::<Vec<_>>(),
            ))));
        }
    });

    ui.on_search_edited({
        let state = state.clone();
        let refresh = refresh.clone();
        move |t| {
            state.borrow_mut().search = t.to_lowercase().trim().to_string();
            refresh();
        }
    });

    ui.on_only_selected_changed({
        let state = state.clone();
        let refresh = refresh.clone();
        move |on| {
            state.borrow_mut().only_selected = on;
            refresh();
        }
    });

    ui.on_select_visible({
        let state = state.clone();
        let refresh = refresh.clone();
        let schedule = schedule_estimate.clone();
        let weak = ui.as_weak();
        move |on| {
            {
                let mut st = state.borrow_mut();
                let visible: Vec<usize> = (0..st.items.len()).filter(|&i| st.visible(i)).collect();
                for i in visible {
                    st.items[i].checked = on;
                }
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_preset_index(-1);
                ui.set_more_index(0);
            }
            refresh();
            schedule();
        }
    });

    ui.on_expand_all({
        let state = state.clone();
        let refresh = refresh.clone();
        move |open| {
            for g in state.borrow_mut().groups.iter_mut() {
                g.collapsed = !open;
            }
            refresh();
        }
    });

    ui.on_open_url(|u| open_url(u.as_str()));

    // destination or memory toggle changed
    ui.on_selection_changed({
        let refresh = refresh.clone();
        let schedule = schedule_estimate.clone();
        move || {
            refresh();
            schedule();
        }
    });

    ui.on_refresh_drives({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let drives: Vec<Drive> = system::volumes()
                .into_iter()
                .map(|v| {
                    let mount = v.mount_point.display().to_string();
                    Drive {
                        path: v.mount_point.join("evidencias").display().to_string().into(),
                        label: if v.name.is_empty() || v.name == mount { mount } else { format!("{mount}   {}", v.name) }.into(),
                        detail: format!(
                            "{} free of {}  ·  {}",
                            system::human_bytes(v.free_bytes),
                            system::human_bytes(v.total_bytes),
                            v.file_system
                        )
                        .into(),
                        tag: if v.system { "SYSTEM" } else if v.removable { "REMOVABLE" } else { "" }.into(),
                        used: 1.0 - v.free_bytes as f32 / v.total_bytes.max(1) as f32,
                    }
                })
                .take(7)
                .collect();
            ui.set_drives(ModelRc::from(Rc::new(VecModel::from(drives))));
        }
    });

    ui.on_drive_picked({
        let weak = ui.as_weak();
        let schedule = schedule_estimate.clone();
        move |path| {
            if let Some(ui) = weak.upgrade() {
                ui.set_dest(path);
            }
            schedule();
        }
    });

    ui.on_plan_ready({
        let state = state.clone();
        let refresh = refresh.clone();
        let generation = generation.clone();
        let timer = estimate_timer.clone();
        let start = start_estimate.clone();
        let weak = ui.as_weak();
        move |r| {
            let Some(ui) = weak.upgrade() else { return };
            let stale = {
                let mut g = generation.borrow_mut();
                g.1 = false;
                r.generation >= 0 && g.0 != r.generation as u64
            };
            if stale && ui.get_view() == 0 {
                // the selection changed while we were walking: measure again
                timer.start(TimerMode::SingleShot, Duration::from_millis(50), start.clone());
                return;
            }
            {
                let mut st = state.borrow_mut();
                let est: HashMap<String, (usize, u64)> = r
                    .estimates
                    .iter()
                    .map(|e| (e.id.to_string(), (e.files as usize, (e.bytes_hi as u64) << 32 | e.bytes_lo as u32 as u64)))
                    .collect();
                for it in st.items.iter_mut() {
                    it.estimate = est.get(&it.id).copied();
                }
            }
            ui.set_estimating(false);
            ui.set_need_text(r.need);
            ui.set_free_text(r.free);
            ui.set_need_frac(r.frac);
            ui.set_fit(r.fit);
            ui.set_warnings(r.warnings);
            refresh();
        }
    });

    let cancel = Arc::new(AtomicBool::new(false));
    ui.on_cancel({
        let cancel = cancel.clone();
        let weak = ui.as_weak();
        move || {
            cancel.store(true, Ordering::Relaxed);
            if let Some(ui) = weak.upgrade() {
                ui.set_status("Stopping after the current item…".into());
            }
        }
    });

    ui.on_open_folder({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                open_folder(ui.get_out_dir().as_str());
            }
        }
    });

    ui.on_open_report({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                open_folder(&format!("{}", std::path::Path::new(ui.get_out_dir().as_str()).join("report.html").display()));
            }
        }
    });

    ui.on_back({
        let weak = ui.as_weak();
        let schedule = schedule_estimate.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_view(0);
            }
            schedule(); // the destination now holds what was just written
        }
    });

    // elapsed clock of the run view
    let clock = Timer::default();
    clock.start(TimerMode::Repeated, Duration::from_secs(1), {
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_running() {
                if let Some(t) = RUN.with(|r| r.borrow().started) {
                    ui.set_elapsed(duration_text(t.elapsed().as_secs()).into());
                }
            }
        }
    });

    ui.on_collect({
        let cat = cat.clone();
        let state = state.clone();
        let weak = ui.as_weak();
        let cancel = cancel.clone();
        let tools = tools.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let sel = state.borrow().selection(ui.get_memory() && memory_possible);
            if sel.artifacts.is_empty() && !sel.memory {
                return;
            }
            let dest = PathBuf::from(ui.get_dest().as_str());

            // steps this selection will go through, in the order they run
            let has = |f: &dyn Fn(&Artifact) -> bool| sel.artifacts.iter().filter_map(|id| cat.artifact(id)).any(f);
            let wanted = [
                sel.memory,
                has(&|a| a.live.is_some() || !a.commands.is_empty()),
                has(&|a| !a.sources.is_empty()),
                has(&|a| a.shadow_copies),
                has(&|a| a.scan.is_some()),
                ui.get_pack(),
            ];
            let pack = ui.get_pack().then(|| irkit_core::pack::PackOptions {
                password: Some(ui.get_pack_password().to_string()).filter(|p| !p.is_empty()),
                keep_folder: false,
            });
            // the password stays in this run only, not in the window
            ui.set_pack_password("".into());
            ui.set_pack_password_again("".into());
            let shown: Vec<usize> = (0..STEPS.len()).filter(|&i| wanted[i]).collect();
            ui.set_steps(ModelRc::from(Rc::new(VecModel::from(
                shown.iter().map(|&i| Step { name: STEPS[i].1.into(), detail: "".into(), state: 0 }).collect::<Vec<_>>(),
            ))));
            RUN.with(|r| {
                *r.borrow_mut() = RunState {
                    started: Some(Instant::now()),
                    step_keys: shown.iter().map(|&i| STEPS[i].0).collect(),
                    ..Default::default()
                }
            });
            ui.set_log_lines(ModelRc::from(Rc::new(VecModel::<LogLine>::default())));
            ui.set_outcome(0);
            ui.set_run_title("Measuring the selection".into());
            ui.set_status("Listing the files to collect…".into());
            ui.set_run_rate("".into());
            ui.set_progress(0.0);
            ui.set_stat_items("0".into());
            ui.set_stat_size("0 B".into());
            ui.set_stat_warnings(0);
            ui.set_stat_errors(0);
            ui.set_elapsed("0 s".into());
            ui.set_out_dir("".into());
            ui.set_has_report(false);
            cancel.store(false, Ordering::Relaxed);
            ui.set_running(true);
            ui.set_view(1);

            let opts = CollectOptions { dest: dest.clone(), case: ui.get_case_id().to_string(), examiner: None, tools_dir: tools.clone(), pack };
            let cat = (*cat).clone();
            let cancel = cancel.clone();
            let weak = weak.clone();
            std::thread::spawn(move || {
                let send = |u: Update| {
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            apply_update(&ui, u);
                        }
                    });
                };
                let p = plan::build(&cat, &sel, &dest, None);
                if p.fits == Some(false) {
                    // back to the choice screen, with the reason on it
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_running(false);
                            ui.set_view(0);
                            ui.invoke_plan_ready(PlanResult::from(&p, -1));
                        }
                    });
                    return;
                }

                let mut pending = Update::default();
                let (mut items, mut warnings, mut errors, mut problems) = (0usize, 0usize, 0usize, 0usize);
                let mut counting = false;
                let mut last = Instant::now();
                let res = collect::run(&cat, &sel, &p, &opts, &cancel, |e| {
                    let mut force = false;
                    match e {
                        Event::Started { output_dir } => {
                            pending.lines.push((0, format!("Writing to {}", output_dir.display())));
                            force = true;
                        }
                        Event::Phase { name } => {
                            counting = name == "live" || name == "files";
                            let title = STEPS.iter().find(|(k, _, _)| k == name).map_or(name.as_str(), |s| s.1);
                            pending.lines.push((1, title.to_string()));
                            pending.phase = Some(name.clone());
                            force = true;
                        }
                        Event::Progress { done_bytes, total_bytes, current } => {
                            if counting {
                                items += 1;
                            }
                            pending.status = Some(current.clone());
                            pending.bytes = Some((*done_bytes, *total_bytes));
                        }
                        Event::Info { message } => pending.lines.push((0, message.clone())),
                        Event::Warning { message } => {
                            warnings += 1;
                            problems += 1;
                            pending.lines.push((2, format!("warning  {message}")));
                        }
                        Event::Error { message } => {
                            errors += 1;
                            problems += 1;
                            pending.lines.push((3, format!("error    {message}")));
                        }
                        Event::Finished { output_dir, files, errors: total_errors, bytes, cancelled } => {
                            errors = *total_errors;
                            let result = if output_dir.is_file() {
                                format!("Archive: {}", output_dir.display())
                            } else {
                                format!("Manifest: {}", output_dir.join("manifest.json").display())
                            };
                            pending.lines.push((
                                if *cancelled || *total_errors > 0 { 2 } else { 4 },
                                format!(
                                    "{}: {} items, {}, {} errors. {result}",
                                    if *cancelled { "Cancelled" } else { "Done" },
                                    count(*files),
                                    system::human_bytes(*bytes),
                                    count(*total_errors),
                                ),
                            ));
                            pending.finished = Some(Finished {
                                out_dir: output_dir.display().to_string(),
                                items: *files,
                                bytes: *bytes,
                                errors: *total_errors,
                                cancelled: *cancelled,
                                failed: false,
                            });
                            force = true;
                        }
                    }
                    // a few window updates per second, however many files go by
                    if force || last.elapsed() >= Duration::from_millis(120) {
                        last = Instant::now();
                        let mut u = std::mem::take(&mut pending);
                        (u.items, u.warnings, u.errors, u.problems) = (items, warnings, errors, problems);
                        send(u);
                    }
                });
                if let Err(e) = res {
                    send(Update {
                        lines: vec![(3, format!("error    {e:#}"))],
                        items,
                        warnings,
                        errors: errors + 1,
                        problems: problems + 1,
                        finished: Some(Finished {
                            out_dir: dest.display().to_string(),
                            items,
                            bytes: 0,
                            errors: errors + 1,
                            cancelled: false,
                            failed: true,
                        }),
                        ..Default::default()
                    });
                }
            });
        }
    });

    fit_to_screen(&ui);
    ui.run()?;
    Ok(())
}

impl PlanResult {
    fn from(p: &irkit_core::Plan, generation: i64) -> PlanResult {
        let h = system::human_bytes;
        let files: usize = p.artifacts.iter().map(|a| a.files).sum();
        let mut need = if p.total_bytes == 0 && files == 0 {
            "Nothing selected".to_string()
        } else {
            format!("About {}: {} in {} files", h(p.total_bytes), h(p.file_bytes), count(files))
        };
        if p.memory && p.memory_bytes > 0 {
            need.push_str(&format!(" + {} of memory", h(p.memory_bytes)));
        }
        if p.fits == Some(false) {
            need.push_str(". Does not fit.");
        }
        let free = match (p.destination.free_bytes, &p.destination.mount_point) {
            (Some(f), Some(m)) => {
                format!("{} free on {} ({})", h(f), m.display(), p.destination.file_system.as_deref().unwrap_or("?"))
            }
            (Some(f), None) => format!("{} free", h(f)),
            _ => "free space unknown".to_string(),
        };
        let frac = p.destination.free_bytes.map_or(0.0, |f| (p.total_bytes as f64 / f.max(1) as f64).min(1.0) as f32);
        // The header already says when we are not elevated.
        let mut warnings: Vec<SharedString> =
            p.warnings.iter().filter(|w| !w.starts_with("not running as")).map(|w| capitalize(w).into()).collect();
        if warnings.len() > 4 {
            let more = warnings.len() - 3;
            warnings.truncate(3);
            warnings.push(format!("And {more} more: run `irkit plan` to see them all.").into());
        }
        PlanResult {
            need: need.into(),
            free: free.into(),
            frac,
            fit: p.fits.map_or(-1, i32::from),
            generation: generation as i32,
            warnings: ModelRc::from(Rc::new(VecModel::from(warnings))),
            estimates: ModelRc::from(Rc::new(VecModel::from(
                p.artifacts
                    .iter()
                    .map(|a| Estimate {
                        id: a.id.as_str().into(),
                        files: a.files as i32,
                        bytes_hi: (a.bytes >> 32) as i32,
                        bytes_lo: a.bytes as u32 as i32,
                    })
                    .collect::<Vec<_>>(),
            ))),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}
