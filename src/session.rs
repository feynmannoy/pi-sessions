use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use walkdir::WalkDir;

const DAY: Duration = Duration::from_secs(86_400);
const RECENT: Duration = Duration::from_secs(3 * 86_400);
const BODY_LIMIT: usize = 8_000;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FileKey {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub size: u64,
}

impl FileKey {
    pub fn read(path: PathBuf) -> io::Result<Self> {
        let info = fs::metadata(&path)?;
        Ok(Self {
            path,
            modified: info.modified()?,
            size: info.len(),
        })
    }

    pub fn current(&self) -> bool {
        Self::read(self.path.clone()).is_ok_and(|current| current == *self)
    }

    pub fn recent(&self) -> bool {
        self.modified.elapsed().unwrap_or_default() < RECENT
    }

    pub fn today(&self) -> bool {
        self.modified.elapsed().unwrap_or_default() < DAY
    }
}

pub fn discover(root: &Path) -> Vec<FileKey> {
    let mut files: Vec<_> = WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file() && entry.path().extension().is_some_and(|x| x == "jsonl")
        })
        .filter_map(|entry| FileKey::read(entry.into_path()).ok())
        .collect();
    files.sort_unstable_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    files
}

#[derive(Clone, Debug)]
pub struct Session {
    pub file: FileKey,
    pub cwd: PathBuf,
    pub title: String,
}

impl Session {
    pub fn project(&self) -> String {
        single_line(
            &self
                .cwd
                .file_name()
                .unwrap_or(self.cwd.as_os_str())
                .to_string_lossy(),
        )
    }
}

