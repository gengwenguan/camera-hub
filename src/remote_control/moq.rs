use super::*;
use anyhow::bail;
use moq_net_v22::{
    Prefix, Prefixes, Session, SessionError, Timestamp, broadcast, cache, datagram, frame, origin,
    session, track,
};
use moq_tokio_v22::{Transport, server, tls};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::task::JoinSet;

const VERSION: &str = "moq-transport-22";
const COMMANDS: &str = "commands";
const RESULTS: &str = "results";
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT: Duration = Duration::from_secs(3);

#[path = "video_rate.rs"]
mod video_rate;

pub(super) struct HubIdentity(pub Arc<CertificateService>);

impl std::fmt::Debug for HubIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hub TLS identity")
    }
}

impl ResolvesServerCert for HubIdentity {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.0.resolve_tls_key(hello)
    }
}

pub(super) async fn listen(
    bind: SocketAddr,
    identity: Arc<dyn ResolvesServerCert>,
) -> Result<server::Listener> {
    let mut config = server::Config::default();
    config.listen.bind = Some(moq_tokio_v22::listen::Bind::Addr(bind));
    config.listen.version = vec![VERSION.parse().map_err(anyhow::Error::msg)?];
    config.listen.implementation = Some("camera-hub-remote-control/1".into());
    config.tls = Some(tls::Serve::resolver(identity, &tls::Listen::default())?);
    config.quic.max_streams = Some(32);
    config.quic.stream_receive_window = Some(64 * 1024);
    config.quic.receive_window = Some(moq_net_v22::transport::MIN_RECEIVE_WINDOW);
    Ok(config.init()?.listen().await?)
}

pub(super) async fn serve(mut listener: server::Listener, service: Arc<RemoteControlService>) {
    let mut peers = JoinSet::new();
    let mut viewers = JoinSet::new();
    let mut controllers = JoinSet::new();
    loop {
        let request = tokio::select! {
            request = listener.accept() => match request {
                Ok(request) => request,
                Err(error) => {
                    tracing::error!(%error, "remote control MoQT listener stopped");
                    return;
                }
            },
            _ = peers.join_next(), if !peers.is_empty() => continue,
            _ = viewers.join_next(), if !viewers.is_empty() => continue,
            _ = controllers.join_next(), if !controllers.is_empty() => continue,
        };
        let forwarded = service.eval_peer(request.remote_addr());
        if request.transport() == Transport::WebTransport {
            let control = request.path() == drag::ENDPOINT;
            if (!control && request.path() != viewer::ENDPOINT) || request.query().is_some() {
                request.reject(SessionError::Unauthorized);
                continue;
            }
            let token = request
                .token()
                .filter(|token| token.kind == moq_net_v22::setup::Token::OUT_OF_BAND);
            let eval = forwarded.and_then(|addr| token.as_ref().filter(|_| !control)
                .and_then(|t| service.eval_viewer(addr, &t.value)));
            let (link, binding) = if let Some((link, guard, repair, count, end)) = eval {
                (link, Some((guard,repair,count,end)))
            } else if forwarded.is_none() && let Some(link) = token
                .and_then(|token| service.viewers.redeem(&token.value, control)) {
                (link,None)
            } else {
                request.reject(SessionError::Unauthorized);
                continue;
            };
            let (slots, sessions) = if control {
                (&link.control_slots, &mut controllers)
            } else {
                (&link.viewer_slots, &mut viewers)
            };
            let permit = slots
                .clone()
                .try_acquire_owned()
                .ok()
                .filter(|_| sessions.len() < MAX_ROOMS * viewer::PER_ROOM);
            let Some(permit) = permit else {
                request.reject(SessionError::TooManyRequests);
                continue;
            };
            sessions.spawn(async move {
                let _permit = permit;
                let result = if let Some((_binding, repair, count, end))=binding {
                    viewer::serve_with_repair(request,link,repair,Some(count),Some(end)).await
                } else if control {
                    drag::serve(request, link).await
                } else {
                    viewer::serve(request, link).await
                };
                if let Err(error) = result {
                    tracing::debug!(%error, "remote control viewer session ended");
                }
            });
            continue;
        }
        let who = (request.transport() == Transport::Quic)
            .then(|| request.token())
            .flatten()
            .filter(|token| token.kind == moq_net_v22::setup::Token::OUT_OF_BAND)
            .and_then(|token| service.admit(&token.value));
        let Some(mut who) = who else {
            request.reject(SessionError::Unauthorized);
            continue;
        };
        let binding = match (who.evaluation,forwarded) {
            (false,None)=>None,
            (true,Some(addr))=>match service.attach_device(addr,&who.room) {
                Some(g)=>Some(g), None=>{request.reject(SessionError::Unauthorized);continue}
            },
            _=>{request.reject(SessionError::Unauthorized);continue}
        };
        who.eval_addr=forwarded;
        // Allow a staged replacement for every online room.
        if peers.len() >= MAX_ROOMS * 2 {
            request.reject(SessionError::TooManyRequests);
            continue;
        }
        let service = service.clone();
        peers.spawn(async move {
            let _binding=binding;
            if let Err(error) = peer(request, &service, &who).await {
                tracing::debug!(room = %who.room, %error, "remote control device session ended");
            }
        });
    }
}

