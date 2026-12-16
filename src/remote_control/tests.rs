use super::*;
use crate::ddns_control::DdnsControl;
use axum::Extension;
use axum_server::tls_rustls::from_tcp_rustls;
use clap::Parser;
use moq_net_v22::{SessionError, Timestamp, frame, origin, setup, track};
use moq_tokio_v22::{Connection, client};
use reqwest::{Client, Method, Response};
use std::path::Path;
use std::time::Duration;

#[path = "media_tests.rs"]
mod media_tests;
#[path = "guide_tests.rs"]
mod guide_tests;
#[path = "action_tests.rs"]
mod action_tests;
#[path = "clock_tests.rs"]
mod clock_tests;

const ROOMS: &str = "/api/v1/remote-control/rooms";
const WAIT: Duration = Duration::from_secs(4);

struct Hub {
    dir: PathBuf,
    udp: SocketAddr,
    https: String,
    http: String,
    client: Client,
    cookie: String,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Hub {
    async fn start() -> Self {
        if let Ok(filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_test_writer()
                .try_init();
        }
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join(format!(
            "camera-hub-remote-test-{}",
            hex::encode(rand::random::<[u8; 12]>())
        ));
        std::fs::create_dir(&dir).unwrap();
        let mut config = Config::parse_from(["camera-hub"]);
        config.remote_control_eval_port=0;
        config.tls_cert = dir.join("cert.pem");
        config.tls_key = dir.join("key.pem");
        config.certificates_config_file = dir.join("certificates.json");
        config.remote_control_file = dir.join("rooms.json");
        let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        let today = chrono::Utc::now().date_naive();
        use chrono::Datelike;
        let date = |d: chrono::NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
        params.not_before = date(today.pred_opt().unwrap());
        params.not_after = date(today.succ_opt().unwrap());
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let key = rcgen::KeyPair::generate().unwrap();
        let pem = params.self_signed(&key).unwrap().pem();
        std::fs::write(&config.tls_cert, &pem).unwrap();
        std::fs::write(&config.tls_key, key.serialize_pem()).unwrap();
        let ddns = DdnsControl::load(dir.join("ddns.json"), dir.join("ddns-status.json")).unwrap();
        let certs = CertificateService::load(&config, Arc::new(ddns))
            .await
            .unwrap();
        let auth = Arc::new(
            WebAuth::load(
                "admin".into(),
                config.web_password.clone(),
                &dir.join("auth.json"),
            )
            .unwrap(),
        );
        let (app, moq_task) = super::start(
            &config,
            "127.0.0.1:0".parse().unwrap(),
            certs.clone(),
            auth.clone(),
        )
        .await
        .unwrap();
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        tcp.set_nonblocking(true).unwrap();
        let tcp_addr = tcp.local_addr().unwrap();
        // Inject an off-link TCP peer on a separate test-only mount. All real
        // requests on the ordinary mount still get their address from the socket.
        let off_link = app.clone().layer(Extension(ConnectInfo(
            "203.0.113.25:12345".parse::<SocketAddr>().unwrap(),
        )));
        let secure = app
            .clone()
            .nest("/off-link", off_link)
            .route("/phone-control", get(crate::web::phone_control))
            .route("/phone-evaluation",get(crate::web::phone_evaluation))
            .route("/phone-evaluation.js",get(crate::web::phone_evaluation_app))
            .route("/phone-control.js", get(crate::web::phone_control_app))
            .route("/phone-control.css", get(crate::web::phone_control_style))
            .route("/phone-stream.js", get(crate::web::phone_stream))
            .route("/generated/relay-moq.js", get(crate::web::relay_moq))
            .route("/api/v1/auth/login", post(crate::auth::login))
            .layer(Extension(auth))
            .layer(Extension(TransportSecurity {
                secure: true,
                tls_available: true,
                tls_port: tcp_addr.port(),
            }));
        let tls = certs.tls_config().await.unwrap();
        let tcp_task = tokio::spawn(async move {
            from_tcp_rustls(tcp, tls)
                .serve(secure.into_make_service_with_connect_info::<SocketAddr>())
                .await
                .unwrap();
        });
        let plain = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = format!("http://{}", plain.local_addr().unwrap());
        let plain_task = tokio::spawn(async move {
            axum::serve(
                plain,
                app.layer(Extension(TransportSecurity {
                    secure: false,
                    tls_available: true,
                    tls_port: tcp_addr.port(),
                })),
            )
            .await
            .unwrap();
        });
        let https = format!("https://{tcp_addr}");
        let client = Client::builder()
            .no_proxy()
            .tls_certs_merge([reqwest::Certificate::from_pem(pem.as_bytes()).unwrap()])
            .build()
            .unwrap();
        let login = client
            .post(format!("{https}/api/v1/auth/login"))
            .json(&json!({"username": "admin", "password": config.web_password}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let cookie = login.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let room_list: Value = client
            .get(format!("{https}{ROOMS}"))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let port = room_list["devicePort"].as_u64().unwrap() as u16;
        assert_ne!(port, 0);
        Self {
            dir,
            udp: SocketAddr::from(([127, 0, 0, 1], port)),
            https,
            http,
            client,
            cookie,
            tasks: vec![tcp_task, plain_task, moq_task],
        }
    }

    async fn create(&self, room: &str) -> Credentials {
        let response = self
            .client
            .post(format!("{}{ROOMS}", self.https))
            .header(header::COOKIE, &self.cookie)
            .json(&json!({"roomId": room, "deviceId": "phone"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let tokens: Credentials = response.json().await.unwrap();
        assert_ne!(tokens.device_token, tokens.controller_token);
        tokens
    }

    async fn delete(&self, room: &str) {
        let response = self
            .client
            .delete(format!("{}{ROOMS}/{room}", self.https))
            .header(header::COOKIE, &self.cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    async fn status(&self, room: &str, token: &str) -> Response {
        self.client
            .get(format!("{}{ROOMS}/{room}/status", self.https))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    async fn wait_for(&self, room: &str, token: &str, instance: Option<&str>) {
        tokio::time::timeout(WAIT, async {
            loop {
                let value: Value = self
                    .status(room, token)
                    .await
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if value["instanceId"].as_str() == instance
                    && value["connected"].as_bool() == Some(instance.is_some())
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("expected room readiness");
    }

    fn tap(&self, room: &str, token: &str, body: &Value) -> reqwest::RequestBuilder {
        self.client
            .request(
                Method::POST,
                format!("{}{ROOMS}/{room}/actions/tap", self.https),
            )
            .bearer_auth(token)
            .json(body)
    }

    fn snapshot(&self, room: &str, token: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{ROOMS}/{room}/screen/latest.jpg", self.https))
            .bearer_auth(token)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credentials {
    device_token: String,
    controller_token: String,
}

fn phone_client(root: &Path, token: &str) -> client::Client {
    let mut config = client::Config::default();
    config.connect.version = vec!["moq-transport-22".parse().unwrap()];
    config.connect.tls.root = vec![root.to_owned()];
    config
        .init()
        .unwrap()
        .with_reconnect(false)
        .with_credentials(setup::Token {
            kind: setup::Token::OUT_OF_BAND,
            value: token.as_bytes().to_vec(),
        })
}

#[path = "drag_tests.rs"]
mod drag_tests;

struct Phone {
    connection: Connection,
    _route: origin::Route,
    _catalog: track::Producer,
    incoming: origin::Producer,
    commands_namespace: String,
    results: track::Producer,
    screenshots: Option<track::Producer>,
}

impl Phone {
    async fn connect(hub: &Hub, room: &str, control: &str, token: &str) -> Self {
        Self::with_snapshot_support(hub, room, control, token, false).await
    }

    async fn with_snapshot_support(
        hub: &Hub,
        room: &str,
        control: &str,
        token: &str,
        supported: bool,
    ) -> Self {
        Self::with_tracks(hub, room, control, token, supported, Vec::new()).await
    }

    async fn with_tracks(
        hub: &Hub,
        room: &str,
        control: &str,
        token: &str,
        supported: bool,
        tracks: Vec<Value>,
    ) -> Self {
        Self::with_actions(hub, room, control, token, supported, tracks, None).await
    }

    async fn with_actions(
        hub: &Hub,
        room: &str,
        control: &str,
        token: &str,
        supported: bool,
        tracks: Vec<Value>,
        actions: Option<Vec<&str>>,
    ) -> Self {
        let capabilities = actions.map_or_else(|| json!({}), |actions| json!({"actions": actions}));
        Self::with_capabilities(hub, room, control, token, supported, tracks, capabilities).await
    }

    async fn with_capabilities(
        hub: &Hub,
        room: &str,
        control: &str,
        token: &str,
        supported: bool,
        tracks: Vec<Value>,
        capabilities: Value,
    ) -> Self {
        // Like the phone, retain recent result groups long enough for an ordered
        // reader to FETCH a group overtaken by another QUIC stream.
        let mut config = origin::Config::default();
        config.pool = moq_net_v22::cache::Pool::new(
            moq_net_v22::cache::Config::default()
                .with_capacity(3 * 1024 * 1024)
                .with_expiry(Duration::from_secs(5)),
        );
        let published = moq_tokio_v22::origin::spawn_config(config);
        let incoming = moq_tokio_v22::origin::spawn();
        let route = published
            .route(format!("remote/{room}/device").as_str(), Default::default())
            .unwrap();
        let commands_namespace = format!("remote/{room}/control/{control}");
        let broadcast = route.broadcast();
        let mut catalog = broadcast
            .create_track("catalog", track::Info::default())
            .unwrap();
        let results = broadcast
            .create_track(
                "results",
                track::Info::default()
                    .with_priority(32)
                    .with_max_age(Duration::from_secs(3)),
            )
            .unwrap();
        let mut catalog_body = json!({"control": {
                "controlSessionId": control, "commandsNamespace": commands_namespace,
                "commandsTrack": "commands", "resultsTrack": "results",
        }});
        catalog_body["control"].as_object_mut().unwrap()
            .extend(capabilities.as_object().unwrap().clone());
        add_media(&mut catalog_body, tracks);
        let screenshots = supported.then(|| {
            catalog_body["control"]["snapshotTrack"] = "screenshots".into();
            broadcast
                .create_track("screenshots", track::Info::default())
                .unwrap()
        });
        send(&mut catalog, 0, &catalog_body);
        let client = phone_client(&hub.dir.join("cert.pem"), token)
            .with_publisher(&published)
            .with_subscriber(incoming.clone());
        let connection = tokio::time::timeout(
            WAIT,
            client.connect(
                format!("moqt://{}/", hub.udp)
                    .parse::<reqwest::Url>()
                    .unwrap(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        Self {
            connection,
            _route: route,
            _catalog: catalog,
            incoming,
            commands_namespace,
            results,
            screenshots,
        }
    }

    fn ready(&mut self, instance: &str) {
        send(
            &mut self.results,
            0,
            &json!({"type": "ready", "version": 1, "instanceId": instance}),
        );
    }

    async fn commands(&self) -> track::Ordered {
        tokio::time::timeout(WAIT, async {
            let mut followed = self
                .incoming
                .consume()
                .follow(self.commands_namespace.as_str(), None)
                .unwrap();
            let broadcast = followed.available().await.unwrap().unwrap();
            broadcast
                .track("commands")
                .unwrap()
                .subscribe(track::Subscription::default().with_ranges([
                    track::Range::from(track::Start::Time(1)).with_order(track::Order::Ascending),
                ]))
                .await
                .unwrap()
                .ordered()
        })
        .await
        .expect("device can subscribe to commands")
    }
}

fn add_media(body: &mut Value, mut tracks: Vec<Value>) {
    // Built-in test devices declare their bindings explicitly on the wire.
    let media: Vec<_> = tracks.iter_mut().map(|track| {
        let name = track["name"].as_str().unwrap().to_owned();
        let is_audio = track["codec"] == "opus";
        track["role"] = if is_audio { "audio" } else { "video" }.into();
        track["isLive"] = true.into();
        if is_audio {
            track["samplerate"] = 48000.into();
            track["channelConfig"] = "2".into();
        }
        let (source, transport) = name.strip_suffix("-datagram")
            .map_or((name.as_str(), "stream"), |source| (source, "datagram"));
        json!({"name":name,"sourceId":source,"transport":transport,"primary":true})
    }).collect();
    body["timescale"] = 1_000_000.into();
    body["tracks"] = tracks.into();
    body["media"] = media.into();
}

fn send(track: &mut track::Producer, seq: u64, body: &Value) {
    track
        .write_frame(frame::Frame::new(
            Timestamp::unscaled(seq),
            serde_json::to_vec(body).unwrap(),
        ))
        .unwrap();
}

async fn next_command(commands: &mut track::Ordered) -> Value {
    tokio::time::timeout(WAIT, async {
        let Some(track::Item::Group(mut group)) = commands.next_item().await.unwrap() else {
            panic!("expected command group");
        };
        let frame = group.read_frame().await.unwrap().unwrap();
        let body: Value = serde_json::from_slice(&frame.payload).unwrap();
        assert_eq!(body["seq"], group.start);
        body
    })
    .await
    .expect("command delivered over QUIC")
}

fn tap_body(id: &str, instance: &str) -> Value {
    json!({"requestId": id, "instanceId": instance, "screenEpoch": "3", "point": {"x": 0.4, "y": 0.6}})
}

#[tokio::test]
async fn only_room_management_requires_a_trusted_tcp_peer() {
    let hub = Hub::start().await;
    let tokens = hub.create("front").await;
    let scope = format!("{}/off-link{ROOMS}", hub.https);
    for (method, suffix) in [
        (Method::GET, ""),
        (Method::POST, ""),
        (Method::DELETE, "/front"),
    ] {
        let res = hub
            .client
            .request(method, format!("{scope}{suffix}"))
            .header(header::COOKIE, &hub.cookie)
            .header("X-Forwarded-For", "127.0.0.1")
            .header("Forwarded", "for=127.0.0.1")
            .json(&json!({"roomId":"unexpected","deviceId":"other"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            res.json::<Value>().await.unwrap(),
            json!({"code":"trusted_network_required"})
        );
    }
    let status = hub
        .client
        .get(format!("{scope}/front/status"))
        .bearer_auth(&tokens.controller_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(status["roomId"], "front");
    assert_eq!(status["connected"], false);
}

#[tokio::test]
async fn authenticated_tap_round_trips_over_https_and_draft22() {
    let hub = Hub::start().await;
    let a = hub.create("room-a").await;
    let b = hub.create("room-b").await;
    assert_eq!(
        hub.client
            .get(format!("{}{ROOMS}/room-a/status", hub.http))
            .bearer_auth(&a.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        hub.client
            .get(format!("{}{ROOMS}", hub.https))
            .bearer_auth(&a.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        hub.status("room-b", &a.controller_token).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        hub.status("room-a", &a.device_token).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let rejected = phone_client(&hub.dir.join("cert.pem"), &a.controller_token);
    assert!(
        tokio::time::timeout(
            WAIT,
            rejected.connect(
                format!("moqt://{}/", hub.udp)
                    .parse::<reqwest::Url>()
                    .unwrap()
            )
        )
        .await
        .unwrap()
        .is_err()
    );
    let body = tap_body("tap-1", "phone-a");
    assert_eq!(
        hub.tap("room-a", &a.controller_token, &body)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let mut phone = Phone::connect(&hub, "room-a", "ctl-a", &a.device_token).await;
    let mut commands = phone.commands().await;
    hub.wait_for("room-a", &a.controller_token, None).await;
    phone.ready("phone-a");
    hub.wait_for("room-a", &a.controller_token, Some("phone-a"))
        .await;
    assert_eq!(
        hub.snapshot("room-a", &a.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_IMPLEMENTED
    );
    hub.wait_for("room-b", &b.controller_token, None).await;
    let mut other = Phone::connect(&hub, "room-b", "ctl-b", &b.device_token).await;
    other.ready("phone-b");
    let mut other_commands = other.commands().await;
    hub.wait_for("room-b", &b.controller_token, Some("phone-b"))
        .await;
    assert_eq!(
        hub.tap(
            "room-a",
            &a.controller_token,
            &tap_body("stale", "previous")
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::CONFLICT
    );

    let action = tokio::spawn(hub.tap("room-a", &a.controller_token, &body).send());
    assert_eq!(
        next_command(&mut commands).await,
        json!({
            "type": "action", "seq": 1, "instanceId": "phone-a", "controlSessionId": "ctl-a",
            "path": "/api/v1/actions/tap", "requestId": "tap-1", "body": body,
        })
    );
    assert_eq!(
        hub.tap(
            "room-a",
            &a.controller_token,
            &tap_body("parallel", "phone-a")
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let other_action = tokio::spawn(
        hub.tap("room-b", &b.controller_token, &tap_body("tap-1", "phone-b"))
            .send(),
    );
    let forwarded = next_command(&mut other_commands).await;
    assert_eq!(forwarded["seq"], 1);
    assert_eq!(forwarded["controlSessionId"], "ctl-b");
    assert_eq!(forwarded["instanceId"], "phone-b");
    send(
        &mut other.results,
        1,
        &json!({
            "type": "result", "instanceId": "phone-b", "requestId": "tap-1",
            "httpStatus": 200, "body": {"ok": true},
        }),
    );
    assert_eq!(
        other_action.await.unwrap().unwrap().status(),
        StatusCode::OK
    );
    assert!(!action.is_finished());
    send(
        &mut phone.results,
        1,
        &json!({
            "type": "result", "instanceId": "phone-a", "requestId": "tap-1",
            "httpStatus": 409, "body": {"code": "stale_screen"},
        }),
    );
    let response = action.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"code": "stale_screen"})
    );
    let persisted = std::fs::read_to_string(hub.dir.join("rooms.json")).unwrap();
    assert!(!persisted.contains(&a.device_token) && !persisted.contains(&a.controller_token));
    let reloaded = RemoteControlService::load(hub.dir.join("rooms.json")).unwrap();
    assert_eq!(
        reloaded.admit(a.device_token.as_bytes()).unwrap().room,
        "room-a"
    );
}

#[tokio::test]
async fn replacement_is_ready_gated_and_delete_revokes_the_route() {
    let hub = Hub::start().await;
    let tokens = hub.create("pair").await;
    let device = &tokens.device_token;
    let controller = &tokens.controller_token;
    let mut first = Phone::connect(&hub, "pair", "ctl-1", device).await;
    first.ready("first");
    hub.wait_for("pair", controller, Some("first")).await;
    let mut original_commands = first.commands().await;
    let stale = Phone::connect(&hub, "pair", "ctl-2", device).await;
    let mut replacement = Phone::connect(&hub, "pair", "ctl-3", device).await;
    let mut replacement_commands = replacement.commands().await;
    hub.wait_for("pair", controller, Some("first")).await;
    let action = tokio::spawn(
        hub.tap("pair", controller, &tap_body("in-flight", "first"))
            .send(),
    );
    assert_eq!(
        next_command(&mut original_commands).await["requestId"],
        "in-flight"
    );
    replacement.ready("second");
    hub.wait_for("pair", controller, Some("second")).await;
    let response = action.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "action_outcome_unknown"
    );
    let _ = tokio::time::timeout(WAIT, first.connection.closed())
        .await
        .unwrap();
    let mut stale = stale;
    stale.ready("stale");
    let _ = tokio::time::timeout(WAIT, stale.connection.closed())
        .await
        .unwrap();
    hub.wait_for("pair", controller, Some("second")).await;

    let action = tokio::spawn(
        hub.tap("pair", controller, &tap_body("next", "second"))
            .send(),
    );
    assert_eq!(
        next_command(&mut replacement_commands).await["requestId"],
        "next"
    );
    send(
        &mut replacement.results,
        1,
        &json!({
            "type": "result", "instanceId": "second", "requestId": "next",
            "httpStatus": 200, "body": {"ok": true},
        }),
    );
    assert_eq!(action.await.unwrap().unwrap().status(), StatusCode::OK);
    replacement.connection.abort(SessionError::Cancel.into());
    hub.wait_for("pair", controller, None).await;

    let mut active = Phone::connect(&hub, "pair", "ctl-4", device).await;
    active.ready("third");
    hub.wait_for("pair", controller, Some("third")).await;
    hub.delete("pair").await;
    let _ = tokio::time::timeout(WAIT, active.connection.closed())
        .await
        .unwrap();
    assert_eq!(
        hub.status("pair", controller).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let reloaded = RemoteControlService::load(hub.dir.join("rooms.json")).unwrap();
    assert!(reloaded.admit(device.as_bytes()).is_none());
}

#[tokio::test]
async fn pending_action_timeout_keeps_heartbeats_and_closes_the_link() {
    let hub = Hub::start().await;
    let tokens = hub.create("pair").await;
    let mut phone = Phone::connect(&hub, "pair", "ctl-1", &tokens.device_token).await;
    let mut commands = phone.commands().await;
    phone.ready("phone");
    hub.wait_for("pair", &tokens.controller_token, Some("phone"))
        .await;
    let action = tokio::spawn(
        hub.tap(
            "pair",
            &tokens.controller_token,
            &tap_body("no-reply", "phone"),
        )
        .send(),
    );
    assert_eq!(next_command(&mut commands).await["type"], "action");
    let ping = next_command(&mut commands).await;
    assert_eq!(ping["type"], "ping");
    assert_eq!(ping["seq"], 2);
    let response = action.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "action_outcome_unknown"
    );
    let _ = tokio::time::timeout(WAIT, phone.connection.closed())
        .await
        .unwrap();
    hub.wait_for("pair", &tokens.controller_token, None).await;
}

// A real 16x16 JPEG, padded with valid JPEG comment segments to exceed a QUIC
// stream receive window and the old control-only cache size.
fn jpeg(size: usize) -> Vec<u8> {
    use base64::Engine;
    let tiny = base64::engine::general_purpose::STANDARD
        .decode(concat!(
            "/9j/4AAQSkZJRgABAgAAAQABAAD//gAQTGF2YzYyLjExLjEwMAD/2wBDAAgEBAQEBAUF",
            "BQUFBQYGBgYGBgYGBgYGBgYHBwcICAgHBwcGBgcHCAgICAkJCQgICAgJCQoKCgwMCwsO",
            "Dg4RERT/xABMAAEBAAAAAAAAAAAAAAAAAAAABgEBAQAAAAAAAAAAAAAAAAAABQcQAQAAAAAAAA",
            "AAAAAAAAAAAAARAQAAAAAAAAAAAAAAAAAAAAD/wAARCAAQABADASIAAhEAAxEA/9oADAMBAAIR",
            "AxEAPwCZAKp+/9k="
        ))
        .unwrap();
    let mut large = tiny[..2].to_vec();
    let mut padding = size - tiny.len();
    while padding > 0 {
        let segment = padding.min(60_000);
        assert!(segment >= 4);
        large.extend_from_slice(&[0xff, 0xfe]);
        large.extend_from_slice(&((segment - 2) as u16).to_be_bytes());
        large.resize(large.len() + segment - 4, b'x');
        padding -= segment;
    }
    large.extend_from_slice(&tiny[2..]);
    large
}

fn snapshot_result(key: u64, frame: &str, size: usize) -> Value {
    json!({"type":"snapshot","seq":key,"instanceId":"phone","httpStatus":200,"body":{
        "instanceId":"phone","frameId":frame,"screenEpoch":"7","image":{"mimeType":"image/jpeg","bytes":size}
    }})
}

#[tokio::test]
async fn room_snapshot_supplies_the_tap_reference_without_blocking_actions() {
    let hub = Hub::start().await;
    let tokens = hub.create("room").await;
    let other = hub.create("other").await;
    let controller = &tokens.controller_token;
    let mut phone =
        Phone::with_snapshot_support(&hub, "room", "ctl", &tokens.device_token, true).await;
    let mut commands = phone.commands().await;
    phone.ready("phone");
    hub.wait_for("room", controller, Some("phone")).await;
    let status: Value = hub.status("room", controller).await.json().await.unwrap();
    assert_eq!(status["snapshotSupported"], true);
    assert_eq!(
        hub.snapshot("room", &other.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let picture = tokio::spawn(hub.snapshot("room", controller).send());
    let request = next_command(&mut commands).await;
    assert_eq!(
        request,
        json!({"type":"snapshot","seq":1,"controlSessionId":"ctl","instanceId":"phone"})
    );
    assert_eq!(
        hub.snapshot("room", controller)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // A pending capture doesn't take the room's action slot. The phone can
    // report a stale reference before its independent capture completes.
    let tap = tokio::spawn(
        hub.tap("room", controller, &tap_body("before", "phone"))
            .send(),
    );
    let cmd = next_command(&mut commands).await;
    assert_eq!(
        (cmd["type"].as_str(), cmd["seq"].as_u64()),
        (Some("action"), Some(2))
    );
    send(
        &mut phone.results,
        1,
        &json!({"type":"result","requestId":"before","instanceId":"phone",
        "httpStatus":409,"body":{"code":"stale_screen"}}),
    );
    assert_eq!(tap.await.unwrap().unwrap().status(), StatusCode::CONFLICT);
    let bytes = jpeg(180_236);
    phone
        .screenshots
        .as_mut()
        .unwrap()
        .write_frame(frame::Frame::new(Timestamp::unscaled(1), bytes.clone()))
        .unwrap();
    send(
        &mut phone.results,
        2,
        &snapshot_result(1, "42", bytes.len()),
    );
    let response = picture.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()["x-frame-id"], "42");
    assert_eq!(response.headers()["x-screen-epoch"], "7");
    let meta: Value =
        serde_json::from_slice(response.headers()["x-frame-metadata"].as_bytes()).unwrap();
    assert_eq!(
        meta,
        json!({"instanceId":"phone","frameId":"42","screenEpoch":"7"})
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), bytes.as_slice());
    let body = json!({"requestId":"shown","instanceId":meta["instanceId"],"frameId":meta["frameId"],
                      "point":{"x":0.25,"y":0.75}});
    let tap = tokio::spawn(hub.tap("room", controller, &body).send());
    assert_eq!(next_command(&mut commands).await["body"], body);
    send(
        &mut phone.results,
        3,
        &json!({"type":"result","requestId":"shown","instanceId":"phone",
        "httpStatus":200,"body":{"ok":true}}),
    );
    assert_eq!(tap.await.unwrap().unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn late_or_failed_snapshots_do_not_reuse_a_picture_or_disconnect_control() {
    let hub = Hub::start().await;
    let tokens = hub.create("room").await;
    let controller = &tokens.controller_token;
    let mut phone =
        Phone::with_snapshot_support(&hub, "room", "ctl", &tokens.device_token, true).await;
    let mut commands = phone.commands().await;
    phone.ready("phone");
    hub.wait_for("room", controller, Some("phone")).await;
    let first = tokio::spawn(hub.snapshot("room", controller).send());
    let old = next_command(&mut commands).await["seq"].as_u64().unwrap();
    assert_eq!(next_command(&mut commands).await["type"], "ping");
    let timeout = first.await.unwrap().unwrap();
    assert_eq!(timeout.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        timeout.json::<Value>().await.unwrap(),
        json!({"code":"snapshot_timeout"})
    );

    let second = tokio::spawn(hub.snapshot("room", controller).send());
    let key = next_command(&mut commands).await["seq"].as_u64().unwrap();
    assert!(key > old);
    send(&mut phone.results, 1, &snapshot_result(old, "41", 128));
    send(
        &mut phone.results,
        2,
        &json!({"type":"snapshot","seq":key,"instanceId":"phone",
        "httpStatus":503,"body":{"code":"capture_unavailable"}}),
    );
    let failure = second.await.unwrap().unwrap();
    assert_eq!(failure.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        failure.json::<Value>().await.unwrap(),
        json!({"code":"capture_unavailable"})
    );

    let third = tokio::spawn(hub.snapshot("room", controller).send());
    let key = next_command(&mut commands).await["seq"].as_u64().unwrap();
    phone
        .screenshots
        .as_mut()
        .unwrap()
        .write_frame(frame::Frame::new(
            Timestamp::unscaled(key),
            b"not an image".as_slice(),
        ))
        .unwrap();
    send(&mut phone.results, 3, &snapshot_result(key, "43", 12));
    let invalid = third.await.unwrap().unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        invalid.json::<Value>().await.unwrap(),
        json!({"code":"invalid_snapshot"})
    );
    hub.wait_for("room", controller, Some("phone")).await;
}

#[tokio::test]
async fn replacement_cancels_old_capture_even_for_the_same_phone_instance() {
    let hub = Hub::start().await;
    let tokens = hub.create("room").await;
    let controller = &tokens.controller_token;
    let mut phone =
        Phone::with_snapshot_support(&hub, "room", "old", &tokens.device_token, true).await;
    let mut commands = phone.commands().await;
    phone.ready("phone");
    hub.wait_for("room", controller, Some("phone")).await;
    let old = tokio::spawn(hub.snapshot("room", controller).send());
    assert_eq!(next_command(&mut commands).await["type"], "snapshot");
    let mut new = Phone::connect(&hub, "room", "new", &tokens.device_token).await;
    new.ready("phone");
    let response = tokio::time::timeout(WAIT, old)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"code":"device_connection_changed"})
    );
    assert_eq!(
        hub.snapshot("room", controller)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_IMPLEMENTED
    );
}

#[tokio::test]
async fn snapshot_size_limit_is_inclusive_and_rejects_oversized_metadata() {
    let hub = Hub::start().await;
    let tokens = hub.create("pair").await;
    let mut phone =
        Phone::with_snapshot_support(&hub, "pair", "ctl", &tokens.device_token, true).await;
    let mut commands = phone.commands().await;
    phone.ready("phone");
    hub.wait_for("pair", &tokens.controller_token, Some("phone"))
        .await;
    let image = jpeg(2 * 1024 * 1024);
    let shot = tokio::spawn(hub.snapshot("pair", &tokens.controller_token).send());
    let key = next_command(&mut commands).await["seq"].as_u64().unwrap();
    phone
        .screenshots
        .as_mut()
        .unwrap()
        .write_frame(frame::Frame::new(Timestamp::unscaled(key), image.clone()))
        .unwrap();
    send(
        &mut phone.results,
        1,
        &snapshot_result(key, "20", image.len()),
    );
    let response = shot.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let actual = response.bytes().await.unwrap();
    assert!(
        actual.as_ref() == image.as_slice(),
        "JPEG mismatch at the 2 MiB boundary"
    );
    let shot = tokio::spawn(hub.snapshot("pair", &tokens.controller_token).send());
    let key = next_command(&mut commands).await["seq"].as_u64().unwrap();
    send(
        &mut phone.results,
        2,
        &snapshot_result(key, "21", image.len() + 1),
    );
    let rejected = shot.await.unwrap().unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        rejected.json::<Value>().await.unwrap(),
        json!({"code":"invalid_snapshot"})
    );
    hub.wait_for("pair", &tokens.controller_token, Some("phone"))
        .await;
}

#[tokio::test]
async fn idle_room_stays_controllable_beyond_phone_read_timeout() {
    let hub = Hub::start().await;
    let tokens = hub.create("pair").await;
    let mut phone = Phone::connect(&hub, "pair", "ctl", &tokens.device_token).await;
    let mut commands = phone.commands().await;
    let start = Instant::now();
    phone.ready("phone");
    for seq in 1..=4 {
        assert_eq!(
            next_command(&mut commands).await,
            json!({
                "type":"ping","seq":seq,"instanceId":"phone","controlSessionId":"ctl"
            })
        );
    }
    assert!(start.elapsed() > Duration::from_secs(10));
    let action = tokio::spawn(
        hub.tap(
            "pair",
            &tokens.controller_token,
            &tap_body("after-idle", "phone"),
        )
        .send(),
    );
    let cmd = next_command(&mut commands).await;
    assert_eq!(cmd["seq"], 5);
    assert_eq!(cmd["requestId"], "after-idle");
    send(
        &mut phone.results,
        1,
        &json!({"type":"result","requestId":"after-idle","instanceId":"phone",
        "httpStatus":200,"body":{"ok":true}}),
    );
    assert_eq!(action.await.unwrap().unwrap().status(), StatusCode::OK);
}