fn json(line: &[u8]) -> Value {
    serde_json::from_slice(line).unwrap_or(Value::Null)
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub fn single_line(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

fn content(message: &Value) -> String {
    let body = &message["content"];
    if let Some(text) = body.as_str() {
        return text.to_owned();
    }
    body.as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| match string(&block["type"]) {
            "text" => block["text"].as_str(),
            "image" => Some("[Image]"),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn skill(text: &str) -> Option<(&str, &str)> {
    let (tag, rest) = text.strip_prefix("<skill name=\"")?.split_once('\n')?;
    let (name, location) = tag.split_once("\" location=\"")?;
    if !location.ends_with("\">") {
        return None;
    }
    let rest = rest
        .split_once("\n</skill>")
        .map_or("", |(_, rest)| rest.trim_start_matches('\n'));
    Some((name, rest))
}

fn title(text: &str) -> String {
    let label = if let Some((name, _)) = skill(text) {
        format!("Skill · {name}")
    } else {
        text.chars().take(512).collect()
    };
    single_line(&label)
}

pub fn metadata(file: FileKey) -> Option<Session> {
    let mut reader = BufReader::new(File::open(&file.path).ok()?);
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line).ok()?;
    let header = json(&line);
    let cwd = string(&header["cwd"]);
    if header["type"] != "session" || cwd.is_empty() {
        return None;
    }
    let mut name = String::new();
    let mut first_prompt = String::new();
    let session_info = memchr::memmem::Finder::new(b"\"session_info\"");
    let user = memchr::memmem::Finder::new(b"\"user\"");
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        if session_info.find(&line).is_some() {
            let entry = json(&line);
            if entry["type"] == "session_info" {
                name = title(string(&entry["name"]));
            }
        } else if first_prompt.is_empty() && user.find(&line).is_some() {
            let entry = json(&line);
            if entry["type"] == "message" && entry["message"]["role"] == "user" {
                first_prompt = title(&content(&entry["message"]));
            }
        }
    }
    let title = if !name.is_empty() {
        name
    } else if !first_prompt.is_empty() {
        first_prompt
    } else {
        "Untitled session".into()
    };
    Some(Session {
        file,
        cwd: cwd.into(),
        title,
    })
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Model {
    pub provider: String,
    pub name: String,
}

impl Model {
    fn from_fields(entry: &Value, model_field: &str) -> Option<Self> {
        let name = single_line(string(&entry[model_field]));
        (!name.is_empty()).then(|| Self {
            provider: single_line(string(&entry["provider"])),
            name,
        })
    }
}

#[derive(Clone, Copy)]
pub enum Kind {
    User,
    Assistant,
    Tools,
    Notice,
}

pub struct Message {
    pub kind: Kind,
    pub body: String,
    pub skill: Option<String>,
    pub truncated: bool,
}

impl Message {
    fn new(kind: Kind, body: String) -> Self {
        Self {
            kind,
            body,
            skill: None,
            truncated: false,
        }
    }
}

pub struct Preview {
    pub messages: VecDeque<Message>,
    pub model: Option<Model>,
    pub tokens: Option<u64>,
}

impl Preview {
    pub fn notice(text: &str) -> Self {
        Self {
            messages: [Message::new(Kind::Notice, text.into())].into(),
            model: None,
            tokens: None,
        }
    }
}

#[derive(Default)]
struct Entry {
    id: Option<String>,
    parent: Option<String>,
    message: Option<Message>,
    tools: Vec<String>,
    model: Option<Model>,
    tokens: Option<u64>,
    compaction: bool,
    model_change: bool,
}

impl Entry {
    fn from(value: &Value) -> Self {
        let mut entry = Self {
            id: value["id"].as_str().map(str::to_owned),
            parent: value["parentId"].as_str().map(str::to_owned),
            ..Self::default()
        };
        match string(&value["type"]) {
            "model_change" => {
                entry.model = Model::from_fields(value, "modelId");
                entry.model_change = entry.model.is_some();
            }
            "compaction" => entry.compaction = true,
            "message" => {
                let msg = &value["message"];
                let role = string(&msg["role"]);
                if matches!(role, "user" | "assistant") {
                    let text = content(msg);
                    let (skill, text) = if role == "user" {
                        skill(&text).map_or((None, text.as_str()), |(name, tail)| {
                            (Some(single_line(name)), tail)
                        })
                    } else {
                        (None, text.as_str())
                    };
                    let text = text.trim_matches('\n');
                    if !text.trim().is_empty() || skill.is_some() {
                        let mut chars = text
                            .chars()
                            .filter(|&ch| !ch.is_control() || ch == '\n' || ch == '\t');
                        let kind = if role == "user" {
                            Kind::User
                        } else {
                            Kind::Assistant
                        };
                        let body = chars.by_ref().take(BODY_LIMIT).collect();
                        entry.message = Some(Message {
                            kind,
                            body,
                            skill,
                            truncated: chars.next().is_some(),
                        });
                    }
                }
                if role == "assistant" {
                    entry.model = Model::from_fields(msg, "model");
                    if !matches!(string(&msg["stopReason"]), "aborted" | "error") {
                        let usage = &msg["usage"];
                        let total = usage["totalTokens"]
                            .as_u64()
                            .filter(|&n| n != 0)
                            .unwrap_or_else(|| {
                                ["input", "output", "cacheRead", "cacheWrite"]
                                    .iter()
                                    .filter_map(|key| usage[*key].as_u64())
                                    .fold(0, u64::saturating_add)
                            });
                        entry.tokens = (total != 0).then_some(total);
                    }
                    entry.tools = msg["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|block| block["type"] == "toolCall")
                        .map(|block| {
                            let name = single_line(string(&block["name"]));
                            if name.is_empty() { "tool".into() } else { name }
                        })
                        .collect();
                }
            }
            _ => {}
        }
        entry
    }
}

pub fn preview(path: &Path, cancelled: impl Fn() -> bool) -> Option<io::Result<Preview>> {
    let result = (|| -> io::Result<Option<Preview>> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line)?;
        if json(&line)["type"] != "session" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid session header",
            ));
        }
        let mut entries = Vec::new();
        loop {
            if cancelled() {
                return Ok(None);
            }
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if let value @ Value::Object(_) = json(&line) {
                entries.push(Entry::from(&value));
            }
        }
        let mut branch = Vec::new();
        if entries.last().is_some_and(|last| last.id.is_some()) {
            let mut indices: HashMap<_, _> = entries
                .iter()
                .enumerate()
                .filter_map(|(i, e)| Some((e.id.as_deref()?, i)))
                .collect();
            let mut next = entries.last().and_then(|entry| entry.id.as_deref());
            while let Some(i) = next.and_then(|id| indices.remove(id)) {
                branch.push(i);
                next = entries[i].parent.as_deref();
            }
            branch.reverse();
        } else {
            branch.extend(0..entries.len());
        }
        let mut out = Preview {
            messages: VecDeque::new(),
            model: None,
            tokens: None,
        };
        let mut tools = Vec::<(String, usize)>::new();
        let mut explicit_model = false;
        for i in branch {
            if cancelled() {
                return Ok(None);
            }
            let entry = std::mem::take(&mut entries[i]);
            if entry.compaction {
                out.tokens = None;
            }
            // A model_change sets the selected model; a message may have used a fallback.
            if entry.model.is_some() && (entry.model_change || !explicit_model) {
                explicit_model |= entry.model_change;
                out.model = entry.model;
            }
            if entry.tokens.is_some() {
                out.tokens = entry.tokens;
            }
            if let Some(message) = entry.message {
                flush_tools(&mut out.messages, &mut tools);
                push(&mut out.messages, message);
            }
            for name in entry.tools {
                if let Some((_, count)) = tools.iter_mut().find(|(known, _)| *known == name) {
                    *count += 1;
                } else {
                    tools.push((name, 1));
                }
            }
        }
        flush_tools(&mut out.messages, &mut tools);
        if out.messages.is_empty() {
            push(
                &mut out.messages,
                Message::new(Kind::Notice, "No messages to preview.".into()),
            );
        }
        Ok(Some(out))
    })();
    result.transpose()
}

