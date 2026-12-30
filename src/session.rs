use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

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

pub(crate) fn age_heading(modified: SystemTime) -> &'static str {
    let age = modified.elapsed().unwrap_or_default();
    if age < DAY {
        "Within 24h"
    } else if age < RECENT {
        "24–72h ago"
    } else {
        "Older than 72h"
    }
}

#[derive(Default)]
pub struct Discovery {
    directories: HashMap<PathBuf, Directory>,
    sorted: Vec<FileKey>,
    last_full_scan: Option<Instant>,
}

struct Directory {
    modified: SystemTime,
    children: Vec<PathBuf>,
    files: Vec<FileKey>,
}

impl Discovery {
    pub fn files(&mut self, root: &Path, refresh: &HashSet<PathBuf>) -> Vec<FileKey> {
        // New files change their containing directory's mtime, but appends do not.
        // Recheck recent and explicitly loaded files on each return, and periodically
        // recheck the full archive for changes made by other processes.
        let full = self
            .last_full_scan
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(60));
        if full {
            self.last_full_scan = Some(Instant::now());
        }
        let mut seen = HashSet::new();
        let mut pending = vec![root.to_owned()];
        let mut changed = false;
        while let Some(path) = pending.pop() {
            let Ok(modified) = fs::metadata(&path).and_then(|info| info.modified()) else {
                continue;
            };
            let directory = self.directories.get(&path);
            if full || directory.is_none_or(|dir| dir.modified != modified) {
                let Ok(entries) = fs::read_dir(&path) else {
                    continue;
                };
                let mut files = Vec::new();
                let mut children = Vec::new();
                for entry in entries.flatten() {
                    let Ok(kind) = entry.file_type() else {
                        continue;
                    };
                    let path = entry.path();
                    if kind.is_dir() {
                        children.push(path);
                    } else if kind.is_file()
                        && path.extension().is_some_and(|ext| ext == "jsonl")
                        && let Ok(file) = FileKey::read(path)
                    {
                        files.push(file);
                    }
                }
                self.directories.insert(
                    path.clone(),
                    Directory {
                        modified,
                        children,
                        files,
                    },
                );
                changed = true;
            } else if let Some(dir) = self.directories.get_mut(&path) {
                dir.files.retain_mut(|file| {
                    if !file.recent() && !refresh.contains(&file.path) {
                        return true;
                    }
                    if let Ok(current) = FileKey::read(file.path.clone()) {
                        changed |= *file != current;
                        *file = current;
                        true
                    } else {
                        changed = true;
                        false
                    }
                });
            }
            pending.extend(self.directories[&path].children.iter().cloned());
            seen.insert(path);
        }
        changed |= seen.len() != self.directories.len();
        if changed {
            self.directories.retain(|path, _| seen.contains(path));
            self.sorted = self
                .directories
                .values()
                .flat_map(|dir| dir.files.iter().cloned())
                .collect();
            self.sorted.sort_unstable_by(|a, b| {
                b.modified
                    .cmp(&a.modified)
                    .then_with(|| a.path.cmp(&b.path))
            });
        }
        self.sorted.clone()
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    pub file: FileKey,
    pub cwd: PathBuf,
    pub title: String,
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
    let reader = BufReader::new(File::open(&file.path).ok()?);
    read_metadata(file, reader)
}

pub(crate) fn metadata_prefix(file: FileKey) -> Option<Session> {
    let reader = BufReader::new(File::open(&file.path).ok()?.take(32 * 1024));
    read_metadata(file, reader)
}

fn read_metadata(file: FileKey, mut reader: impl BufRead) -> Option<Session> {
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
                name = single_line(string(&entry["name"]));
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
    message: Option<u64>,
    tools: Vec<String>,
    model: Option<Model>,
    tokens: Option<u64>,
    compaction: bool,
    model_change: bool,
}

