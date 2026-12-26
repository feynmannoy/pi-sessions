mod artifacts;
mod ops;
mod popup;
mod session;
mod tmux;
mod ui;
mod worker;

use crate::{
    ops::Pi,
    session::{FileKey, Model, Preview, Session},
    worker::{DiscoveryCache, Index, IndexCache, PreviewCache, Previews},
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;
use std::{
    collections::{HashMap, HashSet},
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

const KEYS: &str = "Keys: j/k Move · gg/G First/last loaded · Ctrl+U/D Half page · PgUp/PgDn Preview\n      Enter/o/l Open or activate Load more · a New · r Rename · Space Mark · d Trash · q/Esc Quit";

enum Action {
    Quit,
    Visit(String),
    Launch {
        session: Option<Session>,
        cwd: Option<PathBuf>,
        open: bool,
    },
}

struct Mutation {
    status: String,
    updated: Option<Session>,
    removed: Vec<PathBuf>,
}

#[derive(Clone, Copy)]
enum Row {
    Heading(&'static str),
    Running(usize),
    Session(usize, bool),
    Live(usize, bool),
    Blank,
    More,
}

enum NewDialog {
    Edit {
        directory: String,
        base: PathBuf,
        error: Option<String>,
    },
    Confirm {
        directory: PathBuf,
        base: PathBuf,
    },
}

enum Dialog {
    New(NewDialog),
    Rename(String),
    Trash(Vec<Session>),
}

struct LiveWindow {
    path: PathBuf,
    file: Option<FileKey>,
    cwd: PathBuf,
    id: String,
    title: String,
    state: tmux::WindowState,
}

enum Selection {
    File(PathBuf),
    Window(String),
}

struct App {
    index: Index,
    previews: Previews,
    sessions: Vec<Session>,
    selected: usize,
    top: usize,
    offset: u16,
    remaining: bool,
    loading: bool,
    revealing: bool,
    revealed: HashSet<PathBuf>,
    rows: Vec<Row>,
    positions: Vec<usize>,
    pending: Option<Receiver<Mutation>>,
    restore: Option<Selection>,
    desired: Option<FileKey>,
    preview: Option<Arc<Preview>>,
    preview_layout: ui::PreviewLayout,
    status: String,
    opening: Option<(&'static str, char)>,
    spinner: char,
    active: Vec<(PathBuf, tmux::ActiveWindow)>,
    live: Vec<LiveWindow>,
    marked: HashSet<PathBuf>,
    dialog: Option<Dialog>,
    pending_g: bool,
    colors: bool,
}

impl App {
    fn current_row(&self) -> Option<Row> {
        self.rows.get(*self.positions.get(self.selected)?).copied()
    }

    fn current(&self) -> Option<&Session> {
        match self.current_row()? {
            Row::Session(index, _) => self.sessions.get(index),
            _ => None,
        }
    }

    fn current_live(&self) -> Option<&LiveWindow> {
        match self.current_row()? {
            Row::Live(index, _) => self.live.get(index),
            _ => None,
        }
    }

    fn selection(&self) -> Option<Selection> {
        self.current()
            .map(|session| Selection::File(session.file.path.clone()))
            .or_else(|| {
                self.current_live()
                    .map(|window| Selection::Window(window.id.clone()))
            })
    }

    fn active_window(&self, path: &Path) -> Option<&tmux::ActiveWindow> {
        self.active
            .iter()
            .find(|(file, _)| file == path)
            .map(|(_, window)| window)
    }

    fn new_session_directory(&self, base: &Path) -> PathBuf {
        self.current()
            .map(|session| &session.cwd)
            .or_else(|| {
                self.current_live()
                    .map(|window| &window.cwd)
                    .filter(|cwd| cwd.is_absolute())
            })
            .map_or_else(|| base.to_owned(), |cwd| cwd.clone())
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.positions.clear();
        self.live.clear();
        let running_paths: HashSet<&Path> =
            self.active.iter().map(|(path, _)| path.as_path()).collect();
        if !self.active.is_empty() {
            let indexed: HashMap<_, _> = self
                .sessions
                .iter()
                .enumerate()
                .filter(|(_, session)| running_paths.contains(session.file.path.as_path()))
                .map(|(index, session)| (session.file.path.as_path(), index))
                .collect();
            self.rows.push(Row::Running(self.active.len()));
            for (path, window) in &self.active {
                self.positions.push(self.rows.len());
                if let Some(&index) = indexed.get(path.as_path()) {
                    self.rows
                        .extend([Row::Session(index, false), Row::Session(index, true)]);
                } else {
                    let file = FileKey::read(path.clone()).ok();
                    let metadata = file.clone().and_then(session::metadata_prefix);
                    let index = self.live.len();
                    self.rows
                        .extend([Row::Live(index, false), Row::Live(index, true)]);
                    let (title, cwd) = metadata.map_or_else(
                        || ("New session".into(), window.cwd.clone()),
                        |s| (s.title, s.cwd),
                    );
                    self.live.push(LiveWindow {
                        path: path.clone(),
                        file,
                        cwd,
                        id: window.id.clone(),
                        title,
                        state: window.state,
                    });
                }
            }
        }
        let mut group = "";
        for (i, session) in self.sessions.iter().enumerate() {
            if running_paths.contains(session.file.path.as_path()) {
                continue;
            }
            let heading = session::age_heading(session.file.modified);
            if group != heading {
                if !self.rows.is_empty() {
                    self.rows.push(Row::Blank);
                }
                self.rows.push(Row::Heading(heading));
                group = heading;
            }
            self.positions.push(self.rows.len());
            self.rows
                .extend([Row::Session(i, false), Row::Session(i, true)]);
        }
        if self.remaining && !self.loading || self.revealing {
            if !self.rows.is_empty() {
                self.rows.push(Row::Blank);
            }
            self.positions.push(self.rows.len());
            self.rows.push(Row::More);
        }
        if let Some(selection) = &self.restore
            && let Some(index) =
                self.positions
                    .iter()
                    .position(|&row| match (self.rows[row], selection) {
                        (Row::Session(index, _), Selection::File(path)) => {
                            &self.sessions[index].file.path == path
                        }
                        (Row::Live(index, _), Selection::File(path)) => {
                            &self.live[index].path == path
                        }
                        (Row::Live(index, _), Selection::Window(id)) => &self.live[index].id == id,
                        (Row::Session(index, _), Selection::Window(id)) => self
                            .active_window(&self.sessions[index].file.path)
                            .is_some_and(|window| &window.id == id),
                        _ => false,
                    })
        {
            self.selected = index;
            self.restore = None;
        }
        self.selected = self.selected.min(self.positions.len().saturating_sub(1));
    }

    fn collect(&mut self, mut refresh_preview: bool) -> bool {
        let mut dirty = false;
        while let Ok(batch) = self.index.batches.try_recv() {
            let was_more = self.revealing && matches!(self.current_row(), Some(Row::More));
            self.restore = if was_more {
                batch
                    .sessions
                    .first()
                    .map(|session| Selection::File(session.file.path.clone()))
            } else {
                self.restore.take().or_else(|| self.selection())
            };
            self.loading = batch.waiting;
            self.revealing = false;
            self.remaining = batch.remaining;
            self.revealed.extend(batch.revealed);
            self.sessions.extend(batch.sessions);
            self.rebuild_rows();
            dirty = true;
        }
        if let Some(pending) = &self.pending {
            let result = match pending.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Mutation {
                    status: "Could not complete the operation.".into(),
                    updated: None,
                    removed: Vec::new(),
                }),
            };
            if let Some(result) = result {
                self.pending = None;
                self.restore = self.selection().filter(|selection| {
                    !matches!(selection, Selection::File(path) if result.removed.contains(path))
                });
                for path in &result.removed {
                    self.marked.remove(path);
                    self.revealed.remove(path);
                }
                self.sessions
                    .retain(|session| !result.removed.contains(&session.file.path));
                if let Some(updated) = result.updated
                    && let Some(session) = self
                        .sessions
                        .iter_mut()
                        .find(|session| session.file.path == updated.file.path)
                {
                    *session = updated;
                    refresh_preview = true;
                    self.sessions.sort_unstable_by(|a, b| {
                        b.file
                            .modified
                            .cmp(&a.file.modified)
                            .then_with(|| a.file.path.cmp(&b.file.path))
                    });
                }
                self.status = result.status;
                self.rebuild_rows();
                dirty = true;
            }
        }
        if refresh_preview
            && let Some(window) = self.current_live()
            && !window.path.as_os_str().is_empty()
            && window.file.is_some() != window.path.is_file()
        {
            self.restore = self.selection();
            self.rebuild_rows();
            dirty = true;
        }
        let desired = self
            .current()
            .map(|session| &session.file)
            .or_else(|| self.current_live().and_then(|window| window.file.as_ref()))
            .map(|initial| {
                if !refresh_preview
                    && let Some(file) = &self.desired
                    && file.path == initial.path
                {
                    file.clone()
                } else {
                    FileKey::read(initial.path.clone()).unwrap_or_else(|_| initial.clone())
                }
            });
        if self.desired != desired {
            if self.desired.as_ref().map(|file| &file.path)
                != desired.as_ref().map(|file| &file.path)
            {
                self.preview = None;
                self.preview_layout = ui::PreviewLayout::default();
                self.offset = 0;
            }
            self.desired = desired;
            if let Some(file) = &self.desired {
                self.previews.select(file);
            } else {
                self.previews.cancel();
            }
            dirty = true;
        }
        while let Ok((file, preview)) = self.previews.results.try_recv() {
            if self.desired.as_ref() == Some(&file) {
                self.preview_layout = ui::PreviewLayout::default();
                self.preview = Some(preview);
                dirty = true;
            }
        }
        dirty
    }

    fn load_more(&mut self) {
        if self.remaining && !self.loading && self.index.next.send(()).is_ok() {
            self.loading = true;
            self.revealing = true;
        }
    }

    fn move_to(&mut self, target: usize) {
        self.restore = None;
        self.selected = target.min(self.positions.len().saturating_sub(1));
        self.offset = 0;
    }

    fn close_running(&mut self, manager: &tmux::Manager, targets: Vec<(PathBuf, String)>) {
        self.restore = self.selection();
        let mut closed = 0;
        let mut error = None;
        for (path, id) in &targets {
            match manager.close(id) {
                Ok(()) => {
                    closed += 1;
                    self.active.retain(|(_, window)| &window.id != id);
                    self.marked.remove(path);
                }
                Err(err) => {
                    error.get_or_insert(err);
                }
            }
        }
        if let Ok(active) = manager.running() {
            self.active = active;
        }
        self.rebuild_rows();
        self.restore = None;
        self.status = match (closed, error) {
            (0, Some(err)) => err.to_string(),
            (count, Some(err)) => format!("Closed {count} Pi window(s), but {err}"),
            (1, None) => "Closed Pi window. Saved sessions are kept.".into(),
            (count, None) => format!("Closed {count} Pi windows. Saved sessions are kept."),
        };
    }

    fn mutate(&mut self, status: &str, operation: impl FnOnce() -> Mutation + Send + 'static) {
        let (send, receive) = mpsc::channel();
        self.status = status.into();
        self.dialog = None;
        self.pending = Some(receive);
        thread::spawn(move || {
            let _ = send.send(operation());
        });
    }

    fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        catalogue: &Receiver<HashMap<Model, u64>>,
        windows: &mut HashMap<Model, u64>,
        pi: &Pi,
        manager: &tmux::Manager,
    ) -> io::Result<Action> {
        let mut dirty = true;
        let started = Instant::now();
        let mut last_checked = started;
        loop {
            let refresh = last_checked.elapsed() >= Duration::from_millis(750);
            dirty |= self.collect(refresh);
            if let Ok(updated) = catalogue.try_recv() {
                *windows = updated;
                dirty = true;
            }
            if refresh {
                last_checked = Instant::now();
                if let Ok(active) = manager.running()
                    && self.active != active
                {
                    self.restore = self.restore.take().or_else(|| self.selection());
                    self.active = active;
                    self.rebuild_rows();
                    dirty = true;
                }
            }
            let spinner = spinner_frame((started.elapsed().as_millis() / 180) as usize);
            if self.spinner != spinner {
                self.spinner = spinner;
                dirty |= self
                    .active
                    .iter()
                    .any(|(_, window)| window.state == tmux::WindowState::Working);
            }
            if dirty {
                terminal.draw(|frame| ui::draw(frame, self, windows))?;
                dirty = false;
            }
            let interval = if self.loading || (self.desired.is_some() && self.preview.is_none()) {
                12
            } else {
                40
            };
            if !event::poll(Duration::from_millis(interval))? {
                continue;
            }
            let key = match event::read()? {
                Event::Resize(_, _) => {
                    dirty = true;
                    continue;
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => key,
                _ => continue,
            };
            dirty = true;
            let size = terminal.size()?;
            let fits = ui::fits(size.width, size.height);
            let page = size.height.saturating_sub(5);
            if key.code != KeyCode::Char('g') {
                self.pending_g = false;
            }
            if let Some(dialog) = &mut self.dialog {
                if key.code == KeyCode::Esc
                    || (matches!(dialog, Dialog::Trash(_))
                        && matches!(key.code, KeyCode::Char('n' | 'N')))
                {
                    self.dialog = None;
                } else if fits {
                    match dialog {
                        Dialog::New(new) => {
                            let mut transition = None;
                            match new {
                                NewDialog::Edit {
                                    directory,
                                    base,
                                    error,
                                } => match key.code {
                                    KeyCode::Enter => {
                                        match resolve_new_directory(directory, base) {
                                            Ok(path) => {
                                                transition = Some(NewDialog::Confirm {
                                                    directory: path,
                                                    base: base.clone(),
                                                });
                                            }
                                            Err(message) => *error = Some(message),
                                        }
                                    }
                                    KeyCode::Backspace => {
                                        directory.pop();
                                        *error = None;
                                    }
                                    KeyCode::Char('u')
                                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                                    {
                                        directory.clear();
                                        *error = None;
                                    }
                                    KeyCode::Char(ch)
                                        if !key.modifiers.intersects(
                                            KeyModifiers::CONTROL | KeyModifiers::ALT,
                                        ) && !ch.is_control()
                                            && directory.chars().count() < 4096 =>
                                    {
                                        directory.push(ch);
                                        *error = None;
                                    }
                                    _ => {}
                                },
                                NewDialog::Confirm { directory, base }
                                    if key.code == KeyCode::Enter =>
                                {
                                    if directory.is_dir() {
                                        return Ok(Action::Launch {
                                            session: None,
                                            cwd: Some(directory.clone()),
                                            open: false,
                                        });
                                    }
                                    let message = format!(
                                        "Cannot start: directory does not exist: {}",
                                        directory.display()
                                    );
                                    transition = Some(NewDialog::Edit {
                                        directory: directory.display().to_string(),
                                        base: base.clone(),
                                        error: Some(message),
                                    });
                                }
                                _ => {}
                            }
                            if let Some(next) = transition {
                                *new = next;
                            }
                        }
                        Dialog::Trash(targets)
                            if matches!(key.code, KeyCode::Enter | KeyCode::Char('y' | 'Y')) =>
                        {
                            let targets = std::mem::take(targets);
                            self.mutate("Moving to Trash…", move || Mutation {
                                status: ops::trash(&targets),
                                updated: None,
                                removed: targets
                                    .into_iter()
                                    .map(|session| session.file.path)
                                    .filter(|path| !path.exists())
                                    .collect(),
                            });
                        }
                        Dialog::Rename(name) => match key.code {
                            KeyCode::Enter if !name.trim().is_empty() => {
                                let name = name.trim().to_owned();
                                if let Some(session) = self.current().cloned() {
                                    let pi = pi.clone();
                                    self.mutate("Renaming…", move || {
                                        let status = pi.rename(&session, &name);
                                        let updated = FileKey::read(session.file.path)
                                            .ok()
                                            .and_then(session::metadata);
                                        Mutation {
                                            status,
                                            updated,
                                            removed: Vec::new(),
                                        }
                                    });
                                }
                            }
                            KeyCode::Backspace => {
                                name.pop();
                            }
                            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                name.clear()
                            }
                            KeyCode::Char(ch)
                                if !key
                                    .modifiers
                                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                                    && !ch.is_control()
                                    && name.chars().count() < 200 =>
                            {
                                name.push(ch)
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
                continue;
            }
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                if self.pending.is_none() {
                    return Ok(Action::Quit);
                }
                continue;
            }
            if !fits {
                continue;
            }
            if self.pending.is_none() {
                self.status.clear();
            }
            match key.code {
                KeyCode::Char('a') if self.pending.is_none() => {
                    match manager.directory() {
                        Ok(base) => {
                            self.dialog = Some(Dialog::New(NewDialog::Edit {
                                directory: self.new_session_directory(&base).display().to_string(),
                                base,
                                error: None,
                            }));
                        }
                        Err(error) => self.status = error.to_string(),
                    }
                    continue;
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.move_to(self.selected + (usize::from(page) / 4).max(1));
                    continue;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.move_to(self.selected.saturating_sub(1));
                    continue;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.move_to(self.selected + 1);
                    continue;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.move_to(self.selected.saturating_sub((usize::from(page) / 4).max(1)));
                    continue;
                }
                KeyCode::Char('g') => {
                    if self.pending_g {
                        self.move_to(0);
                        self.top = 0;
                    }
                    self.pending_g = !self.pending_g;
                    continue;
                }
                KeyCode::Char('G') => {
                    self.move_to((self.sessions.len() + self.live.len()).saturating_sub(1));
                    continue;
                }
                KeyCode::PageUp => {
                    self.offset = self.offset.saturating_sub(page);
                    continue;
                }
                KeyCode::PageDown => {
                    self.offset = self.offset.saturating_add(page);
                    continue;
                }
                _ => {}
            }
            if self.pending.is_some() {
                continue;
            }
            let running = match self.current_row() {
                Some(Row::Live(..)) => true,
                Some(Row::Session(index, _)) => self
                    .active_window(&self.sessions[index].file.path)
                    .is_some(),
                _ => false,
            };
            if key.code == KeyCode::Char('d') && running {
                if let Some(window) = self.current_live() {
                    let targets = vec![(window.path.clone(), window.id.clone())];
                    self.close_running(manager, targets);
                } else {
                    let paths: Vec<PathBuf> = if self.marked.is_empty() {
                        self.current()
                            .map(|session| vec![session.file.path.clone()])
                            .unwrap_or_default()
                    } else {
                        self.sessions
                            .iter()
                            .filter(|session| self.marked.contains(&session.file.path))
                            .map(|session| session.file.path.clone())
                            .collect()
                    };
                    let targets: Vec<_> = paths
                        .iter()
                        .filter_map(|path| {
                            self.active_window(path)
                                .map(|window| (path.clone(), window.id.clone()))
                        })
                        .collect();
                    if targets.len() != paths.len() {
                        self.status =
                            "Running sessions cannot be mixed with saved sessions. Clear the selection or choose a Running row."
                                .into();
                    } else if targets.is_empty() {
                        self.status = "No running Pi window selected.".into();
                    } else {
                        self.close_running(manager, targets);
                    }
                }
                continue;
            }
            if let Some(window) = self.current_live() {
                if matches!(key.code, KeyCode::Enter | KeyCode::Char('o' | 'l')) {
                    return Ok(Action::Visit(window.id.clone()));
                }
                continue;
            }
            let Some(session) = self.current() else {
                if matches!(key.code, KeyCode::Enter | KeyCode::Char('o' | 'l' | ' ')) {
                    self.load_more();
                }
                continue;
            };
            match key.code {
                KeyCode::Enter | KeyCode::Char('o' | 'l') => {
                    return Ok(Action::Launch {
                        session: Some(session.clone()),
                        cwd: None,
                        open: true,
                    });
                }
                KeyCode::Char('r') => {
                    if manager.active()?.contains_key(&session.file.path) {
                        self.status = "Use /name in the running Pi to rename this session.".into();
                    } else {
                        self.dialog = Some(Dialog::Rename(String::new()));
                    }
                }
                KeyCode::Char('d') => {
                    let targets: Vec<_> = self
                        .sessions
                        .iter()
                        .filter(|session| self.marked.contains(&session.file.path))
                        .cloned()
                        .collect();
                    let targets = if targets.is_empty() {
                        vec![session.clone()]
                    } else {
                        targets
                    };
                    let active = manager.active()?;
                    if targets
                        .iter()
                        .any(|item| active.contains_key(&item.file.path))
                    {
                        self.status =
                            "Running sessions can be closed from Running with d, not deleted."
                                .into();
                    } else {
                        self.dialog = Some(Dialog::Trash(targets));
                    }
                }
                KeyCode::Char(' ') => {
                    let path = session.file.path.clone();
                    if !self.marked.remove(&path) {
                        self.marked.insert(path);
                    }
                }
                _ => {}
            }
        }
    }
}

fn resolve_new_directory(input: &str, base: &Path) -> Result<PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Directory cannot be empty.".into());
    }
    let expanded = ops::home(std::ffi::OsStr::new(input));
    let path = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    if !path.is_dir() {
        return Err(format!("Directory does not exist: {}", path.display()));
    }
    Ok(path)
}

pub fn run_cli(program: &str) -> std::process::ExitCode {
    match run(program) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{program}: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run(program: &str) -> io::Result<()> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|arg| arg == "--pis-popup").is_some() {
        return popup::run(args.map(|arg| arg.to_string_lossy().into_owned()));
    }
    if args.next_if(|arg| arg == "--pis-picker").is_some() {
        let root = args
            .next()
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("missing picker session directory"))?;
        let manager = tmux::Manager::here()?;
        let result =
            ratatui::try_init().and_then(|mut terminal| browse(&mut terminal, root, manager));
        ratatui::restore();
        return result;
    }
    if args.next_if(|arg| arg == "--pis-window").is_some() {
        let report = args
            .next()
            .ok_or_else(|| io::Error::other("missing Pi startup report path"))?;
        let root = args
            .next()
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("missing Pi session directory"))?;
        let result = tmux::prepare_pi_window().and_then(|()| {
            Pi {
                session_dir: Some(root),
            }
            .window(args.next().as_deref())
        });
        if let Err(error) = &result
            && let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(report)
        {
            use std::io::Write;
            let _ = writeln!(file, "{error}");
        }
        return result;
    }
    let mut overridden = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => {
                println!(
                    "Browse and resume saved Pi sessions.\n\nUsage: {program} [--session-dir DIR]\n\n{KEYS}"
                );
                return Ok(());
            }
            Some("--version" | "-V") => {
                println!("{program} {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--session-dir") if overridden.is_none() => {
                overridden = Some(
                    args.next()
                        .filter(|arg| !arg.is_empty())
                        .ok_or_else(|| io::Error::other("--session-dir requires a path"))?,
                )
            }
            _ => {
                return Err(io::Error::other(format!(
                    "unknown argument: {} (see --help)",
                    arg.to_string_lossy()
                )));
            }
        }
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("run in a terminal"));
    }
    let root = std::path::absolute(ops::session_root(overridden.as_deref()))?;
    tmux::enter(&root, overridden.is_some())
}