fn push(out: &mut VecDeque<Message>, message: Message) {
    if out.len() == 16 {
        out.pop_front();
    }
    out.push_back(message);
}

fn flush_tools(out: &mut VecDeque<Message>, tools: &mut Vec<(String, usize)>) {
    if !tools.is_empty() {
        let body = tools
            .drain(..)
            .map(|(name, count)| {
                if count == 1 {
                    name
                } else {
                    format!("{name} ×{count}")
                }
            })
            .collect::<Vec<_>>()
            .join(" · ");
        push(out, Message::new(Kind::Tools, format!("Tools  {body}")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_latest_title_and_active_branch_context() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(br#"{"type":"session","cwd":"/tmp/project"}
{"type":"message","id":"a","parentId":null,"message":{"role":"user","content":"First prompt"}}
{"type":"message","id":"b","parentId":"a","message":{"role":"assistant","model":"unused","usage":{"totalTokens":777},"content":"Inactive branch"}}
{"type":"model_change","id":"c","parentId":"a","provider":"example","modelId":"selected"}
{"type":"message","id":"d","parentId":"c","message":{"role":"assistant","model":"fallback","usage":{"input":1200,"cacheRead":1000,"output":200},"content":[{"type":"text","text":"Active branch"},{"type":"toolCall","name":"read","arguments":{"hidden":true}},{"type":"toolCall","name":"read"}]}}
{"type":"session_info","id":"e","parentId":"d","name":"Renamed"}
"#).unwrap();
        let session = metadata(FileKey::read(file.path().to_owned()).unwrap()).unwrap();
        assert_eq!(session.title, "Renamed");
        let body = preview(file.path(), || false).unwrap().unwrap();
        assert_eq!(body.model.unwrap().name, "selected");
        assert_eq!(body.tokens, Some(2400));
        assert_eq!(
            body.messages
                .iter()
                .map(|msg| msg.body.as_str())
                .collect::<Vec<_>>(),
            ["First prompt", "Active branch", "Tools  read ×2"]
        );
        assert!(preview(file.path(), || true).is_none());
    }
}
