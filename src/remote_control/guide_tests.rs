use super::*;
use std::collections::BTreeSet;

const DISCOVERY: [&str; 4] = ["/guide", "/openapi.json", "/openapi.yaml", "/status"];

fn request(hub: &Hub, room: &str, suffix: &str) -> reqwest::RequestBuilder {
    hub.client
        .get(format!("{}{ROOMS}/{room}{suffix}", hub.https))
}

pub(super) async fn document(hub: &Hub, room: &str, token: &str) -> Value {
    request(hub, room, "/openapi.json")
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn path_set(document: &Value) -> BTreeSet<&str> {
    document["paths"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

pub(super) fn validate_refs(document: &Value, value: &Value) {
    match value {
        Value::Object(map) => {
            if let Some(reference) = map.get("$ref") {
                let reference = reference.as_str().unwrap();
                assert!(reference.starts_with("#/components/"));
                assert!(document.pointer(&reference[1..]).is_some(), "{reference}");
            }
            for value in map.values() {
                validate_refs(document, value);
            }
        }
        Value::Array(values) => {
            for value in values {
                validate_refs(document, value);
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn discovery_requires_https_and_current_room_controller() {
    let hub = Hub::start().await;
    let a = hub.create("room-a").await;
    let b = hub.create("room-b").await;
    for suffix in DISCOVERY {
        for token in [
            "",
            "short",
            a.device_token.as_str(),
            b.controller_token.as_str(),
        ] {
            let response = request(&hub, "room-a", suffix)
                .bearer_auth(token)
                .header(header::COOKIE, &hub.cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(response.headers()[header::VARY], "Authorization");
            assert_eq!(response.text().await.unwrap(), r#"{"code":"unauthorized"}"#);
        }
        let cookie_only = request(&hub, "room-a", suffix)
            .header(header::COOKIE, &hub.cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(cookie_only.status(), StatusCode::UNAUTHORIZED);
        let query_token = request(
            &hub,
            "room-a",
            &format!("{suffix}?token={}", a.controller_token),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(query_token.status(), StatusCode::UNAUTHORIZED);
        let plain = hub
            .client
            .get(format!("{}{ROOMS}/room-a{suffix}", hub.http))
            .bearer_auth(&a.controller_token)
            .send()
            .await
            .unwrap();
        assert_eq!(plain.status(), StatusCode::FORBIDDEN);
        assert_eq!(plain.text().await.unwrap(), r#"{"code":"https_required"}"#);
        let valid = request(&hub, "room-a", suffix)
            .bearer_auth(&a.controller_token)
            .send()
            .await
            .unwrap();
        assert_eq!(valid.status(), StatusCode::OK);
        assert!(valid.headers().get(header::SET_COOKIE).is_none());
    }
    hub.delete("room-a").await;
    for suffix in DISCOVERY {
        let response = request(&hub, "room-a", suffix)
            .bearer_auth(&a.controller_token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn offline_discovery_is_room_scoped_and_independent_of_forwarded_host() {
    let hub = Hub::start().await;
    let tokens = hub.create("room-offline").await;
    let status: Value = hub
        .status("room-offline", &tokens.controller_token)
        .await
        .json()
        .await
        .unwrap();
    let base = "/api/v1/remote-control/rooms/room-offline";
    assert_eq!(
        status,
        json!({
            "roomId":"room-offline", "deviceId":"phone", "connected":false,
            "tapSupported":false, "swipeSupported":false, "globalActionsSupported":false,
            "videoClockSupported":false,
            "mediaMoqSupported":false,
            "mediaDatagramSupported":false,
            "dragDatagramSupported":false,
            "snapshotSupported":false, "videoSupported":false, "audioSupported":false,
            "apiBase":base, "guideUrl":format!("{base}/guide"),
            "openapiUrl":format!("{base}/openapi.yaml"), "authenticationRequired":true
        })
    );
    let response = request(&hub, "room-offline", "/openapi.yaml")
        .bearer_auth(&tokens.controller_token)
        .header(header::HOST, "untrusted.example")
        .header("forwarded", "host=untrusted.example;proto=http")
        .header("x-forwarded-host", "untrusted.example")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/yaml; charset=utf-8"
    );
    let yaml = response.text().await.unwrap();
    for forbidden in [
        &tokens.controller_token,
        &tokens.device_token,
        "untrusted.example",
    ] {
        assert!(!yaml.contains(forbidden));
    }
    let mut spec: Value = serde_yaml_ng::from_str(&yaml).unwrap();
    assert_eq!(spec["openapi"], "3.0.3");
    assert_eq!(spec["servers"][0]["url"], base);
    assert_eq!(path_set(&spec), DISCOVERY.into_iter().collect());
    assert_eq!(spec["security"], json!([{"roomController":[]}]));
    assert_eq!(
        spec["components"]["securitySchemes"],
        json!({
            "roomController":{"type":"http","scheme":"bearer"}
        })
    );
    assert!(spec["components"].get("parameters").is_none());
    validate_refs(&spec, &spec);
    chrono::DateTime::parse_from_rfc3339(spec["x-room-context"]["observedAt"].as_str().unwrap())
        .unwrap();
    let mut json = document(&hub, "room-offline", &tokens.controller_token).await;
    spec["x-room-context"]
        .as_object_mut()
        .unwrap()
        .remove("observedAt");
    json["x-room-context"]
        .as_object_mut()
        .unwrap()
        .remove("observedAt");
    assert_eq!(spec, json);
    let response = request(&hub, "room-offline", "/guide")
        .bearer_auth(&tokens.controller_token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/markdown; charset=utf-8"
    );
    let markdown = response.text().await.unwrap();
    for secret in [&tokens.controller_token, &tokens.device_token] {
        assert!(!markdown.contains(secret));
        assert!(!markdown.contains(&hex::encode(token_hash(secret.as_bytes()))));
    }
    assert!(!markdown.contains("{{"));
    let context = markdown
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    let mut context: Value = serde_json::from_str(context).unwrap();
    context.as_object_mut().unwrap().remove("observedAt");
    assert_eq!(context, spec["x-room-context"]);
    assert_eq!(context["permissionState"], "unknown");
    assert_eq!(context["deviceVersion"], Value::Null);
    // Parse the generated operation table as data, independent of prose formatting.
    let operations: BTreeSet<_> = markdown
        .lines()
        .filter(|line| line.starts_with("| GET |"))
        .map(|line| line.split('`').nth(1).unwrap())
        .collect();
    assert_eq!(operations, path_set(&spec));
}

#[tokio::test]
async fn contract_tracks_ready_capabilities_replacement_and_disconnect() {
    let hub = Hub::start().await;
    let tokens = hub.create("live").await;
    let mut phone = Phone::with_tracks(&hub, "live", "all", &tokens.device_token, true, vec![
        json!({"name":"video","packaging":"ai-control.screen.v1","role":"video","isLive":true}),
        json!({"name":"audio","packaging":"ai-control.audio.v1","role":"audio","codec":"opus","isLive":true}),
    ]).await;
    let before_ready = document(&hub, "live", &tokens.controller_token).await;
    assert_eq!(path_set(&before_ready), DISCOVERY.into_iter().collect());
    phone.ready("all-capabilities");
    hub.wait_for("live", &tokens.controller_token, Some("all-capabilities"))
        .await;
    let all = document(&hub, "live", &tokens.controller_token).await;
    assert_eq!(
        path_set(&all),
        DISCOVERY
            .into_iter()
            .chain([
                "/screen/latest.jpg",
                "/screen/video",
                "/screen/audio",
                "/media/ticket",
                "/actions/tap"
            ])
            .collect()
    );
    assert_eq!(all["x-room-context"]["instanceId"], "all-capabilities");
    assert_eq!(all["x-room-context"]["permissionState"], "unknown");
    validate_refs(&all, &all);
    assert!(all["components"]["responses"]["MediaStream"].is_object());
    let mut replacement = Phone::connect(&hub, "live", "bare", &tokens.device_token).await;
    replacement.ready("bare-instance");
    hub.wait_for("live", &tokens.controller_token, Some("bare-instance"))
        .await;
    let bare = document(&hub, "live", &tokens.controller_token).await;
    assert_eq!(
        path_set(&bare),
        DISCOVERY.into_iter().chain(["/actions/tap", "/media/ticket"]).collect()
    );
    assert_eq!(bare["x-room-context"]["instanceId"], "bare-instance");
    assert!(bare["components"]["responses"].get("MediaStream").is_none());
    validate_refs(&bare, &bare);
    replacement.connection.abort(SessionError::Cancel.into());
    hub.wait_for("live", &tokens.controller_token, None).await;
    let offline = document(&hub, "live", &tokens.controller_token).await;
    assert_eq!(path_set(&offline), DISCOVERY.into_iter().collect());
    assert!(offline["x-room-context"].get("instanceId").is_none());
}