pub(super) fn limited_origin(capacity: u64) -> origin::Producer {
    let mut options = origin::Config::default();
    options.pool = cache::Pool::new(
        cache::Config::default()
            .with_capacity(capacity)
            .with_expiry(SETUP_TIMEOUT),
    );
    moq_tokio_v22::origin::spawn_config(options)
}

async fn peer(
    request: server::Request,
    service: &RemoteControlService,
    who: &Admission,
) -> Result<()> {
    let device_namespace = format!("remote/{}/device", who.room);
    let outgoing = limited_origin(128 * 1024);
    // Allow a 2 MiB snapshot alongside a 512 KiB video GOP and control/audio data.
    let receive_budget = snapshot::MAX_JPEG + 768 * 1024;
    let incoming = limited_origin(receive_budget);
    let scope = incoming.scope(
        "",
        &Prefixes::from(Prefix::try_from(device_namespace.as_str())?),
    )?;
    let mut limits = session::Limits::default();
    limits.announces = 1;
    limits.live_edges = Some(receive_budget);
    let session = request
        .with_publisher(&outgoing)
        .with_subscriber(scope)
        .with_limits(limits)
        .ok()
        .await?;
    let result = device_loop(
        &session,
        &incoming,
        &outgoing,
        &device_namespace,
        service,
        who,
    )
    .await;
    service.deactivate(who);
    session.abort(match &result {
        Ok(reason) => reason.clone(),
        Err(_) => SessionError::ProtocolViolation.into(),
    });
    result.map(|_| ())
}

#[derive(Deserialize)]
struct Catalog {
    control: ControlCatalog,
    #[serde(flatten)]
    media: DeviceMedia,
}

#[derive(Deserialize)]
struct DeviceMedia {
    timescale: Option<u32>,
    #[serde(default)]
    tracks: Value,
    #[serde(default, rename = "media")]
    bindings: Vec<media_catalog::Binding>,
}

