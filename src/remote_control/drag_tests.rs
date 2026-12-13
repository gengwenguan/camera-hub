use super::*;
use moq_net_v22::datagram;

const CONTROL: &str = "/api/v1/remote-control/control/moq";

async fn next_action(track: &mut track::Ordered) -> Value {
    loop {
        let cmd = next_command(track).await;
        if cmd["type"] == "action" {
            return cmd;
        }
    }
}

fn reply(phone: &mut Phone, seq: u64, cmd: &Value) {
    send(
        &mut phone.results,
        seq,
        &json!({
            "type":"result", "instanceId":"phone", "requestId":cmd["requestId"],
            "httpStatus":200, "body":{"status":"completed"},
        }),
    );
}

fn moved(track: &mut datagram::Producer, seq: u64, anchor: u64, x: f64) {
    track
        .write(datagram::Datagram::new(
            Timestamp::unscaled(seq),
            serde_json::to_vec(&json!({
                "afterCommandSeq":anchor, "point":{"x":x,"y":0.4},
            }))
            .unwrap(),
        ))
        .unwrap();
}

#[tokio::test]
async fn drag_relay_delivers_latest_sample_and_reliably_finishes_or_releases() {
    let hub = Hub::start().await;
    let keys = hub.create("drag").await;
    let crossed = hub.create("other").await;
    let mut phone = Phone::with_capabilities(
        &hub,
        "drag",
        "ctl",
        &keys.device_token,
        false,
        vec![],
        json!({"actions":["tap","drag"],"dragMoveTrack":"drag-moves","dragMoveActionAnchor":true}),
    )
    .await;
    let mut commands = phone.commands().await;
    let mut route = phone
        .incoming
        .consume()
        .follow(phone.commands_namespace.as_str(), None)
        .unwrap();
    let phone_control = tokio::time::timeout(WAIT, route.available())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut received = phone_control.datagrams("drag-moves").unwrap();
    received.set_priority(32);
    phone.ready("phone");
    hub.wait_for("drag", &keys.controller_token, Some("phone"))
        .await;
    let status: Value = hub
        .status("drag", &keys.controller_token)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(status["dragDatagramSupported"], true);
    let issue = |token: &str| {
        hub.client
            .post(format!("{}{ROOMS}/drag/control/ticket", hub.https))
            .bearer_auth(token)
    };
    assert_eq!(
        issue(&crossed.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let ticket: Value = issue(&keys.controller_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ticket["path"], CONTROL);
    assert_eq!(ticket["instanceId"], "phone");
    let client = phone_client(
        &hub.dir.join("cert.pem"),
        ticket["ticket"].as_str().unwrap(),
    );
    let publisher = moq_tokio_v22::origin::spawn();
    let source = publisher.route("room-control", Default::default()).unwrap();
    let mut browser_commands = source
        .broadcast()
        .create_track("commands", track::Info::default())
        .unwrap();
    let browser_demand = browser_commands.demand();
    let mut browser_moves = source
        .broadcast()
        .create_datagrams("drag-moves", datagram::Info::default())
        .unwrap();
    let connect = |path: &str| {
        format!("https://{}{path}", hub.udp)
            .parse::<reqwest::Url>()
            .unwrap()
    };
    assert!(
        client
            .connect(connect("/api/v1/remote-control/media/moq"))
            .await
            .is_err()
    );
    let viewer = client
        .with_publisher(&publisher)
        .connect(connect(CONTROL))
        .await
        .unwrap();
    tokio::time::timeout(WAIT, async {
        while !browser_demand.wanted() || browser_moves.priority().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    send(
        &mut browser_commands,
        1,
        &json!({"phase":"start","point":{"x":0.1,"y":0.4},"screenEpoch":"7"}),
    );
    let start = next_action(&mut commands).await;
    assert_eq!(start["path"], "/api/v1/actions/drag");
    assert_eq!(start["body"]["phase"], "start");
    assert_eq!(start["body"]["point"], json!({"x":0.1,"y":0.4}));
    assert_eq!(
        hub.tap("drag", &keys.controller_token, &tap_body("busy", "phone"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    moved(&mut browser_moves, 1, 1, 0.25);
    let packet = tokio::time::timeout(WAIT, received.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let movement: Value = serde_json::from_slice(&packet.payload).unwrap();
    assert_eq!(movement["afterCommandSeq"], start["seq"]);
    assert_eq!(movement["body"]["phase"], "move");
    assert_eq!(movement["body"]["dragErrorsOnly"], true);
    assert_eq!(movement["body"]["point"], json!({"x":0.25,"y":0.4}));
    assert_eq!(movement["body"]["dragId"], start["body"]["dragId"]);
    // The fast path does not wait for a round trip on START.
    reply(&mut phone, 1, &start);

    moved(&mut browser_moves, 1, 1, 0.25); // duplicate
    moved(&mut browser_moves, 2, 99, 0.33); // unrelated gesture
    moved(&mut browser_moves, 3, 1, 0.65);
    let packet = tokio::time::timeout(WAIT, received.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let movement: Value = serde_json::from_slice(&packet.payload).unwrap();
    assert_eq!(movement["body"]["point"]["x"], 0.65);
    assert!(
        tokio::time::timeout(Duration::from_millis(60), received.recv())
            .await
            .is_err()
    );

    send(
        &mut browser_commands,
        2,
        &json!({"phase":"end","point":{"x":0.9,"y":0.4}}),
    );
    let final_move = next_action(&mut commands).await;
    assert_eq!(final_move["body"]["point"]["x"], 0.9);
    assert_eq!(final_move["body"]["boundary"], true);
    moved(&mut browser_moves, 4, 1, 0.75); // must not override the reliable final point
    reply(&mut phone, 2, &final_move);
    let end = next_action(&mut commands).await;
    assert_eq!(end["body"]["phase"], "end");
    reply(&mut phone, 3, &end);
    assert!(
        tokio::time::timeout(Duration::from_millis(60), received.recv())
            .await
            .is_err()
    );

    send(
        &mut browser_commands,
        3,
        &json!({"phase":"start","point":{"x":0.5,"y":0.4},"screenEpoch":"7"}),
    );
    let next = next_action(&mut commands).await;
    assert_ne!(next["body"]["dragId"], start["body"]["dragId"]);
    reply(&mut phone, 4, &next);
    // Like closing a WebTransport tab mid-gesture: don't rely on a graceful
    // MoQT shutdown round trip to trigger release.
    viewer.abort(SessionError::Cancel.into());
    let cleanup = next_action(&mut commands).await;
    assert_eq!(cleanup["body"]["phase"], "end");
    assert_eq!(cleanup["body"]["dragId"], next["body"]["dragId"]);
    reply(&mut phone, 5, &cleanup);
    assert_eq!(
        hub.status("drag", &keys.controller_token)
            .await
            .json::<Value>()
            .await
            .unwrap()["connected"],
        true
    );
}

#[tokio::test]
#[ignore = "requires Chromium and CAMERA_HUB_BROWSER_PYTHON with Playwright"]
async fn browser_drags_before_lift_over_webtransport() {
    let hub = Hub::start().await;
    let keys = hub.create("drag").await;
    let mut phone = Phone::with_capabilities(&hub, "drag", "ctl", &keys.device_token, false,
        vec![json!({"name":"video","packaging":"ai-control.screen.v1"})],
        json!({"actions":["tap","swipe","drag"],"dragMoveTrack":"drag-moves","dragMoveActionAnchor":true})).await;
    let mut commands = phone.commands().await;
    let mut route = phone
        .incoming
        .consume()
        .follow(phone.commands_namespace.as_str(), None)
        .unwrap();
    let phone_control = tokio::time::timeout(WAIT, route.available())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut received = phone_control.datagrams("drag-moves").unwrap();
    received.set_priority(32);
    phone.ready("phone");
    hub.wait_for("drag", &keys.controller_token, Some("phone"))
        .await;

    let mut browser =
        tokio::process::Command::new(std::env::var_os("CAMERA_HUB_BROWSER_PYTHON").unwrap())
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/phone_drag.py"
            ))
            .env("HUB_TEST_ORIGIN", &hub.https)
            .env("HUB_TEST_TOKEN", &keys.controller_token)
            .env("HUB_TEST_TLS_CERT", hub.dir.join("cert.pem"))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
    let work = async {
        // A stationary long press sends START without waiting for a move or lift.
        let held = next_action(&mut commands).await;
        assert_eq!(held["body"]["phase"], "start");
        assert!((0.28..0.32).contains(&held["body"]["point"]["x"].as_f64().unwrap()));
        reply(&mut phone, 1, &held);
        let during_hold = tokio::time::Instant::now();
        assert!(
            tokio::time::timeout(Duration::from_millis(450), received.recv())
                .await
                .is_err(),
            "stationary jitter should not produce a move"
        );
        let release = next_action(&mut commands).await;
        assert!(during_hold.elapsed() >= Duration::from_millis(650));
        assert_eq!(release["body"]["phase"], "end");
        assert_eq!(release["body"]["dragId"], held["body"]["dragId"]);
        reply(&mut phone, 2, &release);

        let start = next_action(&mut commands).await;
        assert_eq!(start["body"]["phase"], "start");
        reply(&mut phone, 3, &start);
        // The browser pauses with the pointer down before issuing the final boundary.
        let movement = tokio::time::timeout(WAIT, async {
            loop {
                let packet = received.recv().await.unwrap().unwrap();
                let movement: Value = serde_json::from_slice(&packet.payload).unwrap();
                if movement["body"]["point"]["x"].as_f64().unwrap() > 0.45 {
                    break movement;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(movement["afterCommandSeq"], start["seq"]);
        let final_point = next_action(&mut commands).await;
        assert_eq!(final_point["body"]["phase"], "move");
        assert!(final_point["body"]["point"]["x"].as_f64().unwrap() > 0.7);
        reply(&mut phone, 4, &final_point);
        let end = next_action(&mut commands).await;
        assert_eq!(end["body"]["phase"], "end");
        reply(&mut phone, 5, &end);
        let start = next_action(&mut commands).await;
        assert_eq!(start["body"]["phase"], "start");
        reply(&mut phone, 6, &start);
        let cancel = next_action(&mut commands).await;
        assert_eq!(cancel["body"]["phase"], "end");
        assert_eq!(cancel["body"]["dragId"], start["body"]["dragId"]);
        reply(&mut phone, 7, &cancel);
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(work, async {
            assert!(browser.wait().await.unwrap().success());
        });
    })
    .await
    .expect("browser gestures finished");
}
