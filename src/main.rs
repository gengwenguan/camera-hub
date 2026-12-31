mod ai;
mod aircon;
mod asset_manager;
use camera_hub::atomic_file;
mod auth;
mod backup;
mod benchmark;
mod certificate_edge;
mod certificates;
mod component_manager;
mod config;
mod ddns_control;
mod device_services;
mod events;
mod flv_live;
mod frames;
mod h264_sps;
mod http_proxy;
mod inference_lock;
mod ir;
mod ir_control;
mod live;
mod media;
mod moq_live;
mod mux;
mod ops_alerts;
mod platform;
mod qq;
mod record_file;
#[cfg(feature = "remote-control")]
mod remote_control;
mod settings;
mod setup;
mod state;
mod system;
mod tv_control;
mod voice;
mod voice_config;
mod voice_studio;
mod voice_tts;
mod web;
mod webrtc_live;
mod workers;

use crate::ai::AiService;
use crate::aircon::{
    AirconCommandRequest, AirconError, AirconIntegrationQuery, AirconIntegrationUpdate,
    AirconOperation, AirconService, AirconVerificationUpdate,
};
use crate::asset_manager::AssetManager;
use crate::certificates::{CertificateConfig, CertificateService};
use crate::component_manager::ComponentManager;
use crate::config::Config;
use crate::ddns_control::DdnsControl;
use crate::frames::FrameHub;
use crate::http_proxy::{HttpProxyError, HttpProxyQuery, HttpProxyService, HttpProxyUpdate};
use crate::ir::AcMode;
use crate::ir_control::IrControl;
use crate::media::MediaStore;
use crate::qq::{QqConfigUpdate, QqNotifyError, QqNotifyRequest, QqService};
use crate::settings::{HubSettings, HubSettingsPatch, HubSettingsStore};
use crate::state::{AppServices, AppState, DeviceHeartbeat};
use crate::tv_control::{MAX_APK_BYTES, TvConfig, TvControlService};
use crate::voice::{VoiceRevisionConflict, VoiceService};
use crate::voice_config::{VoiceConfig, VoiceTestRequest};
use crate::voice_studio::{VoiceStudio, VoiceStudioError};
use crate::voice_tts::{
    VoiceReferenceUpload, VoiceStudioReferenceRequest, VoiceStudioSynthesizeRequest,
};
use anyhow::{Context, Result, bail};
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router, middleware};
use camera_hub::ddns::{DdnsConfigUpdate, DdnsPreviewRequest};
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::io::ReaderStream;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[derive(Deserialize)]
struct VoiceStudioSettingsUpdate {
    enabled: bool,
}

#[derive(Deserialize)]
struct ComponentAutostartUpdate {
    enabled: bool,
}

#[derive(Default, Deserialize)]
struct EventsQuery {
    #[serde(default = "default_events_limit")]
    limit: usize,
}

fn default_events_limit() -> usize {
    100
}

async fn list_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<EventsQuery>,
) -> Json<Value> {
    Json(json!({ "events": state.events.recent(query.limit) }))
}

