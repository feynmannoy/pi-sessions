use crate::session::{Session, single_line};
use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn command() -> Command {
    let mut command = Command::new("tmux");
    // Attach as a separate client in the caller's pane, not to the caller's server.
    command
        .args(["-L", "pis", "-f", "/dev/null"])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    command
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

fn raw(args: &[&str]) -> io::Result<Vec<u8>> {
    let output = output(command().args(args))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let detail = single_line(&String::from_utf8_lossy(&output.stderr));
        Err(io::Error::other(if detail.is_empty() {
            format!("tmux exited: {}", output.status)
        } else {
            detail
        }))
    }
}

const NAME: &str = "pis";
const TARGET: &str = "=pis";
const FORMAT: &str = "#{session_id}\t#{window_id}";
const ROOT_OPTION: &str = "@pis-root";
const PICKER_ROOT_OPTION: &str = "@pis-picker-root";
const PICKER_OPTION: &str = "@pis-picker";
const PICKER_UI: &str = "7";
const START_TIMEOUT: Duration = Duration::from_secs(12);

fn without_newline(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\n").unwrap_or(bytes)
}

fn session_root_marker() -> io::Result<Option<Vec<u8>>> {
    let result = output(command().args(["show-options", "-qv", "-t", NAME, ROOT_OPTION]))?;
    let value = without_newline(&result.stdout);
    Ok((!value.is_empty()).then(|| value.to_vec()))
}

fn window_root_marker() -> io::Result<Option<(String, Vec<u8>)>> {
    let raw = raw(&[
        "list-windows",
        "-t",
        TARGET,
        "-F",
        &format!("#{{window_id}}\t#{{{PICKER_ROOT_OPTION}}}"),
    ])?;
    Ok(raw.split(|byte| *byte == b'\n').find_map(|line| {
        let tab = line.iter().position(|byte| *byte == b'\t')?;
        let root = &line[tab + 1..];
        (!root.is_empty()).then(|| {
            (
                String::from_utf8_lossy(&line[..tab]).into_owned(),
                root.to_vec(),
            )
        })
    }))
}

fn root_from_picker_command(command: &str) -> Option<Vec<u8>> {
    let command = command.trim().trim_matches('"');
    let (_, after) = command.split_once("--pis-picker ")?;
    let root = after.trim().trim_matches('"').trim_matches('\'');
    (!root.is_empty()).then(|| root.as_bytes().to_vec())
}

fn command_root_marker() -> io::Result<Option<(String, Vec<u8>)>> {
    let raw = raw(&[
        "list-panes",
        "-s",
        "-t",
        TARGET,
        "-F",
        "#{window_id}\t#{pane_start_command}",
    ])?;
    Ok(raw.split(|byte| *byte == b'\n').find_map(|line| {
        let tab = line.iter().position(|byte| *byte == b'\t')?;
        let command = String::from_utf8_lossy(&line[tab + 1..]);
        let root = root_from_picker_command(&command)?;
        Some((String::from_utf8_lossy(&line[..tab]).into_owned(), root))
    }))
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn set_root_markers(session: &str, picker: &str, root: &Path) -> io::Result<()> {
    checked(output(
        command()
            .args(["set-option", "-t", session, ROOT_OPTION])
            .arg(root),
    )?)?;
    checked(output(
        command()
            .args(["set-option", "-w", "-t", picker, PICKER_ROOT_OPTION])
            .arg(root),
    )?)?;
    Ok(())
}

fn forward_environment(command: &mut Command) {
    // tmux may have been started before the current PATH or Pi configuration was set.
    for name in [
        "PATH",
        "PI_CODING_AGENT_DIR",
        "PI_OFFLINE",
        "NO_COLOR",
        "PIS_WEB_BIND",
        "PIS_WEB_PORT",
        "PIS_WEB_CERT",
        "PIS_WEB_KEY",
    ] {
        if let Some(value) = env::var_os(name) {
            let mut entry = OsString::from(format!("{name}="));
            entry.push(value);
            command.arg("-e").arg(entry);
        }
    }
}

fn outer_tmux_supports_sync() -> bool {
    let (Some(_), Some(pane)) = (env::var_os("TMUX"), env::var_os("TMUX_PANE")) else {
        return false;
    };
    // A pane reports 0 or 1 if its server understands synchronized output.
    // Older servers return an empty value for this format.
    Command::new("tmux")
        .args(["display-message", "-p", "-t"])
        .arg(pane)
        .arg("#{synchronized_output_flag}")
        .output()
        .is_ok_and(|output| {
            output.status.success() && matches!(&output.stdout[..], b"0\n" | b"1\n")
        })
}

#[cfg(unix)]
fn web_socket() -> io::Result<PathBuf> {
    let value = run(&["show-environment", "-t", TARGET, "PIS_WEB_SOCKET"])?;
    value
        .trim_end_matches('\n')
        .strip_prefix("PIS_WEB_SOCKET=")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("no active web bridge"))
}

