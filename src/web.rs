//! Shared transport for the loopback harness and the opt-in LAN workbench.
mod lan;
mod markdown;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{HeaderName, Request, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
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

async fn guard(State(security): State<Security>, req: BrowserRequest, next: Next) -> Response {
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
                        .is_some_and(|token| pairing.lock().unwrap().authorized(token))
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
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; connect-src 'self'; img-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'".parse().unwrap()),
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
}

impl Item {
    fn render_markdown(&mut self) {
        if matches!(self.kind.as_str(), "assistant" | "user" | "progress") {
            self.html = markdown::render(&self.text);
        }
    }
}

fn find_image<'a>(items: &'a [Item], id: &str) -> Option<&'a Image> {
    items.iter().rev().find_map(|item| {
        let tool = item.tool.as_ref()?;
        (tool.id == id && tool.name == "read")
            .then_some(item.image.as_ref())
            .flatten()
    })
}

const MAX_IMAGE_BASE64: usize = (2 * 1024 * 1024_usize).div_ceil(3) * 4;

#[derive(Clone, Serialize, Deserialize)]
struct Image {
    #[serde(rename = "mimeType")]
    mime_type: String,
    #[serde(default, skip_serializing)]
    data: Arc<str>,
}

impl Image {
    fn supported(&self) -> bool {
        matches!(
            self.mime_type.as_str(),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        ) && !self.data.is_empty()
            && self.data.len() <= MAX_IMAGE_BASE64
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
}

#[derive(Default)]
struct Hub {
    windows: Mutex<BTreeMap<u64, (Snapshot, mpsc::Sender<Command>)>>,
    sequence: AtomicU64,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Operation {
    Prompt {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        file: Option<PathBuf>,
    },
    Rename {
        name: String,
    },
    Abort {
        round: u64,
    },
    SetModel {
        provider: String,
        id: String,
    },
}

struct Command {
    session: String,
    operation: Operation,
    result: oneshot::Sender<Result<(), String>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum FromPi {
    State { snapshot: Snapshot },
    Ack { request: u64, error: Option<String> },
}

fn router(hub: Arc<Hub>, security: Security, lan: Option<Router>) -> Router {
    let app = Router::new()
        .route("/api/windows/{window}", get(window))
        .route("/api/windows/{window}/prompt", post(prompt))
        .route("/api/windows/{window}/abort", post(abort))
        .route("/api/windows", get(windows))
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
    let mut pending = None::<(u64, oneshot::Sender<Result<(), String>>)>;
    let mut sequence = 0;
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
                            let Some(tool) = item.tool.as_ref().filter(|t| t.name == "read") else {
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
                    FromPi::Ack { request, error } => {
                        if pending.as_ref().is_some_and(|(id, _)| *id == request)
                            && let Some((_, result)) = pending.take() {
                            let _ = result.send(error.map_or(Ok(()), Err));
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
    text: String,
}

type Rejected = (StatusCode, String);

fn reject(status: StatusCode, text: impl Into<String>) -> Rejected {
    (status, text.into())
}

fn prompt_text(text: &str) -> Result<String, Rejected> {
    let text = text.trim();
    if text.is_empty() || text.len() > 8 * 1024 {
        return Err(reject(
            StatusCode::BAD_REQUEST,
            "请输入不超过 8 KiB 的消息。",
        ));
    }
    Ok(text.into())
}

async fn prompt(
    State(hub): State<Arc<Hub>>,
    RoutePath(window): RoutePath<u64>,
    Json(input): Json<Input>,
) -> Result<StatusCode, Rejected> {
    perform(
        &hub,
        window,
        input.session,
        Operation::Prompt {
            text: prompt_text(&input.text)?,
            file: None,
        },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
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

async fn perform(
    hub: &Hub,
    window: u64,
    session: String,
    operation: Operation,
) -> Result<(), Rejected> {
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
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(error))) => Err(reject(StatusCode::CONFLICT, error)),
        _ => Err(reject(
            StatusCode::GATEWAY_TIMEOUT,
            "操作结果未知，请先检查会话，不要直接重试。",
        )),
    }
}
