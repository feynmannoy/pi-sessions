use super::{
    Access, Attachment, Hub, Image, Item, MAX_ATTACHMENTS, MAX_IMAGE_BASE64, Operation,
    PROMPT_BODY_LIMIT, PromptInput, Rejected, Security, Service, Tool, Usage, find_image, perform,
    push::{Device, Push},
    random_token, reject, router, script,
    tls::{self, LocalCa},
};
use crate::{
    ops::{self, Pi},
    session::{self, Discovery, FileKey, Session},
    tmux,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeSet, HashMap, HashSet, hash_map::RandomState},
    env, fs,
    hash::{BuildHasher, BuildHasherDefault, DefaultHasher},
    io,
    net::{Ipv4Addr, TcpListener, UdpSocket},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PORT: u16 = 8765;
const CODE_TTL: Duration = Duration::from_secs(5 * 60);
const DEVICE_TTL: Duration = Duration::from_secs(12 * 60 * 60);

pub(crate) struct PairingInfo {
    pub url: String,
    pub code: String,
    pub ca: Option<LocalCa>,
}

pub(crate) struct LanBridge {
    _service: Service,
    _socket: SocketPath,
    pairing: Arc<Mutex<Pairing>>,
    url: String,
    ca: Option<LocalCa>,
}

struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl LanBridge {
    pub(crate) fn start(manager: &tmux::Manager, root: &Path) -> io::Result<Self> {
        let ip = local_address()?;
        let port = option("PIS_WEB_PORT")?
            .map(|text| text.parse::<u16>().map_err(io::Error::other))
            .transpose()?;
        let listener = bind_http(ip, port)?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let url = format!("https://{host}");
        let (tls, ca) = tls::load(ip, option("PIS_WEB_CERT")?, option("PIS_WEB_KEY")?)?;
        let path = tmux::bridge_path(manager.picker())?;
        let (local, socket) = bind_private(&path)?;
        let pairing = Arc::new(Mutex::new(Pairing::default()));
        let archive = History::default();
        let hub = Arc::new(Hub {
            push: Push::new(pairing.clone(), archive.hash.clone())
                .ok()
                .map(Arc::new),
            ..Hub::default()
        });
        let state = Arc::new(Workbench {
            manager: manager.web_manager(),
            root: root.to_owned(),
            hub: hub.clone(),
            pairing: pairing.clone(),
            history: Mutex::new(archive),
            gallery: Mutex::default(),
        });
        let routes = Router::new()
            .route("/", get(|| async { Html(include_str!("lan.html")) }))
            .route(
                "/workbench.js",
                get(|| async { script(include_str!("workbench.js")) }),
            )
            .route(
                "/push-worker.js",
                get(|| async { script(include_str!("push-worker.js")) }),
            )
            .route(
                "/manifest.webmanifest",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/manifest+json")],
                        include_str!("manifest.webmanifest"),
                    )
                }),
            )
            .route(
                "/api/push",
                get(push_status)
                    .post(update_push)
                    .layer(DefaultBodyLimit::max(8192)),
            )
            .route("/avatars/user.jpg", get(user_avatar))
            .route("/avatars/pi.jpg", get(pi_avatar))
            .route("/api/pair", post(pair))
            .route("/api/workbench", get(workbench))
            .route("/api/sessions", post(create))
            .route("/api/live/{id}", post(live_action))
            .route("/api/history/{id}", get(history).post(history_action))
            .route(
                "/api/history/{id}/prompt",
                post(resume_prompt).layer(DefaultBodyLimit::max(PROMPT_BODY_LIMIT)),
            )
            .route("/api/history/{id}/images", get(history_gallery))
            .route("/api/windows/{id}/images/{session}", get(live_gallery))
            .route("/api/history/{id}/image/{tool}", get(history_image))
            .route("/api/windows/{id}/image/{session}/{tool}", get(live_image))
            .with_state(state);
        let app = router(
            hub.clone(),
            Security {
                host,
                origin: url.clone(),
                access: Access::Paired(pairing.clone()),
            },
            Some(routes),
        );
        let renewal = ca.clone().map(|ca| ca.renew(tls.clone(), ip));
        let service = Service::start(local, hub, move || async move {
            if let Some(renewal) = renewal {
                tokio::spawn(renewal);
            }
            axum_server::from_tcp_rustls(listener, tls)?
                .serve(app.into_make_service())
                .await
        })?;
        Ok(Self {
            _service: service,
            _socket: socket,
            pairing,
            url,
            ca,
        })
    }

    pub(crate) fn code(&self) -> io::Result<PairingInfo> {
        let code = self.pairing.lock().unwrap().issue()?;
        Ok(PairingInfo {
            url: self.url.clone(),
            code,
            ca: self.ca.clone(),
        })
    }
}

fn push_service(state: &Workbench) -> Result<&Push, Rejected> {
    state
        .hub
        .push
        .as_deref()
        .ok_or_else(|| reject(StatusCode::SERVICE_UNAVAILABLE, "电脑端暂时无法使用推送。"))
}

async fn push_status(
    State(state): State<Arc<Workbench>>,
    Extension(device): Extension<Device>,
) -> Result<Json<serde_json::Value>, Rejected> {
    let push = push_service(&state)?;
    Ok(Json(
        json!({"key": push.public_key, "enabled": push.recipient(&device).is_some()}),
    ))
}

async fn update_push(
    State(state): State<Arc<Workbench>>,
    Extension(device): Extension<Device>,
    Json(subscription): Json<Option<sad_web_push::SubscriptionInfo>>,
) -> Result<StatusCode, Rejected> {
    push_service(&state)?.update(device, subscription)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn user_avatar() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/jpeg")],
        include_bytes!("avatars/user.jpg").as_slice(),
    )
}