async fn clear_events(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    state
        .events
        .clear()
        .map_err(|error| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")))?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Default, Deserialize)]
struct BackupExportQuery {
    #[serde(default)]
    include_secrets: bool,
}

async fn export_config_backup(
    State(state): State<Arc<AppState>>,
    Query(query): Query<BackupExportQuery>,
) -> Result<Response, ApiError> {
    let config = state.config.clone();
    let include_secrets = query.include_secrets;
    let bundle =
        tokio::task::spawn_blocking(move || backup::export_backup(&config, include_secrets))
            .await
            .map_err(|error| {
                ApiError::status(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
            })?
            .map_err(|error| {
                ApiError::status(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
            })?;
    let body = serde_json::to_vec_pretty(&bundle).map_err(|error| {
        ApiError::status(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    })?;
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .header(CACHE_CONTROL, "no-store")
        .header(
            HeaderName::from_static("content-disposition"),
            "attachment; filename=\"camera-hub-backup.json\"",
        )
        .body(Body::from(body))
        .map_err(|error| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")))
}

async fn import_config_backup(
    State(state): State<Arc<AppState>>,
    Json(bundle): Json<backup::ConfigBackupBundle>,
) -> Result<Json<backup::BackupImportReport>, ApiError> {
    let config = state.config.clone();
    let report = tokio::task::spawn_blocking(move || backup::import_backup(&config, &bundle))
        .await
        .map_err(|error| {
            ApiError::status(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
        })?
        .map_err(|error| ApiError::status(StatusCode::BAD_REQUEST, format!("{error:#}")))?;
    Ok(Json(report))
}

#[tokio::main]
async fn main() -> Result<()> {
    let arguments = std::env::args_os().collect::<Vec<_>>();
    #[cfg(feature = "android-app")]
    {
        let command = arguments.get(1).and_then(|value| value.to_str());
        platform::android::initialize(matches!(command, None | Some("server")))?;
        if command == Some("android-capture") {
            return platform::android::run_capture(&arguments);
        }
    }
    if arguments.get(1).and_then(|value| value.to_str()) == Some("setup") {
        let setup_arguments = std::iter::once(OsString::from("camera-hub setup"))
            .chain(arguments.iter().skip(2).cloned())
            .collect();
        return setup::run(setup_arguments);
    }
    if arguments.get(1).and_then(|value| value.to_str()) == Some("worker") {
        return run_worker_command(&arguments).await;
    }
    let server_arguments = if arguments.get(1).and_then(|value| value.to_str()) == Some("server") {
        std::iter::once(arguments[0].clone())
            .chain(arguments.iter().skip(2).cloned())
            .collect()
    } else {
        arguments
    };
    run_server(server_arguments).await
}

async fn run_worker_command(arguments: &[OsString]) -> Result<()> {
    let role = arguments
        .get(2)
        .and_then(|value| value.to_str())
        .ok_or_else(|| anyhow::anyhow!("usage: camera-hub worker [tts|voice|ddns|ir] [options]"))?;
    let worker_arguments = std::iter::once(OsString::from(format!("camera-hub worker {role}")))
        .chain(arguments.iter().skip(3).cloned())
        .collect::<Vec<_>>();
    match role {
        "ddns" => workers::ddns::run(worker_arguments).await,
        "ir" => workers::ir::run(worker_arguments).await,
        #[cfg(feature = "voice-workers")]
        "tts" => workers::tts::run(worker_arguments).await,
        #[cfg(feature = "voice-workers")]
        "voice" => workers::voice::run(worker_arguments).await,
        #[cfg(not(feature = "voice-workers"))]
        "tts" | "voice" => {
            bail!("worker {role} is unavailable; rebuild camera-hub with --features voice-workers")
        }
        _ => bail!("unknown camera-hub worker: {role}"),
    }
}

async fn run_server(arguments: Vec<OsString>) -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("camera_hub=info")),
        )
        .init();

    let mut config = Config::parse_from(arguments).normalize();
    backup::recover_interrupted_restore(&config)?;
    let web_auth = Arc::new(
        auth::WebAuth::load(
            config.web_username.clone(),
            config.web_password.clone(),
            &config.auth_session_file,
        )?
        .with_device_tokens(&config.device_link_tokens)?,
    );
    config.moq_auth_token = web_auth.moq_token().to_owned();
    let settings = Arc::new(HubSettingsStore::load(
        config.settings_file.clone(),
        HubSettings::from_config(&config),
    )?);
    let media = Arc::new(MediaStore::new(config.data_dir.clone(), settings.clone())?);
    let frames = Arc::new(FrameHub::default());
    let system = Arc::new(system::SystemMonitor::new(config.data_dir.clone()));
    let events = events::EventTimeline::load(config.settings_file.with_file_name("events.json"));
    let running_marker = config.settings_file.with_file_name("running.marker");
    let unexpected_restart = ops_alerts::mark_server_start(&running_marker);
    let ai = AiService::start(&config, settings.clone(), frames.clone(), system.clone())?;
    let qq = QqService::start(&config)?;
    let ddns = Arc::new(DdnsControl::load(
        config.ddns_config_file.clone(),
        config.ddns_status_file.clone(),
    )?);
    let certificates = CertificateService::load(&config, ddns.clone()).await?;
    let voice = Arc::new(VoiceService::load(&config)?);
    let components = ComponentManager::start(&config)?;
    let ir = Arc::new(IrControl::new(&config)?);
    let aircon = AirconService::start(&config, ir.clone())?;
    let http_proxy = HttpProxyService::start(&config)?;
    let tv_control = TvControlService::start(&config)?;
    let assets = AssetManager::new(&config, components.clone())?;
    let voice_studio = Arc::new(VoiceStudio::new(&config)?);
    let state = Arc::new(AppState::new(
        config.clone(),
        AppServices {
            settings,
            media: media.clone(),
            ai: ai.clone(),
            qq,
            ddns,
            certificates: certificates.clone(),
            ir,
            aircon,
            http_proxy,
            tv_control,
            assets,
            components,
            voice,
            voice_studio,
            frames,
            system,
            events,
        },
    ));
    spawn_cleaner(media, ai);

    let device_app = Router::new()
        .route("/api/v1/device-services/info", get(device_service_info))
        .route("/api/v1/device-services/sync", post(device_service_sync))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_certificate_token,
        ));
    let app = Router::new()
        .route("/login", get(auth::login_page))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/", get(web::index))
        .route("/phone-control", get(web::phone_control))
        .route("/phone-control.js", get(web::phone_control_app))
        .route("/phone-control.css", get(web::phone_control_style))
        .route("/phone-control.webmanifest", get(web::phone_control_manifest))
        .route("/phone-stream.js", get(web::phone_stream))
        .route("/generated/relay-moq.js", get(web::relay_moq))
        .route("/app.js", get(web::app))
        .route("/voice-studio", get(voice_studio_page))
        .route("/voice-studio.js", get(web::voice_studio_app))
        .route("/voice-studio.css", get(web::voice_studio_style))
        .route("/generated/flv-player.js", get(web::flv_player))
        .route("/generated/moq-player.js", get(web::moq_player))
        .route("/generated/evaluation.js", get(web::evaluation))
        .route("/style.css", get(web::style))
        .route("/favicon.svg", get(web::favicon))
        .route("/favicon.ico", get(web::favicon))
        .route("/.well-known/acme-challenge/{token}", get(acme_challenge))
        .route("/certificate.sha256", get(moq_certificate))
        .route(
            "/records/{device_id}/{date}/{*name}",
            get(record_file::record),
        )
        .route("/health", get(health))
        .route("/api/v1/info", get(info))
        .route(
            "/api/v1/settings",
            get(hub_settings).put(update_hub_settings),
        )
        .route("/api/v1/ai/status", get(ai_status))
        .route("/api/v1/qq", get(qq_overview).put(update_qq))
        .route("/api/v1/qq/push-token", post(rotate_qq_push_token))
        .route("/api/v1/qq/test", post(test_qq))
        .route("/api/v1/ddns", get(ddns_overview).put(update_ddns))
        .route("/api/v1/ddns/preview", post(preview_ddns))
        .route("/api/v1/ddns/reconcile", post(reconcile_ddns))
        .route(
            "/api/v1/certificates",
            get(certificates_overview).put(update_certificates),
        )
        .route("/api/v1/certificates/check", post(check_certificates))
        .route("/api/v1/device-services", get(device_services_overview))
        .route(
            "/api/v1/device-services/token",
            post(reset_certificate_token),
        )
        .route(
            "/api/v1/device-services/manage",
            post(manage_device_service),
        )
        .route("/api/v1/integrations/qq/notify", post(qq_notify_external))
        .route(
            "/api/v1/integrations/aircon/command",
            get(aircon_command_external_query).post(aircon_command_external_json),
        )
        .route(
            "/api/v1/integrations/http-proxy/fetch",
            get(http_proxy_external),
        )
        .route(
            "/api/v1/integrations/http-proxy/request",
            get(http_proxy_external)
                .post(http_proxy_external)
                .put(http_proxy_external)
                .patch(http_proxy_external)
                .delete(http_proxy_external)
                .head(http_proxy_external),
        )
        .route(
            "/api/v1/http-proxy",
            get(http_proxy_overview).put(update_http_proxy),
        )
        .route("/api/v1/http-proxy/token", post(rotate_http_proxy_token))
        .route("/api/v1/tv", get(tv_overview).put(update_tv))
        .route("/api/v1/tv/check", post(check_tv))
        .route(
            "/api/v1/tv/apk",
            post(upload_tv_apk).layer(DefaultBodyLimit::max(MAX_APK_BYTES)),
        )
        .route("/api/v1/voice", get(voice_overview).put(update_voice))
        .route("/api/v1/voice/test", post(test_voice))
        .route("/api/v1/voice/transcribe", post(transcribe_voice))
        .route("/api/v1/ir", get(ir_overview))
        .route("/api/v1/ir/actions/{action}", post(send_ir_action))
        .route(
            "/api/v1/internal/voice/aircon/{action}",
            post(send_local_voice_aircon),
        )
        .route("/api/v1/aircon/commands", post(send_aircon_command))
        .route(
            "/api/v1/aircon/verification",
            put(update_aircon_verification),
        )
        .route("/api/v1/aircon/integration", put(update_aircon_integration))
        .route(
            "/api/v1/aircon/integration-token",
            post(rotate_aircon_token),
        )
        .route("/api/v1/assets", get(assets_overview))
        .route("/api/v1/assets/{asset}/install", post(install_asset))
        .route("/api/v1/components", get(components_overview))
        .route(
            "/api/v1/components/{component}/{action}",
            post(control_component).put(update_component_autostart),
        )
        .route(
            "/api/v1/voice/reference",
            put(enroll_voice_reference).delete(delete_voice_reference),
        )
        .route(
            "/api/v1/voice-studio/settings",
            put(update_voice_studio_settings),
        )
        .route(
            "/api/v1/public/voice-studio/session",
            post(create_voice_studio_session),
        )
        .route(
            "/api/v1/public/voice-studio/reference",
            put(enroll_voice_studio_reference),
        )
        .route(
            "/api/v1/public/voice-studio/synthesize",
            post(synthesize_voice_studio),
        )
        .route("/api/v1/system/status", get(system_status))
        .route("/api/v1/events", get(list_events).delete(clear_events))
        .route("/api/v1/backup/export", get(export_config_backup))
        .route("/api/v1/backup/import", post(import_config_backup))
        .route("/api/v1/moq/status", get(moq_status))
        .route(
            "/api/v1/benchmark/{session_id}",
            get(benchmark_status).delete(stop_benchmark),
        )
        .route("/api/v1/devices", get(devices))
        .route("/api/v1/devices/{device_id}/link", get(device_link))
        .route("/api/v1/devices/{device_id}/live", get(live_stream))
        .route("/api/v1/devices/{device_id}/live.flv", get(flv_stream))
        .route(
            "/api/v1/devices/{device_id}/webrtc/offer",
            post(relay_webrtc_offer).delete(close_relay_webrtc),
        )
        .route(
            "/api/v1/devices/{device_id}/photos",
            get(ai_photos).delete(delete_ai_photos),
        )
        .route(
            "/api/v1/devices/{device_id}/photos/delete",
            post(delete_selected_ai_photos),
        )
        .route(
            "/api/v1/devices/{device_id}/photos/{name}",
            delete(delete_ai_photo),
        )
        .route("/photos/{device_id}/{name}", get(view_ai_photo))
        .route("/api/v1/media/status", get(media_status))
        .route("/api/v1/devices/{device_id}/records/days", get(record_days))
        .route(
            "/api/v1/devices/{device_id}/records/{date}",
            get(recordings),
        )
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::DELETE,
                    Method::OPTIONS,
                ])
                .allow_headers([AUTHORIZATION, CONTENT_TYPE]),
        )
        .layer(TraceLayer::new_for_http())
        .layer(middleware::from_fn(auth::require_auth))
        .layer(Extension(web_auth.clone()))
        .merge(device_app)
        .with_state(state.clone());

    let certificate_task = certificates.spawn();
    #[cfg(not(feature = "remote-control"))]
    if config.remote_control_bind.is_some() {
        tracing::warn!("remote control needs a Hub build with --features remote-control");
    }
    #[cfg(feature = "remote-control")]
    let (app, remote_control_task, phone_probe) = if let Some(bind) = config.remote_control_bind {
        match remote_control::start(&config, bind, certificates.clone(), web_auth).await {
            Ok((routes, task, probe)) => (app.merge(routes), Some(task), Some(probe)),
            Err(error) => {
                error!(%error, %bind, "remote control unavailable");
                (app, None, None)
            }
        }
    } else {
        (app, None, None)
    };
    #[cfg(not(feature = "remote-control"))]
    let phone_probe: Option<ops_alerts::PhoneHealthProbe> = None;
    let ops_alert_task = ops_alerts::spawn(state.clone(), phone_probe, unexpected_restart);
    let bind = config.tls_bind;
    let tls_app = app.clone().layer(Extension(auth::TransportSecurity {
        secure: true,
        tls_available: true,
        tls_port: config.tls_bind.port(),
    }));
    let tls_task = tokio::spawn(async move {
        let tls = loop {
            if let Some(tls) = certificates.tls_config().await {
                break tls;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        info!(%bind, "camera-hub HTTPS started");
        let acceptor = axum_server::tls_rustls::RustlsAcceptor::new(tls)
            .acceptor(certificates::ValidCertificateAcceptor(certificates));
        if let Err(error) = axum_server::Server::bind(bind).acceptor(acceptor)
            .serve(tls_app.into_make_service_with_connect_info::<SocketAddr>())
            .await
        {
            error!(%error, %bind, "camera-hub HTTPS stopped");
        }
    });
    let listener = TcpListener::bind(config.bind)
        .await
        .with_context(|| format!("bind camera-hub on {}", config.bind))?;
    info!(
        bind = %config.bind,
        data_dir = %config.data_dir.display(),
        "camera-hub started"
    );
    let serve_result = axum::serve(
        listener,
        app.layer(middleware::from_fn_with_state(
            state.clone(),
            http_transport,
        ))
        .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    state.components.shutdown().await;
    ops_alert_task.abort();
    certificate_task.abort();
    tls_task.abort();
    #[cfg(feature = "remote-control")]
    if let Some(task) = remote_control_task {
        task.abort();
    }
    ops_alerts::clear_server_marker(&running_marker);
    serve_result.context("serve camera-hub")?;
    Ok(())
}

async fn http_transport(
    State(state): State<Arc<AppState>>,
    mut request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    request.extensions_mut().insert(auth::TransportSecurity {
        secure: false,
        tls_available: state.certificates.tls_config().await.is_some(),
        tls_port: state.config.tls_bind.port(),
    });
    next.run(request).await
}

async fn health(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({
        "ok": true,
        "service": "camera-hub",
        "uptime_seconds": state.uptime_seconds()
    }))
}

async fn info(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, ApiError> {
    let settings = state.settings.current();
    Ok(Json(json!({
        "service": "camera-hub",
        "data_dir": state.config.data_dir,
        "segment_seconds": settings.segment_seconds,
        "max_bytes": settings.max_bytes,
        "retain_days": settings.retain_days,
        "record_enabled": settings.record_enabled,
    })))
}

async fn devices(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(json!({
        "devices": state.devices().await,
        "frame_links": state.frames.statuses()
    })))
}

#[derive(Default, Deserialize)]
struct DeviceLinkQuery {
    #[serde(default)]
    token: String,
}

async fn device_link(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<Arc<auth::WebAuth>>,
    Path(device_id): Path<String>,
    Query(query): Query<DeviceLinkQuery>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    websocket: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    validate_device_id(&device_id)?;
    let local_prefixes = if auth.has_device_tokens() {
        Vec::new()
    } else {
        auth::local_global_v6_prefixes()
    };
    if !auth.can_authorize_device_link(&headers, &device_id, &query.token, remote.ip(), &local_prefixes) {
        return Err(ApiError::status(
            StatusCode::UNAUTHORIZED,
            "unauthorized device link",
        ));
    }
    if !state.has_device(&device_id).await && state.device_count().await >= 16 {
        return Err(ApiError::status(
            StatusCode::TOO_MANY_REQUESTS,
            "device limit reached",
        ));
    }
    if !auth.has_device_tokens() && !auth.authorized(&headers) {
        tracing::debug!(
            device_id,
            %remote,
            "device link admitted via trusted LAN/prefix policy; configure CAMERA_HUB_DEVICE_LINK_TOKENS for explicit auth"
        );
    }
    let photos_allowed = auth.can_read_device_photos(&headers, &device_id, &query.token);
    Ok(websocket
        .max_message_size(2 * 1024 * 1024)
        .on_upgrade(move |socket| {
            serve_device_link(socket, state, device_id, remote, photos_allowed)
        })
        .into_response())
}

async fn serve_device_link(
    mut socket: WebSocket,
    state: Arc<AppState>,
    device_id: String,
    remote: SocketAddr,
    photos_allowed: bool,
) {
    let generation = state.begin_link(&device_id).await;
    let mut certificate_commands = state.certificates.links.register(&device_id, generation);
    state.frames.reset_clock_sync(&device_id);
    let mut photo_cursor = String::new();
    let mut last_snapshot_seq = state.ai.snapshot_seq();
    let mut photo_interval = tokio::time::interval(Duration::from_secs(1));
    let mut clock_interval = tokio::time::interval(Duration::from_secs(2));
    clock_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    photo_interval.tick().await;
    loop {
        if !state.link_is_current(&device_id, generation).await {
            info!(device_id, generation, "superseded device link closed");
            break;
        }
        tokio::select! {
            message = socket.recv() => {
                let Some(Ok(message)) = message else { break };
                let result = match message {
                    Message::Text(text) => {
                        if !state.link_is_current(&device_id, generation).await {
                            break;
                        }
                        if let Ok(value) = serde_json::from_str::<Value>(text.as_str()) {
                            if state.certificates.links.control(&device_id, generation, &value) {
                                state.certificates.request_check(false);
                            }
                        }
                        handle_device_control(
                            &state,
                            &device_id,
                            remote,
                            &mut photo_cursor,
                            text.as_str(),
                            crate::frames::epoch_us(),
                        ).await
                    }
                    Message::Binary(data) => {
                        if !state.link_is_current(&device_id, generation).await {
                            break;
                        }
                        handle_device_packet(&state, &device_id, &data).await
                    }
                    Message::Ping(data) => socket.send(Message::Pong(data)).await.map_err(Into::into),
                    Message::Close(_) => break,
                    _ => Ok(()),
                };
                if result.is_err() {
                    break;
                }
            }
            Some(command) = certificate_commands.recv() => {
                if !state.link_is_current(&device_id, generation).await {
                    break;
                }
                if socket.send(Message::Text(command.into())).await.is_err() {
                    break;
                }
            }
            _ = photo_interval.tick(), if photos_allowed => {
                let current_seq = state.ai.snapshot_seq();
                if !photo_cursor.is_empty() && current_seq == last_snapshot_seq {
                    continue;
                }
                last_snapshot_seq = current_seq;
                let root = state.config.data_dir.join(&device_id).join("snapshot");
                let after = photo_cursor.clone();
                let name = tokio::task::spawn_blocking(move || next_snapshot_name(&root, &after))
                    .await
                    .ok()
                    .flatten();
                if let Some(name) = name {
                    if let Some(path) = snapshot_path(&state.config.data_dir, &device_id, &name) {
                        if let Ok(jpeg) = tokio::fs::read(path).await {
                            if let Ok(packet) = encode_photo_packet(&name, &jpeg) {
                                if socket.send(Message::Binary(packet.into())).await.is_err() {
                                    break;
                                }
                                photo_cursor = name;
                            }
                        }
                    }
                }
            }
            _ = clock_interval.tick() => {
                let server_send_epoch_us = crate::frames::epoch_us();
                let request = json!({
                    "type": "clock_sync_request",
                    "server_send_epoch_us": server_send_epoch_us,
                });
                if socket.send(Message::Text(request.to_string().into())).await.is_err() {
                    break;
                }
            }
        }
    }
    state.certificates.links.disconnect(&device_id, generation);
}

async fn handle_device_control(
    state: &AppState,
    device_id: &str,
    remote: SocketAddr,
    photo_cursor: &mut String,
    text: &str,
    server_receive_epoch_us: i64,
) -> Result<()> {
    let value = serde_json::from_str::<serde_json::Value>(text)?;
    match value.get("type").and_then(|value| value.as_str()) {
        Some("hello") => {
            let heartbeat = DeviceHeartbeat {
                firmware: value
                    .get("firmware")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                ipv6: value
                    .get("ipv6")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned(),
            };
            if let Some(last_photo) = value
                .get("last_photo")
                .and_then(|value| value.as_str())
                .filter(|name| name.is_empty() || valid_snapshot_name(name))
            {
                photo_cursor.clear();
                photo_cursor.push_str(last_photo);
            }
            state.heartbeat(device_id, heartbeat, remote).await;
        }
        Some("clock_sync_response") => {
            let number = |name: &str| value.get(name).and_then(|value| value.as_i64());
            if let (Some(server_send), Some(source_receive), Some(source_send)) = (
                number("server_send_epoch_us"),
                number("source_receive_epoch_us"),
                number("source_send_epoch_us"),
            ) {
                state.frames.update_clock_sync(
                    device_id,
                    server_send,
                    source_receive,
                    source_send,
                    server_receive_epoch_us,
                );
            }
        }
        _ => {}
    }
    Ok(())
}

async fn handle_device_packet(state: &AppState, device_id: &str, data: &[u8]) -> Result<()> {
    let (kind, flags, sequence, pts_us, capture_epoch_us, payload) = decode_link_packet(data)?;
    if !matches!(kind, 1 | 2) {
        anyhow::bail!("unsupported frame kind {kind}");
    }
    state.frames.push(
        device_id,
        kind,
        sequence,
        pts_us,
        capture_epoch_us,
        flags & 1 != 0,
        Arc::from(payload),
    );
    state.muxers.ensure(device_id).await;
    state.moq.ensure(device_id).await;
    Ok(())
}

fn decode_link_packet(data: &[u8]) -> Result<(u8, u16, u32, i64, Option<i64>, &[u8])> {
    if data.len() < 24 || &data[..4] != b"CHP1" || !matches!(data[5], 1 | 2) {
        anyhow::bail!("invalid frame link packet");
    }
    let version = data[5];
    let header_len = if version == 2 { 32 } else { 24 };
    if data.len() < header_len {
        anyhow::bail!("short frame link packet");
    }
    let flags = u16::from_be_bytes([data[6], data[7]]);
    let sequence = u32::from_be_bytes(data[8..12].try_into()?);
    let pts_us = i64::from_be_bytes(data[12..20].try_into()?);
    let length = u32::from_be_bytes(data[20..24].try_into()?) as usize;
    if data.len() != header_len + length {
        anyhow::bail!("invalid frame link payload length");
    }
    let capture_epoch_us = (version == 2)
        .then(|| i64::from_be_bytes(data[24..32].try_into().expect("v2 header length checked")));
    Ok((
        data[4],
        flags,
        sequence,
        pts_us,
        capture_epoch_us,
        &data[header_len..],
    ))
}

fn encode_photo_packet(name: &str, jpeg: &[u8]) -> Result<Vec<u8>> {
    let name_len = u16::try_from(name.len())?;
    let payload_len = 2usize + name.len() + jpeg.len();
    let mut output = Vec::with_capacity(24 + payload_len);
    output.extend_from_slice(b"CHP1");
    output.push(0x81);
    output.push(1);
    output.extend_from_slice(&0u16.to_be_bytes());
    output.extend_from_slice(&0u32.to_be_bytes());
    output.extend_from_slice(&0i64.to_be_bytes());
    output.extend_from_slice(&(payload_len as u32).to_be_bytes());
    output.extend_from_slice(&name_len.to_be_bytes());
    output.extend_from_slice(name.as_bytes());
    output.extend_from_slice(jpeg);
    Ok(output)
}

#[derive(Default, Deserialize)]
struct BenchmarkStreamQuery {
    benchmark: Option<String>,
}

async fn live_stream(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(query): Query<BenchmarkStreamQuery>,
    websocket: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    validate_device_id(&device_id)?;
    let subscription = state
        .live
        .subscribe(&device_id)
        .ok_or_else(|| ApiError::status(StatusCode::NOT_FOUND, "live stream is not initialized"))?;
    Ok(websocket
        .max_message_size(2 * 1024 * 1024)
        .on_upgrade(move |socket| {
            serve_live(
                socket,
                subscription,
                state.benchmark.clone(),
                query.benchmark,
            )
        })
        .into_response())
}

async fn flv_stream(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(query): Query<BenchmarkStreamQuery>,
) -> Result<Response, ApiError> {
    validate_device_id(&device_id)?;
    let subscription = state.frames.subscribe(&device_id).ok_or_else(|| {
        ApiError::status(StatusCode::NOT_FOUND, "device frame stream is not ready")
    })?;
    let output = state
        .flv
        .open(&device_id, subscription, query.benchmark)
        .await
        .map_err(|error| {
            ApiError::status(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("start HTTP-FLV stream: {error:#}"),
            )
        })?;
    let mut response = Response::new(Body::from_stream(ReaderStream::new(output.stream)));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("video/x-flv"));
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate"),
    );
    response.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct WebRtcOffer {
    sdp: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    benchmark: Option<String>,
}

