use axum::Json;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Extension, Request};
use axum::http::header::{AUTHORIZATION, COOKIE, HOST, LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const COOKIE_NAME: &str = "camera_hub_session";
const SESSION_FILE_VERSION: u32 = 1;
const LOGIN_RATE_LIMIT_MAX_FAILURES: usize = 10;
const LOGIN_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub struct TransportSecurity {
    pub secure: bool,
    pub tls_available: bool,
    pub tls_port: u16,
}

pub struct WebAuth {
    username: String,
    password: String,
    session_path: PathBuf,
    token: RwLock<String>,
    moq_token: String,
    device_tokens: BTreeMap<String, String>,
    login_failures: Mutex<BTreeMap<IpAddr, Vec<Instant>>>,
}

#[derive(Deserialize, Serialize)]
struct PersistedSession {
    version: u32,
    credential_fingerprint: String,
    token: String,
}

#[derive(Deserialize)]
pub struct LoginRequest {
    username: String,
    password: String,
}

impl WebAuth {
    pub fn load(username: String, password: String, path: &Path) -> anyhow::Result<Self> {
        let persisted = match fs::read(path) {
            Ok(data) => serde_json::from_slice::<PersistedSession>(&data).ok(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let persisted_token = persisted
            .filter(|session| {
                session.version == SESSION_FILE_VERSION
                    && valid_session_token(&session.token)
                    && constant_time_eq(
                        session.credential_fingerprint.as_bytes(),
                        credential_fingerprint(&username, &password, &session.token).as_bytes(),
                    )
            })
            .map(|session| session.token);
        let (token, needs_write) = match persisted_token {
            Some(token) => (token, false),
            None => (session_token(), true),
        };
        if needs_write {
            crate::atomic_file::write_json(
                path,
                &PersistedSession {
                    version: SESSION_FILE_VERSION,
                    credential_fingerprint: credential_fingerprint(&username, &password, &token),
                    token: token.clone(),
                },
            )?;
        }
        Ok(Self {
            username,
            password,
            session_path: path.to_path_buf(),
            token: RwLock::new(token),
            moq_token: session_token(),
            device_tokens: BTreeMap::new(),
            login_failures: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn moq_token(&self) -> &str {
        &self.moq_token
    }

    pub fn has_device_tokens(&self) -> bool {
        !self.device_tokens.is_empty()
    }

    pub fn with_device_tokens(mut self, json: &str) -> anyhow::Result<Self> {
        self.device_tokens = serde_json::from_str(json)?;
        if self
            .device_tokens
            .values()
            .any(|token| token.len() < 32 || token.chars().any(char::is_control))
        {
            anyhow::bail!("device link tokens must contain at least 32 characters");
        }
        Ok(self)
    }

    pub fn can_read_device_photos(
        &self,
        headers: &HeaderMap,
        device_id: &str,
        token: &str,
    ) -> bool {
        let candidate = if token.is_empty() {
            bearer_token(headers).unwrap_or("")
        } else {
            token
        };
        self.authorized(headers)
            || self.device_tokens.get(device_id).is_some_and(|expected| {
                !candidate.is_empty() && constant_time_eq(expected.as_bytes(), candidate.as_bytes())
            })
    }

    pub fn can_authorize_device_link(
        &self,
        headers: &HeaderMap,
        device_id: &str,
        token: &str,
        remote_ip: IpAddr,
        local_v6_prefixes: &[[u8; 8]],
    ) -> bool {
        if self.authorized(headers) {
            return true;
        }
        let candidate = if token.is_empty() {
            bearer_token(headers).unwrap_or("")
        } else {
            token
        };
        if !self.device_tokens.is_empty() {
            return self.device_tokens.get(device_id).is_some_and(|expected| {
                !candidate.is_empty() && constant_time_eq(expected.as_bytes(), candidate.as_bytes())
            });
        }
        is_trusted_link_ip(remote_ip, local_v6_prefixes)
    }

    fn verify(&self, username: &str, password: &str) -> bool {
        constant_time_eq(username.as_bytes(), self.username.as_bytes())
            & constant_time_eq(password.as_bytes(), self.password.as_bytes())
    }

    fn current_token(&self) -> String {
        self.token
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn rotate_session(&self) {
        let next = session_token();
        *self
            .token
            .write()
            .unwrap_or_else(|error| error.into_inner()) = next.clone();
        if !self.session_path.as_os_str().is_empty() {
            let _ = crate::atomic_file::write_json(
                &self.session_path,
                &PersistedSession {
                    version: SESSION_FILE_VERSION,
                    credential_fingerprint: credential_fingerprint(
                        &self.username,
                        &self.password,
                        &next,
                    ),
                    token: next,
                },
            );
        }
    }

    fn is_login_rate_limited(&self, ip: IpAddr, now: Instant) -> bool {
        let mut map = self
            .login_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entries = map.entry(ip).or_default();
        entries.retain(|at| now.saturating_duration_since(*at) < LOGIN_RATE_LIMIT_WINDOW);
        let limited = entries.len() >= LOGIN_RATE_LIMIT_MAX_FAILURES;
        if entries.is_empty() {
            map.remove(&ip);
        }
        limited
    }

    fn record_login_failure(&self, ip: IpAddr, now: Instant) {
        let mut map = self
            .login_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if map.len() > 256 && !map.contains_key(&ip) {
            map.retain(|_, entries| {
                entries.retain(|at| now.saturating_duration_since(*at) < LOGIN_RATE_LIMIT_WINDOW);
                !entries.is_empty()
            });
        }
        let entries = map.entry(ip).or_default();
        entries.retain(|at| now.saturating_duration_since(*at) < LOGIN_RATE_LIMIT_WINDOW);
        entries.push(now);
    }

    fn clear_login_failures(&self, ip: IpAddr) {
        self.login_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&ip);
    }

    pub(crate) fn authorized(&self, headers: &HeaderMap) -> bool {
        let expected = self.current_token();
        headers
            .get(COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|header| cookie_value(header, COOKIE_NAME))
            .is_some_and(|value| constant_time_eq(value.as_bytes(), expected.as_bytes()))
    }

    fn set_cookie(&self, secure: bool) -> String {
        format!(
            "{COOKIE_NAME}={}; Path=/; Max-Age=604800; HttpOnly; SameSite=Strict{}",
            self.current_token(),
            if secure { "; Secure" } else { "" }
        )
    }

    fn clear_cookie(secure: bool) -> String {
        format!(
            "{COOKIE_NAME}=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict{}",
            if secure { "; Secure" } else { "" }
        )
    }
}

pub async fn require_auth(request: Request, next: Next) -> Response {
    let transport = request
        .extensions()
        .get::<TransportSecurity>()
        .copied()
        .unwrap_or(TransportSecurity {
            secure: false,
            tls_available: false,
            tls_port: 443,
        });
    let local = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| is_loopback(peer.0.ip()));
    if voice_studio_path(request.uri().path()) && !transport.secure {
        if should_redirect_to_https(transport, local) {
            return https_redirect(
                request.headers(),
                request.uri().path_and_query().map(|value| value.as_str()),
                transport.tls_port,
            );
        }
        if !local {
            return (
                StatusCode::UPGRADE_REQUIRED,
                Json(serde_json::json!({
                    "ok": false,
                    "error": "voice studio requires HTTPS"
                })),
            )
                .into_response();
        }
    }
    if phone_control_path(request.uri().path()) && !transport.secure {
        return https_redirect(
            request.headers(),
            request.uri().path_and_query().map(|v| v.as_str()),
            transport.tls_port,
        );
    }
    if public_path(request.method().as_str(), request.uri().path()) {
        return next.run(request).await;
    }
    if should_redirect_to_https(transport, local) {
        return https_redirect(
            request.headers(),
            request.uri().path_and_query().map(|v| v.as_str()),
            transport.tls_port,
        );
    }
    let authorized = request
        .extensions()
        .get::<Arc<WebAuth>>()
        .is_some_and(|auth| auth.authorized(request.headers()));
    if authorized {
        return next.run(request).await;
    }
    if request.uri().path().starts_with("/api/")
        || request.uri().path().starts_with("/records/")
        || request.uri().path().starts_with("/photos/")
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "ok": false,
                "error": "authentication required"
            })),
        )
            .into_response();
    }
    redirect("/login", StatusCode::SEE_OTHER)
}