fn spinner_frame(tick: usize) -> char {
    let frames = ['◝', '◞', '◟', '◜'];
    frames[tick % frames.len()]
}

fn browse(terminal: &mut DefaultTerminal, root: PathBuf, manager: tmux::Manager) -> io::Result<()> {
    let pi = Pi {
        session_dir: Some(root.clone()),
    };
    let metadata: IndexCache = Arc::default();
    let mut discovery = DiscoveryCache::default();
    let previews: Arc<Mutex<PreviewCache>> = Arc::default();
    let (send_catalogue, catalogue) = mpsc::channel();
    thread::spawn(move || {
        let _ = send_catalogue.send(ops::model_windows());
    });
    let mut windows = HashMap::new();
    let snapshot = manager.snapshot().ok();
    let mut restore = None;
    let mut revealed = HashSet::new();
    let mut marked = HashSet::new();
    let mut status = String::new();
    let colors = std::env::var_os("NO_COLOR").is_none();
    loop {
        let mut app = App {
            index: Index::new(
                root.clone(),
                revealed.clone(),
                metadata.clone(),
                discovery.clone(),
            ),
            previews: Previews::new(previews.clone()),
            sessions: Vec::new(),
            selected: 0,
            top: 0,
            offset: 0,
            remaining: false,
            loading: true,
            revealing: false,
            revealed,
            rows: Vec::new(),
            positions: Vec::new(),
            pending: None,
            restore,
            desired: None,
            preview: None,
            preview_layout: ui::PreviewLayout::default(),
            status,
            opening: None,
            spinner: spinner_frame(0),
            active: manager.running()?,
            live: Vec::new(),
            marked,
            dialog: None,
            pending_g: false,
            colors,
        };
        app.rebuild_rows();
        let action = app.run(terminal, &catalogue, &mut windows, &pi, &manager)?;
        restore = app.selection();
        if let Some(path) = &snapshot {
            let _ = popup::save_snapshot(path, &app.sessions, app.remaining);
        }
        let result = match action {
            Action::Quit => {
                discovery = DiscoveryCache::default();
                manager.leave()
            }
            Action::Visit(window) => manager.visit(&window),
            Action::Launch { session, cwd, open } => {
                let label = if open {
                    "Opening session…"
                } else {
                    "Starting new session…"
                };
                manager.open(&root, session.as_ref(), cwd.as_deref(), open, |tick| {
                    while event::poll(Duration::ZERO)? {
                        if matches!(event::read()?, Event::Key(key) if key.kind != KeyEventKind::Release && matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))) {
                            return Ok(true);
                        }
                    }
                    if let Some(tick) = tick {
                        app.dialog = None;
                        app.opening = Some((label, spinner_frame(tick)));
                        terminal.draw(|frame| ui::draw(frame, &mut app, &windows))?;
                    }
                    Ok(false)
                }).and_then(|window| manager.visit(&window))
            }
        };
        status = result
            .err()
            .map_or(String::new(), |error| error.to_string());
        revealed = app.revealed;
        marked = app.marked;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_existing_directory() {
        let directory = tempfile::tempdir().unwrap();
        let resolved = resolve_new_directory(".", directory.path()).unwrap();
        assert_eq!(resolved, directory.path());
    }

    #[test]
    fn rejects_missing_directory() {
        let directory = tempfile::tempdir().unwrap();
        let error = resolve_new_directory("missing", directory.path()).unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
    }

    #[test]
    fn rejects_empty_directory() {
        assert_eq!(
            resolve_new_directory("   ", Path::new("/tmp")).unwrap_err(),
            "Directory cannot be empty."
        );
    }
}