async fn relay_webrtc_offer(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(offer): Json<WebRtcOffer>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_device_id(&device_id)?;
    let answer = state
        .webrtc
        .answer(&device_id, offer.sdp, offer.benchmark, offer.session_id)
        .await?;
    Ok(Json(
        json!({"sdp":answer.sdp, "session_id":answer.session_id}),
    ))
}

#[derive(Deserialize)]
struct WebRtcCloseQuery {
    session_id: String,
}

async fn close_relay_webrtc(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Query(query): Query<WebRtcCloseQuery>,
) -> Result<StatusCode, ApiError> {
    validate_device_id(&device_id)?;
    state.webrtc.close(&device_id, &query.session_id).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn serve_live(
    mut socket: WebSocket,
    mut subscription: crate::live::LiveSubscription,
    benchmark: Arc<crate::benchmark::BenchmarkRegistry>,
    benchmark_id: Option<String>,
) {
    if socket
        .send(Message::Binary(Bytes::copy_from_slice(&subscription.init)))
        .await
        .is_err()
    {
        return;
    }
    loop {
        match subscription.receiver.recv().await {
            Ok(fragment) => {
                if let (Some(session_id), Some(anchor)) =
                    (benchmark_id.as_deref(), fragment.anchor.clone())
                {
                    benchmark.set_anchor_value(session_id, "mse", anchor);
                }
                if socket
                    .send(Message::Binary(Bytes::copy_from_slice(&fragment.data)))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}

#[derive(Deserialize)]
struct BenchmarkStatusQuery {
    device_id: String,
    after: Option<u32>,
}

async fn benchmark_status(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Query(query): Query<BenchmarkStatusQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !crate::benchmark::valid_session_id(&session_id) {
        return Err(ApiError::status(
            StatusCode::BAD_REQUEST,
            "invalid benchmark session id",
        ));
    }
    validate_device_id(&query.device_id)?;
    Ok(Json(json!({
        "session_id": session_id,
        "device_id": query.device_id,
        "server_epoch_us": crate::frames::epoch_us(),
        "source_clock": state.frames.clock_sync(&query.device_id),
        "anchors": state.benchmark.anchors(&session_id),
        "frames": state.frames.video_clock(&query.device_id, query.after),
    })))
}

async fn stop_benchmark(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> StatusCode {
    state.benchmark.remove(&session_id);
    StatusCode::NO_CONTENT
}

#[derive(Serialize)]
struct AiPhotoInfo {
    name: String,
    size: u64,
    modified_epoch: u64,
}

#[derive(Default, Serialize)]
struct DeletedAiPhotos {
    files: u64,
    bytes: u64,
}

#[derive(Deserialize)]
struct DeleteAiPhotosRequest {
    names: Vec<String>,
}

#[derive(Default, Serialize)]
struct DeletedSelectedAiPhotos {
    deleted: u64,
    bytes: u64,
    missing: u64,
    errors: Vec<String>,
}

async fn ai_photos(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_device_id(&device_id)?;
    let root = state.config.data_dir.join(&device_id).join("snapshot");
    let photos = tokio::task::spawn_blocking(move || list_snapshots(&root))
        .await
        .context("join snapshot list task")?;
    Ok(Json(json!({"device_id":device_id,"photos":photos})))
}

async fn delete_ai_photo(
    State(state): State<Arc<AppState>>,
    Path((device_id, name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    validate_device_id(&device_id)?;
    let path = snapshot_path(&state.config.data_dir, &device_id, &name)
        .ok_or_else(|| ApiError::status(StatusCode::BAD_REQUEST, "invalid snapshot name"))?;
    match tokio::fs::remove_file(&path).await {
        Ok(()) => {
            if let Some(parent) = path.parent() {
                let _ = tokio::fs::remove_dir(parent).await;
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(ApiError::status(
            StatusCode::NOT_FOUND,
            "snapshot not found",
        )),
        Err(error) => Err(error.into()),
    }
}

async fn delete_ai_photos(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_device_id(&device_id)?;
    let root = state.config.data_dir.join(&device_id).join("snapshot");
    let deleted = tokio::task::spawn_blocking(move || clear_snapshots(&root))
        .await
        .context("join snapshot deletion task")??;
    Ok(Json(json!({
        "ok": true,
        "device_id": device_id,
        "deleted": deleted,
    })))
}

async fn delete_selected_ai_photos(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(request): Json<DeleteAiPhotosRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_device_id(&device_id)?;
    if request.names.is_empty() || request.names.len() > 1000 {
        return Err(ApiError::status(
            StatusCode::BAD_REQUEST,
            "photo selection must contain 1 to 1000 names",
        ));
    }
    let mut seen = HashSet::with_capacity(request.names.len());
    let mut photos = Vec::with_capacity(request.names.len());
    for name in request.names {
        if !seen.insert(name.clone()) {
            continue;
        }
        let path = snapshot_path(&state.config.data_dir, &device_id, &name)
            .ok_or_else(|| ApiError::status(StatusCode::BAD_REQUEST, "invalid snapshot name"))?;
        photos.push((name, path));
    }
    let deleted = tokio::task::spawn_blocking(move || delete_selected_snapshots(photos))
        .await
        .context("join selected snapshot deletion task")?;
    Ok(Json(json!({
        "ok": deleted.errors.is_empty(),
        "device_id": device_id,
        "deleted": deleted,
    })))
}

async fn view_ai_photo(
    State(state): State<Arc<AppState>>,
    Path((device_id, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    snapshot_response(&state, &device_id, &name).await
}

async fn snapshot_response(
    state: &AppState,
    device_id: &str,
    name: &str,
) -> Result<Response, ApiError> {
    validate_device_id(&device_id)?;
    let path = snapshot_path(&state.config.data_dir, &device_id, &name)
        .ok_or_else(|| ApiError::status(StatusCode::BAD_REQUEST, "invalid snapshot name"))?;
    let data = tokio::fs::read(path)
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                ApiError::status(StatusCode::NOT_FOUND, "snapshot not found")
            }
            _ => ApiError::from(error),
        })?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "image/jpeg")
        .header(CONTENT_LENGTH, data.len())
        .body(Body::from(data))?)
}

async fn media_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(json!({"devices":state.media.statuses()})))
}

async fn ai_status(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({"ai":state.ai.status()}))
}

async fn qq_overview(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({"qq":state.qq.overview()}))
}

async fn update_qq(
    State(state): State<Arc<AppState>>,
    Json(update): Json<QqConfigUpdate>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.qq.update(update)?;
    Ok(Json(json!({"ok":true,"config":config})))
}

async fn rotate_qq_push_token(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = state.qq.rotate_push_token()?;
    Ok(Json(json!({"ok":true,"token":token})))
}

async fn test_qq(
    State(state): State<Arc<AppState>>,
    Json(request): Json<QqNotifyRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let receipt = state.qq.notify(request).await.map_err(qq_notify_error)?;
    Ok(Json(json!({"ok":true,"delivery":receipt})))
}

async fn ddns_overview(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({"ddns":state.ddns.overview()}))
}

fn require_certificate_https(transport: auth::TransportSecurity) -> Result<(), ApiError> {
    if !transport.secure {
        return Err(ApiError {
            status: StatusCode::UPGRADE_REQUIRED,
            message: "certificate management requires HTTPS".into(),
        });
    }
    Ok(())
}

async fn require_certificate_token(
    State(state): State<Arc<AppState>>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    let secure = request
        .extensions()
        .get::<auth::TransportSecurity>()
        .is_some_and(|transport| transport.secure);
    if !secure {
        return (
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({"error":"https_required"})),
        )
            .into_response();
    }
    let token = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    if !state.certificates.devices.authorized(token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"invalid_certificate_token"})),
        )
            .into_response();
    }
    next.run(request).await
}

