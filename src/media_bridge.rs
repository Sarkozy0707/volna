//! Loopback-only control plane for the local browser media panel.
//! Audio/video never pass through this HTTP server. The token stays in the URL
//! fragment and Authorization header; neither bridge nor API errors log it.

use std::{
    collections::VecDeque,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, Query, Request, State, rejection::{JsonRejection, QueryRejection}},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::sync::{Notify, Semaphore, mpsc, oneshot};
use uuid::Uuid;

use crate::{calls::MediaCommand, contracts::Command};

const MAX_BODY: usize = 96 * 1024;
const MAX_STATE: usize = 1024 * 1024;
const MAX_EVENTS: usize = 256;
const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_EVENT_PAGE_BYTES: usize = 512 * 1024;
const MAX_SINGLE_EVENT_BYTES:usize=crate::calls::MAX_SIGNAL_BYTES+4096;
const LEASE_TTL: Duration = Duration::from_secs(12);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_TIMEOUT: Duration = Duration::from_secs(1);

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; media-src 'self' blob:; img-src 'self' data:; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

#[derive(Clone)]
pub struct Bridge {
    inner: Arc<Inner>,
}

/// Native UI ownership, never accepted from an HTTP request. The renderer gets
/// only its client ID; only the UI-held Arc can keep that client alive when its
/// timers are throttled. Process failure/close revokes the flag immediately.
#[derive(Clone, Debug)]
pub struct NativeHostLease {
    pub client_id: Uuid,
    pub alive: Arc<AtomicBool>,
}
impl NativeHostLease {
    pub fn revoke(&self) { self.alive.store(false, Ordering::Release); }
}

/// Constructed only at the bridge boundary, never deserialized from a client.
/// Rechecked on the engine thread so an already queued command cannot outlive
/// a takeover, native close, or a later attachment using the same client UUID.
#[derive(Debug)]
pub struct MediaAuthority { kind: AuthorityKind }
#[derive(Debug)]
enum AuthorityKind { Active { client: Uuid, epoch: Uuid }, Switching { ticket: Uuid } }

struct Inner {
    address: SocketAddr,
    host: String,
    origin: String,
    token: String,
    data: Mutex<Data>,
    changed: Notify,
}

#[derive(Clone)]
enum Lease {
    Active { client: Uuid, seen: Instant },
    Switching { ticket: Uuid },
}

struct QueuedEvent {
    id: u64,
    event: Value,
    bytes: usize,
}

struct Data {
    view: Value,
    lease: Option<Lease>,
    native_owner: Option<(Uuid, Weak<AtomicBool>)>,
    epoch: Uuid,
    cursor: u64,
    events: VecDeque<QueuedEvent>,
    event_bytes: usize,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            view: json!({
                "peer":"", "name":"", "rooms":[], "call":null,
                "participants":[], "mic":true, "deafened":false,
                "camera":false, "screen":false, "ice_servers":[],
                "status":"Медиапанель подключается к локальному узлу"
            }),
            lease: None,
            native_owner: None,
            epoch: Uuid::new_v4(),
            cursor: 0,
            events: VecDeque::new(),
            event_bytes: 0,
        }
    }
}

impl Data {
    fn native_alive(&self, client: Uuid) -> bool {
        self.native_owner.as_ref().is_some_and(|(id, owner)| *id == client
            && owner.upgrade().is_some_and(|alive| alive.load(Ordering::Acquire)))
    }

    fn client_alive(&self, client: Uuid, seen: Instant, now: Instant) -> bool {
        if self.native_owner.is_some() {
            self.native_alive(client)
        } else { now.saturating_duration_since(seen) < LEASE_TTL }
    }

    fn touch_client(&mut self, client: Uuid, now: Instant) -> ApiResult<()> {
        let valid = matches!(&self.lease, Some(Lease::Active { client: active, seen })
            if *active == client && self.client_alive(client, *seen, now));
        match self.lease.as_mut() {
            Some(Lease::Active { client: active, seen })
                if *active == client && valid =>
            {
                *seen = now;
                Ok(())
            }
            _ => Err(ApiError::conflict()),
        }
    }