async fn pi_avatar() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/jpeg")],
        include_bytes!("avatars/pi.jpg").as_slice(),
    )
}

fn option(name: &str) -> io::Result<Option<String>> {
    env::var_os(name)
        .map(|value| {
            value
                .into_string()
                .map_err(|_| io::Error::other(format!("{name} must be UTF-8")))
        })
        .transpose()
}

fn bind_http(ip: Ipv4Addr, port: Option<u16>) -> io::Result<TcpListener> {
    if let Some(port) = port {
        return TcpListener::bind((ip, port));
    }
    for port in PORT..=PORT + 20 {
        match TcpListener::bind((ip, port)) {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => continue,
            result => return result,
        }
    }
    TcpListener::bind((ip, 0))
}

fn local_address() -> io::Result<Ipv4Addr> {
    let address = if let Some(value) = option("PIS_WEB_BIND")? {
        value.parse::<Ipv4Addr>().map_err(io::Error::other)?
    } else {
        let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        // UDP connect only selects a route; it does not send a datagram.
        route.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
        match route.local_addr()?.ip() {
            std::net::IpAddr::V4(ip) => ip,
            _ => return Err(io::Error::other("no LAN IPv4 address")),
        }
    };
    if !(address.is_private() || address.is_loopback() || address.is_link_local()) {
        return Err(io::Error::other(
            "no private LAN address; set PIS_WEB_BIND to your Wi-Fi IPv4 address",
        ));
    }
    Ok(address)
}

