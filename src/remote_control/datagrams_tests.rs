use super::*;
use moq_net_v22::datagram;
use std::task::{Poll, ready};

#[derive(Clone, Default)]
pub(super) struct Feed {
    pub(super) queue: kio::Shared<std::collections::VecDeque<datagram::Datagram>>,
}
impl datagram::SourceFactory for Feed {
    fn subscribe(&self) -> Box<dyn datagram::Source> {
        Box::new(self.clone())
    }
}
impl datagram::Source for Feed {
    fn clone_source(&self) -> Box<dyn datagram::Source> {
        Box::new(self.clone())
    }
    fn poll_datagram(
        &mut self,
        w: &kio::Waiter,
        _: usize,
        h: Option<u64>,
    ) -> Poll<moq_net_v22::Result<Option<datagram::Datagram>>> {
        assert!(h.is_none(), "relay repair stays off");
        let guard = ready!(self.queue.poll(w, |q| if q.is_empty() {
            Poll::Pending
        } else {
            Poll::Ready(())
        }));
        drop(guard);
        Poll::Ready(Ok(self.queue.lock().pop_front()))
    }
}
pub(super) fn fragments(id: u32, pts: u64, payload: &Bytes) -> Vec<datagram::Datagram> {
    let count = payload.len().div_ceil(983) as u16;
    payload
        .chunks(983)
        .enumerate()
        .map(|(part, data)| {
            let mut b = BytesMut::new();
            b.put_u32(id);
            b.put_u16(part as u16);
            b.put_u16(count);
            b.put_u8(1);
            b.put_u64(pts);
            b.extend_from_slice(data);
            datagram::Datagram::new(
                Timestamp::unscaled((id as u64) << 16 | part as u64),
                b.freeze(),
            )
        })
        .collect()
}
async fn publishing_datagrams(
    hub: &Hub,
    room: &str,
    tokens: &Credentials,
) -> (Phone, datagram::Producer, Feed, datagram::Producer) {
    let mut phone = Phone::with_tracks(
        hub,
        room,
        "control",
        &tokens.device_token,
        false,
        vec![
            json!({"name":"video","packaging":"ai-control.screen.v1"}),
            json!({"name":"video-datagram","packaging":"ai-control.screen.fragments.v1"}),
            json!({"name":"audio","packaging":"ai-control.audio.v1","codec":"opus"}),
            json!({"name":"audio-datagram","packaging":"ai-control.audio.v1","codec":"opus"}),
        ],
    )
    .await;
    let feed = Feed::default();
    let mut v = phone
        ._route
        .broadcast()
        .create_datagrams("video-datagram", datagram::Info::default())
        .unwrap();
    v.set_scheduled_source(
        Arc::new(feed.clone()),
        datagram::SourceOptions {
            fresh_rank: 32,
            repair: None,
        },
    )
    .unwrap();
    let a = phone
        ._route
        .broadcast()
        .create_datagrams("audio-datagram", datagram::Info::default())
        .unwrap();
    phone.ready("phone");
    hub.wait_for(room, &tokens.controller_token, Some("phone"))
        .await;
    (phone, v, feed, a)
}
pub(super) async fn demand_packet(track: &mut datagram::Producer, wanted: bool) {
    tokio::time::timeout(WAIT, async {
        while track.priority().is_some() != wanted {
            track.priority_changed().await;
        }
    })
    .await
    .expect("upstream Datagram demand");
}
async fn viewer_packets(
    hub: &Hub,
    room: &str,
    tokens: &Credentials,
) -> (Connection, origin::Producer, datagram::Consumer) {
    let incoming = moq_tokio_v22::origin::spawn();
    let credential = ticket(hub, room, &tokens.controller_token).await;
    let conn = connect_viewer(
        hub,
        &credential,
        "/api/v1/remote-control/media/moq",
        &incoming,
    )
    .await
    .unwrap();
    let mut followed = incoming.consume().follow("room-media", None).unwrap();
    let b = tokio::time::timeout(WAIT, followed.available())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let catalog = next_catalog(&mut read_catalog(&b).await).await;
    let v = b.datagrams(catalog_track(&catalog, "video", "datagram")).unwrap();
    v.reserve_receive_buffer(512, 512 * 1024);
    tokio::time::timeout(WAIT, v.info()).await.unwrap().unwrap();
    (conn, incoming, v)
}

