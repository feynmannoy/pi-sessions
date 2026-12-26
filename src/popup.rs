use crate::{
    artifacts::{self, Artifact, Target},
    session::{self, FileKey, Session},
    tmux::{self, Manager, WindowState},
    ui::{self, SessionRow, color},
    worker::{Index, IndexCache},
};
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
};
use ratatui::{
    DefaultTerminal, Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufReader},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime},
};

const KEYS: &[u8] = b"asdfghjklwertyuiopzxcvbnm"; // q is always reserved for exiting pis.

#[derive(Default, Deserialize, Serialize)]
struct Snapshot {
    sessions: Vec<Saved>,
    remaining: bool,
}

#[derive(Deserialize, Serialize)]
struct Saved {
    path: PathBuf,
    cwd: PathBuf,
    title: String,
    modified: SystemTime,
    size: u64,
}

impl From<&Session> for Saved {
    fn from(session: &Session) -> Self {
        Self {
            path: session.file.path.clone(),
            cwd: session.cwd.clone(),
            title: session.title.clone(),
            modified: session.file.modified,
            size: session.file.size,
        }
    }
}

impl Saved {
    fn session(&self) -> Session {
        Session {
            file: FileKey {
                path: self.path.clone(),
                modified: self.modified,
                size: self.size,
            },
            cwd: self.cwd.clone(),
            title: self.title.clone(),
        }
    }
}

pub(crate) fn save_snapshot(path: &Path, sessions: &[Session], remaining: bool) -> io::Result<()> {
    let file = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| io::Error::other("missing snapshot directory"))?,
    )?;
    let sessions = sessions
        .iter()
        .filter(|session| session.file.path.to_str().is_some() && session.cwd.to_str().is_some())
        .map(Saved::from)
        .collect();
    serde_json::to_writer(
        file.as_file(),
        &Snapshot {
            sessions,
            remaining,
        },
    )?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn run(mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let mode = args.next().unwrap_or_default();
    let pane = args
        .next()
        .ok_or_else(|| io::Error::other("missing popup pane"))?;
    let client = args
        .next()
        .ok_or_else(|| io::Error::other("missing popup client"))?;
    if mode == "yazi" {
        let error = Command::new("yazi").exec();
        return with_terminal(|terminal| {
            notice(terminal, &format!("Could not start Yazi: {error}"))
        });
    }
    with_terminal(|terminal| match mode.as_str() {
        "hop" => hop(terminal, &pane, &client),
        "artifacts" => artifact_list(terminal, &pane, &client),
        _ => Err(io::Error::other("unknown popup")),
    })
}

fn with_terminal(run: impl FnOnce(&mut DefaultTerminal) -> io::Result<()>) -> io::Result<()> {
    let result = ratatui::try_init().and_then(|mut terminal| run(&mut terminal));
    ratatui::restore();
    result
}

fn line(frame: &mut Frame, y: u16, text: impl Into<Line<'static>>) {
    let area = frame.area();
    if area.width > 2 && y < area.height {
        frame.render_widget(
            Paragraph::new(text.into()),
            Rect::new(1, y, area.width - 2, 1),
        );
    }
}

fn notice(terminal: &mut DefaultTerminal, text: &str) -> io::Result<()> {
    terminal.draw(|frame| line(frame, 1, text.to_owned()))?;
    while !matches!(
        event::read()?,
        Event::Key(KeyEvent {
            kind: KeyEventKind::Press,
            ..
        })
    ) {}
    Ok(())
}

fn key(event: Event) -> Option<KeyEvent> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(key),
        _ => None,
    }
}

fn alt(key: KeyEvent, ch: char) -> bool {
    key.code == KeyCode::Char(ch) && key.modifiers == KeyModifiers::ALT
}

fn close(key: KeyEvent, shortcut: char) -> bool {
    key.code == KeyCode::Esc || alt(key, shortcut)
}

fn rule(frame: &mut Frame, y: u16, colors: bool) {
    line(
        frame,
        y,
        Line::styled(
            "─".repeat(usize::from(frame.area().width.saturating_sub(2))),
            color(colors, ui::RULE),
        ),
    );
}

#[derive(Clone)]
struct HopRow {
    group: &'static str,
    title: String,
    cwd: PathBuf,
    state: Option<WindowState>,
    target: Destination,
}

#[derive(Clone)]
enum Destination {
    Running(String),
    Saved(Session),
}