fn bind_private(path: &Path) -> io::Result<(UnixListener, SocketPath)> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing tmux socket directory"))?;
    if fs::symlink_metadata(parent)?.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other("the tmux socket directory is not private"));
    }
    match fs::symlink_metadata(path) {
        Ok(info) if info.file_type().is_socket() => match UnixStream::connect(path) {
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                fs::remove_file(path)?
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "pis-web is already running",
                ));
            }
        },
        Ok(_) => {
            return Err(io::Error::other(
                "the bridge path already exists and is not a socket",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    let socket = SocketPath(path.to_owned());
    listener.set_nonblocking(true)?;
    Ok((listener, socket))
}

#[derive(Default)]
pub(super) struct Pairing {
    offer: Option<(String, Instant, u8)>,
    device: Option<(String, Instant)>,
}

impl Pairing {
    fn issue(&mut self) -> io::Result<String> {
        let mut random = [0u8; 4];
        let number = loop {
            getrandom::fill(&mut random).map_err(io::Error::other)?;
            let n = u32::from_ne_bytes(random);
            if n < 4_294_000_000 {
                break n % 1_000_000;
            }
        };
        let code = format!("{number:06}");
        self.offer = Some((code.clone(), Instant::now() + CODE_TTL, 5));
        Ok(code)
    }

    fn accept(&mut self, code: &str) -> Result<String, StatusCode> {
        let (expected, expires, attempts) = self.offer.as_mut().ok_or(StatusCode::GONE)?;
        if Instant::now() >= *expires {
            self.offer = None;
            return Err(StatusCode::GONE);
        }
        if *attempts == 0 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        if expected != code {
            *attempts -= 1;
            return Err(StatusCode::UNAUTHORIZED);
        }
        let token = random_token().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        self.offer = None;
        self.device = Some((token.clone(), Instant::now() + DEVICE_TTL));
        Ok(token)
    }

    pub(super) fn authorized(&self, token: &str) -> bool {
        self.device
            .as_ref()
            .is_some_and(|(current, expires)| Instant::now() < *expires && current == token)
    }
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

async fn pair(State(state): State<Arc<Workbench>>, Json(code): Json<Code>) -> Response {
    match state.pairing.lock().unwrap().accept(&code.code) {
        Ok(token) => (
            StatusCode::NO_CONTENT,
            [(
                header::SET_COOKIE,
                format!(
                    "pis_device={token}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
                    DEVICE_TTL.as_secs()
                ),
            )],
        )
            .into_response(),
        Err(status) => (
            status,
            match status {
                StatusCode::GONE => "配对码已使用或过期，请回到电脑按 Ctrl+K 生成新的配对码。",
                StatusCode::TOO_MANY_REQUESTS => {
                    "尝试次数已用完，请回到电脑按 Ctrl+K 生成新的配对码。"
                }
                StatusCode::UNAUTHORIZED => "配对码不正确。",
                _ => "暂时无法完成配对。",
            },
        )
            .into_response(),
    }
}

struct Workbench {
    manager: tmux::Manager,
    hub: Arc<Hub>,
    root: PathBuf,
    pairing: Arc<Mutex<Pairing>>,
    history: Mutex<History>,
    gallery: Mutex<Option<Arc<Gallery>>>,
}

struct Gallery {
    key: FileKey,
    photos: Vec<StoredPhoto>,
}

struct StoredPhoto {
    id: String,
    offset: u64,
    block: usize,
    upload_key: Option<u64>,
}

// Matches in-memory thumbnails from the previous bridge with their persisted positions.
fn upload_key(data: &str) -> u64 {
    BuildHasherDefault::<DefaultHasher>::default().hash_one(data)
}

#[derive(Default)]
struct History {
    discovery: Discovery,
    known: HashMap<PathBuf, Session>,
    ids: HashMap<String, PathBuf>,
    hash: RandomState,
    scanned: Option<Instant>,
    recent: Vec<FileKey>,
}

#[derive(Serialize)]
struct Directory {
    id: String,
    path: String,
}

#[derive(Serialize)]
struct Listing {
    live: Vec<Row>,
    history: Vec<Row>,
    directories: Vec<Directory>,
}

#[derive(Serialize)]
struct Row {
    id: String,
    title: String,
    directory: String,
    directory_label: String,
    updated: u64,
    bridge: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_link: Option<String>,
    busy: bool,
}

fn timestamp(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn directory_label(path: &Path, home: Option<&Path>) -> String {
    if let Some(relative) = home.and_then(|home| path.strip_prefix(home).ok()) {
        if relative.as_os_str().is_empty() {
            return "~".into();
        }
        return Path::new("~").join(relative).display().to_string();
    }
    path.display().to_string()
}

impl Workbench {
    fn listing(&self) -> io::Result<Listing> {
        let home = env::home_dir();
        let active = self.manager.running()?;
        let running_paths = active
            .iter()
            .filter(|(path, _)| !path.as_os_str().is_empty())
            .flat_map(|(path, _)| {
                Some(path.clone())
                    .into_iter()
                    .chain(path.canonicalize().ok())
            })
            .collect::<HashSet<_>>();
        let mut live = {
            let connected = self.hub.windows.lock().unwrap();
            active
                .iter()
                .map(|(_, window)| {
                    let peer = connected.iter().find(|(_, (s, _))| s.window == window.id);
                    Row {
                        id: window.id.clone(),
                        title: peer
                            .map(|(_, (s, _))| s.title.clone())
                            .or_else(|| (!window.title.is_empty()).then(|| window.title.clone()))
                            .unwrap_or_else(|| "未命名会话".into()),
                        directory: window.cwd.display().to_string(),
                        directory_label: directory_label(&window.cwd, home.as_deref()),
                        updated: peer
                            .map_or(0, |(_, (s, _))| s.updated)
                            .max(window.entered.try_into().unwrap_or(u64::MAX)),
                        bridge: peer.map(|(id, _)| *id),
                        session_link: peer.and_then(|(_, (s, _))| s.file.as_ref()).and_then(
                            |file| self.hub.push.as_ref().map(|push| push.session_link(file)),
                        ),
                        busy: window.state == tmux::WindowState::Working
                            || peer.is_some_and(|(_, (s, _))| s.status != "idle"),
                    }
                })
                .collect::<Vec<_>>()
        };
        live.sort_by_key(|item| std::cmp::Reverse(item.updated));
        let mut history = self.history.lock().unwrap();
        if history
            .scanned
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            history.recent = history
                .discovery
                .files(&self.root, &HashSet::new())
                .into_iter()
                .take(180)
                .collect();
            history.scanned = Some(Instant::now());
            let current = history
                .recent
                .iter()
                .map(|f| f.path.clone())
                .collect::<HashSet<_>>();
            history.known.retain(|key, _| current.contains(key));
            history.ids.retain(|_, key| current.contains(key));
        }
        let mut directories = self
            .manager
            .directory()
            .ok()
            .into_iter()
            .chain(active.iter().map(|(_, w)| w.cwd.clone()))
            .filter_map(valid_directory)
            .collect::<BTreeSet<_>>();
        let mut archived = Vec::new();
        for file in history.recent.clone() {
            if running_paths.contains(&file.path)
                || (!running_paths.is_empty()
                    && file
                        .path
                        .canonicalize()
                        .is_ok_and(|path| running_paths.contains(&path)))
            {
                continue;
            }
            if history
                .known
                .get(&file.path)
                .is_none_or(|entry| entry.file != file)
            {
                let Some(session) = session::metadata(file.clone()) else {
                    continue;
                };
                history.known.insert(file.path.clone(), session);
            }
            let id = format!("{:016x}", history.hash.hash_one(&file.path));
            let s = &history.known[&file.path];
            if let Some(cwd) = valid_directory(s.cwd.clone()) {
                directories.insert(cwd);
            }
            archived.push(Row {
                id: id.clone(),
                title: s.title.clone(),
                directory: s.cwd.display().to_string(),
                directory_label: directory_label(&s.cwd, home.as_deref()),
                updated: timestamp(s.file.modified),
                bridge: None,
                session_link: None,
                busy: false,
            });
            history.ids.insert(id, file.path);
            if archived.len() == 60 {
                break;
            }
        }
        let directories = directories
            .into_iter()
            .map(|cwd| Directory {
                id: directory_id(&history.hash, &cwd),
                path: cwd.display().to_string(),
            })
            .collect();
        Ok(Listing {
            live,
            history: archived,
            directories,
        })
    }

    fn archived_session(&self, id: &str) -> Option<Session> {
        let file = self.history.lock().unwrap().ids.get(id)?.clone();
        let root = self.root.canonicalize().ok()?;
        let path = file.canonicalize().ok()?;
        if !path.starts_with(&root) {
            return None;
        }
        session::metadata(FileKey::read(path).ok()?)
    }

    fn archived(&self, id: &str) -> Option<(Session, Vec<Item>, Usage)> {
        let session = self.archived_session(id)?;
        let mut items = std::collections::VecDeque::new();
        let mut usage = Usage::default();
        let mut in_turn = false;
        session::visit_web_messages(&session.file.path, 120, |user, _, message| {
            match message["role"].as_str() {
                Some("user") => {
                    in_turn = true;
                    usage = Usage::default();
                }
                Some("assistant") if in_turn => {
                    let value = &message["usage"];
                    if let Some(total) = value["totalTokens"].as_u64().filter(|&n| n > 0) {
                        usage.total = Some(usage.total.unwrap_or(0).saturating_add(total));
                        if let Some(cache) = value["cacheRead"].as_u64().filter(|&n| n > 0) {
                            usage.cache = Some(usage.cache.unwrap_or(0).saturating_add(cache));
                        }
                    }
                }
                _ => {}
            }
            project_history(&mut items, message, user);
        })
        .ok()?;
        let mut image_count = 0;
        let mut attachments_left = 16usize;
        for item in items.iter_mut().rev() {
            item.render_markdown();
            item.attachments.truncate(attachments_left);
            attachments_left -= item.attachments.len();
            if item.image.is_some() {
                image_count += 1;
                if image_count > 4 {
                    item.image = None;
                }
            }
        }
        Some((session, items.into(), usage))
    }

    fn gallery(&self, path: &Path) -> Option<Arc<Gallery>> {
        let path = path.canonicalize().ok()?;
        if !path.starts_with(self.root.canonicalize().ok()?) {
            return None;
        }
        let key = FileKey::read(path).ok()?;
        if let Some(cached) = self
            .gallery
            .lock()
            .unwrap()
            .as_ref()
            .filter(|g| g.key == key)
        {
            return Some(cached.clone());
        }
        let photos = gallery_index(&key.path).ok()?;
        let gallery = Arc::new(Gallery { key, photos });
        *self.gallery.lock().unwrap() = Some(gallery.clone());
        Some(gallery)
    }

    fn live_file(&self, id: u64, session: &str) -> Option<PathBuf> {
        let windows = self.hub.windows.lock().unwrap();
        let (snapshot, _) = windows.get(&id)?;
        (snapshot.session == session)
            .then(|| snapshot.file.clone())
            .flatten()
    }
}

fn gallery_index(path: &Path) -> io::Result<Vec<StoredPhoto>> {
    let mut photos = Vec::new();
    let mut calls = HashMap::new();
    session::visit_web_messages(path, usize::MAX, |user, offset, message| {
        if message["role"] == "user" {
            for (index, (block, image)) in image_blocks(message).take(MAX_ATTACHMENTS).enumerate() {
                photos.push((
                    (offset, block),
                    StoredPhoto {
                        id: format!("upload-{user}-{index}"),
                        offset,
                        block,
                        upload_key: image["data"].as_str().map(upload_key),
                    },
                ));
            }
        } else if message["role"] == "assistant" {
            for (index, block) in message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                if block["type"] == "toolCall"
                    && matches!(block["name"].as_str(), Some("read" | "attach_image"))
                    && let Some(id) = block["id"].as_str()
                {
                    calls.insert(id.to_owned(), (offset, index));
                }
            }
        } else if (message["role"] == "pisImage"
            || (message["role"] == "toolResult" && message["toolName"] == "read"))
            && let Some(id) = message["toolCallId"].as_str()
            && let Some((block, _)) = image_blocks(message).next()
        {
            let order = calls.remove(id).unwrap_or((offset, block));
            photos.push((
                order,
                StoredPhoto {
                    id: id.into(),
                    offset,
                    block,
                    upload_key: None,
                },
            ));
        }
    })?;
    photos.sort_by_key(|(order, _)| *order);
    Ok(photos.into_iter().map(|(_, photo)| photo).collect())
}

fn image_blocks(message: &serde_json::Value) -> impl Iterator<Item = (usize, &serde_json::Value)> {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, block)| {
            block["type"] == "image"
                && block["mimeType"].as_str().is_some_and(Image::supports_mime)
                && block["data"]
                    .as_str()
                    .is_some_and(|data| !data.is_empty() && data.len() <= MAX_IMAGE_BASE64)
        })
}

