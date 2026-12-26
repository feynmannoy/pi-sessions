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
    if mode == "yazi" {
        return yazi();
    }
    with_terminal(|terminal| match mode.as_str() {
        "hop" => hop(terminal, &pane),
        "artifacts" => artifact_list(terminal, &pane),
        _ => Err(io::Error::other("unknown popup")),
    })
}

fn yazi() -> io::Result<()> {
    // Like yazi.nvim, give Yazi a terminal emulator to answer its probes.
    // A bare tmux popup can drop the second probe, delaying quit by five seconds.
    let _ = Command::new("nvim")
        .args([
            "-u",
            "NONE",
            "-i",
            "NONE",
            "-n",
            "-c",
            "set termguicolors laststatus=0 noshowmode noruler cmdheight=0 ttimeout ttimeoutlen=20",
            "-c",
            r#"lua if vim.fn.executable('yazi') == 0 then
                vim.api.nvim_err_writeln('Could not start Yazi: yazi is not in PATH')
                return
            end
            local opts = {on_exit = function() vim.cmd('qa!') end}
            if vim.fn.has('nvim-0.11') == 1 then
                opts.term = true
                vim.fn.jobstart({'yazi'}, opts)
            else
                vim.fn.termopen({'yazi'}, opts)
            end
            vim.keymap.set('t', '<Esc>', '<Esc>', {buffer = 0, nowait = true})
            vim.cmd.startinsert()"#,
        ])
        .exec();
    let error = Command::new("yazi").exec();
    with_terminal(|terminal| notice(terminal, &format!("Could not start Yazi: {error}")))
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

fn hop(terminal: &mut DefaultTerminal, pane: &str) -> io::Result<()> {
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
    let mut selected = rows
        .iter()
        .position(
            |row| matches!(&row.target, Destination::Running(window) if window == origin.as_ref()),
        )
        .unwrap_or(0);
    let mut top = 0;
    let mut pending_g = false;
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
        let more = snapshot.remaining || want_older;
        let total = rows.len() + usize::from(more);
        let last = total.saturating_sub(1);
        selected = selected.min(last);
        top = top.min(selected);
        let height = terminal.size()?.height;
        let footer = height.saturating_sub(4);
        let space = footer.saturating_sub(2);
        let half = (usize::from(space) / 4).max(1);
        while top < selected && hop_end(&rows, more, top, space) <= selected {
            top += 1;
        }
        let end = hop_end(&rows, more, top, space);
        terminal.draw(|frame| {
            line(
                frame,
                0,
                Line::styled("Pi sessions", Style::default().add_modifier(Modifier::BOLD)),
            );
            rule(frame, 1, colors);
            let mut y = 2;
            let mut group = "";
            let width = frame.area().width.saturating_sub(2);
            for (i, row) in rows.iter().enumerate().take(end).skip(top) {
                if group != row.group {
                    group = row.group;
                    let tone = if group == "Running" {
                        ui::MINT_TEXT
                    } else {
                        ui::MUTED
                    };
                    line(
                        frame,
                        y,
                        Line::styled(group, color(colors, tone).add_modifier(Modifier::BOLD)),
                    );
                    y += 1;
                }
                let entry = SessionRow {
                    title: &row.title,
                    cwd: &row.cwd,
                    state: row.state,
                    selected: i == selected,
                    marked: false,
                    spinner: '◐',
                };
                entry.title(frame, Rect::new(1, y, width, 1), colors);
                entry.detail(frame, Rect::new(1, y + 1, width, 1), colors, "");
                y += 2;
            }
            if end > rows.len() {
                let label = if load { "Loading more…" } else { "Load more" };
                let (prefix, style) = if selected == rows.len() {
                    (
                        "> ",
                        color(colors, ui::SELECTED_TEXT).add_modifier(Modifier::BOLD),
                    )
                } else {
                    ("  ", color(colors, ui::AMBER))
                };
                line(frame, y, Line::styled(format!("{prefix}{label}"), style));
            } else if total == 0 && !load {
                line(frame, 2, "No saved sessions.");
            }
            if load && !want_older {
                line(frame, footer, "Loading history…");
            } else if !status.is_empty() {
                line(frame, footer, status.clone());
            }
            rule(frame, footer + 1, colors);
            line(
                frame,
                footer + 2,
                Line::styled("j/k gg ^U/D Enter", color(colors, ui::MUTED)),
            );
            line(
                frame,
                footer + 3,
                Line::styled("Esc Close · ^Q End Pi", color(colors, ui::MUTED)),
            );
        })?;
        if load && !event::poll(Duration::from_millis(25))? {
            continue;
        }
        let Some(input) = key(event::read()?) else {
            continue;
        };
        if close(input, 's') || input.code == KeyCode::Char('q') && input.modifiers.is_empty() {
            return Ok(());
        }
        if ctrl(input, 'q') {
            return tmux::close_pi(pane);
        }
        if input.code != KeyCode::Char('g') || input.modifiers != KeyModifiers::NONE {
            pending_g = false;
        }
        status.clear();
        match (input.code, input.modifiers) {
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => selected = selected.saturating_sub(half),
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => selected = (selected + half).min(last),
            (KeyCode::Char('k') | KeyCode::Up, KeyModifiers::NONE) => {
                selected = selected.saturating_sub(1)
            }
            (KeyCode::Char('j') | KeyCode::Down, KeyModifiers::NONE) => {
                selected = (selected + 1).min(last)
            }
            (KeyCode::Char('g'), KeyModifiers::NONE) => {
                if pending_g {
                    selected = 0;
                }
                pending_g = !pending_g;
            }
            (KeyCode::Char('G'), KeyModifiers::SHIFT | KeyModifiers::NONE) => {
                selected = rows.len().saturating_sub(1)
            }
            (KeyCode::Enter, KeyModifiers::NONE)
                if selected == rows.len() && snapshot.remaining && !load =>
            {
                load = true;
                want_older = true;
                if let Some(worker) = &index {
                    let _ = worker.next.send(());
                }
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                let Some(target) = rows.get(selected).map(|row| row.target.clone()) else {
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

fn hop_end(rows: &[HopRow], more: bool, top: usize, mut space: u16) -> usize {
    let mut group = "";
    let mut end = top;
    for row in rows.iter().skip(top) {
        let height = 2 + u16::from(row.group != group);
        if height > space {
            return end;
        }
        space -= height;
        group = row.group;
        end += 1;
    }
    end + usize::from(more && space > 0)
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
                    return tmux::close_pi(pane);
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
            Span::styled(" Open · Esc Close", quiet),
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
