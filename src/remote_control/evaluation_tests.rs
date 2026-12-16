use super::*;
// Opt-in loopback reference for fixed-origin comparisons. The ephemeral room
// and certificate never touch the installed Hub; credentials stay in a private directory.
#[tokio::test]
#[ignore = "manual fixed-origin benchmark; requires CDN_REPLAY_DIR"]
async fn fixed_cdn_reference_server() {
    let dir=std::path::PathBuf::from(std::env::var_os("CDN_REPLAY_DIR").unwrap());
    assert!(dir.is_dir() && !dir.join("access.private.json").exists());
    let hub=Hub::start().await;
    let c=hub.create("cdn").await;
    std::fs::copy(hub.dir.join("cert.pem"),dir.join("cert.pem")).unwrap();
    let file=dir.join("access.tmp");
    std::fs::write(&file,serde_json::to_vec(&json!({"origin":hub.https,"room":"cdn","token":c.controller_token,"deviceToken":c.device_token,"devicePort":hub.udp.port()})).unwrap()).unwrap();
    std::fs::rename(file,dir.join("access.private.json")).unwrap();
    tokio::time::timeout(Duration::from_secs(7200),async {
        while !dir.join("stop").exists(){tokio::time::sleep(Duration::from_millis(200)).await;}
    }).await.unwrap();
    hub.delete("cdn").await;
    std::fs::remove_file(dir.join("access.private.json")).unwrap();
}
async fn room(hub: &Hub) -> (Credentials, u16) {
    let obj: Value = hub
        .client
        .post(format!("{}{ROOMS}", hub.https))
        .header(header::COOKIE, &hub.cookie)
        .json(&json!({"roomId":"bench","deviceId":"phone","evaluation":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let port = obj["devicePort"].as_u64().unwrap() as u16;
    assert_ne!(port, hub.udp.port());
    (serde_json::from_value(obj).unwrap(), port)
}
fn profile() -> Value {
    let dir = json!({"delayMs":0,"jitterMs":0,"rateKbps":0,"lossBp":0,"queueKib":64});
    json!({"directions":vec![dir;4],"seed":42,"protocol":"stream","repairUp":false,"repairDown":false,
        "warmupS":0,"durationS":3,"sourceFps":20,"timelyMs":200})
}
#[tokio::test]
async fn weaknet_eval_requires_isolated_room_port_and_authenticated_viewer() {
    let mut hub = Hub::start().await;
    let normal = hub.create("normal").await;
    let (creds, port) = room(&hub).await;
    let url = format!("{}{ROOMS}/bench/evaluation", hub.https);
    let probe = |token: &str| hub.client.get(&url).bearer_auth(token);
    assert_eq!(
        probe(&normal.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        hub.client
            .get(url.replace("/bench/", "/normal/"))
            .bearer_auth(&normal.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let connect = |address: SocketAddr| {
        format!("moqt://{address}/")
            .parse::<reqwest::Url>()
            .unwrap()
    };
    let eval = SocketAddr::new(hub.udp.ip(), port);
    // Neither kind of device can move a normal session onto the wrong ingress.
    assert!(
        phone_client(&hub.dir.join("cert.pem"), &creds.device_token)
            .connect(connect(hub.udp))
            .await
            .is_err()
    );
    assert!(
        phone_client(&hub.dir.join("cert.pem"), &normal.device_token)
            .connect(connect(eval))
            .await
            .is_err()
    );
    let normal_port = hub.udp.port();
    hub.udp.set_port(port);
    let mut phone = Phone::with_tracks(
        &hub,
        "bench",
        "ctl",
        &creds.device_token,
        false,
        vec![json!({"name":"video","packaging":"ai-control.screen.v1"})],
    )
    .await;
    phone.ready("phone");
    hub.wait_for("bench", &creds.controller_token, Some("phone"))
        .await;
    let spec = super::super::guide_tests::document(&hub, "bench", &creds.controller_token).await;
    assert!(spec["paths"].get("/evaluation/{run}").is_some());
    assert!(spec["paths"].get("/screen/video").is_none());
    super::super::guide_tests::validate_refs(&spec, &spec["paths"]);
    let req = |p: Value| {
        hub.client
            .post(&url)
            .bearer_auth(&creds.controller_token)
            .json(&p)
    };
    let mut invalid = profile();
    invalid["directions"][1]["lossBp"] = 10001.into();
    assert_eq!(req(invalid).send().await.unwrap().status(), 400);
    let reservation: Value = req(profile())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(req(profile()).send().await.unwrap().status(), 409);
    let lease = format!("{url}/{}", reservation["runId"].as_str().unwrap());
    let arm = || hub.client.post(&lease).bearer_auth(&creds.controller_token);
    assert_eq!(arm().send().await.unwrap().status(), 409);
    let incoming = moq_tokio_v22::origin::spawn();
    let token = reservation["ticket"].as_str().unwrap();
    hub.udp.set_port(normal_port);
    assert!(
        connect_viewer(&hub, token, viewer::ENDPOINT, &incoming)
            .await
            .is_err()
    );
    hub.udp.set_port(port);
    let viewer = connect_viewer(&hub, token, viewer::ENDPOINT, &incoming)
        .await
        .unwrap();
    assert!(arm().send().await.unwrap().status().is_success());
    let stop = || {
        hub.client
            .delete(&lease)
            .bearer_auth(&creds.controller_token)
    };
    assert!(stop().send().await.unwrap().status().is_success());
    assert!(stop().send().await.unwrap().status().is_success());
    viewer.abort(moq_net_v22::SessionError::Cancel.into());
    let next: Value = req(profile())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        stop().send().await.unwrap().status(),
        409,
        "old lease must not terminate the new one"
    );
    let next_viewer = connect_viewer(
        &hub,
        next["ticket"].as_str().unwrap(),
        viewer::ENDPOINT,
        &incoming,
    )
    .await
    .unwrap();
    let url2 = format!("{url}/{}", next["runId"].as_str().unwrap());
    assert!(
        hub.client
            .post(&url2)
            .bearer_auth(&creds.controller_token)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    next_viewer.abort(moq_net_v22::SessionError::Cancel.into());
    tokio::time::timeout(WAIT, async {
        loop {
            let v: Value = probe(&creds.controller_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if v["busy"] == false {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("closing the viewer releases its impairment lease");
    hub.delete("bench").await;
    assert_eq!(
        probe(&creds.controller_token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
#[ignore = "requires CAMERA_HUB_BROWSER_PYTHON with Playwright and Chrome"]
async fn weaknet_browser_compares_real_transports_and_exports_loss() {
    let mut hub = Hub::start().await;
    let (creds, port) = room(&hub).await;
    hub.udp.set_port(port);
    let mut phone = Phone::with_capabilities(
        &hub,
        "bench",
        "ctl",
        &creds.device_token,
        false,
        vec![
            json!({"name":"video","packaging":"ai-control.screen.v1"}),
            json!({"name":"video-datagram","packaging":"ai-control.screen.fragments.v1"}),
        ],
        json!({"actions":["evaluationRepair"],"videoClock":true}),
    )
    .await;
    let mut cmd = phone.commands().await;
    let broadcast = phone._route.broadcast();
    let mut stream = broadcast
        .create_track(
            "video",
            track::Info::default()
                .with_timescale(Timescale::MICRO)
                .with_max_age(Duration::from_millis(500)),
        )
        .unwrap();
    let mut dg = broadcast
        .create_datagrams("video-datagram", moq_net_v22::datagram::Info::default())
        .unwrap();
    phone.ready("phone");
    hub.wait_for("bench", &creds.controller_token, Some("phone"))
        .await;
    let mut browser =
        tokio::process::Command::new(std::env::var_os("CAMERA_HUB_BROWSER_PYTHON").unwrap())
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/phone_evaluation.py"
            ))
            .env("HUB_TEST_ORIGIN", &hub.https)
            .env("HUB_TEST_TOKEN", &creds.controller_token)
            .env("HUB_TEST_TLS_CERT", hub.dir.join("cert.pem"))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
    let start = Instant::now();
    let us = || start.elapsed().as_micros() as u64 + 1;
    let mut result = 1;
    let responder = async {
        loop {
            let c = next_command(&mut cmd).await;
            let response = match c["type"].as_str().unwrap() {
                "clock" => {
                    let t = us().to_string();
                    json!({"type":"clock","id":c["id"],"instanceId":"phone","receiveTimeUs":t,"sendTimeUs":t})
                }
                "action" if c["path"] == "/internal/evaluation/video-repair" => {
                    json!({"type":"result","requestId":c["requestId"],"instanceId":"phone","httpStatus":200,"body":{"enabled":c["body"]["enabled"],"repairs":0}})
                }
                _ => continue,
            };
            send(&mut phone.results, result, &response);
            result += 1;
        }
    };
    let frames = async {
        let mut id = 1u64;
        let mut timer = tokio::time::interval(Duration::from_millis(50));
        loop {
            timer.tick().await;
            let pts = us();
            let p = packet("phone", pts, IDR);
            if stream.demand().wanted() {
                stream.write_frame(frame(pts, &p)).unwrap();
            }
            if dg.priority().is_some() {
                let mut b = BytesMut::new();
                b.put_u32(id as u32);
                b.put_u16(0);
                b.put_u16(1);
                b.put_u8(1);
                b.put_u64(pts);
                b.extend_from_slice(&p);
                dg.write(moq_net_v22::datagram::Datagram::new(
                    Timestamp::unscaled(id << 16),
                    b.freeze(),
                ))
                .unwrap();
            }
            id += 1;
        }
    };
    tokio::select! {
        status=tokio::time::timeout(Duration::from_secs(100),browser.wait())=>assert!(status.unwrap().unwrap().success()),
        _=responder=>panic!("phone responder ended"),_=frames=>panic!("phone video ended"),
    }
}