async fn device_service_info(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(state.certificates.devices.info(&state.ddns))
}

async fn device_service_sync(
    State(state): State<Arc<AppState>>,
    Json(request): Json<device_services::SyncRequest>,
) -> Response {
    if !state.certificates.device_issuance_enabled() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"certificate_automation_disabled"})),
        )
            .into_response();
    }
    match state
        .certificates
        .devices
        .sync(request, &state.ddns, &state.certificates.local_domain())
    {
        Ok((status, body)) => {
            state.certificates.request_check(false);
            let retry = body["retry_after_seconds"]
                .as_u64()
                .unwrap_or(30)
                .to_string();
            (
                StatusCode::from_u16(status).unwrap(),
                [
                    (CACHE_CONTROL, "no-store"),
                    (axum::http::header::RETRY_AFTER, &retry),
                ],
                Json(body),
            )
                .into_response()
        }
        Err(error) => {
            let message = error.to_string();
            let status = match message.as_str() {
                "service_disabled" => StatusCode::FORBIDDEN,
                "domain_conflict" | "revision_conflict" => StatusCode::CONFLICT,
                "hub_not_configured" => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::BAD_REQUEST,
            };
            (status, Json(json!({"error":message}))).into_response()
        }
    }
}

async fn device_services_overview(
    State(state): State<Arc<AppState>>,
    Extension(transport): Extension<auth::TransportSecurity>,
) -> Result<Response, ApiError> {
    require_certificate_https(transport)?;
    let url = if state.certificates.tls_config().await.is_some() {
        state.certificates.hub_url()
    } else {
        None
    };
    let mut overview = state.certificates.devices.overview(&state.ddns, url);
    overview["automation_enabled"] = json!(state.certificates.device_issuance_enabled());
    overview["ready"] =
        json!(overview["ready"] == true && state.certificates.device_issuance_enabled());
    Ok(([(CACHE_CONTROL, "no-store")], Json(overview)).into_response())
}