impl Entry {
    fn link(value: &Value) -> Self {
        Self {
            id: value["id"].as_str().map(str::to_owned),
            parent: value["parentId"].as_str().map(str::to_owned),
            ..Self::default()
        }
    }

    fn from(value: &Value, offset: u64) -> Self {
        let mut entry = Self::link(value);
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
                    if !text.trim().is_empty() || (role == "user" && skill(&text).is_some()) {
                        entry.message = Some(offset);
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

fn preview_message(value: &Value) -> Message {
    let msg = &value["message"];
    let user = msg["role"] == "user";
    let text = content(msg);
    let (skill, text) = if user {
        skill(&text).map_or((None, text.as_str()), |(name, tail)| {
            (Some(single_line(name)), tail)
        })
    } else {
        (None, text.as_str())
    };
    let mut chars = text
        .trim_matches('\n')
        .chars()
        .filter(|&ch| !ch.is_control() || ch == '\n' || ch == '\t');
    let body = chars.by_ref().take(BODY_LIMIT).collect();
    Message {
        kind: if user { Kind::User } else { Kind::Assistant },
        body,
        skill,
        truncated: chars.next().is_some(),
    }
}

fn branch_order(entries: &[Entry]) -> Vec<usize> {
    if entries.last().is_none_or(|last| last.id.is_none()) {
        return (0..entries.len()).collect();
    }
    let mut indices: HashMap<_, _> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| Some((entry.id.as_deref()?, i)))
        .collect();
    let mut branch = Vec::new();
    let mut next = entries.last().and_then(|entry| entry.id.as_deref());
    while let Some(i) = next.and_then(|id| indices.remove(id)) {
        branch.push(i);
        next = entries[i].parent.as_deref();
    }
    branch.reverse();
    branch
}

#[cfg(unix)]
pub(crate) fn visit_web_messages(
    path: &Path,
    limit: usize,
    mut visit: impl FnMut(usize, u64, &Value),
) -> io::Result<()> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    let mut offset = reader.read_until(b'\n', &mut line)? as u64;
    if json(&line)["type"] != "session" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid session header",
        ));
    }
    let mut entries = Vec::new();
    let mut users = Vec::new();
    loop {
        line.clear();
        let len = reader.read_until(b'\n', &mut line)?;
        if len == 0 {
            break;
        }
        if let value @ Value::Object(_) = json(&line) {
            let mut entry = Entry::link(&value);
            if value["type"] == "message"
                || (value["type"] == "custom" && value["customType"] == "pis.image")
            {
                entry.message = Some(offset);
            }
            users.push(value["message"]["role"] == "user");
            entries.push(entry);
        }
        offset += len as u64;
    }
    let mut user = 0;
    let offsets = branch_order(&entries)
        .into_iter()
        .filter_map(|i| {
            user += usize::from(users[i]);
            entries[i].message.map(|offset| (user, offset))
        })
        .collect::<Vec<_>>();
    for &(user, offset) in &offsets[offsets.len().saturating_sub(limit)..] {
        reader.seek(SeekFrom::Start(offset))?;
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        visit(user, offset, &web_message(json(&line)));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn web_message_at(path: &Path, offset: u64) -> io::Result<Value> {
    let mut reader = BufReader::new(File::open(path)?);
    reader.seek(SeekFrom::Start(offset))?;
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line)?;
    Ok(web_message(json(&line)))
}

#[cfg(unix)]
fn web_message(mut entry: Value) -> Value {
    if entry["type"] == "custom" && entry["customType"] == "pis.image" {
        entry["data"].take()
    } else {
        entry["message"].take()
    }
}

enum PreviewItem {
    Text(u64),
    Tools(Message),
}

