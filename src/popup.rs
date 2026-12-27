mod workspace;

use crate::{
    Action, App, Index, Previews, Selection, Switcher,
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
    text::{Line, Span},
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

pub(crate) fn save_snapshot(path: &Path, sessions: &[Session]) -> io::Result<()> {
    let file = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| io::Error::other("missing snapshot directory"))?,
    )?;
    let sessions = sessions
        .iter()
        .filter(|session| session.file.path.to_str().is_some() && session.cwd.to_str().is_some())
        .map(Saved::from)
        .collect();
    serde_json::to_writer(file.as_file(), &Snapshot { sessions })?;
    file.persist(path)?;
    Ok(())
}

fn read_snapshot(path: &Path) -> Option<Snapshot> {
    serde_json::from_reader(BufReader::new(File::open(path).ok()?)).ok()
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
        Some(mode @ ("artifacts" | "workspace")) => {
            let pane = args
                .next()
                .and_then(|id| id.into_string().ok())
                .ok_or_else(missing)?;
            with_terminal(|terminal| match mode {
                "artifacts" => artifact_list(terminal, &pane),
                _ => workspace::run(terminal, &pane),
            })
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
    let mut app = App::new(
        index,
        Some(Previews::new(Default::default())),
        manager.running()?,
    );
    app.switcher = Some(Switcher::default());
    app.restore = Some(Selection::Window(origin));
    if let Some(snapshot) = snapshot {
        app.loading = false;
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

const ARTIFACT_START: u16 = 2;
const ARTIFACT_ROWS: u16 = 2;

fn artifact_events(
    terminal: &mut DefaultTerminal,
    targets: &[Artifact],
    mut status: String,
    pane: &str,
) -> io::Result<()> {
    let colors = std::env::var_os("NO_COLOR").is_none();
    let mut selected = 0usize;
    let mut click = None::<(usize, Instant)>;
    let mut top = 0;
    loop {
        let count =
            usize::from(terminal.size()?.height.saturating_sub(ARTIFACT_START + 1) / ARTIFACT_ROWS);
        top = ui::scroll_top(top, selected, count);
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
                if item >= count || at >= targets.len() {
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
    let width = area.width.saturating_sub(2);
    let footer = area.height.saturating_sub(1);
    if width < 8 || footer < ARTIFACT_START {
        return;
    }
    let quiet = color(colors, ui::MUTED);
    let strong = Style::default().add_modifier(Modifier::BOLD);
    let summary = if targets.is_empty() {
        String::new()
    } else {
        format!("Last reply · {}", targets.len())
    };
    let summary_width = unicode_width::UnicodeWidthStr::width(summary.as_str()) as u16;
    line(frame, 0, Line::styled("Artifacts", strong));
    if !summary.is_empty() && width >= summary_width + 11 {
        ui::text(
            frame,
            area.width - 1 - summary_width,
            0,
            summary_width,
            Line::styled(summary, quiet),
        );
    }

    for (offset, artifact) in targets.iter().skip(top).take(count).enumerate() {
        let y = ARTIFACT_START + offset as u16 * ARTIFACT_ROWS;
        let active = top + offset == selected;
        if active {
            ui::popup_selection(frame, Rect::new(1, y, width, ARTIFACT_ROWS), colors, true);
        }
        let title_style = if active { Style::default() } else { strong };
        let kind = if width >= 36 {
            ui::truncate(&artifact.kind, 8)
        } else {
            String::new()
        };
        let kind_width = unicode_width::UnicodeWidthStr::width(kind.as_str()) as u16;
        let title_width = width - 2 - if kind_width > 0 { kind_width + 2 } else { 0 };
        line(
            frame,
            y,
            Line::from(vec![
                ui::popup_marker(active, colors),
                Span::styled(
                    ui::truncate(&artifact.title, usize::from(title_width)),
                    title_style,
                ),
            ]),
        );
        ui::text(
            frame,
            area.width - 1 - kind_width,
            y,
            kind_width,
            Line::styled(kind, quiet),
        );
        ui::text(
            frame,
            3,
            y + 1,
            width - 2,
            Line::styled(
                ui::truncate(&artifact.detail, usize::from(width - 2)),
                quiet,
            ),
        );
    }
    if targets.is_empty() {
        frame.render_widget(
            Paragraph::new("No artifacts in the last reply.")
                .style(quiet)
                .wrap(Wrap { trim: true }),
            Rect::new(1, ARTIFACT_START, width, footer - ARTIFACT_START),
        );
    }
    let hint = if targets.is_empty() {
        "Esc Close"
    } else {
        "Enter Open · Esc"
    };
    if status.is_empty() {
        line(frame, footer, Line::styled(hint, quiet));
        if targets.len() > count && !targets.is_empty() {
            let position = format!("{}/{}", selected + 1, targets.len());
            let length = position.len() as u16;
            if usize::from(width) >= hint.len() + position.len() + 2 {
                ui::text(
                    frame,
                    area.width - 1 - length,
                    footer,
                    length,
                    Line::styled(position, quiet),
                );
            }
        }
    } else {
        line(
            frame,
            footer,
            Line::styled(
                ui::truncate(status, usize::from(width)),
                color(colors, Color::LightRed),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn artifact_selection_uses_the_switcher_palette_for_both_rows() {
        let targets = [Artifact {
            target: artifacts::Target::File("/project/a.txt".into()),
            title: "a.txt".into(),
            detail: "./a.txt".into(),
            kind: "TXT".into(),
        }];
        let mut terminal = Terminal::new(TestBackend::new(56, 11)).unwrap();
        terminal
            .draw(|frame| draw_artifacts(frame, &targets, 0, 4, 0, "", true))
            .unwrap();
        let screen = terminal.backend().buffer();
        let marker = &screen[(1, ARTIFACT_START)];
        assert_eq!(marker.symbol(), ">");
        assert_eq!(marker.fg, ui::POPUP_ACCENT);
        let detail = &screen[(3, ARTIFACT_START + 1)];
        assert_eq!(detail.symbol(), ".");
        assert_eq!(detail.fg, ui::MUTED);
        assert_eq!(marker.bg, Color::Rgb(45, 59, 75));
        assert_eq!(detail.bg, marker.bg);
    }
}