#[tokio::test]
#[ignore = "requires CAMERA_HUB_BROWSER_PYTHON with Playwright and Chrome"]
async fn browser_receives_a_partial_frame_through_the_real_hub_before_upstream_finishes() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let hub = Hub::start().await;
    let tokens = hub.create("packets").await;
    let (mut phone, mut video, feed, mut audio) = publishing_datagrams(&hub, "packets", &tokens).await;
    let mut child =
        tokio::process::Command::new(std::env::var_os("CAMERA_HUB_BROWSER_PYTHON").unwrap())
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/phone_packets.py"
            ))
            .env("HUB_TEST_ORIGIN", &hub.https)
            .env("HUB_TEST_TOKEN", &tokens.controller_token)
            .env("HUB_TEST_TLS_CERT", hub.dir.join("cert.pem"))
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    // Browser process launch is not part of the media subscription deadline.
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(30), output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        "VIEWER_READY"
    );
    demand_packet(&mut video, true).await;
    demand_packet(&mut audio, true).await;
    let mut big = packet("phone", 1_000_000, IDR).to_vec();
    big.resize(80 * 1024, 0x55);
    let pieces = fragments(1, 1_000_000, &Bytes::from(big));
    feed.queue.lock().push_back(pieces[0].clone());
    let observed = tokio::time::timeout(WAIT, output.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(observed, "FIRST_FRAGMENT");
    // Only this observable browser event permits the rest of the frame to be sent.
    feed.queue.lock().extend(pieces.iter().skip(1).cloned());
    audio
        .write(datagram::Datagram::new(
            Timestamp::unscaled(1_010_000),
            packet("phone", 1_010_000, OPUS),
        ))
        .unwrap();
    async fn phase(lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>, name: &str) {
        assert_eq!(tokio::time::timeout(WAIT, lines.next_line()).await.unwrap().unwrap().as_deref(), Some(name));
    }
    phase(&mut output, "INITIAL_MEDIA").await;
    let mut update = json!({});
    let video_track = json!({"name":"video-datagram","packaging":"ai-control.screen.fragments.v1"});
    add_media(&mut update, vec![video_track.clone()]);
    send(&mut phone._catalog, 1, &update);
    phase(&mut output, "AUDIO_REMOVED").await;
    demand_packet(&mut audio, false).await;
    assert!(video.priority().is_some());

    let mut reliable_audio = phone._route.broadcast().create_track("room-speakers",
        track::Info::default().with_timescale(Timescale::MICRO)
            .with_max_age(Duration::from_millis(250))).unwrap();
    add_media(&mut update, vec![video_track, json!({"name":"room-speakers","packaging":"ai-control.audio.v1","codec":"opus"})]);
    update["media"][1]["sourceId"] = "audio".into();
    send(&mut phone._catalog, 2, &update);
    demand(&reliable_audio, true).await;
    reliable_audio.write_frame(frame(1_100_000, &packet("phone", 1_100_000, OPUS))).unwrap();
    feed.queue.lock().extend(fragments(2, 1_120_000, &packet("phone", 1_120_000, IDR)));
    assert!(
        tokio::time::timeout(Duration::from_secs(12), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let report = output.next_line().await.unwrap().unwrap();
    assert_eq!(
        report,
        "PASS 81920-byte frame, live audio replacement and uninterrupted Datagram video"
    );
    demand_packet(&mut video, false).await;
    demand_packet(&mut audio, false).await;
}

#[tokio::test]
async fn native_two_hop_relay_delivers_the_first_fragment_before_the_last_and_releases_demand() {
    let hub = Hub::start().await;
    let tokens = hub.create("packets").await;
    let (_phone, mut up, feed, mut audio) = publishing_datagrams(&hub, "packets", &tokens).await;
    let status: Value = hub
        .status("packets", &tokens.controller_token)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(status["mediaDatagramSupported"], true);
    let (one, _incoming, mut reader) = viewer_packets(&hub, "packets", &tokens).await;
    let (two, incoming_two, mut reader_two) = viewer_packets(&hub, "packets", &tokens).await;
    demand_packet(&mut up, true).await;
    let original = packet("phone", 1_000_000, IDR);
    let mut big = original.to_vec();
    big.resize(80 * 1024, 0x55);
    let pieces = fragments(1, 1_000_000, &Bytes::from(big));
    feed.queue.lock().push_back(pieces[0].clone());
    for read in [&mut reader, &mut reader_two] {
        assert_eq!(
            tokio::time::timeout(WAIT, read.recv())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            pieces[0]
        );
    }
    // The last fragment has not entered the upstream queue yet.
    feed.queue.lock().extend(pieces.iter().skip(1).cloned());
    for read in [&mut reader, &mut reader_two] {
        for expected in pieces.iter().skip(1) {
            assert_eq!(
                &tokio::time::timeout(WAIT, read.recv())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap(),
                expected
            );
        }
    }
    let mut followed = incoming_two.consume().follow("room-media", None).unwrap();
    let b = followed.available().await.unwrap().unwrap();
    let catalog = next_catalog(&mut read_catalog(&b).await).await;
    let mut sound = b.datagrams(catalog_track(&catalog, "audio", "datagram")).unwrap();
    demand_packet(&mut audio, true).await;
    let p = datagram::Datagram::new(
        Timestamp::unscaled(1_010_000),
        packet("phone", 1_010_000, OPUS),
    );
    audio.write(p.clone()).unwrap();
    assert_eq!(
        tokio::time::timeout(WAIT, sound.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        p
    );
    drop(sound);
    demand_packet(&mut audio, false).await;
    drop(reader);
    one.abort(SessionError::Cancel.into());
    assert!(
        up.priority().is_some(),
        "second viewer retains shared upstream"
    );
    drop(reader_two);
    two.abort(SessionError::Cancel.into());
    demand_packet(&mut up, false).await;
}

#[tokio::test]
async fn packet_key_requests_are_authenticated_coalesced_and_bound_to_device() {
    let hub = Hub::start().await;
    let tokens = hub.create("keys").await;
    let (phone, _up, _feed, _audio) = publishing_datagrams(&hub, "keys", &tokens).await;
    let mut commands = phone.commands().await;
    let url = format!("{}{ROOMS}/keys/media/keyframe", hub.https);
    assert_eq!(
        hub.client.post(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    for _ in 0..5 {
        assert_eq!(
            hub.client
                .post(&url)
                .bearer_auth(&tokens.controller_token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    let got: Value = moq::read_json(&mut commands, Some(1)).await.unwrap();
    assert_eq!(got["type"], "requestVideoKey");
    assert_eq!(got["instanceId"], "phone");
    assert!(
        tokio::time::timeout(Duration::from_millis(180), commands.next_item())
            .await
            .is_err()
    );
    hub.delete("keys").await;
}
