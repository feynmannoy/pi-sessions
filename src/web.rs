//! Shared transport for the loopback harness and the opt-in LAN workbench.
mod lan;
mod markdown;
mod push;
mod tls;
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{HeaderName, Request, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
pub(crate) use lan::{LanBridge, PairingInfo};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    future::Future,
    io,
    net::{Ipv4Addr, TcpListener},
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot},
};

pub(crate) struct Bridge {
    _directory: tempfile::TempDir,
    socket: PathBuf,
    _service: Service,
}

impl Bridge {
    pub(crate) fn start(port: u16) -> io::Result<Self> {
        let http = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        http.set_nonblocking(true)?;
        let host = http.local_addr()?.to_string();
        let directory = tempfile::Builder::new().prefix("pis-web-").tempdir()?;
        let socket = directory.path().join("pi.sock");
        let local = UnixListener::bind(&socket)?;
        local.set_nonblocking(true)?;
        let token = random_token()?;
        let origin = format!("http://{host}");
        let url = format!("{origin}/#{token}");
        std::fs::write(directory.path().join("url"), &url)?;
        let security = Security {
            host,
            origin,
            access: Access::Local(token),
        };
        let hub = Arc::new(Hub::default());
        let app = router(hub.clone(), security, None);
        let service = Service::start(local, hub, move || async move {
            axum::serve(tokio::net::TcpListener::from_std(http)?, app).await
        })?;
        eprintln!("pis web (local only): {url}");
        Ok(Self {
            _directory: directory,
            socket,
            _service: service,
        })
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }
}

fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Clone)]
enum Access {
    Local(String),
    Paired(Arc<Mutex<lan::Pairing>>),
}

#[derive(Clone)]
struct Security {
    host: String,
    origin: String,
    access: Access,
}

type BrowserRequest = Request<axum::body::Body>;

async fn guard(State(security): State<Security>, mut req: BrowserRequest, next: Next) -> Response {
    let headers = req.headers();
    let value = |key: HeaderName| headers.get(key).and_then(|v| v.to_str().ok());
    if value(header::HOST) != Some(&security.host) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.uri().path().starts_with("/api/") {
        if req.method() != axum::http::Method::GET
            && value(header::ORIGIN) != Some(&security.origin)
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        let authorized = match &security.access {
            Access::Local(token) => {
                value(header::AUTHORIZATION).and_then(|v| v.strip_prefix("Bearer ")) == Some(token)
            }
            Access::Paired(pairing) => {
                req.uri().path() == "/api/pair"
                    || value(header::COOKIE)
                        .and_then(|line| {
                            line.split(';')
                                .find_map(|cookie| cookie.trim().strip_prefix("pis_device="))
                        })
                        .filter(|token| pairing.lock().unwrap().authorized(token))
                        .map(str::to_owned)
                        .is_some_and(|token| {
                            req.extensions_mut().insert(push::Device(token));
                            true
                        })
            }
        };
        if !authorized {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    let mut response = next.run(req).await;
    response.headers_mut().extend([
        (header::CACHE_CONTROL, "no-store".parse().unwrap()),
        (header::REFERRER_POLICY, "no-referrer".parse().unwrap()),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; connect-src 'self'; worker-src 'self'; manifest-src 'self'; img-src 'self' blob:; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'".parse().unwrap()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap()),
    ]);
    response
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    kind: String,
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<Tool>,
    #[serde(default, skip_deserializing, skip_serializing_if = "String::is_empty")]
    html: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<Image>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Attachment>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Attachment {
    id: String,
    #[serde(flatten)]
    image: Image,
}

impl Item {
    fn render_markdown(&mut self) {
        if self.kind == "user" && !self.attachments.is_empty() {
            // Clean only the web projection, not the prompt or the stored session.
            self.text = self
                .text
                .split('\n')
                .filter(|line| !is_attachment_note(line.trim()))
                .collect::<Vec<_>>()
                .join("\n");
        }
        if matches!(self.kind.as_str(), "assistant" | "user" | "progress") {
            self.html = markdown::render(&self.text);
        }
    }
}

fn is_attachment_note(line: &str) -> bool {
    if line.starts_with("[Image: original ")
        && line.contains(", displayed at ")
        && line.contains(". Multiply coordinates by ")
        && line.ends_with(" to map to original image.]")
    {
        return true;
    }
    let path = line.strip_prefix("/private").unwrap_or(line);
    let Some(path) = path.strip_prefix("/var/folders/") else {
        return false;
    };
    let mut parts = path.split('/');
    let (Some(pool), Some(cache), Some("T"), Some(dir), Some(file), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    !pool.is_empty()
        && !cache.is_empty()
        && dir.strip_prefix("kitty-dropped-files-").is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && file.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "heic"
                    | "heif"
                    | "avif"
                    | "bmp"
                    | "tiff"
                    | "tif"
            )
        })
}

fn find_image<'a>(items: &'a [Item], id: &str) -> Option<&'a Image> {
    items.iter().rev().find_map(|item| {
        item.attachments
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| &entry.image)
            .or_else(|| {
                item.tool
                    .as_ref()
                    .filter(|tool| tool.id == id && tool.shows_image())
                    .and(item.image.as_ref())
            })
    })
}

