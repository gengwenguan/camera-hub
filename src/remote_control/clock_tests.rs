use super::*;

const ROOM: &str = "clock-test";
const INSTANCE: &str = "phone";

fn probe(hub: &Hub, token: &str) -> reqwest::RequestBuilder {
    hub.client
        .post(format!("{}{ROOMS}/{ROOM}/clock", hub.https))
        .bearer_auth(token)
}

async fn phone(hub: &Hub, tokens: &Credentials, control: &str, supported: bool) -> Phone {
    let mut phone = Phone::with_capabilities(
        hub,
        ROOM,
        control,
        &tokens.device_token,
        false,
        vec![
            json!({"name":"video","packaging":"ai-control.screen.v1","role":"video","isLive":true}),
        ],
        if supported {
            json!({"videoClock":true})
        } else {
            json!({})
        },
    )
    .await;
    phone.ready(INSTANCE);
    phone
}

async fn next_clock(commands: &mut track::Ordered) -> Value {
    loop {
        let command = next_command(commands).await;
        if command["type"] != "ping" {
            assert_eq!(command["type"], "clock");
            assert_eq!(command["instanceId"], INSTANCE);
            assert_eq!(command["id"], command["seq"].as_u64().unwrap().to_string());
            return command["id"].clone();
        }
    }
}

fn clock_reply(id: &Value, receive: &str, send: &str) -> Value {
    json!({
        "type":"clock", "id":id, "instanceId":INSTANCE, "receiveTimeUs":receive, "sendTimeUs":send
    })
}

#[tokio::test]
async fn clock_requires_room_bearer_and_capability() {
    let hub = Hub::start().await;
    let tokens = hub.create(ROOM).await;
    let other = hub.create("other-room").await;
    for token in ["", &tokens.device_token, &other.controller_token] {
        assert_eq!(
            probe(&hub, token).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let plain = hub
        .client
        .post(format!("{}{ROOMS}/{ROOM}/clock", hub.http))
        .bearer_auth(&tokens.controller_token)
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        probe(&hub, &tokens.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let legacy = phone(&hub, &tokens, "old", false).await;
    hub.wait_for(ROOM, &tokens.controller_token, Some(INSTANCE))
        .await;
    let res = probe(&hub, &tokens.controller_token).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);
    let doc = guide_tests::document(&hub, ROOM, &tokens.controller_token).await;
    assert_eq!(doc["x-room-context"]["videoClockSupported"], false);
    assert!(doc["paths"].get("/clock").is_none());
    assert_eq!(
        next_command(&mut legacy.commands().await).await["type"],
        "ping"
    );
}

#[tokio::test]
async fn clock_timeout_and_late_reply_leave_actions_and_new_probe_usable() {
    let hub = Hub::start().await;
    let tokens = hub.create(ROOM).await;
    let mut phone = phone(&hub, &tokens, "timed", true).await;
    let mut commands = phone.commands().await;
    hub.wait_for(ROOM, &tokens.controller_token, Some(INSTANCE))
        .await;
    let doc = guide_tests::document(&hub, ROOM, &tokens.controller_token).await;
    assert_eq!(doc["x-room-context"]["videoClockSupported"], true);
    assert_eq!(
        doc["paths"]["/clock"]["post"]["operationId"],
        "probeRoomVideoClock"
    );
    guide_tests::validate_refs(&doc, &doc);
    let pending = tokio::spawn(probe(&hub, &tokens.controller_token).send());
    let old = next_clock(&mut commands).await;
    let sent_at = Instant::now();
    assert_eq!(
        probe(&hub, &tokens.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // A probe pending must not block a real tap or consume its result.
    let tap = tokio::spawn(
        hub.tap(
            ROOM,
            &tokens.controller_token,
            &tap_body("tap-while-clock", INSTANCE),
        )
        .send(),
    );
    assert_eq!(
        next_command(&mut commands).await["requestId"],
        "tap-while-clock"
    );
    send(
        &mut phone.results,
        1,
        &json!({
            "type":"result","instanceId":INSTANCE,"requestId":"tap-while-clock","httpStatus":200,
            "body":{"status":"completed"}
        }),
    );
    assert_eq!(tap.await.unwrap().unwrap().status(), StatusCode::OK);
    let timed_out = pending.await.unwrap().unwrap();
    assert_eq!(timed_out.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        timed_out.json::<Value>().await.unwrap(),
        json!({"code":"clock_timeout"})
    );
    assert_eq!(
        probe(&hub, &tokens.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    tokio::time::sleep_until(sent_at + Duration::from_millis(2050)).await;
    let pending = tokio::spawn(probe(&hub, &tokens.controller_token).send());
    let fresh = next_clock(&mut commands).await;
    assert_ne!(old, fresh);
    // Old, inverted and out-of-range replies do not complete the current request.
    send(&mut phone.results, 2, &clock_reply(&old, "1000", "1200"));
    send(&mut phone.results, 3, &clock_reply(&fresh, "9900", "9700"));
    send(
        &mut phone.results,
        4,
        &clock_reply(&fresh, "9900", "9007199254740992"),
    );
    send(
        &mut phone.results,
        5,
        &clock_reply(&fresh, "10000", "10123"),
    );
    let response = pending.await.unwrap().unwrap().error_for_status().unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({
            "instanceId":INSTANCE, "receiveTimeUs":"10000", "sendTimeUs":"10123"
        })
    );
    hub.wait_for(ROOM, &tokens.controller_token, Some(INSTANCE))
        .await;
}

#[tokio::test]
async fn clock_skips_busy_control_and_is_cancelled_on_link_replacement() {
    let hub = Hub::start().await;
    let tokens = hub.create(ROOM).await;
    let mut old = phone(&hub, &tokens, "before", true).await;
    let mut commands = old.commands().await;
    hub.wait_for(ROOM, &tokens.controller_token, Some(INSTANCE))
        .await;
    let tap = tokio::spawn(
        hub.tap(ROOM, &tokens.controller_token, &tap_body("busy", INSTANCE))
            .send(),
    );
    assert_eq!(next_command(&mut commands).await["requestId"], "busy");
    assert_eq!(
        probe(&hub, &tokens.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    send(
        &mut old.results,
        1,
        &json!({
            "type":"result","instanceId":INSTANCE,"requestId":"busy","httpStatus":200,"body":{"status":"completed"}
        }),
    );
    assert_eq!(tap.await.unwrap().unwrap().status(), StatusCode::OK);
    let pending = tokio::spawn(probe(&hub, &tokens.controller_token).send());
    let _ = next_clock(&mut commands).await;
    let mut replacement = Phone::connect(&hub, ROOM, "after", &tokens.device_token).await;
    replacement.ready("new-instance");
    hub.wait_for(ROOM, &tokens.controller_token, Some("new-instance"))
        .await;
    assert_eq!(
        pending.await.unwrap().unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        probe(&hub, &tokens.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_IMPLEMENTED
    );
}