    fn add_event(&mut self, event: Value, bytes: usize) {
        if self.cursor == u64::MAX {
            self.events.clear();
            self.event_bytes = 0;
            self.cursor = 0;
        }
        self.cursor += 1;
        self.event_bytes += bytes;
        self.events.push_back(QueuedEvent { id: self.cursor, event, bytes });
        while self.events.len() > MAX_EVENTS || self.event_bytes > MAX_EVENT_BYTES {
            if let Some(old) = self.events.pop_front() {
                self.event_bytes = self.event_bytes.saturating_sub(old.bytes);
            } else {
                break;
            }
        }
    }

    fn reset_events(&mut self) {
        self.epoch = Uuid::new_v4();
        self.events.clear();
        self.event_bytes = 0;
        self.add_event(json!({"type":"reset"}), 16);
    }

    fn page(&self, after: u64) -> EventPage {
        let reset = after > self.cursor || self.events.front().map_or(
            after < self.cursor,
            |first| after < first.id.saturating_sub(1),
        );
        let effective_after = if reset { 0 } else { after };
        let mut bytes = 0;
        let mut events = Vec::new();
        for event in self.events.iter().filter(|e| e.id > effective_after) {
            if bytes + event.bytes > MAX_EVENT_PAGE_BYTES && !events.is_empty() {
                break;
            }
            bytes += event.bytes;
            events.push(EventEnvelope { id: event.id, event: event.event.clone() });
        }
        let cursor = events.last().map_or(self.cursor, |e| e.id);
        EventPage { cursor, reset, events }
    }
}

impl Bridge {
    pub fn authorize_command(&self, authority:&MediaAuthority, command:&MediaCommand)->bool {
        let Ok(data)=self.inner.data.lock() else {return false;};
        match authority.kind {
            AuthorityKind::Active {client,epoch} => epoch==data.epoch && matches!(&data.lease,
                Some(Lease::Active {client:current,seen}) if *current==client && data.client_alive(client,*seen,Instant::now())),
            AuthorityKind::Switching {ticket} => matches!(command,MediaCommand::Leave)
                && matches!(&data.lease,Some(Lease::Switching {ticket:current}) if *current==ticket),
        }
    }

    pub fn native_host(&self) -> Result<NativeHostLease> {
        let owner = NativeHostLease { client_id: Uuid::new_v4(), alive: Arc::new(AtomicBool::new(true)) };
        let mut data = self.inner.data.lock().map_err(|_| anyhow::anyhow!("Медиаядро недоступно"))?;
        if let Some((_, previous)) = &data.native_owner {
            if let Some(previous) = previous.upgrade() { previous.store(false, Ordering::Release); }
        }
        // A native Open action is an explicit move to this UI-owned panel.
        data.lease = None;
        data.native_owner = Some((owner.client_id, Arc::downgrade(&owner.alive)));
        data.reset_events();
        Ok(owner)
    }

    pub fn native_call_alive(&self) -> bool {
        let Ok(data) = self.inner.data.lock() else { return false };
        matches!(&data.lease, Some(Lease::Active {client, ..}) if data.native_alive(*client))
    }

