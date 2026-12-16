//! One opt-in evaluation room, one bounded run, two independently shaped QUIC connections.
mod network;
use super::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{
    Weak,
    atomic::{AtomicU64, Ordering::Relaxed},
};

pub(super) fn local_target(ip: IpAddr, port: u16) -> SocketAddr {
    SocketAddr::new(
        match ip {
            IpAddr::V4(a) if a.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(a) if a.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
            a => a,
        },
        port,
    )
}
fn canonical(a: SocketAddr) -> SocketAddr {
    SocketAddr::new(a.ip().to_canonical(), a.port())
}
const UNAVAILABLE: ApiError = ApiError(StatusCode::CONFLICT, "evaluation_not_ready");
const INVALID: ApiError = ApiError(StatusCode::BAD_REQUEST, "invalid_evaluation_profile");

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Direction {
    delay_ms: u16,
    jitter_ms: u16,
    loss_bp: u16,
    rate_kbps: u32,
    queue_kib: u16,
}
impl Direction {
    fn valid(self) -> bool {
        self.delay_ms <= 3000
            && self.jitter_ms <= 1000
            && self.loss_bp <= 10000
            && self.rate_kbps <= 1_000_000
            && (4..=512).contains(&self.queue_kib)
    }
}
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    Stream,
    Datagram,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Profile {
    // phone→Hub, Hub→phone, browser→Hub, Hub→browser. Includes QUIC acknowledgments.
    directions: [Direction; 4],
    seed: u32,
    protocol: Protocol,
    repair_up: bool,
    repair_down: bool,
    warmup_s: u16,
    duration_s: u16,
    source_fps: u8,
    timely_ms: u16,
}
impl Profile {
    fn validate(&self) -> Result<(), ApiError> {
        if self.directions.iter().all(|d| d.valid())
            && self.warmup_s <= 30
            && (3..=180).contains(&self.duration_s)
            && (1..=120).contains(&self.source_fps)
            && (20..=3000).contains(&self.timely_ms)
            && (self.protocol == Protocol::Datagram || !(self.repair_up || self.repair_down))
        {
            Ok(())
        } else {
            Err(INVALID)
        }
    }
}
#[derive(Default)]
struct Counts {
    received: AtomicU64,
    bytes: AtomicU64,
    lost: AtomicU64,
    overflow: AtomicU64,
    sent: AtomicU64,
    ingress_full: AtomicU64,
}
impl Counts {
    fn json(&self) -> Value {
        json!({"received":self.received.load(Relaxed),"receivedBytes":self.bytes.load(Relaxed),
        "randomDrop":self.lost.load(Relaxed),"queueDrop":self.overflow.load(Relaxed),
        "forwarded":self.sent.load(Relaxed),"ingressDrop":self.ingress_full.load(Relaxed)})
    }
}
type Core = Arc<Mutex<Inner>>;
struct Run {
    id: String,
    ticket: Option<TokenHash>,
    link: Weak<Link>,
    up: SocketAddr,
    down: Option<SocketAddr>,
    profile: Profile,
    counts: [Arc<Counts>; 4],
    expires: Instant,
    phase: &'static str,
    repair_base: Option<u64>,
    repairs_up: Option<u64>,
    repairs_down: Arc<AtomicU64>,
    end: watch::Sender<bool>,
}
impl Run {
    fn report(&self) -> Value {
        json!({"phase":self.phase,"directions":self.counts.each_ref().map(|c|c.json()),
        "upstreamRepairFragments":self.repairs_up,"downstreamRepairFragments":self.repairs_down.load(Relaxed)})
    }
}
#[derive(Default)]
struct Inner {
    flows: BTreeMap<SocketAddr, network::Gate>,
    // A UDP tuple cannot be attributed to two concurrent authenticated QUIC sessions.
    bindings: BTreeMap<SocketAddr, Arc<()>>,
    device: Option<SocketAddr>,
    run: Option<Run>,
}
impl Inner {
    fn stop(&mut self, reason: &'static str) {
        let Some(r) = &mut self.run else { return };
        if *r.end.borrow() {
            return;
        }
        r.phase = reason;
        for addr in [Some(r.up), r.down].into_iter().flatten() {
            if let Some(g) = self.flows.get(&addr) {
                g.send_replace(None);
            }
        }
        r.end.send_replace(true);
    }
    fn expire(&mut self) {
        if self
            .run
            .as_ref()
            .is_some_and(|r| Instant::now() >= r.expires || r.link.upgrade().is_none())
        {
            self.stop("expired")
        }
    }
    fn remove_flow(&mut self, addr: SocketAddr) {
        self.flows.remove(&addr);
        self.bindings.remove(&addr);
        if self.device == Some(addr) {
            self.device = None
        }
        if self
            .run
            .as_ref()
            .is_some_and(|r| r.up == addr || r.down == Some(addr))
        {
            self.stop("disconnected")
        }
    }
}
pub(super) struct Lab {
    room: String,
    pub port: u16,
    core: Core,
    task: JoinHandle<()>,
}
impl Drop for Lab {
    fn drop(&mut self) {
        self.core.lock().unwrap().stop("disabled");
        self.task.abort();
    }
}
pub(super) struct Attachment {
    core: Core,
    addr: SocketAddr,
    identity: Arc<()>,
}
impl Drop for Attachment {
    fn drop(&mut self) {
        let mut state = self.core.lock().unwrap();
        if !state
            .bindings
            .get(&self.addr)
            .is_some_and(|id| Arc::ptr_eq(id, &self.identity))
        {
            return;
        }
        state.bindings.remove(&self.addr);
        if state.device == Some(self.addr) {
            state.device = None;
        }
        if state
            .run
            .as_ref()
            .is_some_and(|r| r.up == self.addr || r.down == Some(self.addr))
        {
            state.stop("disconnected");
        }
    }
}
impl RemoteControlService {
    pub(super) fn enable_eval(&self, room: &str) -> Result<u16, ApiError> {
        let mut slot = self.lab.lock().unwrap();
        if slot.is_some() {
            return Err(UNAVAILABLE);
        }
        let socket = std::net::UdpSocket::bind(self.eval_bind)
            .and_then(|s| {
                s.set_nonblocking(true)?;
                Ok(s)
            })
            .and_then(tokio::net::UdpSocket::from_std)
            .map_err(|_| {
                ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "evaluation_port_unavailable",
                )
            })?;
        let port = socket.local_addr().map_err(|_| UNAVAILABLE)?.port();
        let core = Core::default();
        let task = tokio::spawn(network::serve(socket, self.eval_target, core.clone()));
        *slot = Some(Lab {
            room: room.into(),
            port,
            core,
            task,
        });
        Ok(port)
    }
    pub(super) fn eval_peer(&self, addr: Option<SocketAddr>) -> Option<SocketAddr> {
        let addr = canonical(addr?);
        self.lab
            .lock()
            .unwrap()
            .as_ref()?
            .core
            .lock()
            .unwrap()
            .flows
            .contains_key(&addr)
            .then_some(addr)
    }
    pub(super) fn attach_device(&self, addr: SocketAddr, room: &str) -> Option<Attachment> {
        let lock = self.lab.lock().unwrap();
        let lab = lock.as_ref().filter(|l| l.room == room)?;
        let mut inner = lab.core.lock().unwrap();
        if !inner.flows.contains_key(&addr) || inner.bindings.contains_key(&addr) {
            return None;
        }
        let identity = Arc::new(());
        inner.bindings.insert(addr, identity.clone());
        Some(Attachment {
            core: lab.core.clone(),
            addr,
            identity,
        })
    }
    pub(super) fn eval_device_ready(&self, room: &str, addr: SocketAddr) -> bool {
        let lock = self.lab.lock().unwrap();
        let Some(lab) = lock.as_ref().filter(|l| l.room == room) else {
            return false;
        };
        let mut inner = lab.core.lock().unwrap();
        if !inner.flows.contains_key(&addr) {
            return false;
        }
        inner.stop("device_changed");
        inner.device = Some(addr);
        true
    }
    pub(super) fn eval_viewer(
        &self,
        addr: SocketAddr,
        token: &[u8],
    ) -> Option<(
        Arc<Link>,
        Attachment,
        bool,
        Arc<AtomicU64>,
        watch::Receiver<bool>,
    )> {
        if token.len() != 64 {
            return None;
        }
        let lock = self.lab.lock().unwrap();
        let lab = lock.as_ref()?;
        let mut inner = lab.core.lock().unwrap();
        inner.expire();
        if !inner.flows.contains_key(&addr) || inner.bindings.contains_key(&addr) {
            return None;
        }
        let run = inner.run.as_mut()?;
        if run.phase != "preparing"
            || run.down.is_some()
            || run.ticket.as_ref() != Some(&token_hash(token))
        {
            return None;
        }
        let link = run.link.upgrade().filter(|l| !*l.close.borrow())?;
        run.ticket = None;
        run.down = Some(addr);
        let (repair, count, end) = (
            run.profile.repair_down,
            run.repairs_down.clone(),
            run.end.subscribe(),
        );
        let identity = Arc::new(());
        inner.bindings.insert(addr, identity.clone());
        Some((
            link,
            Attachment {
                core: lab.core.clone(),
                addr,
                identity,
            },
            repair,
            count,
            end,
        ))
    }
}
fn access(
    s: &RemoteControlService,
    id: &str,
    headers: &HeaderMap,
) -> Result<(Core, u16, Option<Arc<Link>>), ApiError> {
    let registry = s.registry.lock().unwrap();
    let room = authorized_room(&registry.rooms, id, headers)?;
    if !room.evaluation {
        return Err(ApiError(StatusCode::CONFLICT, "evaluation_room_required"));
    }
    let lock = s.lab.lock().unwrap();
    let lab = lock.as_ref().filter(|l| l.room == id).ok_or(UNAVAILABLE)?;
    Ok((lab.core.clone(), lab.port, room.link.clone()))
}
pub(super) async fn status(
    State(s): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let (core, port, link) = access(&s, &id, &headers)?;
    let mut st = core.lock().unwrap();
    st.expire();
    Ok(Json(
        json!({"port":port,"deviceReady":st.device.is_some()&&link.as_ref().is_some_and(|l|l.eval_addr==st.device),
        "repairConfigurable":link.is_some_and(|l|l.eval_repair),
        "busy":st.run.as_ref().is_some_and(|r|!*r.end.borrow())}),
    ))
}
pub(super) async fn reserve(
    State(s): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(profile): Json<Profile>,
) -> Result<Json<Value>, ApiError> {
    profile.validate()?;
    let (core, port, link) = access(&s, &id, &headers)?;
    let link = link.ok_or(OFFLINE)?;
    if profile.protocol == Protocol::Datagram && !link.media.supports_packets() {
        return Err(UNAVAILABLE);
    }
    if profile.protocol == Protocol::Datagram && !profile.repair_up && !link.eval_repair {
        return Err(ApiError(
            StatusCode::NOT_IMPLEMENTED,
            "phone_repair_switch_unsupported",
        ));
    }
    let (ticket, hash) = issue_token()?;
    let run_id = hex::encode(rand::random::<[u8; 16]>());
    {
        let mut st = core.lock().unwrap();
        st.expire();
        if st.run.as_ref().is_some_and(|r| !*r.end.borrow()) {
            return Err(ApiError(StatusCode::CONFLICT, "evaluation_busy"));
        }
        let up = st
            .device
            .filter(|a| Some(*a) == link.eval_addr)
            .ok_or(UNAVAILABLE)?;
        let (end, _) = watch::channel(false);
        st.run = Some(Run {
            id: run_id.clone(),
            ticket: Some(hash),
            up,
            down: None,
            link: Arc::downgrade(&link),
            repair_base: None,
            repairs_up: None,
            repairs_down: Default::default(),
            profile: profile.clone(),
            counts: Default::default(),
            expires: Instant::now() + Duration::from_secs(30),
            phase: "preparing",
            end,
        });
    }
    // Acknowledged before calibration and before forwarding a single impaired packet.
    if profile.protocol == Protocol::Datagram && link.eval_repair {
        let result = phone_repair(&link, Some(profile.repair_up)).await;
        let mut st = core.lock().unwrap();
        if st
            .run
            .as_ref()
            .is_none_or(|r| r.id != run_id || *r.end.borrow())
        {
            return Err(UNAVAILABLE);
        }
        match result {
            Ok(count) => st.run.as_mut().unwrap().repair_base = Some(count),
            Err(error) => {
                st.stop("repair_failed");
                return Err(error);
            }
        }
    }
    Ok(Json(
        json!({"runId":run_id,"ticket":ticket,"port":port,"path":viewer::ENDPOINT,
        "namespace":"room-media","catalogTrack":media_catalog::NAME,"instanceId":link.instance,
        "upstreamRepairMode":if profile.protocol==Protocol::Stream {"notApplicable"}
            else if !link.eval_repair {"firmwareDefault"} else if profile.repair_up {"on"} else {"off"}}),
    ))
}
async fn phone_repair(link: &Link, enabled: Option<bool>) -> Result<u64, ApiError> {
    let permit = link.slot.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let request_id = hex::encode(rand::random::<[u8; 16]>());
    let (reply, receive) = oneshot::channel();
    let mut body = json!({"requestId":request_id,"instanceId":link.instance});
    if let Some(setting) = enabled {
        body["enabled"] = json!(setting);
    }
    let deadline = Instant::now() + ACTION_TIMEOUT;
    link.calls
        .try_send(Call {
            request_id,
            path: "/internal/evaluation/video-repair",
            body,
            deadline,
            reply,
            _slot: Some(permit),
        })
        .map_err(|_| BUSY)?;
    let result = tokio::time::timeout_at(deadline, receive)
        .await
        .map_err(|_| TIMED_OUT)?
        .map_err(|_| OFFLINE)??;
    if !result.status.is_success() || result.body["enabled"] != json!(enabled) {
        return Err(UNAVAILABLE);
    }
    result.body["repairs"].as_u64().ok_or(UNAVAILABLE)
}
pub(super) async fn begin(
    State(s): State<Arc<RemoteControlService>>,
    Path((room, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let (core, _, _) = access(&s, &room, &headers)?;
    let mut st = core.lock().unwrap();
    st.expire();
    let r = st
        .run
        .as_ref()
        .filter(|r| {
            r.id == id
                && r.phase == "preparing"
                && r.link.upgrade().is_some_and(|l| !*l.close.borrow())
        })
        .ok_or(UNAVAILABLE)?;
    let down = r.down.ok_or(UNAVAILABLE)?;
    let gates = [
        st.flows.get(&r.up).ok_or(UNAVAILABLE)?,
        st.flows.get(&down).ok_or(UNAVAILABLE)?,
    ];
    for (i, gate) in gates.into_iter().enumerate() {
        gate.send_replace(Some(Arc::new(network::Settings {
            directions: [r.profile.directions[i * 2], r.profile.directions[i * 2 + 1]],
            seed: u64::from(r.profile.seed) ^ (i as u64 * 2),
            stats: [r.counts[i * 2].clone(), r.counts[i * 2 + 1].clone()],
        })));
    }
    let r = st.run.as_mut().unwrap();
    r.phase = "running";
    r.expires = Instant::now()
        + Duration::from_secs(u64::from(r.profile.duration_s + r.profile.warmup_s) + 4);
    Ok(Json(r.report()))
}
pub(super) async fn finish(
    State(s): State<Arc<RemoteControlService>>,
    Path((room, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let (core, _, link) = access(&s, &room, &headers)?;
    let base = {
        let mut st = core.lock().unwrap();
        st.expire();
        if !st.run.as_ref().is_some_and(|r| r.id == id) {
            return Err(UNAVAILABLE);
        }
        st.stop("stopped");
        st.run.as_ref().unwrap().repair_base
    };
    let count = if let (Some(base), Some(link)) = (base, link) {
        phone_repair(&link, None)
            .await
            .ok()
            .and_then(|n| n.checked_sub(base))
    } else {
        None
    };
    let mut st = core.lock().unwrap();
    if let Some(r) = st.run.as_mut().filter(|r| r.id == id) {
        r.repairs_up = count;
    } else {
        return Err(UNAVAILABLE);
    }
    Ok(Json(st.run.as_ref().unwrap().report()))
}