fn voice_studio_path(path: &str) -> bool {
    path == "/voice-studio"
        || path == "/voice-studio.js"
        || path == "/voice-studio.css"
        || path.starts_with("/api/v1/public/voice-studio/")
}

fn phone_control_path(path: &str) -> bool {
    matches!(
        path,
        "/phone-control"
            | "/phone-control.js"
            | "/phone-control.css"
            | "/phone-control.webmanifest"
            | "/favicon.svg"
            | "/phone-stream.js"
            | "/generated/relay-moq.js"
    )
}

fn public_path(method: &str, path: &str) -> bool {
    method == "OPTIONS"
        || (method == "GET" && phone_control_path(path))
        || path == "/login"
        || path == "/api/v1/auth/login"
        || path == "/voice-studio"
        || path == "/voice-studio.js"
        || path == "/voice-studio.css"
        || path.starts_with("/api/v1/public/voice-studio/")
        || (method == "POST" && path == "/api/v1/integrations/qq/notify")
        || (matches!(method, "GET" | "POST") && path == "/api/v1/integrations/aircon/command")
        || (method == "GET" && path == "/api/v1/integrations/http-proxy/fetch")
        || (matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD")
            && path == "/api/v1/integrations/http-proxy/request")
        || (method == "POST" && path.starts_with("/api/v1/internal/voice/aircon/"))
        || path == "/health"
        || path == "/certificate.sha256"
        || path.starts_with("/.well-known/acme-challenge/")
        || (method == "GET" && path.starts_with("/api/v1/devices/") && path.ends_with("/link"))
}

