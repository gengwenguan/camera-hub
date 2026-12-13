use super::*;

fn action(hub: &Hub, room: &str, name: &str, token: &str, body: &Value) -> reqwest::RequestBuilder {
    hub.client
        .post(format!("{}{ROOMS}/{room}/actions/{name}", hub.https))
        .bearer_auth(token)
        .json(body)
}

async fn next_action(commands: &mut track::Ordered) -> Value {
    loop {
        let message = next_command(commands).await;
        if message["type"] != "ping" {
            return message;
        }
    }
}

#[tokio::test]
async fn advertised_actions_round_trip_and_share_auth_instance_and_busy_checks() {
    let hub = Hub::start().await;
    let tokens = hub.create("actions").await;
    let other = hub.create("other").await;
    let mut phone = Phone::with_actions(
        &hub,
        "actions",
        "control",
        &tokens.device_token,
        false,
        vec![],
        Some(vec!["tap", "swipe", "global", "future-action"]),
    )
    .await;
    let mut commands = phone.commands().await;
    phone.ready("phone-instance");
    hub.wait_for("actions", &tokens.controller_token, Some("phone-instance"))
        .await;
    let spec = guide_tests::document(&hub, "actions", &tokens.controller_token).await;
    for path in ["/actions/tap", "/actions/swipe", "/actions/global"] {
        assert!(spec["paths"][path].is_object(), "{path}");
    }
    assert!(spec["paths"]["/actions/future-action"].is_null());
    guide_tests::validate_refs(&spec, &spec);
    let mut cases = vec![(
        "swipe",
        json!({
            "requestId":"swipe-1", "instanceId":"phone-instance", "frameId":"frame-7",
            "from":{"x":0.8,"y":0.5}, "to":{"x":0.2,"y":0.5}, "durationMs":250
        }),
    )];
    for name in ["BACK", "HOME", "RECENTS"] {
        cases.push((
            "global",
            json!({
                "requestId":name, "instanceId":"phone-instance", "action":name
            }),
        ));
    }
    for (index, (name, body)) in cases.iter().enumerate() {
        for invalid in ["", &tokens.device_token, &other.controller_token] {
            let response = action(&hub, "actions", name, invalid, body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let response = hub
            .client
            .post(format!("{}{ROOMS}/actions/actions/{name}", hub.http))
            .bearer_auth(&tokens.controller_token)
            .json(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let mut stale = body.clone();
        stale["instanceId"] = "old".into();
        let response = action(&hub, "actions", name, &tokens.controller_token, &stale)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let pending =
            tokio::spawn(action(&hub, "actions", name, &tokens.controller_token, body).send());
        let command = next_action(&mut commands).await;
        assert_eq!(command["path"], format!("/api/v1/actions/{name}"));
        assert_eq!(command["body"], *body);
        assert_eq!(command["requestId"], body["requestId"]);
        assert_eq!(command["controlSessionId"], "control");
        let busy = hub
            .tap(
                "actions",
                &tokens.controller_token,
                &tap_body("busy", "phone-instance"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        send(
            &mut phone.results,
            index as u64 + 1,
            &json!({
                "type":"result", "instanceId":"phone-instance", "requestId":body["requestId"],
                "httpStatus":200, "body":{"status":"completed","requestId":body["requestId"]}
            }),
        );
        let response = pending.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<Value>().await.unwrap()["status"],
            "completed"
        );
    }
    assert_eq!(
        action(
            &hub,
            "actions",
            "unlock",
            &tokens.controller_token,
            &json!({})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn legacy_and_empty_capabilities_reject_new_actions_without_disconnect() {
    let hub = Hub::start().await;
    let tokens = hub.create("legacy").await;
    for (index, actions) in [None, Some(vec![]), Some(vec!["unknown"])]
        .into_iter()
        .enumerate()
    {
        let mut phone = Phone::with_actions(
            &hub,
            "legacy",
            &format!("control-{index}"),
            &tokens.device_token,
            false,
            vec![],
            actions,
        )
        .await;
        let mut commands = phone.commands().await;
        let instance = format!("instance-{index}");
        phone.ready(&instance);
        hub.wait_for("legacy", &tokens.controller_token, Some(&instance))
            .await;
        let status: Value = hub
            .status("legacy", &tokens.controller_token)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(status["tapSupported"], index == 0);
        assert_eq!(status["swipeSupported"], false);
        assert_eq!(status["globalActionsSupported"], false);
        let spec = guide_tests::document(&hub, "legacy", &tokens.controller_token).await;
        assert!(spec["paths"].get("/actions/swipe").is_none());
        assert!(spec["paths"].get("/actions/global").is_none());
        assert_eq!(spec["paths"].get("/actions/tap").is_some(), index == 0);
        for name in ["swipe", "global"] {
            let response = action(
                &hub,
                "legacy",
                name,
                &tokens.controller_token,
                &json!({"requestId":"unsupported","instanceId":instance}),
            )
            .send()
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
            assert_eq!(
                response.json::<Value>().await.unwrap()["code"],
                "action_not_supported"
            );
        }
        // The next actual wire command remains a heartbeat, never an unsupported action.
        let command = next_command(&mut commands).await;
        assert_eq!(command["type"], "ping");
        hub.wait_for("legacy", &tokens.controller_token, Some(&instance))
            .await;
    }
}

#[tokio::test]
async fn long_swipe_gets_duration_budget_and_invalid_durations_never_reach_phone() {
    let hub = Hub::start().await;
    let tokens = hub.create("slow").await;
    let mut phone = Phone::with_actions(
        &hub,
        "slow",
        "control",
        &tokens.device_token,
        false,
        vec![],
        Some(vec!["swipe"]),
    )
    .await;
    let mut commands = phone.commands().await;
    phone.ready("instance");
    hub.wait_for("slow", &tokens.controller_token, Some("instance"))
        .await;
    let mut body = json!({"requestId":"long", "instanceId":"instance", "screenEpoch":"3",
        "from":{"x":0.2,"y":0.5}, "to":{"x":0.8,"y":0.5}, "durationMs":5000});
    for duration in [
        json!(49),
        json!(5001),
        json!(-1),
        json!(1.5),
        json!("300"),
        Value::Null,
    ] {
        body["durationMs"] = duration;
        let response = action(&hub, "slow", "swipe", &tokens.controller_token, &body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    body["durationMs"] = 5000.into();
    let pending =
        tokio::spawn(action(&hub, "slow", "swipe", &tokens.controller_token, &body).send());
    assert_eq!(next_action(&mut commands).await["body"], body);
    tokio::time::sleep(Duration::from_millis(5250)).await;
    assert!(
        !pending.is_finished(),
        "5-second swipe must include execution overhead"
    );
    send(
        &mut phone.results,
        1,
        &json!({
            "type":"result", "instanceId":"instance", "requestId":"long",
            "httpStatus":200, "body":{"status":"completed"}
        }),
    );
    assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::OK);
}
