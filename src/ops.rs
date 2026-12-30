use crate::session::{Model, Session, single_line};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(crate) fn home(path: &OsStr) -> PathBuf {
    let path = Path::new(path);
    if let (Ok(rest), Some(dir)) = (path.strip_prefix("~"), std::env::home_dir()) {
        dir.join(rest)
    } else {
        path.to_owned()
    }
}

pub fn session_root(overridden: Option<&OsStr>) -> PathBuf {
    let agent = std::env::var_os("PI_CODING_AGENT_DIR")
        .map(|dir| home(&dir))
        .unwrap_or_else(|| home(OsStr::new("~/.pi/agent")));
    overridden
        .map(OsStr::to_owned)
        .or_else(|| std::env::var_os("PI_CODING_AGENT_SESSION_DIR").filter(|root| !root.is_empty()))
        .or_else(|| {
            let settings: Value =
                serde_json::from_slice(&fs::read(agent.join("settings.json")).ok()?).ok()?;
            settings["sessionDir"]
                .as_str()
                .filter(|path| !path.is_empty())
                .map(OsString::from)
        })
        .map(|path| home(&path))
        .unwrap_or_else(|| agent.join("sessions"))
}

#[derive(Clone)]
pub struct Pi {
    pub session_dir: Option<PathBuf>,
}

impl Pi {
    fn command(&self) -> Command {
        let mut command = Command::new("pi");
        if let Some(dir) = &self.session_dir {
            command.arg("--session-dir").arg(dir);
        }
        command
    }

    pub fn window(&self, session: Option<&OsStr>) -> io::Result<()> {
        let extension = tempfile::Builder::new().prefix("pi-sessions-").tempdir()?;
        let script = extension.path().join("back.ts");
        fs::write(&script, include_bytes!("../extensions/back.ts"))?;
        fs::write(
            extension.path().join("auto-name.ts"),
            include_bytes!("../extensions/auto-name.ts"),
        )?;
        let mut command = self.command();
        command
            .env("PIS_EXECUTABLE", std::env::current_exe()?)
            .arg("-e")
            .arg(script);
        #[cfg(unix)]
        if let Ok(pane) = std::env::var("TMUX_PANE")
            && let (Ok(default_socket), Ok(window)) = (
                crate::tmux::bridge_path(&pane),
                crate::tmux::bridge_window(&pane),
            )
        {
            let socket = std::env::var_os("PIS_WEB_SOCKET")
                .filter(|path| Path::new(path).exists())
                .map(PathBuf::from)
                .unwrap_or(default_socket);
            let bridge = extension.path().join("web-bridge.ts");
            fs::write(&bridge, include_bytes!("../extensions/web-bridge.ts"))?;
            command
                .env("PIS_WEB_SOCKET", socket)
                .env("PIS_WEB_WINDOW", window)
                .arg("-e")
                .arg(bridge);
        }
        if let Some(session) = session {
            command.arg("--session").arg(session);
        }
        let status = command.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("Pi exited: {status}")))
        }
    }

    pub fn rename(&self, session: &Session, name: &str) -> String {
        match self.rename_result(session, name) {
            Ok(()) => format!("Renamed to {name}"),
            Err(error) => format!("Rename failed: {error}"),
        }
    }

    pub(crate) fn rename_result(&self, session: &Session, name: &str) -> io::Result<()> {
        let mut command = self.command();
        command
            .args([
                "--mode",
                "rpc",
                "--offline",
                "--no-approve",
                "--no-extensions",
                "--no-mcp",
                "--session",
            ])
            .arg(&session.file.path);
        let input = format!(
            "{}\n",
            json!({"id":"rename", "type":"set_session_name", "name":name})
        );
        let reply = rename_rpc(command, input.as_bytes())?;
        if reply["success"] == true {
            Ok(())
        } else {
            Err(io::Error::other(single_line(
                reply["error"].as_str().unwrap_or("Pi rejected the title"),
            )))
        }
    }
}

// The catalogue is optional and runs away from the UI. Older Pi versions or offline
// providers can omit a model; in that case the footer only displays recorded tokens.
pub fn model_windows() -> HashMap<Model, u64> {
    let mut command = Command::new("pi");
    command.args(["--offline", "--no-extensions", "--no-mcp", "--list-models"]);
    run(command).map_or_else(|_| HashMap::new(), |out| parse_windows(&out))
}