pub fn preview(path: &Path, cancelled: impl Fn() -> bool) -> Option<io::Result<Preview>> {
    let result = (|| -> io::Result<Option<Preview>> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        let mut offset = reader.read_until(b'\n', &mut line)? as u64;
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
            let len = reader.read_until(b'\n', &mut line)?;
            if len == 0 {
                break;
            }
            if let value @ Value::Object(_) = json(&line) {
                entries.push(Entry::from(&value, offset));
            }
            offset += len as u64;
        }
        let branch = branch_order(&entries);
        let mut out = Preview {
            messages: VecDeque::new(),
            model: None,
            tokens: None,
        };
        let mut tools = Vec::<(String, usize)>::new();
        let mut items = VecDeque::new();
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
            if let Some(offset) = entry.message {
                flush_tools(&mut items, &mut tools);
                push(&mut items, PreviewItem::Text(offset));
            }
            for name in entry.tools {
                if let Some((_, count)) = tools.iter_mut().find(|(known, _)| *known == name) {
                    *count += 1;
                } else {
                    tools.push((name, 1));
                }
            }
        }
        flush_tools(&mut items, &mut tools);
        for item in items {
            if cancelled() {
                return Ok(None);
            }
            let message = match item {
                PreviewItem::Text(offset) => {
                    reader.seek(SeekFrom::Start(offset))?;
                    line.clear();
                    reader.read_until(b'\n', &mut line)?;
                    preview_message(&json(&line))
                }
                PreviewItem::Tools(message) => message,
            };
            out.messages.push_back(message);
        }
        if out.messages.is_empty() {
            out.messages
                .push_back(Message::new(Kind::Notice, "No messages to preview.".into()));
        }
        Ok(Some(out))
    })();
    result.transpose()
}

fn push(out: &mut VecDeque<PreviewItem>, item: PreviewItem) {
    if out.len() == 16 {
        out.pop_front();
    }
    out.push_back(item);
}

fn flush_tools(out: &mut VecDeque<PreviewItem>, tools: &mut Vec<(String, usize)>) {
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
        push(
            out,
            PreviewItem::Tools(Message::new(Kind::Tools, format!("Tools  {body}"))),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::FileTimes, io::Write};

    #[test]
    fn discovery_refreshes_loaded_files_and_changed_subdirectories() {
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("project");
        fs::create_dir(&sub).unwrap();
        let old = sub.join("old.jsonl");
        fs::write(&old, "old").unwrap();
        File::open(&old)
            .unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::now() - RECENT * 2))
            .unwrap();
        let mut discovery = Discovery::default();
        let first = discovery.files(root.path(), &HashSet::new());
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].size, 3);

        fs::write(&old, "updated").unwrap();
        let refreshed = discovery.files(root.path(), &HashSet::from([old.clone()]));
        assert_eq!(refreshed[0].size, 7);

        let new = sub.join("new.jsonl");
        fs::write(&new, "new").unwrap();
        fs::remove_file(old).unwrap();
        let refreshed = discovery.files(root.path(), &HashSet::new());
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].path, new);
    }

    #[test]
    fn preview_keeps_the_last_sixteen_items_and_the_branch_footer() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, r#"{{"type":"session","cwd":"/tmp/project"}}"#).unwrap();
        writeln!(
            file,
            r#"{{"type":"model_change","id":"0","provider":"fixture","modelId":"kept"}}"#
        )
        .unwrap();
        for id in 1..=22 {
            writeln!(file, "{}", serde_json::json!({
                "type": "message", "id": id.to_string(), "parentId": (id-1).to_string(),
                "message": {"role": "assistant", "content": format!("message {id}"), "usage": {"totalTokens": id}}
            })).unwrap();
        }
        let preview = preview(file.path(), || false).unwrap().unwrap();
        assert_eq!(preview.messages.len(), 16);
        assert_eq!(preview.messages.front().unwrap().body, "message 7");
        assert_eq!(preview.messages.back().unwrap().body, "message 22");
        assert_eq!(preview.model.unwrap().name, "kept");
        assert_eq!(preview.tokens, Some(22));
    }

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
