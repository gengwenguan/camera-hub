use super::*;
use base64::Engine;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use moq_net_v22::Timescale;
#[path = "datagrams_tests.rs"]
mod packet_tests;

// A 32x32 Constrained Baseline Annex B GOP and a 48 kHz stereo Opus packet,
// encoded with FFmpeg. These are encoded bytes, not a simulated transport.
const IDR: &str =
    "AAAAAWdCwArZCWwEQAAAAwBAAAAFI8SJkgAAAAFoy4PLIAAAAAFliIQEvEYoAAnhxwABEyjgACevJ114";
const DELTA1: &str = "AAAAAUGaOAr5YA==";
const DELTA2: &str = "AAAAAUGaVALeWA==";
const OPUS: &str = "fIf8tLVje4P1sAApqjAi3UJ2LY/myfY1BvC6MSf4F4wf/JBPv4Bwp0cJY0npPpExO5eoKZHO1hDdlO3CovCOJsGZiKsRnkznjtN4k9DzRnK0Zg7Q";

fn packet(instance: &str, pts: u64, sample: &str) -> Bytes {
    let mut meta = if sample == OPUS {
        json!({"type":"audio","codec":"opus","channels":2,"sampleRate":48000})
    } else {
        json!({"type":"frame","codec":"avc1.42c00a","keyFrame":sample == IDR,"screenEpoch":"7",
               "width":32,"height":32,"sourceWidth":32,"sourceHeight":32})
    };
    meta["instanceId"] = instance.into();
    meta["generation"] = "1".into();
    meta["timestampUs"] = pts.to_string().into();
    meta["version"] = 1.into();
    let json = serde_json::to_vec(&meta).unwrap();
    let mut bytes = BytesMut::new();
    bytes.put_u32(json.len() as u32);
    bytes.extend_from_slice(&json);
    bytes.extend_from_slice(
        &base64::engine::general_purpose::STANDARD
            .decode(sample)
            .unwrap(),
    );
    bytes.freeze()
}

fn frame(pts: u64, packet: &Bytes) -> frame::Frame {
    frame::Frame::new(Timestamp::from_micros(pts).unwrap(), packet.clone())
}

fn media_request(hub: &Hub, room: &str, token: &str, kind: &str) -> reqwest::RequestBuilder {
    hub.client
        .get(format!("{}{ROOMS}/{room}/screen/{kind}", hub.https))
        .bearer_auth(token)
}

fn ticket_request(hub: &Hub, room: &str, token: &str) -> reqwest::RequestBuilder {
    hub.client.post(format!("{}{ROOMS}/{room}/media/ticket", hub.https)).bearer_auth(token)
}

async fn ticket(hub: &Hub, room: &str, token: &str) -> String {
    let response = ticket_request(hub, room, token).send().await.unwrap().error_for_status().unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let info: Value = response.json().await.unwrap();
    assert_eq!(info["port"], hub.udp.port());
    assert_eq!(info["path"], "/api/v1/remote-control/media/moq");
    assert_eq!(info["namespace"], "room-media");
    assert_eq!(info["catalogTrack"], "catalog");
    assert!(info.get("mediaDatagramSupported").is_none());
    assert_eq!(info["instanceId"], "phone");
    assert_eq!(info["expiresInMs"], 10_000);
    info["ticket"].as_str().unwrap().into()
}

async fn connect_viewer(
    hub: &Hub, token: &str, path: &str, incoming: &origin::Producer,
) -> Result<Connection, moq_tokio_v22::Error> {
    tokio::time::timeout(WAIT, phone_client(&hub.dir.join("cert.pem"), token)
        .with_subscriber(incoming.clone())
        .connect(format!("https://{}{path}", hub.udp).parse::<reqwest::Url>().unwrap())).await.unwrap()
}

async fn next_media_frame(group: &mut moq_net_v22::group::Consumer) -> frame::Frame {
    tokio::time::timeout(WAIT, group.read_frame()).await.unwrap().unwrap().unwrap()
}