fn clip(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let mut result: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

fn display_args(name: &str, args: &serde_json::Value) -> String {
    let mut fields = serde_json::Map::new();
    for key in ["path", "command", "query", "url", "pattern"] {
        if let Some(value) = args[key].as_str() {
            fields.insert(key.into(), json!(clip(value, 360)));
        }
    }
    if name == "write"
        && let Some(content) = args["content"].as_str()
    {
        fields.insert("content".into(), json!(clip(content, 700)));
    }
    if name == "edit" {
        let edits = args["edits"]
            .as_array()
            .map_or_else(|| std::slice::from_ref(args), Vec::as_slice);
        let edits: Vec<_> = edits
            .iter()
            .take(3)
            .map(|edit| {
                json!({
                    "oldText": edit["oldText"].as_str().map(|text| clip(text, 230)),
                    "newText": edit["newText"].as_str().map(|text| clip(text, 230)),
                })
            })
            .collect();
        fields.insert("edits".into(), json!(edits));
    }
    serde_json::Value::Object(fields).to_string()
}

fn project_history(
    items: &mut std::collections::VecDeque<Item>,
    message: &serde_json::Value,
    index: usize,
) {
    let role = message["role"].as_str().unwrap_or_default();
    let mut push = |item| {
        items.push_back(item);
        if items.len() > 40 {
            items.pop_front();
        }
    };
    if matches!(role, "user" | "assistant") {
        if role == "assistant" {
            let text = visible_text(&message["content"], 4000, Some(true));
            if !text.is_empty() {
                push(Item {
                    kind: "progress".into(),
                    text,
                    tool: None,
                    html: String::new(),
                    image: None,
                    attachments: Vec::new(),
                });
            }
        }
        let text = visible_text(
            &message["content"],
            4000,
            (role == "assistant").then_some(false),
        );
        let attachments: Vec<_> = if role == "user" {
            message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "image")
                .filter_map(|block| serde_json::from_value::<Image>(block.clone()).ok())
                .filter(Image::supported)
                .take(MAX_ATTACHMENTS)
                .enumerate()
                .map(|(n, image)| Attachment {
                    id: format!("upload-{index}-{n}"),
                    image,
                })
                .collect()
        } else {
            Vec::new()
        };
        if !text.is_empty() || !attachments.is_empty() {
            push(Item {
                kind: role.into(),
                text,
                tool: None,
                html: String::new(),
                image: None,
                attachments,
            });
        }
        if role == "assistant" {
            for block in message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "toolCall")
            {
                let Some(id) = block["id"].as_str() else {
                    continue;
                };
                let name = block["name"].as_str().unwrap_or("tool");
                push(Item {
                    kind: "tool".into(),
                    text: String::new(),
                    html: String::new(),
                    image: None,
                    attachments: Vec::new(),
                    tool: Some(Tool {
                        id: id.into(),
                        name: clip(name, 80),
                        args: display_args(name, &block["arguments"]),
                        progress: String::new(),
                        state: "unfinished".into(),
                    }),
                });
            }
        }
    } else if matches!(role, "toolResult" | "pisImage")
        && let Some(id) = message["toolCallId"].as_str()
    {
        if let Some(item) = items
            .iter_mut()
            .rev()
            .find(|item| item.tool.as_ref().is_some_and(|tool| tool.id == id))
            && let Some(tool) = &mut item.tool
        {
            if (role == "toolResult" && tool.name == "read")
                || (role == "pisImage" && tool.name == "attach_image")
            {
                item.image = image_blocks(message)
                    .filter_map(|(_, block)| serde_json::from_value::<Image>(block.clone()).ok())
                    .next();
            }
            if role == "pisImage" {
                return;
            }
            item.text = visible_text(&message["content"], 3000, None);
            tool.state = if message["isError"] == true {
                "failed"
            } else {
                "done"
            }
            .into();
        }
    }
}