    pub fn new() -> Result<(Self, TcpListener)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .context("Не удалось открыть локальную медиапанель")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let mut token = [0_u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut token);
        let host = format!("127.0.0.1:{}", address.port());
        let bridge = Self {
            inner: Arc::new(Inner {
                address,
                origin: format!("http://{host}"),
                host,
                token: hex::encode(token),
                data: Mutex::new(Data::default()),
                changed: Notify::new(),
            }),
        };
        Ok((bridge, listener))
    }

    pub fn url(&self) -> String {
        format!("{}/#token={}", self.inner.origin, self.inner.token)
    }

    /// Only publish the dedicated CallView JSON, never a chat ViewState.
    pub fn publish(&self, view: Value) {
        let Ok(encoded) = serde_json::to_vec(&view) else { return };
        if encoded.len() > MAX_STATE {
            self.push(json!({"type":"notice","message":"Состояние медиапанели слишком велико"}));
            return;
        }
        if let Ok(mut data) = self.inner.data.lock() {
            data.view = view;
        }
        self.inner.changed.notify_waiters();
    }

    pub fn push(&self, event: Value) {
        let Ok(encoded) = serde_json::to_vec(&event) else { return };
        let (event, bytes) = if encoded.len() > MAX_SINGLE_EVENT_BYTES {
            // A single invalid remote signal must never terminate the whole call.
            (json!({"type":"notice","message":"Слишком большой медиасигнал отклонён"}), 128)
        } else {
            (event, encoded.len())
        };
        if let Ok(mut data) = self.inner.data.lock() {
            data.add_event(event, bytes);
        }
        self.inner.changed.notify_waiters();
    }

    pub fn lease_alive(&self) -> bool {
        let Ok(data) = self.inner.data.lock() else { return false };
        matches!(&data.lease, Some(Lease::Active { client, seen }) if data.client_alive(*client, *seen, Instant::now()))
    }

    fn touch_client(&self, client: Uuid) -> ApiResult<()> {
        self.inner.data.lock().map_err(|_| ApiError::unavailable())?
            .touch_client(client, Instant::now())
    }

    fn client_page(&self, client: Uuid, after: u64) -> ApiResult<EventPage> {
        let mut data = self.inner.data.lock().map_err(|_| ApiError::unavailable())?;
        data.touch_client(client, Instant::now())?;
        Ok(data.page(after))
    }

    pub async fn serve(self, listener: TcpListener, commands: mpsc::Sender<Command>) -> Result<()> {
        ensure!(listener.local_addr()? == self.inner.address, "Неверный listener медиапанели");
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let state = HttpState { bridge: self, commands, slots: Arc::new(Semaphore::new(32)) };
        let app = Router::new()
            .route("/", get(index))
            .route("/media.js", get(javascript))
            .route("/media.css", get(stylesheet))
            .route("/api/health", get(health))
            .route("/api/attach", post(attach))
            .route("/api/state", get(view))
            .route("/api/events", get(events))
            .route("/api/command", post(command))
            .fallback(not_found)
            .method_not_allowed_fallback(method_not_allowed)
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .layer(middleware::from_fn_with_state(state.clone(), boundary))
            .with_state(state);
        axum::serve(listener, app).await.context("Локальная медиапанель остановлена")
    }
}

#[derive(Clone)]
struct HttpState {
    bridge: Bridge,
    commands: mpsc::Sender<Command>,
    slots: Arc<Semaphore>,
}

struct ApiError {
    status: StatusCode,
    message: &'static str,
}

type ApiResult<T> = std::result::Result<T, ApiError>;

impl ApiError {
    fn bad(message: &'static str) -> Self { Self { status: StatusCode::BAD_REQUEST, message } }
    fn conflict() -> Self { Self { status: StatusCode::CONFLICT, message: "Панель не владеет активным подключением. Подключитесь заново." } }
    fn unavailable() -> Self { Self { status: StatusCode::SERVICE_UNAVAILABLE, message: "Локальное медиаядро недоступно. Повторите подключение." } }
    fn busy() -> Self { Self { status: StatusCode::TOO_MANY_REQUESTS, message: "Очередь медиапанели занята. Повторите действие." } }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error":self.message}))).into_response()
    }
}

fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() { return None; }
    Some(value)
}

fn check_headers(headers: &HeaderMap, host: &str, origin: &str, token: &str, api: bool) -> ApiResult<()> {
    if one_header(headers, "host") != Some(host) {
        return Err(ApiError { status: StatusCode::FORBIDDEN, message: "Недопустимый Host" });
    }
    if headers.contains_key(header::ORIGIN) && one_header(headers, "origin") != Some(origin) {
        return Err(ApiError { status: StatusCode::FORBIDDEN, message: "Недопустимый Origin" });
    }
    if api {
        let supplied = one_header(headers, "authorization")
            .and_then(|value| value.strip_prefix("Bearer ")).unwrap_or("");
        if supplied.len() != token.len() || !bool::from(supplied.as_bytes().ct_eq(token.as_bytes())) {
            return Err(ApiError { status: StatusCode::UNAUTHORIZED, message: "Неверный токен медиапанели" });
        }
    }
    Ok(())
}