async fn next_media_group(reader: &mut track::Ordered) -> moq_net_v22::group::Consumer {
    tokio::time::timeout(WAIT, async {
        loop {
            match reader.next_item().await.unwrap() {
                Some(track::Item::Group(group)) => return group,
                Some(track::Item::Gap { .. }) => (),
                _ => panic!("viewer media track closed"),
            }
        }
    }).await.unwrap()
}

async fn read_catalog(b: &moq_net_v22::broadcast::Consumer) -> track::Ordered {
    b.track("catalog").unwrap().subscribe(None).await.unwrap().ordered()
}

async fn next_catalog(reader: &mut track::Ordered) -> Value {
    let frame = next_media_frame(&mut next_media_group(reader).await).await;
    let catalog: Value = serde_json::from_slice(&frame.payload).unwrap();
    assert_eq!(catalog["version"], 1);
    assert_eq!(catalog["revision"], frame.timestamp.value());
    catalog
}

fn catalog_track<'a>(catalog: &'a Value, kind: &str, transport: &str) -> &'a str {
    catalog["tracks"].as_array().unwrap().iter().find(|item|
        item["kind"] == kind && item["transport"] == transport && item["primary"] == true
    ).unwrap()["name"].as_str().unwrap()
}

#[tokio::test]
async fn live_catalog_reconciles_tracks_without_resetting_unchanged_video() {
    let hub = Hub::start().await;
    let keys = hub.create("catalog").await;
    let mut phone = Phone::connect(&hub, "catalog", "ctl", &keys.device_token).await;
    let info = track::Info::default().with_timescale(Timescale::MICRO)
        .with_max_age(Duration::from_millis(500));
    let mut video = phone._route.broadcast().create_track("main-screen", info.clone()).unwrap();
    let mut audio = phone._route.broadcast().create_track("system-audio", info).unwrap();
    phone.ready("phone");
    hub.wait_for("catalog", &keys.controller_token, Some("phone")).await;

    let incoming = moq_tokio_v22::origin::spawn();
    let credential = ticket(&hub, "catalog", &keys.controller_token).await;
    let _connection = connect_viewer(&hub, &credential, viewer::ENDPOINT, &incoming).await.unwrap();
    let mut found = incoming.consume().follow("room-media", None).unwrap();
    let broadcast = tokio::time::timeout(WAIT, found.available()).await.unwrap().unwrap().unwrap();
    let mut directory = read_catalog(&broadcast).await;
    assert_eq!(next_catalog(&mut directory).await["tracks"], json!([]));

    let mut update = json!({
        "timescale":1000000,
        "tracks":[{"name":"main-screen","packaging":"ai-control.screen.v1",
                   "role":"video","isLive":true}],
        "media":[{"name":"main-screen","sourceId":"screen","transport":"stream","primary":true}]
    });
    send(&mut phone._catalog, 1, &update);
    let first = next_catalog(&mut directory).await;
    assert_eq!(first["tracks"][0]["sourceId"], "screen");
    assert!(first["tracks"][0].get("codec").is_none());
    assert!(!video.demand().wanted());
    let video_name = catalog_track(&first, "video", "stream");
    let mut downstream = broadcast.track(video_name).unwrap().subscribe(None).await.unwrap().ordered();
    demand(&video, true).await;
    let first_frame = packet("phone", 1_000_000, IDR);
    video.write_frame(frame(1_000_000, &first_frame)).unwrap();
    assert_eq!(next_media_frame(&mut next_media_group(&mut downstream).await).await.payload, first_frame);

    // The private results track must never be exported, even with valid-looking format metadata.
    let mut invalid = update.clone();
    invalid["tracks"][0]["name"] = "results".into();
    invalid["media"][0]["name"] = "results".into();
    send(&mut phone._catalog, 2, &invalid);
    assert!(tokio::time::timeout(Duration::from_millis(120), directory.next_item()).await.is_err());

    update["tracks"][0]["codec"] = "avc1.42c00a".into();
    update["tracks"].as_array_mut().unwrap().push(json!({"name":"system-audio","packaging":"ai-control.audio.v1",
        "role":"audio","isLive":true,"codec":"opus","samplerate":48000,"channelConfig":"2"}));
    update["media"].as_array_mut().unwrap().push(json!({"name":"system-audio","sourceId":"speaker",
        "transport":"stream","primary":true}));
    send(&mut phone._catalog, 3, &update);
    let second = next_catalog(&mut directory).await;
    assert_eq!(second["revision"], first["revision"].as_u64().unwrap() + 1);
    assert_eq!(catalog_track(&second, "video", "stream"), video_name);
    assert_eq!(second["tracks"][0]["codec"], "avc1.42c00a");
    let old_audio = catalog_track(&second, "audio", "stream");
    let mut downstream_audio = broadcast.track(old_audio).unwrap().subscribe(None).await.unwrap().ordered();
    demand(&audio, true).await;
    let sound = packet("phone", 1_030_000, OPUS);
    audio.write_frame(frame(1_030_000, &sound)).unwrap();
    assert_eq!(next_media_frame(&mut next_media_group(&mut downstream_audio).await).await.payload, sound);

    let mut removal = update.clone();
    removal["tracks"].as_array_mut().unwrap().pop();
    removal["media"].as_array_mut().unwrap().pop();
    send(&mut phone._catalog, 4, &removal);
    let third = next_catalog(&mut directory).await;
    assert_eq!(third["tracks"].as_array().unwrap().len(), 1);
    demand(&audio, false).await; // The viewer still owns its old subscription.
    assert!(video.demand().wanted());
    let latest = packet("phone", 1_500_000, IDR);
    video.write_frame(frame(1_500_000, &latest)).unwrap();
    assert_eq!(next_media_frame(&mut next_media_group(&mut downstream).await).await.payload, latest);

    send(&mut phone._catalog, 5, &update);
    let fourth = next_catalog(&mut directory).await;
    assert_ne!(catalog_track(&fourth, "audio", "stream"), old_audio);
    assert_eq!(catalog_track(&fourth, "video", "stream"), video_name);
    drop(downstream_audio);
}

