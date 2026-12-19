use crate::session::{Session, single_line};
use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn command() -> Command {
    Command::new("tmux")
}

fn output(command: &mut Command) -> io::Result<Output> {
    command.output().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(
                error.kind(),
                "tmux is required; install it and run pis again",
            )
        } else {
            error
        }
    })
}

fn checked(output: Output) -> io::Result<String> {
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let detail = single_line(&String::from_utf8_lossy(&output.stderr));
        Err(io::Error::other(if detail.is_empty() {
            format!("tmux exited: {}", output.status)
        } else {
            detail
        }))
    }
}

fn run(args: &[&str]) -> io::Result<String> {
    checked(output(command().args(args))?)
}

fn forward_environment(command: &mut Command) {
    // tmux may have been started before the current PATH or Pi configuration was set.
    for name in ["PATH", "PI_CODING_AGENT_DIR", "PI_OFFLINE", "NO_COLOR"] {
        if let Some(value) = env::var_os(name) {
            let mut entry = OsString::from(format!("{name}="));
            entry.push(value);
            command.arg("-e").arg(entry);
        }
    }
}

pub fn enter(root: &Path, explicit_root: bool) -> io::Result<()> {
    const NAME: &str = "pis";
    const TARGET: &str = "=pis";
    const FORMAT: &str = "#{session_id}\t#{window_id}";
    const KEY_TABLE: &str = "pis-managed";
    let existing = output(command().args(["has-session", "-t", TARGET]))?;
    let ids = if existing.status.success() {
        let stored = output(command().args(["show-options", "-qv", "-t", NAME, "@pis-root"]))?;
        if !stored.status.success() {
            return checked(stored).map(|_| ());
        }
        let stored = stored.stdout.strip_suffix(b"\n").unwrap_or(&stored.stdout);
        if stored.is_empty() {
            return Err(io::Error::other(
                "tmux session 'pis' already exists and is not managed by pis",
            ));
        }
        if explicit_root && stored != root.as_os_str().as_encoded_bytes() {
            return Err(io::Error::other(format!(
                "tmux session 'pis' is already using {}; cannot open {} in a second session",
                String::from_utf8_lossy(stored),
                root.display()
            )));
        }
        run(&["display-message", "-p", "-t", "pis:sessions", FORMAT])?
    } else {
        let mut hash = DefaultHasher::new();
        root.hash(&mut hash);
        let legacy = format!("pis-{:016x}", hash.finish());
        let target = format!("={legacy}");
        let ids = if output(command().args(["has-session", "-t", &target]))?
            .status
            .success()
        {
            let ids = run(&[
                "display-message",
                "-p",
                "-t",
                &format!("{legacy}:sessions"),
                FORMAT,
            ])?;
            run(&["rename-session", "-t", &target, NAME])?;
            ids
        } else {
            let mut new = command();
            new.args([
                "new-session",
                "-dP",
                "-F",
                FORMAT,
                "-s",
                NAME,
                "-n",
                "sessions",
                "-c",
            ])
            .arg(env::current_dir()?);
            forward_environment(&mut new);
            new.arg(env::current_exe()?).arg("--pis-picker").arg(root);
            checked(output(&mut new)?)?
        };
        checked(output(
            command()
                .args(["set-option", "-t", NAME, "@pis-root"])
                .arg(root),
        )?)?;
        ids
    };
    let (session, picker) = ids
        .trim_end()
        .split_once('\t')
        .ok_or_else(|| io::Error::other("could not identify the pis tmux window"))?;
    run(&["set-option", "-w", "-t", picker, "automatic-rename", "off"])?;
    run(&["set-option", "-t", session, "destroy-unattached", "off"])?;
    run(&["set-option", "-u", "-t", session, "prefix"])?;
    run(&["set-option", "-u", "-t", session, "prefix2"])?;
    run(&[
        "bind-key",
        "-T",
        KEY_TABLE,
        "C-q",
        "select-window",
        "-t",
        picker,
    ])?;
    run(&["set-option", "-t", session, "key-table", KEY_TABLE])?;
    run(&["select-window", "-t", picker])?;
    if env::var_os("TMUX").is_some() {
        run(&["switch-client", "-t", session])?;
    } else {
        let status = command().args(["attach-session", "-t", session]).status()?;
        if !status.success() {
            return Err(io::Error::other(format!("tmux exited: {status}")));
        }
    }
    Ok(())
}

pub fn prepare_pi_window() -> io::Result<()> {
    let pane = env::var("TMUX_PANE").map_err(io::Error::other)?;
    run(&["set-option", "-w", "-t", &pane, "remain-on-exit", "off"])?;
    Ok(())
}

#[derive(PartialEq, Eq)]
pub struct ActiveWindow {
    pub id: String,
    pub entered: u128,
}

pub struct Manager {
    session: String,
    picker: String,
}