fn client_header(headers: &HeaderMap) -> ApiResult<Uuid> {
    let value = one_header(headers, "x-volna-client").ok_or_else(ApiError::conflict)?;
    if value.len() != 36 { return Err(ApiError::conflict()); }
    Uuid::parse_str(value).map_err(|_| ApiError::conflict())
}

async fn limited_body(body: Body) -> ApiResult<Bytes> {
    match tokio::time::timeout(CONTROL_TIMEOUT, to_bytes(body, MAX_BODY)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err(ApiError { status: StatusCode::PAYLOAD_TOO_LARGE, message: "Тело запроса превышает 96 КиБ или повреждено" }),
        Err(_) => Err(ApiError::unavailable()),
    }
}

async fn boundary(State(state): State<HttpState>, request: Request, next: Next) -> Response {
    let response = bounded_request(state, request, next).await;
    secure_headers(response)
}

async fn bounded_request(state: HttpState, mut request: Request, next: Next) -> Response {
    let Ok(_permit) = state.slots.clone().try_acquire_owned() else { return ApiError::busy().into_response() };
    let path = request.uri().path().to_owned();
    let api = path == "/api" || path.starts_with("/api/");
    if let Err(error) = check_headers(request.headers(), &state.bridge.inner.host, &state.bridge.inner.origin, &state.bridge.inner.token, api) {
        return error.into_response();
    }
    if let Some(value) = request.headers_mut().get_mut(header::AUTHORIZATION) {
        value.set_sensitive(true);
    }
    if api && path != "/api/attach" && path != "/api/health" {
        let result = client_header(request.headers()).and_then(|id| state.bridge.touch_client(id));
        if let Err(error) = result { return error.into_response(); }
    }
    if request.method() == Method::POST {
        let (parts, body) = request.into_parts();
        let bytes = match limited_body(body).await {
            Ok(bytes) => bytes,
            Err(error) => return error.into_response(),
        };
        request = Request::from_parts(parts, Body::from(bytes));
    }
    next.run(request).await
}

fn secure_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-security-policy", CSP),
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("cross-origin-resource-policy", "same-origin"),
        ("cross-origin-opener-policy", "same-origin"),
        ("permissions-policy", "camera=(self), microphone=(self), display-capture=(self), geolocation=(), payment=(), usb=()"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn index() -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], include_str!("../web/index.html")).into_response()
}
async fn javascript() -> Response {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("../web/media.js")).into_response()
}
async fn stylesheet() -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], include_str!("../web/media.css")).into_response()
}
async fn health() -> Json<Value> { Json(json!({"ok":true})) }
async fn not_found() -> ApiError { ApiError { status: StatusCode::NOT_FOUND, message: "Неизвестный путь" } }
async fn method_not_allowed() -> ApiError { ApiError { status: StatusCode::METHOD_NOT_ALLOWED, message: "Метод не поддерживается" } }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachInput {
    client_id: Uuid,
    #[serde(default)]
    force: bool,
}

enum AttachPlan {
    AlreadyActive,
    Switching { ticket: Uuid, result: oneshot::Receiver<std::result::Result<Value, String>> },
}

/// A client can disconnect while awaiting the engine. Revoke a provisional
/// lease even when that HTTP handler future is dropped before its continuation.
struct SwitchingGuard { bridge:Bridge, ticket:Uuid, finished:bool }
impl Drop for SwitchingGuard {
    fn drop(&mut self) {
        if self.finished {return;}
        if let Ok(mut data)=self.bridge.inner.data.lock() {
            if matches!(&data.lease,Some(Lease::Switching {ticket}) if *ticket==self.ticket) {
                data.lease=None;data.reset_events();
            }
        }
        self.bridge.inner.changed.notify_waiters();
    }
}

fn enqueue_error<T>(error: mpsc::error::TrySendError<T>) -> ApiError {
    match error {
        mpsc::error::TrySendError::Full(_) => ApiError::busy(),
        mpsc::error::TrySendError::Closed(_) => ApiError::unavailable(),
    }
}

