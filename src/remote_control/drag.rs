use super::*;
use futures_util::FutureExt;
use moq_net_v22::{Prefix, Prefixes, SessionError, datagram, session, track};
use moq_tokio_v22::server;

pub(super) const ENDPOINT: &str = "/api/v1/remote-control/control/moq";
pub(super) const PATH: &str = "/api/v1/actions/drag";
pub(super) const MOVES: &str = "drag-moves";
pub(super) const MOVE_MAX_AGE: Duration = Duration::from_millis(100);
const COMMANDS: &str = "commands";
const NAMESPACE: &str = "room-control";
const SETUP_TIMEOUT: Duration = Duration::from_secs(4);
const IDLE: Duration = Duration::from_secs(8);
type Pending = (Instant, oneshot::Receiver<Result<DeviceReply, ApiError>>);

pub(super) struct Device {
    pub moves: watch::Sender<Option<Move>>,
    pub errors: watch::Receiver<Option<String>>,
}

#[derive(Clone)]
pub(super) struct Move {
    pub body: Value,
    pub at: Instant,
}

pub(super) async fn issue(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let registry = service.registry.lock().unwrap();
    let room = authorized_room(&registry.rooms, &id, &headers)?;
    let link = room.link.as_ref().ok_or(OFFLINE)?;
    if link.drag.is_none() {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED, "drag_not_supported"));
    }
    Ok(Json(json!({
        "ticket": service.viewers.insert(link, true)?,
        "port": service.device_port,
        "path": ENDPOINT,
        "namespace": NAMESPACE,
        "instanceId": link.instance,
        "expiresInMs": 10_000,
    })))
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    fn valid(self) -> bool {
        (0.0..=1.0).contains(&self.x) && (0.0..=1.0).contains(&self.y)
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "phase",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Boundary {
    Start { point: Point, screen_epoch: String },
    End { point: Point },
    Cancel,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Sample {
    after_command_seq: u64,
    point: Point,
}

struct Active {
    _slot: OwnedSemaphorePermit,
    id: String,
    epoch: String,
    anchor: u64,
    last_move: u64,
    expires: Instant,
}

impl Active {
    fn sample(&mut self, packet: datagram::Datagram, instance: &str) -> Option<Move> {
        let seq = packet.timestamp.value();
        if seq <= self.last_move || packet.payload.len() > 256 {
            return None;
        }
        let sample = serde_json::from_slice::<Sample>(&packet.payload).ok()?;
        if sample.after_command_seq != self.anchor || !sample.point.valid() {
            return None;
        }
        self.last_move = seq;
        let now = Instant::now();
        self.expires = now + IDLE;
        Some(Move {
            body: json!({
                "phase":"move", "dragId":self.id, "instanceId":instance,
                "requestId":format!("{}-m{seq}", self.id), "screenEpoch":self.epoch,
                "point":sample.point, "durationMs":32, "dragErrorsOnly":true,
            }),
            at: now,
        })
    }
}

async fn enqueue(
    link: &Link,
    gesture: &Active,
    phase: &str,
    point: Option<Point>,
) -> Result<Pending> {
    let request_id = format!("{}-{phase}", gesture.id);
    let (reply, result) = oneshot::channel();
    let deadline = Instant::now() + ACTION_TIMEOUT;
    // The caller owns Link.slot throughout the gesture, including cleanup.
    let mut body = json!({
        "phase":phase, "dragId":gesture.id, "instanceId":link.instance, "requestId":request_id,
    });
    if let Some(point) = point {
        body["point"] = json!(point);
        body["screenEpoch"] = json!(gesture.epoch);
        if phase == "move" {
            body["boundary"] = json!(true);
            body["beforeLift"] = json!(true);
            body["durationMs"] = json!(32);
        }
    }
    tokio::time::timeout_at(
        deadline,
        link.calls.send(Call {
            request_id,
            path: PATH,
            body,
            deadline,
            reply,
            _slot: None,
        }),
    )
    .await?
    .context("device disconnected")?;
    Ok((deadline, result))
}

async fn completed((deadline, result): Pending) -> Result<()> {
    let result = tokio::time::timeout_at(deadline, result)
        .await?
        .context("device action ended")?
        .map_err(|error| anyhow::anyhow!("{}", error.1))?;
    ensure!(result.status.is_success(), "device declined drag boundary");
    Ok(())
}

async fn drive(
    link: &Link,
    device: &Device,
    mut commands: track::Ordered,
    mut moves: datagram::Consumer,
    active: &mut Option<Active>,
) -> Result<()> {
    let mut errors = device.errors.clone();
    let mut reading_moves = true;
    let mut starting: Option<Pending> = None;
    for seq in 1.. {
        let boundary = moq::read_json::<Boundary>(&mut commands, Some(seq));
        tokio::pin!(boundary);
        let boundary = loop {
            let expires = active.as_ref().map(|drag| drag.expires);
            tokio::select! {
                biased;
                event = errors.changed() => {
                    event?;
                    if active.as_ref().is_some_and(|drag| errors.borrow_and_update().as_ref() == Some(&drag.id)) {
                        anyhow::bail!("device could not continue drag");
                    }
                    errors.borrow_and_update();
                }
                _ = async { tokio::time::sleep_until(expires.unwrap()).await }, if expires.is_some() => {
                    anyhow::bail!("drag idle");
                }
                result = async {
                    let (deadline, reply) = starting.as_mut().unwrap();
                    tokio::time::timeout_at(*deadline, reply).await
                }, if starting.is_some() => {
                    starting = None;
                    ensure!(matches!(result, Ok(Ok(Ok(reply))) if reply.status.is_success()),
                        "device declined drag start");
                }
                boundary = &mut boundary => break boundary?,
                packet = moves.recv(), if reading_moves => {
                    match packet {
                        Ok(Some(packet)) => {
                            let Some(drag) = active.as_mut() else { continue };
                            let mut newest = drag.sample(packet, &link.instance);
                            // Drain already queued packets and publish only the newest valid point.
                            for _ in 0..63 {
                                let Some(Ok(Some(packet))) = moves.recv().now_or_never() else { break };
                                if let Some(m) = drag.sample(packet, &link.instance) { newest = Some(m); }
                            }
                            if newest.is_some() { device.moves.send_replace(newest); }
                        }
                        _ => reading_moves = false,
                    }
                }
            }
        };
        match boundary {
            Boundary::Start {
                point,
                screen_epoch,
            } => {
                ensure!(
                    active.is_none()
                        && point.valid()
                        && screen_epoch.len() <= 20
                        && !screen_epoch.is_empty()
                        && screen_epoch.bytes().all(|b| b.is_ascii_digit()),
                    "invalid drag start"
                );
                let slot = link
                    .slot
                    .clone()
                    .try_acquire_owned()
                    .context("device busy")?;
                let id = issue_token()
                    .map_err(|error| anyhow::anyhow!("{}", error.1))?
                    .0;
                let drag = active.insert(Active {
                    _slot: slot,
                    id,
                    epoch: screen_epoch,
                    anchor: seq,
                    last_move: 0,
                    expires: Instant::now() + IDLE,
                });
                // Forward moves while the reliable START response is in flight.
                // Android anchors them to START and never applies one before it.
                starting = Some(enqueue(link, drag, "start", Some(point)).await?);
            }
            Boundary::End { point } => {
                ensure!(point.valid(), "invalid final position");
                let Some(drag) = active.as_ref() else {
                    continue;
                };
                device.moves.send_replace(None);
                if let Some(start) = starting.take() {
                    completed(start).await?;
                }
                completed(enqueue(link, drag, "move", Some(point)).await?).await?;
                completed(enqueue(link, drag, "end", None).await?).await?;
                active.take();
            }
            Boundary::Cancel => {
                let Some(drag) = active.as_ref() else {
                    continue;
                };
                device.moves.send_replace(None);
                if let Some(start) = starting.take() {
                    completed(start).await?;
                }
                completed(enqueue(link, drag, "end", None).await?).await?;
                active.take();
            }
        }
    }
    Ok(())
}

pub(super) async fn serve(request: server::Request, link: Arc<Link>) -> Result<()> {
    let Some(device) = &link.drag else {
        request.reject(SessionError::Unauthorized);
        return Ok(());
    };
    let mut closing = link.close.subscribe();
    let incoming = moq::limited_origin(64 * 1024);
    let scope = incoming.scope("", &Prefixes::from(Prefix::try_from(NAMESPACE)?))?;
    let mut limits = session::Limits::default();
    limits.announces = 1;
    limits.live_edges = Some(64 * 1024);
    let session = tokio::select! {
        _ = closing.wait_for(|closed| *closed) => return Ok(()),
        result = tokio::time::timeout(SETUP_TIMEOUT, request.with_subscriber(scope).with_limits(limits).ok()) => result??,
    };
    let mut active = None;
    let mut route = incoming.consume().follow(NAMESPACE, None)?;
    let work = async {
        let (broadcast, commands, moves) = tokio::time::timeout(SETUP_TIMEOUT, async {
            let broadcast = route.available().await?.context("drag route closed")?;
            let commands = moq::subscribe(&broadcast, COMMANDS, 1).await?;
            let mut moves = broadcast.datagrams(MOVES)?;
            moves.set_priority(32);
            Ok::<_, anyhow::Error>((broadcast, commands, moves))
        })
        .await??;
        let _broadcast = broadcast;
        drive(&link, device, commands, moves, &mut active).await
    };
    let result = tokio::select! {
        _ = closing.wait_for(|closed| *closed) => Ok(()),
        _ = session.closed() => Ok(()),
        result = work => result,
    };
    session.abort(SessionError::Cancel.into());
    if let Some(drag) = active {
        device.moves.send_replace(None);
        // Use the same request ID if END was already sent; the phone deduplicates it.
        // If its device link closes, the phone releases its owned drags itself.
        if !*link.close.borrow() {
            if let Ok(end) = enqueue(&link, &drag, "end", None).await {
                let _ = completed(end).await;
            }
        }
    }
    result
}
