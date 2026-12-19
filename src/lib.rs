mod ops;
mod session;
mod ui;
mod worker;

use crate::{
    ops::Pi,
    session::{FileKey, Model, Preview, Session},
    worker::{Index, IndexCache, PreviewCache, Previews},
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;
use std::{
    collections::{HashMap, HashSet},
    io::{self, IsTerminal},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};

const KEYS: &str = "Keys: j/k Move · gg/G First/last loaded · Ctrl+U/D Half page · PgUp/PgDn Preview\n      Enter/o/l Open or activate Load more · a New · r Rename · Space Mark · d Trash · q/Esc Quit";

enum Action {
    Quit,
    Launch {
        session: Option<Session>,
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
    Session(usize, bool),
    Blank,
    More,
}

enum Dialog {
    New,
    Rename(String),
    Trash(Vec<Session>),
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
    restore: Option<PathBuf>,
    desired: Option<FileKey>,
    preview: Option<Arc<Preview>>,
    preview_layout: ui::PreviewLayout,
    status: String,
    marked: HashSet<PathBuf>,
    dialog: Option<Dialog>,
    pending_g: bool,
    colors: bool,
}

impl App {
    fn current(&self) -> Option<&Session> {
        self.sessions.get(self.selected)
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.positions.clear();
        let mut group = "";
        for (i, session) in self.sessions.iter().enumerate() {
            let heading = if session.file.today() {
                "Within 24h"
            } else if session.file.recent() {
                "24–72h ago"
            } else {
                "Older than 72h"
            };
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
        self.selected = self.selected.min(self.positions.len().saturating_sub(1));
    }

    fn collect(&mut self) -> bool {
        let mut dirty = false;
        while let Ok(batch) = self.index.batches.try_recv() {
            let was_more = self.revealing && self.selected == self.sessions.len();
            let before = self.sessions.len();
            self.loading = batch.waiting;
            self.revealing = false;
            self.remaining = batch.remaining;
            self.revealed.extend(batch.revealed);
            for session in batch.sessions {
                if self.restore.as_ref() == Some(&session.file.path) {
                    self.selected = self.sessions.len();
                    self.restore = None;
                }
                self.sessions.push(session);
            }
            if was_more && before != self.sessions.len() {
                self.selected = before;
            }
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
                let selected = self.current().map(|session| session.file.path.clone());
                let more = self.selected == self.sessions.len();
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
                    self.sessions.sort_unstable_by(|a, b| {
                        b.file
                            .modified
                            .cmp(&a.file.modified)
                            .then_with(|| a.file.path.cmp(&b.file.path))
                    });
                }
                self.selected = if more {
                    self.sessions.len()
                } else {
                    selected
                        .and_then(|path| {
                            self.sessions
                                .iter()
                                .position(|session| session.file.path == path)
                        })
                        .unwrap_or_else(|| self.selected.min(self.sessions.len().saturating_sub(1)))
                };
                self.status = result.status;
                self.rebuild_rows();
                dirty = true;
            }
        }
        let desired = self.current().map(|session| session.file.clone());
        if self.desired != desired {
            self.desired = desired;
            self.preview = None;
            self.preview_layout = ui::PreviewLayout::default();
            self.offset = 0;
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
    ) -> io::Result<Action> {
        let mut dirty = true;
        loop {
            dirty |= self.collect();
            if let Ok(updated) = catalogue.try_recv() {
                *windows = updated;
                dirty = true;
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
                        Dialog::New if key.code == KeyCode::Enter => {
                            let session = self.current().cloned();
                            if session
                                .as_ref()
                                .is_some_and(|session| !session.cwd.is_dir())
                            {
                                self.status =
                                    "Cannot start: the project directory no longer exists.".into();
                                self.dialog = None;
                            } else {
                                return Ok(Action::Launch {
                                    session,
                                    open: false,
                                });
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
                    self.dialog = Some(Dialog::New);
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
                    self.move_to(self.sessions.len().saturating_sub(1));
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
                        open: true,
                    });
                }
                KeyCode::Char('r') => self.dialog = Some(Dialog::Rename(String::new())),
                KeyCode::Char('d') => {
                    let targets: Vec<_> = self
                        .sessions
                        .iter()
                        .filter(|session| self.marked.contains(&session.file.path))
                        .cloned()
                        .collect();
                    self.dialog = Some(Dialog::Trash(if targets.is_empty() {
                        vec![session.clone()]
                    } else {
                        targets
                    }));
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
    let mut args = std::env::args_os().skip(1);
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
    let pi = Pi {
        session_dir: overridden.map(|_| root.clone()),
    };
    let metadata: IndexCache = Arc::default();
    let previews: Arc<Mutex<PreviewCache>> = Arc::default();
    let (send_catalogue, catalogue) = mpsc::channel();
    thread::spawn(move || {
        let _ = send_catalogue.send(ops::model_windows());
    });
    let mut windows = HashMap::new();
    let mut restore = None;
    let mut revealed = HashSet::new();
    let mut marked = HashSet::new();
    let mut status = String::new();
    let colors = std::env::var_os("NO_COLOR").is_none();
    loop {
        let mut app = App {
            index: Index::new(root.clone(), revealed.clone(), metadata.clone()),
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
            marked,
            dialog: None,
            pending_g: false,
            colors,
        };
        let mut terminal = ratatui::try_init()?;
        let action = app.run(&mut terminal, &catalogue, &mut windows, &pi);
        ratatui::restore();
        restore = app.current().map(|session| session.file.path.clone());
        revealed = app.revealed;
        marked = app.marked;
        status = match action? {
            Action::Quit => break,
            Action::Launch { session, open } => pi
                .launch(session.as_ref(), open)
                .err()
                .map_or(String::new(), |error| error.to_string()),
        };
    }
    Ok(())
}
