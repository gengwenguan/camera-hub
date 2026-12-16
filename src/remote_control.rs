mod clock;
mod datagrams;
mod drag;
mod evaluation;
mod guide;
mod media;
mod media_catalog;
mod moq;
mod network;
mod snapshot;
mod viewer;

use crate::auth::{TransportSecurity, WebAuth, constant_time_eq};
use crate::certificates::CertificateService;
use crate::config::Config;
use anyhow::{Context, Result, ensure};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const MAX_ROOMS: usize = 64;
const MAX_MESSAGE: usize = 16 * 1024;
const MAX_ACTION_BODY: usize = 8 * 1024;
const ACTION_TIMEOUT: Duration = Duration::from_secs(5);
const TAP_PATH: &str = "/api/v1/actions/tap";
const SWIPE_PATH: &str = "/api/v1/actions/swipe";
const GLOBAL_PATH: &str = "/api/v1/actions/global";
type TokenHash = [u8; 32];

pub async fn start(
    config: &Config,
    bind: SocketAddr,
    certificates: Arc<CertificateService>,
    web_auth: Arc<WebAuth>,
) -> Result<(Router, JoinHandle<()>)> {
    ensure!(
        !config.moq_enabled || bind.port() == 0 || bind.port() != config.moq_bind.port(),
        "use separate UDP ports for remote control and camera MoQ"
    );
    let mut service = RemoteControlService::load(config.remote_control_file.clone())?;
    let listener = moq::listen(bind, Arc::new(moq::HubIdentity(certificates))).await?;
    service.device_port = listener
        .local_addr()
        .context("missing device socket address")?
        .port();
    service.eval_bind = SocketAddr::new(bind.ip(), config.remote_control_eval_port);
    service.eval_target = evaluation::local_target(bind.ip(), service.device_port);
    let saved = service.registry.lock().unwrap().rooms.iter()
        .find(|(_, room)| room.evaluation).map(|(id, _)| id.clone());
    if let Some(id) = saved {
        // Failure to bind an optional test port must not disable ordinary rooms.
        if let Err(err) = service.enable_eval(&id) {
            tracing::warn!(reason = err.1, "evaluation port unavailable");
        }
    }
    let service = Arc::new(service);
    tracing::info!(bind = ?listener.local_addr(), "remote control MoQT draft 22 started");
    let task = tokio::spawn(moq::serve(listener, service.clone()));
    Ok((
        service.router(web_auth, config.remote_control_admin_networks.clone()),
        task,
    ))
}

struct RemoteControlService {
    path: PathBuf,
    registry: Mutex<Registry>,
    device_port: u16,
    contract: guide::Contract,
    viewers: viewer::Tickets,
    eval_bind: SocketAddr,
    eval_target: SocketAddr,
    lab: Mutex<Option<evaluation::Lab>>,
}

struct RoomManagement {
    auth: Arc<WebAuth>,
    admin_networks: Vec<IpNet>,
}

struct Registry {
    rooms: BTreeMap<String, Room>,
    next_generation: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Room {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    evaluation: bool,
    device_id: String,
    device_hash: TokenHash,
    controller_hash: TokenHash,
    #[serde(skip)]
    last_ready: u64,
    #[serde(skip)]
    link: Option<Arc<Link>>,
}

struct Admission {
    room: String,
    evaluation: bool,
    eval_addr: Option<SocketAddr>,
    hash: TokenHash,
    generation: u64,
}

struct Link {
    instance: String,
    eval_repair: bool,
    eval_addr: Option<SocketAddr>,
    actions: ActionCapabilities,
    close: watch::Sender<bool>,
    slot: Arc<Semaphore>,
    calls: mpsc::Sender<Call>,
    clock: Option<clock::Probes>,
    snapshots: Option<snapshot::Snapshots>,
    media: media::Media,
    viewer_slots: Arc<Semaphore>,
    control_slots: Arc<Semaphore>,
    drag: Option<drag::Device>,
}

struct Call {
    request_id: String,
    path: &'static str,
    body: Value,
    deadline: Instant,
    reply: oneshot::Sender<Result<DeviceReply, ApiError>>,
    _slot: Option<OwnedSemaphorePermit>,
}

struct DeviceReply {
    status: StatusCode,
    body: Value,
}

#[derive(Clone)]
struct ActionCapabilities {
    adaptive_video: bool,
    eval_repair: bool,
    tap: bool,
    swipe: bool,
    global: bool,
}

impl ActionCapabilities {
    fn from_catalog(actions: Option<&[String]>) -> Self {
        // Pre-capability devices only accept tap. Never send them a newer command.
        let supports =
            |name: &str| actions.map_or(name == "tap", |actions| actions.iter().any(|a| a == name));
        Self {
            tap: supports("tap"),
            adaptive_video: supports("adaptiveVideoBitrate"),
            eval_repair: supports("evaluationRepair"),
            swipe: supports("swipe"),
            global: supports("global"),
        }
    }