const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_BASE64: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4;
const MAX_ATTACHMENTS: usize = 4;
const PROMPT_BODY_LIMIT: usize = MAX_ATTACHMENTS * MAX_IMAGE_BASE64 + 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
struct Image {
    #[serde(rename = "mimeType")]
    mime_type: String,
    #[serde(default, skip_serializing)]
    data: Arc<str>,
}

impl Image {
    fn supports_mime(mime: &str) -> bool {
        matches!(
            mime,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        )
    }

    fn supported(&self) -> bool {
        Self::supports_mime(&self.mime_type)
            && !self.data.is_empty()
            && self.data.len() <= MAX_IMAGE_BASE64
    }

    fn decoded(&self) -> Option<Vec<u8>> {
        if !self.supported() {
            return None;
        }
        let bytes = STANDARD.decode(self.data.as_bytes()).ok()?;
        let valid = match self.mime_type.as_str() {
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
            "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            _ => false,
        };
        (valid && bytes.len() <= MAX_IMAGE_BYTES).then_some(bytes)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Tool {
    id: String,
    name: String,
    args: String,
    progress: String,
    state: String,
}

impl Tool {
    fn shows_image(&self) -> bool {
        matches!(self.name.as_str(), "read" | "attach_image")
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ModelChoice {
    provider: String,
    id: String,
    #[serde(default)]
    name: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Choice {
    id: String,
    round: u64,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    options: Vec<ChoiceOption>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ChoiceOption {
    id: String,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChoiceReceipt {
    choice: Choice,
    outcome: ChoiceOutcome,
    turn_offset: usize,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum ChoiceOutcome {
    Selected { option_id: String },
    Cancelled,
    Expired,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    session: String,
    #[serde(default, skip_serializing)]
    window: String,
    #[serde(default, skip_serializing)]
    updated: u64,
    #[serde(default, skip_serializing)]
    file: Option<PathBuf>,
    title: String,
    directory: String,
    items: Vec<Item>,
    status: String,
    partial: String,
    #[serde(default, skip_deserializing, skip_serializing_if = "String::is_empty")]
    partial_html: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    partial_progress: String,
    #[serde(default, skip_deserializing, skip_serializing_if = "String::is_empty")]
    partial_progress_html: String,
    #[serde(default)]
    round: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking_seconds: Option<u64>,
    #[serde(default)]
    usage: Usage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<ModelChoice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    models: Vec<ModelChoice>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    thinking_level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(default)]
    accepts_images: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    choice: Option<Choice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    choice_receipt: Option<ChoiceReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_abort: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stopping: Option<bool>,
}

#[derive(Default)]
struct Hub {
    windows: Mutex<BTreeMap<u64, (Snapshot, mpsc::Sender<Command>)>>,
    sequence: AtomicU64,
    push: Option<Arc<push::Push>>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Operation {
    Prompt {
        text: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        images: Vec<Upload>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file: Option<PathBuf>,
        #[serde(skip_serializing_if = "Option::is_none")]
        notify: Option<String>,
    },
    Rename {
        name: String,
    },
    Abort {
        round: u64,
    },
    #[serde(rename_all = "camelCase")]
    Choice {
        round: u64,
        choice_id: String,
        option_id: String,
    },
    SetModel {
        provider: String,
        id: String,
    },
}

struct Command {
    session: String,
    operation: Operation,
    result: oneshot::Sender<Result<bool, String>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum FromPi {
    State {
        snapshot: Snapshot,
    },
    Completed {
        session: String,
        round: u64,
        notify: String,
    },
    Ack {
        request: u64,
        error: Option<String>,
        #[serde(default)]
        queued: bool,
    },
}

fn router(hub: Arc<Hub>, security: Security, lan: Option<Router>) -> Router {
    let app = Router::new()
        .route("/api/windows/{window}", get(window))
        .route(
            "/api/windows/{window}/prompt",
            post(prompt).layer(DefaultBodyLimit::max(PROMPT_BODY_LIMIT)),
        )
        .route("/api/windows/{window}/abort", post(abort))
        .route("/api/windows", get(windows));
    let app = if lan.is_some() {
        app.route(
            "/api/windows/{window}/choice",
            post(choose).layer(DefaultBodyLimit::max(2048)),
        )
    } else {
        app
    }
    .with_state(hub);
    let app = app.merge(lan.unwrap_or_else(|| {
        Router::new()
            .route("/", get(|| async { Html(include_str!("web/index.html")) }))
            .route(
                "/app.js",
                get(|| async { script(include_str!("web/app.js")) }),
            )
    }));
    app.layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn_with_state(security, guard))
}

fn script(text: &'static str) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        text,
    )
}

struct Service {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Service {
    fn start<F, Fut>(local: UnixListener, hub: Arc<Hub>, http: F) -> io::Result<Self>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = io::Result<()>>,
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (stop, stopped) = oneshot::channel();
        let thread = std::thread::Builder::new().name("pis-web".into()).spawn(move || {
            let _ = runtime.block_on(async move {
                let local = tokio::net::UnixListener::from_std(local)?;
                tokio::select! { result = http() => result, result = upstream(local,hub) => result, _ = stopped => Ok(()) }
            });
        })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // The tmux workbench must not wait for an unrelated file-indexing task.
        let _ = self.thread.take();
    }
}

async fn upstream(local: tokio::net::UnixListener, hub: Arc<Hub>) -> io::Result<()> {
    loop {
        let (stream, _) = local.accept().await?;
        let hub = hub.clone();
        tokio::spawn(async move {
            let window = hub.sequence.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = relay(&hub, window, stream).await;
            hub.windows.lock().unwrap().remove(&window);
        });
    }
}

async fn relay(hub: &Hub, window: u64, stream: UnixStream) -> io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let (send, mut receive) = mpsc::channel::<Command>(4);
    let mut pending = None::<(u64, oneshot::Sender<Result<bool, String>>)>;
    let mut sequence = 0;
    let mut last_completion = 0;
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else { break; };
                match serde_json::from_str(&line)? {
                    FromPi::State { mut snapshot } => {
                        snapshot.partial_html = markdown::render(&snapshot.partial);
                        snapshot.partial_progress_html = markdown::render(&snapshot.partial_progress);
                        for item in &mut snapshot.items {
                            item.render_markdown();
                        }
                        let mut windows = hub.windows.lock().unwrap();
                        let previous = windows.get(&window).map(|(old,_)| old)
                            .filter(|old| old.session == snapshot.session);
                        for item in &mut snapshot.items {
                            item.attachments.retain_mut(|entry| {
                                if entry.image.data.is_empty()
                                    && let Some(old) = previous.and_then(|old| find_image(&old.items, &entry.id))
                                    && entry.image.mime_type == old.mime_type {
                                    entry.image.data = old.data.clone();
                                }
                                entry.image.supported()
                            });
                            let Some(tool) = item.tool.as_ref().filter(|tool| tool.shows_image()) else {
                                item.image = None;
                                continue;
                            };
                            if let Some(mut image) = item.image.take() {
                                if image.data.is_empty()
                                    && let Some(old) = previous.and_then(|old| find_image(&old.items, &tool.id))
                                    && image.mime_type == old.mime_type {
                                    image.data = old.data.clone();
                                }
                                item.image = image.supported().then_some(image);
                            }
                        }
                        windows.insert(window,(snapshot,send.clone()));
                    }
                    FromPi::Completed { session, round, notify } => {
                        if let Some(push) = &hub.push && round > last_completion {
                            let path = hub.windows.lock().unwrap().get(&window)
                                .filter(|(snapshot, _)| snapshot.session == session && snapshot.round == round)
                                .map(|(snapshot, _)| snapshot.file.as_ref().map_or_else(
                                    || "/".to_owned(),
                                    |file| format!("/?session={}", push.session_link(file)),
                                ));
                            if let Some(path) = path {
                                last_completion = round;
                                let push = push.clone();
                                tokio::spawn(async move {
                                    let _ = push.send(&notify, &path).await;
                                });
                            }
                        }
                    }
                    FromPi::Ack { request, error, queued } => {
                        if pending.as_ref().is_some_and(|(id, _)| *id == request)
                            && let Some((_, result)) = pending.take() {
                            let _ = result.send(error.map_or(Ok(queued), Err));
                        }
                    }
                }
            }
            Some(prompt) = receive.recv() => {
                if prompt.result.is_closed() { continue; }
                if pending.as_ref().is_some_and(|(_, result)| !result.is_closed()) {
                    let _ = prompt.result.send(Err("Pi 正在接收上一条消息，请稍后再试。".into()));
                    continue;
                }
                sequence += 1;
                let mut packet = serde_json::to_value(prompt.operation)?;
                packet["request"] = json!(sequence);
                packet["session"] = json!(prompt.session);
                let line = packet.to_string();
                tokio::time::timeout(Duration::from_secs(2), async {
                    write.write_all(line.as_bytes()).await?;
                    write.write_all(b"\n").await
                }).await??;
                pending = Some((sequence,prompt.result));
            }
        }
    }
    Ok(())
}

async fn windows(State(hub): State<Arc<Hub>>) -> Json<serde_json::Value> {
    let windows = hub.windows.lock().unwrap();
    Json(json!(
        windows
            .iter()
            .map(|(window, (snapshot, _))| json!({"window":window,"state":snapshot}))
            .collect::<Vec<_>>()
    ))
}

async fn window(
    State(hub): State<Arc<Hub>>,
    RoutePath(id): RoutePath<u64>,
) -> Result<Json<Snapshot>, StatusCode> {
    hub.windows
        .lock()
        .unwrap()
        .get(&id)
        .map(|(snapshot, _)| Json(snapshot.clone()))
        .ok_or(StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
struct Input {
    session: String,
    #[serde(flatten)]
    prompt: PromptInput,
}

#[derive(Deserialize)]
struct PromptInput {
    text: String,
    #[serde(default)]
    images: Vec<Upload>,
}

#[derive(Deserialize, Serialize)]
struct Upload {
    #[serde(rename = "mimeType")]
    mime_type: String,
    data: Arc<str>,
}

impl PromptInput {
    fn operation(self, file: Option<PathBuf>, notify: Option<String>) -> Operation {
        Operation::Prompt {
            text: self.text,
            images: self.images,
            file,
            notify,
        }
    }

    fn validate(mut self) -> Result<Self, Rejected> {
        self.text = self.text.trim().into();
        if self.text.len() > 8 * 1024 || (self.text.is_empty() && self.images.is_empty()) {
            return Err(reject(
                StatusCode::BAD_REQUEST,
                "请输入不超过 8 KiB 的消息，或添加图片。",
            ));
        }
        if self.images.len() > MAX_ATTACHMENTS
            || self.images.iter().any(|upload| {
                Image {
                    mime_type: upload.mime_type.clone(),
                    data: upload.data.clone(),
                }
                .decoded()
                .is_none()
            })
        {
            return Err(reject(
                StatusCode::BAD_REQUEST,
                "最多可发 4 张图片，每张不超过 2 MiB（JPEG、PNG、GIF 或 WebP）。",
            ));
        }
        Ok(self)
    }
}

type Rejected = (StatusCode, String);

fn reject(status: StatusCode, text: impl Into<String>) -> Rejected {
    (status, text.into())
}

async fn prompt(
    State(hub): State<Arc<Hub>>,
    RoutePath(window): RoutePath<u64>,
    device: Option<Extension<push::Device>>,
    Json(input): Json<Input>,
) -> Result<StatusCode, Rejected> {
    let notify = device.and_then(|Extension(device)| hub.push.as_ref()?.recipient(&device));
    let queued = perform(
        &hub,
        window,
        input.session,
        input.prompt.validate()?.operation(None, notify),
    )
    .await?;
    Ok(if queued {
        StatusCode::ACCEPTED
    } else {
        StatusCode::NO_CONTENT
    })
}

#[derive(Deserialize)]
struct AbortInput {
    session: String,
    round: u64,
}

async fn abort(
    State(hub): State<Arc<Hub>>,
    RoutePath(window): RoutePath<u64>,
    Json(input): Json<AbortInput>,
) -> Result<StatusCode, Rejected> {
    perform(
        &hub,
        window,
        input.session,
        Operation::Abort { round: input.round },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChoiceInput {
    session: String,
    round: u64,
    choice_id: String,
    option_id: String,
}

async fn choose(
    State(hub): State<Arc<Hub>>,
    RoutePath(window): RoutePath<u64>,
    Json(input): Json<ChoiceInput>,
) -> Result<StatusCode, Rejected> {
    let valid_id = |id: &str| {
        !id.is_empty()
            && id.len() <= 80
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    };
    if input.session.is_empty()
        || input.session.len() > 256
        || input.round == 0
        || !valid_id(&input.choice_id)
        || !valid_id(&input.option_id)
    {
        return Err(reject(StatusCode::BAD_REQUEST, "选择请求无效。"));
    }
    perform(
        &hub,
        window,
        input.session,
        Operation::Choice {
            round: input.round,
            choice_id: input.choice_id,
            option_id: input.option_id,
        },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn perform(
    hub: &Hub,
    window: u64,
    session: String,
    operation: Operation,
) -> Result<bool, Rejected> {
    let send = {
        let windows = hub.windows.lock().unwrap();
        let (snapshot, send) = windows
            .get(&window)
            .ok_or_else(|| reject(StatusCode::NOT_FOUND, "窗口已断开。"))?;
        if snapshot.session != session {
            return Err(reject(
                StatusCode::CONFLICT,
                "终端已切换会话，请刷新后重试。",
            ));
        }
        if matches!(&operation, Operation::Prompt { images, .. } if !images.is_empty())
            && !snapshot.accepts_images
        {
            return Err(reject(
                StatusCode::CONFLICT,
                "此窗口需要用新版 pis 重新打开，才能发送图片。",
            ));
        }
        if let Operation::Choice {
            round,
            choice_id,
            option_id,
        } = &operation
            && (snapshot.round != *round
                || snapshot.stopping == Some(true)
                || !snapshot.choice.as_ref().is_some_and(|choice| {
                    choice.round == *round
                        && choice.id == *choice_id
                        && choice.options.iter().any(|option| option.id == *option_id)
                }))
        {
            return Err(reject(
                StatusCode::CONFLICT,
                "选择已变更或结束，请查看最新状态。",
            ));
        }
        send.clone()
    };
    let (result, delivered) = oneshot::channel();
    send.try_send(Command {
        session,
        operation,
        result,
    })
    .map_err(|_| reject(StatusCode::SERVICE_UNAVAILABLE, "窗口当前无法接收操作。"))?;
    match tokio::time::timeout(Duration::from_secs(4), delivered).await {
        Ok(Ok(Ok(queued))) => Ok(queued),
        Ok(Ok(Err(error))) => Err(reject(StatusCode::CONFLICT, error)),
        _ => Err(reject(
            StatusCode::GATEWAY_TIMEOUT,
            "操作结果未知，请先检查会话，不要直接重试。",
        )),
    }
}

#[cfg(test)]
mod choice_tests {
    use super::*;

    #[tokio::test]
    async fn choice_only_forwards_current_options_and_old_snapshots_still_decode() {
        let hub = Arc::new(Hub::default());
        let mut snapshot: Snapshot = serde_json::from_value(json!({
            "session":"s", "title":"test", "directory":"/tmp", "items":[],
            "status":"working", "partial":"", "round":2
        }))
        .unwrap();
        let (send, mut receive) = mpsc::channel(1);
        hub.windows
            .lock()
            .unwrap()
            .insert(1, (snapshot.clone(), send.clone()));
        let choose_as = |session: &str, round, option: &str| {
            choose(
                State(hub.clone()),
                RoutePath(1),
                Json(ChoiceInput {
                    session: session.into(),
                    round,
                    choice_id: "ask".into(),
                    option_id: option.into(),
                }),
            )
        };
        assert_eq!(
            choose_as("s", 2, "yes").await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        snapshot.choice = Some(
            serde_json::from_value(json!({
                "id":"ask", "round":2, "title":"Question", "options":[
                    {"id":"no", "label":"No"}, {"id":"yes", "label":"Yes"}
                ]
            }))
            .unwrap(),
        );
        hub.windows.lock().unwrap().insert(1, (snapshot, send));
        for (session, round, option) in [("old", 2, "yes"), ("s", 1, "yes"), ("s", 2, "unknown")] {
            assert_eq!(
                choose_as(session, round, option).await.unwrap_err().0,
                StatusCode::CONFLICT
            );
        }
        assert!(receive.try_recv().is_err());
        let acknowledge = async {
            let command = receive.recv().await.unwrap();
            assert_eq!(
                serde_json::to_value(command.operation).unwrap(),
                json!({"type":"choice", "round":2, "choiceId":"ask", "optionId":"yes"})
            );
            command.result.send(Ok(false)).unwrap();
        };
        let (status, ()) = tokio::join!(choose_as("s", 2, "yes"), acknowledge);
        assert_eq!(status.unwrap(), StatusCode::NO_CONTENT);
    }
}
