//! Terminal UI: artifact tree with toggles, description pane, destination,
//! memory toggle, plan and collection progress. Works over SSH and on
//! Windows Server Core where no window can be opened.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::Result;
use irkit_core::{collect, plan, system::human_bytes, Catalog, CollectOptions, Event, Os, Plan, Selection};
use ratatui::crossterm::event::{self, Event as TermEvent, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

enum Row {
    Header(String),
    Item(usize),
}

enum Mode {
    Browse,
    Search,
    EditDest,
    EditCase,
    Running,
    Done,
}

struct App {
    cat: Catalog,
    tools: PathBuf,
    rows: Vec<Row>,
    state: ListState,
    selected: HashSet<String>,
    memory: bool,
    /// Profile ids in menu order: featured presets first.
    profile_order: Vec<String>,
    profile_idx: Option<usize>,
    search: String,
    dest: String,
    case: String,
    mode: Mode,
    plan: Option<Plan>,
    log: Vec<String>,
    progress: (u64, u64),
    /// Phase and item being collected, shown under the progress bar.
    phase: String,
    current: String,
    started: Option<Instant>,
    took: Option<Duration>,
    warnings: usize,
    errors: usize,
    rx: Option<mpsc::Receiver<Event>>,
    cancel: Arc<AtomicBool>,
}

impl App {
    fn new(cat: Catalog, tools: PathBuf) -> App {
        let os = Os::current();
        let selected = cat.for_os(os).filter(|a| a.default).map(|a| a.id.clone()).collect();
        let mut profile_order: Vec<String> = cat.profiles.iter().filter(|p| p.featured_on(Os::current())).map(|p| p.id.clone()).collect();
        profile_order.extend(cat.profiles.iter().filter(|p| !p.featured_on(Os::current())).map(|p| p.id.clone()));
        let mut app = App {
            cat,
            tools,
            rows: Vec::new(),
            state: ListState::default(),
            selected,
            memory: false,
            profile_order,
            profile_idx: None,
            search: String::new(),
            dest: irkit_core::default_destination().display().to_string(),
            case: "case".into(),
            mode: Mode::Browse,
            plan: None,
            log: Vec::new(),
            progress: (0, 0),
            phase: String::new(),
            current: String::new(),
            started: None,
            took: None,
            warnings: 0,
            errors: 0,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        app.rebuild_rows();
        if let Some(i) = app.profile_order.iter().position(|p| p == "basic") {
            app.apply_profile(i);
        }
        app
    }

    /// Rows for the current search; headers only for groups with a match.
    fn rebuild_rows(&mut self) {
        let words: Vec<String> = self.search.to_lowercase().split_whitespace().map(String::from).collect();
        let mut rows = Vec::new();
        for (cat_name, arts) in self.cat.by_category(Os::current()) {
            let mut group = Vec::new();
            for a in arts {
                let hay = format!(
                    "{} {} {} {} {} {}",
                    a.id,
                    a.name,
                    a.category,
                    a.description,
                    a.details,
                    a.sources.iter().map(|s| format!("{} {} {}", s.path, s.mask, s.label.as_deref().unwrap_or(""))).collect::<Vec<_>>().join(" ")
                )
                .to_lowercase();
                if words.iter().all(|w| hay.contains(w.as_str())) {
                    group.push(Row::Item(self.cat.artifacts.iter().position(|x| x.id == a.id).unwrap()));
                }
            }
            if !group.is_empty() {
                rows.push(Row::Header(cat_name.to_string()));
                rows.extend(group);
            }
        }
        self.rows = rows;
        self.state.select(self.rows.iter().position(|r| matches!(r, Row::Item(_))));
    }

    fn apply_profile(&mut self, i: usize) {
        let Some(id) = self.profile_order.get(i).cloned() else { return };
        let Ok(ids) = self.cat.profile_artifacts(&id) else { return };
        self.profile_idx = Some(i);
        self.selected = ids.into_iter().collect();
        self.memory = self.cat.profile(&id).map(|p| p.memory).unwrap_or(false);
        self.plan = None;
    }

    fn profile_name(&self) -> String {
        self.profile_idx
            .and_then(|i| self.profile_order.get(i))
            .and_then(|id| self.cat.profile(id))
            .map(|p| p.name_for(Os::current()).to_string())
            .unwrap_or_else(|| "custom".into())
    }

    fn current(&self) -> Option<&irkit_core::Artifact> {
        match self.rows.get(self.state.selected()?)? {
            Row::Item(i) => self.cat.artifacts.get(*i),
            Row::Header(_) => None,
        }
    }

    fn selection(&self) -> Selection {
        let os = Os::current();
        Selection {
            artifacts: self.cat.for_os(os).filter(|a| self.selected.contains(&a.id)).map(|a| a.id.clone()).collect(),
            memory: self.memory,
            skipped_other_os: Vec::new(),
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let len = self.rows.len() as isize;
        if len == 0 {
            return;
        }
        let mut i = self.state.selected().unwrap_or(0) as isize;
        for _ in 0..len {
            i = (i + delta).rem_euclid(len);
            if matches!(self.rows[i as usize], Row::Item(_)) {
                break;
            }
        }
        self.state.select(Some(i as usize));
    }

    fn cycle_profile(&mut self) {
        if self.profile_order.is_empty() {
            return;
        }
        let next = self.profile_idx.map_or(0, |i| (i + 1) % self.profile_order.len());
        self.apply_profile(next);
    }

    fn make_plan(&mut self) {
        let sel = self.selection();
        self.plan = Some(plan::build(&self.cat, &sel, &PathBuf::from(&self.dest), None));
    }

    fn start(&mut self) {
        let sel = self.selection();
        if sel.artifacts.is_empty() && !sel.memory {
            self.log.push("nothing selected".into());
            return;
        }
        let dest = PathBuf::from(&self.dest);
        let p = plan::build(&self.cat, &sel, &dest, None);
        if p.fits == Some(false) {
            self.log.push("destination too small; see warnings".into());
            self.plan = Some(p);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cat = self.cat.clone();
        let opts = CollectOptions { dest, case: self.case.clone(), examiner: None, tools_dir: self.tools.clone(), pack: None };
        let cancel = self.cancel.clone();
        self.progress = (0, p.total_bytes);
        self.phase = "starting".into();
        self.current.clear();
        self.started = Some(Instant::now());
        self.took = None;
        (self.warnings, self.errors) = (0, 0);
        self.plan = Some(p.clone());
        std::thread::spawn(move || {
            let res = collect::run(&cat, &sel, &p, &opts, &cancel, |e| {
                let _ = tx.send(e.clone());
            });
            if let Err(e) = res {
                let _ = tx.send(Event::Error { message: format!("{e:#}") });
            }
        });
        self.rx = Some(rx);
        self.mode = Mode::Running;
    }

    fn pump(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut finished = false;
        while let Ok(e) = rx.try_recv() {
            match &e {
                Event::Progress { done_bytes, total_bytes, current } => {
                    self.progress = (*done_bytes, *total_bytes);
                    self.current.clone_from(current);
                }
                Event::Started { output_dir } => self.log.push(format!("writing to {}", output_dir.display())),
                Event::Phase { name } => {
                    self.phase.clone_from(name);
                    self.log.push(format!("== {name}"));
                }
                Event::Info { message } => self.log.push(message.clone()),
                Event::Warning { message } => {
                    self.warnings += 1;
                    self.log.push(format!("warn: {message}"));
                }
                Event::Error { message } => {
                    self.errors += 1;
                    self.log.push(format!("ERROR: {message}"));
                }
                Event::Finished { files, errors, bytes, cancelled, output_dir } => {
                    let c = if *cancelled { " (cancelled)" } else { "" };
                    self.errors = *errors;
                    self.phase = if *cancelled { "cancelled".into() } else { "done".into() };
                    self.current = output_dir.join("manifest.json").display().to_string();
                    self.took = self.started.map(|t| t.elapsed());
                    self.log.push(format!("done{c}: {files} items, {}, {errors} errors", human_bytes(*bytes)));
                    finished = true;
                }
            }
        }
        if finished {
            self.mode = Mode::Done;
            self.rx = None;
        }
    }
}

pub fn run(cat: Catalog, tools: PathBuf) -> Result<()> {
    let mut app = App::new(cat, tools);
    let mut terminal = ratatui::init();
    let result = (|| -> Result<()> {
        loop {
            app.pump();
            terminal.draw(|f| draw(f, &mut app))?;
            if !event::poll(Duration::from_millis(150))? {
                continue;
            }
            let TermEvent::Key(key) = event::read()? else { continue };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match app.mode {
                Mode::Search => match key.code {
                    KeyCode::Enter => app.mode = Mode::Browse,
                    KeyCode::Esc => {
                        app.search.clear();
                        app.rebuild_rows();
                        app.mode = Mode::Browse;
                    }
                    KeyCode::Backspace => {
                        app.search.pop();
                        app.rebuild_rows();
                    }
                    KeyCode::Char(c) => {
                        app.search.push(c);
                        app.rebuild_rows();
                    }
                    _ => {}
                },
                Mode::EditDest | Mode::EditCase => {
                    let field = if matches!(app.mode, Mode::EditDest) { &mut app.dest } else { &mut app.case };
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => {
                            app.mode = Mode::Browse;
                            app.plan = None;
                        }
                        KeyCode::Backspace => {
                            field.pop();
                        }
                        KeyCode::Char(c) => field.push(c),
                        _ => {}
                    }
                }
                Mode::Running => {
                    if matches!(key.code, KeyCode::Char('x') | KeyCode::Esc) {
                        app.cancel.store(true, Ordering::Relaxed);
                        app.log.push("cancelling after current file...".into());
                    }
                }
                Mode::Browse | Mode::Done => match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Down | KeyCode::Char('j') => app.move_cursor(1),
                    KeyCode::Up | KeyCode::Char('k') => app.move_cursor(-1),
                    KeyCode::Char(' ') => {
                        if let Some(id) = app.current().map(|a| a.id.clone()) {
                            if !app.selected.remove(&id) {
                                app.selected.insert(id);
                            }
                            app.plan = None;
                            app.profile_idx = None;
                        }
                    }
                    KeyCode::Char('/') => app.mode = Mode::Search,
                    KeyCode::PageDown => app.move_cursor(10),
                    KeyCode::PageUp => app.move_cursor(-10),
                    KeyCode::Char(c @ '1'..='9') => {
                        let i = c as usize - '1' as usize;
                        let featured = app.cat.profiles.iter().filter(|p| p.featured_on(Os::current())).count();
                        if i < featured {
                            app.apply_profile(i);
                        }
                    }
                    KeyCode::Char('a') => {
                        // all / none of the rows shown (respects the search)
                        let shown: Vec<String> = app
                            .rows
                            .iter()
                            .filter_map(|r| match r {
                                Row::Item(i) => Some(app.cat.artifacts[*i].id.clone()),
                                Row::Header(_) => None,
                            })
                            .collect();
                        if shown.iter().all(|id| app.selected.contains(id)) {
                            for id in &shown {
                                app.selected.remove(id);
                            }
                        } else {
                            app.selected.extend(shown);
                        }
                        app.plan = None;
                        app.profile_idx = None;
                    }
                    KeyCode::Char('m') => {
                        app.memory = !app.memory;
                        app.plan = None;
                    }
                    KeyCode::Char('p') => app.cycle_profile(),
                    KeyCode::Char('d') => app.mode = Mode::EditDest,
                    KeyCode::Char('n') => app.mode = Mode::EditCase,
                    KeyCode::Enter => app.make_plan(),
                    KeyCode::Char('c') => {
                        app.cancel.store(false, Ordering::Relaxed);
                        app.log.clear();
                        app.start();
                    }
                    _ => {}
                },
            }
        }
    })();
    ratatui::restore();
    result
}

fn draw(f: &mut Frame, app: &mut App) {
    let [header, presets, body, footer] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(8), Constraint::Length(10)]).areas(f.area());
    let [left, right] = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body);

    let profile = app.profile_name();
    let os = Os::current();
    let elevated = irkit_core::system::is_elevated();
    let admin = match (elevated, os) {
        (true, Os::Windows) => "admin",
        (true, _) => "root",
        (false, Os::Windows) => "NOT ADMIN",
        (false, _) => "NOT ROOT",
    };
    let total = app.cat.for_os(os).count();
    let chosen = app.cat.for_os(os).filter(|a| app.selected.contains(&a.id)).count();
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" irkit ", Style::new().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(format!("  {}  |  preset: {profile}  |  {chosen}/{total} selected  |  ", os.as_str())),
            Span::styled(admin, if elevated { Style::new().fg(Color::Green) } else { Style::new().fg(Color::White).bg(Color::Red) }),
        ])),
        header,
    );
    let mut spans = vec![Span::styled(" presets: ", Style::new().fg(Color::DarkGray))];
    for (i, p) in app.cat.profiles.iter().filter(|p| p.featured_on(Os::current())).enumerate() {
        let active = app.profile_idx == Some(i);
        let style = if active { Style::new().fg(Color::Black).bg(Color::Yellow) } else { Style::new().fg(Color::Yellow) };
        spans.push(Span::styled(format!("[{}] {}", i + 1, p.name_for(Os::current())), style));
        spans.push(Span::raw("  "));
    }
    spans.push(Span::styled("p: more", Style::new().fg(Color::DarkGray)));
    f.render_widget(Paragraph::new(Line::from(spans)), presets);

    let items: Vec<ListItem> = app
        .rows
        .iter()
        .map(|r| match r {
            Row::Header(h) => ListItem::new(Line::styled(h.clone(), Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD))),
            Row::Item(i) => {
                let a = &app.cat.artifacts[*i];
                let mark = if app.selected.contains(&a.id) { "[x]" } else { "[ ]" };
                let (badge, color) = if a.scan.is_some() {
                    (" EXE", Color::Red)
                } else if a.live.is_some() || !a.commands.is_empty() {
                    (" LIVE", Color::Green)
                } else if a.origin.as_deref() == Some("KapeFiles") {
                    (" KAPE", Color::Magenta)
                } else {
                    ("", Color::Reset)
                };
                let size = app
                    .plan
                    .as_ref()
                    .and_then(|p| p.artifacts.iter().find(|e| e.id == a.id))
                    .map(|e| format!("  {}", human_bytes(e.bytes)))
                    .unwrap_or_default();
                ListItem::new(Line::from(vec![
                    Span::raw(format!("  {mark} {}", a.name)),
                    Span::styled(badge, Style::new().fg(color)),
                    Span::styled(size, Style::new().fg(Color::DarkGray)),
                ]))
            }
        })
        .collect();
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(match (&app.mode, app.search.is_empty()) {
            (Mode::Search, _) => format!(" Search: {}_ (Enter keep, Esc clear) ", app.search),
            (_, false) => format!(" Artifacts matching \"{}\" (/ to change) ", app.search),
            _ => " Artifacts (/ to search) ".to_string(),
        }))
        .highlight_style(Style::new().bg(Color::DarkGray).add_modifier(Modifier::BOLD));
    f.render_stateful_widget(list, left, &mut app.state);

    let detail = match app.current() {
        Some(a) => {
            let mut lines = vec![
                Line::styled(a.name.clone(), Style::new().add_modifier(Modifier::BOLD)),
                Line::styled(a.id.clone(), Style::new().fg(Color::DarkGray)),
                Line::raw(""),
                Line::raw(a.description.clone()),
                Line::raw(""),
            ];
            lines.extend(a.details.lines().map(|l| Line::raw(l.to_string())));
            if !a.sources.is_empty() {
                lines.push(Line::raw(""));
                lines.push(Line::styled("What is collected:", Style::new().fg(Color::Yellow)));
                for s in &a.sources {
                    let mut r = if s.recursive { " (and subfolders)".to_string() } else { String::new() };
                    if let Some(d) = s.max_age_days {
                        r.push_str(&format!(" (changed in the last {d} days)"));
                    }
                    if let Some(l) = &s.label {
                        lines.push(Line::styled(format!("  {l}"), Style::new().add_modifier(Modifier::BOLD)));
                    }
                    lines.push(Line::raw(format!("    {}  {}{r}", s.path, s.mask)));
                    if let Some(c) = &s.comment {
                        lines.push(Line::styled(format!("    {}", c.trim()), Style::new().fg(Color::DarkGray)));
                    }
                }
            }
            if !a.commands.is_empty() {
                lines.push(Line::raw(""));
                lines.push(Line::styled("Commands run on the live system:", Style::new().fg(Color::Yellow)));
                for c in &a.commands {
                    lines.push(Line::styled(format!("  {}", c.name), Style::new().add_modifier(Modifier::BOLD)));
                    lines.push(Line::raw(format!("    {}", c.display())));
                }
            }
            if let Some(scan) = &a.scan {
                lines.push(Line::raw(""));
                lines.push(Line::styled(
                    format!(
                        "Executables ({:?}), {} — MD5, SHA-1, SHA-256, TLSH, ssdeep:",
                        scan.kinds,
                        if scan.copy { "copied and hashed" } else { "hashed only" }
                    ),
                    Style::new().fg(Color::Yellow),
                ));
                for r in &scan.roots {
                    lines.push(Line::raw(format!("    {r}")));
                }
            }
            if !a.references.is_empty() {
                lines.push(Line::raw(""));
                lines.push(Line::styled("Read more:", Style::new().fg(Color::Yellow)));
                for r in &a.references {
                    lines.push(Line::styled(format!("  {r}"), Style::new().fg(Color::Blue)));
                }
            }
            lines
        }
        None => vec![Line::raw("")],
    };
    f.render_widget(
        Paragraph::new(detail).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(" Details ")),
        right,
    );

    let [info, prog, cur, logs, help] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(footer);
    let editing = |m: &Mode, want: &str| -> &'static str {
        match (m, want) {
            (Mode::EditDest, "d") | (Mode::EditCase, "n") => " <editing, Enter to finish>",
            _ => "",
        }
    };
    // macOS does not allow physical memory capture on a live system
    let mem = if os == Os::Macos { "not available on macOS" } else if app.memory { "[x]" } else { "[ ]" };
    let plan_line = match &app.plan {
        Some(p) => format!(
            "plan: ~{} total, {} free{}",
            human_bytes(p.total_bytes),
            p.destination.free_bytes.map(human_bytes).unwrap_or_else(|| "?".into()),
            if p.warnings.is_empty() { String::new() } else { format!(" | ! {}", p.warnings.join(" | ! ")) }
        ),
        None => "plan: press Enter to estimate size".into(),
    };
    f.render_widget(
        Paragraph::new(vec![
            Line::raw(format!(
                " dest: {}{}   case: {}{}   memory {mem}",
                app.dest,
                editing(&app.mode, "d"),
                app.case,
                editing(&app.mode, "n")
            )),
            Line::styled(
                format!(" {plan_line}"),
                Style::new().fg(if app.plan.as_ref().is_some_and(|p| p.fits == Some(false)) { Color::Red } else { Color::Cyan }),
            ),
        ]),
        info,
    );
    if matches!(app.mode, Mode::Running | Mode::Done) {
        let (d, t) = app.progress;
        let ratio = if t == 0 { 0.0 } else { (d as f64 / t as f64).min(1.0) };
        let secs = app.took.or(app.started.map(|s| s.elapsed())).map_or(0, |d| d.as_secs());
        let color = match (&app.mode, app.errors) {
            (Mode::Running, _) => Color::Cyan,
            (_, 0) => Color::Green,
            _ => Color::Yellow,
        };
        f.render_widget(
            Gauge::default().ratio(ratio).gauge_style(Style::new().fg(color)).label(format!(
                "{:.0}%  {} / {}  |  {}  |  {}:{:02}  |  {} warnings, {} errors",
                ratio * 100.0,
                human_bytes(d),
                human_bytes(t),
                app.phase,
                secs / 60,
                secs % 60,
                app.warnings,
                app.errors
            )),
            prog,
        );
        f.render_widget(Paragraph::new(format!(" {}", app.current)).style(Style::new().fg(Color::DarkGray)), cur);
    }
    let tail: Vec<Line> = app
        .log
        .iter()
        .rev()
        .take(logs.height as usize)
        .rev()
        .map(|l| {
            let style = if l.starts_with("ERROR") {
                Style::new().fg(Color::Red)
            } else if l.starts_with("warn") {
                Style::new().fg(Color::Yellow)
            } else if l.starts_with("==") || l.starts_with("done") {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            Line::styled(format!(" {l}"), style)
        })
        .collect();
    f.render_widget(Paragraph::new(tail), logs);
    let keys = match app.mode {
        Mode::Running => " x cancel",
        Mode::Search => " type to filter  Enter keep filter  Esc clear",
        _ => " 1-9 preset  p more presets  / search  space toggle  a all shown  m memory  d dest  n case  Enter plan  c collect  q quit",
    };
    f.render_widget(Paragraph::new(keys).style(Style::new().fg(Color::DarkGray)), help);
}