    fn supports(&self, path: &str) -> bool {
        match path {
            TAP_PATH => self.tap,
            SWIPE_PATH => self.swipe,
            GLOBAL_PATH => self.global,
            _ => false,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewRoom {
    #[serde(default)]
    evaluation: bool,
    room_id: String,
    device_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RoomStatus<'a> {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    evaluation: bool,
    room_id: &'a str,
    device_id: &'a str,
    connected: bool,
    tap_supported: bool,
    swipe_supported: bool,
    global_actions_supported: bool,
    video_clock_supported: bool,
    media_moq_supported: bool,
    media_datagram_supported: bool,
    drag_datagram_supported: bool,
    snapshot_supported: bool,
    video_supported: bool,
    audio_supported: bool,
    api_base: String,
    guide_url: String,
    openapi_url: String,
    authentication_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    instance_id: Option<&'a str>,
}

impl Room {
    fn status<'a>(&'a self, room_id: &'a str) -> RoomStatus<'a> {
        let api_base = format!("/api/v1/remote-control/rooms/{room_id}");
        RoomStatus {
            evaluation: self.evaluation,
            room_id,
            device_id: &self.device_id,
            connected: self.link.is_some(),
            tap_supported: self.link.as_ref().is_some_and(|link| link.actions.tap),
            swipe_supported: self.link.as_ref().is_some_and(|link| link.actions.swipe),
            global_actions_supported: self.link.as_ref().is_some_and(|link| link.actions.global),
            video_clock_supported: self.link.as_ref().is_some_and(|link| link.clock.is_some()),
            media_moq_supported: self.link.is_some(),
            media_datagram_supported: self.link.as_ref().is_some_and(|link|link.media.supports_packets()),
            drag_datagram_supported: self.link.as_ref().is_some_and(|link| link.drag.is_some()),
            snapshot_supported: self
                .link
                .as_ref()
                .is_some_and(|link| link.snapshots.is_some()),
            video_supported: self
                .link
                .as_ref()
                .is_some_and(|link| link.media.has(media::Kind::Video)),
            audio_supported: self
                .link
                .as_ref()
                .is_some_and(|link| link.media.has(media::Kind::Audio)),
            guide_url: format!("{api_base}/guide"),
            openapi_url: format!("{api_base}/openapi.yaml"),
            api_base,
            authentication_required: true,
            instance_id: self.link.as_ref().map(|link| link.instance.as_str()),
        }
    }
}

impl RemoteControlService {
    fn load(path: PathBuf) -> Result<Self> {
        let rooms: BTreeMap<String, Room> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("parse remote control rooms")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error).context("read remote control rooms"),
        };
        ensure!(
            rooms.len() <= MAX_ROOMS
                && rooms
                    .iter()
                    .all(|(id, room)| valid_id(id) && valid_id(&room.device_id)),
            "invalid remote control room registry"
        );
        Ok(Self {
            path,
            eval_bind: "127.0.0.1:0".parse().unwrap(),
            eval_target: "127.0.0.1:0".parse().unwrap(),
            lab: Mutex::default(),
            device_port: 0,
            viewers: viewer::Tickets::default(),
            contract: guide::Contract::load()?,
            registry: Mutex::new(Registry {
                rooms,
                next_generation: 0,
            }),
        })
    }

    fn router(self: Arc<Self>, auth: Arc<WebAuth>, admin_networks: Vec<IpNet>) -> Router {
        let management = Router::new()
            .route(
                "/api/v1/remote-control/rooms",
                get(list_rooms).post(create_room),
            )
            .route("/api/v1/remote-control/rooms/{room}", delete(delete_room))
            .route_layer(middleware::from_fn_with_state(
                Arc::new(RoomManagement {
                    auth,
                    admin_networks,
                }),
                require_admin,
            ));
        Router::new()
            .route("/api/v1/remote-control/rooms/{room}/evaluation", get(evaluation::status).post(evaluation::reserve))
            .route("/api/v1/remote-control/rooms/{room}/evaluation/{run}", post(evaluation::begin).delete(evaluation::finish))
            .route("/api/v1/remote-control/rooms/{room}/status", get(status))
            .route(
                "/api/v1/remote-control/rooms/{room}/media/ticket",
                post(viewer::issue),
            )
            .route("/api/v1/remote-control/rooms/{room}/media/keyframe",post(datagrams::request_key))
            .route(
                "/api/v1/remote-control/rooms/{room}/control/ticket",
                post(drag::issue),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/clock",
                post(clock::probe),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/guide",
                get(guide::markdown),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/openapi.yaml",
                get(guide::yaml),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/openapi.json",
                get(guide::json),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/screen/latest.jpg",
                get(snapshot::latest),
            )
            .route("/api/v1/remote-control/rooms/{room}/actions/tap", post(tap))
            .route(
                "/api/v1/remote-control/rooms/{room}/actions/swipe",
                post(swipe),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/actions/global",
                post(global),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/screen/video",
                get(media::video),
            )
            .route(
                "/api/v1/remote-control/rooms/{room}/screen/audio",
                get(media::audio),
            )
            .merge(management)
            .route_layer(middleware::from_fn(https_only))
            .layer(DefaultBodyLimit::max(MAX_ACTION_BODY))
            .with_state(self)
    }

    fn persist(&self, rooms: &BTreeMap<String, Room>) -> Result<(), ApiError> {
        crate::atomic_file::write_json(&self.path, rooms).map_err(|error| {
            tracing::error!(%error, "save remote control rooms failed");
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "room_store_failed")
        })
    }