fn visible_text(content: &serde_json::Value, max: usize, commentary: Option<bool>) -> String {
    if let Some(text) = content.as_str() {
        return if commentary == Some(true) {
            String::new()
        } else {
            clip(text, max)
        };
    }
    let mut text = String::new();
    for block in content.as_array().into_iter().flatten().filter(|b| {
        b["type"] == "text" && commentary.is_none_or(|flag| (b["phase"] == "commentary") == flag)
    }) {
        if let Some(part) = block["text"].as_str().filter(|s| !s.is_empty()) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&clip(part, max));
            if text.len() > max * 4 {
                break;
            }
        }
    }
    clip(&text, max)
}

fn valid_directory(cwd: PathBuf) -> Option<PathBuf> {
    if !cwd.is_absolute() {
        return None;
    }
    let path = cwd.canonicalize().ok()?;
    (path.is_dir() && path.to_str().is_some()).then_some(path)
}

fn directory_id(hash: &RandomState, path: &Path) -> String {
    format!("{:016x}", hash.hash_one(path))
}

async fn workbench(State(state): State<Arc<Workbench>>) -> Result<Json<Listing>, Rejected> {
    blocking(move || state.listing().map_err(io_rejected))
        .await
        .map(Json)
}

async fn history(
    State(state): State<Arc<Workbench>>,
    RoutePath(id): RoutePath<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let (session, items, usage) = tokio::task::spawn_blocking(move || state.archived(&id))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(
        json!({"title":session.title,"directory":session.cwd,"items":items,"usage":usage}),
    ))
}

async fn live_gallery(
    State(state): State<Arc<Workbench>>,
    RoutePath((id, session)): RoutePath<(u64, String)>,
) -> Result<Json<Vec<String>>, StatusCode> {
    let path = state.live_file(id, &session).ok_or(StatusCode::NOT_FOUND)?;
    let legacy = {
        let windows = state.hub.windows.lock().unwrap();
        let (snapshot, _) = windows
            .get(&id)
            .filter(|(s, _)| s.session == session)
            .ok_or(StatusCode::NOT_FOUND)?;
        snapshot
            .items
            .iter()
            .flat_map(|item| &item.attachments)
            .filter(|entry| entry.id.split('-').count() == 6)
            .map(|entry| (entry.id.clone(), entry.image.data.clone()))
            .collect::<Vec<_>>()
    };
    gallery_ids(state, move |_| Some(path), legacy).await
}

async fn history_gallery(
    State(state): State<Arc<Workbench>>,
    RoutePath(id): RoutePath<String>,
) -> Result<Json<Vec<String>>, StatusCode> {
    gallery_ids(
        state,
        move |state| Some(state.archived_session(&id)?.file.path),
        Vec::new(),
    )
    .await
}