fn reserve_attach(state: &HttpState, input: AttachInput) -> ApiResult<AttachPlan> {
    let mut data = state.bridge.inner.data.lock().map_err(|_| ApiError::unavailable())?;
    // Once the native UI owns this bridge it accepts only its exact live client.
    // An obsolete renderer must not reattach with a new UUID/TTL after revoke.
    if data.native_owner.is_some() && !data.native_alive(input.client_id) { return Err(ApiError::conflict()); }
    let active_alive = matches!(&data.lease, Some(Lease::Active {client, seen})
        if data.client_alive(*client, *seen, Instant::now()));
    if let Some(Lease::Active { client, seen }) = &mut data.lease {
        if active_alive {
            if *client == input.client_id {
                *seen = Instant::now();
                return Ok(AttachPlan::AlreadyActive);
            }
            if !input.force { return Err(ApiError::conflict()); }
        }
    }
    if matches!(data.lease, Some(Lease::Switching { .. })) {
        return Err(ApiError::conflict());
    }
    let (reply, result) = oneshot::channel();
    // try_send and lease revocation share the same short critical section as
    // command validation. A pre-takeover command cannot be enqueued after Leave.
    let ticket = Uuid::new_v4();
    let authority = MediaAuthority {kind:AuthorityKind::Switching {ticket}};
    state.commands.try_send(Command::Media { authority, command: MediaCommand::Leave, reply })
        .map_err(enqueue_error)?;
    data.lease = Some(Lease::Switching { ticket });
    drop(data);
    state.bridge.inner.changed.notify_waiters();
    Ok(AttachPlan::Switching { ticket, result })
}

async fn backend_result(result: oneshot::Receiver<std::result::Result<Value, String>>) -> ApiResult<Value> {
    match tokio::time::timeout(CONTROL_TIMEOUT, result).await {
        Ok(Ok(Ok(value))) => Ok(value),
        // Raw engine errors may contain private context. Only public, fixed
        // error text is returned by this boundary.
        Ok(Ok(Err(_))) => Err(ApiError::bad("Команда отклонена. Проверьте канал и состояние звонка.")),
        _ => Err(ApiError::unavailable()),
    }
}

async fn attach(State(state): State<HttpState>, input: std::result::Result<Json<AttachInput>, JsonRejection>) -> ApiResult<Json<Value>> {
    let Json(input) = input.map_err(|_| ApiError::bad("Неверный JSON подключения"))?;
    let client = input.client_id;
    match reserve_attach(&state, input)? {
        AttachPlan::AlreadyActive => Ok(Json(json!({"ok":true}))),
        AttachPlan::Switching { ticket, result } => {
            let mut guard=SwitchingGuard {bridge:state.bridge.clone(),ticket,finished:false};
            let result = backend_result(result).await;
            {
                let mut data = state.bridge.inner.data.lock().map_err(|_| ApiError::unavailable())?;
                if !matches!(&data.lease, Some(Lease::Switching { ticket: active }) if *active == ticket) {
                    return Err(ApiError::conflict());
                }
                if data.native_owner.is_some() && !data.native_alive(client) { return Err(ApiError::conflict()); }
                data.lease = if result.is_ok() { Some(Lease::Active { client, seen: Instant::now() }) } else { None };
                data.reset_events();
            }
            guard.finished=true;
            state.bridge.inner.changed.notify_waiters();
            result?;
            Ok(Json(json!({"ok":true})))
        }
    }
}

async fn view(State(state): State<HttpState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let client = client_header(&headers)?;
    let mut data = state.bridge.inner.data.lock().map_err(|_| ApiError::unavailable())?;
    data.touch_client(client, Instant::now())?;
    Ok(Json(data.view.clone()))
}

#[derive(Deserialize)]
struct PollInput {
    #[serde(default)]
    after: u64,
}

#[derive(Serialize)]
struct EventEnvelope { id: u64, event: Value }
#[derive(Serialize)]
struct EventPage { cursor: u64, reset: bool, events: Vec<EventEnvelope> }

