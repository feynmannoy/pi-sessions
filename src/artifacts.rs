use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    process::Command,
};

const TAIL: u64 = 256 * 1024;
const HEADER: u64 = 8 * 1024;
const ITEMS: usize = 64;

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(crate) enum Target {
    File(PathBuf),
    Url(String),
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Artifact {
    pub target: Target,
    pub title: String,
    pub detail: String,
    pub kind: String,
}

impl Artifact {
    fn new(target: Target, label: &str, cwd: &Path) -> Self {
        let (fallback, detail, kind) = match &target {
            Target::File(path) => {
                let detail = path
                    .strip_prefix(cwd)
                    .ok()
                    .filter(|relative| {
                        !relative.as_os_str().is_empty()
                            && !relative.components().any(|c| c == Component::ParentDir)
                    })
                    .map_or_else(
                        || path.display().to_string(),
                        |relative| format!("./{}", relative.display()),
                    );
                (
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned(),
                    detail,
                    path.extension()
                        .and_then(|ext| ext.to_str())
                        .map_or_else(|| "Document".into(), str::to_ascii_uppercase),
                )
            }
            Target::Url(url) => (
                url.split_once("://")
                    .map_or(url.as_str(), |(_, value)| value)
                    .to_owned(),
                url.clone(),
                "Web".into(),
            ),
        };
        let label = crate::session::single_line(label);
        let title = if label.is_empty()
            || label == detail
            || detail.strip_prefix("./") == Some(label.as_str())
        {
            crate::session::single_line(&fallback)
        } else {
            label
        };
        Self {
            target,
            title,
            detail: crate::session::single_line(&detail),
            kind: crate::session::single_line(&kind),
        }
    }
}

impl Target {
    pub fn open(&self) -> io::Result<()> {
        let argument = match self {
            Self::File(path) => {
                match path.metadata() {
                    Ok(metadata) if metadata.is_file() => {}
                    Ok(_) => {
                        return Err(io::Error::other(format!("Not a file: {}", path.display())));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Err(io::Error::other(format!(
                            "File not found: {}",
                            path.display()
                        )));
                    }
                    Err(error) => {
                        return Err(io::Error::other(format!(
                            "Cannot open {}: {error}",
                            path.display()
                        )));
                    }
                }
                path.as_os_str()
            }
            Self::Url(url) => url.as_ref(),
        };
        let output = Command::new("open").arg(argument).output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(crate::session::single_line(
                &String::from_utf8_lossy(&output.stderr),
            )))
        }
    }
}

// Only harvest the current turn; an unfinished turn must not re-record an older reply.
// Only a final assistant message qualifies, never a tool result or an intermediate tool call.
fn latest(data: &[u8]) -> Option<Value> {
    for line in data.rsplit(|&b| b == b'\n') {
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if entry["type"] != "message" {
            continue;
        }
        let message = &entry["message"];
        match message["role"].as_str() {
            Some("user") => return None,
            Some("assistant") => {
                let final_stop = matches!(message["stopReason"].as_str(), None | Some("stop"));
                let calls_tool = message["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "toolCall"));
                return (final_stop && !calls_tool).then(|| entry["message"].clone());
            }
            _ => {}
        }
    }
    None
}

fn target(text: &str, cwd: &Path, markdown_link: bool) -> Option<Target> {
    if text.chars().any(char::is_control) {
        return None;
    }
    if let Some(host) = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
    {
        return (!host.is_empty()
            && !host.starts_with(['/', '#', '?'])
            && !text.chars().any(char::is_whitespace))
        .then(|| Target::Url(text.into()));
    }
    if text.is_empty()
        || text.starts_with('#')
        || text.contains(':')
        || text.starts_with("//")
        || text.ends_with('/')
        || Path::new(text).file_name().is_none()
    {
        return None;
    }
    // Plain text must look like a path; avoid turning ordinary prose and dotted identifiers into files.
    if !markdown_link
        && !text.contains('/')
        && !Path::new(text).extension().is_some_and(|ext| {
            matches!(
                ext.to_str(),
                Some(
                    "md" | "pdf"
                        | "html"
                        | "htm"
                        | "png"
                        | "jpg"
                        | "jpeg"
                        | "webp"
                        | "svg"
                        | "gif"
                        | "zip"
                        | "csv"
                        | "txt"
                        | "docx"
                        | "xlsx"
                        | "pptx"
                )
            )
        })
    {
        return None;
    }
    if !markdown_link
        && !text.starts_with(['/', '.', '~'])
        && text.contains('/')
        && (text.chars().any(char::is_whitespace) || Path::new(text).extension().is_none())
    {
        return None;
    }
    let expanded = crate::ops::home(text.as_ref());
    Some(Target::File(cwd.join(expanded)))
}

fn extract(message: &Value, cwd: &Path) -> Vec<Artifact> {
    let blocks = message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str());
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |item: Option<Target>, label: &str| {
        if let Some(item) = item
            && out.len() < ITEMS
            && seen.insert(item.clone())
        {
            out.push(Artifact::new(item, label, cwd));
        }
    };
    for block in message["content"].as_str().into_iter().chain(blocks) {
        let mut link: Option<(Option<Target>, String)> = None;
        let mut code_block = false;
        for event in Parser::new(block) {
            match event {
                Event::Start(Tag::Link { dest_url, .. }) => {
                    link = Some((target(&dest_url, cwd, true), String::new()))
                }
                Event::End(TagEnd::Link) => {
                    if let Some((target, label)) = link.take() {
                        push(target, &label);
                    }
                }
                Event::Start(Tag::CodeBlock(_)) => code_block = true,
                Event::End(TagEnd::CodeBlock) => code_block = false,
                Event::Text(text) | Event::Code(text) if link.is_some() => {
                    if let Some((_, label)) = &mut link {
                        label.push_str(&text);
                    }
                }
                Event::Text(text) if !code_block => {
                    for word in text.split_whitespace() {
                        let word = word.trim_matches([
                            '(', ')', '[', ']', '{', '}', '"', '\'', ',', ';', '。', '，', '；',
                            '（', '）', '！', '？',
                        ]);
                        push(target(word.trim_end_matches('.'), cwd, false), "");
                    }
                }
                Event::Code(text) if !code_block => push(target(&text, cwd, false), ""),
                _ => {}
            }
        }
    }
    out
}