async fn reset_certificate_token(
    State(state): State<Arc<AppState>>,
    Extension(transport): Extension<auth::TransportSecurity>,
) -> Result<Json<Value>, ApiError> {
    require_certificate_https(transport)?;
    state.certificates.devices.reset_token()?;
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
struct ManageDeviceService {
    device_id: String,
    service_id: String,
    action: String,
}
async fn manage_device_service(
    State(state): State<Arc<AppState>>,
    Extension(transport): Extension<auth::TransportSecurity>,
    Json(request): Json<ManageDeviceService>,
) -> Result<Json<Value>, ApiError> {
    require_certificate_https(transport)?;
    state.certificates.devices.manage(
        &request.device_id,
        &request.service_id,
        &request.action,
        &state.ddns,
    )?;
    state.certificates.request_check(false);
    Ok(Json(json!({"ok":true})))
}

async fn certificates_overview(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(state.certificates.overview())
}

async fn update_certificates(
    State(state): State<Arc<AppState>>,
    Json(config): Json<CertificateConfig>,
) -> Result<Json<Value>, ApiError> {
    state.certificates.update(config)?;
    Ok(Json(state.certificates.overview()))
}

#[derive(Default, Deserialize)]
struct CertificateCheck {
    #[serde(default)]
    force: bool,
}

async fn check_certificates(
    State(state): State<Arc<AppState>>,
    Json(request): Json<CertificateCheck>,
) -> Json<Value> {
    state.certificates.request_check(request.force);
    Json(json!({"ok": true, "queued": true}))
}

async fn update_ddns(
    State(state): State<Arc<AppState>>,
    Json(update): Json<DdnsConfigUpdate>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.certificates.devices.update_ddns(&state.ddns, update)?;
    state.certificates.configuration_changed();
    Ok(Json(json!({"ok":true,"config":config})))
}

async fn preview_ddns(
    State(state): State<Arc<AppState>>,
    Json(request): Json<DdnsPreviewRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let preview = state.ddns.preview(request)?;
    Ok(Json(json!({"ok":true,"preview":preview})))
}

async fn reconcile_ddns(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let revision = state.ddns.request_reconcile()?;
    Ok(Json(json!({"ok":true,"revision":revision})))
}

async fn qq_notify_external(
    State(state): State<Arc<AppState>>,
    Extension(transport): Extension<auth::TransportSecurity>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !transport.secure && transport.tls_available {
        return Err(ApiError::status(
            StatusCode::UPGRADE_REQUIRED,
            "QQ 推送接口必须使用 HTTPS",
        ));
    }
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !state.qq.verify_push_token(token) {
        return Err(qq_notify_error(QqNotifyError::Unauthorized));
    }
    let request = serde_json::from_slice::<QqNotifyRequest>(&body)
        .map_err(|error| ApiError::status(StatusCode::BAD_REQUEST, error.to_string()))?;
    let receipt = state.qq.notify(request).await.map_err(qq_notify_error)?;
    Ok(Json(json!({"ok":true,"delivery":receipt})))
}

fn qq_notify_error(error: QqNotifyError) -> ApiError {
    let status = match &error {
        QqNotifyError::Invalid(_) => StatusCode::BAD_REQUEST,
        QqNotifyError::Unauthorized => StatusCode::UNAUTHORIZED,
        QqNotifyError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        QqNotifyError::Delivery(_) => StatusCode::BAD_GATEWAY,
    };
    ApiError::status(status, error.to_string())
}

async fn voice_overview(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let (config_path, status_path, events_path) = state.voice.paths();
    let settings = state.settings.current();
    Json(json!({
        "server_epoch": crate::frames::epoch_us().max(0) / 1_000_000,
        "reference_prompt": state.voice.reference_prompt(),
        "config": state.voice.current(),
        "status": state.voice.status(),
        "events": state.voice.events(50),
        "public_studio": {
            "enabled": settings.voice_studio_enabled,
            "url": voice_studio_public_url(&state.config),
            "anonymous": true,
            "session_ttl_hours": 24,
            "profile_retention_hours": 24,
            "reference_seconds": {"min": 3, "max": 20},
            "max_text_chars": 120,
        },
        "paths": {
            "config": config_path,
            "status": status_path,
            "events": events_path,
        }
    }))
}

async fn components_overview(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let voice_status = state.voice.status();
    let components = state.components.overview(&voice_status).await;
    Json(json!({"components":components}))
}

async fn assets_overview(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({"assets":state.assets.overview().await}))
}

async fn ir_overview(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({
        "ir": state.ir.overview().await,
        "aircon": state.aircon.overview(),
    }))
}

async fn send_ir_action(
    State(state): State<Arc<AppState>>,
    Path(action): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let command = match action.as_str() {
        "ac-on" => Some(AirconOperation::Set {
            temperature_c: 26,
            mode: AcMode::Cool,
            eco: true,
        }),
        "ac-cool" | "ac-on-no-eco" => Some(AirconOperation::Set {
            temperature_c: 26,
            mode: AcMode::Cool,
            eco: false,
        }),
        "ac-dry" => Some(AirconOperation::Set {
            temperature_c: 26,
            mode: AcMode::Dry,
            eco: false,
        }),
        "ac-off" => Some(AirconOperation::Off {}),
        _ => None,
    };
    if let Some(command) = command {
        let result = state
            .aircon
            .submit(AirconCommandRequest {
                command,
                request_id: String::new(),
                delay_minutes: None,
                execute_at_epoch: None,
                auto_off_minutes: None,
            })
            .await
            .map_err(aircon_error)?;
        let transmission = result.transmission.clone();
        return Ok(Json(json!({
            "ok": true,
            "transmission": transmission,
            "aircon": result,
        })));
    }
    let transmission =
        state.ir.send(&action).await.map_err(|error| {
            ApiError::status(StatusCode::SERVICE_UNAVAILABLE, error.to_string())
        })?;
    Ok(Json(json!({"ok":true,"transmission":transmission})))
}