fn hop(terminal: &mut DefaultTerminal, pane: &str, client: &str) -> io::Result<()> {
    let manager = Manager::for_popup(pane)?;
    let origin = tmux::pane_path(pane, "#{window_id}")?;
    let origin = origin.to_string_lossy();
    let colors = std::env::var_os("NO_COLOR").is_none();
    let cache_path = tmux::pane_path(pane, "#{@pis-hop-cache}")?;
    let snapshot: Option<Snapshot> = File::open(cache_path)
        .ok()
        .and_then(|file| serde_json::from_reader(BufReader::new(file)).ok());
    let mut load = snapshot.is_none();
    let mut want_older = false;
    let mut snapshot = snapshot.unwrap_or_default();
    let running = manager.running()?;
    let mut known: HashSet<_> = snapshot
        .sessions
        .iter()
        .map(|saved| saved.path.clone())
        .collect();
    let titles: HashMap<_, _> = running
        .iter()
        .filter_map(|(path, _)| {
            if known.contains(path) {
                return None;
            }
            let session = FileKey::read(path.clone())
                .ok()
                .and_then(session::metadata_prefix)?;
            Some((path.clone(), session))
        })
        .collect();
    let mut index: Option<Index> = None;
    let mut rows = hop_rows(&snapshot, &running, &titles);
    let mut page = 0usize;
    let mut status = String::new();
    loop {
        if load && index.is_none() {
            let root = tmux::pane_path(pane, "#{@pis-root}")?;
            let revealed = snapshot
                .sessions
                .iter()
                .map(|saved| saved.path.clone())
                .collect();
            let cache: IndexCache = Default::default();
            cache
                .lock()
                .unwrap()
                .extend(snapshot.sessions.iter().map(|saved| {
                    let session = saved.session();
                    (saved.path.clone(), (session.file.clone(), Some(session)))
                }));
            index = Some(Index::new(root, revealed, cache, Default::default()));
            if want_older && let Some(worker) = &index {
                let _ = worker.next.send(());
            }
        }
        if let Some(worker) = &index {
            let mut updated = false;
            loop {
                let batch = match worker.batches.try_recv() {
                    Ok(batch) => batch,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        load = false;
                        snapshot.remaining = false;
                        break;
                    }
                };
                snapshot.remaining = batch.remaining;
                snapshot.sessions.extend(
                    batch
                        .sessions
                        .iter()
                        .filter(|s| known.insert(s.file.path.clone()))
                        .map(Saved::from),
                );
                updated = true;
                if !batch.waiting && (!want_older || !batch.revealed.is_empty() || !batch.remaining)
                {
                    load = false;
                    want_older = false;
                }
            }
            if updated {
                snapshot.sessions.sort_unstable_by(|a, b| {
                    b.modified
                        .cmp(&a.modified)
                        .then_with(|| a.path.cmp(&b.path))
                });
                rows = hop_rows(&snapshot, &running, &titles);
            }
        }
        let count = usize::from(terminal.size()?.height.saturating_sub(9) / 2).clamp(1, KEYS.len());
        let last = rows.len().saturating_sub(1) / count;
        page = page.min(last);
        let visible = &rows[(page * count).min(rows.len())..((page + 1) * count).min(rows.len())];
        terminal.draw(|frame| {
            line(frame, 0, Line::styled("Pi sessions", Style::default().add_modifier(Modifier::BOLD)));
            rule(frame, 1, colors);
            let mut y = 2;
            let mut group = "";
            let footer = frame.area().height.saturating_sub(3);
            let width = frame.area().width.saturating_sub(2);
            for (i, row) in visible.iter().enumerate() {
                if group != row.group {
                    group = row.group;
                    let tone = if group == "Running" { ui::MINT_TEXT } else { ui::MUTED };
                    line(frame, y, Line::styled(group, color(colors, tone).add_modifier(Modifier::BOLD)));
                    y += 1;
                }
                if width < 6 || y + 1 >= footer { break; }
                let is_current = matches!(&row.target, Destination::Running(window) if window == origin.as_ref());
                let entry = SessionRow { title: &row.title, cwd: &row.cwd, state: row.state, selected: is_current, marked: false, spinner: '◐' };
                entry.title(frame, Rect::new(1, y, width, 1), colors, Some(KEYS[i] as char));
                entry.detail(frame, Rect::new(1, y + 1, width, 1), colors, "");
                y += 2;
            }
            if load { line(frame, footer, "Loading history…"); }
            else if !status.is_empty() { line(frame, footer, status.clone()); }
            else if snapshot.remaining && page == last { line(frame, footer, "→ Load more"); }
            else if last > 0 { line(frame, footer, format!("←/→ Page {}/{}", page + 1, last + 1)); }
            else if visible.is_empty() { line(frame, 2, "No saved sessions."); }
            rule(frame, footer + 1, colors);
            let help = if width < 26 { " Exit · Esc" } else { " Exit · Esc Close" };
            line(frame, footer + 2, Line::from(vec![Span::styled("q/Alt+Q", color(colors, ui::AMBER)), Span::styled(help, color(colors, ui::MUTED))]));
        })?;
        if load && !event::poll(Duration::from_millis(25))? {
            continue;
        }
        let Some(input) = key(event::read()?) else {
            continue;
        };
        if close(input, 's') {
            return Ok(());
        }
        if alt(input, 'q') {
            return tmux::detach(client);
        }
        if input.modifiers != KeyModifiers::NONE {
            continue;
        }
        match input.code {
            KeyCode::Char('q') => return tmux::detach(client),
            KeyCode::Left | KeyCode::PageUp => page = page.saturating_sub(1),
            KeyCode::Right | KeyCode::PageDown if page < last => page += 1,
            KeyCode::Right | KeyCode::PageDown if snapshot.remaining && !load => {
                load = true;
                want_older = true;
                if let Some(worker) = &index {
                    let _ = worker.next.send(());
                }
            }
            KeyCode::Char(ch) if ch.is_ascii() => {
                let Some(target) = KEYS
                    .iter()
                    .position(|&label| label == ch as u8)
                    .and_then(|i| visible.get(i))
                    .map(|row| row.target.clone())
                else {
                    continue;
                };
                let result = match target {
                    Destination::Running(window) => manager.switch(&window),
                    Destination::Saved(session) => {
                        let root = tmux::pane_path(pane, "#{@pis-root}")?;
                        terminal.draw(|frame| {
                            line(frame, 1, format!("Opening {}…", session.title));
                            line(frame, 3, "Esc Cancel");
                        })?;
                        manager
                            .open(&root, Some(&session), None, true, |_| {
                                if event::poll(Duration::ZERO)?
                                    && let Some(key) = key(event::read()?)
                                {
                                    return Ok(close(key, 's'));
                                }
                                Ok(false)
                            })
                            .and_then(|id| manager.switch(&id))
                    }
                };
                match result {
                    Ok(()) => return Ok(()),
                    Err(error) => status = error.to_string(),
                }
            }
            _ => {}
        }
    }
}