pub async fn login_page(
    Extension(auth): Extension<Arc<WebAuth>>,
    Extension(transport): Extension<TransportSecurity>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if should_redirect_to_https(transport, is_loopback(peer.ip())) {
        return https_redirect(&headers, Some("/login"), transport.tls_port);
    }
    if auth.authorized(&headers) {
        return redirect("/", StatusCode::SEE_OTHER);
    }
    Html(login_html(false)).into_response()
}

pub async fn login(
    Extension(auth): Extension<Arc<WebAuth>>,
    Extension(transport): Extension<TransportSecurity>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Response {
    if should_redirect_to_https(transport, is_loopback(peer.ip())) {
        return https_redirect(&headers, Some("/login"), transport.tls_port);
    }
    let now = Instant::now();
    let client_ip = peer.ip();
    if auth.is_login_rate_limited(client_ip, now) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "ok": false,
                "error": "尝试次数过多，请 1 分钟后再试"
            })),
        )
            .into_response();
    }
    if !auth.verify(&request.username, &request.password) {
        auth.record_login_failure(client_ip, now);
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "ok": false,
                "error": "用户名或密码错误"
            })),
        )
            .into_response();
    }
    auth.clear_login_failures(client_ip);
    let mut response = (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response();
    response.headers_mut().insert(
        SET_COOKIE,
        HeaderValue::from_str(&auth.set_cookie(transport.secure)).expect("valid session cookie"),
    );
    response
}

pub async fn logout(
    Extension(auth): Extension<Arc<WebAuth>>,
    Extension(transport): Extension<TransportSecurity>,
) -> Response {
    auth.rotate_session();
    let mut response = redirect("/login", StatusCode::SEE_OTHER);
    if let Ok(value) = HeaderValue::from_str(&WebAuth::clear_cookie(transport.secure)) {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    response
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn is_trusted_link_ip(ip: IpAddr, local_v6_prefixes: &[[u8; 8]]) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            if v6.is_loopback() || v6.is_unicast_link_local() || v6.is_unique_local() {
                return true;
            }
            let prefix: [u8; 8] = v6.octets()[..8].try_into().unwrap_or([0; 8]);
            local_v6_prefixes.contains(&prefix)
        }
    }
}

pub fn local_global_v6_prefixes() -> Vec<[u8; 8]> {
    let Ok(content) = fs::read_to_string("/proc/net/if_inet6") else {
        return Vec::new();
    };
    parse_if_inet6_prefixes(&content)
}