#[derive(Deserialize)]
struct LocalVoiceQuery {
    token: String,
}

async fn send_local_voice_aircon(
    State(state): State<Arc<AppState>>,
    Path(action): Path<String>,
    Query(query): Query<LocalVoiceQuery>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let local_peer = remote.ip().is_loopback()
        || (!state.config.bind.ip().is_unspecified() && remote.ip() == state.config.bind.ip());
    if !local_peer || !state.voice.verify_internal_token(&query.token) {
        return Err(ApiError::status(
            StatusCode::UNAUTHORIZED,
            "invalid local voice credential",
        ));
    }
    if !matches!(action.as_str(), "ac-on" | "ac-cool" | "ac-dry" | "ac-off") {
        return Err(ApiError::status(
            StatusCode::BAD_REQUEST,
            "unsupported local aircon action",
        ));
    }
    send_ir_action(State(state), Path(action)).await
}

async fn send_aircon_command(
    State(state): State<Arc<AppState>>,
    Json(request): Json<AirconCommandRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let result = state.aircon.submit(request).await.map_err(aircon_error)?;
    Ok(Json(json!({"ok":true,"result":result})))
}

async fn update_aircon_verification(
    State(state): State<Arc<AppState>>,
    Json(update): Json<AirconVerificationUpdate>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let aircon = state
        .aircon
        .update_verification(update)
        .map_err(aircon_error)?;
    Ok(Json(json!({"ok":true,"aircon":aircon})))
}

async fn update_aircon_integration(
    State(state): State<Arc<AppState>>,
    Json(update): Json<AirconIntegrationUpdate>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let aircon = state
        .aircon
        .update_integration(update)
        .map_err(aircon_error)?;
    Ok(Json(json!({"ok":true,"aircon":aircon})))
}

async fn rotate_aircon_token(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = state.aircon.rotate_token().map_err(aircon_error)?;
    Ok(Json(json!({"ok":true,"token":token})))
}

async fn aircon_command_external_query(
    State(state): State<Arc<AppState>>,
    Extension(transport): Extension<auth::TransportSecurity>,
    Query(query): Query<AirconIntegrationQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_secure_aircon_transport(transport)?;
    require_aircon_integration_enabled(&state.aircon)?;
    if !state.aircon.verify_token(&query.token) {
        return Err(ApiError::status(
            StatusCode::UNAUTHORIZED,
            "invalid aircon integration token",
        ));
    }
    let request = query.into_request().map_err(aircon_error)?;
    let result = state.aircon.submit(request).await.map_err(aircon_error)?;
    Ok(Json(json!({"ok":true,"result":result})))
}

async fn aircon_command_external_json(
    State(state): State<Arc<AppState>>,
    Extension(transport): Extension<auth::TransportSecurity>,
    headers: axum::http::HeaderMap,
    Json(request): Json<AirconCommandRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_secure_aircon_transport(transport)?;
    require_aircon_integration_enabled(&state.aircon)?;
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !state.aircon.verify_token(token) {
        return Err(ApiError::status(
            StatusCode::UNAUTHORIZED,
            "invalid aircon integration token",
        ));
    }
    let result = state.aircon.submit(request).await.map_err(aircon_error)?;
    Ok(Json(json!({"ok":true,"result":result})))
}

fn require_secure_aircon_transport(transport: auth::TransportSecurity) -> Result<(), ApiError> {
    if !transport.secure && transport.tls_available {
        return Err(ApiError::status(
            StatusCode::UPGRADE_REQUIRED,
            "空调集成接口必须使用 HTTPS",
        ));
    }
    Ok(())
}

fn require_aircon_integration_enabled(aircon: &AirconService) -> Result<(), ApiError> {
    if !aircon.integration_enabled() {
        return Err(ApiError::status(
            StatusCode::FORBIDDEN,
            "外部空调接口尚未完成实测并启用",
        ));
    }
    Ok(())
}

fn aircon_error(error: AirconError) -> ApiError {
    let status = match &error {
        AirconError::Invalid(_) => StatusCode::BAD_REQUEST,
        AirconError::NotFound(_) => StatusCode::NOT_FOUND,
        AirconError::Delivery(_) => StatusCode::SERVICE_UNAVAILABLE,
        AirconError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::status(status, error.to_string())
}

async fn http_proxy_overview(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({"http_proxy":state.http_proxy.overview()}))
}

async fn tv_overview(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"tv": state.tv_control.overview().await}))
}

async fn update_tv(
    State(state): State<Arc<AppState>>,
    Json(config): Json<TvConfig>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        json!({"ok": true, "tv": state.tv_control.update(config).await?}),
    ))
}

async fn check_tv(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    state.tv_control.request_check().await?;
    Ok(Json(json!({"ok": true, "message": "已请求检查并恢复"})))
}

async fn upload_tv_apk(
    State(state): State<Arc<AppState>>,
    data: Bytes,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        json!({"ok": true, "tv": state.tv_control.upload_apk(&data).await?}),
    ))
}

async fn update_http_proxy(
    State(state): State<Arc<AppState>>,
    Json(update): Json<HttpProxyUpdate>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let proxy = state.http_proxy.update(update)?;
    Ok(Json(json!({"ok":true,"http_proxy":proxy})))
}

async fn rotate_http_proxy_token(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = state.http_proxy.rotate_token()?;
    Ok(Json(json!({"ok":true,"token":token})))
}

async fn http_proxy_external(
    State(state): State<Arc<AppState>>,
    Extension(transport): Extension<auth::TransportSecurity>,
    Query(query): Query<HttpProxyQuery>,
    method: Method,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_secure_http_proxy_transport(transport)?;
    state
        .http_proxy
        .verify_token(&query.token)
        .map_err(http_proxy_error)?;
    let result = state
        .http_proxy
        .forward(method, &query.url, &headers, body)
        .await
        .map_err(http_proxy_error)?;
    let mut response = Response::builder()
        .status(StatusCode::from_u16(result.status)?)
        .header(CACHE_CONTROL, "no-store")
        .header("content-security-policy", "default-src 'none'; sandbox")
        .header("x-content-type-options", "nosniff")
        .header(CONTENT_LENGTH, result.body.len());
    response = response.header(
        CONTENT_TYPE,
        safe_http_proxy_content_type(result.content_type.as_deref()),
    );
    Ok(response.body(Body::from(result.body))?)
}

fn safe_http_proxy_content_type(value: Option<&str>) -> String {
    let value = value.unwrap_or_default();
    let media_type = value
        .split_once(';')
        .map(|(media_type, _)| media_type)
        .unwrap_or(value)
        .trim()
        .to_ascii_lowercase();
    if media_type == "application/json"
        || media_type.ends_with("+json")
        || matches!(media_type.as_str(), "text/plain" | "text/csv")
    {
        value.to_owned()
    } else {
        "application/octet-stream".to_owned()
    }
}

fn require_secure_http_proxy_transport(transport: auth::TransportSecurity) -> Result<(), ApiError> {
    if !transport.secure && transport.tls_available {
        return Err(ApiError::status(
            StatusCode::UPGRADE_REQUIRED,
            "HTTP 代理集成接口必须使用 HTTPS",
        ));
    }
    Ok(())
}

fn http_proxy_error(error: HttpProxyError) -> ApiError {
    let status = match &error {
        HttpProxyError::Invalid(_) => StatusCode::BAD_REQUEST,
        HttpProxyError::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
        HttpProxyError::Disabled => StatusCode::FORBIDDEN,
        HttpProxyError::Unauthorized => StatusCode::UNAUTHORIZED,
        HttpProxyError::Busy => StatusCode::TOO_MANY_REQUESTS,
        HttpProxyError::RequestTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        HttpProxyError::Upstream(_) | HttpProxyError::TooLarge => StatusCode::BAD_GATEWAY,
    };
    ApiError::status(status, error.to_string())
}

async fn install_asset(
    State(state): State<Arc<AppState>>,
    Path(asset): Path<String>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let status = state
        .assets
        .install(&asset)
        .await
        .map_err(|error| ApiError::status(StatusCode::CONFLICT, error.to_string()))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"ok":true,"asset":status})),
    ))
}