#[cfg(unix)]
pub(crate) fn web_url() -> io::Result<String> {
    let socket = web_socket()?;
    let _connection = std::os::unix::net::UnixStream::connect(&socket)?;
    Ok(std::fs::read_to_string(socket.with_file_name("url"))?)
}

pub fn enter(root: &Path, explicit_root: bool, web: Option<&Path>) -> io::Result<()> {
    #[cfg(unix)]
    if web.is_some()
        && web_socket().is_ok_and(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
    {
        return Err(io::Error::other(
            "a web bridge is already running; use --web-url",
        ));
    }
    let cwd = env::current_dir()?;
    let existing = output(command().args(["has-session", "-t", TARGET]))?;
    let mut obsolete_picker = None;
    let (ids, effective_root) = if existing.status.success() {
        let session_marker = session_root_marker()?;
        let window_marker = window_root_marker()?;
        let command_marker = command_root_marker()?;
        let stored = session_marker
            .or_else(|| window_marker.as_ref().map(|(_, root)| root.clone()))
            .or_else(|| command_marker.as_ref().map(|(_, root)| root.clone()))
            .ok_or_else(|| {
                io::Error::other("tmux session 'pis' already exists and is not managed by pis")
            })?;
        if explicit_root && stored != root.as_os_str().as_encoded_bytes() {
            return Err(io::Error::other(format!(
                "tmux session 'pis' is already using {}; cannot open {} in a second session",
                String::from_utf8_lossy(&stored),
                root.display()
            )));
        }
        let effective_root = path_from_bytes(&stored);
        let previous = window_marker.or(command_marker).map(|(id, _)| id);
        let ids = if let Some(picker) = previous.as_ref().filter(|picker| {
            web.is_none()
                && run(&["display-message", "-p", "-t", picker, "#{@pis-picker-ui}"])
                    .is_ok_and(|revision| revision.trim_end() == PICKER_UI)
        }) {
            run(&["display-message", "-p", "-t", picker, FORMAT])?
        } else {
            // A reattach may follow an upgrade. Replace only the persisted UI process,
            // never any of the Pi windows running in the session.
            obsolete_picker = previous;
            let mut new = command();
            new.args([
                "new-window",
                "-dP",
                "-F",
                FORMAT,
                "-t",
                "pis:",
                "-n",
                "sessions",
                "-c",
            ])
            .arg(&cwd);
            forward_environment(&mut new);
            new.arg(env::current_exe()?)
                .arg("--pis-picker")
                .arg(&effective_root);
            checked(output(&mut new)?)?
        };
        (ids, effective_root)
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
        .arg(&cwd);
        forward_environment(&mut new);
        new.arg(env::current_exe()?).arg("--pis-picker").arg(root);
        let ids = checked(output(&mut new)?)?;
        (ids, root.to_path_buf())
    };
    let (session, picker) = ids
        .trim_end()
        .split_once('\t')
        .ok_or_else(|| io::Error::other("could not identify the pis tmux window"))?;
    if let Some(socket) = web {
        checked(output(
            command()
                .args(["set-environment", "-t", session, "PIS_WEB_SOCKET"])
                .arg(socket),
        )?)?;
    }
    // Heal missing markers on every entry so a managed picker never becomes unusable.
    set_root_markers(session, picker, &effective_root)?;
    run(&["set-option", "-t", session, PICKER_OPTION, picker])?;
    run(&[
        "set-option",
        "-w",
        "-t",
        picker,
        "automatic-rename",
        "off",
        ";",
        "set-option",
        "-w",
        "-t",
        picker,
        "@pis-picker-ui",
        PICKER_UI,
    ])?;
    run(&["set-option", "-t", session, "destroy-unattached", "off"])?;
    // Match Pi's keyboard protocol; older tmux versions ignore unsupported options.
    run(&["set-option", "-gq", "extended-keys", "on"])?;
    run(&["set-option", "-gq", "extended-keys-format", "csi-u"])?;
    run(&["set-option", "-t", session, "status", "off"])?;
    run(&["set-option", "-t", session, "prefix", "None"])?;
    for key in ["M-q", "M-r", "M-s", "M-o", "M-e"] {
        run(&["unbind-key", "-q", "-n", key])?;
    }
    run(&["bind-key", "-n", "C-l", "select-window", "-t", picker])?;
    run(&["bind-key", "-n", "C-q", "select-window", "-t", picker])?;
    run(&[
        "set-environment",
        "-t",
        session,
        "PIS_AUTO_NAME",
        if env::var("PIS_AUTO_NAME").as_deref() == Ok("0") {
            "0"
        } else {
            "1"
        },
    ])?;
    bind_popups()?;
    run(&["select-window", "-t", picker])?;
    if let Some(old) = obsolete_picker {
        let _ = run(&["kill-window", "-t", &old]);
    }
    let mut attach = command();
    // Preserve Pi's frame boundaries when the client is itself a tmux pane.
    if outer_tmux_supports_sync() {
        attach.args(["-T", "sync"]);
    }
    let status = attach
        .args(["attach-session", "-t", session, "-c"])
        .arg(&cwd)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("tmux exited: {status}")));
    }
    Ok(())
}