impl Manager {
    pub fn here() -> io::Result<Self> {
        let pane = env::var("TMUX_PANE").map_err(io::Error::other)?;
        let session = run(&["display-message", "-p", "-t", &pane, "#{session_id}"])?;
        let picker = run(&["display-message", "-p", "-t", &pane, "#{window_id}"])?;
        Ok(Self {
            session: session.trim_end().into(),
            picker: picker.trim_end().into(),
        })
    }

    pub fn active(&self) -> io::Result<HashMap<PathBuf, ActiveWindow>> {
        let list = run(&[
            "list-windows",
            "-t",
            &self.session,
            "-F",
            "#{window_id}\t#{@pis-entered}\t#{@pis-file}",
        ])?;
        Ok(list
            .lines()
            .filter_map(|line| {
                let (id, rest) = line.split_once('\t')?;
                let (entered, file) = rest.split_once('\t')?;
                (!file.is_empty()).then(|| {
                    (
                        PathBuf::from(file),
                        ActiveWindow {
                            id: id.to_owned(),
                            entered: entered.parse().unwrap_or_default(),
                        },
                    )
                })
            })
            .collect())
    }

    pub fn close(&self, window: &str) -> io::Result<()> {
        run(&["kill-window", "-t", window])?;
        Ok(())
    }

    pub fn leave(&self) -> io::Result<()> {
        let info = run(&[
            "display-message",
            "-p",
            "-t",
            &self.picker,
            "#{client_name}\t#{client_last_session}",
        ])?;
        let (client, last) = info
            .trim_end_matches('\n')
            .split_once('\t')
            .unwrap_or_default();
        if client.is_empty() {
            return Ok(());
        }
        if !last.is_empty() && run(&["switch-client", "-c", client, "-l"]).is_ok() {
            return Ok(());
        }
        run(&["detach-client", "-t", client])?;
        Ok(())
    }

    pub fn open(
        &self,
        root: &Path,
        session: Option<&Session>,
        resume: bool,
        mut on_wait: impl FnMut(usize) -> io::Result<()>,
    ) -> io::Result<()> {
        if resume
            && let Some(session) = session
            && let Some(window) = self.active()?.get(&session.file.path)
        {
            return self.visit(&window.id);
        }

        let report = tempfile::NamedTempFile::new()?;
        let mut new = command();
        new.args([
            "new-window",
            "-dP",
            "-F",
            "#{window_id}",
            "-t",
            &format!("{}:", self.session),
            "-n",
            "pi",
        ]);
        if let Some(cwd) = session.map(|item| &item.cwd).filter(|cwd| cwd.is_dir()) {
            new.arg("-c").arg(cwd);
        }
        new.arg("-e")
            .arg(format!("PIS_TMUX_PICKER={}", self.picker));
        new.arg(env::current_exe()?)
            .arg("--pis-window")
            .arg(report.path())
            .arg(root);
        if resume && let Some(session) = session {
            new.arg(&session.file.path);
        }
        let window = checked(output(&mut new)?)?;
        let window = window.trim_end();
        let started = Instant::now();
        let mut last_tick = None;
        let mut first_visible = None;
        let mut last_screen = Vec::new();
        let mut last_change = started;
        loop {
            let pane = output(command().args(["capture-pane", "-p", "-t", window]))?;
            if !pane.status.success() {
                let detail =
                    single_line(&std::fs::read_to_string(report.path()).unwrap_or_default());
                return Err(io::Error::other(if detail.is_empty() {
                    "Pi exited before opening".into()
                } else {
                    detail
                }));
            }
            if pane.stdout.iter().any(|byte| !byte.is_ascii_whitespace()) {
                let first = first_visible.get_or_insert_with(Instant::now);
                if pane.stdout != last_screen {
                    last_screen = pane.stdout;
                    last_change = Instant::now();
                }
                if last_change.elapsed() >= Duration::from_millis(150)
                    || first.elapsed() >= Duration::from_millis(750)
                {
                    break;
                }
            }
            if let Some(elapsed) = started.elapsed().checked_sub(Duration::from_millis(120)) {
                let tick = (elapsed.as_millis() / 180) as usize;
                if last_tick != Some(tick) {
                    on_wait(tick)?;
                    last_tick = Some(tick);
                }
            }
            thread::sleep(Duration::from_millis(35));
        }
        self.visit(window)
    }

    pub fn visit(&self, window: &str) -> io::Result<()> {
        let entered = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string();
        run(&["set-option", "-w", "-t", window, "@pis-entered", &entered])?;
        run(&["select-window", "-t", window])?;
        // tmux retains the picker screen for the return trip. Refresh its index on return.
        loop {
            let selected = run(&["display-message", "-p", "-t", &self.session, "#{window_id}"])?;
            if selected.trim_end() != window {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(120));
        }
    }
}
