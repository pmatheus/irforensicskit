//! irkit GUI. Uses Slint's software renderer, so it opens on VMs without a
//! GPU, over RDP and on old Windows Server builds without OpenGL drivers.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use irkit_core::{collect, plan, system, Artifact, Catalog, CollectOptions, Event, Os, Selection};
use slint::{Model, ModelRc, SharedString, VecModel};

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
                checked: checked == g.items.len(),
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
                    checked: it.checked,
                    ..Default::default()
                });
            }
        }
        rows
    }

    fn summary(&self) -> String {
        let n = self.items.iter().filter(|i| i.checked).count();
        format!("{n} of {} artifacts selected", self.items.len())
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
        format!("{} · {files} files", system::human_bytes(bytes))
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

fn main() -> Result<()> {
    let artifacts = irkit_core::find_resource_dir("artifacts").context("artifacts folder not found next to irkit-gui")?;
    let tools = irkit_core::find_resource_dir("tools").unwrap_or_else(|| PathBuf::from("tools"));
    let cat = Rc::new(Catalog::load_dir(&artifacts)?);
    let os = Os::current();

    let ui = AppWindow::new()?;
    let host = system::host_info();
    ui.set_host_line(
        format!(
            "{} · {} · {} RAM",
            host.hostname,
            if host.os_version.starts_with(&host.os) { host.os_version.clone() } else { format!("{} {}", host.os, host.os_version) },
            system::human_bytes(host.total_memory_bytes)
        )
            .into(),
    );
    ui.set_elevated(host.elevated);
    ui.set_dest(irkit_core::default_destination().display().to_string().into());
    if os == Os::Macos {
        ui.set_memory_note("macOS does not allow physical memory capture on a live system; the memory step is skipped.".into());
    } else if irkit_core::memory::find_tool(&tools, os).is_none() {
        ui.set_memory_note(
            format!("No memory tool found in {}; run scripts/fetch-tools first.", tools.join(os.as_str()).display()).into(),
        );
    }

    // ── state
    let mut items = Vec::new();
    let mut groups = Vec::new();
    let mut details: Vec<(String, String, String)> = Vec::new(); // text, sources, refs joined
    let mut refs: Vec<Vec<String>> = Vec::new();
    for (category, arts) in cat.by_category(os) {
        let mut g = Group { name: category.to_string(), items: Vec::new(), collapsed: true };
        for a in arts {
            g.items.push(items.len());
            let srcs = sources_text(a);
            let haystack = format!(
                "{} {} {} {} {} {}",
                a.id, a.name, a.category, a.description, a.details, srcs
            )
            .to_lowercase();
            let text = if a.details.trim().is_empty() {
                a.description.clone()
            } else {
                format!("{}\n\n{}", a.description.trim(), a.details.trim())
            };
            details.push((text, srcs, String::new()));
            refs.push(a.references.clone());
            items.push(Item { id: a.id.clone(), name: a.name.clone(), badge: badge(a), haystack, checked: false, estimate: None });
        }
        groups.push(g);
    }
    let applicable: Vec<_> = cat
        .profiles
        .iter()
        .filter(|p| cat.profile_artifacts(&p.id).map(|ids| ids.iter().any(|id| cat.artifact(id).is_some_and(|a| a.os.contains(&os)))).unwrap_or(false) || p.memory)
        .collect();
    let featured: Vec<String> = applicable.iter().filter(|p| p.featured).map(|p| p.id.clone()).collect();
    let others: Vec<String> = applicable.iter().filter(|p| !p.featured).map(|p| p.id.clone()).collect();

    ui.set_presets(ModelRc::from(Rc::new(VecModel::from(
        featured
            .iter()
            .filter_map(|id| cat.profile(id))
            .map(|p| Preset { name: p.name.as_str().into(), summary: p.summary.clone().unwrap_or_default().into() })
            .collect::<Vec<_>>(),
    ))));
    let mut more: Vec<SharedString> = vec!["—".into()];
    more.extend(others.iter().filter_map(|id| cat.profile(id)).map(|p| SharedString::from(p.name.as_str())));
    ui.set_more_presets(ModelRc::from(Rc::new(VecModel::from(more))));

    let state = Rc::new(RefCell::new(State { items, groups, search: String::new(), only_selected: false, featured, others }));
    let details = Rc::new(details);
    let refs = Rc::new(refs);

    let refresh = {
        let state = state.clone();
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let st = state.borrow();
            ui.set_rows(ModelRc::from(Rc::new(VecModel::from(st.rows()))));
            ui.set_selection_summary(st.summary().into());
        }
    };

    let apply_profile = {
        let state = state.clone();
        let cat = cat.clone();
        let weak = ui.as_weak();
        let refresh = refresh.clone();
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
                ui.set_warnings("".into());
                ui.set_plan_text(format!("{}: press Estimate to compare the size with the free space.", p.name).into());
            }
            refresh();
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
            }
            refresh();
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
            let (text, srcs, _) = &details[key as usize];
            ui.set_current_key(key);
            ui.set_detail_name(it.name.as_str().into());
            ui.set_detail_id(it.id.as_str().into());
            ui.set_detail_badge(it.badge.into());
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
            }
            refresh();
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

    ui.on_estimate({
        let cat = cat.clone();
        let state = state.clone();
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let sel = state.borrow().selection(ui.get_memory());
            let dest = PathBuf::from(ui.get_dest().as_str());
            ui.set_running(true);
            ui.set_plan_text("Estimating… walking the selected folders.".into());
            let cat = (*cat).clone();
            let weak = weak.clone();
            // Walking folders can take seconds (or wait on an OS permission
            // prompt): never on the UI thread.
            std::thread::spawn(move || {
                let p = plan::build(&cat, &sel, &dest, None);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_running(false);
                        ui.invoke_plan_ready(PlanResult::from(&p));
                    }
                });
            });
        }
    });

    ui.on_plan_ready({
        let state = state.clone();
        let refresh = refresh.clone();
        let weak = ui.as_weak();
        move |r| {
            let Some(ui) = weak.upgrade() else { return };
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
            ui.set_plan_text(r.text);
            ui.set_warnings(r.warnings);
            refresh();
        }
    });

    let cancel = Arc::new(AtomicBool::new(false));
    ui.on_cancel({
        let cancel = cancel.clone();
        move || cancel.store(true, Ordering::Relaxed)
    });

    ui.on_collect({
        let cat = cat.clone();
        let state = state.clone();
        let weak = ui.as_weak();
        let cancel = cancel.clone();
        let tools = tools.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let sel = state.borrow().selection(ui.get_memory());
            if sel.artifacts.is_empty() && !sel.memory {
                ui.set_log("Nothing selected.".into());
                return;
            }
            let dest = PathBuf::from(ui.get_dest().as_str());
            let p = plan::build(&cat, &sel, &dest, None);
            show_plan(&ui, &p);
            if p.fits == Some(false) {
                return;
            }
            cancel.store(false, Ordering::Relaxed);
            ui.set_running(true);
            ui.set_progress(0.0);
            ui.set_log("".into());
            let opts = CollectOptions { dest, case: ui.get_case_id().to_string(), examiner: None, tools_dir: tools.clone() };
            let cat = (*cat).clone();
            let cancel = cancel.clone();
            let weak = weak.clone();
            std::thread::spawn(move || {
                let log = RefCell::new(String::new());
                let push = |line: String, status: Option<String>, progress: Option<f32>, done: bool| {
                    let mut l = log.borrow_mut();
                    if !line.is_empty() {
                        l.push_str(&line);
                        l.push('\n');
                    }
                    let text = SharedString::from(l.as_str());
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_log(text);
                            if let Some(s) = status {
                                ui.set_status(s.into());
                            }
                            if let Some(p) = progress {
                                ui.set_progress(p);
                            }
                            if done {
                                ui.set_running(false);
                            }
                        }
                    });
                };
                let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
                let res = collect::run(&cat, &sel, &p, &opts, &cancel, |e| match e {
                    Event::Started { output_dir } => push(format!("Writing to {}", output_dir.display()), None, None, false),
                    Event::Phase { name } => push(format!("== {name}"), Some(name.clone()), None, false),
                    Event::Progress { done_bytes, total_bytes, current } => {
                        // at most ~10 UI updates per second
                        if last.elapsed().as_millis() < 100 {
                            return;
                        }
                        last = std::time::Instant::now();
                        let frac = if *total_bytes > 0 { Some((*done_bytes as f32 / *total_bytes as f32).min(1.0)) } else { None };
                        push(String::new(), Some(current.clone()), frac, false)
                    }
                    Event::Warning { message } => push(format!("warn: {message}"), None, None, false),
                    Event::Error { message } => push(format!("ERROR: {message}"), None, None, false),
                    Event::Finished { output_dir, files, errors, bytes, cancelled } => push(
                        format!(
                            "Done{}: {files} items, {}, {errors} errors\nManifest: {}",
                            if *cancelled { " (cancelled)" } else { "" },
                            system::human_bytes(*bytes),
                            output_dir.join("manifest.json").display()
                        ),
                        Some(if *cancelled { "Cancelled".into() } else { "Done".into() }),
                        Some(1.0),
                        true,
                    ),
                });
                if let Err(e) = res {
                    push(format!("ERROR: {e:#}"), Some("Failed".into()), None, true);
                }
            });
        }
    });

    fit_to_screen(&ui);
    ui.run()?;
    Ok(())
}