fn parse_if_inet6_prefixes(content: &str) -> Vec<[u8; 8]> {
    let mut prefixes = Vec::new();
    for line in content.lines() {
        let Some(hex_addr) = line.split_whitespace().next() else {
            continue;
        };
        if hex_addr.len() != 32 {
            continue;
        }
        let Ok(bytes) = hex::decode(hex_addr) else {
            continue;
        };
        let Ok(raw) = <[u8; 16]>::try_from(bytes.as_slice()) else {
            continue;
        };
        let addr = Ipv6Addr::from(raw);
        if addr.is_loopback() || addr.is_unicast_link_local() || addr.is_unique_local() {
            continue;
        }
        if (addr.segments()[0] & 0xe000) == 0x2000 {
            let prefix: [u8; 8] = raw[..8].try_into().unwrap_or([0; 8]);
            if !prefixes.contains(&prefix) {
                prefixes.push(prefix);
            }
        }
    }
    prefixes
}

fn https_redirect(headers: &HeaderMap, path: Option<&str>, tls_port: u16) -> Response {
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(without_port)
        .unwrap_or("mi6.gwghome.site");
    let authority = if tls_port == 443 {
        host.to_owned()
    } else {
        format!("{host}:{tls_port}")
    };
    redirect(
        &format!("https://{authority}{}", path.unwrap_or("/")),
        StatusCode::TEMPORARY_REDIRECT,
    )
}

fn should_redirect_to_https(transport: TransportSecurity, local: bool) -> bool {
    !transport.secure && transport.tls_available && !local
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
        || matches!(ip, IpAddr::V6(value) if value.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()))
}

fn redirect(location: &str, status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    if let Ok(value) = HeaderValue::from_str(location) {
        response.headers_mut().insert(LOCATION, value);
    }
    response
}

fn without_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.find(']').map(|end| &host[..end + 2]).unwrap_or(host);
    }
    host.rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
        .map(|(name, _)| name)
        .unwrap_or(host)
}

fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

fn session_token() -> String {
    let mut random = [0u8; 32];
    if File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut random))
        .is_err()
    {
        let fallback = format!(
            "{}:{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or_default()
        );
        random.copy_from_slice(&Sha256::digest(fallback.as_bytes()));
    }
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn credential_fingerprint(username: &str, password: &str, token: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"camera-hub-web-auth-v1");
    digest.update(token.as_bytes());
    digest.update((username.len() as u64).to_be_bytes());
    digest.update(username.as_bytes());
    digest.update((password.len() as u64).to_be_bytes());
    digest.update(password.as_bytes());
    hex::encode(digest.finalize())
}

fn valid_session_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    let length = left.len().max(right.len());
    for index in 0..length {
        difference |= usize::from(
            left.get(index).copied().unwrap_or_default()
                ^ right.get(index).copied().unwrap_or_default(),
        );
    }
    difference == 0
}