fn parse_windows(out: &str) -> HashMap<Model, u64> {
    let mut header = false;
    out.lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.starts_with(&["provider", "model", "context"]) {
                header = true;
                return None;
            }
            if !header || fields.len() != 6 {
                return None;
            }
            let count = fields[2];
            let (value, scale) = if let Some(n) = count.strip_suffix('K') {
                (n, 1_000.0)
            } else if let Some(n) = count.strip_suffix('M') {
                (n, 1_000_000.0)
            } else {
                (count, 1.0)
            };
            let size = (value.parse::<f64>().ok()? * scale).round() as u64;
            (size > 0).then(|| {
                (
                    Model {
                        provider: fields[0].into(),
                        name: fields[1].into(),
                    },
                    size,
                )
            })
        })
        .collect()
}

const PI_TIMEOUT: Duration = Duration::from_secs(15);

fn rename_rpc(mut command: Command, input: &[u8]) -> io::Result<Value> {
    let mut errors = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.try_clone()?)
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, replies) = mpsc::channel();
    thread::spawn(move || {
        let mut send = Some(send);
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if send.is_some()
                && let Ok(reply) = serde_json::from_str::<Value>(&line)
                && reply["type"] == "response"
                && reply["id"] == "rename"
                && let Some(send) = send.take()
            {
                let _ = send.send(reply);
            }
        }
    });
    // Pi can begin shutting down on EOF; keep stdin open until the response arrives.
    let deadline = Instant::now() + PI_TIMEOUT;
    let _ = stdin.write_all(input);
    let response = replies.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    drop(stdin);
    let status = wait(&mut child, deadline);
    if let Ok(reply) = response {
        return Ok(reply);
    }
    let status = status?;
    if !status.success() {
        errors.rewind()?;
        let mut stderr = String::new();
        BufReader::new(errors).read_line(&mut stderr)?;
        let detail = single_line(&stderr);
        return Err(io::Error::other(if detail.is_empty() {
            format!("Pi exited: {status}")
        } else {
            detail
        }));
    }
    Err(io::Error::other("Pi did not confirm the change"))
}

fn wait(child: &mut Child, deadline: Instant) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Pi did not respond in 15 seconds",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn run(mut command: Command) -> io::Result<String> {
    let mut output = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let status = wait(&mut child, Instant::now() + PI_TIMEOUT)?;
    if !status.success() {
        return Err(io::Error::other(format!("Pi exited: {status}")));
    }
    output.rewind()?;
    let mut text = String::new();
    output.read_to_string(&mut text)?;
    Ok(text)
}

pub fn trash(targets: &[Session]) -> String {
    let mut count = 0;
    let mut first_error = None;
    for session in targets {
        match trash_session(session) {
            Ok(()) => count += 1,
            Err(error) => {
                first_error.get_or_insert(error.to_string());
            }
        }
    }
    match first_error {
        None if count == 1 => "Moved session to Trash.".into(),
        None => format!("Moved {count} sessions to Trash."),
        Some(error) if targets.len() == 1 => error,
        Some(error) => format!("Trashed {count}, failed {}. {error}", targets.len() - count),
    }
}

pub(crate) fn trash_session(session: &Session) -> io::Result<()> {
    if !session.file.current() {
        return Err(io::Error::other(
            "Session changed on disk; review it before trying again.",
        ));
    }
    match Command::new("trash")
        .arg(&session.file.path)
        .stdin(Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(io::Error::other(format!(
            "Trash failed: {}",
            single_line(&String::from_utf8_lossy(&output.stderr))
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(io::Error::other(
            "Trash unavailable: install the trash command.",
        )),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_offline_catalogue() {
        let models = parse_windows(
            "some notice\nprovider  model  context  max-out  thinking  images\nopenai  test  1.1M  32K  yes  yes\ncustom  test  12.5K  4K  no  no\n",
        );
        assert_eq!(
            models[&Model {
                provider: "openai".into(),
                name: "test".into()
            }],
            1_100_000
        );
        assert_eq!(
            models[&Model {
                provider: "custom".into(),
                name: "test".into()
            }],
            12_500
        );
    }
}