    fn admit(&self, token: &[u8]) -> Option<Admission> {
        if token.len() != 64 {
            return None;
        }
        let hash = token_hash(token);
        let mut registry = self.registry.lock().unwrap();
        let (room, entry) = registry
            .rooms
            .iter()
            .find(|(_, room)| constant_time_eq(&room.device_hash, &hash))?;
        let room = room.clone();
        let evaluation = entry.evaluation;
        registry.next_generation += 1;
        Some(Admission {
            room,
            evaluation,
            eval_addr:None,
            hash,
            generation: registry.next_generation,
        })
    }

    fn activate(&self, who: &Admission, link: Arc<Link>) -> bool {
        let mut registry = self.registry.lock().unwrap();
        let Some(room) = registry.rooms.get_mut(&who.room) else {
            return false;
        };
        if who.generation <= room.last_ready || !constant_time_eq(&room.device_hash, &who.hash) {
            return false;
        }
        if let Some(addr)=who.eval_addr && !self.eval_device_ready(&who.room,addr){return false}
        room.last_ready = who.generation;
        if let Some(old) = room.link.replace(link) {
            old.close.send_replace(true);
        }
        true
    }

    fn deactivate(&self, who: &Admission) {
        let mut registry = self.registry.lock().unwrap();
        if let Some(room) = registry.rooms.get_mut(&who.room)
            && room.last_ready == who.generation
        {
            if let Some(link) = room.link.take() {
                link.close.send_replace(true);
            }
        }
    }