async fn events(State(state): State<HttpState>, headers: HeaderMap, query: std::result::Result<Query<PollInput>, QueryRejection>) -> ApiResult<Json<EventPage>> {
    let client = client_header(&headers)?;
    let Query(query) = query.map_err(|_| ApiError::bad("Неверный курсор событий"))?;
    let page = state.bridge.client_page(client, query.after)?;
    if !page.events.is_empty() || page.reset { return Ok(Json(page)); }
    // A notify between the first read and wait can be missed; the one-second
    // deadline always re-reads the queue, so no event is lost.
    let _ = tokio::time::timeout(POLL_TIMEOUT, state.bridge.inner.changed.notified()).await;
    Ok(Json(state.bridge.client_page(client, query.after)?))
}

async fn command(State(state): State<HttpState>, headers: HeaderMap, input: std::result::Result<Json<MediaCommand>, JsonRejection>) -> ApiResult<Json<Value>> {
    let client = client_header(&headers)?;
    let Json(command) = input.map_err(|_| ApiError::bad("Неверная медиакоманда"))?;
    let (reply, result) = oneshot::channel();
    {
        let mut data = state.bridge.inner.data.lock().map_err(|_| ApiError::unavailable())?;
        data.touch_client(client, Instant::now())?;
        let authority = MediaAuthority {kind:AuthorityKind::Active {client,epoch:data.epoch}};
        state.commands.try_send(Command::Media { authority, command, reply }).map_err(enqueue_error)?;
    }
    let result = backend_result(result).await;
    // A force takeover may have happened while the engine processed a command.
    state.bridge.touch_client(client)?;
    Ok(Json(result?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_bridge() -> Bridge {
        Bridge { inner: Arc::new(Inner {
            address: "127.0.0.1:32123".parse().unwrap(), host: "127.0.0.1:32123".into(),
            origin: "http://127.0.0.1:32123".into(), token: "a".repeat(64),
            data: Mutex::new(Data::default()), changed: Notify::new(),
        }) }
    }

    fn headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:32123"));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {}", "a".repeat(64))).unwrap());
        headers
    }

    #[test]
    fn token_host_origin_and_duplicate_headers_are_all_checked() {
        let bridge = test_bridge();
        let check = |h: &HeaderMap| check_headers(h, &bridge.inner.host, &bridge.inner.origin, &bridge.inner.token, true).is_ok();
        let mut h = headers();
        assert!(check(&h));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://127.0.0.1:32123"));
        assert!(check(&h));
        h.insert(header::ORIGIN, HeaderValue::from_static("https://example.invalid"));
        assert!(!check(&h));
        h.remove(header::ORIGIN);
        h.insert(header::HOST, HeaderValue::from_static("localhost:32123"));
        assert!(!check(&h));
        let mut h = headers();
        h.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {}", "b".repeat(64))).unwrap());
        assert!(!check(&h));
        let mut h = headers();
        h.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer another"));
        assert!(!check(&h));
    }

    #[test]
    fn expired_or_replaced_panel_cannot_renew_lease() {
        let mut data = Data::default();
        let client = Uuid::new_v4();
        let now = Instant::now();
        data.lease = Some(Lease::Active { client, seen: now });
        assert!(data.touch_client(Uuid::new_v4(), now).is_err());
        assert!(data.touch_client(client, now + LEASE_TTL).is_err());
        assert!(data.touch_client(client, now).is_ok());
    }

    #[test]
    fn native_owner_survives_renderer_timer_pause_but_not_revocation_or_drop() {
        let bridge = test_bridge();
        let owner = bridge.native_host().unwrap();
        let now = Instant::now();
        {
            let mut data = bridge.inner.data.lock().unwrap();
            data.lease = Some(Lease::Active {client:owner.client_id, seen:now});
            assert!(data.touch_client(owner.client_id, now+Duration::from_secs(120)).is_ok());
            assert!(data.touch_client(Uuid::new_v4(), now+Duration::from_secs(121)).is_err());
        }
        assert!(bridge.native_call_alive());
        owner.revoke();
        assert!(!bridge.lease_alive());
        assert!(bridge.touch_client(owner.client_id).is_err());

        let replacement = bridge.native_host().unwrap();
        bridge.inner.data.lock().unwrap().lease = Some(Lease::Active {client:replacement.client_id,seen:now});
        assert!(bridge.native_call_alive());
        drop(replacement);
        assert!(!bridge.lease_alive());
    }

    #[test]
    fn queued_commands_are_revoked_by_takeover_native_close_and_same_id_reattach() {
        let bridge=test_bridge();let first=bridge.native_host().unwrap();
        let old={let mut data=bridge.inner.data.lock().unwrap();
            data.lease=Some(Lease::Active {client:first.client_id,seen:Instant::now()});
            MediaAuthority {kind:AuthorityKind::Active {client:first.client_id,epoch:data.epoch}}};
        let join=MediaCommand::Join {room:"room".into(),channel:"voice".into()};
        assert!(bridge.authorize_command(&old,&join));
        first.revoke();assert!(!bridge.authorize_command(&old,&join));
        assert!(!bridge.authorize_command(&old,&MediaCommand::Leave));
        let second=bridge.native_host().unwrap();
        {let mut data=bridge.inner.data.lock().unwrap();data.lease=Some(Lease::Active {client:second.client_id,seen:Instant::now()});}
        assert!(!bridge.authorize_command(&old,&join));
        let active={let data=bridge.inner.data.lock().unwrap();MediaAuthority {kind:AuthorityKind::Active {client:second.client_id,epoch:data.epoch}}};
        assert!(bridge.authorize_command(&active,&join));
        bridge.inner.data.lock().unwrap().reset_events();
        assert!(!bridge.authorize_command(&active,&join));
        let ticket=Uuid::new_v4();let leave=MediaAuthority {kind:AuthorityKind::Switching {ticket}};
        bridge.inner.data.lock().unwrap().lease=Some(Lease::Switching {ticket});
        assert!(bridge.authorize_command(&leave,&MediaCommand::Leave));
        assert!(!bridge.authorize_command(&leave,&join));
        bridge.native_host().unwrap();assert!(!bridge.authorize_command(&leave,&MediaCommand::Leave));
    }

    #[test]
    fn retired_or_revoked_native_renderer_cannot_acquire_a_new_attachment() {
        let bridge=test_bridge();let first=bridge.native_host().unwrap();let second=bridge.native_host().unwrap();
        let (commands,mut receiver)=mpsc::channel(4);
        let state=HttpState {bridge:bridge.clone(),commands,slots:Arc::new(Semaphore::new(32))};
        for client_id in [first.client_id,Uuid::new_v4()] {
            assert!(reserve_attach(&state,AttachInput {client_id,force:true}).is_err());
        }
        assert!(receiver.try_recv().is_err());second.revoke();
        assert!(reserve_attach(&state,AttachInput {client_id:second.client_id,force:true}).is_err());
        drop(second);assert!(reserve_attach(&state,AttachInput {client_id:Uuid::new_v4(),force:true}).is_err());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn paused_native_panel_cannot_be_silently_taken_over_or_revive_old_owner() {
        let bridge = test_bridge();
        let first = bridge.native_host().unwrap();
        let past = Instant::now()-Duration::from_secs(120);
        bridge.inner.data.lock().unwrap().lease = Some(Lease::Active {client:first.client_id,seen:past});
        let (commands, mut receiver) = mpsc::channel(2);
        let state = HttpState {bridge:bridge.clone(),commands,slots:Arc::new(Semaphore::new(32))};
        assert!(reserve_attach(&state, AttachInput {client_id:Uuid::new_v4(),force:false}).is_err());
        assert!(receiver.try_recv().is_err());
        let second = bridge.native_host().unwrap();
        assert!(!first.alive.load(Ordering::Acquire));
        assert!(bridge.touch_client(first.client_id).is_err());
        bridge.inner.data.lock().unwrap().lease=Some(Lease::Active {client:second.client_id,seen:Instant::now()});
        assert!(bridge.touch_client(second.client_id).is_ok());
    }

    #[test]
    fn force_takeover_revokes_old_client_and_enqueues_leave_first() {
        let bridge = test_bridge();
        let old = Uuid::new_v4();
        bridge.inner.data.lock().unwrap().lease = Some(Lease::Active { client: old, seen: Instant::now() });
        let (commands, mut receiver) = mpsc::channel(2);
        let state = HttpState { bridge: bridge.clone(), commands, slots: Arc::new(Semaphore::new(32)) };
        assert!(reserve_attach(&state, AttachInput { client_id: Uuid::new_v4(), force: false }).is_err());
        assert!(receiver.try_recv().is_err());
        let plan = reserve_attach(&state, AttachInput { client_id: Uuid::new_v4(), force: true }).unwrap_or_else(|_| panic!("takeover should enqueue"));
        assert!(matches!(plan, AttachPlan::Switching { .. }));
        assert!(bridge.touch_client(old).is_err());
        assert!(!bridge.lease_alive());
        match receiver.try_recv().unwrap() {
            Command::Media { command, .. } => assert!(matches!(command, MediaCommand::Leave)),
            _ => panic!("takeover must send Media::Leave"),
        }
    }

    #[test]
    fn cancelled_attach_releases_provisional_lease_without_affecting_newer_owner() {
        let bridge=test_bridge();let (commands,_receiver)=mpsc::channel(4);
        let state=HttpState {bridge:bridge.clone(),commands,slots:Arc::new(Semaphore::new(32))};
        let AttachPlan::Switching {ticket,..}=reserve_attach(&state,AttachInput {client_id:Uuid::new_v4(),force:false}).unwrap_or_else(|_|panic!("reserve")) else {panic!("switch expected")};
        drop(SwitchingGuard {bridge:bridge.clone(),ticket,finished:false});
        assert!(bridge.inner.data.lock().unwrap().lease.is_none());
        let next=reserve_attach(&state,AttachInput {client_id:Uuid::new_v4(),force:false});assert!(next.is_ok());
        let newer=Uuid::new_v4();bridge.inner.data.lock().unwrap().lease=Some(Lease::Active {client:newer,seen:Instant::now()});
        drop(SwitchingGuard {bridge:bridge.clone(),ticket,finished:false});assert!(bridge.touch_client(newer).is_ok());
    }

    #[test]
    fn event_overflow_and_future_cursor_signal_reset_without_loss() {
        let mut data = Data::default();
        for index in 0..300 { data.add_event(json!({"type":"notice","number":index}), 40); }
        assert_eq!(data.events.len(), MAX_EVENTS);
        let page = data.page(0);
        assert!(page.reset);
        assert_eq!(page.events.first().unwrap().id, 45);
        assert_eq!(page.cursor, 300);
        assert!(data.page(999).reset);
        let empty = data.page(300);
        assert!(empty.events.is_empty());
        assert!(!empty.reset);
    }

    #[test]
    fn large_event_pages_advance_to_last_delivered_event() {
        let mut data = Data::default();
        for _ in 0..12 { data.add_event(json!({"type":"signal"}), MAX_BODY); }
        let first = data.page(0);
        assert!(first.cursor < data.cursor);
        let second = data.page(first.cursor);
        assert_eq!(second.events.first().unwrap().id, first.cursor + 1);
    }

    #[test]
    fn legal_signal_envelope_fits_and_one_oversized_signal_never_resets_call() {
        let bridge=test_bridge();
        bridge.push(json!({"type":"signal","from":"x".repeat(64),"session":"x".repeat(36),"target_session":"x".repeat(36),"data":{"description":{"type":"offer","sdp":"x".repeat(65_536)}}}));
        bridge.push(json!({"type":"signal","data":"x".repeat(MAX_SINGLE_EVENT_BYTES+1)}));
        let data=bridge.inner.data.lock().unwrap();let page=data.page(0);
        assert!(!page.reset);assert_eq!(page.events[0].event["type"],"signal");assert_eq!(page.events[1].event["type"],"notice");
    }

    #[tokio::test]
    async fn body_limit_checks_actual_bytes_without_content_length() {
        assert_eq!(limited_body(Body::from(vec![b'x'; MAX_BODY])).await.unwrap_or_else(|_| panic!("boundary-sized body should fit")).len(), MAX_BODY);
        let result = limited_body(Body::from(vec![b'x'; MAX_BODY + 1])).await;
        assert!(matches!(result, Err(ApiError { status: StatusCode::PAYLOAD_TOO_LARGE, .. })));
    }
}