fn bind_popups() -> io::Result<()> {
    let exe = env::current_exe()?;
    let exe = exe
        .to_str()
        .ok_or_else(|| io::Error::other("pis executable path is not UTF-8"))?;
    let exe = format!("'{}'", exe.replace('\'', "'\\''").replace('#', "##"));
    let min = crate::ui::MIN_LIST_WIDTH;
    let fraction = crate::ui::LIST_WIDTH_DIVISOR;
    let side_width = format!(
        "w=#{{client_width}}; n=$((w / {fraction})); [ \"$n\" -ge {min} ] || n={min}; [ \"$n\" -le \"$w\" ] || n=$w; "
    );
    let style = match crate::ui::RULE {
        ratatui::style::Color::Rgb(r, g, b) if env::var_os("NO_COLOR").is_none() => {
            format!("-S 'fg=##{r:02x}{g:02x}{b:02x}' ")
        }
        _ => String::new(),
    };
    for (key, mode, context) in [
        (
            "C-s",
            "hop",
            "#{q:session_id} #{q:@pis-picker} #{q:window_id} #{q:@pis-root} #{q:@pis-hop-cache}",
        ),
        ("C-e", "workspace", "#{q:pane_id}"),
        ("C-o", "artifacts", "#{q:pane_id}"),
    ] {
        let (setup, geometry) = match mode {
            "hop" => ("", "-B -w 86% -h 80% -x C -y C".into()),
            "workspace" => (side_width.as_str(), "-B -w \"$n\" -h 100% -x 0 -y 0".into()),
            _ => ("", format!("-w 58 -h 13 -x C -y C {style}")),
        };
        // run-shell expands the keypress context before invoking display-popup.
        let job = format!(
            "{setup}exec tmux -L pis display-popup -E -c #{{q:client_name}} -t #{{q:pane_id}} -d #{{q:pane_current_path}} {geometry} {exe} --pis-popup {mode} {context}"
        );
        run(&["bind-key", "-n", key, "run-shell", "-b", &job])?;
    }
    Ok(())
}