async fn control_component(
    State(state): State<Arc<AppState>>,
    Path((component, action)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !matches!(component.as_str(), "tts" | "voice" | "ddns" | "ir")
        || !matches!(action.as_str(), "start" | "stop" | "restart")
    {
        return Err(ApiError::status(
            StatusCode::BAD_REQUEST,
            "不支持的组件或操作",
        ));
    }
    state
        .components
        .control(&component, &action)
        .await
        .map_err(|error| ApiError::status(StatusCode::SERVICE_UNAVAILABLE, error.to_string()))?;
    let voice_status = state.voice.status();
    let components = state.components.overview(&voice_status).await;
    Ok(Json(json!({"ok":true,"components":components})))
}

async fn update_component_autostart(
    State(state): State<Arc<AppState>>,
    Path((component, action)): Path<(String, String)>,
    Json(update): Json<ComponentAutostartUpdate>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if action != "autostart" {
        return Err(ApiError::status(
            StatusCode::BAD_REQUEST,
            "不支持的组件设置",
        ));
    }
    state
        .components
        .set_autostart(&component, update.enabled)
        .await
        .map_err(|error| ApiError::status(StatusCode::BAD_REQUEST, error.to_string()))?;
    let voice_status = state.voice.status();
    let components = state.components.overview(&voice_status).await;
    Ok(Json(json!({"ok":true,"components":components})))
}

async fn voice_studio_page(
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, ApiError> {
    if !state.settings.current().voice_studio_enabled {
        return Err(ApiError::status(
            StatusCode::NOT_FOUND,
            "公共语音工作室未启用",
        ));
    }
    Ok(web::voice_studio().await)
}

async fn update_voice_studio_settings(
    State(state): State<Arc<AppState>>,
    Json(update): Json<VoiceStudioSettingsUpdate>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let settings = state.settings.update(HubSettingsPatch {
        voice_studio_enabled: Some(update.enabled),
        ..HubSettingsPatch::default()
    })?;
    Ok(Json(json!({
        "ok": true,
        "public_studio": {
            "enabled": settings.voice_studio_enabled,
            "url": voice_studio_public_url(&state.config),
        }
    })))
}

async fn update_voice(
    State(state): State<Arc<AppState>>,
    Json(config): Json<VoiceConfig>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.voice.update(config).map_err(|error| {
        if error.is::<VoiceRevisionConflict>() {
            ApiError::status(StatusCode::CONFLICT, error.to_string())
        } else {
            ApiError::from(error)
        }
    })?;
    Ok(Json(json!({"ok":true,"config":config})))
}

async fn test_voice(
    State(state): State<Arc<AppState>>,
    Json(request): Json<VoiceTestRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    state.voice.queue_test(request)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"ok":true}))))
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct VoiceTranscribeBody {
    window_ms: u64,
}

async fn transcribe_voice(
    State(state): State<Arc<AppState>>,
    body: Option<Json<VoiceTranscribeBody>>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let window_ms = body.map(|Json(body)| body.window_ms).unwrap_or(0);
    let window_ms = if window_ms == 0 { 6_000 } else { window_ms };
    let request = state.voice.queue_transcribe(window_ms)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"ok":true,"window_ms":request.window_ms})),
    ))
}

async fn enroll_voice_reference(
    State(state): State<Arc<AppState>>,
    Json(request): Json<VoiceReferenceUpload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (config, profile) = state.voice.enroll_reference(request).await?;
    Ok(Json(json!({
        "ok": true,
        "config": config,
        "profile": profile,
    })))
}

async fn delete_voice_reference(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.voice.delete_reference().await?;
    Ok(Json(json!({"ok":true,"config":config})))
}

async fn create_voice_studio_session(
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::voice_tts::VoiceStudioSessionResponse>, VoiceStudioError> {
    ensure_voice_studio_enabled(&state)?;
    Ok(Json(state.voice_studio.create_session()?))
}

async fn enroll_voice_studio_reference(
    State(state): State<Arc<AppState>>,
    Json(request): Json<VoiceStudioReferenceRequest>,
) -> Result<Json<crate::voice_tts::TtsProfileResponse>, VoiceStudioError> {
    ensure_voice_studio_enabled(&state)?;
    Ok(Json(state.voice_studio.enroll(request).await?))
}

async fn synthesize_voice_studio(
    State(state): State<Arc<AppState>>,
    Json(request): Json<VoiceStudioSynthesizeRequest>,
) -> Result<Response, VoiceStudioError> {
    ensure_voice_studio_enabled(&state)?;
    let wav = state.voice_studio.synthesize(request).await?;
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static("audio/wav")),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
        ],
        Body::from(wav),
    )
        .into_response())
}

fn ensure_voice_studio_enabled(state: &AppState) -> Result<(), VoiceStudioError> {
    if state.settings.current().voice_studio_enabled {
        Ok(())
    } else {
        Err(VoiceStudioError::disabled())
    }
}

fn voice_studio_public_url(config: &Config) -> String {
    let domain = config.public_domain.trim().trim_end_matches('/');
    if domain.is_empty() {
        String::new()
    } else if domain.starts_with("https://") {
        format!("{domain}/voice-studio")
    } else {
        format!("https://{domain}/voice-studio")
    }
}

async fn system_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let monitor = state.system.clone();
    let process_uptime = state.uptime_seconds();
    let status = tokio::task::spawn_blocking(move || monitor.sample(process_uptime))
        .await
        .context("join system status task")?;
    Ok(Json(serde_json::to_value(status)?))
}

async fn moq_status(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({"moq":state.moq.status().await}))
}

async fn moq_certificate(State(state): State<Arc<AppState>>) -> Result<Response, ApiError> {
    let status = state.moq.status().await;
    let fingerprint = status
        .fingerprints
        .first()
        .ok_or_else(|| ApiError::status(StatusCode::NOT_FOUND, "MoQ certificate is unavailable"))?;
    let mut body = fingerprint.clone();
    body.push(char::from(10));
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(CACHE_CONTROL, "no-store")
        .body(Body::from(body))?)
}

async fn acme_challenge(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<Response, ApiError> {
    if token.is_empty()
        || token.len() > 256
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ApiError::status(
            StatusCode::BAD_REQUEST,
            "invalid ACME challenge token",
        ));
    }
    let path = state
        .config
        .acme_webroot
        .join(".well-known")
        .join("acme-challenge")
        .join(token);
    let data = tokio::fs::read(path)
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                ApiError::status(StatusCode::NOT_FOUND, "ACME challenge not found")
            }
            _ => ApiError::from(error),
        })?;
    if data.len() > 16 * 1024 {
        return Err(ApiError::status(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ACME challenge is too large",
        ));
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(CACHE_CONTROL, "no-store")
        .header(CONTENT_LENGTH, data.len())
        .body(Body::from(data))?)
}

async fn hub_settings(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({
        "settings": state.settings.current(),
        "deployment": {
            "bind": state.config.bind,
            "tls_bind": state.config.tls_bind,
            "moq_enabled": state.config.moq_enabled,
            "moq_bind": state.config.moq_bind,
            "acme_webroot": state.config.acme_webroot,
            "data_dir": state.config.data_dir,
            "settings_file": state.settings.path(),
            "ai_runtime": state.config.ai_runtime,
            "ai_model": state.config.ai_model,
            "qq_config_file": state.config.qq_config_file,
            "aircon_config_file": state.config.aircon_config_file,
            "http_proxy_config_file": state.config.http_proxy_config_file,
            "ddns_config_file": state.config.ddns_config_file,
            "ddns_status_file": state.ddns.status_path(),
            "component_manager_enabled": state.config.component_manager_enabled,
            "components_file": state.config.components_file,
            "asset_cache_dir": state.config.asset_cache_dir,
            "ir_url": state.config.ir_url,
            "ir_device": state.config.ir_device,
            "voice_config_file": state.config.voice_config_file,
            "voice_status_file": state.config.voice_status_file,
            "voice_events_file": state.config.voice_events_file,
            "tts_url": state.config.tts_url,
        }
    }))
}

async fn update_hub_settings(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<HubSettingsPatch>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let settings = state.settings.update(patch)?;
    let ai = state.ai.clone();
    let snapshot_cleanup = tokio::task::spawn_blocking(move || ai.clean_snapshots())
        .await
        .context("join AI snapshot cleanup task")??;
    Ok(Json(json!({
        "ok": true,
        "settings": settings,
        "snapshot_cleanup": snapshot_cleanup,
    })))
}

async fn record_days(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_device_id(&device_id)?;
    let media = state.media.clone();
    let id = device_id.clone();
    let days = tokio::task::spawn_blocking(move || media.record_days(&id))
        .await
        .context("join record days task")??;
    Ok(Json(json!({"device_id":device_id,"days":days})))
}

async fn recordings(
    State(state): State<Arc<AppState>>,
    Path((device_id, date)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    validate_device_id(&device_id)?;
    let media = state.media.clone();
    let id = device_id.clone();
    let record_date = date.clone();
    let records = tokio::task::spawn_blocking(move || media.recordings(&id, &record_date))
        .await
        .context("join recordings task")??;
    Ok(Json(
        json!({"device_id":device_id,"date":date,"records":records}),
    ))
}

fn validate_device_id(device_id: &str) -> Result<(), ApiError> {
    if !device_id.is_empty()
        && !matches!(device_id, "." | "..")
        && device_id.len() <= 64
        && device_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        Ok(())
    } else {
        Err(ApiError::status(
            StatusCode::BAD_REQUEST,
            "invalid device id",
        ))
    }
}

