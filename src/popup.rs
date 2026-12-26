use crate::{
    Action, App, Index, Selection,
    artifacts::{self, Artifact},
    ops::Pi,
    session::{FileKey, Session},
    tmux::{self, Manager},
    ui::{self, color},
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
    text::Line,
    widgets::{Paragraph, Wrap},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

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
    fn into_session(self) -> Session {
        Session {
            file: FileKey {
                path: self.path,
                modified: self.modified,
                size: self.size,
            },
            cwd: self.cwd,
            title: self.title,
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

fn read_snapshot(path: &Path) -> Option<Snapshot> {
    serde_json::from_reader(BufReader::new(File::open(path).ok()?)).ok()
}

pub(crate) fn revealed_from_snapshot(path: &Path) -> impl Iterator<Item = PathBuf> {
    read_snapshot(path)
        .into_iter()
        .flat_map(|snapshot| snapshot.sessions)
        .map(Saved::into_session)
        .filter(|session| !session.file.recent())
        .map(|session| session.file.path)
}

pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let missing = || io::Error::other("missing popup context");
    match args.next().as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("hop") => {
            let mut id = || {
                args.next()
                    .and_then(|id| id.into_string().ok())
                    .ok_or_else(missing)
            };
            let manager = Manager::from_ids(id()?, id()?);
            let origin = id()?;
            let root = args.next().map(PathBuf::from).ok_or_else(missing)?;
            let cache = args.next().map(PathBuf::from).unwrap_or_default();
            with_terminal(|terminal| hop(terminal, manager, origin, root, cache))
        }
        Some("artifacts") => {
            let pane = args
                .next()
                .and_then(|id| id.into_string().ok())
                .ok_or_else(missing)?;
            with_terminal(|terminal| artifact_list(terminal, &pane))
        }
        _ => Err(io::Error::other("unknown popup")),
    }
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

fn key(event: Event) -> Option<KeyEvent> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(key),
        _ => None,
    }
}

fn ctrl(key: KeyEvent, ch: char) -> bool {
    key.code == KeyCode::Char(ch) && key.modifiers == KeyModifiers::CONTROL
}

fn close(key: KeyEvent, shortcut: char) -> bool {
    key.code == KeyCode::Esc || ctrl(key, shortcut)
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

fn hop(
    terminal: &mut DefaultTerminal,
    manager: Manager,
    origin: String,
    root: PathBuf,
    cache_path: PathBuf,
) -> io::Result<()> {
    let snapshot = read_snapshot(&cache_path);
    let index = snapshot.is_none().then(|| {
        Index::new(
            root.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
        )
    });
    let mut app = App::new(index, None, manager.running()?);
    app.sidebar = Some(root.clone());
    app.restore = Some(Selection::Window(origin));
    if let Some(snapshot) = snapshot {
        app.loading = false;
        app.remaining = snapshot.remaining;
        app.sessions = snapshot
            .sessions
            .into_iter()
            .map(Saved::into_session)
            .collect();
    }
    app.rebuild_rows();
    let pi = Pi {
        session_dir: Some(root.clone()),
    };
    let (_send, catalogue) = std::sync::mpsc::channel();
    let mut windows = HashMap::new();
    loop {
        let action = app.run(terminal, &catalogue, &mut windows, &pi, &manager)?;
        let visit = match action {
            Action::Quit => break,
            Action::Visit(window) => Ok(window),
            Action::Launch(launch) => app.launch(terminal, &windows, &manager, &root, &launch),
        };
        match visit.and_then(|window| manager.switch(&window)) {
            Ok(()) => break,
            Err(error) => app.status = error.to_string(),
        }
    }
    // Do not publish an interrupted initial batch or rewrite an unchanged snapshot.
    if !app.loading
        && !cache_path.as_os_str().is_empty()
        && (app.index.is_some() || app.history_changed)
    {
        let _ = save_snapshot(&cache_path, &app.sessions, app.remaining);
    }
    Ok(())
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
    let result = artifact_events(terminal, &targets, status, pane);
    let _ = execute!(io::stdout(), DisableMouseCapture);
    result
}

const ARTIFACT_START: u16 = 3;
const ARTIFACT_ROWS: u16 = 3;

fn artifact_events(
    terminal: &mut DefaultTerminal,
    targets: &[Artifact],
    mut status: String,
    pane: &str,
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
                if ctrl(input, 'q') {
                    return tmux::back_to_picker(pane);
                }
                if close(input, 'o') {
                    return Ok(());
                }
                if !input.modifiers.is_empty() {
                    continue;
                }
                match input.code {
                    KeyCode::Char('q') => return Ok(()),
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
        Line::styled("Artifacts", Style::default().add_modifier(Modifier::BOLD)),
    );
    rule(frame, 1, colors);
    if !targets.is_empty() {
        line(
            frame,
            2,
            Line::styled(format!("Last reply · {}", targets.len()), quiet),
        );
    }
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
        let tone = if active {
            ui::SELECTED_DETAIL
        } else {
            ui::MUTED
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
            Line::styled(
                "No artifacts yet",
                Style::default().add_modifier(Modifier::BOLD),
            ),
        );
        let y = ARTIFACT_START + 2;
        if footer > y {
            frame.render_widget(
                Paragraph::new("Files and links from the last reply appear here.")
                    .style(quiet)
                    .wrap(Wrap { trim: true }),
                Rect::new(1, y, area.width - 2, footer - y),
            );
        }
    }
    rule(frame, footer, colors);
    if !targets.is_empty() {
        line(
            frame,
            footer + 1,
            Line::styled("Enter Open", color(colors, ui::SELECTED_TEXT)),
        );
    }
    line(frame, footer + 2, Line::styled("Esc Close", quiet));
    if !status.is_empty() {
        line(
            frame,
            footer + 1,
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