#[tokio::test]
async fn webtransport_viewer_forwards_original_video_and_audio_without_control_routes() {
    let hub = Hub::start().await;
    let a = hub.create("a").await;
    let b = hub.create("b").await;
    let (_phone, video, mut audio) = publishing(&hub, "a", "ctrl-a", &a).await;
    let (_other, _other_video, _other_audio) = publishing(&hub, "b", "ctrl-b", &b).await;
    for token in ["", &a.device_token, &b.controller_token] {
        assert_eq!(ticket_request(&hub, "a", token).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
    let spec = guide_tests::document(&hub, "a", &a.controller_token).await;
    assert_eq!(spec["x-room-context"]["mediaMoqSupported"], true);
    assert_eq!(spec["paths"]["/media/ticket"]["post"]["operationId"], "issueRoomMediaTicket");

    let incoming = moq_tokio_v22::origin::spawn();
    let path = "/api/v1/remote-control/media/moq";
    let credential = ticket(&hub, "a", &a.controller_token).await;
    assert!(connect_viewer(&hub, &a.device_token, path, &incoming).await.is_err());
    assert!(connect_viewer(&hub, &a.controller_token, path, &incoming).await.is_err());
    assert!(connect_viewer(&hub, &credential, "/wrong", &incoming).await.is_err());
    let connection = connect_viewer(&hub, &credential, path, &incoming).await.unwrap();
    assert!(connect_viewer(&hub, &credential, path, &incoming).await.is_err());
    let mut found = incoming.consume().follow("room-media", None).unwrap();
    let broadcast = tokio::time::timeout(WAIT, found.available()).await.unwrap().unwrap().unwrap();
    for wrong in ["remote/a/device", "remote/b/device", "remote/a/control/ctrl-a"] {
        let mut found = incoming.consume().follow(wrong, None).unwrap();
        assert!(!matches!(tokio::time::timeout(Duration::from_millis(100), found.available()).await, Ok(Ok(Some(_)))));
    }
    for wrong in ["commands", "results", "screenshots", "video", "audio"] {
        if let Ok(track) = broadcast.track(wrong) {
            assert!(!matches!(tokio::time::timeout(Duration::from_millis(100), track.subscribe(None)).await, Ok(Ok(_))));
        }
    }

    let catalog = next_catalog(&mut read_catalog(&broadcast).await).await;
    assert!(!video.demand().wanted() && !audio.demand().wanted());
    let mut downstream_video = broadcast.track(catalog_track(&catalog, "video", "stream")).unwrap().subscribe(None).await.unwrap().ordered();
    demand(&video, true).await;
    assert!(!audio.demand().wanted());
    let first = packet("phone", 1_000_000, IDR);
    let second = packet("phone", 1_033_333, DELTA1);
    let mut g = video.append_group(frame(1_000_000, &first)).unwrap();
    g.write_frame(frame(1_033_333, &second)).unwrap();
    g.finish().unwrap();
    let mut received = next_media_group(&mut downstream_video).await;
    assert_eq!(received.start, 1_000_000);
    assert_eq!(next_media_frame(&mut received).await.payload, first);
    let frame = next_media_frame(&mut received).await;
    assert_eq!(frame.payload, second);
    assert_eq!(frame.timestamp.value(), 1_033_333);
    drop(received);

    let mut downstream_audio = broadcast.track(catalog_track(&catalog, "audio", "stream")).unwrap().subscribe(None).await.unwrap().ordered();
    demand(&audio, true).await;
    let sound = packet("phone", 1_050_000, OPUS);
    audio.write_frame(self::frame(1_050_000, &sound)).unwrap();
    assert_eq!(next_media_frame(&mut next_media_group(&mut downstream_audio).await).await.payload, sound);
    drop(downstream_audio);
    demand(&audio, false).await;
    assert!(video.demand().wanted());

    let stale_ticket = ticket(&hub, "a", &a.controller_token).await;
    hub.delete("a").await;
    let _ = tokio::time::timeout(WAIT, connection.closed()).await.unwrap();
    demand(&video, false).await;
    assert!(connect_viewer(&hub, &stale_ticket, path, &incoming).await.is_err());
    hub.wait_for("b", &b.controller_token, Some("phone")).await;
}

#[tokio::test]
async fn webtransport_viewer_and_https_share_media_viewer_capacity() {
    let hub = Hub::start().await;
    let tokens = hub.create("room").await;
    let (_phone, mut video, _audio) = publishing(&hub, "room", "control", &tokens).await;
    let incoming = moq_tokio_v22::origin::spawn();
    let credential = ticket(&hub, "room", &tokens.controller_token).await;
    let connection = connect_viewer(&hub, &credential, "/api/v1/remote-control/media/moq", &incoming).await.unwrap();
    let mut followed = incoming.consume().follow("room-media", None).unwrap();
    let broadcast = tokio::time::timeout(WAIT, followed.available()).await.unwrap().unwrap().unwrap();
    let catalog = next_catalog(&mut read_catalog(&broadcast).await).await;
    let mut read = broadcast.track(catalog_track(&catalog, "video", "stream")).unwrap().subscribe(None).await.unwrap().ordered();
    demand(&video, true).await;
    let first = packet("phone", 1_000_000, IDR);
    video.write_frame(frame(1_000_000, &first)).unwrap();
    assert_eq!(next_media_frame(&mut next_media_group(&mut read).await).await.payload, first);

    let mut viewers = Vec::new();
    for index in 1..=3 {
        let task = tokio::spawn(media_request(&hub, "room", &tokens.controller_token, "video").send());
        tokio::time::sleep(Duration::from_millis(40)).await;
        let pts = 1_000_000 + index * 50_000;
        video.write_frame(frame(pts, &packet("phone", pts, IDR))).unwrap();
        viewers.push(Reader::from(task).await);
    }
    let extra = media_request(&hub, "room", &tokens.controller_token, "video").send().await.unwrap();
    assert_eq!(extra.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(read);
    drop(viewers);
    connection.abort(SessionError::Cancel.into());
    demand(&video, false).await;
}

async fn publishing(
    hub: &Hub,
    room: &str,
    control: &str,
    tokens: &Credentials,
) -> (Phone, track::Producer, track::Producer) {
    let mut phone = Phone::with_tracks(hub, room, control, &tokens.device_token, false, vec![
        json!({"name":"video","packaging":"ai-control.screen.v1","role":"video","isLive":true}),
        json!({"name":"audio","packaging":"ai-control.audio.v1","role":"audio","codec":"opus","isLive":true}),
    ]).await;
    let info = track::Info::default()
        .with_timescale(Timescale::MICRO)
        .with_max_age(Duration::from_millis(500));
    let video = phone
        ._route
        .broadcast()
        .create_track("video", info.clone())
        .unwrap();
    let audio = phone
        ._route
        .broadcast()
        .create_track("audio", info)
        .unwrap();
    phone.ready("phone");
    hub.wait_for(room, &tokens.controller_token, Some("phone"))
        .await;
    (phone, video, audio)
}

async fn demand(track: &track::Producer, target: bool) {
    let mut demand = track.demand();
    tokio::time::timeout(WAIT, async {
        while demand.wanted() != target {
            demand.wanted_changed().await.unwrap();
        }
    })
    .await
    .expect("phone observes subscriber demand change");
}

struct Reader {
    response: Response,
    bytes: BytesMut,
}

impl Reader {
    async fn from(task: JoinHandle<Result<Response, reqwest::Error>>) -> Self {
        let response = tokio::time::timeout(WAIT, task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        Self {
            response,
            bytes: BytesMut::new(),
        }
    }

    async fn next(&mut self) -> Bytes {
        tokio::time::timeout(WAIT, async {
            loop {
                if self.bytes.len() >= 4 {
                    let len = u32::from_be_bytes(self.bytes[..4].try_into().unwrap()) as usize;
                    assert!(len <= 256 * 1024);
                    if self.bytes.len() >= 4 + len {
                        self.bytes.advance(4);
                        return self.bytes.split_to(len).freeze();
                    }
                }
                self.bytes
                    .extend_from_slice(&self.response.chunk().await.unwrap().expect("media ended"));
            }
        })
        .await
        .expect("next live packet")
    }

    async fn eof(&mut self) {
        assert!(self.bytes.is_empty());
        assert!(
            tokio::time::timeout(WAIT, self.response.chunk())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn reliable_video_and_audio_relay_on_demand_while_control_stays_live() {
    let hub = Hub::start().await;
    let a = hub.create("a").await;
    let b = hub.create("b").await;
    let (mut phone, video, mut audio) = publishing(&hub, "a", "ctrl-a", &a).await;
    let mut commands = phone.commands().await;
    let token = &a.controller_token;
    let status: Value = hub.status("a", token).await.json().await.unwrap();
    assert_eq!(
        (
            status["videoSupported"].as_bool(),
            status["audioSupported"].as_bool()
        ),
        (Some(true), Some(true))
    );
    assert_eq!(
        media_request(&hub, "a", &b.controller_token, "video")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        media_request(&hub, "a", &a.device_token, "audio")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        hub.client
            .get(format!("{}{ROOMS}/a/screen/video", hub.http))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        hub.client
            .head(format!("{}{ROOMS}/a/screen/video", hub.https))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(!video.demand().wanted() && !audio.demand().wanted());

    let stream = tokio::spawn(media_request(&hub, "a", token, "video").send());
    demand(&video, true).await;
    assert!(!audio.demand().wanted());
    let key = packet("phone", 1_000_000, IDR);
    let mut gop = video.append_group(frame(1_000_000, &key)).unwrap();
    // Open GOP: the first HTTPS packet must not wait for the group FIN.
    let mut v = Reader::from(stream).await;
    assert_eq!(v.next().await, key);
    let ack = next_command(&mut commands).await;
    assert_eq!(
        ack,
        json!({"type":"videoConsumed","seq":1,"timestampUs":"1000000","instanceId":"phone","controlSessionId":"ctrl-a"})
    );
    let stream = tokio::spawn(media_request(&hub, "a", token, "audio").send());
    demand(&audio, true).await;
    let opus = packet("phone", 1_030_000, OPUS);
    audio.write_frame(frame(1_030_000, &opus)).unwrap();
    let mut sound = Reader::from(stream).await;
    assert_eq!(sound.next().await, opus);
    let tap = tokio::spawn(hub.tap("a", token, &tap_body("watching", "phone")).send());
    let action = next_command(&mut commands).await;
    assert_eq!(action["requestId"], "watching");
    assert_eq!(action["seq"], 2);
    send(
        &mut phone.results,
        1,
        &json!({"type":"result","requestId":"watching","instanceId":"phone","httpStatus":200,"body":{"ok":true}}),
    );
    assert_eq!(tap.await.unwrap().unwrap().status(), StatusCode::OK);
    for (pts, sample) in [(1_100_000, DELTA1), (1_200_000, DELTA2)] {
        let delta = packet("phone", pts, sample);
        gop.write_frame(frame(pts, &delta)).unwrap();
        assert_eq!(v.next().await, delta);
        assert_eq!(
            next_command(&mut commands).await["timestampUs"],
            pts.to_string()
        );
    }
    drop(sound);
    demand(&audio, false).await;
    assert!(video.demand().wanted());
    gop.finish().unwrap();
    drop(v);
    demand(&video, false).await;
    hub.wait_for("a", token, Some("phone")).await;
}

#[tokio::test]
async fn room_media_isolated_across_rooms_replacement_and_revocation() {
    let hub = Hub::start().await;
    let a = hub.create("a").await;
    let b = hub.create("b").await;
    let (_first, av, _) = publishing(&hub, "a", "old", &a).await;
    let (_other, bv, _) = publishing(&hub, "b", "old", &b).await;
    let ar = tokio::spawn(media_request(&hub, "a", &a.controller_token, "video").send());
    let br = tokio::spawn(media_request(&hub, "b", &b.controller_token, "video").send());
    demand(&av, true).await;
    demand(&bv, true).await;
    let first = packet("phone", 5, IDR);
    let other = packet("phone", 9, IDR);
    let _ag = av.append_group(frame(5, &first)).unwrap();
    let mut bg = bv.append_group(frame(9, &other)).unwrap();
    let mut ra = Reader::from(ar).await;
    let mut rb = Reader::from(br).await;
    assert_eq!(ra.next().await, first);
    assert_eq!(rb.next().await, other);
    // Same instance ID, but a fresh connection without media.
    let mut replaced = Phone::connect(&hub, "a", "new", &a.device_token).await;
    replaced.ready("phone");
    ra.eof().await;
    assert_eq!(
        media_request(&hub, "a", &a.controller_token, "video")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_IMPLEMENTED
    );
    let delta = packet("phone", 100_009, DELTA1);
    bg.write_frame(frame(100_009, &delta)).unwrap();
    assert_eq!(rb.next().await, delta);
    hub.delete("b").await;
    rb.eof().await;
    assert_eq!(
        media_request(&hub, "b", &b.controller_token, "video")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn invalid_or_silent_track_does_not_break_the_other_capabilities() {
    let hub = Hub::start().await;
    let room = hub.create("test").await;
    let token = &room.controller_token;
    let (_phone, video, mut audio) = publishing(&hub, "test", "ctl", &room).await;
    let opening = tokio::spawn(media_request(&hub, "test", token, "video").send());
    let listening = tokio::spawn(media_request(&hub, "test", token, "audio").send());
    demand(&video, true).await;
    demand(&audio, true).await;
    let opus = packet("another-instance", 250, OPUS);
    audio.write_frame(frame(250, &opus)).unwrap();
    let unavailable = listening.await.unwrap().unwrap();
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        unavailable.json::<Value>().await.unwrap(),
        json!({"code":"media_unavailable"})
    );
    assert!(video.demand().wanted());
    let timeout = opening.await.unwrap().unwrap();
    assert_eq!(timeout.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        timeout.json::<Value>().await.unwrap(),
        json!({"code":"media_start_timeout"})
    );
    demand(&video, false).await;
    demand(&audio, false).await;
    hub.wait_for("test", token, Some("phone")).await;
}

#[tokio::test]
async fn broken_video_group_resumes_with_a_new_idr_not_a_delta() {
    let hub = Hub::start().await;
    let tokens = hub.create("pair").await;
    let (phone, video, _) = publishing(&hub, "pair", "ctl", &tokens).await;
    let mut commands = phone.commands().await;
    let opening =
        tokio::spawn(media_request(&hub, "pair", &tokens.controller_token, "video").send());
    demand(&video, true).await;
    let mut broken = video
        .append_group(frame(100, &packet("phone", 100, DELTA1)))
        .unwrap();
    assert_eq!(next_command(&mut commands).await["timestampUs"], "100");
    assert!(
        !opening.is_finished(),
        "a delta cannot start a video response"
    );
    broken
        .write_frame(frame(101, &packet("phone", 101, DELTA2)))
        .unwrap();
    broken.finish().unwrap();
    let key = packet("phone", 110, IDR);
    let _gop = video.append_group(frame(110, &key)).unwrap();
    let mut viewer = Reader::from(opening).await;
    assert_eq!(viewer.next().await, key);
}

#[tokio::test]
async fn multiple_viewers_release_only_their_own_subscription_and_share_progress() {
    let hub = Hub::start().await;
    let tokens = hub.create("pair").await;
    let (phone, video, audio) = publishing(&hub, "pair", "ctl", &tokens).await;
    let mut commands = phone.commands().await;
    let mut starts = tokio::task::JoinSet::new();
    for _ in 0..4 {
        starts.spawn(media_request(&hub, "pair", &tokens.controller_token, "video").send());
    }
    demand(&video, true).await;
    let mut subscribers = Vec::new();
    let mut pts = 2000;
    let mut tick = tokio::time::interval(Duration::from_millis(40));
    tokio::time::timeout(WAIT,async {
        while !starts.is_empty() {
            tokio::select! {
                _ = tick.tick() => {
                    pts += 40_000;
                    video.append_group(frame(pts,&packet("phone",pts,IDR))).unwrap().finish().unwrap();
                }
                ready = starts.join_next() => {
                    let response = ready.unwrap().unwrap().unwrap();
                    assert_eq!(response.status(),StatusCode::OK);
                    subscribers.push(response);
                }
            }
        }
    }).await.unwrap();
    assert_eq!(
        media_request(&hub, "pair", &tokens.controller_token, "video")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(!audio.demand().wanted());
    let mut remaining = Reader {
        response: subscribers.pop().unwrap(),
        bytes: BytesMut::new(),
    };
    drop(subscribers);
    assert!(video.demand().wanted());
    assert!(!remaining.next().await.is_empty());

    // The phone normally stops after 16 unconfirmed frames. Drive more than
    // one complete credit window on the same room and verify cumulative ACKs.
    for _ in 0..20 {
        pts += 40_000;
        let key = packet("phone", pts, IDR);
        video
            .append_group(frame(pts, &key))
            .unwrap()
            .finish()
            .unwrap();
        tokio::time::timeout(WAIT, async { while remaining.next().await != key {} })
            .await
            .unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                let msg = next_command(&mut commands).await;
                if msg["type"] == "videoConsumed" {
                    let acknowledged: u64 = msg["timestampUs"].as_str().unwrap().parse().unwrap();
                    assert!(acknowledged <= pts);
                    if acknowledged == pts {
                        break;
                    }
                }
            }
        })
        .await
        .unwrap();
    }
    drop(remaining);
    demand(&video, false).await;
}

#[test]
fn validates_screen_v1_cross_repo_golden_envelope() {
    let header = r#"{"version":1,"generation":"1","screenEpoch":"7","timestampUs":"1033333","codec":"avc1.42c00a","width":32,"height":32,"keyFrame":true}"#;
    let mut raw = BytesMut::new();
    raw.put_u32(header.len() as u32);
    raw.extend_from_slice(header.as_bytes());
    raw.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88]);
    let frozen = raw.freeze();
    let header_len = u32::from_be_bytes(frozen[..4].try_into().unwrap()) as usize;
    let parsed: Value = serde_json::from_slice(&frozen[4..4 + header_len]).unwrap();
    assert_eq!(parsed["version"], 1);
    assert_eq!(parsed["timestampUs"], "1033333");
    assert_eq!(parsed["codec"], "avc1.42c00a");
    assert_eq!(parsed["keyFrame"], true);
    assert_eq!(
        &frozen[4 + header_len..],
        &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88]
    );
}