fn next_snapshot_name(root: &std::path::Path, after: &str) -> Option<String> {
    let min_day = after.get(..8).filter(|day| day.bytes().all(|b| b.is_ascii_digit()));
    let mut names = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|entry| {
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                return false;
            }
            if let Some(min_day) = min_day {
                let name = entry.file_name();
                let day = name.to_string_lossy();
                if day.len() == 8 && day.bytes().all(|b| b.is_ascii_digit()) && day.as_ref() < min_day {
                    return false;
                }
            }
            true
        })
        .flat_map(|entry| fs::read_dir(entry.path()).into_iter().flatten().flatten())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (entry.file_type().is_ok_and(|ft| ft.is_file()) && valid_snapshot_name(&name))
                .then_some(name)
        })
        .collect::<Vec<_>>();
    names.sort();
    if after.is_empty() {
        names.pop()
    } else {
        names.into_iter().find(|name| name.as_str() > after)
    }
}

fn list_snapshots(root: &std::path::Path) -> Vec<AiPhotoInfo> {
    let mut photos = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .flat_map(|entry| fs::read_dir(entry.path()).into_iter().flatten().flatten())
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !path.is_file() || !valid_snapshot_name(&name) {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            Some(AiPhotoInfo {
                name,
                size: metadata.len(),
                modified_epoch: metadata
                    .modified()
                    .unwrap_or(std::time::UNIX_EPOCH)
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            })
        })
        .collect::<Vec<_>>();
    photos.sort_by(|left, right| right.name.cmp(&left.name));
    photos
}

fn clear_snapshots(root: &std::path::Path) -> Result<DeletedAiPhotos> {
    let mut deleted = DeletedAiPhotos::default();
    let days = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(deleted),
        Err(error) => return Err(error.into()),
    };
    for day in days.flatten().filter(|entry| entry.path().is_dir()) {
        for entry in fs::read_dir(day.path())?.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !path.is_file() || !valid_snapshot_name(&name) {
                continue;
            }
            let size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            match fs::remove_file(&path) {
                Ok(()) => {
                    deleted.files = deleted.files.saturating_add(1);
                    deleted.bytes = deleted.bytes.saturating_add(size);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let _ = fs::remove_dir(day.path());
    }
    Ok(deleted)
}

fn delete_selected_snapshots(photos: Vec<(String, std::path::PathBuf)>) -> DeletedSelectedAiPhotos {
    let mut result = DeletedSelectedAiPhotos::default();
    for (name, path) in photos {
        let size = path.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        match fs::remove_file(&path) {
            Ok(()) => {
                result.deleted = result.deleted.saturating_add(1);
                result.bytes = result.bytes.saturating_add(size);
                if let Some(parent) = path.parent() {
                    let _ = fs::remove_dir(parent);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                result.missing = result.missing.saturating_add(1);
            }
            Err(_) => result.errors.push(name),
        }
    }
    result
}

fn snapshot_path(
    root: &std::path::Path,
    device_id: &str,
    name: &str,
) -> Option<std::path::PathBuf> {
    if !valid_snapshot_name(name) {
        return None;
    }
    Some(
        root.join(device_id)
            .join("snapshot")
            .join(name.get(..8)?)
            .join(name),
    )
}

fn valid_snapshot_name(name: &str) -> bool {
    name.ends_with(".jpg")
        && name.len() <= 64
        && name
            .get(..8)
            .is_some_and(|date| date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()))
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn spawn_cleaner(media: Arc<MediaStore>, ai: Arc<AiService>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            interval.tick().await;
            let media = media.clone();
            match tokio::task::spawn_blocking(move || media.clean()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => error!(%error, "media cleanup failed"),
                Err(error) => error!(%error, "media cleanup task failed"),
            }
            let ai = ai.clone();
            match tokio::task::spawn_blocking(move || ai.clean_snapshots()).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => error!(%error, "AI snapshot cleanup failed"),
                Err(error) => error!(%error, "AI snapshot cleanup task failed"),
            }
        }
    });
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    info!("shutdown signal received");
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn status(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl<E> From<E> for ApiError
where
    E: Into<anyhow::Error>,
{
    fn from(error: E) -> Self {
        let error = error.into();
        Self {
            status: StatusCode::BAD_REQUEST,
            message: format!("{error:#}"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"ok":false,"error":self.message}))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clear_snapshots, decode_link_packet, delete_selected_snapshots,
        safe_http_proxy_content_type, validate_device_id,
    };
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn device_id_cannot_select_parent_or_current_directory() {
        assert!(validate_device_id(".").is_err());
        assert!(validate_device_id("..").is_err());
        assert!(validate_device_id("../front").is_err());
        assert!(validate_device_id("front-01.local").is_ok());
    }

    #[test]
    fn proxy_content_type_never_exposes_active_browser_content() {
        assert_eq!(
            safe_http_proxy_content_type(Some("application/json; charset=utf-8")),
            "application/json; charset=utf-8"
        );
        assert_eq!(
            safe_http_proxy_content_type(Some("application/problem+json")),
            "application/problem+json"
        );
        assert_eq!(
            safe_http_proxy_content_type(Some("text/html")),
            "application/octet-stream"
        );
        assert_eq!(
            safe_http_proxy_content_type(Some("image/svg+xml")),
            "application/octet-stream"
        );
    }

    fn packet(version: u8, capture_epoch_us: Option<i64>) -> Vec<u8> {
        let payload = [1u8, 2, 3];
        let mut packet = Vec::new();
        packet.extend_from_slice(b"CHP1");
        packet.push(1);
        packet.push(version);
        packet.extend_from_slice(&1u16.to_be_bytes());
        packet.extend_from_slice(&7u32.to_be_bytes());
        packet.extend_from_slice(&123_456i64.to_be_bytes());
        packet.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        if let Some(value) = capture_epoch_us {
            packet.extend_from_slice(&value.to_be_bytes());
        }
        packet.extend_from_slice(&payload);
        packet
    }

    #[test]
    fn decodes_chp1_v1_without_source_clock() {
        let packet = packet(1, None);
        let decoded = decode_link_packet(&packet).unwrap();
        assert_eq!(decoded.0, 1);
        assert_eq!(decoded.2, 7);
        assert_eq!(decoded.3, 123_456);
        assert_eq!(decoded.4, None);
        assert_eq!(decoded.5, [1, 2, 3]);
    }

    #[test]
    fn decodes_chp1_v2_capture_clock() {
        let packet = packet(2, Some(1_765_000_000_123_456));
        let decoded = decode_link_packet(&packet).unwrap();
        assert_eq!(decoded.4, Some(1_765_000_000_123_456));
        assert_eq!(decoded.5, [1, 2, 3]);
    }

    #[test]
    fn matches_chp1_v2_cross_repo_golden_vector() {
        let bytes = hex::decode(
            "434850310102000100000007000000000001e240000000060006454216093240000000016588",
        )
        .unwrap();
        let (kind, flags, seq, pts_us, capture_epoch_us, payload) =
            decode_link_packet(&bytes).unwrap();
        assert_eq!(kind, 1);
        assert_eq!(flags, 1);
        assert_eq!(seq, 7);
        assert_eq!(pts_us, 123_456);
        assert_eq!(capture_epoch_us, Some(1_765_000_000_123_456));
        assert_eq!(payload, [0x00, 0x00, 0x00, 0x01, 0x65, 0x88]);
    }

    #[test]
    fn clears_only_managed_ai_snapshots() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "camera-hub-clear-snapshots-{}-{nonce}",
            std::process::id()
        ));
        let day = root.join("20260814");
        fs::create_dir_all(&day).unwrap();
        fs::write(day.join("20260814_100000_000.jpg"), b"photo").unwrap();
        fs::write(day.join("notes.txt"), b"keep").unwrap();

        let deleted = clear_snapshots(&root).unwrap();

        assert_eq!(deleted.files, 1);
        assert_eq!(deleted.bytes, 5);
        assert!(day.join("notes.txt").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deletes_only_selected_ai_snapshots() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "camera-hub-selected-snapshots-{}-{nonce}",
            std::process::id()
        ));
        let day = root.join("20260814");
        fs::create_dir_all(&day).unwrap();
        let selected = day.join("20260814_100000_000.jpg");
        let retained = day.join("20260814_100001_000.jpg");
        fs::write(&selected, b"first").unwrap();
        fs::write(&retained, b"second").unwrap();

        let deleted = delete_selected_snapshots(vec![
            ("20260814_100000_000.jpg".to_owned(), selected.clone()),
            (
                "20260814_100002_000.jpg".to_owned(),
                day.join("20260814_100002_000.jpg"),
            ),
        ]);

        assert_eq!(deleted.deleted, 1);
        assert_eq!(deleted.bytes, 5);
        assert_eq!(deleted.missing, 1);
        assert!(deleted.errors.is_empty());
        assert!(!selected.exists());
        assert!(retained.is_file());
        fs::remove_dir_all(root).unwrap();
    }
}