fn hop_rows(
    snapshot: &Snapshot,
    running: &[(PathBuf, tmux::ActiveWindow)],
    titles: &HashMap<PathBuf, Session>,
) -> Vec<HopRow> {
    let saved: HashMap<_, _> = snapshot
        .sessions
        .iter()
        .map(|session| (&session.path, session))
        .collect();
    let live: HashSet<_> = running.iter().map(|(path, _)| path).collect();
    let mut rows = Vec::new();
    for (path, window) in running {
        let (title, cwd) = saved
            .get(path)
            .map(|s| (&s.title, &s.cwd))
            .or_else(|| titles.get(path).map(|s| (&s.title, &s.cwd)))
            .map_or_else(
                || ("New session".into(), window.cwd.clone()),
                |(title, cwd)| (title.clone(), cwd.clone()),
            );
        rows.push(HopRow {
            group: "Running",
            title,
            cwd,
            state: Some(window.state),
            target: Destination::Running(window.id.clone()),
        });
    }
    rows.extend(
        snapshot
            .sessions
            .iter()
            .filter(|saved| !live.contains(&saved.path))
            .map(|saved| HopRow {
                group: session::age_heading(saved.modified),
                title: saved.title.clone(),
                cwd: saved.cwd.clone(),
                state: None,
                target: Destination::Saved(saved.session()),
            }),
    );
    rows
}

fn artifact_list(terminal: &mut DefaultTerminal, pane: &str, client: &str) -> io::Result<()> {
    let path = tmux::pane_path(pane, "#{@pis-file}")?;
    let mut status = String::new();
    let targets = if path.as_os_str().is_empty() {
        vec![]
    } else {
        artifacts::read(&path, &std::env::current_dir()?).unwrap_or_else(|error| {
            status = error.to_string();
            vec![]
        })
    };
    execute!(io::stdout(), EnableMouseCapture)?;
    let result = artifact_events(terminal, &targets, status, client);
    let _ = execute!(io::stdout(), DisableMouseCapture);
    result
}

const ARTIFACT_START: u16 = 3;
const ARTIFACT_ROWS: u16 = 3;