    // Publish or complete an action while its generation still owns the room.
    // A replacement/deletion cannot slip between this check and the operation.
    fn while_current<T>(&self, who: &Admission, f: impl FnOnce() -> T) -> Option<T> {
        let registry = self.registry.lock().unwrap();
        registry
            .rooms
            .get(&who.room)
            .filter(|room| room.last_ready == who.generation && room.link.is_some())
            .map(|_| f())
    }
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn valid_instance(id: &str) -> bool {
    (1..=128).contains(&id.len()) && !id.chars().any(char::is_control)
}

fn token_hash(token: &[u8]) -> TokenHash {
    Sha256::digest(token).into()
}

fn issue_token() -> Result<(String, TokenHash), ApiError> {
    let mut random = [0; 32];
    getrandom::fill(&mut random)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "token_generation_failed"))?;
    let token = hex::encode(random);
    let hash = token_hash(token.as_bytes());
    Ok((token, hash))
}

#[derive(Clone, Copy)]
struct ApiError(StatusCode, &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "code": self.1 }))).into_response()
    }
}

const UNAUTHORIZED: ApiError = ApiError(StatusCode::UNAUTHORIZED, "unauthorized");
const OFFLINE: ApiError = ApiError(StatusCode::SERVICE_UNAVAILABLE, "device_offline");
const BUSY: ApiError = ApiError(StatusCode::TOO_MANY_REQUESTS, "device_busy");
const UNKNOWN: ApiError = ApiError(StatusCode::BAD_GATEWAY, "action_outcome_unknown");
const TIMED_OUT: ApiError = ApiError(StatusCode::GATEWAY_TIMEOUT, "action_outcome_unknown");

async fn https_only(request: Request, next: Next) -> Response {
    let mut response = if request
        .extensions()
        .get::<TransportSecurity>()
        .is_some_and(|transport| transport.secure)
    {
        next.run(request).await
    } else {
        ApiError(StatusCode::FORBIDDEN, "https_required").into_response()
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response.headers_mut().append(
        header::VARY,
        header::HeaderValue::from_static("Authorization"),
    );
    response
}

async fn require_admin(
    State(management): State<Arc<RoomManagement>>,
    request: Request,
    next: Next,
) -> Response {
    if !management.auth.authorized(request.headers()) {
        return UNAUTHORIZED.into_response();
    }
    if !request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| network::trusted(peer.0.ip(), &management.admin_networks))
    {
        return ApiError(StatusCode::FORBIDDEN, "trusted_network_required").into_response();
    }
    next.run(request).await
}

fn authorized_room<'a>(
    rooms: &'a BTreeMap<String, Room>,
    id: &str,
    headers: &HeaderMap,
) -> Result<&'a Room, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && token.len() == 64)
        .map(|(_, token)| token_hash(token.as_bytes()))
        .ok_or(UNAUTHORIZED)?;
    rooms
        .get(id)
        .filter(|room| constant_time_eq(&room.controller_hash, &token))
        .ok_or(UNAUTHORIZED)
}

async fn create_room(
    State(service): State<Arc<RemoteControlService>>,
    Json(request): Json<NewRoom>,
) -> Result<impl IntoResponse, ApiError> {
    if !valid_id(&request.room_id) || !valid_id(&request.device_id) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid_room_or_device"));
    }
    let (device_token, device_hash) = issue_token()?;
    let (controller_token, controller_hash) = issue_token()?;
    let mut registry = service.registry.lock().unwrap();
    if registry.rooms.contains_key(&request.room_id) {
        return Err(ApiError(StatusCode::CONFLICT, "room_exists"));
    }
    if registry.rooms.len() >= MAX_ROOMS {
        return Err(ApiError(StatusCode::CONFLICT, "room_limit_reached"));
    }
    if request.evaluation && registry.rooms.values().any(|r| r.evaluation) {
        return Err(ApiError(StatusCode::CONFLICT, "evaluation_room_exists"));
    }
    let mut rooms = registry.rooms.clone();
    rooms.insert(
        request.room_id.clone(),
        Room {
            evaluation: request.evaluation,
            device_id: request.device_id.clone(),
            device_hash,
            controller_hash,
            last_ready: 0,
            link: None,
        },
    );
    let port = if request.evaluation { service.enable_eval(&request.room_id)? } else { service.device_port };
    if let Err(error) = service.persist(&rooms) {
        if request.evaluation { service.lab.lock().unwrap().take(); }
        return Err(error);
    }
    registry.rooms = rooms;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "roomId": request.room_id,
            "deviceId": request.device_id,
            "devicePort": port,
            "deviceToken": device_token,
            "controllerToken": controller_token,
        })),
    ))
}