async fn gallery_ids(
    state: Arc<Workbench>,
    path: impl FnOnce(&Workbench) -> Option<PathBuf> + Send + 'static,
    legacy: Vec<(String, Arc<str>)>,
) -> Result<Json<Vec<String>>, StatusCode> {
    tokio::task::spawn_blocking(move || {
        let gallery = state
            .gallery(&path(&state).ok_or(StatusCode::NOT_FOUND)?)
            .ok_or(StatusCode::NOT_FOUND)?;
        Ok(Json(gallery_ids_for(&gallery.photos, legacy)))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

fn gallery_ids_for(photos: &[StoredPhoto], legacy: Vec<(String, Arc<str>)>) -> Vec<String> {
    let mut ids = photos
        .iter()
        .map(|photo| photo.id.clone())
        .collect::<Vec<_>>();
    let mut before = photos.len();
    for (id, data) in legacy.into_iter().rev() {
        let key = Some(upload_key(&data));
        if let Some(index) = photos[..before]
            .iter()
            .rposition(|photo| photo.upload_key == key)
        {
            before = index;
            ids[index] = id;
        }
    }
    ids
}

async fn live_image(
    State(state): State<Arc<Workbench>>,
    RoutePath((id, session, photo)): RoutePath<(u64, String, String)>,
) -> Result<Response, StatusCode> {
    let image = state
        .hub
        .windows
        .lock()
        .unwrap()
        .get(&id)
        .filter(|(snapshot, _)| snapshot.session == session)
        .and_then(|(snapshot, _)| find_image(&snapshot.items, &photo))
        .cloned();
    if let Some(image) = image {
        return image_response(image);
    }
    let path = state.live_file(id, &session).ok_or(StatusCode::NOT_FOUND)?;
    tokio::task::spawn_blocking(move || stored_image(&state, &path, &photo))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

async fn history_image(
    State(state): State<Arc<Workbench>>,
    RoutePath((id, photo)): RoutePath<(String, String)>,
) -> Result<Response, StatusCode> {
    tokio::task::spawn_blocking(move || {
        let path = state
            .archived_session(&id)
            .ok_or(StatusCode::NOT_FOUND)?
            .file
            .path;
        stored_image(&state, &path, &photo)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

fn stored_image(state: &Workbench, path: &Path, id: &str) -> Result<Response, StatusCode> {
    let gallery = state.gallery(path).ok_or(StatusCode::NOT_FOUND)?;
    let photo = gallery
        .photos
        .iter()
        .find(|photo| photo.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    let mut message = session::web_message_at(&gallery.key.path, photo.offset)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let image = serde_json::from_value::<Image>(message["content"][photo.block].take())
        .map_err(|_| StatusCode::NOT_FOUND)?;
    image_response(image)
}

fn image_response(image: Image) -> Result<Response, StatusCode> {
    let bytes = image.decoded().ok_or(StatusCode::NOT_FOUND)?;
    Ok(([(header::CONTENT_TYPE, image.mime_type)], bytes).into_response())
}

fn io_rejected(error: io::Error) -> Rejected {
    let status = match error.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        io::ErrorKind::WouldBlock | io::ErrorKind::InvalidData => StatusCode::CONFLICT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    reject(status, error.to_string())
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, Rejected> + Send + 'static,
) -> Result<T, Rejected> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|_| reject(StatusCode::INTERNAL_SERVER_ERROR, "操作失败。"))?
}

fn missing() -> Rejected {
    reject(StatusCode::NOT_FOUND, "会话已不存在，请刷新列表。")
}

fn name(input: String) -> Result<String, Rejected> {
    let value = input.trim();
    if value.is_empty() || value.chars().count() > 80 || value.chars().any(char::is_control) {
        return Err(reject(
            StatusCode::BAD_REQUEST,
            "请填写 1–80 个字符的会话名。",
        ));
    }
    Ok(value.into())
}

#[derive(Deserialize)]
struct Create {
    directory: Option<String>,
    path: Option<String>,
}

fn typed_directory(input: &str, home: Option<&Path>) -> Result<PathBuf, Rejected> {
    let input = input.trim();
    if input.chars().any(char::is_control) {
        return Err(reject(StatusCode::BAD_REQUEST, "目录路径含有无效字符。"));
    }
    let path = Path::new(input);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(relative) = path.strip_prefix("~") {
        home.map(|home| home.join(relative))
            .ok_or_else(|| reject(StatusCode::BAD_REQUEST, "无法找到电脑上的主目录。"))?
    } else {
        return Err(reject(
            StatusCode::BAD_REQUEST,
            "请输入绝对路径，或以 ~/ 开头的目录路径。",
        ));
    };
    path.canonicalize()
        .ok()
        .filter(|cwd| cwd.is_dir())
        .ok_or_else(|| reject(StatusCode::CONFLICT, "工作目录不存在或不可访问。"))
}

async fn create(
    State(state): State<Arc<Workbench>>,
    Json(input): Json<Create>,
) -> Result<Json<serde_json::Value>, Rejected> {
    let id = blocking(move || {
        let cwd = match (input.directory, input.path) {
            (Some(id), None) => state
                .listing()
                .map_err(io_rejected)?
                .directories
                .into_iter()
                .find(|entry| entry.id == id)
                .map(|entry| PathBuf::from(entry.path))
                .ok_or_else(|| reject(StatusCode::BAD_REQUEST, "请选择电脑提供的工作目录。"))?,
            (None, Some(path)) => typed_directory(&path, env::home_dir().as_deref())?,
            _ => return Err(reject(StatusCode::BAD_REQUEST, "请选择或填写工作目录。")),
        };
        if !cwd.is_dir() {
            return Err(reject(StatusCode::CONFLICT, "工作目录已不可用。"));
        }
        state
            .manager
            .open(&state.root, None, Some(&cwd), false, |_| Ok(false))
            .map_err(io_rejected)
    })
    .await?;
    Ok(Json(json!({"id":id})))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum LiveAction {
    Rename { name: String },
    Close { interrupt: bool },
    Model { provider: String, id: String },
}

async fn live_action(
    State(state): State<Arc<Workbench>>,
    RoutePath(id): RoutePath<String>,
    Json(action): Json<LiveAction>,
) -> Result<StatusCode, Rejected> {
    match action {
        LiveAction::Rename { name: input } => {
            let name = name(input)?;
            let peer = state
                .hub
                .windows
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(_, (s, _))| s.window == id)
                .map(|(bridge, (s, _))| (*bridge, s.session.clone()));
            let (bridge, session) =
                peer.ok_or_else(|| reject(StatusCode::CONFLICT, "窗口尚未接入，无法改名。"))?;
            perform(&state.hub, bridge, session, Operation::Rename { name }).await?;
        }
        LiveAction::Model {
            provider,
            id: model,
        } => {
            let valid = |value: &str| {
                !value.trim().is_empty()
                    && value.len() <= 200
                    && !value.chars().any(char::is_control)
            };
            if !valid(&provider) || !valid(&model) {
                return Err(reject(StatusCode::BAD_REQUEST, "模型信息无效。"));
            }
            let peer = state
                .hub
                .windows
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(_, (s, _))| s.window == id)
                .map(|(bridge, (s, _))| (*bridge, s.session.clone()));
            let (bridge, session) =
                peer.ok_or_else(|| reject(StatusCode::CONFLICT, "窗口尚未接入，无法切换模型。"))?;
            perform(
                &state.hub,
                bridge,
                session,
                Operation::SetModel {
                    provider,
                    id: model,
                },
            )
            .await?;
        }
        LiveAction::Close { interrupt } => {
            blocking(move || {
                let _lock = state.manager.file_action_lock().map_err(io_rejected)?;
                let (_, window) = state
                    .manager
                    .running()
                    .map_err(io_rejected)?
                    .into_iter()
                    .find(|(_, w)| w.id == id)
                    .ok_or_else(missing)?;
                let connected = state.hub.windows.lock().unwrap();
                let busy = window.state == tmux::WindowState::Working
                    || connected
                        .values()
                        .any(|(s, _)| s.window == id && s.status != "idle");
                if busy && !interrupt {
                    return Err(reject(
                        StatusCode::CONFLICT,
                        "Pi 正在处理消息，请确认中断本轮。",
                    ));
                }
                drop(connected);
                state.manager.close(&window.id).map_err(io_rejected)?;
                state.history.lock().unwrap().scanned = None;
                Ok(())
            })
            .await?
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum HistoryAction {
    Rename { name: String },
    Delete,
}

async fn history_action(
    State(state): State<Arc<Workbench>>,
    RoutePath(id): RoutePath<String>,
    Json(action): Json<HistoryAction>,
) -> Result<StatusCode, Rejected> {
    blocking(move || {
        let session = state.archived_session(&id).ok_or_else(missing)?;
        state
            .manager
            .with_history(std::slice::from_ref(&session), || match action {
                HistoryAction::Rename { name: input } => {
                    let name = name(input)
                        .map_err(|(_, msg)| io::Error::new(io::ErrorKind::InvalidData, msg))?;
                    Pi {
                        session_dir: Some(state.root.clone()),
                    }
                    .rename_result(&session, &name)
                }
                HistoryAction::Delete => ops::trash_session(&session),
            })
            .map_err(io_rejected)?;
        state.history.lock().unwrap().scanned = None;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn resume_prompt(
    State(state): State<Arc<Workbench>>,
    RoutePath(id): RoutePath<String>,
    Extension(device): Extension<Device>,
    Json(input): Json<PromptInput>,
) -> Result<Json<serde_json::Value>, Rejected> {
    let input = input.validate()?;
    let workbench = state.clone();
    let (id, path) = blocking(move || {
        let session = workbench.archived_session(&id).ok_or_else(missing)?;
        let window = workbench
            .manager
            .open(&workbench.root, Some(&session), None, true, |_| Ok(false))
            .map_err(io_rejected)?;
        Ok((window, session.file.path))
    })
    .await?;
    let (bridge, session) = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let peer = state
                .hub
                .windows
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(_, (s, _))| {
                    s.window == id
                        && s.file.as_ref().is_some_and(|file| {
                            file == &path || file.canonicalize().as_ref().ok() == Some(&path)
                        })
                })
                .map(|(bridge, (s, _))| (*bridge, s.session.clone()));
            if let Some(peer) = peer {
                break peer;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| {
        reject(
            StatusCode::GATEWAY_TIMEOUT,
            "已尝试恢复会话，但 Pi 未接入，消息未提交。请在运行中列表检查窗口。",
        )
    })?;
    let notify = state
        .hub
        .push
        .as_ref()
        .and_then(|push| push.recipient(&device));
    let queued = perform(
        &state.hub,
        bridge,
        session,
        input.operation(Some(path), notify),
    )
    .await?;
    Ok(Json(json!({"id":id,"bridge":bridge,"queued":queued})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_registration_is_owned_by_current_pairing_and_can_be_revoked() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let pairing = Arc::new(Mutex::new(Pairing::default()));
        let pair_device = || {
            let mut pairing = pairing.lock().unwrap();
            let code = pairing.issue().unwrap();
            Device(pairing.accept(&code).unwrap())
        };
        let first = pair_device();
        let push = Push::new(pairing.clone(), RandomState::new()).unwrap();
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let subscription = sad_web_push::SubscriptionInfo::new(
            "https://web.push.apple.com/fixture".to_owned(),
            URL_SAFE_NO_PAD.encode(key.public_key_raw()),
            URL_SAFE_NO_PAD.encode([7; 16]),
        );
        push.update(first.clone(), Some(subscription.clone()))
            .unwrap();
        assert!(push.recipient(&first).is_some());
        let second = pair_device();
        assert!(push.recipient(&first).is_none());
        assert!(push.recipient(&second).is_none());
        assert_eq!(
            push.update(first, None).unwrap_err().0,
            StatusCode::UNAUTHORIZED
        );
        push.update(second.clone(), Some(subscription)).unwrap();
        assert!(push.recipient(&second).is_some());
        push.update(second.clone(), None).unwrap();
        assert!(push.recipient(&second).is_none());
    }

    #[test]
    fn historical_image_prompt_hides_attachment_notes_but_keeps_the_message() {
        let note = "[Image: original 1206x2622, displayed at 920x2000. Multiply coordinates by 1.31 to map to original image.]";
        let path = "/private/var/folders/vm/example/T/kitty-dropped-files-23B9-9FA1/验收 截屏.jpg";
        let body = format!("请看**这张图**\n{note}\n{path}\n并保留 /repo/原图.jpg");
        let prompt = json!({"role":"user","content":[
            {"type":"text","text":body},
            {"type":"image","mimeType":"image/jpeg","data":"/9j/"}
        ]});
        let mut items = Default::default();
        project_history(&mut items, &prompt, 1);
        let mut item = items.pop_front().unwrap();
        item.render_markdown();
        assert_eq!(item.text, "请看**这张图**\n并保留 /repo/原图.jpg");
        assert!(item.html.contains("<strong>这张图</strong>"));
        assert_eq!(item.attachments.len(), 1);
        assert_eq!(prompt["content"][0]["text"], body);

        item.text = note.into();
        item.attachments.clear();
        item.render_markdown();
        assert_eq!(item.text, note);
    }

    #[test]
    fn gallery_includes_old_branch_images_and_preserves_display_order() {
        let image = json!({"type":"image","mimeType":"image/jpeg","data":"/9j/"});
        let mut lines = vec![json!({"type":"session"})];
        let mut add = |id: String, parent: Option<String>, message: serde_json::Value| {
            lines.push(json!({"type":"message","id":id,"parentId":parent,"message":message}));
        };
        let mut parent = None;
        for i in 0..130 {
            let id = format!("u{i}");
            let content = if i == 0 {
                json!([image.clone()])
            } else {
                json!("继续")
            };
            add(id.clone(), parent, json!({"role":"user","content":content}));
            parent = Some(id);
        }
        add(
            "detached".into(),
            Some("u0".into()),
            json!({"role":"user","content":[image.clone()]}),
        );
        add(
            "call".into(),
            parent,
            json!({"role":"assistant","content":[
                {"type":"toolCall","name":"read","id":"first"},
                {"type":"toolCall","name":"read","id":"second"},
            ]}),
        );
        add(
            "r2".into(),
            Some("call".into()),
            json!({"role":"toolResult","toolName":"read","toolCallId":"second","content":[image.clone()]}),
        );
        add(
            "r1".into(),
            Some("r2".into()),
            json!({"role":"toolResult","toolName":"read","toolCallId":"first","content":[image.clone()]}),
        );
        add(
            "last".into(),
            Some("r1".into()),
            json!({"role":"user","content":[image.clone()]}),
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gallery.jsonl");
        fs::write(
            &path,
            lines
                .iter()
                .map(|entry| format!("{entry}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let mut recent = Vec::new();
        session::visit_web_messages(&path, 120, |user, _, _| recent.push(user)).unwrap();
        assert!(!recent.contains(&1));
        let gallery = gallery_index(&path).unwrap();
        assert_eq!(
            gallery
                .iter()
                .map(|photo| photo.id.as_str())
                .collect::<Vec<_>>(),
            ["upload-1-0", "first", "second", "upload-131-0"]
        );
        assert_eq!(
            gallery_ids_for(&gallery, vec![("old-live-id".into(), Arc::from("/9j/"))]),
            ["upload-1-0", "first", "second", "old-live-id"]
        );
        let old = &gallery[0];
        let stored = session::web_message_at(&path, old.offset).unwrap();
        assert_eq!(stored["content"][old.block], image);
    }

    #[test]
    fn directory_label_only_abbreviates_paths_inside_home() {
        let home = Some(Path::new("/Users/demo"));
        assert_eq!(directory_label(Path::new("/Users/demo"), home), "~");
        assert_eq!(
            directory_label(Path::new("/Users/demo/dev/pi-web"), home),
            "~/dev/pi-web"
        );
        assert_eq!(
            directory_label(Path::new("/Users/demo-other/project"), home),
            "/Users/demo-other/project"
        );
        assert_eq!(
            directory_label(Path::new("/Users/demo/project"), None),
            "/Users/demo/project"
        );
    }

    #[test]
    fn typed_work_directory_must_be_an_existing_absolute_or_home_path() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("带空格 的项目");
        std::fs::create_dir(&project).unwrap();
        let file = home.path().join("file");
        std::fs::write(&file, "").unwrap();
        let real = project.canonicalize().unwrap();
        let home = Some(home.path());
        assert_eq!(
            typed_directory(project.to_str().unwrap(), home),
            Ok(real.clone())
        );
        assert_eq!(typed_directory("~/带空格 的项目/", home), Ok(real));
        for invalid in ["", "relative/path", "~other/project", "~/bad\0name"] {
            assert_eq!(
                typed_directory(invalid, home).unwrap_err().0,
                StatusCode::BAD_REQUEST
            );
        }
        for invalid in ["~/missing", file.to_str().unwrap()] {
            assert_eq!(
                typed_directory(invalid, home).unwrap_err().0,
                StatusCode::CONFLICT
            );
        }
    }

    #[test]
    fn explicit_port_never_falls_back_when_occupied() {
        let listener = bind_http(Ipv4Addr::LOCALHOST, Some(0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(
            bind_http(Ipv4Addr::LOCALHOST, Some(port))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AddrInUse
        );
    }

    #[test]
    fn code_is_one_use_and_wrong_attempts_lock_it() {
        let mut pairing = Pairing::default();
        let code = pairing.issue().unwrap();
        assert_eq!(code.len(), 6);
        for _ in 0..5 {
            assert_eq!(
                pairing.accept("wrong").unwrap_err(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            pairing.accept(&code).unwrap_err(),
            StatusCode::TOO_MANY_REQUESTS
        );
        let code = pairing.issue().unwrap();
        let token = pairing.accept(&code).unwrap();
        assert!(pairing.authorized(&token));
        assert_eq!(pairing.accept(&code).unwrap_err(), StatusCode::GONE);
        let code = pairing.issue().unwrap();
        let new_token = pairing.accept(&code).unwrap();
        assert!(!pairing.authorized(&token));
        assert!(pairing.authorized(&new_token));
    }
}