impl PlanResult {
    fn from(p: &irkit_core::Plan) -> PlanResult {
        let (text, warnings) = plan_texts(p);
        PlanResult {
            text: text.into(),
            warnings: warnings.into(),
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

fn show_plan(ui: &AppWindow, p: &irkit_core::Plan) {
    let (text, warnings) = plan_texts(p);
    ui.set_plan_text(text.into());
    ui.set_warnings(warnings.into());
}

fn plan_texts(p: &irkit_core::Plan) -> (String, String) {
    let h = system::human_bytes;
    let files: usize = p.artifacts.iter().map(|a| a.files).sum();
    let mut text = format!("~{} total: {} in {files} files", h(p.total_bytes), h(p.file_bytes));
    if p.memory && p.memory_bytes > 0 {
        text.push_str(&format!(" + {} memory", h(p.memory_bytes)));
    }
    text.push_str(&format!(
        "  →  {} free on {}",
        p.destination.free_bytes.map(h).unwrap_or_else(|| "?".into()),
        p.destination.file_system.as_deref().unwrap_or("unknown fs")
    ));
    if p.fits == Some(false) {
        text.push_str("  ✗ does not fit");
    }
    (text, p.warnings.iter().map(|w| format!("⚠ {w}")).collect::<Vec<_>>().join("\n"))
}