async fn list_rooms(State(service): State<Arc<RemoteControlService>>) -> Json<Value> {
    let registry = service.registry.lock().unwrap();
    Json(json!({
        "devicePort": service.device_port,
        "evaluationPort": service.lab.lock().unwrap().as_ref().map(|lab| lab.port),
        "rooms": registry.rooms.iter().map(|(id, room)| room.status(id)).collect::<Vec<_>>()
    }))
}

async fn delete_room(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let mut registry = service.registry.lock().unwrap();
    let mut rooms = registry.rooms.clone();
    let room = rooms
        .remove(&id)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "room_not_found"))?;
    service.persist(&rooms)?;
    registry.rooms = rooms;
    if room.evaluation { service.lab.lock().unwrap().take(); }
    if let Some(link) = room.link {
        link.close.send_replace(true);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn status(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let registry = service.registry.lock().unwrap();
    let room = authorized_room(&registry.rooms, &id, &headers)?;
    Ok(Json(json!(room.status(&id))))
}

async fn tap(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    action(service, id, headers, body, TAP_PATH).await
}

async fn swipe(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    action(service, id, headers, body, SWIPE_PATH).await
}

async fn global(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    action(service, id, headers, body, GLOBAL_PATH).await
}

fn action_timeout(path: &str, body: &Value) -> Result<Duration, ApiError> {
    if path != SWIPE_PATH {
        return Ok(ACTION_TIMEOUT);
    }
    let duration = match body.get("durationMs") {
        None => 300,
        Some(value) => value
            .as_u64()
            .filter(|n| (50..=5000).contains(n))
            .ok_or(ApiError(StatusCode::BAD_REQUEST, "invalid_duration"))?,
    };
    Ok(ACTION_TIMEOUT + Duration::from_millis(duration))
}

async fn action(
    service: Arc<RemoteControlService>,
    id: String,
    headers: HeaderMap,
    body: Value,
    path: &'static str,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (reply, response) = oneshot::channel();
    let deadline;
    {
        let registry = service.registry.lock().unwrap();
        let room = authorized_room(&registry.rooms, &id, &headers)?;
        let link = room.link.as_ref().ok_or(OFFLINE)?;
        if !link.actions.supports(path) {
            return Err(ApiError(
                StatusCode::NOT_IMPLEMENTED,
                "action_not_supported",
            ));
        }
        let request_id = body
            .get("requestId")
            .and_then(Value::as_str)
            .filter(|id| valid_instance(id))
            .ok_or(ApiError(StatusCode::BAD_REQUEST, "invalid_request_id"))?;
        if body.get("instanceId").and_then(Value::as_str) != Some(link.instance.as_str()) {
            return Err(ApiError(StatusCode::CONFLICT, "device_instance_changed"));
        }
        deadline = Instant::now() + action_timeout(path, &body)?;
        let slot = link.slot.clone().try_acquire_owned().map_err(|_| BUSY)?;
        let request_id = request_id.to_owned();
        link.calls
            .try_send(Call {
                request_id,
                path,
                body,
                deadline,
                reply,
                _slot: Some(slot),
            })
            .map_err(|_| OFFLINE)?;
    }
    let reply = tokio::time::timeout_at(deadline, response)
        .await
        .map_err(|_| TIMED_OUT)?
        .map_err(|_| UNKNOWN)??;
    Ok((reply.status, Json(reply.body)))
}

#[cfg(test)]
mod tests;