fn login_html(invalid: bool) -> String {
    format!(
        r##"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="dark light">
<title>登录 · camera-hub</title>
<link rel="icon" type="image/svg+xml" href="/favicon.svg?v=20261231">
<style>
:root{{--bg:#0b1118;--panel:#121a24;--panel-2:#172230;--line:rgba(148,175,205,.18);--text:#edf4fb;--muted:#93a7be;--accent:#38c9b0;--accent-strong:#23b099;--accent-ink:#061a16;--danger:#f06a76;--shadow:0 24px 64px rgba(0,0,0,.45);color-scheme:dark}}
@media (prefers-color-scheme:light){{:root{{--bg:#f4f7fa;--panel:#ffffff;--panel-2:#eef3f8;--line:#d7e1ec;--text:#132230;--muted:#53677c;--accent:#0f8a77;--accent-strong:#0a6f60;--accent-ink:#ffffff;--danger:#c83343;--shadow:0 18px 48px rgba(19,34,48,.10);color-scheme:light}}}}
*{{box-sizing:border-box}}
body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:radial-gradient(circle at 20% 0%,rgba(56,201,176,.12),transparent 42%),var(--bg);color:var(--text);font-family:Inter,ui-sans-serif,-apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif}}
main{{width:min(388px,100%);background:var(--panel);border:1px solid var(--line);border-radius:16px;padding:30px 28px;box-shadow:var(--shadow)}}
.brand{{display:flex;align-items:center;gap:12px;margin-bottom:24px}}
.mark{{width:40px;height:40px;border-radius:10px;display:grid;place-items:center;background:var(--panel-2);border:1px solid var(--line)}}
.mark svg{{width:24px;height:24px;fill:none;stroke:var(--accent);stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round}}
h1{{margin:0;font-size:20px;letter-spacing:-.01em}}
.sub{{margin:2px 0 0;color:var(--muted);font-size:12px}}
label{{display:block;margin:16px 0 6px;font-size:13px;font-weight:600;color:var(--muted)}}
.pw-wrap{{position:relative}}
input{{width:100%;height:44px;border:1px solid var(--line);border-radius:9px;padding:0 13px;background:var(--panel-2);color:var(--text);font:15px inherit;outline:none;transition:border-color .15s,box-shadow .15s}}
.pw-wrap input{{padding-right:58px}}
input:focus{{border-color:var(--accent);box-shadow:0 0 0 3px rgba(56,201,176,.18)}}
.pw-toggle{{position:absolute;right:8px;top:50%;transform:translateY(-50%);border:0;background:transparent;color:var(--muted);font:600 12px inherit;padding:6px 8px;border-radius:6px;cursor:pointer}}
.pw-toggle:hover{{color:var(--text)}}
.submit{{width:100%;height:44px;margin-top:22px;border:0;border-radius:9px;background:var(--accent);color:var(--accent-ink);font:700 15px inherit;cursor:pointer;transition:background .15s,opacity .15s}}
.submit:hover:not(:disabled){{background:var(--accent-strong)}}
.submit:disabled{{opacity:.6;cursor:wait}}
.error{{margin:14px 0 0;min-height:18px;color:var(--danger);font-size:13px}}
</style>
</head>
<body><main>
<div class="brand">
<span class="mark" aria-hidden="true"><svg viewBox="0 0 32 32"><path d="M8 9.5 16 5l8 4.5v9L16 23l-8-4.5Z"/><circle cx="16" cy="14" r="3"/><circle cx="8" cy="25" r="2"/><circle cx="24" cy="25" r="2"/><path d="M14.5 16.5 9 23M17.5 16.5 23 23"/></svg></span>
<div><h1>camera-hub</h1><p class="sub">设备与媒体控制台</p></div>
</div>
<form id="loginForm">
<label for="username">用户名</label>
<input id="username" name="username" autocomplete="username" required autofocus>
<label for="password">密码</label>
<div class="pw-wrap">
<input id="password" name="password" type="password" autocomplete="current-password" required>
<button class="pw-toggle" id="togglePw" type="button" aria-label="显示密码">显示</button>
</div>
<button class="submit" id="submitBtn" type="submit">登录</button>
<p class="error" id="error" role="alert">{}</p>
</form>
<script>
const pw=document.getElementById("password"),tp=document.getElementById("togglePw"),btn=document.getElementById("submitBtn"),err=document.getElementById("error");
tp.addEventListener("click",()=>{{const show=pw.type==="password";pw.type=show?"text":"password";tp.textContent=show?"隐藏":"显示";tp.setAttribute("aria-label",show?"隐藏密码":"显示密码")}});
document.getElementById("loginForm").addEventListener("submit",async(event)=>{{
event.preventDefault();err.textContent="";btn.disabled=true;btn.textContent="正在登录…";
try{{
const form=new FormData(event.currentTarget);
const response=await fetch("/api/v1/auth/login",{{method:"POST",headers:{{"Content-Type":"application/json"}},body:JSON.stringify({{username:form.get("username"),password:form.get("password")}})}});
const body=await response.json().catch(()=>null);
if(response.ok){{
let next="/";try{{const h=sessionStorage.getItem("camera_hub_return_hash");sessionStorage.removeItem("camera_hub_return_hash");if(h&&h.startsWith("#"))next="/"+h}}catch(_){{}}
location.replace(next);return;
}}
if(response.status===429)err.textContent=(body&&body.error)||"尝试次数过多，请稍后再试";
else if(response.status===401)err.textContent=(body&&body.error)||"用户名或密码错误";
else err.textContent=(body&&body.error)||("服务异常（HTTP "+response.status+"）");
}}catch(_){{err.textContent="无法连接服务器，请检查网络"}}
finally{{btn.disabled=false;btn.textContent="登录"}}
}});
</script>
</main></body></html>"##,
        if invalid {
            "用户名或密码错误"
        } else {
            ""
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_session_file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "camera-hub-auth-{}-{}-{name}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn verifies_credentials_and_cookie() {
        let auth = WebAuth {
            username: "admin".to_owned(),
            password: "12345".to_owned(),
            session_path: PathBuf::new(),
            token: RwLock::new("token".to_owned()),
            moq_token: "moq-token".to_owned(),
            device_tokens: BTreeMap::new(),
            login_failures: Mutex::new(BTreeMap::new()),
        };
        assert!(auth.verify("admin", "12345"));
        assert!(!auth.verify("admin", "bad"));
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static("camera_hub_session=token"));
        assert!(auth.authorized(&headers));
    }

    #[test]
    fn photo_return_requires_a_session_or_device_bound_token() {
        let path = temporary_session_file("device-token");
        let auth = WebAuth::load("admin".to_owned(), "password".to_owned(), &path)
            .unwrap()
            .with_device_tokens(r#"{"front":"0123456789abcdef0123456789abcdef"}"#)
            .unwrap();
        let headers = HeaderMap::new();
        assert!(!auth.can_read_device_photos(&headers, "front", ""));
        assert!(!auth.can_read_device_photos(&headers, "front", "wrong"));
        assert!(!auth.can_read_device_photos(&headers, "back", "0123456789abcdef0123456789abcdef"));
        assert!(auth.can_read_device_photos(&headers, "front", "0123456789abcdef0123456789abcdef"));
        let mut session_headers = HeaderMap::new();
        session_headers.insert(
            COOKIE,
            HeaderValue::from_str(&format!("{COOKIE_NAME}={}", auth.current_token())).unwrap(),
        );
        assert!(auth.can_read_device_photos(&session_headers, "front", ""));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn persists_session_for_unchanged_credentials() {
        let path = temporary_session_file("reuse");
        let first = WebAuth::load("admin".to_owned(), "password".to_owned(), &path).unwrap();
        let second = WebAuth::load("admin".to_owned(), "password".to_owned(), &path).unwrap();
        assert_eq!(first.current_token(), second.current_token());
        assert_ne!(first.moq_token, second.moq_token);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rotates_session_when_credentials_change() {
        let path = temporary_session_file("credentials");
        let first = WebAuth::load("admin".to_owned(), "password".to_owned(), &path).unwrap();
        let second = WebAuth::load("admin".to_owned(), "new-password".to_owned(), &path).unwrap();
        assert_ne!(first.current_token(), second.current_token());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn replaces_corrupt_session_file() {
        let path = temporary_session_file("corrupt");
        fs::write(&path, b"{not valid json").unwrap();
        let auth = WebAuth::load("admin".to_owned(), "password".to_owned(), &path).unwrap();
        let tok = auth.current_token();
        assert!(valid_session_token(&tok));
        let persisted: PersistedSession =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(persisted.token, tok);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn strips_http_port_but_preserves_ipv6_brackets() {
        assert_eq!(without_port("mi6.gwghome.site:80"), "mi6.gwghome.site");
        assert_eq!(without_port("[2409::1]:80"), "[2409::1]");
    }

    #[test]
    fn redirects_to_configured_tls_port() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("mi6.gwghome.site:8080"));
        let response = https_redirect(&headers, Some("/login"), 8443);
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            response.headers().get(LOCATION).unwrap(),
            "https://mi6.gwghome.site:8443/login"
        );

        headers.insert(HOST, HeaderValue::from_static("[2409::1]:8080"));
        let response = https_redirect(&headers, Some("/"), 8443);
        assert_eq!(
            response.headers().get(LOCATION).unwrap(),
            "https://[2409::1]:8443/"
        );
    }

    #[test]
    fn permits_loopback_http_without_disabling_remote_https() {
        let transport = TransportSecurity {
            secure: false,
            tls_available: true,
            tls_port: 8443,
        };
        assert!(!should_redirect_to_https(transport, true));
        assert!(should_redirect_to_https(transport, false));
        assert!(is_loopback("127.0.0.1".parse().unwrap()));
        assert!(is_loopback("::1".parse().unwrap()));
        assert!(is_loopback("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_loopback("192.168.1.18".parse().unwrap()));
    }

    #[test]
    fn exposes_only_explicit_public_api_routes() {
        assert!(public_path("POST", "/api/v1/integrations/qq/notify"));
        assert!(!public_path("GET", "/api/v1/integrations/qq/notify"));
        assert!(!public_path("POST", "/api/v1/integrations/qq/notify/extra"));
        assert!(public_path("GET", "/api/v1/integrations/aircon/command"));
        assert!(public_path("POST", "/api/v1/integrations/aircon/command"));
        assert!(public_path("GET", "/api/v1/integrations/http-proxy/fetch"));
        assert!(!public_path(
            "POST",
            "/api/v1/integrations/http-proxy/fetch"
        ));
        for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"] {
            assert!(public_path(
                method,
                "/api/v1/integrations/http-proxy/request"
            ));
        }
        assert!(!public_path(
            "CONNECT",
            "/api/v1/integrations/http-proxy/request"
        ));
        assert!(!public_path(
            "GET",
            "/api/v1/integrations/aircon/command/extra"
        ));
        assert!(public_path("POST", "/api/v1/public/voice-studio/session"));
        assert!(public_path("GET", "/voice-studio"));
        assert!(!public_path("POST", "/api/v1/voice/reference"));
        assert!(voice_studio_path("/voice-studio"));
        assert!(voice_studio_path("/api/v1/public/voice-studio/synthesize"));
        assert!(!voice_studio_path("/api/v1/voice/reference"));
    }

    #[test]
    fn device_link_auth_enforces_tokens_or_trusted_ip() {
        let mut headers = HeaderMap::new();
        let prefix = [0x24, 0x0e, 0x03, 0x80, 0x11, 0x22, 0x33, 0x44];
        let local_prefixes = [prefix];

        let open_auth = WebAuth {
            username: "admin".to_owned(),
            password: "secret".to_owned(),
            session_path: PathBuf::new(),
            token: RwLock::new("session-token".to_owned()),
            moq_token: "moq-token".to_owned(),
            device_tokens: BTreeMap::new(),
            login_failures: Mutex::new(BTreeMap::new()),
        };
        assert!(open_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            "",
            "127.0.0.1".parse().unwrap(),
            &local_prefixes,
        ));
        assert!(open_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            "",
            "192.168.1.25".parse().unwrap(),
            &local_prefixes,
        ));
        assert!(open_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            "",
            "240e:380:1122:3344::55".parse().unwrap(),
            &local_prefixes,
        ));
        assert!(!open_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            "",
            "203.0.113.9".parse().unwrap(),
            &local_prefixes,
        ));
        assert!(!open_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            "",
            "240e:380:9999:8888::1".parse().unwrap(),
            &local_prefixes,
        ));

        let tok = "0123456789abcdef0123456789abcdef";
        let mut device_tokens = BTreeMap::new();
        device_tokens.insert("v831cam".to_owned(), tok.to_owned());
        let strict_auth = WebAuth {
            device_tokens,
            ..open_auth
        };
        assert!(!strict_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            "",
            "127.0.0.1".parse().unwrap(),
            &local_prefixes,
        ));
        assert!(strict_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            tok,
            "203.0.113.9".parse().unwrap(),
            &local_prefixes,
        ));
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {tok}")).unwrap(),
        );
        assert!(strict_auth.can_authorize_device_link(
            &headers,
            "v831cam",
            "",
            "203.0.113.9".parse().unwrap(),
            &local_prefixes,
        ));
    }
}