fn artifact_events(
    terminal: &mut DefaultTerminal,
    targets: &[Artifact],
    mut status: String,
    client: &str,
) -> io::Result<()> {
    let colors = std::env::var_os("NO_COLOR").is_none();
    let mut selected = 0usize;
    let mut click = None::<(usize, Instant)>;
    loop {
        let count = usize::from(terminal.size()?.height.saturating_sub(7) / ARTIFACT_ROWS).max(1);
        let top = selected / count * count;
        terminal.draw(|frame| {
            draw_artifacts(frame, targets, top, count, selected, &status, colors);
        })?;
        let previous = selected;
        let open = match event::read()? {
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                let Some(row) = mouse.row.checked_sub(ARTIFACT_START) else {
                    continue;
                };
                let item = usize::from(row / ARTIFACT_ROWS);
                let at = top + item;
                if item >= count || at >= targets.len() || row % ARTIFACT_ROWS >= 2 {
                    continue;
                }
                let double = click.is_some_and(|(last, time)| {
                    last == at && time.elapsed() <= Duration::from_millis(400)
                });
                selected = at;
                click = Some((at, Instant::now()));
                double
            }
            input => {
                let Some(input) = key(input) else { continue };
                if alt(input, 'q') {
                    return tmux::detach(client);
                }
                if close(input, 'o') || input.code == KeyCode::Char('q') {
                    return Ok(());
                }
                match input.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = selected.saturating_sub(1);
                        false
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        selected = (selected + 1).min(targets.len().saturating_sub(1));
                        false
                    }
                    KeyCode::Enter => true,
                    _ => false,
                }
            }
        };
        if previous != selected {
            status.clear();
        }
        if open && let Some(artifact) = targets.get(selected) {
            match artifact.target.open() {
                Ok(()) => return Ok(()),
                Err(error) => status = error.to_string(),
            }
        }
    }
}

fn draw_artifacts(
    frame: &mut Frame,
    targets: &[Artifact],
    top: usize,
    count: usize,
    selected: usize,
    status: &str,
    colors: bool,
) {
    let area = frame.area();
    let width = area.width.saturating_sub(4);
    let footer = area.height.saturating_sub(4);
    if width < 8 || footer < ARTIFACT_START {
        return;
    }
    let quiet = color(colors, ui::MUTED);
    line(
        frame,
        0,
        Line::from(vec![
            Span::styled("Artifacts", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(format!("  ·  Last reply  ·  {}", targets.len()), quiet),
        ]),
    );
    rule(frame, 1, colors);
    for (offset, artifact) in targets.iter().skip(top).take(count).enumerate() {
        let y = ARTIFACT_START + offset as u16 * ARTIFACT_ROWS;
        if y + 1 >= footer {
            break;
        }
        let active = top + offset == selected;
        if active && colors {
            frame.buffer_mut().set_style(
                Rect::new(1, y, area.width - 2, 2),
                Style::default().bg(ui::SELECTED_BG),
            );
        }
        let title_style = if active {
            color(colors, ui::SELECTED_TEXT).add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        let tone = if matches!(artifact.target, Target::Url(_)) {
            ui::MINT_TEXT
        } else {
            ui::AMBER_SOFT
        };
        let kind = ui::truncate(&artifact.kind, 8);
        let kind_width = unicode_width::UnicodeWidthStr::width(kind.as_str()) as u16;
        let title_width = width.saturating_sub(kind_width + 4);
        ui::text(
            frame,
            2,
            y,
            2,
            Line::styled(if active { ">" } else { " " }, title_style),
        );
        ui::text(
            frame,
            4,
            y,
            title_width,
            Line::styled(
                ui::truncate(&artifact.title, usize::from(title_width)),
                title_style,
            ),
        );
        ui::text(
            frame,
            area.width - 2 - kind_width,
            y,
            kind_width,
            Line::styled(kind, color(colors, tone)),
        );
        ui::text(
            frame,
            4,
            y + 1,
            width - 2,
            Line::styled(
                ui::truncate(&artifact.detail, usize::from(width - 2)),
                if active {
                    color(colors, ui::SELECTED_DETAIL)
                } else {
                    quiet
                },
            ),
        );
    }
    if targets.is_empty() {
        line(
            frame,
            ARTIFACT_START,
            Line::styled("No artifacts in the last reply.", quiet),
        );
    }
    rule(frame, footer, colors);
    line(
        frame,
        footer + 1,
        Line::from(vec![
            Span::styled("Enter", color(colors, ui::AMBER)),
            Span::styled(" / double-click Open · Esc Close", quiet),
        ]),
    );
    if status.is_empty() {
        if let Some(artifact) = targets.get(selected) {
            let hint = match artifact.target {
                Target::File(_) => "Opens in your default app",
                Target::Url(_) => "Opens in your default browser",
            };
            line(
                frame,
                footer + 2,
                Line::styled(hint, color(colors, ui::MINT_TEXT)),
            );
        }
    } else {
        line(
            frame,
            footer + 2,
            Line::styled(
                ui::truncate(status, usize::from(width)),
                color(colors, Color::Rgb(239, 170, 161)),
            ),
        );
    }
    if targets.len() > count {
        line(
            frame,
            footer + 3,
            Line::styled(
                format!("↑/↓ Select · {}/{}", selected + 1, targets.len()),
                quiet,
            ),
        );
    }
}