impl DeviceMedia {
    fn validate(
        self,
        namespace: &str,
    ) -> Result<BTreeMap<String, (media_catalog::Spec, media_catalog::Format)>> {
        media_catalog::validate(self.timescale, &self.tracks, self.bindings, namespace)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlCatalog {
    control_session_id: String,
    commands_namespace: String,
    commands_track: String,
    results_track: String,
    snapshot_track: Option<String>,
    actions: Option<Vec<String>>,
    #[serde(default)]
    video_clock: bool,
    drag_move_track: Option<String>,
    #[serde(default)]
    drag_move_action_anchor: bool,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Message {
    Ready {
        version: u32,
        instance_id: String,
    },
    Result {
        instance_id: String,
        request_id: String,
        http_status: u16,
        body: Value,
    },
    Snapshot(snapshot::Reply),
    DragError {
        instance_id: String,
        drag_id: String,
    },
    Clock {
        #[serde(flatten)]
        fields: Value,
    },
    Closed,
}

struct DeviceTracks {
    _publication: origin::Route,
    device: broadcast::Consumer,
    snapshot_supported: bool,
    clock_supported: bool,
    actions: ActionCapabilities,
    media: BTreeMap<String, (media_catalog::Spec, media_catalog::Format)>,
    catalog: track::Ordered,
    control_id: String,
    instance: String,
    commands: track::Producer,
    moves: Option<datagram::Producer>,
    results: track::Ordered,
}

async fn prepare(
    incoming: &origin::Producer,
    outgoing: &origin::Producer,
    device_namespace: &str,
    room: &str,
) -> Result<DeviceTracks> {
    let mut route = incoming.consume().follow(device_namespace, None)?;
    let device = route.available().await?.context("device route closed")?;
    let mut catalog = device
        .track(media_catalog::NAME)?
        .subscribe(
            track::Subscription::default()
                .with_ranges([track::Range::default().with_priority(100)]),
        )
        .await?
        .ordered();
    let Catalog { control, media } = serde_json::from_slice(&next_catalog(&mut catalog).await?)?;
    let media = media.validate(device_namespace)?;
    ensure!(
        valid_id(&control.control_session_id)
            && control.commands_namespace
                == format!("remote/{room}/control/{}", control.control_session_id)
            && control.commands_track == COMMANDS
            && control.results_track == RESULTS,
        "invalid control Catalog"
    );
    let publication = outgoing.route(
        control.commands_namespace.as_str(),
        origin::RouteOptions::default(),
    )?;
    let command_track = publication
        .broadcast()
        .create_track(
            COMMANDS,
            track::Info::default()
                .with_priority(32)
                .with_max_age(SETUP_TIMEOUT),
        )
        .context("create commands track")?;
    let moves = if control.drag_move_track.as_deref() == Some(drag::MOVES)
        && control.drag_move_action_anchor
        && control
            .actions
            .as_ref()
            .is_some_and(|a| a.iter().any(|a| a == "drag"))
    {
        Some(
            publication
                .broadcast()
                .create_datagrams(drag::MOVES, datagram::Info::default().with_priority(32))
                .context("create device drag track")?,
        )
    } else {
        None
    };
    let mut results = subscribe(&device, RESULTS, 0).await?;
    // No action can reach this session yet, so the first result must be ready at group zero.
    let Message::Ready {
        version: 1,
        instance_id,
    } = read_json(&mut results, Some(0)).await?
    else {
        bail!("expected device ready");
    };
    ensure!(valid_instance(&instance_id), "invalid device instance");
    Ok(DeviceTracks {
        _publication: publication,
        device,
        snapshot_supported: control.snapshot_track.as_deref() == Some(snapshot::TRACK),
        actions: ActionCapabilities::from_catalog(control.actions.as_deref()),
        clock_supported: control.video_clock,
        media,
        catalog,
        control_id: control.control_session_id,
        instance: instance_id,
        commands: command_track,
        moves,
        results,
    })
}

async fn next_catalog(reader: &mut track::Ordered) -> Result<bytes::Bytes> {
    loop {
        let mut group = match reader.next_item().await? {
            Some(track::Item::Group(group)) => group,
            Some(track::Item::Gap { .. }) => continue, // Every revision is a full replacement.
            _ => bail!("device catalog closed"),
        };
        let mut frame = match group.next_frame().await {
            Ok(Some(frame)) => frame,
            Err(moq_net_v22::Error::Stream(_)) | Ok(None) => continue,
            Err(error) => return Err(error.into()),
        };
        ensure!(frame.size <= MAX_MESSAGE as u64, "device catalog too large");
        match frame.read_all().await {
            Ok(bytes) => return Ok(bytes),
            Err(moq_net_v22::Error::Stream(_)) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

async fn follow_catalog(
    mut reader: track::Ordered,
    media: &media::Media,
    namespace: &str,
) -> Result<()> {
    loop {
        let bytes = next_catalog(&mut reader).await?;
        match serde_json::from_slice::<DeviceMedia>(&bytes)
            .context("invalid device media catalog")
            .and_then(|update| update.validate(namespace))
        {
            Ok(snapshot) => media.update(snapshot),
            Err(error) => tracing::debug!(%error, "ignored device media catalog update"),
        }
        tokio::task::consume_budget().await;
    }
}

pub(super) async fn subscribe(
    device: &broadcast::Consumer,
    name: &str,
    start: u64,
) -> Result<track::Ordered> {
    let subscriber = device
        .track(name)?
        .subscribe(
            track::Subscription::default().with_ranges([track::Range::from(track::Start::Time(
                start,
            ))
            .with_order(track::Order::Ascending)
            .with_priority(32)]),
        )
        .await?;
    Ok(subscriber.ordered())
}

pub(super) async fn read_json<T: for<'de> Deserialize<'de>>(
    track: &mut track::Ordered,
    seq: Option<u64>,
) -> Result<T> {
    let mut group = match track.next_item().await? {
        Some(track::Item::Group(group)) => group,
        Some(track::Item::Gap { range, error, .. }) => {
            bail!("missing device group {range:?}: {error}")
        }
        _ => bail!("device track closed"),
    };
    ensure!(
        seq.is_none_or(|seq| group.start == seq),
        "gap in device groups"
    );
    let mut frame = group.next_frame().await?.context("empty device group")?;
    ensure!(frame.size <= MAX_MESSAGE as u64, "device message too large");
    serde_json::from_slice(&frame.read_all().await?)
        .map_err(|_| anyhow::anyhow!("invalid device message"))
}

async fn device_loop(
    session: &Session,
    incoming: &origin::Producer,
    outgoing: &origin::Producer,
    device_namespace: &str,
    service: &RemoteControlService,
    who: &Admission,
) -> Result<moq_net_v22::Error> {
    let mut device = tokio::select! {
        reason = session.closed() => return Ok(reason),
        tracks = tokio::time::timeout(SETUP_TIMEOUT, prepare(incoming, outgoing, device_namespace, &who.room)) => {
            match tracks {
                Ok(result) => result?,
                Err(_) => return Ok(SessionError::Timeout.into()),
            }
        }
    };
    let (calls, mut inbox) = mpsc::channel(1);
    let action_slot = Arc::new(Semaphore::new(1));
    let (probes, mut probe_requests) = mpsc::channel::<clock::Request>(1);
    let (pictures, mut picture_requests) = mpsc::channel::<snapshot::Request>(1);
    let (close, mut closing) = watch::channel(false);
    let (consumed, mut progress) = watch::channel(None);
    let (moves, mut latest_move) = watch::channel::<Option<drag::Move>>(None);
    let (failed_drag, errors) = watch::channel(None);
    let key_request = Arc::new(tokio::sync::Notify::new());
    let mut last_key = Instant::now() - Duration::from_secs(1);
    let mut rate=video_rate::Policy::default();
    let mut rate_tick=tokio::time::interval(Duration::from_millis(500));
    rate_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let media = media::Media::new(
        device.device.clone(),
        consumed,
        &device.instance,
        closing.clone(),
        key_request.clone(),
    );
    media.update(std::mem::take(&mut device.media));
    let link = Arc::new(Link {
        instance: device.instance.clone(),
        eval_repair: device.actions.eval_repair,
        eval_addr:who.eval_addr,
        actions: device.actions.clone(),
        close,
        slot: action_slot.clone(),
        calls,
        clock: device.clock_supported.then(|| clock::Probes {
            requests: probes,
            slot: Semaphore::new(1),
        }),
        media,
        viewer_slots: Arc::new(Semaphore::new(viewer::PER_ROOM)),
        control_slots: Arc::new(Semaphore::new(viewer::PER_ROOM)),
        drag: device
            .moves
            .is_some()
            .then_some(drag::Device { moves, errors }),
        snapshots: device.snapshot_supported.then(|| snapshot::Snapshots {
            device: device.device.clone(),
            requests: pictures,
            slot: Semaphore::new(1),
        }),
    });
    if !service.activate(who, link.clone()) {
        return Ok(SessionError::Cancel.into());
    }
    let watch_catalog = async {
        if let Err(error) = follow_catalog(device.catalog, &link.media, device_namespace).await {
            tracing::debug!(%error, "device catalog updates ended");
            link.media.update(BTreeMap::new());
        }
        std::future::pending::<()>().await;
    };
    tokio::pin!(watch_catalog);
    let mut seq = 1;
    let mut drag_anchor = None;
    let mut move_seq = 0;
    let mut pending: Option<Call> = None;
    let mut picture: Option<(u64, snapshot::Request)> = None;
    let mut probe: Option<(u64, clock::Request)> = None;
    let mut last_probe: Option<Instant> = None;
    let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    for result_seq in 1.. {
        // A heartbeat or a newly queued action must never cancel a read that
        // has already taken the result group and is still reading its frame.
        let result = read_json(&mut device.results, Some(result_seq));
        tokio::pin!(result);
        let message = loop {
            tokio::select! {
                biased;
                _ = closing.changed() => return Ok(SessionError::Cancel.into()),
                reason = session.closed() => return Ok(reason),
                _ = &mut watch_catalog => unreachable!(),
                _ = wait_pending(&pending), if pending.is_some() => {
                    let _ = pending.take().unwrap().reply.send(Err(TIMED_OUT));
                    // Do not reuse this link after an ambiguous timeout: a late
                    // result could match a retried request with the same ID.
                    return Ok(SessionError::Timeout.into());
                }
                message = &mut result => break message?,
                call = inbox.recv(), if pending.is_none() => {
                    let Some(call) = call else { return Ok(SessionError::Cancel.into()) };
                    if call.reply.is_closed() || call.deadline <= Instant::now() {
                        continue;
                    }
                    let sent = service.while_current(who, || write_command(
                        &mut device.commands, seq, &device.instance, &device.control_id, Command::Action(&call)
                    ));
                    let Some(sent) = sent else {
                        let _ = call.reply.send(Err(OFFLINE));
                        return Ok(SessionError::Cancel.into());
                    };
                    sent?;
                    drag_anchor = if call.path == drag::PATH && call.body["phase"] == "start" {
                        call.body["dragId"].as_str().map(|id| (id.to_owned(), seq))
                    } else {
                        None
                    };
                    pending = Some(call);
                    seq += 1;
                    heartbeat.reset();
                }
                changed = latest_move.changed(), if device.moves.is_some() => {
                    if changed.is_err() { return Ok(SessionError::Cancel.into()) }
                    let movement = latest_move.borrow_and_update().clone();
                    if let (Some(m), Some((id, anchor)), Some(track)) =
                        (movement, &drag_anchor, device.moves.as_mut())
                        && m.body["dragId"].as_str() == Some(id.as_str())
                        && m.at.elapsed() <= drag::MOVE_MAX_AGE
                    {
                        let payload = serde_json::to_vec(&json!({
                            "afterCommandSeq": anchor, "body": m.body,
                        }))?;
                        if payload.len() <= 1000 {
                            move_seq += 1;
                            track.write(datagram::Datagram::new(Timestamp::unscaled(move_seq), payload))?;
                        }
                    }
                }
                request = picture_requests.recv(), if device.snapshot_supported => {
                    let Some(reply) = request else { return Ok(SessionError::Cancel.into()) };
                    if reply.is_closed() { continue; }
                    let sent = service.while_current(who, || write_command(
                        &mut device.commands, seq, &device.instance, &device.control_id, Command::Snapshot
                    ));
                    let Some(sent) = sent else { return Ok(SessionError::Cancel.into()) };
                    sent?;
                    // An HTTP timeout drops its receiver. Its late result cannot
                    // complete the next capture because each has a distinct seq.
                    picture = Some((seq, reply));
                    seq += 1;
                    heartbeat.reset();
                }
                request = probe_requests.recv(), if device.clock_supported => {
                    let Some(reply) = request else { return Ok(SessionError::Cancel.into()) };
                    if reply.is_closed() { continue; }
                    if pending.is_some() || action_slot.available_permits() == 0
                        || last_probe.is_some_and(|sent| sent.elapsed() < clock::INTERVAL)
                    {
                        let _ = reply.send(Err(clock::SKIPPED));
                        continue;
                    }
                    let sent = service.while_current(who, || write_command(
                        &mut device.commands, seq, &device.instance, &device.control_id, Command::Clock
                    ));
                    let Some(sent) = sent else { return Ok(SessionError::Cancel.into()) };
                    sent?;
                    // After HTTP timeout, a new probe may replace the closed
                    // sender. A late sample can never match its distinct seq.
                    probe = Some((seq, reply));
                    last_probe = Some(Instant::now());
                    seq += 1;
                    heartbeat.reset();
                }
                changed = progress.changed() => {
                    if changed.is_err() { return Ok(SessionError::Cancel.into()) }
                    let pts = *progress.borrow_and_update();
                    if let Some(pts) = pts {
                        write_command(&mut device.commands, seq, &device.instance, &device.control_id, Command::VideoConsumed(pts))?;
                        seq += 1;
                        heartbeat.reset();
                    }
                }
                _ = heartbeat.tick() => {
                    write_command(&mut device.commands, seq, &device.instance, &device.control_id, Command::Ping)?;
                    seq += 1;
                }
                _ = key_request.notified() => {
                    if last_key.elapsed() >= Duration::from_millis(150) {
                        rate.request();
                        write_command(&mut device.commands,seq,&device.instance,&device.control_id,Command::RequestVideoKey)?;
                        seq+=1;
                        last_key=Instant::now();
                    }
                }
                _ = rate_tick.tick(), if device.actions.adaptive_video => {
                    let (exclusive,counts)=link.media.rate_window();
                    if let Some(bps)=rate.window(Instant::now(),exclusive,counts){
                        tracing::info!(bps, exclusive, skipped=counts.0, late=counts.1, fresh=counts.2, "relay video encoder target changed");
                        write_command(&mut device.commands,seq,&device.instance,&device.control_id,Command::VideoRate(bps))?;
                        seq+=1;
                    }
                }
            }
        };
        match message {
            Message::Result {
                instance_id,
                request_id,
                http_status,
                body,
            } => {
                let call = pending.take().context("unsolicited action result")?;
                ensure!(
                    instance_id == device.instance
                        && request_id == call.request_id
                        && (200..=599).contains(&http_status)
                        && body.is_object(),
                    "invalid action result"
                );
                let reply = DeviceReply {
                    status: StatusCode::from_u16(http_status)?,
                    body,
                };
                service.while_current(who, || call.reply.send(Ok(reply)));
            }
            Message::Snapshot(result) => {
                if let Some((_, reply)) = picture.take_if(|(key, _)| *key == result.seq) {
                    service.while_current(who, || reply.send(result));
                }
            }
            Message::DragError {
                instance_id,
                drag_id,
            } => {
                if instance_id == device.instance && valid_instance(&drag_id) {
                    failed_drag.send_replace(Some(drag_id));
                }
            }
            Message::Clock { fields } => {
                if let Some((key, _)) = probe.as_ref()
                    && let Some(sample) = clock::Sample::from_reply(&fields, *key, &device.instance)
                {
                    let (_, reply) = probe.take().unwrap();
                    service.while_current(who, || reply.send(Ok(sample)));
                }
            }
            Message::Closed => return Ok(SessionError::Cancel.into()),
            Message::Ready { .. } => bail!("duplicate device ready"),
        }
    }
    unreachable!()
}

async fn wait_pending(pending: &Option<Call>) {
    if let Some(call) = pending {
        tokio::time::sleep_until(call.deadline).await;
    }
}

enum Command<'a> {
    VideoRate(u32),
    RequestVideoKey,
    Ping,
    Clock,
    Snapshot,
    Action(&'a Call),
    VideoConsumed(u64),
}

fn write_command(
    track: &mut track::Producer,
    seq: u64,
    instance: &str,
    control: &str,
    command: Command<'_>,
) -> Result<()> {
    let mut envelope = json!({
        "type": "ping", "seq": seq, "instanceId": instance, "controlSessionId": control,
    });
    match command {
        Command::VideoRate(bps) => {
            envelope["type"]="setVideoBitrate".into();
            envelope["bps"]=bps.into();
        }
        Command::RequestVideoKey => {
            envelope["type"] = "requestVideoKey".into();
        }
        Command::Ping => (),
        Command::Clock => {
            envelope["type"] = "clock".into();
            envelope["id"] = seq.to_string().into();
        }
        Command::Snapshot => envelope["type"] = "snapshot".into(),
        Command::VideoConsumed(pts) => {
            envelope["type"] = "videoConsumed".into();
            envelope["timestampUs"] = pts.to_string().into();
        }
        Command::Action(call) => {
            envelope["type"] = "action".into();
            envelope["path"] = call.path.into();
            envelope["requestId"] = json!(call.request_id);
            envelope["body"] = json!(call.body);
        }
    }
    let bytes = serde_json::to_vec(&envelope)?;
    ensure!(bytes.len() <= MAX_MESSAGE, "command too large");
    track.write_frame(frame::Frame::new(Timestamp::unscaled(seq), bytes))?;
    Ok(())
}
