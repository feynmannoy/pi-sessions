use crate::{
    artifacts::{self, Target},
    session::{self, FileKey, Session},
    tmux::{self, Manager, WindowState},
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
    style::{Modifier, Style},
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
        "artifacts" => artifact_list(terminal, &pane),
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

fn close(key: KeyEvent, shortcut: char) -> bool {
    key.code == KeyCode::Esc
        || key.code == KeyCode::Char(shortcut) && key.modifiers.contains(KeyModifiers::ALT)
}

#[derive(Clone)]
struct HopRow {
    group: &'static str,
    title: String,
    target: Destination,
}

#[derive(Clone)]
enum Destination {
    Running(String),
    Saved(Session),
}

fn hop(terminal: &mut DefaultTerminal, pane: &str, client: &str) -> io::Result<()> {
    let manager = Manager::for_popup(pane)?;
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
            let title = FileKey::read(path.clone())
                .ok()
                .and_then(session::metadata_prefix)?
                .title;
            Some((path.clone(), title))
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
        let count = usize::from(terminal.size()?.height.saturating_sub(7)).clamp(1, KEYS.len());
        let last = rows.len().saturating_sub(1) / count;
        page = page.min(last);
        let visible = &rows[(page * count).min(rows.len())..((page + 1) * count).min(rows.len())];
        terminal.draw(|frame| {
            let mut y = 0;
            let mut group = "";
            for (i, row) in visible.iter().enumerate() {
                if group != row.group {
                    group = row.group;
                    line(
                        frame,
                        y,
                        Line::styled(group, Style::default().add_modifier(Modifier::BOLD)),
                    );
                    y += 1;
                }
                if frame.area().width < 8 || y >= frame.area().height.saturating_sub(2) {
                    break;
                }
                let width = frame.area().width - 7;
                frame.render_widget(
                    Paragraph::new(row.title.as_str()),
                    Rect::new(1, y, width, 1),
                );
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        format!("[{}]", KEYS[i] as char),
                        Style::default().add_modifier(Modifier::REVERSED),
                    )),
                    Rect::new(width + 2, y, 3, 1),
                );
                y += 1;
            }
            let footer = frame.area().height.saturating_sub(2);
            if load {
                line(frame, footer, "Loading history…");
            } else if !status.is_empty() {
                line(frame, footer, status.clone());
            } else if snapshot.remaining && page == last {
                line(frame, footer, "→ Load more");
            } else if last > 0 {
                line(frame, footer, format!("←/→ Page {}/{}", page + 1, last + 1));
            } else if visible.is_empty() {
                line(frame, 0, "No saved sessions.");
            }
            line(frame, footer + 1, "q Exit pis · Esc Close");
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
    titles: &HashMap<PathBuf, String>,
) -> Vec<HopRow> {
    let saved: HashMap<_, _> = snapshot
        .sessions
        .iter()
        .map(|session| (&session.path, session))
        .collect();
    let live: HashSet<_> = running.iter().map(|(path, _)| path).collect();
    let mut rows = Vec::new();
    for (path, window) in running {
        let state = match window.state {
            WindowState::Working => "◐ ",
            WindowState::Complete => "✓ ",
            WindowState::Idle => "",
        };
        let title = saved
            .get(path)
            .map(|s| s.title.as_str())
            .or_else(|| titles.get(path).map(String::as_str))
            .unwrap_or("New session");
        rows.push(HopRow {
            group: "Running",
            title: format!("{state}{title}"),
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
                target: Destination::Saved(saved.session()),
            }),
    );
    rows
}

fn artifact_list(terminal: &mut DefaultTerminal, pane: &str) -> io::Result<()> {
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
    let result = artifact_events(terminal, &targets, status);
    let _ = execute!(io::stdout(), DisableMouseCapture);
    result
}

fn artifact_events(
    terminal: &mut DefaultTerminal,
    targets: &[Target],
    mut status: String,
) -> io::Result<()> {
    let mut selected = 0usize;
    let mut click = None::<(usize, Instant)>;
    loop {
        let count = usize::from(terminal.size()?.height.saturating_sub(3)).max(1);
        let top = selected / count * count;
        terminal.draw(|frame| {
            if targets.is_empty() {
                line(frame, 0, "No artifacts in the last reply.");
            }
            for (i, target) in targets.iter().skip(top).take(count).enumerate() {
                let style = if top + i == selected {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                line(
                    frame,
                    i as u16,
                    Line::styled(session::single_line(&target.label()), style),
                );
            }
            let footer = frame.area().height.saturating_sub(2);
            line(frame, footer, status.clone());
            line(frame, footer + 1, "Enter / double-click Open · Esc Close");
        })?;
        let open = match event::read()? {
            Event::Mouse(mouse)
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && usize::from(mouse.row) < count =>
            {
                let at = top + usize::from(mouse.row);
                if at >= targets.len() {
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
        if open && let Some(target) = targets.get(selected) {
            match target.open() {
                Ok(()) => return Ok(()),
                Err(error) => status = error.to_string(),
            }
        }
    }
}