pub(crate) fn record(pane: &str, cwd: &Path) -> io::Result<()> {
    let path = crate::tmux::pane_path(pane, "#{@pis-file}")?;
    if !path.as_os_str().is_empty() {
        let items = read_latest(&path, cwd)?;
        if !items.is_empty() {
            let mut batch = serde_json::to_string(&items)?;
            batch.push('\n');
            crate::tmux::append_artifacts(pane, &batch)?;
        }
    }
    Ok(())
}

pub(crate) fn cached(pane: &str) -> io::Result<Vec<Artifact>> {
    Ok(decode_cache(&crate::tmux::artifact_cache(pane)?))
}

fn decode_cache(cache: &str) -> Vec<Artifact> {
    let mut seen = HashSet::new();
    cache
        .lines()
        .rev()
        .filter_map(|batch| serde_json::from_str::<Vec<Artifact>>(batch).ok())
        .flatten()
        .filter(|item| seen.insert(item.target.clone()))
        .collect()
}

fn read_latest(path: &Path, fallback: &Path) -> io::Result<Vec<Artifact>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let offset = size.saturating_sub(TAIL);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    (&mut file).take(TAIL).read_to_end(&mut bytes)?;
    let start = if offset == 0 {
        0
    } else {
        bytes
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    };
    let Some(message) = latest(&bytes[start..]) else {
        return Ok(Vec::new());
    };
    file.rewind()?;
    let mut header = Vec::new();
    BufReader::new(file.take(HEADER)).read_until(b'\n', &mut header)?;
    let header: Value = serde_json::from_slice(&header).unwrap_or_default();
    let cwd = header["cwd"]
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .unwrap_or(fallback);
    Ok(extract(&message, cwd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn shows_local_paths_relative_without_changing_open_targets() {
        let items = extract(
            &json!({"content": "[./a.txt](./a.txt) [docs/b.txt](docs/b.txt) [outside](/other/c.txt) [parent](../d.txt)"}),
            Path::new("/project"),
        );
        let shown: Vec<_> = items
            .iter()
            .map(|item| (item.title.as_str(), item.detail.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("a.txt", "./a.txt"),
                ("b.txt", "./docs/b.txt"),
                ("outside", "/other/c.txt"),
                ("parent", "/project/../d.txt"),
            ]
        );
        assert_eq!(items[0].target, Target::File("/project/./a.txt".into()));
        assert_eq!(items[3].target, Target::File("/project/../d.txt".into()));
    }

    #[test]
    fn rejects_directory_syntax_without_checking_the_filesystem() {
        let message = json!({"content": "Root `/`, [folder](docs/), `./`, [up](../), [**Report**](docs/report.pdf)"});
        let items = extract(&message, Path::new("/nonexistent"));
        assert_eq!(items.len(), 1);
        assert_eq!(
            (
                &items[0].title[..],
                &items[0].detail[..],
                &items[0].kind[..]
            ),
            ("Report", "./docs/report.pdf", "PDF")
        );
        assert!(
            items[0]
                .target
                .open()
                .unwrap_err()
                .to_string()
                .starts_with("File not found:")
        );
    }

    #[test]
    fn extracts_only_the_newest_final_reply_with_a_fixed_tail_budget() {
        let data = json!({"type":"message","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"`docs/report.md`, [again](docs/report.md) and [Preview](http://localhost:5173). https://example.org/demo.\n\n```\nhttp://internal.invalid\n```"}]}});
        let older = json!({"type":"message","message":{"role":"assistant","content":"http://older.invalid"}});
        let tools = json!({"type":"message","message":{"role":"toolResult","content":"http://logs.invalid"}});
        for megabytes in [1, 100] {
            let mut file = NamedTempFile::new().unwrap();
            writeln!(file, "{{\"type\":\"session\",\"cwd\":\"/project\"}}").unwrap();
            // Sparse prefix: even a huge prior entry cannot grow the reading budget.
            file.seek(SeekFrom::Start(megabytes * 1024 * 1024)).unwrap();
            writeln!(file, "\n{older}\n{tools}\n{data}").unwrap();
            let items = read_latest(file.path(), Path::new("/fallback")).unwrap();
            assert_eq!(
                (&items[1].title[..], &items[1].kind[..]),
                ("Preview", "Web")
            );
            assert_eq!(items[0].detail, "./docs/report.md");
            assert_eq!(
                items
                    .into_iter()
                    .map(|item| item.target)
                    .collect::<Vec<_>>(),
                vec![
                    Target::File(PathBuf::from("/project/docs/report.md")),
                    Target::Url("http://localhost:5173".into()),
                    Target::Url("https://example.org/demo".into()),
                ]
            );
            writeln!(
                file,
                "{{\"type\":\"message\",\"message\":{{\"role\":\"user\"}}}}"
            )
            .unwrap();
            assert!(
                read_latest(file.path(), Path::new("/fallback"))
                    .unwrap()
                    .is_empty()
            );
        }
    }
}