pub fn prepare_pi_window() -> io::Result<()> {
    let pane = env::var("TMUX_PANE").map_err(io::Error::other)?;
    run(&[
        "set-option",
        "-w",
        "-t",
        &pane,
        "remain-on-exit",
        "off",
        ";",
        "set-option",
        "-w",
        "-t",
        &pane,
        "@pis-managed",
        "1",
    ])?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn bridge_path(target: &str) -> io::Result<PathBuf> {
    let socket = pane_path(target, "#{socket_path}")?;
    if !socket.is_absolute() {
        return Err(io::Error::other("could not locate the private tmux socket"));
    }
    Ok(socket.with_extension("pis-web.sock"))
}

#[cfg(unix)]
pub(crate) fn bridge_window(pane: &str) -> io::Result<String> {
    Ok(run(&["display-message", "-p", "-t", pane, "#{window_id}"])?
        .trim()
        .into())
}

pub(crate) fn pane_path(pane: &str, format: &str) -> io::Result<PathBuf> {
    raw(&["display-message", "-p", "-t", pane, format])
        .map(|bytes| path_from_bytes(without_newline(&bytes)))
}

pub(crate) fn append_artifacts(pane: &str, batch: &str) -> io::Result<()> {
    run(&["set-option", "-wa", "-t", pane, "@pis-artifacts", batch]).map(|_| ())
}

pub(crate) fn artifact_cache(pane: &str) -> io::Result<String> {
    run(&["show-options", "-wqv", "-t", pane, "@pis-artifacts"])
}

pub(crate) fn back_to_picker(pane: &str) -> io::Result<()> {
    let manager = Manager::for_popup(pane)?;
    run(&["select-window", "-t", manager.picker()])?;
    Ok(())
}

pub(crate) fn add_session(pane: &str, cwd: &Path) -> io::Result<()> {
    let manager = Manager::for_popup(pane)?;
    let root = pane_path(pane, "#{@pis-root}")?;
    if root.as_os_str().is_empty() {
        return Err(io::Error::other(
            "could not identify the pis session directory",
        ));
    }
    let window = manager.open(&root, None, Some(cwd), false, |_| Ok(false))?;
    manager.switch(&window)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowState {
    Idle,
    Working,
    Complete,
}

#[derive(PartialEq, Eq)]
pub struct ActiveWindow {
    pub id: String,
    pub entered: u128,
    pub state: WindowState,
    pub cwd: PathBuf,
    pub title: String,
}

pub struct Manager {
    session: String,
    picker: String,
}

impl Manager {
    pub(crate) fn from_ids(session: String, picker: String) -> Self {
        Self { session, picker }
    }

    #[cfg(unix)]
    pub(crate) fn web_manager(&self) -> Self {
        Self::from_ids(self.session.clone(), self.picker.clone())
    }

    pub(crate) fn picker(&self) -> &str {
        &self.picker
    }

    pub fn here() -> io::Result<Self> {
        let pane = env::var("TMUX_PANE").map_err(io::Error::other)?;
        let session = run(&["display-message", "-p", "-t", &pane, "#{session_id}"])?;
        let picker = run(&["display-message", "-p", "-t", &pane, "#{window_id}"])?;
        Ok(Self {
            session: session.trim_end().into(),
            picker: picker.trim_end().into(),
        })
    }

    pub(crate) fn for_popup(pane: &str) -> io::Result<Self> {
        let ids = run(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{session_id}\t#{@pis-picker}",
        ])?;
        let (session, picker) = ids
            .trim_end_matches('\n')
            .split_once('\t')
            .filter(|(session, picker)| !session.is_empty() && !picker.is_empty())
            .ok_or_else(|| io::Error::other("could not identify the pis picker"))?;
        Ok(Self {
            session: session.into(),
            picker: picker.into(),
        })
    }

    pub(crate) fn snapshot(&self) -> io::Result<tempfile::TempPath> {
        let path = tempfile::NamedTempFile::new()?.into_temp_path();
        checked(output(
            command()
                .args(["set-option", "-t", &self.session, "@pis-hop-cache"])
                .arg(&path),
        )?)?;
        Ok(path)
    }

    fn windows(&self) -> io::Result<Vec<(PathBuf, ActiveWindow)>> {
        let list = run(&[
            "list-windows",
            "-t",
            &self.session,
            "-F",
            "#{window_id}\t#{@pis-entered}\t#{@pis-state}\t#{@pis-managed}\t#{@pis-title}\t#{pane_current_path}\t#{@pis-file}",
        ])?;
        Ok(list
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(7, '\t');
                let id = fields.next()?;
                let entered = fields.next()?.parse().unwrap_or_default();
                let state = match fields.next()? {
                    "working" => WindowState::Working,
                    "complete" => WindowState::Complete,
                    _ => WindowState::Idle,
                };
                let managed = fields.next()?;
                let title = single_line(fields.next()?);
                let cwd = PathBuf::from(fields.next()?);
                let path = fields.next()?;
                (managed == "1" || !path.is_empty()).then(|| {
                    (
                        PathBuf::from(path),
                        ActiveWindow {
                            id: id.into(),
                            entered,
                            state,
                            cwd,
                            title,
                        },
                    )
                })
            })
            .collect())
    }

    pub(crate) fn running(&self) -> io::Result<Vec<(PathBuf, ActiveWindow)>> {
        let mut windows = self.windows()?;
        windows.sort_unstable_by(|(a_path, a), (b_path, b)| {
            b.entered
                .cmp(&a.entered)
                .then_with(|| a_path.cmp(b_path))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(windows)
    }

    pub fn directory(&self) -> io::Result<PathBuf> {
        let cwd = raw(&[
            "display-message",
            "-p",
            "-t",
            &self.picker,
            "#{session_path}",
        ])?;
        let cwd = path_from_bytes(without_newline(&cwd));
        if cwd.is_absolute() {
            Ok(cwd)
        } else {
            env::current_dir()
        }
    }

    pub fn active(&self) -> io::Result<HashMap<PathBuf, ActiveWindow>> {
        Ok(self
            .windows()?
            .into_iter()
            .filter(|(path, _)| !path.as_os_str().is_empty())
            .collect())
    }

    #[cfg(unix)]
    pub(crate) fn file_action_lock(&self) -> io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = bridge_path(&self.picker)?.with_extension("actions.lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        file.lock()?;
        Ok(file)
    }

    pub(crate) fn with_history<T>(
        &self,
        targets: &[Session],
        action: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        #[cfg(unix)]
        let _guard = self.file_action_lock()?;
        let claims = self.file_claims()?;
        for session in targets {
            if claimed(&claims, &session.file.path).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Session is running.",
                ));
            }
            if !session.file.current() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Session changed on disk.",
                ));
            }
        }
        action()
    }

    fn file_claims(&self) -> io::Result<Vec<(PathBuf, String)>> {
        // Query file claims separately: titles and working directories may contain separators.
        let ids = run(&["list-windows", "-t", &self.session, "-F", "#{window_id}"])?;
        let mut claims = Vec::new();
        for id in ids.lines() {
            let file = raw(&["show-options", "-wqv", "-t", id, "@pis-file"])?;
            let file = without_newline(&file);
            if !file.is_empty() {
                claims.push((path_from_bytes(file), id.to_owned()));
            }
        }
        Ok(claims)
    }

    pub fn close(&self, window: &str) -> io::Result<()> {
        run(&["kill-window", "-t", window])?;
        Ok(())
    }

    pub fn leave(&self) -> io::Result<()> {
        let client = run(&[
            "display-message",
            "-p",
            "-t",
            &self.picker,
            "#{client_name}",
        ])?;
        let client = client.trim_end_matches('\n');
        if !client.is_empty() {
            run(&["detach-client", "-t", client])?;
        }
        Ok(())
    }

    pub fn open(
        &self,
        root: &Path,
        session: Option<&Session>,
        cwd: Option<&Path>,
        resume: bool,
        mut on_wait: impl FnMut(Option<usize>) -> io::Result<bool>,
    ) -> io::Result<String> {
        #[cfg(unix)]
        let _guard = self.file_action_lock()?;
        if resume && let Some(session) = session {
            if let Some(window) = claimed(&self.file_claims()?, &session.file.path) {
                return Ok(window.to_owned());
            }
            if !session.file.path.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Session no longer exists.",
                ));
            }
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
        if let Some(cwd) = cwd
            .or_else(|| session.map(|item| item.cwd.as_path()))
            .filter(|cwd| cwd.is_dir())
        {
            // tmux expands formats in -c, but a selected directory is a literal path.
            let bytes = cwd.as_os_str().as_encoded_bytes();
            new.arg("-c");
            if bytes.contains(&b'#') {
                let escaped: Vec<_> = bytes
                    .iter()
                    .flat_map(|&byte| std::iter::once(byte).chain((byte == b'#').then_some(byte)))
                    .collect();
                new.arg(path_from_bytes(&escaped));
            } else {
                new.arg(cwd);
            }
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
        // Claim the file before releasing the same lock used for history mutations.
        if resume && let Some(session) = session {
            let marker = checked(output(
                command()
                    .args(["set-option", "-w", "-t", window, "@pis-file"])
                    .arg(&session.file.path),
            )?);
            if let Err(error) = marker {
                let _ = self.close(window);
                return Err(error);
            }
        }
        #[cfg(unix)]
        drop(_guard);
        let started = Instant::now();
        let mut last_tick = None;
        let mut first_visible = None;
        let mut last_screen = Vec::new();
        let mut last_change = started;
        loop {
            let elapsed = started.elapsed();
            let tick = elapsed
                .checked_sub(Duration::from_millis(120))
                .map(|elapsed| (elapsed.as_millis() / 180) as usize);
            let update = tick.filter(|_| tick != last_tick);
            last_tick = tick;
            let abort = match on_wait(update) {
                Ok(true) => Some(io::Error::other("Cancelled Pi startup.")),
                Ok(false) if elapsed >= START_TIMEOUT => Some(io::Error::other(format!(
                    "Pi did not become ready within {} seconds.",
                    START_TIMEOUT.as_secs()
                ))),
                Ok(false) => None,
                Err(error) => Some(error),
            };
            if let Some(error) = abort {
                // Only close the window created by this launch, not another running Pi.
                let _ = self.close(window);
                return Err(error);
            }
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
            thread::sleep(Duration::from_millis(35));
        }
        Ok(window.to_owned())
    }

    pub(crate) fn switch(&self, window: &str) -> io::Result<()> {
        let entered = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string();
        run(&["set-option", "-w", "-t", window, "@pis-entered", &entered])?;
        run(&[
            "select-window",
            "-t",
            window,
            ";",
            "if-shell",
            "-F",
            "-t",
            window,
            "#{==:#{@pis-state},complete}",
            &format!("set-option -wu -t {window} @pis-state"),
        ])?;
        Ok(())
    }

    pub fn visit(&self, window: &str) -> io::Result<()> {
        self.switch(window)?;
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

fn claimed<'a>(claims: &'a [(PathBuf, String)], path: &Path) -> Option<&'a str> {
    let canonical = path.canonicalize().ok();
    claims
        .iter()
        .find(|(file, _)| {
            file == path
                || canonical
                    .as_ref()
                    .is_some_and(|path| file.canonicalize().as_ref().ok() == Some(path))
        })
        .map(|(_, id)| id.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_picker_command_and_roots() {
        assert_eq!(
            root_from_picker_command("/tmp/pis --pis-picker /tmp/sessions").as_deref(),
            Some(&b"/tmp/sessions"[..])
        );
        assert_eq!(
            root_from_picker_command("exec /tmp/pis --pis-picker '/tmp/with space'").as_deref(),
            Some(&b"/tmp/with space"[..])
        );
        assert_eq!(
            root_from_picker_command("\"exec /tmp/pis --pis-picker /tmp/sessions\"").as_deref(),
            Some(&b"/tmp/sessions"[..])
        );
        assert_eq!(root_from_picker_command("sleep 60"), None);
    }
}
